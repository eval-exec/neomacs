//! GNU's `dsafe_eval` policy at the mode-line Lisp boundary.
//!
//! | Knob | Default | Effect |
//! | --- | --- | --- |
//! | `NEOVM_MODE_LINE_FLOW` | on | Catch/log signals inside safe `:eval`, propagate other exits after restoring display scopes (GNU `dsafe_eval`). `=off` restores the old swallow-every-exit walk. |

use super::*;
use crate::window::DisplayFrameManagerExt;
use neovm_eval::emacs_core::builtins::misc_pure::LogDiagnostic;
use neovm_value::error::FlowKind;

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
    // GNU `dsafe_eval` (`src/xdisp.c:3169-3173`) calls the current `eval`
    // function with lexical argument t.
    eval.dsafe_call(
        true,
        Value::from_sym_id(ModeLineSymbol::Eval.id()),
        vec![*form, Value::T],
    )
}

/// GNU protects the `set-text-properties` call on a mode-line string with
/// `dsafe_eval_handler` directly (`src/xdisp.c:28484-28491`), so the log lists
/// the four arguments without a function name. Other exits propagate.
#[cold]
#[inline(never)]
pub(super) fn mute_text_property_error(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    arguments: &[Value],
    exit: Flow,
) -> Result<(), Flow> {
    match exit.into_kind() {
        FlowKind::Signal(data) => {
            let error = neovm_value::error::make_signal_binding_value(&data);
            eval.log_diagnostic(LogDiagnostic::DuringRedisplay {
                call: Value::list(arguments.to_vec()),
                error,
            })
        }
        other => Err(Flow::from_kind(other)),
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn split_eval_result(form: &Value, result: EvalResult) -> EvalResult {
    use neovm_value::error::FlowResultExt;
    if !enabled() || result.is_ok() {
        return result;
    }
    match result.kinded() {
        Err(FlowKind::Signal(data)) => {
            // The compatibility seam has no mutable Context for *Messages*.
            tracing::debug!(
                form = %neovm_eval::emacs_core::print::diagnostic_value(form),
                ?data,
                "error during redisplay"
            );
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
