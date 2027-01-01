//! Convert platform scroll units once, retaining fractional displacement until
//! the integral Lisp scroll boundary and tracking NS momentum suppression.
//!
//! State is bounded to the current input target and models GNU Emacs's
//! `nsterm.m:7801-7821` momentum state machine with explicit Rust enums:
//! - When `ns-use-mwheel-momentum` is `nil` on the NS surface, the first
//!   `ScrollSource::Momentum` event after finger/wheel scrolling emits a single
//!   [`ScrollOutcome::TouchEnd`] (`touch-end`) so `pixel-scroll-precision-mode`
//!   can start Emacs's own kinetic momentum, and subsequent momentum events are
//!   suppressed until a non-momentum event arrives.
//! - On non-NS surfaces (`PlatformScrollPolicy::X11` / `Generic`), NS momentum
//!   suppression and `ns-scroll-event-delta-factor` are statically inactive.

use crate::thread_comm::ScrollDelta;
use neomacs_display_protocol::{
    DisplayWindowId, PlatformScrollPolicy, ScrollInputPolicy, WheelTravel,
};
use winit::event::{DeviceId, MouseScrollDelta, ScrollSource, TouchPhase};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ScrollTarget {
    pub frame: u64,
    pub window: Option<DisplayWindowId>,
    pub buffer: Option<u64>,
    pub height: f32,
    pub scale: f64,
    pub policy: ScrollInputPolicy,
    pub modifiers: u32,
    pub device: Option<DeviceId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Units {
    Lines,
    Pixels,
    Continuous,
}

/// Mirrors GNU `nsterm.m:7801-7815`'s `end_flag` per-window without static
/// mutable globals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MomentumPhaseState {
    #[default]
    Idle,
    InMomentum,
}

/// Typed outcome of processing one native scroll event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ScrollOutcome {
    /// Emit a converted scroll delta to the evaluator.
    Emit(ScrollDelta),
    /// Emit a single GNU `TOUCH_END_EVENT` (`touch-end`) on the transition into
    /// a suppressed NS momentum phase (`src/nsterm.m:7803-7813`).
    TouchEnd,
    /// Valid scroll sample whose Lisp displacement rounded to zero and was
    /// retained in fractional debt. No Lisp event is emitted.
    Buffered,
    /// Suppress the event without emitting a Lisp scroll event (subsequent
    /// suppressed NS momentum sample, unsupported variant, or invalid input).
    Suppress,
}

#[derive(Default)]
pub(super) struct ScrollInput {
    context: Option<(ScrollTarget, Units)>,
    remainder: [f64; 2],
    momentum: MomentumPhaseState,
}

impl ScrollInput {
    pub(super) fn reset(&mut self) {
        self.reset_accumulator();
        self.momentum = MomentumPhaseState::Idle;
    }

    fn reset_accumulator(&mut self) {
        self.context = None;
        self.remainder = [0.0; 2];
    }

    pub(super) fn convert(
        &mut self,
        delta: MouseScrollDelta,
        target: ScrollTarget,
        phase: TouchPhase,
        source: ScrollSource,
    ) -> ScrollOutcome {
        let is_momentum = source == ScrollSource::Momentum;
        if target.policy.suppresses_momentum_as_touch_end() && is_momentum {
            let previous = self.momentum;
            self.momentum = MomentumPhaseState::InMomentum;
            self.reset_accumulator();
            return match previous {
                MomentumPhaseState::Idle => ScrollOutcome::TouchEnd,
                MomentumPhaseState::InMomentum => ScrollOutcome::Suppress,
            };
        }
        self.momentum = if is_momentum {
            MomentumPhaseState::InMomentum
        } else {
            MomentumPhaseState::Idle
        };

        if phase == TouchPhase::Started {
            self.reset_accumulator();
        }
        let (units, mut x, mut y) = match delta {
            MouseScrollDelta::LineDelta(x, y) => (Units::Lines, x as f64, y as f64),
            MouseScrollDelta::ContinuousLineDelta(x, y) => (Units::Continuous, x as f64, y as f64),
            MouseScrollDelta::PixelDelta(p) => {
                (Units::Pixels, p.x / target.scale, p.y / target.scale)
            }
            _ => {
                self.reset_accumulator();
                return ScrollOutcome::Suppress;
            }
        };
        if !x.is_finite() || !y.is_finite() || !target.scale.is_finite() || target.scale <= 0.0 {
            self.reset_accumulator();
            return ScrollOutcome::Suppress;
        }
        match units {
            Units::Pixels => {
                // On macOS/NS, GNU `src/nsterm.m:7856-7915` coalesces and
                // counts `lines` on the unscaled logical pixel delta and
                // applies `ns-scroll-event-delta-factor` only to the emitted
                // `(x . y)` pixel payload on the evaluator thread.
            }
            Units::Continuous => {
                let x11_factor = target.policy.x11_delta_factor();
                if !target.height.is_finite() || target.height <= 0.0 || !x11_factor.is_finite() {
                    self.reset_accumulator();
                    return ScrollOutcome::Suppress;
                }
                // XI2 units are wheel increments, not physical pixels. GNU/GTK
                // choose distance using the logical viewport, independent of DPI.
                let distance = (target.height as f64).powf(2.0 / 3.0) * x11_factor;
                x *= distance;
                y *= distance;
            }
            Units::Lines => {
                // GNU NS scrolls one axis for each click, the vertical one
                // unless it is zero, and carries no fraction to the next.
                if let (Some(columns), Some(lines)) = (
                    target.policy.ns_wheel_lines(x),
                    target.policy.ns_wheel_lines(y),
                ) {
                    self.reset_accumulator();
                    let travel = Some(WheelTravel {
                        columns: x,
                        lines: y,
                    });
                    return match (columns, lines) {
                        (0.0, 0.0) => ScrollOutcome::Buffered,
                        (columns, 0.0) => ScrollOutcome::Emit(ScrollDelta::Lines {
                            x: columns as f32,
                            y: 0.0,
                            travel,
                        }),
                        (_, lines) => ScrollOutcome::Emit(ScrollDelta::Lines {
                            x: 0.0,
                            y: lines as f32,
                            travel,
                        }),
                    };
                }
            }
        }
        if self.context != Some((target, units)) {
            self.reset_accumulator();
            self.context = Some((target, units));
        }
        let truncate_to_zero = units == Units::Lines
            || (units == Units::Pixels
                && matches!(target.policy.platform, PlatformScrollPolicy::Ns { .. }));
        let mut output = [0.0; 2];
        for (axis, delta) in [x, y].into_iter().enumerate() {
            let sum = self.remainder[axis] + delta;
            if !sum.is_finite() || sum.abs() > i32::MAX as f64 {
                self.reset_accumulator();
                return ScrollOutcome::Suppress;
            }
            // GNU NS holds precise deltas in C `int` accumulators
            // (`src/nsterm.m:7825, 7843-7844`): truncating toward zero keeps a
            // sub-line delta like 15.9px from rounding up across a 16px line
            // boundary while still conserving fractional motion in `remainder`.
            output[axis] = if truncate_to_zero {
                sum.trunc()
            } else {
                sum.round()
            };
            self.remainder[axis] = sum - output[axis];
        }
        if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            self.reset_accumulator();
        }
        let [x, y] = output.map(|n| n as f32);
        if x == 0.0 && y == 0.0 {
            return ScrollOutcome::Buffered;
        }
        ScrollOutcome::Emit(if units == Units::Lines {
            ScrollDelta::Lines { x, y, travel: None }
        } else {
            ScrollDelta::Pixels { x, y }
        })
    }
}

#[cfg(test)]
#[path = "tests/scroll_input_test.rs"]
mod tests;
