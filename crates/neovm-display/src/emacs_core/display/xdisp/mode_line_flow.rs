//! GNU's `dsafe_eval` policy at the mode-line Lisp boundary.
//!
//! | Knob | Default | Effect |
//! | --- | --- | --- |
//! | `NEOVM_MODE_LINE_FLOW` | on | Catch/log signals inside safe `:eval`, propagate other exits after restoring display scopes (GNU `dsafe_eval`). `=off` restores the old swallow-every-exit walk. |

use super::*;
use crate::window::DisplayFrameExt;
use crate::window::DisplayFrameManagerExt;
use neovm_edit::emacs_core::edit_host::EditHost;
use neovm_eval::emacs_core::eval::{ConditionFrame, ResumeTarget};
use neovm_value::error::{FlowKind, FlowResultExt};

/// Immutable process configuration; shared by mutators, contains no Lisp state.
#[inline]
pub(super) fn enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        !std::env::var("NEOVM_MODE_LINE_FLOW").is_ok_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            )
        })
    })
}

pub(super) fn eval_form(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    form: &Value,
) -> EvalResult {
    if !enabled() {
        return Ok(eval.eval_value(form).unwrap_or(Value::NIL));
    }
    // GNU `dsafe__call` (`src/xdisp.c:3118-3119`): short-circuit to `nil`
    // before binding when `inhibit-eval-during-redisplay` is non-nil.
    static INHIBIT_EVAL_DURING_REDISPLAY: neovm_value::intern::WellKnown =
        neovm_value::intern::WellKnown::InhibitEvalDuringRedisplay;
    if eval
        .visible_variable_value_or_nil_by_id(INHIBIT_EVAL_DURING_REDISPLAY.id())
        .is_truthy()
    {
        return Ok(Value::NIL);
    }
    // GNU xdisp.c dsafe__call binds these before installing its Qt condition
    // handler, even for Fformat_mode_line. Binding failures stay outside it.
    let count = eval.specpdl().len();
    eval.try_specbind_or_unwind_to(count, ModeLineSymbol::InhibitRedisplay.id(), Value::T)?;
    eval.try_specbind_or_unwind_to(count, ModeLineSymbol::InhibitQuit.id(), Value::T)?;
    let redisplay_counter_before = eval.gnu_redisplay_counter();
    let condition_stack_base = eval.condition_stack_len();
    eval.push_condition_frame(ConditionFrame::ConditionCase {
        conditions: Value::T,
        resume: ResumeTarget::InterpreterConditionCase {
            handler_index: 0,
            condition_stack_base,
        },
    });
    // dsafe_eval calls the current `eval` function with lexical argument t.
    // The internal handler blocks outer handler-bind callbacks and ordinary
    // debugger entry; debug-on-signal retains GNU's explicit override.
    let result = eval.funcall_general(
        Value::from_sym_id(ModeLineSymbol::Eval.id()),
        vec![*form, Value::T],
    );
    eval.truncate_condition_stack(condition_stack_base);
    let result = if result.is_err() {
        handle_error(eval, form, result)
    } else {
        result
    };
    // GNU `dsafe__call` (`src/xdisp.c:3132-3136`): abort to `top-level` if a
    // nested redisplay advanced `redisplay_counter`, before unbinding.
    let result = if result.is_ok() && eval.gnu_redisplay_counter() != redisplay_counter_before {
        Err(Flow::throw_with_symbols(
            Value::symbol("top-level"),
            Value::NIL,
            eval.symbol_mode(),
        ))
    } else {
        result
    };
    // GNU removes the internal handler before logging, then unbinds the safe
    // call's bindings. Signals from that outer unwind must still propagate.
    eval.unbind_to_with_result(count, result)
}

#[cold]
#[inline(never)]
pub(super) fn handle_error(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    form: &Value,
    result: EvalResult,
) -> EvalResult {
    match result.kinded() {
        Err(FlowKind::Signal(data)) => {
            // GNU `dsafe_eval_handler` (xdisp.c:3099-3103):
            // add_to_log ("Error during redisplay: %S signaled %S",
            //             Flist (nargs, args), arg).
            // vadd_to_log formats through Fformat_message; `%S` is
            // prin1-to-string, whose `print_prepare` binds
            // `print-escape-nonascii` for the multibyte *Messages* target.
            // Building the line with the Lisp formatter preserves that, so a
            // unibyte datum is escaped ("\377A\310") rather than lossily
            // decoded, and the result stays a Lisp string to the sink.
            let call = Value::list(vec![Value::symbol("eval"), *form, Value::T]);
            let signaled = if let Some(raw) = data.raw_data {
                Value::cons(Value::from_sym_id(data.symbol), raw)
            } else {
                let mut items = Vec::with_capacity(1 + data.data.len());
                items.push(Value::from_sym_id(data.symbol));
                items.extend(data.data.iter().copied());
                Value::list(items)
            };
            if let Ok(formatted) =
                neovm_eval::emacs_core::builtins::strings::builtin_format_message_slice(
                    eval,
                    &[
                        Value::string("Error during redisplay: %S signaled %S"),
                        call,
                        signaled,
                    ],
                )
            {
                if let Some(text) = eval.lisp_string(formatted).cloned() {
                    eval.add_to_log_lisp_string(&text);
                }
            }
            tracing::debug!("{}", redisplay_error_for_log(form, &data));
            Ok(Value::NIL)
        }
        other => other.map_err(Flow::from_kind),
    }
}

/// Bounded tracing line for the same redisplay error. Does not call the Lisp printer.
#[cold]
#[inline(never)]
fn redisplay_error_for_log(form: &Value, data: &neovm_value::error::SignalData) -> String {
    use neovm_eval::emacs_core::print::diagnostic_repr;
    use neovm_value::intern::format_symbol_name_for_diagnostic;
    const MAX_DATA: usize = 8;
    let more = data.data.len() > MAX_DATA;
    let mut payload = data
        .data
        .iter()
        .take(MAX_DATA)
        .map(|value| diagnostic_repr(value).to_string())
        .collect::<Vec<_>>()
        .join(" ");
    if more {
        if !payload.is_empty() {
            payload.push(' ');
        }
        payload.push_str("...");
    }
    format!(
        "Error during redisplay: (eval {} t) signaled ({} {})",
        diagnostic_repr(form),
        format_symbol_name_for_diagnostic(data.symbol),
        payload
    )
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn split_eval_result(form: &Value, result: EvalResult) -> EvalResult {
    if !enabled() || result.is_ok() {
        return result;
    }
    match result.kinded() {
        Err(FlowKind::Signal(data)) => {
            // The compatibility seam has no mutable Context for *Messages*.
            tracing::debug!("{}", redisplay_error_for_log(form, &data));
            Ok(Value::NIL)
        }
        other => other.map_err(Flow::from_kind),
    }
}

#[cold]
#[inline(never)]
pub(super) fn handle_display_error(eval: &mut neovm_eval::emacs_core::eval::Context, flow: Flow) {
    // dsafe__call's bindings and outer unwind are outside its Qt handler.
    // GNU's enclosing redisplay handler catches only the `error` family;
    // quit and other non-error conditions must escape just like throws.
    let propagate = enabled()
        && flow.as_signal().is_none_or(|data| {
            !neovm_value::errors::signal_matches_condition_value_sym(
                &eval.obarray(),
                data.symbol,
                &Value::symbol("error"),
                eval.symbol_mode(),
            )
        });
    if propagate {
        eval.defer_mode_line_display_flow(flow);
    } else {
        tracing::debug!("mode-line display failed: {flow:?}");
    }
}

/// Fformat_mode_line's window/point unwind data. Owned by one Context's
/// mutator for this call. Its marker is pinned to that Context's specpdl;
/// neither the selection token nor its Lisp state is shared between mutators.
pub(crate) struct FormatSelection {
    original_window: Option<WindowId>,
    target_selection: (Option<FrameId>, Option<(FrameId, WindowId)>),
    target_point: Option<(BufferId, EmacsBytePos)>,
    /// GNU's saved-point marker, rooted by `point_root` until restore.
    point_marker: Option<Value>,
    root_scope: neovm_eval::emacs_core::eval::SpecpdlRootScopeState,
    point_root: neovm_eval::emacs_core::eval::SpecpdlRootSlot,
    selection_changed: bool,
    evaluated: bool,
}

impl FormatSelection {
    pub(super) fn enter(
        eval: &mut neovm_eval::emacs_core::eval::Context,
        window: Option<&Value>,
    ) -> Result<Self, Flow> {
        let original_window = eval
            .frame_manager()
            .selected_frame()
            .map(|frame| frame.selected_window);
        let target = window
            .and_then(|value| value.as_window_id())
            .map(WindowId)
            .or(original_window);
        let original_frame = eval.frame_manager().selected_frame().map(|frame| frame.id);
        let target_frame = target
            .and_then(|wid| eval.frame_manager().find_window_frame_id(wid))
            .and_then(|fid| eval.frame_manager().get(fid));
        let target_selection = (
            original_frame,
            target_frame.map(|frame| (frame.id, frame.selected_window)),
        );
        let target_point = target_frame
            .and_then(|frame| frame.selected_window())
            .and_then(Window::buffer_id)
            .and_then(|bid| {
                eval.edit
                    .buffers
                    .get(bid)
                    .map(|buffer| (bid, buffer.point_emacs_byte_pos()))
            });
        if let Some(wid) = target.filter(|wid| Some(*wid) != original_window) {
            super::super::window_cmds::select_window(
                eval,
                wid,
                Value::T,
                crate::window::FrameFocusTracking::FollowSelection,
            )?;
        }
        let root_scope = eval.save_specpdl_roots();
        let point_root = eval.push_specpdl_root_slot(Value::NIL);
        Ok(Self {
            original_window,
            target_selection,
            target_point,
            point_marker: None,
            root_scope,
            point_root,
            selection_changed: target != original_window,
            evaluated: false,
        })
    }

    /// Pure elements cannot move point. Allocate GNU's saved-point marker only
    /// before the first Lisp evaluation, keeping non-evaluating walks cheap.
    pub(super) fn before_eval(&mut self, eval: &mut neovm_eval::emacs_core::eval::Context) {
        self.evaluated = true;
        if self.point_marker.is_some() {
            return;
        }
        if let Some((bid, point)) = self.target_point
            && let Some(buffer) = eval.edit.buffers.get(bid)
        {
            let position = buffer.emacs_byte_pos_to_lisp_char_pos(point);
            let marker = neovm_edit::emacs_core::marker::make_registered_buffer_marker(
                &mut eval.edit.buffers,
                bid,
                position,
                false,
            );
            if marker.is_marker() {
                eval.set_specpdl_root_slot(&self.point_root, marker);
                self.point_marker = Some(marker);
            }
        }
    }

    pub(super) fn restore(self, eval: &mut neovm_eval::emacs_core::eval::Context) {
        if !self.evaluated && !self.selection_changed {
            // The pure walker cannot move selection or point. Its caller
            // still restores the separately scoped current-buffer switch.
            eval.restore_specpdl_roots(self.root_scope);
            return;
        }
        let frame_before = eval.frame_manager().selected_frame().map(|frame| frame.id);
        eval.frame_manager_mut()
            .restore_selected_window_for_mode_line(self.target_selection);
        if let Some(wid) = self
            .original_window
            .filter(|wid| eval.frame_manager().is_live_window_id(*wid))
        {
            let selected = eval
                .frame_manager()
                .selected_frame()
                .map(|frame| frame.selected_window);
            let window_buffer = eval
                .frame_manager()
                .find_window_frame_id(wid)
                .and_then(|fid| eval.frame_manager().get(fid))
                .and_then(|frame| frame.find_window(wid))
                .and_then(Window::buffer_id);
            if selected != Some(wid) || eval.edit.buffers.current_buffer_id() != window_buffer {
                let _ = super::super::window_cmds::select_window(
                    eval,
                    wid,
                    Value::T,
                    crate::window::FrameFocusTracking::FollowSelection,
                );
            }
        }
        if frame_before != eval.frame_manager().selected_frame().map(|frame| frame.id) {
            eval.sync_keyboard_terminal_owner();
        }
        if let Some((bid, saved_point)) = self.target_point {
            let point = self
                .point_marker
                .as_ref()
                .and_then(|marker| marker.as_marker_data().map(|data| data.bytepos))
                .unwrap_or(saved_point);
            if let Some(buffer) = eval.edit.buffers.get_mut(bid) {
                buffer.goto_emacs_byte_pos(point);
            }
        }
        if let Some(marker) = self.point_marker {
            neovm_edit::emacs_core::marker::unchain_marker(&mut eval.edit.buffers, &marker);
        }
        eval.restore_specpdl_roots(self.root_scope);
    }
}
