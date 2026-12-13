//! Transactional evaluator context for frame-owned display Lisp.
//!
//! GNU redisplay temporarily makes the frame being redisplayed, its selected
//! window, and that window's buffer current while evaluating frame chrome.
//! Keep that policy at one non-mirror machinery seam so menu/tab/tool clients
//! cannot independently forget part of the dynamic context or its restoration.

use crate::window::DisplayFrameManagerExt;
use crate::window::{FrameId, WindowId};
use neovm_edit::buffer::BufferId;
use neovm_eval::emacs_core::eval::Context;
use neovm_value::error::Flow;

/// Stage-4 W5/E13 upper extension trait over the eval-owned type.
#[doc(hidden)]
pub trait DisplayEvaluationContextExt {
    fn with_frame_display_context<R>(
        &mut self,
        frame_id: FrameId,
        operation: impl FnOnce(&mut Self) -> R,
    ) -> Option<R>;

    fn with_frame_display_context_result<R>(
        &mut self,
        frame_id: FrameId,
        operation: impl FnOnce(&mut Self) -> Result<R, Flow>,
    ) -> Result<Option<R>, Flow>;
}

impl DisplayEvaluationContextExt for Context {
    /// Evaluate `operation` as the selected window of `frame_id`, then restore
    /// the caller's selected frame/window and current buffer.
    ///
    /// Returns `None` without running `operation` when the target frame,
    /// selected leaf, or its buffer is no longer live. Any Lisp cleanup signal
    /// raised while unwinding bindings pushed by `operation` (or overriding a
    /// deferred flow recorded by `operation`, per GNU `src/eval.c:1423-1460,
    /// 3940-3964`) is published via `defer_redisplay_hook_flow` instead of
    /// being swallowed.
    fn with_frame_display_context<R>(
        &mut self,
        frame_id: FrameId,
        operation: impl FnOnce(&mut Self) -> R,
    ) -> Option<R> {
        let had_prior_flow = self.redisplay_hook_flow_pending();
        let mut output = None;
        match run_with_frame_display_context(self, frame_id, |ctx| {
            output = Some(operation(ctx));
            if !had_prior_flow
                && let Some(deferred_flow) = ctx.take_deferred_redisplay_layout_flow()
            {
                return Err(deferred_flow);
            }
            Ok(())
        }) {
            Ok(Some(())) => output,
            Ok(None) => None,
            Err(winning_flow) => {
                self.defer_redisplay_hook_flow(winning_flow);
                output
            }
        }
    }

    /// Fallible counterpart of [`Self::with_frame_display_context`]: `Err(Flow)`
    /// returned by `operation` still unwinds `specpdl` through `finish` before
    /// restoring the caller's window selection and buffer, preserving the
    /// original flow unless a cleanup itself signals or throws (GNU
    /// `src/eval.c:1423-1460, 3940-3964`).
    fn with_frame_display_context_result<R>(
        &mut self,
        frame_id: FrameId,
        operation: impl FnOnce(&mut Self) -> Result<R, Flow>,
    ) -> Result<Option<R>, Flow> {
        run_with_frame_display_context(self, frame_id, operation)
    }
}

/// Single closure-scoped owner of `FrameDisplayContextGuard`.
///
/// The guard type is local to this function so no other code can construct it
/// or bypass `finish` with `?`.
fn run_with_frame_display_context<R>(
    context: &mut Context,
    frame_id: FrameId,
    operation: impl FnOnce(&mut Context) -> Result<R, Flow>,
) -> Result<Option<R>, Flow> {
    #[must_use = "finish the frame display context guard to propagate Lisp cleanup signals"]
    struct FrameDisplayContextGuard<'a> {
        context: &'a mut Context,
        saved_buffer_id: Option<BufferId>,
        saved_window_selection: Option<(Option<FrameId>, Option<(FrameId, WindowId)>)>,
        count: Option<usize>,
    }

    impl FrameDisplayContextGuard<'_> {
        fn context(&mut self) -> &mut Context {
            self.context
        }

        /// Normal and `Err(Flow)` exit: unwind what the operation pushed —
        /// watchers and unwind forms run inside the frame context, like GNU
        /// `unbind_to` — then restore the caller's window selection and
        /// buffer. A watcher's Rust panic falls through to `Drop`, which
        /// retires the remaining suffix storage-only and restores context.
        fn finish<T>(mut self, result: Result<T, Flow>) -> Result<T, Flow> {
            let result = match self.count {
                Some(count) => self.context.unbind_to_with_generic_result(count, result),
                None => result,
            };
            self.restore_context();
            self.count = None;
            result
        }

        fn abort_before_operation(mut self) {
            self.restore_context();
            self.count = None;
        }

        fn restore_context(&mut self) {
            if let Some(selection) = self.saved_window_selection.take() {
                self.context
                    .frame_manager_mut()
                    .restore_selected_window_for_mode_line(selection);
            }
            if let Some(buffer_id) = self.saved_buffer_id.take() {
                self.context.restore_current_buffer_if_live(buffer_id);
            }
        }
    }

    impl Drop for FrameDisplayContextGuard<'_> {
        fn drop(&mut self) {
            // A no-op after `finish` / `abort_before_operation` disarmed the
            // guard; Rust-panic recovery (P4.11) retires what a panicking
            // cleanup left, storage-only, and never runs Lisp.
            if let Some(count) = self.count.take() {
                self.context.discard_specpdl_to(count);
                self.restore_context();
                if !std::thread::panicking() {
                    neovm_eval::emacs_core::eval::record_specpdl_guard_drop_leak(
                        "FrameDisplayContextGuard",
                    );
                }
            } else {
                self.restore_context();
            }
        }
    }

    let Some((window_id, target_buffer_id)) = context
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.selected_window())
        .and_then(|window| window.buffer_id().map(|buf| (window.id(), buf)))
    else {
        return Ok(None);
    };
    let saved_buffer_id = context.buffer_manager().current_buffer_id();
    let count = context.specpdl().len();
    let mut guard = FrameDisplayContextGuard {
        context,
        saved_buffer_id,
        saved_window_selection: None,
        count: Some(count),
    };
    if guard
        .context
        .set_current_buffer_unrecorded(target_buffer_id)
        .is_err()
    {
        guard.abort_before_operation();
        return Ok(None);
    }
    guard.saved_window_selection = Some(
        guard
            .context
            .frame_manager_mut()
            .select_window_for_mode_line(window_id),
    );

    let result = operation(guard.context());
    guard.finish(result).map(Some)
}

#[cfg(test)]
#[path = "display_evaluation/tests/display_evaluation_test.rs"]
mod tests;
