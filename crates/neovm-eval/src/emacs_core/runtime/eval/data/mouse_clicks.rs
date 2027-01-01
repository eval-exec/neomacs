//! How often a mouse button or the wheel was used in a row.
//!
//! GNU keeps this in `last_mouse_button`, `last_mouse_x`, `last_mouse_y`,
//! `button_down_time` and `double_click_count` (src/keyboard.c:5650-5670), and
//! `make_lispy_event` updates them for buttons and for the wheel.

use crate::emacs_core::eval::keyboard::MouseButton;
use neomacs_display_protocol::frame_time::EventTime;
use neovm_value::value::Value;
use std::num::NonZeroU32;
use std::sync::OnceLock;

/// The time of an event in Lisp: milliseconds, as in the fourth element of a
/// position. As in `xt-mouse.el`, the first event has the time 0.
#[doc(hidden)]
pub fn event_timestamp(time: EventTime) -> Value {
    static FIRST_EVENT: OnceLock<EventTime> = OnceLock::new();
    let elapsed = time.saturating_since(*FIRST_EVENT.get_or_init(|| time));
    Value::fixnum(i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
}

/// The direction of a wheel event: GNU `lispy_wheel_names`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WheelDirection {
    Up,
    Down,
    Left,
    Right,
}

impl WheelDirection {
    /// The direction of the larger part of a movement.
    pub(crate) fn of_delta(x: f32, y: f32) -> Self {
        match (x.abs() > y.abs(), x > 0.0, y > 0.0) {
            (true, true, _) => Self::Left,
            (true, false, _) => Self::Right,
            (false, _, true) => Self::Up,
            (false, _, false) => Self::Down,
        }
    }

    pub(crate) const fn event_name(self) -> &'static str {
        match self {
            Self::Up => "wheel-up",
            Self::Down => "wheel-down",
            Self::Left => "wheel-left",
            Self::Right => "wheel-right",
        }
    }
}

/// What was clicked: GNU `last_mouse_button`, which is negative for the wheel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClickSource {
    Button(MouseButton),
    Wheel(WheelDirection),
}

/// A place in a frame, in whole pixels as GNU's events have it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClickPoint {
    x: i64,
    y: i64,
}

impl ClickPoint {
    pub(crate) fn new(x: f32, y: f32) -> Self {
        Self {
            x: x.round() as i64,
            y: y.round() as i64,
        }
    }

    pub(crate) const fn x(self) -> i64 {
        self.x
    }

    pub(crate) const fn y(self) -> i64 {
        self.y
    }

    /// The larger of the distances along the two axes.
    const fn distance(self, other: Self) -> u64 {
        let (x, y) = (self.x.abs_diff(other.x), self.y.abs_diff(other.y));
        if x > y { x } else { y }
    }
}

/// The value of `double-click-fuzz`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClickFuzz(i64);

impl ClickFuzz {
    pub(crate) const fn new(fuzz: i64) -> Self {
        Self(fuzz)
    }

    /// "On other frames, interpret it as a multiple of 1/8 characters."
    pub(crate) const fn in_characters(self) -> Self {
        Self(self.0 / 8)
    }

    /// Whether a click at TO goes on with the clicks at FROM.
    fn same_place(self, from: ClickPoint, to: ClickPoint) -> bool {
        u64::try_from(self.0).is_ok_and(|fuzz| from.distance(to) <= fuzz)
    }

    /// Whether a button that went down at FROM was dragged to TO. A fuzz of 0
    /// makes every click a drag.
    pub(crate) fn dragged(self, from: ClickPoint, to: ClickPoint) -> bool {
        !u64::try_from(self.0).is_ok_and(|fuzz| from.distance(to) < fuzz)
    }
}

/// The value of `double-click-time`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DoubleClickTime {
    /// nil, or no natural number: there are no double clicks.
    Never,
    /// A number of milliseconds.
    Within(u64),
    /// t: any time.
    Unlimited,
}

impl DoubleClickTime {
    pub(crate) fn from_value(value: Value) -> Self {
        if value.is_t() {
            return Self::Unlimited;
        }
        value
            .as_fixnum()
            .and_then(|milliseconds| u64::try_from(milliseconds).ok())
            .map_or(Self::Never, Self::Within)
    }

    fn continues(self, previous: EventTime, now: EventTime) -> bool {
        match self {
            Self::Never => false,
            Self::Within(milliseconds) => {
                now.saturating_since(previous).as_millis() < u128::from(milliseconds)
            }
            Self::Unlimited => true,
        }
    }
}

/// How many clicks were made in a row. It has no upper limit; the names of the
/// events stop at `triple`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClickCount(NonZeroU32);

impl ClickCount {
    pub(crate) const SINGLE: Self = Self(NonZeroU32::MIN);

    const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }

    pub(crate) const fn is_multiple(self) -> bool {
        self.0.get() > 1
    }

    /// The modifier that the event's name starts with.
    pub(crate) const fn modifier(self) -> &'static str {
        match self.0.get() {
            1 => "",
            2 => "double-",
            _ => "triple-",
        }
    }

    pub(crate) fn value(self) -> Value {
        Value::fixnum(i64::from(self.0.get()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct LastClick {
    source: ClickSource,
    place: ClickPoint,
    /// When the button went down or the wheel turned, or nothing after a drag:
    /// GNU sets `button_down_time` to 0 then.
    down: Option<EventTime>,
    count: ClickCount,
}

/// Counts clicks and turns of the wheel.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct MouseClicks {
    last: Option<LastClick>,
}

impl MouseClicks {
    /// A button went down or the wheel turned.
    fn press(
        &mut self,
        source: ClickSource,
        place: ClickPoint,
        time: EventTime,
        fuzz: ClickFuzz,
        limit: DoubleClickTime,
    ) -> ClickCount {
        let count = match self.last {
            Some(last)
                if last.source == source
                    && fuzz.same_place(last.place, place)
                    && last.down.is_some_and(|down| limit.continues(down, time)) =>
            {
                last.count.next()
            }
            Some(_) | None => ClickCount::SINGLE,
        };
        self.last = Some(LastClick {
            source,
            place,
            down: Some(time),
            count,
        });
        count
    }

    /// BUTTON went up. The next click is compared with this place, and the
    /// event has the count of the last press.
    fn release(&mut self, button: MouseButton, place: ClickPoint) -> ClickCount {
        match &mut self.last {
            Some(last) => {
                last.source = ClickSource::Button(button);
                last.place = place;
                last.count
            }
            None => ClickCount::SINGLE,
        }
    }

    /// The last release ended a drag, so the next click is a single one.
    fn end_drag(&mut self) {
        if let Some(last) = &mut self.last {
            last.down = None;
        }
    }
}

/// The last press of a button: GNU `frame_relative_event_pos` and
/// `down_mouse_line_number_width`, which all the buttons share.
#[derive(Clone, Copy, Debug, PartialEq)]
struct LastPress {
    place: ClickPoint,
    /// Columns of the line numbers then, or nothing after a drag.
    line_number_cols: Option<i64>,
}

/// A button that went up, with what is known about the press.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ReleasedButton {
    /// The position of the press: the start of a drag.
    pub(crate) start: Value,
    pub(crate) place: ClickPoint,
    pub(crate) line_number_cols: Option<i64>,
    pub(crate) count: ClickCount,
}

/// Whether mouse drag and movement tracking are active or temporarily
/// suppressed after a GUI tab-bar or tool-bar height change (GNU
/// `ignore_mouse_drag_p`, `src/keyboard.c:1289`, `src/xdisp.c:21527-21542`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DragTrackingState {
    #[default]
    Active,
    SuppressedByChromeResize,
}

/// One wheel event ready to emit from [`PixelScrollCoalescer`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CoalescedScrollStep {
    pub(crate) direction: WheelDirection,
    /// Whole line/column steps scrolled. Without coalescing it is `None`
    /// (Lisp `nil`, as in `pgtkterm.c:6298`), except on macOS, where GNU
    /// counts the lines either way (`nsterm.m:7856`, `:7871`).
    pub(crate) line_count: Option<i64>,
    pub(crate) pixel_x: f64,
    pub(crate) pixel_y: f64,
}

/// Outcome of passing a precision/touchpad pixel scroll delta through GNU's
/// `mwheel-coalesce-scroll-events` accumulator (`src/pgtkterm.c:6290-6350`,
/// `src/nsterm.m:7837-7920`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CoalescedScroll {
    /// Sub-line movement absorbed while `mwheel-coalesce-scroll-events` is
    /// non-nil; no Lisp wheel event is emitted yet.
    Absorbed,
    /// Ready to emit one or both axes (dominant axis first, optional secondary
    /// axis when a diagonal scroll crosses both thresholds simultaneously),
    /// leaving strictly fractional remainders on both axes.
    Emit {
        primary: CoalescedScrollStep,
        secondary: Option<CoalescedScrollStep>,
    },
}

/// Platform-specific pixel/touchpad scroll coalescing contract.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PixelScrollCoalescePolicy {
    /// `mwheel-coalesce-scroll-events` is nil outside macOS: emit every delta
    /// immediately with `line_count: None` and reset any accumulated
    /// remainder.
    Uncoalesced,
    /// Non-NS platforms (`pgtkterm.c` / X11 / Wayland / Windows): separate
    /// column/line thresholds (`>=`), whole-step consumed pixel payload, and
    /// optional secondary axis on simultaneous diagonal threshold crossing.
    IndependentAxes { col_width: f64, line_height: f64 },
    /// macOS AppKit (`src/nsterm.m:7823-7916`): single `line_height` for both
    /// axes (`ns-mwheel-line-height` if positive fixnum, else default frame
    /// line height), dominant-axis single emission that zeroes the orthogonal
    /// accumulator, `ns-use-mwheel-acceleration` clamping (`lines = 1` when
    /// disabled), and `ns-scroll-event-delta-factor` (`delta_factor`) applied
    /// only to the reported `(pixel_x, pixel_y)` payload after line counting.
    NsTouchpad {
        line_height: f64,
        accelerate: bool,
        delta_factor: f64,
        emission: NsTouchpadEmission,
    },
}

/// When GNU's `nsterm.m` sends a touchpad event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NsTouchpadEmission {
    /// `mwheel-coalesce-scroll-events` is non-nil: after more than one line
    /// (strict `>`), keeping the C `%` remainder.
    WholeLines,
    /// It is nil: for every delta, so the line count can be 0.
    EveryDelta,
}

/// Per-keyboard fractional pixel scroll accumulator for
/// `mwheel-coalesce-scroll-events`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PixelScrollCoalescer {
    acc_x: f64,
    acc_y: f64,
}

impl PixelScrollCoalescer {
    fn reset(&mut self) {
        self.acc_x = 0.0;
        self.acc_y = 0.0;
    }

    fn push(
        &mut self,
        delta_x: f64,
        delta_y: f64,
        policy: PixelScrollCoalescePolicy,
    ) -> CoalescedScroll {
        match policy {
            PixelScrollCoalescePolicy::Uncoalesced => {
                self.reset();
                CoalescedScroll::Emit {
                    primary: CoalescedScrollStep {
                        direction: WheelDirection::of_delta(delta_x as f32, delta_y as f32),
                        line_count: None,
                        pixel_x: delta_x,
                        pixel_y: delta_y,
                    },
                    secondary: None,
                }
            }
            PixelScrollCoalescePolicy::NsTouchpad {
                line_height,
                accelerate,
                delta_factor,
                emission,
            } => {
                let step = line_height.max(1.0);
                if emission == NsTouchpadEmission::EveryDelta {
                    // Coalescing was turned off: drop what it had kept.
                    self.reset();
                }
                self.acc_x += delta_x;
                self.acc_y += delta_y;

                // GNU `src/nsterm.m:7849-7881`: only the dominant axis counts,
                // and the event clears what the other one accumulated.
                let horizontal = self.acc_x.abs() > self.acc_y.abs();
                let total = if horizontal { self.acc_x } else { self.acc_y };
                let remainder = match emission {
                    NsTouchpadEmission::WholeLines if total.abs() <= step => {
                        return CoalescedScroll::Absorbed;
                    }
                    NsTouchpadEmission::WholeLines => total % step,
                    NsTouchpadEmission::EveryDelta => 0.0,
                };
                let lines = (total.abs() / step).floor() as i64;
                let line_count = Some(if accelerate { lines } else { lines.min(1) });
                // GNU `src/nsterm.m:7911-7915`: apply `ns-scroll-event-delta-factor`
                // to the reported `int x, y` payload only AFTER line counting and
                // direction selection. Normalize `-0.0` to `0.0`.
                let factor = if delta_factor.is_finite() {
                    delta_factor
                } else {
                    1.0
                };
                let scaled = (total * factor).trunc();
                let reported = if scaled == 0.0 { 0.0 } else { scaled };
                self.reset();
                let primary = if horizontal {
                    self.acc_x = remainder;
                    CoalescedScrollStep {
                        direction: if total > 0.0 {
                            WheelDirection::Left
                        } else {
                            WheelDirection::Right
                        },
                        line_count,
                        pixel_x: reported,
                        pixel_y: 0.0,
                    }
                } else {
                    self.acc_y = remainder;
                    CoalescedScrollStep {
                        direction: if total > 0.0 {
                            WheelDirection::Up
                        } else {
                            WheelDirection::Down
                        },
                        line_count,
                        pixel_x: 0.0,
                        pixel_y: reported,
                    }
                };
                CoalescedScroll::Emit {
                    primary,
                    secondary: None,
                }
            }
            PixelScrollCoalescePolicy::IndependentAxes {
                col_width,
                line_height,
            } => {
                let col_step = col_width.max(1.0);
                let line_step = line_height.max(1.0);
                self.acc_x += delta_x;
                self.acc_y += delta_y;

                let horiz_dominant = self.acc_x.abs() > self.acc_y.abs();
                let steps_x = (self.acc_x.abs() / col_step).floor() as i64;
                let steps_y = (self.acc_y.abs() / line_step).floor() as i64;

                let horiz = (steps_x > 0).then(|| {
                    let direction = if self.acc_x > 0.0 {
                        WheelDirection::Left
                    } else {
                        WheelDirection::Right
                    };
                    let consumed_x = (steps_x as f64) * col_step * self.acc_x.signum();
                    self.acc_x -= consumed_x;
                    CoalescedScrollStep {
                        direction,
                        line_count: Some(steps_x),
                        pixel_x: consumed_x,
                        pixel_y: 0.0,
                    }
                });
                let vert = (steps_y > 0).then(|| {
                    let direction = if self.acc_y > 0.0 {
                        WheelDirection::Up
                    } else {
                        WheelDirection::Down
                    };
                    let consumed_y = (steps_y as f64) * line_step * self.acc_y.signum();
                    self.acc_y -= consumed_y;
                    CoalescedScrollStep {
                        direction,
                        line_count: Some(steps_y),
                        pixel_x: 0.0,
                        pixel_y: consumed_y,
                    }
                });

                match (horiz, vert) {
                    (Some(h), Some(v)) if horiz_dominant => CoalescedScroll::Emit {
                        primary: h,
                        secondary: Some(v),
                    },
                    (Some(h), Some(v)) => CoalescedScroll::Emit {
                        primary: v,
                        secondary: Some(h),
                    },
                    (Some(h), None) => CoalescedScroll::Emit {
                        primary: h,
                        secondary: None,
                    },
                    (None, Some(v)) => CoalescedScroll::Emit {
                        primary: v,
                        secondary: None,
                    },
                    (None, None) => CoalescedScroll::Absorbed,
                }
            }
        }
    }
}

/// The mouse of one keyboard.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct MouseButtons {
    clicks: MouseClicks,
    /// GNU `button_down_location`: where each held button went down.
    down: [Option<Value>; 5],
    last_press: Option<LastPress>,
    /// GNU `ignore_mouse_drag_p`: suppresses drag/motion after GUI bar resize.
    drag_tracking: DragTrackingState,
    /// Accumulates fractional touchpad pixel deltas when
    /// `mwheel-coalesce-scroll-events` is non-nil.
    pixel_scroll: PixelScrollCoalescer,
}

impl MouseButtons {
    /// A button went down or the wheel turned.
    pub(crate) fn count(
        &mut self,
        source: ClickSource,
        place: ClickPoint,
        time: EventTime,
        fuzz: ClickFuzz,
        limit: DoubleClickTime,
    ) -> ClickCount {
        self.clicks.press(source, place, time, fuzz, limit)
    }

    /// Remember where BUTTON went down, until it goes up.
    pub(crate) fn hold(
        &mut self,
        button: MouseButton,
        position: Value,
        place: ClickPoint,
        line_number_cols: i64,
    ) {
        self.down[slot(button)] = Some(position);
        self.last_press = Some(LastPress {
            place,
            line_number_cols: Some(line_number_cols),
        });
        // GNU `make_lispy_event` (`src/keyboard.c:6617`): a fresh button press
        // clears any prior `ignore_mouse_drag_p`.
        self.drag_tracking = DragTrackingState::Active;
    }

    /// Suppress implicit mouse motion and the next button-release drag check
    /// after a GUI tab-bar or tool-bar height change (`src/xdisp.c:21527-21542`).
    pub(crate) fn suppress_drag_after_chrome_resize(&mut self) {
        self.drag_tracking = DragTrackingState::SuppressedByChromeResize;
    }

    /// Reset drag suppression at the start of a top-level command iteration
    /// (`src/keyboard.c:1380`).
    pub(crate) fn reset_drag_tracking(&mut self) {
        self.drag_tracking = DragTrackingState::Active;
    }

    /// Whether mouse movement events are suppressed by a recent bar resize
    /// (`src/keyboard.c:1296`).
    pub(crate) const fn is_drag_suppressed(&self) -> bool {
        matches!(
            self.drag_tracking,
            DragTrackingState::SuppressedByChromeResize
        )
    }

    /// Consume drag suppression on button release (`src/keyboard.c:6637-6638`).
    pub(crate) fn take_drag_suppression(&mut self) -> bool {
        matches!(
            std::mem::replace(&mut self.drag_tracking, DragTrackingState::Active),
            DragTrackingState::SuppressedByChromeResize
        )
    }

    /// Feed a precision/touchpad pixel scroll delta through the
    /// `mwheel-coalesce-scroll-events` accumulator.
    pub(crate) fn coalesce_pixel_scroll(
        &mut self,
        delta_x: f64,
        delta_y: f64,
        policy: PixelScrollCoalescePolicy,
    ) -> CoalescedScroll {
        self.pixel_scroll.push(delta_x, delta_y, policy)
    }

    /// Discard any accumulated sub-line pixel scroll remainder.
    pub(crate) fn reset_pixel_scroll(&mut self) {
        self.pixel_scroll.reset();
    }

    /// BUTTON went up. Without a matching press there is no event: a menu may
    /// have been open when it went down.
    pub(crate) fn release(
        &mut self,
        button: MouseButton,
        place: ClickPoint,
    ) -> Option<ReleasedButton> {
        let count = self.clicks.release(button, place);
        let start = self.down[slot(button)].take()?;
        let press = self.last_press?;
        Some(ReleasedButton {
            start,
            place: press.place,
            line_number_cols: press.line_number_cols,
            count,
        })
    }

    /// BUTTON went up on a tab or another item that only takes clicks.
    pub(crate) fn release_chrome(&mut self, button: MouseButton, place: ClickPoint) -> ClickCount {
        let _ = self.take_drag_suppression();
        self.clicks.release(button, place)
    }

    /// The last release ended a drag.
    pub(crate) fn end_drag(&mut self) {
        self.clicks.end_drag();
        if let Some(press) = &mut self.last_press {
            press.line_number_cols = None;
        }
    }

    pub(crate) fn trace_roots(&self, roots: &mut Vec<Value>) {
        roots.extend(self.down.iter().flatten().copied());
    }
}

const fn slot(button: MouseButton) -> usize {
    match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::Button4 => 3,
        MouseButton::Button5 => 4,
    }
}

/// What a button did, with the positions its event has.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ButtonGesture {
    Down(Value),
    Click(Value),
    Drag { start: Value, end: Value },
}

impl ButtonGesture {
    /// The modifier in the event's name.
    pub(crate) const fn modifier(self) -> &'static str {
        match self {
            Self::Down(_) => "down-",
            Self::Click(_) => "",
            Self::Drag { .. } => "drag-",
        }
    }
}

#[cfg(test)]
#[path = "mouse_clicks/tests/mouse_clicks_test.rs"]
mod tests;
