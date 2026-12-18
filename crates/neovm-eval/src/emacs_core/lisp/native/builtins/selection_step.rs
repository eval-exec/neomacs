//! Lowering driver for the five clipboard and primary stubs.
//!
//! The owner's installed [`SelectionPhase`](crate::emacs_core::eval::activation::SelectionPhase)
//! selects the arm. `Uninstalled` is the serial direct call, except that a
//! non-main Green owner in a hosted session routes; `Local` is the
//! synchronous local owner turn, which is the same direct body; `Routed` is
//! the C4b worker boundary, where arity, conversion and the Lisp result stay
//! on the caller and only a typed `SelectionRequest` crosses. Each public
//! stub unwraps [`SelectionStep::Done`]. There is no TLS read or env test in
//! this module. The direct bodies keep the cache they already had.

use neovm_value::error::{EvalResult, Flow, expect_args, signal};
use neovm_value::value::{Value, ValueKind};

use crate::host_effect::selection::{
    ForeignSelectionEncodingReply, SelectionHostReply, SelectionOwnerReply,
    SelectionQueryHostReply, SelectionReply, SelectionRequest, SelectionValueReply,
};
use neomacs_display_protocol::{ForeignSelectionEncoding, SelectionValue};

use super::{
    direct_neomacs_clipboard_get, direct_neomacs_clipboard_set,
    direct_neomacs_primary_selection_get, direct_neomacs_primary_selection_owner,
    direct_neomacs_primary_selection_set, direct_neomacs_selection_exists_p,
    direct_neomacs_selection_get, direct_neomacs_selection_owner, direct_neomacs_selection_set,
    host_selection_exists_request, host_selection_get_request, host_selection_owner_request,
    host_selection_reply_to_lisp, host_selection_set_request, local_selection_read_reply,
    selection_protocol_reply_to_lisp, selection_value_to_lisp,
};

#[path = "selection_installer.rs"]
mod selection_installer;

pub(super) use selection_installer::SelectionInstaller;

/// Serial step. Suspension is uninhabited: the only arm is the direct result.
#[derive(Debug)]
pub(super) enum SelectionStep<T> {
    Done(T),
}

impl<T> SelectionStep<T> {
    #[inline(always)]
    pub(super) fn into_direct(self) -> T {
        let SelectionStep::Done(value) = self;
        value
    }
}

/// Which lowering the owner installed. The phase is the per-owner source of
/// truth; a non-main Green owner never installs one, so a hosted session is
/// the World-level fact that routes it. Phase and lowering cannot disagree:
/// both are derived from the same session state.
#[inline]
pub(super) fn installed(ctx: &crate::emacs_core::eval::Context) -> SelectionInstaller {
    use crate::emacs_core::eval::activation::SelectionPhase;
    match ctx.selection_phase() {
        SelectionPhase::Local => SelectionInstaller::OwnedLocalMain,
        SelectionPhase::Routed | SelectionPhase::AwaitingRollback => {
            SelectionInstaller::OwnedRoutedWorker
        }
        // A worker or parallel owner has no per-owner activation; only a hosted
        // World routes it. Unhosted Green keeps the thread-local cache, as before.
        SelectionPhase::Uninstalled => {
            if ctx.host_route_tier().is_routed() {
                SelectionInstaller::OwnedRoutedWorker
            } else {
                SelectionInstaller::InlineSerialMain
            }
        }
    }
}

/// A host error crosses back as the direct body's exact signal.
#[cold]
fn host_error(message: String) -> Flow {
    signal("error", vec![Value::string(message)])
}

/// A reply of the wrong family is a service invariant violation, never a
/// Lisp-visible result.
#[cold]
fn reply_mismatch(reply: &SelectionReply) -> Flow {
    debug_assert!(
        false,
        "selection reply does not match its request: {reply:?}"
    );
    tracing::error!(?reply, "selection reply does not match its request");
    signal(
        "error",
        vec![Value::string(
            "neovm internal error: selection reply does not match its request",
        )],
    )
}

/// Set-argument semantics, identical to `direct_neomacs_*_set`: nil clears,
/// a string is converted lossily, anything else is printed on this caller.
fn selection_text(name: &'static str, args: &[Value]) -> Result<Option<String>, Flow> {
    expect_args(name, args, 1)?;
    Ok(match args[0].kind() {
        ValueKind::Nil => None,
        ValueKind::String => args[0]
            .as_lisp_string()
            .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes())),
        _ => Some(format!("{}", args[0])),
    })
}

#[cold]
fn routed_set(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
    name: &'static str,
    request: impl FnOnce(Option<String>) -> SelectionRequest,
) -> EvalResult {
    let text = selection_text(name, &args)?;
    match ctx.green_host_selection(request(text)) {
        Ok(SelectionReply::Set) => Ok(Value::NIL),
        Ok(SelectionReply::HostError(message)) => Err(host_error(message)),
        Ok(other) => Err(reply_mismatch(&other)),
        Err(flow) => Err(flow),
    }
}

fn selection_reply_to_lisp(value: SelectionValueReply) -> EvalResult {
    let value = match value {
        SelectionValueReply::Decoded(text) => SelectionValue::Decoded(text),
        SelectionValueReply::ForeignBytes { bytes, encoding } => SelectionValue::Foreign {
            data: neomacs_display_protocol::SelectionData::Bytes(
                neomacs_display_protocol::SelectionBytes::from_vec(bytes),
            ),
            encoding: match encoding {
                ForeignSelectionEncodingReply::Utf8 => ForeignSelectionEncoding::Utf8,
                ForeignSelectionEncodingReply::CompoundText => {
                    ForeignSelectionEncoding::CompoundText
                }
                ForeignSelectionEncodingReply::String => ForeignSelectionEncoding::String,
            },
        },
        SelectionValueReply::LocalData(data) => {
            let reply = SelectionHostReply::Selection(SelectionQueryHostReply::Data(
                SelectionValueReply::LocalData(data),
            ));
            return host_selection_reply_to_lisp(&reply);
        }
        SelectionValueReply::ForeignData { data, encoding } => {
            let reply = SelectionHostReply::Selection(SelectionQueryHostReply::Data(
                SelectionValueReply::ForeignData { data, encoding },
            ));
            return host_selection_reply_to_lisp(&reply);
        }
    };
    Ok(selection_value_to_lisp(value))
}

#[cold]
fn routed_text(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
    name: &'static str,
    clipboard: bool,
    request: SelectionRequest,
) -> EvalResult {
    expect_args(name, &args, 0)?;
    match ctx.green_host_selection(request) {
        Ok(SelectionReply::Clipboard(value)) if clipboard => value
            .map(selection_reply_to_lisp)
            .transpose()
            .map(|value| value.unwrap_or(Value::NIL)),
        Ok(SelectionReply::Primary(value)) if !clipboard => value
            .map(selection_reply_to_lisp)
            .transpose()
            .map(|value| value.unwrap_or(Value::NIL)),
        Ok(SelectionReply::HostError(message)) => Err(host_error(message)),
        Ok(other) => Err(reply_mismatch(&other)),
        Err(flow) => Err(flow),
    }
}

#[cold]
fn routed_owner(ctx: &mut crate::emacs_core::eval::Context, args: Vec<Value>) -> EvalResult {
    expect_args("neomacs-primary-selection-owner", &args, 0)?;
    match ctx.green_host_selection(SelectionRequest::PrimaryOwner) {
        Ok(SelectionReply::Owner(owner)) => Ok(Value::symbol(match owner {
            SelectionOwnerReply::ThisProcess => "this-process",
            SelectionOwnerReply::OtherProcess => "other-process",
            SelectionOwnerReply::None => "none",
            SelectionOwnerReply::Unknown => "unknown",
        })),
        Ok(SelectionReply::HostError(message)) => Err(host_error(message)),
        Ok(other) => Err(reply_mismatch(&other)),
        Err(flow) => Err(flow),
    }
}

#[cold]
fn routed_selection_get(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    let request = host_selection_get_request(ctx, &args)?;
    if let SelectionRequest::SelectionGet { selection, query } = &request {
        let selection =
            crate::host_effect::selection::selection_name_to_protocol(selection.clone())
                .map_err(|err| host_error(err.to_string()))?;
        let query = crate::host_effect::selection::selection_query_to_protocol(query.clone())
            .map_err(|err| host_error(err.to_string()))?;
        if let Some(reply) = local_selection_read_reply(ctx, &selection, &query)? {
            return Ok(selection_protocol_reply_to_lisp(reply));
        }
    }
    match ctx.green_host_selection(request) {
        Ok(reply @ SelectionReply::Selection(_)) => host_selection_reply_to_lisp(&reply),
        Ok(SelectionReply::HostError(message)) => Err(host_error(message)),
        Ok(other) => Err(reply_mismatch(&other)),
        Err(flow) => Err(flow),
    }
}

#[cold]
fn routed_selection_set(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    let request = host_selection_set_request(ctx, &args)?;
    match ctx.green_host_selection(request) {
        Ok(SelectionReply::Set) => Ok(Value::NIL),
        Ok(SelectionReply::HostError(message)) => Err(host_error(message)),
        Ok(other) => Err(reply_mismatch(&other)),
        Err(flow) => Err(flow),
    }
}

#[cold]
fn routed_selection_exists(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    let request = host_selection_exists_request(ctx, &args)?;
    match ctx.green_host_selection(request) {
        Ok(reply @ SelectionReply::Exists(_)) => host_selection_reply_to_lisp(&reply),
        Ok(SelectionReply::HostError(message)) => Err(host_error(message)),
        Ok(other) => Err(reply_mismatch(&other)),
        Err(flow) => Err(flow),
    }
}

#[cold]
fn routed_selection_owner(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    let request = host_selection_owner_request(ctx, &args)?;
    match ctx.green_host_selection(request) {
        Ok(reply @ SelectionReply::Owner(_)) => host_selection_reply_to_lisp(&reply),
        Ok(SelectionReply::HostError(message)) => Err(host_error(message)),
        Ok(other) => Err(reply_mismatch(&other)),
        Err(flow) => Err(flow),
    }
}

#[inline(always)]
pub(super) fn clipboard_set(
    installer: SelectionInstaller,
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> SelectionStep<EvalResult> {
    match installer {
        // The serial and local lowerings both call the direct body: the local
        // owner turn is synchronous, so suspension is Infallible (Lead1).
        SelectionInstaller::InlineSerialMain | SelectionInstaller::OwnedLocalMain => {
            SelectionStep::Done(direct_neomacs_clipboard_set(ctx, args))
        }
        SelectionInstaller::OwnedRoutedWorker => SelectionStep::Done(routed_set(
            ctx,
            args,
            "neomacs-clipboard-set",
            SelectionRequest::ClipboardSet,
        )),
    }
}

#[inline(always)]
pub(super) fn clipboard_get(
    installer: SelectionInstaller,
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> SelectionStep<EvalResult> {
    match installer {
        // The serial and local lowerings both call the direct body: the local
        // owner turn is synchronous, so suspension is Infallible (Lead1).
        SelectionInstaller::InlineSerialMain | SelectionInstaller::OwnedLocalMain => {
            SelectionStep::Done(direct_neomacs_clipboard_get(ctx, args))
        }
        SelectionInstaller::OwnedRoutedWorker => SelectionStep::Done(routed_text(
            ctx,
            args,
            "neomacs-clipboard-get",
            true,
            SelectionRequest::ClipboardGet,
        )),
    }
}

#[inline(always)]
pub(super) fn primary_selection_set(
    installer: SelectionInstaller,
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> SelectionStep<EvalResult> {
    match installer {
        // The serial and local lowerings both call the direct body: the local
        // owner turn is synchronous, so suspension is Infallible (Lead1).
        SelectionInstaller::InlineSerialMain | SelectionInstaller::OwnedLocalMain => {
            SelectionStep::Done(direct_neomacs_primary_selection_set(ctx, args))
        }
        SelectionInstaller::OwnedRoutedWorker => SelectionStep::Done(routed_set(
            ctx,
            args,
            "neomacs-primary-selection-set",
            SelectionRequest::PrimarySet,
        )),
    }
}

#[inline(always)]
pub(super) fn primary_selection_get(
    installer: SelectionInstaller,
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> SelectionStep<EvalResult> {
    match installer {
        // The serial and local lowerings both call the direct body: the local
        // owner turn is synchronous, so suspension is Infallible (Lead1).
        SelectionInstaller::InlineSerialMain | SelectionInstaller::OwnedLocalMain => {
            SelectionStep::Done(direct_neomacs_primary_selection_get(ctx, args))
        }
        SelectionInstaller::OwnedRoutedWorker => SelectionStep::Done(routed_text(
            ctx,
            args,
            "neomacs-primary-selection-get",
            false,
            SelectionRequest::PrimaryGet,
        )),
    }
}

#[inline(always)]
pub(super) fn primary_selection_owner(
    installer: SelectionInstaller,
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> SelectionStep<EvalResult> {
    match installer {
        // The serial and local lowerings both call the direct body: the local
        // owner turn is synchronous, so suspension is Infallible (Lead1).
        SelectionInstaller::InlineSerialMain | SelectionInstaller::OwnedLocalMain => {
            SelectionStep::Done(direct_neomacs_primary_selection_owner(ctx, args))
        }
        SelectionInstaller::OwnedRoutedWorker => SelectionStep::Done(routed_owner(ctx, args)),
    }
}

#[inline(always)]
pub(super) fn selection_get(
    installer: SelectionInstaller,
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> SelectionStep<EvalResult> {
    match installer {
        SelectionInstaller::InlineSerialMain | SelectionInstaller::OwnedLocalMain => {
            SelectionStep::Done(direct_neomacs_selection_get(ctx, args))
        }
        SelectionInstaller::OwnedRoutedWorker => {
            SelectionStep::Done(routed_selection_get(ctx, args))
        }
    }
}

#[inline(always)]
pub(super) fn selection_set(
    installer: SelectionInstaller,
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> SelectionStep<EvalResult> {
    match installer {
        SelectionInstaller::InlineSerialMain | SelectionInstaller::OwnedLocalMain => {
            SelectionStep::Done(direct_neomacs_selection_set(ctx, args))
        }
        SelectionInstaller::OwnedRoutedWorker => {
            SelectionStep::Done(routed_selection_set(ctx, args))
        }
    }
}

#[inline(always)]
pub(super) fn selection_exists(
    installer: SelectionInstaller,
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> SelectionStep<EvalResult> {
    match installer {
        SelectionInstaller::InlineSerialMain | SelectionInstaller::OwnedLocalMain => {
            SelectionStep::Done(direct_neomacs_selection_exists_p(ctx, args))
        }
        SelectionInstaller::OwnedRoutedWorker => {
            SelectionStep::Done(routed_selection_exists(ctx, args))
        }
    }
}

#[inline(always)]
pub(super) fn selection_owner(
    installer: SelectionInstaller,
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> SelectionStep<EvalResult> {
    match installer {
        SelectionInstaller::InlineSerialMain | SelectionInstaller::OwnedLocalMain => {
            SelectionStep::Done(direct_neomacs_selection_owner(ctx, args))
        }
        SelectionInstaller::OwnedRoutedWorker => {
            SelectionStep::Done(routed_selection_owner(ctx, args))
        }
    }
}

/// Clipboard entries whose serial path is this one installer.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "dormant until hosted activation (S2 step 2)")
)]
pub(super) const SERIAL_CLIPBOARD_ENTRIES: &[&str] = &[
    "builtin_neomacs_clipboard_set",
    "builtin_neomacs_clipboard_get",
    "builtin_neomacs_primary_selection_set",
    "builtin_neomacs_primary_selection_get",
    "builtin_neomacs_primary_selection_owner",
    "builtin_neomacs_selection_get",
    "builtin_neomacs_selection_set",
    "builtin_neomacs_selection_exists_p",
    "builtin_neomacs_selection_owner",
];

#[cfg(test)]
mod tests {
    use super::{
        SERIAL_CLIPBOARD_ENTRIES, SelectionInstaller, clipboard_get, clipboard_set, installed,
        primary_selection_get, primary_selection_owner, primary_selection_set,
    };
    use crate::emacs_core::eval::Context;
    use neomacs_display_protocol::SelectionValue;
    use neovm_value::error::EvalResult;
    use neovm_value::value::Value;

    fn assert_same_batch(direct: EvalResult, via: EvalResult) {
        match (direct, via) {
            (Ok(left), Ok(right)) => assert_eq!(left, right),
            (Err(left), Err(right)) => {
                let left = left.as_signal().expect("direct batch error is a signal");
                let right = right.as_signal().expect("step batch error is a signal");
                assert_eq!(left.symbol_name(), right.symbol_name());
                assert_eq!(left.data, right.data);
                assert_eq!(left.raw_data, right.raw_data);
            }
            _ => panic!("direct body and clipboard step disagree"),
        }
    }

    #[test]
    fn installer_selector_is_derived_from_the_owner_phase() {
        use crate::emacs_core::eval::activation::ActivationAuthority;

        let fresh = Context::new(crate::test_utils::unit_runtime());
        assert_eq!(installed(&fresh), SelectionInstaller::InlineSerialMain);

        drop(fresh);
        let mut local = Context::new(crate::test_utils::unit_runtime());
        local
            .activate_selection_local(&ActivationAuthority::mint_for_test())
            .unwrap();
        assert_eq!(installed(&local), SelectionInstaller::OwnedLocalMain);

        drop(local);
        let mut routed = Context::new(crate::test_utils::unit_runtime());
        routed
            .activate_selection_routed(&ActivationAuthority::mint_for_test())
            .unwrap();
        assert_eq!(installed(&routed), SelectionInstaller::OwnedRoutedWorker);
    }

    #[test]
    fn stubs_lower_through_the_installed_selector() {
        let stubs = include_str!("stubs.rs");
        let step = include_str!("selection_step.rs");
        let driver = step.split("#[cfg(test)]").next().expect("driver");
        assert!(
            !driver.contains("std::env")
                && !driver.contains("NEOVM_THREADS")
                && !driver.contains("thread_local")
                && !driver.contains(".with("),
            "the step driver adds no TLS read or env test"
        );
        for name in SERIAL_CLIPBOARD_ENTRIES {
            let marker = format!("pub fn {name}(");
            let start = stubs.find(&marker).expect(name);
            let rest = &stubs[start..];
            let end = rest[marker.len()..]
                .find("\nfn direct_")
                .expect("direct body follows the stub");
            let stub = &rest[..marker.len() + end];
            assert!(
                stub.contains("selection_step::installed(ctx)")
                    && stub.contains(".into_direct()")
                    && !stub.contains(".with(")
                    && !stub.contains("display_host")
                    && !stub.contains("SelectionInstaller::"),
                "{name} must read the installed lowering, not a constant or a second body"
            );
        }
    }

    #[test]
    fn inline_serial_clipboard_matches_the_direct_body() {
        let mut direct_ctx = Context::new(crate::test_utils::unit_runtime());
        super::super::reset_stubs_thread_locals();
        let direct = super::super::direct_neomacs_clipboard_set(&mut direct_ctx, vec![Value::NIL]);
        let _parked_direct_ctx = direct_ctx.park_for_test();
        let mut step_ctx = Context::new(crate::test_utils::unit_runtime());
        super::super::reset_stubs_thread_locals();
        let via = clipboard_set(
            SelectionInstaller::InlineSerialMain,
            &mut step_ctx,
            vec![Value::NIL],
        )
        .into_direct();
        assert_same_batch(direct, via);

        let _parked_step_ctx = step_ctx.park_for_test();
        let mut direct_ctx = _parked_direct_ctx.resume_for_test().expect("resume direct");
        super::super::reset_stubs_thread_locals();
        let direct = super::super::direct_neomacs_clipboard_get(&mut direct_ctx, vec![]);
        let _parked_direct_ctx = direct_ctx.park_for_test();
        let mut step_ctx = _parked_step_ctx.resume_for_test().expect("resume step");
        super::super::reset_stubs_thread_locals();
        let via = clipboard_get(SelectionInstaller::InlineSerialMain, &mut step_ctx, vec![])
            .into_direct();
        assert_same_batch(direct, via);

        let _parked_step_ctx = step_ctx.park_for_test();
        let mut direct_ctx = _parked_direct_ctx.resume_for_test().expect("resume direct");
        super::super::reset_stubs_thread_locals();
        let direct =
            super::super::direct_neomacs_primary_selection_set(&mut direct_ctx, vec![Value::NIL]);
        let _parked_direct_ctx = direct_ctx.park_for_test();
        let mut step_ctx = _parked_step_ctx.resume_for_test().expect("resume step");
        super::super::reset_stubs_thread_locals();
        let via = primary_selection_set(
            SelectionInstaller::InlineSerialMain,
            &mut step_ctx,
            vec![Value::NIL],
        )
        .into_direct();
        assert_same_batch(direct, via);

        let _parked_step_ctx = step_ctx.park_for_test();
        let mut direct_ctx = _parked_direct_ctx.resume_for_test().expect("resume direct");
        super::super::reset_stubs_thread_locals();
        let direct = super::super::direct_neomacs_primary_selection_get(&mut direct_ctx, vec![]);
        let _parked_direct_ctx = direct_ctx.park_for_test();
        let mut step_ctx = _parked_step_ctx.resume_for_test().expect("resume step");
        super::super::reset_stubs_thread_locals();
        let via =
            primary_selection_get(SelectionInstaller::InlineSerialMain, &mut step_ctx, vec![])
                .into_direct();
        assert_same_batch(direct, via);

        let _parked_step_ctx = step_ctx.park_for_test();
        let mut direct_ctx = _parked_direct_ctx.resume_for_test().expect("resume direct");
        super::super::reset_stubs_thread_locals();
        let direct = super::super::direct_neomacs_primary_selection_owner(&mut direct_ctx, vec![]);
        let _parked_direct_ctx = direct_ctx.park_for_test();
        let mut step_ctx = _parked_step_ctx.resume_for_test().expect("resume step");
        super::super::reset_stubs_thread_locals();
        let via =
            primary_selection_owner(SelectionInstaller::InlineSerialMain, &mut step_ctx, vec![])
                .into_direct();
        assert_same_batch(direct, via);

        let _parked_step_ctx = step_ctx.park_for_test();
        let mut direct_ctx = _parked_direct_ctx.resume_for_test().expect("resume direct");
        super::super::reset_stubs_thread_locals();
        let direct = super::super::direct_neomacs_clipboard_set(&mut direct_ctx, vec![]);
        let _parked_direct_ctx = direct_ctx.park_for_test();
        let mut step_ctx = _parked_step_ctx.resume_for_test().expect("resume step");
        super::super::reset_stubs_thread_locals();
        let via = clipboard_set(SelectionInstaller::InlineSerialMain, &mut step_ctx, vec![])
            .into_direct();
        assert_same_batch(direct, via);
    }

    #[test]
    fn serial_lowering_is_only_the_direct_call() {
        let step = include_str!("selection_step.rs");
        let driver = step.split("#[cfg(test)]").next().expect("driver");
        let arms = [
            (
                "fn clipboard_set(",
                "SelectionStep::Done(direct_neomacs_clipboard_set(ctx, args))",
                "SelectionStep::Done(routed_set(",
            ),
            (
                "fn clipboard_get(",
                "SelectionStep::Done(direct_neomacs_clipboard_get(ctx, args))",
                "SelectionStep::Done(routed_text(",
            ),
            (
                "fn primary_selection_set(",
                "SelectionStep::Done(direct_neomacs_primary_selection_set(ctx, args))",
                "SelectionStep::Done(routed_set(",
            ),
            (
                "fn primary_selection_get(",
                "SelectionStep::Done(direct_neomacs_primary_selection_get(ctx, args))",
                "SelectionStep::Done(routed_text(",
            ),
            (
                "fn primary_selection_owner(",
                "SelectionStep::Done(direct_neomacs_primary_selection_owner(ctx, args))",
                "SelectionStep::Done(routed_owner(",
            ),
            (
                "fn selection_get(",
                "SelectionStep::Done(direct_neomacs_selection_get(ctx, args))",
                "SelectionStep::Done(routed_selection_get(",
            ),
            (
                "fn selection_set(",
                "SelectionStep::Done(direct_neomacs_selection_set(ctx, args))",
                "SelectionStep::Done(routed_selection_set(",
            ),
            (
                "fn selection_exists(",
                "SelectionStep::Done(direct_neomacs_selection_exists_p(ctx, args))",
                "SelectionStep::Done(routed_selection_exists(",
            ),
            (
                "fn selection_owner(",
                "SelectionStep::Done(direct_neomacs_selection_owner(ctx, args))",
                "SelectionStep::Done(routed_selection_owner(",
            ),
        ];
        assert_eq!(driver.matches("match installer").count(), arms.len());
        assert_eq!(arms.len(), SERIAL_CLIPBOARD_ENTRIES.len());
        for (signature, call, routed) in arms {
            let start = driver.find(signature).expect(signature);
            let rest = &driver[start..];
            let close = rest.find("\n}").expect("function end");
            let function = &rest[..=close + 1];
            // Two arms: serial|local lowers to the direct call, routed to the
            // typed host-request helper. No cold abort remains.
            assert_eq!(function.matches("=>").count(), 2, "{signature}");
            assert!(
                function.contains(call)
                    && function.contains(routed)
                    && !function.contains("routed_worker_boundary_not_installed")
                    && !function.contains("if "),
                "{signature} must lower to {call} and route through {routed}"
            );
        }
        let stubs = include_str!("stubs.rs");
        for name in SERIAL_CLIPBOARD_ENTRIES {
            let marker = format!("pub fn {name}(");
            let start = stubs.find(&marker).expect(name);
            let rest = &stubs[start..];
            let direct_at = rest.find("\nfn direct_").expect("direct body");
            let stub = &rest[..direct_at];
            let direct_rest = &rest[direct_at..];
            let direct_close = direct_rest.find("\n}").expect("direct end");
            let direct = &direct_rest[..=direct_close + 1];
            assert!(
                stub.contains(".into_direct()")
                    && stub.contains("selection_step::installed(ctx)")
                    && !stub.contains("SelectionInstaller::")
                    && !stub.contains("expect_args"),
                "{name} lowers through the installed step"
            );
            assert!(
                direct.contains("expect_args") && !direct.contains("SelectionInstaller"),
                "{name} direct body stays the previous function"
            );
        }
    }

    #[test]
    fn inline_serial_populated_cache_matches_the_direct_body() {
        // The unit runtime has no display host, so these calls take the cache
        // branch. A symbol argument stores Some(text); NIL stores None.
        let heap = neovm_value::tagged::gc::TestHeap::new();
        let clear_heap = heap.root();
        // `TestHeap::new` installs. That pointer is not a Context, and the
        // constructor refuses every installed heap except the armed fallback.
        // SAFETY: standalone `TestHeap` fixture cleared before constructing `direct_ctx`.
        unsafe { neovm_value::tagged::gc::clear_tagged_heap_if_installed(&heap) };
        let mut direct_ctx = Context::new(crate::test_utils::unit_runtime());

        super::super::reset_stubs_thread_locals();
        let direct_set = super::super::direct_neomacs_clipboard_set(
            &mut direct_ctx,
            vec![Value::symbol("clip")],
        );
        let direct_cached = super::super::cached_clipboard_text();
        let direct_get = super::super::direct_neomacs_clipboard_get(&mut direct_ctx, vec![]);
        let _parked_direct_ctx = direct_ctx.park_for_test();
        let mut step_ctx = Context::new(crate::test_utils::unit_runtime());
        super::super::reset_stubs_thread_locals();
        let via_set = clipboard_set(
            SelectionInstaller::InlineSerialMain,
            &mut step_ctx,
            vec![Value::symbol("clip")],
        )
        .into_direct();
        let via_cached = super::super::cached_clipboard_text();
        let via_get = clipboard_get(SelectionInstaller::InlineSerialMain, &mut step_ctx, vec![])
            .into_direct();
        assert!(direct_cached.is_some());
        assert_eq!(direct_cached, via_cached);
        assert_same_batch(direct_set, via_set);
        assert_same_batch(direct_get, via_get);

        let _parked_step_ctx = step_ctx.park_for_test();
        let mut direct_ctx = _parked_direct_ctx.resume_for_test().expect("resume direct");
        super::super::reset_stubs_thread_locals();
        let direct_set = super::super::direct_neomacs_primary_selection_set(
            &mut direct_ctx,
            vec![Value::symbol("prim")],
        );
        let direct_owner =
            super::super::direct_neomacs_primary_selection_owner(&mut direct_ctx, vec![]);
        let direct_cached = super::super::cached_primary_selection_text();
        let direct_get =
            super::super::direct_neomacs_primary_selection_get(&mut direct_ctx, vec![]);
        let _parked_direct_ctx = direct_ctx.park_for_test();
        let mut step_ctx = _parked_step_ctx.resume_for_test().expect("resume step");
        super::super::reset_stubs_thread_locals();
        let via_set = primary_selection_set(
            SelectionInstaller::InlineSerialMain,
            &mut step_ctx,
            vec![Value::symbol("prim")],
        )
        .into_direct();
        let via_owner =
            primary_selection_owner(SelectionInstaller::InlineSerialMain, &mut step_ctx, vec![])
                .into_direct();
        let via_cached = super::super::cached_primary_selection_text();
        let via_get =
            primary_selection_get(SelectionInstaller::InlineSerialMain, &mut step_ctx, vec![])
                .into_direct();
        assert!(direct_cached.is_some());
        assert_eq!(direct_cached, via_cached);
        match &via_owner {
            Ok(value) => assert_eq!(value, &Value::symbol("this-process")),
            Err(_) => panic!("populated primary cache reports this-process"),
        }
        assert_same_batch(direct_set, via_set);
        assert_same_batch(direct_owner, via_owner);
        assert_same_batch(direct_get, via_get);

        let _parked_step_ctx = step_ctx.park_for_test();
        let mut direct_ctx = _parked_direct_ctx.resume_for_test().expect("resume direct");
        super::super::reset_stubs_thread_locals();
        let direct_set = super::super::direct_neomacs_primary_selection_set(
            &mut direct_ctx,
            vec![Value::symbol("prim")],
        );
        let direct_clear =
            super::super::direct_neomacs_primary_selection_set(&mut direct_ctx, vec![Value::NIL]);
        let direct_owner =
            super::super::direct_neomacs_primary_selection_owner(&mut direct_ctx, vec![]);
        let direct_cached = super::super::cached_primary_selection_text();
        let _parked_direct_ctx = direct_ctx.park_for_test();
        let mut step_ctx = _parked_step_ctx.resume_for_test().expect("resume step");
        super::super::reset_stubs_thread_locals();
        let via_set = primary_selection_set(
            SelectionInstaller::InlineSerialMain,
            &mut step_ctx,
            vec![Value::symbol("prim")],
        )
        .into_direct();
        let via_clear = primary_selection_set(
            SelectionInstaller::InlineSerialMain,
            &mut step_ctx,
            vec![Value::NIL],
        )
        .into_direct();
        let via_owner =
            primary_selection_owner(SelectionInstaller::InlineSerialMain, &mut step_ctx, vec![])
                .into_direct();
        let via_cached = super::super::cached_primary_selection_text();
        assert_eq!(direct_cached, None);
        assert_eq!(direct_cached, via_cached);
        match &via_owner {
            Ok(value) => assert_eq!(value, &Value::symbol("none")),
            Err(_) => panic!("cleared primary cache reports none"),
        }
        assert_same_batch(direct_set, via_set);
        assert_same_batch(direct_clear, via_clear);
        assert_same_batch(direct_owner, via_owner);

        // SAFETY: teardown of standalone `TestHeap` fixture.
        unsafe { neovm_value::tagged::gc::clear_tagged_heap_root_if_installed(clear_heap) };
    }

    /// One selection program. The installed serial arm stays the direct call.
    /// This lowering is the other one, and only the harness below constructs it.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum SelectionOp {
        ClipboardSet,
        ClipboardGet,
        PrimarySet,
        PrimaryGet,
        PrimaryOwner,
    }

    enum OwnedLowering {
        NeedOwner {
            op: SelectionOp,
            args: Vec<Value>,
        },
        NativeWait {
            op: SelectionOp,
            pending: EvalResult,
        },
        Done(EvalResult),
    }

    fn owned_begin(op: SelectionOp, args: Vec<Value>) -> OwnedLowering {
        OwnedLowering::NeedOwner { op, args }
    }

    /// NeedOwner handoff. `pending` is the harness owner's result.
    /// Replacing `result` here is the red mutation for this lowering.
    fn owned_accept_owner_result(op: SelectionOp, result: EvalResult) -> OwnedLowering {
        OwnedLowering::NativeWait {
            op,
            pending: result,
        }
    }

    fn owned_resume(step: OwnedLowering) -> OwnedLowering {
        match step {
            OwnedLowering::NativeWait { pending, .. } => OwnedLowering::Done(pending),
            other => other,
        }
    }

    fn perform_on_host(op: SelectionOp, ctx: &mut Context, args: Vec<Value>) -> EvalResult {
        match op {
            SelectionOp::ClipboardSet => super::super::direct_neomacs_clipboard_set(ctx, args),
            SelectionOp::ClipboardGet => super::super::direct_neomacs_clipboard_get(ctx, args),
            SelectionOp::PrimarySet => {
                super::super::direct_neomacs_primary_selection_set(ctx, args)
            }
            SelectionOp::PrimaryGet => {
                super::super::direct_neomacs_primary_selection_get(ctx, args)
            }
            SelectionOp::PrimaryOwner => {
                super::super::direct_neomacs_primary_selection_owner(ctx, args)
            }
        }
    }

    fn serial_lower(op: SelectionOp, ctx: &mut Context, args: Vec<Value>) -> EvalResult {
        match op {
            SelectionOp::ClipboardSet => {
                clipboard_set(SelectionInstaller::InlineSerialMain, ctx, args).into_direct()
            }
            SelectionOp::ClipboardGet => {
                clipboard_get(SelectionInstaller::InlineSerialMain, ctx, args).into_direct()
            }
            SelectionOp::PrimarySet => {
                primary_selection_set(SelectionInstaller::InlineSerialMain, ctx, args).into_direct()
            }
            SelectionOp::PrimaryGet => {
                primary_selection_get(SelectionInstaller::InlineSerialMain, ctx, args).into_direct()
            }
            SelectionOp::PrimaryOwner => {
                primary_selection_owner(SelectionInstaller::InlineSerialMain, ctx, args)
                    .into_direct()
            }
        }
    }

    fn drive_owned(op: SelectionOp, ctx: &mut Context, args: Vec<Value>) -> EvalResult {
        let (op, args) = match owned_begin(op, args) {
            OwnedLowering::NeedOwner { op, args } => (op, args),
            OwnedLowering::NativeWait { .. } | OwnedLowering::Done(_) => {
                panic!("owned program begins at NeedOwner");
            }
        };
        let result = perform_on_host(op, ctx, args);
        let pending = match owned_accept_owner_result(op, result) {
            OwnedLowering::NativeWait {
                op: waited,
                pending,
            } => {
                assert_eq!(waited, op);
                pending
            }
            OwnedLowering::NeedOwner { .. } | OwnedLowering::Done(_) => {
                panic!("NeedOwner handoff suspends in NativeWait");
            }
        };
        match owned_resume(OwnedLowering::NativeWait { op, pending }) {
            OwnedLowering::Done(done) => done,
            OwnedLowering::NeedOwner { .. } | OwnedLowering::NativeWait { .. } => {
                panic!("NativeWait resumes to Done");
            }
        }
    }

    fn prime_clipboard(ctx: &mut Context) {
        match super::super::direct_neomacs_clipboard_set(ctx, vec![Value::symbol("clip")]) {
            Ok(_) => {}
            Err(_) => panic!("prime clipboard"),
        }
    }

    fn prime_primary(ctx: &mut Context) {
        match super::super::direct_neomacs_primary_selection_set(ctx, vec![Value::symbol("prim")]) {
            Ok(_) => {}
            Err(_) => panic!("prime primary"),
        }
    }

    fn run_owned_against_serial(op: SelectionOp, args: Vec<Value>, prime: fn(&mut Context)) {
        let mut serial_ctx = Context::new(crate::test_utils::unit_runtime());
        super::super::reset_stubs_thread_locals();
        prime(&mut serial_ctx);
        let serial = serial_lower(op, &mut serial_ctx, args.clone());
        let _parked_serial_ctx = serial_ctx.park_for_test();
        let mut owned_ctx = Context::new(crate::test_utils::unit_runtime());
        super::super::reset_stubs_thread_locals();
        prime(&mut owned_ctx);
        let owned = drive_owned(op, &mut owned_ctx, args);
        match &serial {
            Ok(value) => assert_ne!(value, &Value::T, "{op:?} serial result must not be t"),
            Err(_) => panic!("{op:?} serial lowering returns a value"),
        }
        assert_same_batch(serial, owned);
    }

    fn prime_nothing(_ctx: &mut Context) {}

    #[derive(Default)]
    struct RecordingClipboardHost {
        clipboard: Option<String>,
        primary: Option<String>,
    }

    impl crate::emacs_core::eval::protocol::DisplayHost for RecordingClipboardHost {
        fn realize_gui_frame(
            &mut self,
            _request: crate::emacs_core::eval::GuiFrameHostRequest,
        ) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(
            &mut self,
            _request: crate::emacs_core::eval::GuiFrameHostRequest,
        ) -> Result<(), String> {
            Ok(())
        }

        fn set_clipboard_text(&mut self, text: Option<&str>) -> Result<(), String> {
            self.clipboard = text.map(str::to_owned);
            Ok(())
        }

        fn clipboard_text(&mut self) -> Result<Option<SelectionValue>, String> {
            Ok(self.clipboard.clone().map(SelectionValue::Decoded))
        }

        fn set_primary_selection_text(&mut self, text: Option<&str>) -> Result<(), String> {
            self.primary = text.map(str::to_owned);
            Ok(())
        }

        fn primary_selection_text(&mut self) -> Result<Option<SelectionValue>, String> {
            Ok(self.primary.clone().map(SelectionValue::Decoded))
        }

        fn primary_selection_owner(
            &mut self,
        ) -> Result<neomacs_display_protocol::SelectionOwner, String> {
            Ok(if self.primary.is_some() {
                neomacs_display_protocol::SelectionOwner::ThisProcess
            } else {
                neomacs_display_protocol::SelectionOwner::None
            })
        }
    }

    /// The flip's production wiring: a Green hosted Context activates Local
    /// from `set_display_host`, and the stubs then reach the attached host.
    /// Removing the `activate_host_session` call from `set_display_host` is
    /// the mutation that makes this test red.
    #[test]
    fn set_display_host_activates_the_local_arm_and_reaches_the_host() {
        use crate::emacs_core::eval::activation::SelectionPhase;

        // Green hosted Context: set_display_host is the flip's production
        // entry point. Removing its activate_host_session call makes this red.
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        ctx.set_green_threading_mode_at_construction_for_test();
        assert_eq!(ctx.selection_phase(), SelectionPhase::Uninstalled);
        ctx.set_display_host(Box::new(RecordingClipboardHost::default()));
        assert_eq!(ctx.selection_phase(), SelectionPhase::Local);
        assert_eq!(installed(&ctx), SelectionInstaller::OwnedLocalMain);

        let set =
            super::super::builtin_neomacs_clipboard_set(&mut ctx, vec![Value::string("wire")]);
        let got = super::super::builtin_neomacs_clipboard_get(&mut ctx, vec![]);
        assert!(set.is_ok(), "the installed arm performs the clipboard set");
        match &got {
            Ok(value) => assert_eq!(value, &Value::string("wire"), "the host holds the text"),
            Err(_) => panic!("the installed arm reads the attached host"),
        }

        // The same calls on a serial Context with an identical host return the
        // same values; the direct bodies are the serial lowering.
        let _parked_ctx = ctx.park_for_test();
        // `Context::new` is Green since S3, and a Green hosted world activates
        // the owned-local arm, so the serial arm must be built explicitly or
        // this comparison is OwnedLocalMain vs OwnedLocalMain (vacuous).
        let mut serial = Context::new_with_threading(
            crate::emacs_core::eval::ThreadingMode::Sim,
            crate::test_utils::unit_runtime(),
        );
        serial.set_display_host(Box::new(RecordingClipboardHost::default()));
        assert_eq!(
            serial.selection_phase(),
            SelectionPhase::Uninstalled,
            "the serial arm must be built Sim (Green hosted activates the owned-local arm)"
        );
        let serial_set =
            super::super::builtin_neomacs_clipboard_set(&mut serial, vec![Value::string("wire")]);
        let serial_get = super::super::builtin_neomacs_clipboard_get(&mut serial, vec![]);
        assert_same_batch(set, serial_set);
        assert_same_batch(got, serial_get);

        // The simulated world must not activate (S3 pinned the Green runtime
        // as the default, so the non-activating arm is now explicit). The
        // one-authority-stays-untaken assertion lives in
        // activation_owner::tests::sim_mode_hosted_stays_uninstalled, where
        // the eval-scoped take accessor is nameable.
        drop(serial);
        let mut sim_mode = Context::new_with_threading(
            crate::emacs_core::eval::ThreadingMode::Sim,
            crate::test_utils::unit_runtime(),
        );
        sim_mode.set_display_host(Box::new(RecordingClipboardHost::default()));
        assert_eq!(sim_mode.selection_phase(), SelectionPhase::Uninstalled);
    }

    #[test]
    fn owned_lowering_matches_the_serial_lowering() {
        let heap = neovm_value::tagged::gc::TestHeap::new();
        let clear_heap = heap.root();
        // Same uninstall as the populated-cache row: the fixture is only the
        // pointer the trailing clear matches, not a live Context.
        // SAFETY: standalone `TestHeap` fixture cleared before `run_owned_against_serial`.
        unsafe { neovm_value::tagged::gc::clear_tagged_heap_if_installed(&heap) };
        run_owned_against_serial(
            SelectionOp::ClipboardSet,
            vec![Value::symbol("clip")],
            prime_nothing,
        );
        run_owned_against_serial(SelectionOp::ClipboardGet, vec![], prime_clipboard);
        run_owned_against_serial(
            SelectionOp::PrimarySet,
            vec![Value::symbol("prim")],
            prime_nothing,
        );
        run_owned_against_serial(SelectionOp::PrimaryGet, vec![], prime_primary);
        run_owned_against_serial(SelectionOp::PrimaryOwner, vec![], prime_primary);
        // SAFETY: teardown of standalone `TestHeap` fixture.
        unsafe { neovm_value::tagged::gc::clear_tagged_heap_root_if_installed(clear_heap) };
    }
}

/// Cut-4b red rows. A hosted Green worker must reach main's display host;
/// today `installed` returns `InlineSerialMain` for every worker (its
/// per-owner phase is `Uninstalled`), the worker finds no `display_host`, and
/// the direct body writes the worker's TLS cache instead. These rows fail on
/// that tip and pass once the routed boundary is installed.
#[cfg(test)]
mod cut4b {
    use super::super::{
        builtin_neomacs_clipboard_get, builtin_neomacs_clipboard_set,
        builtin_neomacs_primary_selection_get, builtin_neomacs_primary_selection_owner,
        builtin_neomacs_primary_selection_set,
    };
    use crate::emacs_core::eval::{Context, ThreadingMode};
    use crate::emacs_core::print::print_value;
    use neomacs_display_protocol::{ForeignSelectionEncoding, SelectionOwner, SelectionValue};
    use neovm_value::value::Value;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Default)]
    struct ClipboardState {
        clipboard: Option<String>,
        primary: Option<String>,
        owner: Option<SelectionOwner>,
        fail: Option<String>,
    }

    #[derive(Clone, Default)]
    struct SharedClipboardHost {
        state: Rc<RefCell<ClipboardState>>,
    }

    impl crate::emacs_core::eval::protocol::DisplayHost for SharedClipboardHost {
        fn realize_gui_frame(
            &mut self,
            _request: crate::emacs_core::eval::GuiFrameHostRequest,
        ) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(
            &mut self,
            _request: crate::emacs_core::eval::GuiFrameHostRequest,
        ) -> Result<(), String> {
            Ok(())
        }

        fn set_clipboard_text(&mut self, text: Option<&str>) -> Result<(), String> {
            if let Some(error) = self.state.borrow().fail.clone() {
                return Err(error);
            }
            self.state.borrow_mut().clipboard = text.map(str::to_owned);
            Ok(())
        }

        fn clipboard_text(&mut self) -> Result<Option<SelectionValue>, String> {
            if let Some(error) = self.state.borrow().fail.clone() {
                return Err(error);
            }
            Ok(self
                .state
                .borrow()
                .clipboard
                .clone()
                .map(SelectionValue::Decoded))
        }

        fn set_primary_selection_text(&mut self, text: Option<&str>) -> Result<(), String> {
            if let Some(error) = self.state.borrow().fail.clone() {
                return Err(error);
            }
            self.state.borrow_mut().primary = text.map(str::to_owned);
            Ok(())
        }

        fn primary_selection_text(&mut self) -> Result<Option<SelectionValue>, String> {
            if let Some(error) = self.state.borrow().fail.clone() {
                return Err(error);
            }
            Ok(self
                .state
                .borrow()
                .primary
                .clone()
                .map(SelectionValue::Decoded))
        }

        fn primary_selection_owner(&mut self) -> Result<SelectionOwner, String> {
            if let Some(error) = self.state.borrow().fail.clone() {
                return Err(error);
            }
            Ok(self.state.borrow().owner.unwrap_or(SelectionOwner::None))
        }
    }

    /// A real Green runtime, then a host attached (so the C4c refusal is not
    /// hit), then Lisp runs as main. The worker is a real owner carrier.
    fn hosted_green_context() -> (Context, Rc<RefCell<ClipboardState>>) {
        let mut ctx =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        ctx.start_green_threads().expect("green runtime starts");
        let state = Rc::new(RefCell::new(ClipboardState::default()));
        ctx.set_display_host(Box::new(SharedClipboardHost {
            state: Rc::clone(&state),
        }));
        (ctx, state)
    }

    fn worker(form: &str) -> String {
        format!("(thread-join (make-thread (lambda () {form})))")
    }

    fn serial_context() -> (Context, Rc<RefCell<ClipboardState>>) {
        // Built Sim on purpose: `Context::new` is Green since S3, and every
        // cut-4b equivalence row compares the routed Green arm against this
        // one — a Green context here would compare Routed with OwnedLocalMain.
        let mut ctx =
            Context::new_with_threading(ThreadingMode::Sim, crate::test_utils::unit_runtime());
        let state = Rc::new(RefCell::new(ClipboardState::default()));
        ctx.set_display_host(Box::new(SharedClipboardHost {
            state: Rc::clone(&state),
        }));
        assert_eq!(
            ctx.selection_phase(),
            crate::emacs_core::eval::activation::SelectionPhase::Uninstalled,
            "the serial arm must not activate a hosted selection phase"
        );
        (ctx, state)
    }

    /// Print one case's outcome and the host state it left, so the serial and
    /// routed lowerings are compared on both the Lisp answer and the effect.
    fn case_result(
        ctx: &mut Context,
        state: &Rc<RefCell<ClipboardState>>,
        expr: &str,
        fail: Option<&str>,
        owner: Option<SelectionOwner>,
        routed: bool,
    ) -> String {
        *state.borrow_mut() = ClipboardState {
            fail: fail.map(str::to_owned),
            owner,
            ..ClipboardState::default()
        };
        let guarded = format!("(condition-case e {expr} (error (list 'caught (car e) (cdr e))))");
        let form = if routed { worker(&guarded) } else { guarded };
        let out = ctx.eval_str(&form).expect("selection case evaluates");
        let state = state.borrow();
        format!(
            "{}|{:?}|{:?}|{:?}",
            print_value(&out),
            state.clipboard,
            state.primary,
            state.owner.map(|owner| format!("{owner:?}")),
        )
    }

    #[test]
    fn routed_worker_set_reaches_the_main_host() {
        let (mut ctx, state) = hosted_green_context();
        let out = ctx
            .eval_str(&worker(r#"(neomacs-clipboard-set "routed")"#))
            .expect("worker set");
        assert_eq!(out, Value::NIL);
        assert_eq!(
            state.borrow().clipboard.as_deref(),
            Some("routed"),
            "the main host must receive the worker's clipboard set"
        );
    }

    #[test]
    fn routed_worker_get_reads_the_main_host() {
        let (mut ctx, state) = hosted_green_context();
        ctx.eval_str(r#"(neomacs-clipboard-set "p")"#)
            .expect("prime the host");
        assert_eq!(state.borrow().clipboard.as_deref(), Some("p"));
        let out = ctx
            .eval_str(&worker("(neomacs-clipboard-get)"))
            .expect("worker get");
        assert_eq!(out, Value::string("p"));
    }

    #[test]
    fn routed_worker_primary_reaches_the_main_host() {
        let (mut ctx, state) = hosted_green_context();
        ctx.eval_str(r#"(neomacs-primary-selection-set "prim")"#)
            .expect("prime primary");
        assert_eq!(state.borrow().primary.as_deref(), Some("prim"));
        let out = ctx
            .eval_str(&worker("(neomacs-primary-selection-get)"))
            .expect("worker primary get");
        assert_eq!(out, Value::string("prim"));
    }

    #[test]
    fn routed_worker_owner_reports_the_main_host_owner() {
        let (mut ctx, state) = hosted_green_context();
        for (owner, symbol) in [
            (SelectionOwner::ThisProcess, "this-process"),
            (SelectionOwner::OtherProcess, "other-process"),
            (SelectionOwner::None, "none"),
            (SelectionOwner::Unknown, "unknown"),
        ] {
            state.borrow_mut().owner = Some(owner);
            let out = ctx
                .eval_str(&worker("(neomacs-primary-selection-owner)"))
                .expect("worker owner");
            assert_eq!(out, Value::symbol(symbol));
        }
    }

    #[test]
    fn routed_worker_host_error_is_the_direct_body_signal() {
        let (mut ctx, state) = hosted_green_context();
        state.borrow_mut().fail = Some("boom".to_string());
        let form = worker(
            r#"(condition-case e (neomacs-clipboard-set "x") (error (list 'caught (car e) (cdr e))))"#,
        );
        let out = ctx.eval_str(&form).expect("worker error");
        assert_eq!(print_value(&out), "(caught error (\"boom\"))");
    }

    #[test]
    fn serial_main_host_calls_still_work_in_the_same_session() {
        let (mut ctx, state) = hosted_green_context();
        builtin_neomacs_clipboard_set(&mut ctx, vec![Value::string("main")]).unwrap();
        assert_eq!(state.borrow().clipboard.as_deref(), Some("main"));
        let got = builtin_neomacs_clipboard_get(&mut ctx, vec![]).unwrap();
        assert_eq!(got, Value::string("main"));
        builtin_neomacs_primary_selection_set(&mut ctx, vec![Value::string("pmain")]).unwrap();
        assert_eq!(state.borrow().primary.as_deref(), Some("pmain"));
        let got = builtin_neomacs_primary_selection_get(&mut ctx, vec![]).unwrap();
        assert_eq!(got, Value::string("pmain"));
        let owner = builtin_neomacs_primary_selection_owner(&mut ctx, vec![]).unwrap();
        assert_eq!(print_value(&owner), "none");
    }

    #[test]
    fn selector_matrix_on_real_owners() {
        use super::{SelectionInstaller, installed};
        use crate::emacs_core::eval::activation::ActivationAuthority;

        // Build every non-Green Context before the Green runtime starts: a
        // Context constructed afterwards would register subrs after the
        // runtime captured the tables (bootstrap's debug assertion).
        let serial = Context::new(crate::test_utils::unit_runtime());
        assert_eq!(installed(&serial), SelectionInstaller::InlineSerialMain);

        drop(serial);
        let mut routed = Context::new(crate::test_utils::unit_runtime());
        routed
            .activate_selection_routed(&ActivationAuthority::mint_for_test())
            .unwrap();
        assert_eq!(installed(&routed), SelectionInstaller::OwnedRoutedWorker);

        drop(routed);
        let (hosted, _state) = hosted_green_context();
        assert_eq!(installed(&hosted), SelectionInstaller::OwnedLocalMain);
    }

    #[test]
    fn unhosted_green_worker_keeps_the_thread_local_cache() {
        let mut ctx =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        ctx.start_green_threads().expect("green runtime starts");
        let out = ctx
            .eval_str(&worker(
                r#"(progn (neomacs-clipboard-set "cache") (neomacs-clipboard-get))"#,
            ))
            .expect("worker cache round-trip");
        assert_eq!(out, Value::string("cache"));
        // No host was attached: the worker used its own cache and the World
        // is not marked hosted. The serial default is unchanged.
        assert!(!ctx.in_hosted_green_session());
    }

    /// GNU's x-own-selection-internal does not release the global lock, so no
    /// other Lisp thread may run between the routed request and its reply.
    /// Worker B is runnable from creation; if the service hop yields to it,
    /// A reads 2 instead of 1. Run many interleavings.
    #[test]
    fn routed_selection_adds_no_worker_scheduling_point() {
        let (mut ctx, _state) = hosted_green_context();
        let form = r#"
(progn
  (setq c4b-atomic-x 0)
  ;; A is queued first, so it runs first while B waits in the ready queue.
  ;; If the routed hop yields, B runs between A's setq and A's read.
  (let ((a (make-thread (lambda ()
                          (setq c4b-atomic-x 1)
                          (neomacs-clipboard-set "atomic")
                          c4b-atomic-x))))
    (let ((b (make-thread (lambda () (setq c4b-atomic-x 2)))))
      (let ((result (thread-join a)))
        (thread-join b)
        result))))
"#;
        for iteration in 0..50 {
            let out = ctx.eval_str(form).expect("atomicity iteration");
            assert_eq!(
                out,
                Value::fixnum(1),
                "another Lisp thread ran inside the routed set (iteration {iteration})"
            );
        }
    }

    #[test]
    fn routed_and_serial_lowerings_agree_on_every_entry() {
        use crate::host_effect::selection::SelectionRequest;

        let (serial, serial_state) = serial_context();
        let mut parked_serial = serial.park_for_test();
        let (routed, routed_state) = hosted_green_context();
        let mut parked_routed = routed.park_for_test();

        let mut cases: Vec<(String, Option<&str>, Option<SelectionOwner>)> = Vec::new();
        for input in ["nil", "\"ascii\"", "\"λμ\"", "'sym", "42", "'(a b)"] {
            cases.push((format!("(neomacs-clipboard-set {input})"), None, None));
            cases.push((
                format!("(neomacs-primary-selection-set {input})"),
                None,
                None,
            ));
        }
        for expr in [
            "(neomacs-clipboard-get)",
            "(neomacs-primary-selection-get)",
            "(progn (neomacs-clipboard-set \"seeded\") (neomacs-clipboard-get))",
            "(progn (neomacs-primary-selection-set \"pseeded\") (neomacs-primary-selection-get))",
            "(neomacs-clipboard-get 1)",
            "(neomacs-primary-selection-get 1)",
            "(neomacs-primary-selection-owner)",
            "(neomacs-primary-selection-owner 1)",
        ] {
            cases.push((expr.to_string(), None, Some(SelectionOwner::ThisProcess)));
        }
        for expr in [
            "(neomacs-clipboard-set \"x\")",
            "(neomacs-primary-selection-set \"x\")",
            "(neomacs-clipboard-get)",
            "(neomacs-primary-selection-get)",
            "(neomacs-primary-selection-owner)",
        ] {
            cases.push((
                expr.to_string(),
                Some("boom"),
                Some(SelectionOwner::ThisProcess),
            ));
        }

        for (expr, fail, owner) in cases {
            let mut serial = parked_serial.resume_for_test().expect("resume serial");
            let left = case_result(&mut serial, &serial_state, &expr, fail, owner, false);
            parked_serial = serial.park_for_test();
            let mut routed = parked_routed.resume_for_test().expect("resume routed");
            let right = case_result(&mut routed, &routed_state, &expr, fail, owner, true);
            parked_routed = routed.park_for_test();
            assert_eq!(left, right, "serial and routed disagree on {expr}");
        }

        // The variant list is total: a sixth entry fails to compile here.
        fn describe(request: SelectionRequest) -> &'static str {
            match request {
                SelectionRequest::ClipboardSet(_) => "clipboard-set",
                SelectionRequest::ClipboardGet => "clipboard-get",
                SelectionRequest::PrimarySet(_) => "primary-set",
                SelectionRequest::PrimaryGet => "primary-get",
                SelectionRequest::PrimaryOwner => "primary-owner",
                SelectionRequest::SelectionGet { .. } => "selection-get",
                SelectionRequest::SelectionSet { .. } => "selection-set",
                SelectionRequest::SelectionExists { .. } => "selection-exists",
                SelectionRequest::SelectionOwner { .. } => "selection-owner",
            }
        }
        let all = [
            SelectionRequest::ClipboardSet(None),
            SelectionRequest::ClipboardGet,
            SelectionRequest::PrimarySet(None),
            SelectionRequest::PrimaryGet,
            SelectionRequest::PrimaryOwner,
            SelectionRequest::SelectionGet {
                selection: crate::host_effect::contracts::SelectionNameReply::Clipboard,
                query: crate::host_effect::contracts::SelectionQueryReply::Targets,
            },
            SelectionRequest::SelectionSet {
                selection: crate::host_effect::contracts::SelectionNameReply::Clipboard,
                offer: None,
            },
            SelectionRequest::SelectionExists {
                selection: crate::host_effect::contracts::SelectionNameReply::Clipboard,
            },
            SelectionRequest::SelectionOwner {
                selection: crate::host_effect::contracts::SelectionNameReply::Clipboard,
            },
        ];
        let described: Vec<_> = all.into_iter().map(describe).collect();
        assert_eq!(
            described,
            vec![
                "clipboard-set",
                "clipboard-get",
                "primary-set",
                "primary-get",
                "primary-owner",
                "selection-get",
                "selection-set",
                "selection-exists",
                "selection-owner",
            ]
        );
        assert_eq!(super::SERIAL_CLIPBOARD_ENTRIES.len(), described.len());
    }

    #[test]
    fn selection_value_to_lisp_marks_foreign_bytes_and_keeps_local_multibyte() {
        let _ctx = Context::new(crate::test_utils::unit_runtime());

        let local_ascii = super::super::selection_value_to_lisp(SelectionValue::Decoded(
            "a\r\nb\r\n".to_string(),
        ));
        let local_ascii_str = local_ascii.as_lisp_string().expect("local ascii string");
        assert_eq!(local_ascii_str.as_bytes(), b"a\r\nb\r\n");
        assert!(
            neovm_value::value::get_string_text_properties_table_for_value(local_ascii).is_none(),
            "own ASCII selections must not carry foreign-selection"
        );

        let local_utf8 = super::super::selection_value_to_lisp(SelectionValue::Decoded(
            "h\u{00e9}llo\r\n".to_string(),
        ));
        let local_utf8_str = local_utf8.as_lisp_string().expect("local utf8 string");
        assert!(
            local_utf8_str.is_multibyte(),
            "own non-ASCII selections stay multibyte"
        );
        assert_eq!(local_utf8_str.as_bytes(), "h\u{00e9}llo\r\n".as_bytes());
        assert!(
            neovm_value::value::get_string_text_properties_table_for_value(local_utf8).is_none(),
            "own non-ASCII selections must not carry foreign-selection"
        );

        let foreign_utf8 = super::super::selection_value_to_lisp(SelectionValue::foreign_utf8(
            "h\u{00e9}llo\r\n".as_bytes().to_vec(),
        ));
        let utf8_str = foreign_utf8.as_lisp_string().expect("foreign utf8 string");
        assert!(
            !utf8_str.is_multibyte(),
            "foreign UTF-8 selections are raw unibyte bytes for Lisp decoding"
        );
        assert_eq!(utf8_str.as_bytes(), "h\u{00e9}llo\r\n".as_bytes());
        let utf8_props =
            neovm_value::value::get_string_text_properties_table_for_value(foreign_utf8)
                .expect("foreign utf8 properties");
        assert_eq!(
            utf8_props.get_property_at_char_pos(
                neovm_edit::buffer::CharPos0::new(0),
                Value::symbol("foreign-selection")
            ),
            Some(Value::symbol("UTF8_STRING"))
        );

        let foreign_string =
            super::super::selection_value_to_lisp(SelectionValue::foreign_string(vec![
                b'a', b'\r', 0xe9,
            ]));
        let string_str = foreign_string
            .as_lisp_string()
            .expect("foreign string value");
        assert!(!string_str.is_multibyte());
        assert_eq!(string_str.as_bytes(), &[b'a', b'\r', 0xe9]);
        let string_props =
            neovm_value::value::get_string_text_properties_table_for_value(foreign_string)
                .expect("foreign string properties");
        assert_eq!(
            string_props.get_property_at_char_pos(
                neovm_edit::buffer::CharPos0::new(0),
                Value::symbol("foreign-selection")
            ),
            Some(Value::symbol("STRING"))
        );

        let foreign_empty =
            super::super::selection_value_to_lisp(SelectionValue::foreign_utf8(Vec::new()));
        let empty_str = foreign_empty
            .as_lisp_string()
            .expect("empty foreign string");
        assert!(!empty_str.is_multibyte());
        assert!(empty_str.as_bytes().is_empty());
    }

    #[test]
    fn selection_value_to_lisp_handles_typed_wire_variants() {
        let _ctx = Context::new(crate::test_utils::unit_runtime());
        use neomacs_display_protocol::{AtomName, SelectionBytes, SelectionData, SelectionValue};

        let atoms = super::super::selection_value_to_lisp(SelectionValue::Data(
            SelectionData::Atoms(vec![
                AtomName::new("image/png").unwrap(),
                AtomName::new("text/html").unwrap(),
            ]),
        ));
        let atoms_slice = atoms.as_vector_data().expect("atom vector");
        assert_eq!(atoms_slice.len(), 2);
        let atoms_vec = atoms_slice.to_vec();
        assert_eq!(
            atoms_vec[0],
            Value::from_sym_id(neovm_value::intern::intern("image/png"))
        );
        assert_eq!(
            atoms_vec[1],
            Value::from_sym_id(neovm_value::intern::intern("text/html"))
        );

        let compound = super::super::selection_value_to_lisp(SelectionValue::Foreign {
            data: SelectionData::Bytes(SelectionBytes::new(&b"x"[..])),
            encoding: ForeignSelectionEncoding::CompoundText,
        });
        let props = neovm_value::value::get_string_text_properties_table_for_value(compound)
            .expect("foreign compound text properties");
        assert_eq!(
            props.get_property_at_char_pos(
                neovm_edit::buffer::CharPos0::new(0),
                Value::symbol("foreign-selection"),
            ),
            Some(Value::symbol("COMPOUND_TEXT")),
        );

        let int_value =
            super::super::selection_value_to_lisp(SelectionValue::Data(SelectionData::Int32(-7)));
        assert_eq!(int_value, Value::fixnum(-7));
        let null = super::super::selection_value_to_lisp(SelectionValue::Data(SelectionData::Null));
        assert_eq!(null, Value::symbol("NULL"));
    }

    #[test]
    fn selection_set_request_encodes_binary_targets_and_type_overrides() {
        let ctx = Context::new(crate::test_utils::unit_runtime());
        let png = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
            0, 137, 80, 78, 71,
        ]));
        let offer = Value::list(vec![
            Value::cons(Value::symbol("image/png"), png),
            Value::cons(
                Value::symbol("LENGTH"),
                Value::cons(Value::symbol("INTEGER"), Value::fixnum(0x1_0000)),
            ),
        ]);
        let request =
            super::super::host_selection_set_request(&ctx, &[Value::symbol("CLIPBOARD"), offer])
                .expect("binary selection offer converts");
        let crate::host_effect::contracts::SelectionRequest::SelectionSet {
            selection,
            offer: Some(offer),
        } = request
        else {
            panic!("expected SelectionSet request");
        };
        assert_eq!(
            selection,
            crate::host_effect::contracts::SelectionNameReply::Clipboard
        );
        assert_eq!(offer.entries.len(), 2);
        assert_eq!(offer.entries[0].advertised, "image/png");
        assert_eq!(offer.entries[0].wire_type, None);
        assert_eq!(
            offer.entries[0].data,
            crate::host_effect::contracts::SelectionDataReply::Bytes(vec![0, 137, 80, 78, 71])
        );
        assert_eq!(offer.entries[1].advertised, "LENGTH");
        assert_eq!(offer.entries[1].wire_type.as_deref(), Some("INTEGER"));
        assert_eq!(
            offer.entries[1].data,
            crate::host_effect::contracts::SelectionDataReply::Int32(65536)
        );

        let multibyte = Value::string("h\u{00e9}llo");
        let err = super::super::host_selection_set_request(
            &ctx,
            &[
                Value::symbol("CLIPBOARD"),
                Value::list(vec![Value::cons(Value::symbol("UTF8_STRING"), multibyte)]),
            ],
        )
        .expect_err("multibyte string without pre-encoding is rejected like GNU");
        let err = err.as_signal().expect("signal");
        assert!(err.data.iter().any(|value| {
            value
                .as_lisp_string()
                .and_then(|s| s.as_utf8_str())
                .is_some_and(|text| text.contains("Non-ASCII string"))
        }));
    }

    #[test]
    fn selection_set_request_encodes_default_numeric_cons_vectors() {
        let ctx = Context::new(crate::test_utils::unit_runtime());
        let span = Value::cons(
            Value::symbol("SPAN"),
            Value::vector(vec![
                Value::cons(Value::fixnum(0), Value::fixnum(0)),
                Value::cons(Value::fixnum(0), Value::fixnum(2)),
            ]),
        );
        let offer = Value::list(vec![Value::cons(Value::symbol("CHARACTER_POSITION"), span)]);
        let request =
            super::super::host_selection_set_request(&ctx, &[Value::symbol("CLIPBOARD"), offer])
                .expect("numeric cons vector converts");
        let crate::host_effect::contracts::SelectionRequest::SelectionSet {
            offer: Some(offer),
            ..
        } = request
        else {
            panic!("expected SelectionSet request");
        };
        assert_eq!(offer.entries[0].advertised, "CHARACTER_POSITION");
        assert_eq!(offer.entries[0].wire_type.as_deref(), Some("SPAN"));
        assert_eq!(
            offer.entries[0].data,
            crate::host_effect::contracts::SelectionDataReply::Int32List(vec![0, 2])
        );
    }

    #[test]
    fn selection_set_request_rejects_circular_offer_lists() {
        let ctx = Context::new(crate::test_utils::unit_runtime());
        let entry = Value::cons(Value::symbol("UTF8_STRING"), Value::string("a"));
        let offer = Value::cons(entry, Value::NIL);
        offer.set_cdr(offer);
        let err =
            super::super::host_selection_set_request(&ctx, &[Value::symbol("CLIPBOARD"), offer])
                .expect_err("circular offer must be rejected");
        let err = err.as_signal().expect("signal");
        assert_eq!(err.symbol, neovm_value::intern::intern("circular-list"));
    }

    #[test]
    fn host_selection_targets_reply_is_always_a_vector() {
        let _ctx = Context::new(crate::test_utils::unit_runtime());
        let empty = crate::host_effect::selection::SelectionHostReply::Selection(
            crate::host_effect::selection::SelectionQueryHostReply::Targets(Vec::new()),
        );
        let value =
            super::super::host_selection_reply_to_lisp(&empty).expect("empty targets converts");
        assert!(value.is_vector());
        assert_eq!(value.as_vector_data().expect("vector").len(), 0);

        let one = crate::host_effect::selection::SelectionHostReply::Selection(
            crate::host_effect::selection::SelectionQueryHostReply::Targets(vec![
                "image/png".to_owned(),
            ]),
        );
        let value = super::super::host_selection_reply_to_lisp(&one).expect("one target converts");
        assert!(value.is_vector());
        assert_eq!(
            value.as_vector_data().expect("vector").to_vec()[0],
            Value::from_sym_id(neovm_value::intern::intern("image/png"))
        );
    }
}
