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

/// The mouse of one keyboard.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct MouseButtons {
    clicks: MouseClicks,
    /// GNU `button_down_location`: where each held button went down.
    down: [Option<Value>; 5],
    last_press: Option<LastPress>,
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
