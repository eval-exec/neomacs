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

use std::collections::HashMap;
use winit::event::{DeviceId, TouchPhase};

/// Small positive floor for cumulative pinch scale so `(log scale ...)` in
/// Lisp (`text-scale-pinch`) always receives a finite positive float.
pub(super) const MIN_PINCH_SCALE: f64 = 0.01;

/// Non-zero `dx` marker emitted for continuation events, matching GNU Emacs
/// `src/nsterm.m:8159` (`make_float (0.01)`).
pub(super) const CONTINUATION_DX: f64 = 0.01;

fn accumulate_scale(base: f64, delta: f64) -> f64 {
    (base + delta).clamp(MIN_PINCH_SCALE, f64::MAX)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct PinchOutput {
    pub dx: f64,
    pub dy: f64,
    pub scale: f64,
    pub angle: f64,
}

#[derive(Debug, Default)]
pub(super) struct PinchInput {
    scales: HashMap<Option<DeviceId>, f64>,
}

impl PinchInput {
    pub(super) fn convert(
        &mut self,
        device: Option<DeviceId>,
        delta: f64,
        phase: TouchPhase,
    ) -> Option<PinchOutput> {
        if !delta.is_finite() {
            tracing::debug!(?device, delta, ?phase, "dropping non-finite pinch delta");
            return None;
        }
        match phase {
            TouchPhase::Started => {
                let scale = accumulate_scale(1.0, delta);
                self.scales.insert(device, scale);
                Some(PinchOutput {
                    dx: 0.0,
                    dy: 0.0,
                    scale,
                    angle: 0.0,
                })
            }
            TouchPhase::Moved => match self.scales.get(&device).copied() {
                Some(prev) => {
                    let scale = accumulate_scale(prev, delta);
                    self.scales.insert(device, scale);
                    Some(PinchOutput {
                        dx: CONTINUATION_DX,
                        dy: 0.0,
                        scale,
                        angle: 0.0,
                    })
                }
                None => {
                    let scale = accumulate_scale(1.0, delta);
                    self.scales.insert(device, scale);
                    Some(PinchOutput {
                        dx: 0.0,
                        dy: 0.0,
                        scale,
                        angle: 0.0,
                    })
                }
            },
            TouchPhase::Ended | TouchPhase::Cancelled => {
                let prev = self.scales.remove(&device)?;
                let scale = accumulate_scale(prev, delta);
                Some(PinchOutput {
                    dx: CONTINUATION_DX,
                    dy: 0.0,
                    scale,
                    angle: 0.0,
                })
            }
        }
    }

    pub(super) fn reset_device(&mut self, device: Option<DeviceId>) {
        self.scales.remove(&device);
    }

    pub(super) fn reset(&mut self) {
        self.scales.clear();
    }
}

#[cfg(test)]
#[path = "tests/pinch_input_test.rs"]
mod tests;
