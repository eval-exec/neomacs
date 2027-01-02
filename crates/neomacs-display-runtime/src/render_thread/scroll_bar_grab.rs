//! The user's hand on a scroll bar.
//!
//! GNU Emacs leaves this to the toolkit: the scroll bar is a widget of its
//! own, it takes the press, follows the pointer until the button goes up, and
//! tells Emacs only what the press meant. Neomacs draws the bar, so the grab
//! here is that widget. From the press to the release the pointer belongs to
//! the bar: no button event and no motion reaches Lisp, only
//! [`ScrollBarEvent`]s.
//!
//! The three toolkits answer the same hand differently, and Lisp sees the
//! difference, so [`ScrollBarGrab`] takes the toolkit as a value.

use std::time::Duration;

use neomacs_display_protocol::frame_time::EventTime;
use neomacs_display_protocol::{
    DisplayWindowId, FrameGlyph, PresentationFramePoint, ScrollBarAction, ScrollBarAxis,
    ScrollBarDirection, ScrollBarEvent, ScrollBarRatio, ScrollBarThumb, ScrollBarToolkit,
};
use winit::event::MouseButton;

/// A scroll bar as it is drawn, reduced to the axis it scrolls in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ScrollBarTrack {
    window: DisplayWindowId,
    axis: ScrollBarAxis,
    /// Where the track starts in its frame, along the axis.
    start: f32,
    length: f32,
    thumb: ScrollBarThumb,
}

impl ScrollBarTrack {
    fn of(glyph: &FrameGlyph) -> Option<Self> {
        let FrameGlyph::ScrollBar {
            window_id,
            axis,
            x,
            y,
            width,
            height,
            thumb,
            ..
        } = glyph
        else {
            return None;
        };
        Some(Self {
            window: *window_id,
            axis: *axis,
            start: axis.along(*x, *y),
            length: axis.along(*width, *height),
            thumb: *thumb,
        })
    }

    /// The bar drawn on top at `point`.
    pub(super) fn at(glyphs: &[FrameGlyph], point: PresentationFramePoint) -> Option<PressedTrack> {
        let point = point.in_frame_space();
        glyphs
            .iter()
            .rev()
            .filter(|glyph| {
                matches!(glyph, FrameGlyph::ScrollBar { x, y, width, height, .. }
                    if point.x() >= *x
                        && point.x() < *x + *width
                        && point.y() >= *y
                        && point.y() < *y + *height)
            })
            .find_map(Self::of)
            .map(|track| PressedTrack {
                track,
                point: (point.x(), point.y()),
            })
    }

    /// The same bar in a later presentation.
    fn refreshed(self, glyphs: &[FrameGlyph]) -> Option<Self> {
        glyphs
            .iter()
            .filter_map(Self::of)
            .find(|track| track.window == self.window && track.axis == self.axis)
    }

    /// Where a position of the frame is along this bar's axis.
    pub(super) fn along(self, x: f32, y: f32) -> f32 {
        self.axis.along(x, y)
    }

    fn part_at(self, place: f32) -> TrackPart {
        if place < self.thumb.start {
            TrackPart::Trough(ScrollBarDirection::Backward)
        } else if place < self.thumb.end() {
            TrackPart::Thumb
        } else {
            TrackPart::Trough(ScrollBarDirection::Forward)
        }
    }
}

/// A track, and the place of the press in the frame as it was laid out. A pane
/// that is moving on the screen is drawn somewhere else.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PressedTrack {
    pub(super) track: ScrollBarTrack,
    pub(super) point: (f32, f32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TrackPart {
    Trough(ScrollBarDirection),
    Thumb,
}

/// How long a button is held on the trough before the page repeats, and the
/// time between two pages after that.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RepeatRate {
    initial: Duration,
    interval: Duration,
}

const fn repeat_rate(toolkit: ScrollBarToolkit) -> RepeatRate {
    let (initial, interval) = match toolkit {
        // `TIMEOUT_INITIAL` and `TIMEOUT_REPEAT` of GTK 3's gtkrange.c.
        ScrollBarToolkit::Gtk => (500, 250),
        // `SCROLL_BAR_FIRST_DELAY` and `SCROLL_BAR_CONTINUOUS_DELAY`
        // (src/nsterm.m:10580-10581).
        ScrollBarToolkit::Cocoa => (500, 66),
        // `SCROLL_FIRST_DELAY` and `SCROLL_REPEAT_DELAY` of Wine's scroll.c.
        ScrollBarToolkit::Win32 => (200, 50),
    };
    RepeatRate {
        initial: Duration::from_millis(initial),
        interval: Duration::from_millis(interval),
    }
}

/// What a press starts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PressMeaning {
    /// Drag the thumb from where it is.
    TakeThumb,
    /// Bring the thumb to the pointer, then drag it.
    WarpThumb,
    Page(ScrollBarDirection),
    /// The bar takes the press and does nothing.
    Nothing,
}

/// GTK: `gtk_range_multipress_gesture_pressed` with the default setting
/// `gtk-primary-button-warps-slider`. Cocoa: `-[EmacsScroller mouseDown:]`
/// (src/nsterm.m:10889). Windows: the scroll bar control reports pages and
/// thumb tracking for the left button only.
fn press_meaning(
    toolkit: ScrollBarToolkit,
    button: MouseButton,
    shift: bool,
    part: TrackPart,
) -> PressMeaning {
    match (toolkit, button, part) {
        (ScrollBarToolkit::Gtk, MouseButton::Left | MouseButton::Middle, TrackPart::Thumb)
        | (
            ScrollBarToolkit::Cocoa | ScrollBarToolkit::Win32,
            MouseButton::Left,
            TrackPart::Thumb,
        ) => PressMeaning::TakeThumb,
        (ScrollBarToolkit::Gtk, MouseButton::Left, TrackPart::Trough(_)) if !shift => {
            PressMeaning::WarpThumb
        }
        (
            ScrollBarToolkit::Gtk,
            MouseButton::Left | MouseButton::Middle,
            TrackPart::Trough(direction),
        )
        | (
            ScrollBarToolkit::Cocoa | ScrollBarToolkit::Win32,
            MouseButton::Left,
            TrackPart::Trough(direction),
        ) => PressMeaning::Page(direction),
        (ScrollBarToolkit::Gtk | ScrollBarToolkit::Cocoa | ScrollBarToolkit::Win32, _, _) => {
            PressMeaning::Nothing
        }
    }
}

/// What the button holds while it is down.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Hold {
    /// The thumb, by the pixel `grip` after its start.
    Thumb {
        grip: f32,
    },
    /// The trough: a page more at `due`.
    Trough {
        direction: ScrollBarDirection,
        /// Where the pointer is in the frame, along the axis. Redisplay can
        /// move the track under it.
        pointer: f32,
        due: EventTime,
    },
    Nothing,
}

/// A button held on a scroll bar. It exists from the press to the release.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ScrollBarGrab {
    toolkit: ScrollBarToolkit,
    button: MouseButton,
    track: ScrollBarTrack,
    hold: Hold,
    /// Whether Lisp heard of this grab, which GTK's end event depends on
    /// (`window_being_scrolled`, src/xterm.c:15885).
    reported: bool,
}

impl ScrollBarGrab {
    /// Press `button` at `along` on `track`, a coordinate of the frame.
    pub(super) fn press(
        toolkit: ScrollBarToolkit,
        button: MouseButton,
        shift: bool,
        track: ScrollBarTrack,
        along: f32,
        now: EventTime,
    ) -> (Self, Option<ScrollBarEvent>) {
        let place = along - track.start;
        let mut grab = Self {
            toolkit,
            button,
            track,
            hold: Hold::Nothing,
            reported: false,
        };
        let event = match press_meaning(toolkit, button, shift, track.part_at(place)) {
            PressMeaning::TakeThumb => {
                grab.hold = Hold::Thumb {
                    grip: place - track.thumb.start,
                };
                None
            }
            PressMeaning::WarpThumb => {
                // GTK takes the middle of the two values the pointer has as
                // the start and as the end of the thumb.
                let start = f32::midpoint(place.max(0.0), (place - track.thumb.size).max(0.0))
                    .min(grab.farthest());
                grab.hold = Hold::Thumb {
                    grip: place - start,
                };
                Some(grab.thumb_event(start))
            }
            PressMeaning::Page(direction) => {
                grab.hold = Hold::Trough {
                    direction,
                    pointer: along,
                    due: now.plus(repeat_rate(toolkit).initial),
                };
                Some(grab.page_event(direction))
            }
            PressMeaning::Nothing => None,
        };
        (grab, event)
    }

    pub(super) const fn button(&self) -> MouseButton {
        self.button
    }

    pub(super) const fn axis(&self) -> ScrollBarAxis {
        self.track.axis
    }

    /// The pointer moved to `along` with the button down.
    pub(super) fn motion(&mut self, along: f32) -> Option<ScrollBarEvent> {
        let place = along - self.track.start;
        match &mut self.hold {
            Hold::Thumb { grip } => {
                let start = (place - *grip).clamp(0.0, self.farthest());
                Some(self.thumb_event(start))
            }
            Hold::Trough { pointer, .. } => {
                *pointer = along;
                None
            }
            Hold::Nothing => None,
        }
    }

    /// When [`Self::repeat`] has something to do.
    pub(super) const fn repeat_due(&self) -> Option<EventTime> {
        match self.hold {
            Hold::Trough { due, .. } => Some(due),
            Hold::Thumb { .. } | Hold::Nothing => None,
        }
    }

    /// Scroll one more page if its time came. `glyphs` is the presentation on
    /// screen, where the thumb moved because of the pages before.
    pub(super) fn repeat(
        &mut self,
        now: EventTime,
        glyphs: &[FrameGlyph],
    ) -> Option<ScrollBarEvent> {
        let Hold::Trough {
            direction,
            pointer,
            due,
        } = self.hold
        else {
            return None;
        };
        if now < due {
            return None;
        }
        let Some(track) = self.track.refreshed(glyphs) else {
            self.hold = Hold::Nothing;
            return None;
        };
        self.track = track;
        let part = track.part_at(pointer - track.start);
        let scroll = match self.toolkit {
            // GTK pages until the button goes up.
            ScrollBarToolkit::Gtk => true,
            // `repeatScroll:` ends its timer when the knob came to the
            // pointer (src/nsterm.m:10863).
            ScrollBarToolkit::Cocoa if part == TrackPart::Thumb => {
                self.hold = Hold::Nothing;
                return None;
            }
            ScrollBarToolkit::Cocoa => true,
            // The control waits while the pointer is not on the side it
            // pages to.
            ScrollBarToolkit::Win32 => part == TrackPart::Trough(direction),
        };
        self.hold = Hold::Trough {
            direction,
            pointer,
            due: now.plus(repeat_rate(self.toolkit).interval),
        };
        scroll.then(|| self.page_event(direction))
    }

    /// The button went up.
    pub(super) fn release(self) -> Option<ScrollBarEvent> {
        match self.toolkit {
            ScrollBarToolkit::Gtk if self.reported => {
                Some(self.event(ScrollBarAction::End, ScrollBarRatio::default()))
            }
            ScrollBarToolkit::Gtk | ScrollBarToolkit::Cocoa | ScrollBarToolkit::Win32 => None,
        }
    }

    /// The last place the start of the thumb can be dragged to. Cocoa lets it
    /// go to the end of the track (`mouseDragged:`, src/nsterm.m:11014).
    fn farthest(&self) -> f32 {
        match self.toolkit {
            ScrollBarToolkit::Gtk | ScrollBarToolkit::Win32 => {
                (self.track.length - self.track.thumb.size).max(0.0)
            }
            ScrollBarToolkit::Cocoa => self.track.length.max(0.0),
        }
    }

    fn thumb_event(&mut self, start: f32) -> ScrollBarEvent {
        self.reported = true;
        self.event(
            ScrollBarAction::MoveThumb,
            self.track.thumb.ratio_at(start, self.track.length),
        )
    }

    fn page_event(&mut self, direction: ScrollBarDirection) -> ScrollBarEvent {
        self.reported = true;
        let track = self.track;
        let ratio = match self.toolkit {
            ScrollBarToolkit::Gtk => ScrollBarRatio::default(),
            ScrollBarToolkit::Cocoa => track.thumb.ratio_at(0.0, track.length),
            ScrollBarToolkit::Win32 => track.thumb.ratio_at(track.thumb.start, track.length),
        };
        self.event(ScrollBarAction::Page(direction), ratio)
    }

    const fn event(&self, action: ScrollBarAction, ratio: ScrollBarRatio) -> ScrollBarEvent {
        ScrollBarEvent {
            window: self.track.window,
            axis: self.track.axis,
            toolkit: self.toolkit,
            action,
            ratio,
        }
    }
}

/// A grab and the native window it happens in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct WindowScrollBarGrab {
    pub(super) window_id: winit::window::WindowId,
    pub(super) frame_id: u64,
    /// The surface position of the frame's origin at the press. The pointer
    /// leaves the frame during a drag, so later positions are not hit-tested.
    pub(super) origin: (f32, f32),
    pub(super) grab: ScrollBarGrab,
}

impl WindowScrollBarGrab {
    pub(super) fn motion(&mut self, surface: (f32, f32)) -> Option<ScrollBarEvent> {
        let along = self
            .grab
            .axis()
            .along(surface.0 - self.origin.0, surface.1 - self.origin.1);
        self.grab.motion(along)
    }
}

#[cfg(test)]
#[path = "scroll_bar_grab/tests/scroll_bar_grab_test.rs"]
mod tests;
