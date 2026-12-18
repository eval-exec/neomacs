//! Trackpad pinch gesture state machine.
//!
//! Translates incremental `winit::event::WindowEvent::PinchGesture` deltas
//! (`NSEvent.magnification` on macOS) into GNU Emacs `PINCH_EVENT` payloads
//! `(DX DY SCALE ANGLE)` following `src/nsterm.m` (`-[EmacsView magnifyWithEvent:]`):
//!
//! - On `TouchPhase::Started`, cumulative scale resets to `1.0 + delta` and
//!   `dx = 0.0, dy = 0.0, angle = 0.0` so Lisp handlers such as
//!   `text-scale-pinch` recognize the start of a new pinch sequence.
//! - On continuation (`Moved`, `Ended`, `Cancelled`), `delta` is accumulated
//!   into the running scale and `dx = 0.01` is reported so Lisp handlers do
//!   not treat continuation events as a new gesture start.
//! - Cumulative scale is clamped to a strictly positive floor so downstream
//!   Lisp `(log scale text-scale-mode-step)` never overflows or signals
//!   `range-error`.

use winit::event::TouchPhase;

/// Small positive floor for cumulative pinch scale so `(log scale ...)` in
/// Lisp (`text-scale-pinch`) always receives a finite positive float.
pub(super) const MIN_PINCH_SCALE: f64 = 0.01;

/// Non-zero `dx` marker emitted for continuation events, matching GNU Emacs
/// `src/nsterm.m:8159` (`make_float (0.01)`).
pub(super) const CONTINUATION_DX: f64 = 0.01;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct PinchOutput {
    pub dx: f64,
    pub dy: f64,
    pub scale: f64,
    pub angle: f64,
}

#[derive(Debug, Default)]
pub(super) struct PinchInput {
    scale: Option<f64>,
}

impl PinchInput {
    pub(super) fn convert(&mut self, delta: f64, phase: TouchPhase) -> Option<PinchOutput> {
        if !delta.is_finite() {
            return None;
        }
        match phase {
            TouchPhase::Started => {
                let scale = (1.0 + delta).max(MIN_PINCH_SCALE);
                self.scale = Some(scale);
                Some(PinchOutput {
                    dx: 0.0,
                    dy: 0.0,
                    scale,
                    angle: 0.0,
                })
            }
            TouchPhase::Moved => match self.scale {
                Some(prev) => {
                    let scale = (prev + delta).max(MIN_PINCH_SCALE);
                    self.scale = Some(scale);
                    Some(PinchOutput {
                        dx: CONTINUATION_DX,
                        dy: 0.0,
                        scale,
                        angle: 0.0,
                    })
                }
                None => {
                    let scale = (1.0 + delta).max(MIN_PINCH_SCALE);
                    self.scale = Some(scale);
                    Some(PinchOutput {
                        dx: 0.0,
                        dy: 0.0,
                        scale,
                        angle: 0.0,
                    })
                }
            },
            TouchPhase::Ended | TouchPhase::Cancelled => {
                let prev = self.scale.take()?;
                let scale = (prev + delta).max(MIN_PINCH_SCALE);
                Some(PinchOutput {
                    dx: CONTINUATION_DX,
                    dy: 0.0,
                    scale,
                    angle: 0.0,
                })
            }
        }
    }

    pub(super) fn reset(&mut self) {
        self.scale = None;
    }
}

#[cfg(test)]
#[path = "tests/pinch_input_test.rs"]
mod tests;
