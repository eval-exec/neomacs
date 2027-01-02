//! What a scroll bar shows, and what the user's hand on it tells Lisp.
//!
//! GNU Emacs does not draw its scroll bars. It hands a toolkit three numbers
//! (`set_vertical_scroll_bar_hook`, src/termhooks.h), and the toolkit answers
//! a press or a drag with an action and a ratio, which `make_scroll_bar_position`
//! (src/keyboard.c:6114) puts in the event. The ratio is in units each toolkit
//! chose. Neomacs draws the bar itself, so this module holds both halves:
//! [`ScrollBarThumb::place`] goes from the three numbers to pixels, and
//! [`ScrollBarThumb::ratio_at`] goes from pixels back to the ratio. One
//! [`ScrollBarScale`] serves both, so the two directions cannot disagree.

use crate::DisplayWindowId;

/// The direction a scroll bar scrolls in.
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    Hash,
    PartialEq,
    serde::Deserialize,
    serde::Serialize,
    strum::IntoStaticStr,
)]
pub enum ScrollBarAxis {
    /// The static string is the AREA symbol of the event position.
    #[strum(serialize = "vertical-scroll-bar")]
    Vertical,
    #[strum(serialize = "horizontal-scroll-bar")]
    Horizontal,
}

impl ScrollBarAxis {
    /// The symbol `make_scroll_bar_position` puts second in the position.
    #[must_use]
    pub fn area_symbol(self) -> &'static str {
        self.into()
    }

    /// The coordinate that runs along the bar.
    #[must_use]
    pub const fn along(self, x: f32, y: f32) -> f32 {
        match self {
            Self::Vertical => y,
            Self::Horizontal => x,
        }
    }
}

/// The toolkit whose scroll bar GNU Emacs shows on a platform.
///
/// The toolkits differ in what a press on the trough does, in the units of
/// the ratio, and in which events they send. Lisp sees all three.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum ScrollBarToolkit {
    /// `xg_scroll_callback` (src/xterm.c:15788) and GTK 3's `GtkRange`.
    Gtk,
    /// `EmacsScroller` (src/nsterm.m:10577).
    Cocoa,
    /// `w32_scroll_bar_handle_click` (src/w32term.c:4682).
    Win32,
}

/// Which button event a toolkit sends for a scroll bar action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScrollBarButtonPhase {
    /// `mouse-1`.
    Click,
    /// `down-mouse-1`. The Cocoa port sets `down_modifier`
    /// (src/nsterm.m:10821) and lisp/term/ns-win.el binds that event.
    Press,
}

/// The pixels GNU takes off the track for the smallest thumb, Cocoa
/// (`pixel_length-20`, src/nsterm.m:10839) and w32
/// (`vertical_scroll_bar_min_handle`, src/w32term.c:8240).
const COCOA_MIN_HANDLE: f32 = 20.0;
const WIN32_MIN_HANDLE: f32 = 5.0;

/// `XG_SB_MIN` and `XG_SB_MAX` (src/gtkutil.h:38-39).
const GTK_MIN: i64 = 1;
const GTK_MAX: i64 = 10_000_000;
const GTK_RANGE: i64 = GTK_MAX - GTK_MIN;
/// The characters GNU counts for a line when it keeps the thumb's length
/// fixed (src/gtkutil.c:5018).
const GTK_CHARS_PER_LINE: i64 = 30;

impl ScrollBarToolkit {
    /// The toolkit of GNU's default build for this platform.
    pub const NATIVE: Self = if cfg!(target_os = "macos") {
        Self::Cocoa
    } else if cfg!(target_os = "windows") {
        Self::Win32
    } else {
        Self::Gtk
    };

    #[must_use]
    pub const fn button_phase(self) -> ScrollBarButtonPhase {
        match self {
            Self::Gtk | Self::Win32 => ScrollBarButtonPhase::Click,
            Self::Cocoa => ScrollBarButtonPhase::Press,
        }
    }

    /// Whether the event carries the modifier keys. GTK's does not:
    /// `x_scroll_bar_to_input_event` stores zero (src/xterm.c:15654).
    #[must_use]
    pub const fn reports_modifiers(self) -> bool {
        match self {
            Self::Gtk => false,
            Self::Cocoa | Self::Win32 => true,
        }
    }
}

/// The three numbers redisplay computes for a bar (`set_vertical_scroll_bar`,
/// src/xdisp.c:20241): characters for a vertical bar, pixels for a horizontal
/// one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScrollBarContent {
    pub position: i64,
    pub portion: i64,
    pub whole: i64,
}

/// What the length of a vertical thumb says.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ScrollBarThumbLength {
    /// The part of the buffer that is shown.
    #[default]
    Portion,
    /// A fixed length for a window of this many lines, with room below the
    /// last position. GNU's default with GTK
    /// (`scroll-bar-adjust-thumb-portion`).
    WindowLines(i64),
}

/// The units in which a bar reports the place of its thumb.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum ScrollBarScale {
    /// A toolkit adjustment: values from `lower` to `upper - page`.
    Adjustment { lower: i64, upper: i64, page: i64 },
    /// Pixels from the start of the track, out of `range`.
    Pixels { range: f32 },
    /// The bar's own content, out of `whole`.
    Content { whole: i64 },
}

/// The `(PORTION . WHOLE)` of a scroll bar event.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ScrollBarRatio {
    pub portion: i64,
    pub whole: i64,
}

/// A thumb placed on its track, in pixels from the start of the track.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct ScrollBarThumb {
    pub start: f32,
    pub size: f32,
    pub scale: ScrollBarScale,
}

impl ScrollBarThumb {
    /// Place the thumb for `content` on a track of `track` pixels.
    #[must_use]
    pub fn place(
        toolkit: ScrollBarToolkit,
        axis: ScrollBarAxis,
        content: ScrollBarContent,
        length: ScrollBarThumbLength,
        track: f32,
    ) -> Self {
        let ScrollBarContent {
            position,
            portion,
            whole,
        } = content;
        match (toolkit, axis) {
            (ScrollBarToolkit::Gtk, ScrollBarAxis::Vertical) => {
                // `xg_set_toolkit_scroll_bar_thumb` (src/gtkutil.c:4991).
                let (portion, whole) = match length {
                    ScrollBarThumbLength::Portion => (portion, whole),
                    ScrollBarThumbLength::WindowLines(lines) => {
                        let portion = lines.max(0) * GTK_CHARS_PER_LINE;
                        (portion, whole + portion)
                    }
                };
                let (top, shown) = if whole <= 0 {
                    (0.0, 1.0)
                } else {
                    (
                        position as f64 / whole as f64,
                        portion as f64 / whole as f64,
                    )
                };
                let page = ((shown * GTK_RANGE as f64) as i64).clamp(1, GTK_RANGE);
                let value = ((top * GTK_RANGE as f64) as i64).clamp(GTK_MIN, GTK_MAX - page);
                Self::on_adjustment(GTK_MIN, GTK_MAX, page, value, track)
            }
            (ScrollBarToolkit::Gtk, ScrollBarAxis::Horizontal) => {
                // `xg_set_toolkit_horizontal_scroll_bar_thumb`
                // (src/gtkutil.c:5079).
                let upper = (whole - 1).max(0);
                let page = portion.clamp(0, upper);
                let value = position.clamp(0, upper - page);
                Self::on_adjustment(0, upper, page, value, track)
            }
            (ScrollBarToolkit::Win32, ScrollBarAxis::Horizontal) => {
                // `w32_set_horizontal_scroll_bar_thumb` (src/w32term.c:4126).
                let upper = whole.max(0);
                let page = portion.clamp(0, upper);
                let value = position.clamp(0, upper - page);
                Self::on_adjustment(0, upper, page, value, track)
            }
            (ScrollBarToolkit::Cocoa, ScrollBarAxis::Vertical) => Self::proportional(
                content,
                track,
                ScrollBarScale::Pixels {
                    range: (track - COCOA_MIN_HANDLE).max(1.0),
                },
            ),
            (ScrollBarToolkit::Win32, ScrollBarAxis::Vertical) => Self::proportional(
                content,
                track,
                ScrollBarScale::Pixels {
                    range: (track - WIN32_MIN_HANDLE).max(1.0),
                },
            ),
            (ScrollBarToolkit::Cocoa, ScrollBarAxis::Horizontal) => {
                Self::proportional(content, track, ScrollBarScale::Content { whole })
            }
        }
    }

    /// GTK's `gtk_range_compute_slider_position`.
    fn on_adjustment(lower: i64, upper: i64, page: i64, value: i64, track: f32) -> Self {
        let extent = (upper - lower) as f64;
        let share = if extent > 0.0 {
            page as f64 / extent
        } else {
            1.0
        };
        let size = thumb_size(share, track);
        let travel = upper - lower - page;
        let start = if travel > 0 {
            (value - lower) as f64 / travel as f64 * f64::from(track - size)
        } else {
            0.0
        };
        Self {
            start: start as f32,
            size,
            scale: ScrollBarScale::Adjustment { lower, upper, page },
        }
    }

    fn proportional(content: ScrollBarContent, track: f32, scale: ScrollBarScale) -> Self {
        let whole = content.whole.max(content.portion).max(1) as f64;
        let share = if content.portion >= content.whole {
            1.0
        } else {
            content.portion as f64 / whole
        };
        let size = thumb_size(share, track);
        let start = (content.position as f64 / whole * f64::from(track)) as f32;
        Self {
            start: start.clamp(0.0, (track - size).max(0.0)),
            size,
            scale,
        }
    }

    /// The first pixel after the thumb.
    #[must_use]
    pub fn end(self) -> f32 {
        self.start + self.size
    }

    /// The ratio for the thumb moved to `start` on a track of `track` pixels.
    #[must_use]
    pub fn ratio_at(self, start: f32, track: f32) -> ScrollBarRatio {
        let start = f64::from(start.max(0.0));
        let track = f64::from(track);
        match self.scale {
            ScrollBarScale::Adjustment { lower, upper, page } => {
                // GTK's `coord_to_value`, then `xg_scroll_callback`.
                let travel = track - f64::from(self.size);
                let share = if travel > 0.0 { start / travel } else { 1.0 };
                let whole = upper - page;
                let value = lower as f64 + share * (whole - lower) as f64;
                ScrollBarRatio {
                    portion: (value as i64).min(whole),
                    whole,
                }
            }
            ScrollBarScale::Pixels { range } => ScrollBarRatio {
                portion: start as i64,
                whole: range as i64,
            },
            ScrollBarScale::Content { whole } => ScrollBarRatio {
                portion: if track > 0.0 {
                    (whole as f64 * start / track) as i64
                } else {
                    0
                },
                whole,
            },
        }
    }
}

/// A thumb of `share` of the track, and never too small to catch.
fn thumb_size(share: f64, track: f32) -> f32 {
    let smallest = 20.0_f32.min(track * 0.2);
    ((share * f64::from(track)) as f32).clamp(smallest.max(0.0), track.max(0.0))
}

/// Towards the start or the end of what the bar scrolls.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScrollBarDirection {
    Backward,
    Forward,
}

/// What the user did to the bar.
///
/// The axis is not part of it, so "the thumb of a horizontal bar was moved up
/// a page" cannot be said. [`ScrollBarEvent::part`] adds the axis.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScrollBarAction {
    Page(ScrollBarDirection),
    MoveThumb,
    /// The button went up after the bar was used. Only GTK reports it.
    End,
}

/// The symbol in the last place of a scroll bar position, for the parts a
/// bar without arrow buttons has (`scroll_bar_parts`, src/keyboard.c:5634).
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum ScrollBarPart {
    AboveHandle,
    Handle,
    BelowHandle,
    BeforeHandle,
    HorizontalHandle,
    AfterHandle,
    EndScroll,
}

/// One scroll bar input (GNU `SCROLL_BAR_CLICK_EVENT` and
/// `HORIZONTAL_SCROLL_BAR_CLICK_EVENT`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollBarEvent {
    pub window: DisplayWindowId,
    pub axis: ScrollBarAxis,
    pub toolkit: ScrollBarToolkit,
    pub action: ScrollBarAction,
    pub ratio: ScrollBarRatio,
}

impl ScrollBarEvent {
    #[must_use]
    pub const fn part(&self) -> ScrollBarPart {
        use ScrollBarAction::{End, MoveThumb, Page};
        use ScrollBarDirection::{Backward, Forward};
        match (self.axis, self.action) {
            (ScrollBarAxis::Vertical, Page(Backward)) => ScrollBarPart::AboveHandle,
            (ScrollBarAxis::Vertical, Page(Forward)) => ScrollBarPart::BelowHandle,
            (ScrollBarAxis::Vertical, MoveThumb) => ScrollBarPart::Handle,
            (ScrollBarAxis::Horizontal, Page(Backward)) => ScrollBarPart::BeforeHandle,
            (ScrollBarAxis::Horizontal, Page(Forward)) => ScrollBarPart::AfterHandle,
            (ScrollBarAxis::Horizontal, MoveThumb) => ScrollBarPart::HorizontalHandle,
            (_, End) => ScrollBarPart::EndScroll,
        }
    }
}

#[cfg(test)]
#[path = "scroll_bar/tests/scroll_bar_test.rs"]
mod tests;
