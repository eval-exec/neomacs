//! GNU-compatible Lisp boundary for the ReadDirectoryChangesW adapter.

use super::super::super::*;
use super::{W32Filter, W32Request};
use neovm_value::error::expect_args;

/// GNU's w32 backend exposes an opaque pointer integer. Neomacs keeps the
/// platform handle private and uses this fixnum only as a compatibility token.
fn extract_watch_id(value: Value) -> Option<WatchId> {
    let slot = value.as_fixnum()?;
    (slot >= 0).then(|| WatchId::new(slot, 0))
}

pub(crate) fn w32notify_add_watch(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = ctx.symbol_mode();
    expect_args("w32notify-add-watch", &args, 3)?;
    let filters = list_to_vec(&args[1]).ok_or_else(|| {
        neovm_value::error::signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), args[1]],
        )
    })?;
    ctx.expect_lisp_string(args[0])?;
    let queries =
        crate::emacs_core::eval::hooks_proof::file_notify_host_queries().ok_or_else(|| {
            file_notify_error(
                "File notification host queries are not installed",
                None,
                Some(args[0]),
            )
        })?;
    let expanded = queries.expand_file_name(ctx, args[0], Value::NIL)?;
    let normalized = queries.directory_file_name(ctx, expanded)?;
    let filters = filters
        .iter()
        .filter_map(|filter| filter.as_symbol_name(symbol_mode))
        .filter_map(W32Filter::from_lisp_name)
        .fold(enumflags2::BitFlags::empty(), |filters, filter| {
            filters | filter
        });
    // The rest can run Lisp, and the registry keeps this new string.
    let roots = ctx.save_specpdl_roots();
    ctx.push_specpdl_root(normalized);
    let result = register_watch(ctx, args, normalized, filters);
    ctx.restore_specpdl_roots(roots);
    result
}

fn register_watch(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
    normalized: Value,
    filters: enumflags2::BitFlags<W32Filter>,
) -> EvalResult {
    let encoded_name = ctx.expect_lisp_string(normalized)?.clone();
    let path = crate::emacs_core::eval::data::file_coding::encode_file_path(ctx, &encoded_name)?;
    let callback = args[2];
    let notifier = ctx.wait_notifier();

    FILE_NOTIFY_STATE.with(|slot| {
        let mut state = slot.borrow_mut();
        let watch_id = state
            .backend
            .add_watch(&path, W32Request::new(filters), notifier)?;
        state
            .registry
            .register(watch_id.clone(), callback, normalized);
        Ok(Value::fixnum(watch_id.slot()))
    })
}

pub(crate) fn w32notify_rm_watch(args: &[Value]) -> EvalResult {
    expect_args("w32notify-rm-watch", &args, 1)?;
    let invalid = || file_notify_error("Invalid watch descriptor", None, Some(args[0]));
    let Some(watch_id) = extract_watch_id(args[0]) else {
        return Err(invalid());
    };
    FILE_NOTIFY_STATE.with(|slot| {
        let mut state = slot.borrow_mut();
        match state.backend.remove_watch(&watch_id) {
            RemoveWatchOutcome::NotFound => Err(invalid()),
            RemoveWatchOutcome::Removed => {
                state.registry.unregister(&watch_id);
                Ok(Value::NIL)
            }
            RemoveWatchOutcome::RemovedWithError(error) => {
                state.registry.unregister(&watch_id);
                Err(error)
            }
        }
    })
}

pub(crate) fn w32notify_valid_p(args: &[Value]) -> EvalResult {
    expect_args("w32notify-valid-p", &args, 1)?;
    let Some(watch_id) = extract_watch_id(args[0]) else {
        return Ok(Value::NIL);
    };
    FILE_NOTIFY_STATE.with(|slot| Ok(Value::bool_val(slot.borrow().backend.valid_p(&watch_id))))
}
