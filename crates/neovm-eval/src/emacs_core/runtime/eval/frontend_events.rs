//! Semantic boundary for events arriving from the display frontend.
//!
//! `InputEvent` is a transport enum.  Consumers must use this module instead
//! of inferring command-input semantics from the transport variant directly.

use super::keyboard::InputEvent;
use neovm_value::system_vocab::input::InputPendingFilter;
use std::collections::VecDeque;

/// GNU's readable_events distinguishes a blocked reader from a filtered
/// input-pending-p query. A focus event can be ignored by the latter but must
/// still wake the former so read_char can handle it and advance the FIFO.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum FrontendInputQuery {
    Readable,
    Pending(InputPendingFilter),
}

impl FrontendInputQuery {
    #[doc(hidden)]
    pub fn ignores(self, symbol: &str, ignored_while_no_input: &impl Fn(&str) -> bool) -> bool {
        match self {
            Self::Readable => false,
            Self::Pending(filter) => filter.ignores(symbol, ignored_while_no_input),
        }
    }
}

/// Report a renderer/device-specific full-frame shader failure without
/// putting Neomacs frontend policy in GNU's keyboard mirror.
///
/// The primitive is globally callable under `-Q`, while the optional Lisp
/// helper library owns the customizable hook. Until that library has defined
/// the hook, preserve user visibility with an echo-area fallback.
pub(crate) fn report_frame_shader_failure(
    eval: &mut super::Context,
    error: &str,
) -> Result<InternalEventEffects, neovm_value::error::Flow> {
    let hook = "neomacs-frame-shader-error-functions";
    if eval.builtin_var_value_by_name(hook).is_none() {
        let message = format!("neomacs frame shader failed to build: {error}");
        eval.set_current_message(Some(neovm_value::heap_types::LispString::from_utf8(
            &message,
        )));
    } else {
        let args = [
            neovm_value::value::Value::symbol(hook),
            neovm_value::value::Value::string(error),
        ];
        crate::emacs_core::hook_runtime::run_named_hook_with_args(eval, &args)?;
    }
    Ok(InternalEventEffects {
        redisplay_needed: true,
    })
}

/// Report a native video playback failure from the render thread to Lisp.
///
/// Mirrors [`report_frame_shader_failure`]: when `neomacs-video.el` has
/// defined `neomacs-video-error-functions`, run that hook with the numeric
/// session ID and error string; otherwise preserve visibility under `-Q` with
/// an echo-area message.
pub(crate) fn report_video_failure(
    eval: &mut super::Context,
    id: neomacs_display_protocol::VideoId,
    error: &str,
) -> Result<InternalEventEffects, neovm_value::error::Flow> {
    let hook = "neomacs-video-error-functions";
    if eval.builtin_var_value_by_name(hook).is_none() {
        let message = format!("Neomacs video {} failed: {error}", id.get());
        eval.set_current_message(Some(neovm_value::heap_types::LispString::from_utf8(
            &message,
        )));
    } else {
        let args = [
            neovm_value::value::Value::symbol(hook),
            neovm_value::value::Value::fixnum(i64::from(id.get())),
            neovm_value::value::Value::string(error),
        ];
        crate::emacs_core::hook_runtime::run_named_hook_with_args(eval, &args)?;
    }
    Ok(InternalEventEffects {
        redisplay_needed: true,
    })
}

/// Single canonical classifier for out-of-band resize / fullscreen geometry
/// events serviced by `sync_pending_resize_events_in_keyboard_runtime`.
pub(crate) fn is_resize_or_fullscreen_event(event: &InputEvent) -> bool {
    matches!(
        event,
        InputEvent::ResizeRequestCompleted { .. }
            | InputEvent::WindowFullscreenChanged { .. }
            | InputEvent::WindowFrameInsetsChanged { .. }
            | InputEvent::Resize { .. }
    )
}

/// The evaluator's single ordered queue of transport events from the frontend.
///
/// Storage mechanics stay here so semantic servicing cannot accidentally grow
/// another side queue with different ordering rules.
#[derive(Default)]
#[doc(hidden)]
pub struct FrontendEventQueue {
    events: VecDeque<InputEvent>,
    /// Number of queued events matching [`is_resize_or_fullscreen_event`],
    /// maintained across every queue mutation so `extract_resize_or_fullscreen`
    /// returns in O(1) when none are queued (avoiding O(N) scans over queued
    /// presentation/input events on every `redisplay`).
    pending_resize_or_fullscreen: usize,
}

impl FrontendEventQueue {
    #[inline]
    fn debug_check_resize_count(&self) {
        if cfg!(debug_assertions) && self.events.len() <= 256 {
            let actual = self
                .events
                .iter()
                .filter(|event| is_resize_or_fullscreen_event(event))
                .count();
            debug_assert_eq!(actual, self.pending_resize_or_fullscreen);
        }
    }

    #[doc(hidden)]
    pub fn front(&self) -> Option<&InputEvent> {
        self.events.front()
    }

    #[doc(hidden)]
    pub fn pop_visible_front(&mut self) -> Option<InputEvent> {
        debug_assert!(
            !self.events.front().is_some_and(is_internal),
            "internal frontend events must be serviced before visible input is popped"
        );
        let popped = self.events.pop_front()?;
        if is_resize_or_fullscreen_event(&popped) {
            self.pending_resize_or_fullscreen = self.pending_resize_or_fullscreen.saturating_sub(1);
        }
        self.debug_check_resize_count();
        Some(popped)
    }

    #[doc(hidden)]
    pub fn push_front(&mut self, event: InputEvent) {
        if is_resize_or_fullscreen_event(&event) {
            self.pending_resize_or_fullscreen += 1;
        }
        self.events.push_front(event);
        self.debug_check_resize_count();
    }

    /// O(1) fast-path extraction of out-of-band resize / fullscreen events
    /// when none are queued, preserving exact FIFO order when present.
    pub(crate) fn extract_resize_or_fullscreen(&mut self) -> Vec<InputEvent> {
        if self.pending_resize_or_fullscreen == 0 {
            self.debug_check_resize_count();
            return Vec::new();
        }
        self.extract_matching(is_resize_or_fullscreen_event)
    }

    /// Drop what the user typed, clicked or pointed at and did not get an
    /// answer to yet.
    ///
    /// GNU empties the whole `kbd_buffer`. This queue also carries facts that
    /// GNU learns in other ways, such as frame sizes, presentations, lost
    /// connections and window-manager requests; those stay.
    pub(crate) fn discard_user_input(&mut self) {
        drop(self.extract_matching(|event| match semantics(event) {
            FrontendEventSemantics::Command | FrontendEventSemantics::MouseMotion => true,
            FrontendEventSemantics::Internal(_)
            | FrontendEventSemantics::ServiceDuringWait
            | FrontendEventSemantics::SpecialInput { .. } => false,
        }));
    }

    /// Extract every queued event matching `predicate` in FIFO order while
    /// keeping all remaining events (including internal frontend events and
    /// ordinary input) in their exact original FIFO order.
    pub(crate) fn extract_matching(
        &mut self,
        mut predicate: impl FnMut(&InputEvent) -> bool,
    ) -> Vec<InputEvent> {
        let Some(first_match) = self.events.iter().position(&mut predicate) else {
            return Vec::new();
        };
        let mut extracted = Vec::new();
        let mut kept = VecDeque::with_capacity(self.events.len().saturating_sub(1));
        for (idx, event) in self.events.drain(..).enumerate() {
            if idx < first_match {
                kept.push_back(event);
            } else if idx == first_match || predicate(&event) {
                if is_resize_or_fullscreen_event(&event) {
                    self.pending_resize_or_fullscreen =
                        self.pending_resize_or_fullscreen.saturating_sub(1);
                }
                extracted.push(event);
            } else {
                kept.push_back(event);
            }
        }
        self.events = kept;
        self.debug_check_resize_count();
        extracted
    }

    #[doc(hidden)]
    pub fn push_back(&mut self, mut event: InputEvent) {
        match &mut event {
            InputEvent::MouseMove {
                x,
                y,
                target_frame_id,
                ..
            } => {
                self.coalesce_trailing_mouse_move(*x, *y, *target_frame_id);
            }
            InputEvent::Pinch {
                dx,
                dy,
                angle,
                x,
                y,
                modifiers,
                target_frame_id,
                ..
            } => {
                self.coalesce_trailing_pinch(dx, dy, angle, *x, *y, *modifiers, *target_frame_id);
            }
            _ => {}
        }
        if is_resize_or_fullscreen_event(&event) {
            self.pending_resize_or_fullscreen += 1;
        }
        self.events.push_back(event);
        self.debug_check_resize_count();
    }

    /// Collapse consecutive continuation `Pinch` events (and their paired
    /// `PresentedRegion` observations) on the same frame with identical
    /// modifiers, mirroring GNU `kbd_buffer_get_event` (`src/keyboard.c:4394-4443`).
    /// Sums `dx`, `dy`, and `angle % 360.0` (C `fmod`), keeps the latest
    /// `scale` and coordinates, and never coalesces across gesture starts
    /// (`dx == 0.0 && dy == 0.0 && angle == 0.0`), modifier/frame changes,
    /// or intervening non-pinch events.
    #[allow(clippy::too_many_arguments)]
    fn coalesce_trailing_pinch(
        &mut self,
        cur_dx: &mut f64,
        cur_dy: &mut f64,
        cur_angle: &mut f64,
        cur_x: f32,
        cur_y: f32,
        cur_modifiers: super::keyboard::Modifiers,
        cur_frame_id: u64,
    ) {
        if !is_pinch_continuation(*cur_dx, *cur_dy, *cur_angle) {
            return;
        }
        let cur_presented = self
            .events
            .back()
            .is_some_and(|tail| is_matching_presented_region(tail, cur_x, cur_y, cur_frame_id))
            .then(|| self.events.pop_back().expect("tail checked"));

        let merged = match self.events.back() {
            Some(InputEvent::Pinch {
                dx,
                dy,
                angle,
                x,
                y,
                modifiers,
                target_frame_id,
                ..
            }) if *target_frame_id == cur_frame_id
                && *modifiers == cur_modifiers
                && is_pinch_continuation(*dx, *dy, *angle) =>
            {
                let merged_dx = *dx + *cur_dx;
                let merged_dy = *dy + *cur_dy;
                let merged_angle = (*angle + *cur_angle) % 360.0;
                if merged_dx.is_finite()
                    && merged_dy.is_finite()
                    && merged_angle.is_finite()
                    && is_pinch_continuation(merged_dx, merged_dy, merged_angle)
                {
                    Some((merged_dx, merged_dy, merged_angle, *x, *y, *target_frame_id))
                } else {
                    None
                }
            }
            _ => None,
        };

        if let Some((merged_dx, merged_dy, merged_angle, prev_x, prev_y, prev_frame_id)) = merged {
            self.events.pop_back();
            if self.events.back().is_some_and(|tail| {
                is_matching_presented_region(tail, prev_x, prev_y, prev_frame_id)
            }) {
                self.events.pop_back();
            }
            *cur_dx = merged_dx;
            *cur_dy = merged_dy;
            *cur_angle = merged_angle;
        }

        if let Some(presented) = cur_presented {
            self.events.push_back(presented);
        }
    }

    /// Collapse consecutive plain `MouseMove` events (and their paired
    /// `PresentedRegion` observations) on the same frame to the latest
    /// coordinates. Any intervening non-motion event acts as an ordering
    /// barrier so the final motion before a click/release/key is preserved.
    fn coalesce_trailing_mouse_move(&mut self, cur_x: f32, cur_y: f32, cur_frame_id: u64) {
        let cur_presented = self
            .events
            .back()
            .is_some_and(|tail| is_matching_presented_region(tail, cur_x, cur_y, cur_frame_id))
            .then(|| self.events.pop_back().expect("tail checked"));

        let replaced_prev = match self.events.back() {
            Some(InputEvent::MouseMove {
                x,
                y,
                target_frame_id,
                ..
            }) if *target_frame_id == cur_frame_id => Some((*x, *y, *target_frame_id)),
            _ => None,
        };

        if let Some((prev_x, prev_y, prev_frame_id)) = replaced_prev {
            self.events.pop_back();
            if self.events.back().is_some_and(|tail| {
                is_matching_presented_region(tail, prev_x, prev_y, prev_frame_id)
            }) {
                self.events.pop_back();
            }
        }

        if let Some(presented) = cur_presented {
            self.events.push_back(presented);
        }
    }

    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    #[doc(hidden)]
    pub fn iter(&self) -> impl Iterator<Item = &InputEvent> {
        self.events.iter()
    }

    #[doc(hidden)]
    pub fn len(&self) -> usize {
        self.events.len()
    }

    #[doc(hidden)]
    pub(crate) fn take_leading_internal(&mut self) -> Option<InternalFrontendEvent> {
        let FrontendEventSemantics::Internal(action) = semantics(self.events.front()?) else {
            return None;
        };
        let popped = self.events.pop_front();
        if popped.as_ref().is_some_and(is_resize_or_fullscreen_event) {
            self.pending_resize_or_fullscreen = self.pending_resize_or_fullscreen.saturating_sub(1);
        }
        self.debug_check_resize_count();
        Some(action)
    }

    #[doc(hidden)]
    pub fn has_input(
        &self,
        query: FrontendInputQuery,
        track_mouse: bool,
        ignored_while_no_input: impl Fn(&str) -> bool,
    ) -> bool {
        self.events
            .iter()
            .any(|event| counts_as_input(event, query, track_mouse, &ignored_while_no_input))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum InternalFrontendEvent {
    PresentedRegion {
        presentation: u64,
        hit: Option<neomacs_display_protocol::PresentedHit>,
        x: f32,
        y: f32,
        target_frame_id: u64,
    },
    PresentationActivated {
        presentation: u64,
        emacs_frame_id: u64,
    },
    PresentationDiscarded {
        presentation: u64,
        emacs_frame_id: u64,
    },
    PresentationRetired {
        presentation: u64,
    },
    LayoutInvalidated,
    ImageStateChanged {
        event: neomacs_display_protocol::image::ImageStateEvent,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct InternalEventEffects {
    pub(crate) redisplay_needed: bool,
}

impl InternalEventEffects {
    /// Copied redisplay-needed observer for the re-homed keyboard oracle.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn redisplay_needed_copied(&self) -> bool {
        self.redisplay_needed
    }

    #[doc(hidden)]
    pub fn merge(self, other: Self) -> Self {
        Self {
            redisplay_needed: self.redisplay_needed || other.redisplay_needed,
        }
    }
}

/// A Lisp-visible event may be filtered, but cannot unconditionally opt out
/// of both command input and wait servicing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingInputPolicy {
    Always,
    Focus { focused: bool },
    Filterable(&'static str),
}

/// Scheduling is a choice, not independent flags. In particular, an event
/// that is never command input must carry an internal service action or be
/// serviced during waits. Mouse motion is readable exactly when track-mouse
/// is enabled, and serviced during waits otherwise (GNU some_mouse_moved).
#[derive(Clone, Copy, Debug, PartialEq)]
enum FrontendEventSemantics {
    Command,
    Internal(InternalFrontendEvent),
    MouseMotion,
    ServiceDuringWait,
    SpecialInput {
        pending: PendingInputPolicy,
        interrupts: bool,
        service_during_wait: bool,
    },
}

const fn special_input(
    pending: PendingInputPolicy,
    interrupts: bool,
    service_during_wait: bool,
) -> FrontendEventSemantics {
    FrontendEventSemantics::SpecialInput {
        pending,
        interrupts,
        service_during_wait,
    }
}

/// Return the complete semantic policy for an input transport variant.
///
/// This match is deliberately exhaustive: adding a frontend event must force
/// an explicit choice about command visibility and scheduler behavior.
fn semantics(event: &InputEvent) -> FrontendEventSemantics {
    use FrontendEventSemantics::{Command, Internal, MouseMotion, ServiceDuringWait};

    match event {
        InputEvent::Observed { event, .. }
        | InputEvent::Tracked { event, .. }
        | InputEvent::FrameSwitchDeferred(event) => semantics(event),
        InputEvent::RawTtyBytes { .. }
        | InputEvent::TtyByte { .. }
        | InputEvent::TtyCharacter { .. }
        | InputEvent::KeyPress { .. }
        | InputEvent::NativeNonKey { .. }
        | InputEvent::MousePress { .. }
        | InputEvent::MouseRelease { .. }
        | InputEvent::ScrollBar { .. }
        | InputEvent::MouseScroll { .. }
        | InputEvent::PixelScroll { .. }
        | InputEvent::Pinch { .. }
        | InputEvent::TouchEnd { .. }
        | InputEvent::MenuSelection { .. }
        | InputEvent::FileDrop { .. }
        | InputEvent::TextDrop { .. }
        | InputEvent::ToolBarClick { .. }
        | InputEvent::PresentedPointer { .. }
        | InputEvent::MenuBarClick { .. }
        | InputEvent::NativeMenuBarSelection { .. }
        | InputEvent::NativeMenuBarEvent { .. }
        | InputEvent::NativeToolBarSelection { .. }
        // GNU stores a THREAD_EVENT into the main thread's kbd buffer
        // (`src/thread.c:1012`), which sets `input_pending` and wakes a
        // blocked read; `read-event` then either runs its
        // `special-event-map` handler or returns it like any command event.
        | InputEvent::ThreadEvent { .. } => Command,
        InputEvent::MouseMove { .. } => MouseMotion,
        InputEvent::PresentedRegion {
            presentation,
            hit,
            x,
            y,
            target_frame_id,
        } => Internal(InternalFrontendEvent::PresentedRegion {
            presentation: *presentation,
            hit: *hit,
            x: *x,
            y: *y,
            target_frame_id: *target_frame_id,
        }),
        InputEvent::LayoutInvalidated => Internal(InternalFrontendEvent::LayoutInvalidated),
        InputEvent::ImageStateChanged { event } => {
            Internal(InternalFrontendEvent::ImageStateChanged { event: *event })
        }
        InputEvent::PresentationActivated {
            presentation,
            emacs_frame_id,
        } => Internal(InternalFrontendEvent::PresentationActivated {
            presentation: *presentation,
            emacs_frame_id: *emacs_frame_id,
        }),
        InputEvent::PresentationDiscarded {
            presentation,
            emacs_frame_id,
        } => Internal(InternalFrontendEvent::PresentationDiscarded {
            presentation: *presentation,
            emacs_frame_id: *emacs_frame_id,
        }),
        InputEvent::PresentationRetired { presentation } => {
            Internal(InternalFrontendEvent::PresentationRetired {
                presentation: *presentation,
            })
        }
        // Native geometry and host notifications progress without a keystroke.
        InputEvent::Resize { .. }
        | InputEvent::ResizeRequestCompleted { .. }
        | InputEvent::WindowFullscreenChanged { .. }
        | InputEvent::WindowFrameInsetsChanged { .. }
        | InputEvent::DisplayReset
        | InputEvent::WebView(..)
        | InputEvent::SurfaceCreateFailed { .. }
        | InputEvent::FrameShaderFailed { .. }
        | InputEvent::VideoFailed { .. }
        | InputEvent::TerminalCreateFailed { .. }
        | InputEvent::TerminalExited { .. }
        | InputEvent::TerminalTitleChanged { .. }
        | InputEvent::SystemFontsChanged { .. }
        | InputEvent::SystemFontRenderingChanged { .. }
        | InputEvent::NativeMenuBarRefreshRequest { .. }
        | InputEvent::SelectionLost { .. }
        | InputEvent::SelectionRefreshRequest { .. }
        | InputEvent::NativeMenuBarItemsDiscarded { .. } => ServiceDuringWait,
        InputEvent::TtyHangup { .. } | InputEvent::DisplayDisconnected => {
            // A lost device or graphical display is not command input. Wait
            // servicing routes these typed events to noelisp teardown and
            // defers hooks without synthesizing a `delete-frame` event.
            ServiceDuringWait
        }
        InputEvent::Focus { focused, .. } => special_input(
            PendingInputPolicy::Focus { focused: *focused },
            false,
            false,
        ),
        InputEvent::WindowMoved { notify, .. } => match notify {
            neovm_value::display_vocab::WindowMoveNotify::DispatchMoveFrame => special_input(
                PendingInputPolicy::Filterable("move-frame"),
                false,
                true,
            ),
            neovm_value::display_vocab::WindowMoveNotify::PositionOnly => ServiceDuringWait,
        },
        InputEvent::WindowIconifyChanged { transition, .. } => special_input(
            PendingInputPolicy::Filterable(transition.lisp_event_symbol()),
            false,
            true,
        ),
        InputEvent::MonitorsChanged { .. } => special_input(
            PendingInputPolicy::Filterable("monitors-changed"),
            false,
            true,
        ),
        InputEvent::SelectWindow { .. } => {
            special_input(PendingInputPolicy::Filterable("select-window"), true, false)
        }
        InputEvent::WindowClose { .. } => special_input(PendingInputPolicy::Always, true, true),
        InputEvent::ImePreedit { .. } => {
            special_input(PendingInputPolicy::Filterable("preedit-text"), false, false)
        }
    }
}

pub(crate) fn is_internal(event: &InputEvent) -> bool {
    matches!(semantics(event), FrontendEventSemantics::Internal(_))
}

fn is_pinch_continuation(dx: f64, dy: f64, angle: f64) -> bool {
    dx != 0.0 || dy != 0.0 || angle != 0.0
}

fn is_matching_presented_region(event: &InputEvent, x: f32, y: f32, target_frame_id: u64) -> bool {
    matches!(
        event,
        InputEvent::PresentedRegion {
            x: rx,
            y: ry,
            target_frame_id: rfid,
            ..
        } if *rfid == target_frame_id && rx.to_bits() == x.to_bits() && ry.to_bits() == y.to_bits()
    )
}

pub(crate) fn interrupts(event: &InputEvent) -> bool {
    match semantics(event) {
        FrontendEventSemantics::Command => true,
        FrontendEventSemantics::SpecialInput { interrupts, .. } => interrupts,
        FrontendEventSemantics::Internal(_)
        | FrontendEventSemantics::MouseMotion
        | FrontendEventSemantics::ServiceDuringWait => false,
    }
}

pub(crate) fn is_wait_special(event: &InputEvent, track_mouse: bool) -> bool {
    match semantics(event) {
        FrontendEventSemantics::Command | FrontendEventSemantics::Internal(_) => false,
        FrontendEventSemantics::MouseMotion => !track_mouse,
        FrontendEventSemantics::ServiceDuringWait => true,
        FrontendEventSemantics::SpecialInput {
            service_during_wait,
            ..
        } => service_during_wait,
    }
}

fn counts_as_input(
    event: &InputEvent,
    query: FrontendInputQuery,
    track_mouse: bool,
    ignored_while_no_input: &impl Fn(&str) -> bool,
) -> bool {
    match semantics(event) {
        FrontendEventSemantics::Command => true,
        FrontendEventSemantics::Internal(_) | FrontendEventSemantics::ServiceDuringWait => false,
        FrontendEventSemantics::MouseMotion => track_mouse,
        FrontendEventSemantics::SpecialInput { pending, .. } => match pending {
            PendingInputPolicy::Always => true,
            PendingInputPolicy::Focus { focused } => !query.ignores(
                if focused { "focus-in" } else { "focus-out" },
                ignored_while_no_input,
            ),
            PendingInputPolicy::Filterable(symbol) => {
                !query.ignores(symbol, ignored_while_no_input)
            }
        },
    }
}

#[cfg(test)]
#[path = "frontend_events/tests/frontend_events_test.rs"]
mod tests;
