//! Message-time echo resizing precedes GNU's pre-redisplay callback. The
//! exclusively borrowed Context owns each temporary callback/source scope;
//! this adds no mutable process-global or thread-local Lisp state.

use super::*;
use neovm_value::intern::WellKnown;

// GNU's `Qinhibit_redisplay`; echo-message suppression probes it per update.
static INHIBIT_REDISPLAY: WellKnown = WellKnown::InhibitRedisplay;

impl Context {
    /// Fit the mini-window of the selected frame to its own buffer, before
    /// Lisp selects another frame. The echo area leaves that window, so the
    /// height it took for a message goes back (`do_switch_frame`,
    /// src/frame.c:1982).
    #[doc(hidden)]
    pub fn fit_mini_window_before_frame_switch(&mut self) -> Result<(), Flow> {
        if self.gnu_redisplay_hooks.active.is_active()
            || self
                .special_variable_value_by_id(INHIBIT_REDISPLAY.id())
                .is_some_and(|value| value.is_truthy())
            || self.frontend_prepare_lent_elsewhere()
            || self.world_redisplay_held_by_other()
        {
            return Ok(());
        }
        let Some(request) = self.own_mini_window_request() else {
            return Ok(());
        };
        let callback = self.redisplay_prepare_fn.take();
        if callback.is_none() {
            return Ok(());
        }
        let mut preparation = MessageEchoPreparation {
            eval: self,
            callback,
        };
        preparation.eval.with_mini_display_source(request, |eval| {
            match preparation.callback.as_mut() {
                Some(prepare) => prepare(eval, request),
                None => Ok(Value::NIL),
            }
        })?;
        Ok(())
    }

    /// The exact fit of the selected frame's own mini-window, or `None` when
    /// it has none or already has the one line that an empty buffer needs.
    fn own_mini_window_request(&self) -> Option<RedisplayMiniGeometryRequest> {
        let frame = self
            .frames
            .selected_frame()
            .filter(|frame| !frame.initial)?;
        let window = frame.minibuffer_window?;
        // A frame without a minibuffer names the one of another frame.
        let mini = frame.find_window(window)?;
        let buffer = mini.buffer_id()?;
        let one_line = mini.bounds().height <= frame.char_height.max(1.0);
        let empty = self.edit.buffers.get(buffer).is_none_or(|buffer| {
            buffer.accessible_emacs_byte_range().is_empty() && buffer.overlays().is_empty()
        });
        (!(one_line && empty)).then_some(RedisplayMiniGeometryRequest {
            frame: frame.id,
            window,
            buffer,
            source: RedisplayMiniGeometrySource::ActiveMinibuffer,
            exact: true,
        })
    }

    /// GNU message3_frame_nolog -> echo_area_display(true). A height change
    /// requires a complete immediate redisplay and re-arms the frame afterward
    /// (xdisp.c:13768-13779,13817). Same-height messages need no complete pass.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn gnu_display_message_geometry_flow(&mut self) -> EvalResult {
        if self.noninteractive()
            || self.gnu_redisplay_hooks.active.is_active()
            || self
                .special_variable_value_by_id(INHIBIT_REDISPLAY.id())
                .is_some_and(|value| value.is_truthy())
            || self.redisplay_fn.is_none()
            // Another owner's echo preparation is parked in Lisp: keep the
            // committed geometry; the next complete redisplay sizes the echo
            // area (no echo state or redisplay follows a busy preparation).
            || self.frontend_prepare_lent_elsewhere()
            // Another owner's redisplay is in progress (GNU `redisplaying_p`):
            // no frame update from here, the holder's pass sizes the echo area
            // (xdisp.c:13768).
            || self.world_redisplay_held_by_other()
        {
            return Ok(Value::NIL);
        }
        let Some(mut request) = self
            .gnu_mini_geometry_request()
            .filter(|request| request.source == RedisplayMiniGeometrySource::EchoArea)
        else {
            return Ok(Value::NIL);
        };
        let Some(frame) = self
            .frames
            .get(request.frame)
            .filter(|frame| !frame.initial && frame.visibility.is_visible())
        else {
            return Ok(Value::NIL);
        };
        // GNU frame_redisplay_p also checks every TTY ancestor and the
        // terminal's displayed root. Reuse the existing typed frame-tree API.
        if frame.effective_window_system().is_none()
            && (self.frames.root_frame_id(request.frame)
                != self.frames.top_frame_on_terminal(frame.terminal_id())
                || !self
                    .frames
                    .frames_in_reverse_z_order(
                        request.frame,
                        neovm_value::display_vocab::RenderFrameVisibility::VisibleOnly,
                    )
                    .contains(&request.frame))
        {
            return Ok(Value::NIL);
        }
        let Some(old_height) = frame
            .find_window(request.window)
            .map(|window| window.bounds().height)
        else {
            return Ok(Value::NIL);
        };
        let mini_only = frame.root_window().id() == request.window;
        // display_echo_area_1 passes false; exact command-boundary sizing
        // remains owned by the later complete redisplay transaction.
        request.exact = false;
        self.gnu_redisplay_hooks
            .echo_geometry_window
            .clear_pure_stamp();
        let callback = self.redisplay_prepare_fn.take();
        if callback.is_none() && !mini_only {
            return Ok(Value::NIL);
        }
        {
            let mut preparation = MessageEchoPreparation {
                eval: self,
                callback,
            };
            preparation.eval.with_mini_display_source(request, |eval| {
                if let Some(prepare) = preparation.callback.as_mut() {
                    prepare(eval, request)
                } else {
                    eval.gnu_prepare_mini_only_without_renderer(request.frame, request.window)
                }
            })?;
        }
        self.gnu_redisplay_hooks
            .echo_geometry_window
            .set_window(self.has_current_message().then_some(request.window));
        self.gnu_redisplay_hooks
            .echo_geometry_window
            .clear_pure_stamp();
        let changed = self
            .frames
            .get(request.frame)
            .and_then(|frame| frame.find_window(request.window))
            .is_some_and(|window| window.bounds().height != old_height);
        if changed {
            self.gnu_mark_frame_redisplay(request.frame);
            // The preparer has returned to its owner before the complete
            // transaction takes it again. Sizing and hook Flow propagate.
            self.redisplay_with_force_flow(true)?;
            self.gnu_mark_frame_redisplay(request.frame);
        }
        Ok(Value::NIL)
    }
}

/// Exclusive Context/callback ownership across echo preparation. Drop restores
/// the callback on Lisp Flow and Rust panic; independent mutators never share
/// this guard. MiniDisplaySource owns its rooted buffer/marker unwind.
struct MessageEchoPreparation<'a> {
    eval: &'a mut Context,
    callback: Option<Box<dyn FnMut(&mut Context, RedisplayMiniGeometryRequest) -> EvalResult>>,
}

impl Drop for MessageEchoPreparation<'_> {
    fn drop(&mut self) {
        if let Some(callback) = self.callback.take() {
            self.eval.redisplay_prepare_fn = Some(callback);
        }
    }
}
