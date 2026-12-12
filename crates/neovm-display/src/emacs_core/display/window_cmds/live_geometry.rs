//! Lisp-visible window geometry from live window and frame fields.
//!
//! GNU `window_body_width` (`src/window.c:1096`), `window_box_width`
//! (`src/xdisp.c:1279`), `window_body_height` / `window_box_height`, and
//! `WINDOW_SCROLL_BAR_AREA_*` read the window struct. They do not read the
//! glyph matrix that the previous redisplay published. This module is that
//! single source. Chrome line heights may still consult a measured snapshot,
//! because GNU `WINDOW_MODE_LINE_HEIGHT` does until redisplay records one.
//! Body width, text width, body height, and scroll-bar area must not.

use super::*;
use crate::window::DisplayFrameExt;
use crate::window::DisplayFrameManagerExt;
use crate::window::display::frame_line_height;
use crate::window::{WindowChromeLine, WindowChromePresence};
use neovm_eval::emacs_core::eval::data::window_state::{
    frame_config_scroll_bar_height, frame_config_scroll_bar_width, frame_default_left_fringe_width,
    frame_default_right_fringe_width, frame_has_horizontal_scroll_bar,
    frame_vertical_scroll_bar_side,
};

const CHROME_LINES: [WindowChromeLine; 3] = [
    WindowChromeLine::ModeLine,
    WindowChromeLine::HeaderLine,
    WindowChromeLine::TabLine,
];

/// Pixels of tab, header, and mode lines subtracted by the horizontal
/// scroll-bar fit.
///
/// The field is private. Production code builds a value only in
/// [`scroll_bar_fit_chrome`], from live `window_wants_*`. The setter reads
/// [`ScrollBarFitChrome::pixels`] and has no constructor of its own, so it
/// cannot be handed a sum taken from a redisplay snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScrollBarFitChrome {
    pixels: i64,
}

impl ScrollBarFitChrome {
    pub(crate) fn pixels(self) -> i64 {
        self.pixels
    }

    /// Known chrome total for tests. Production builds do not compile this.
    #[cfg(test)]
    pub(crate) fn for_test(pixels: i64) -> Self {
        Self { pixels }
    }
}

fn live_chrome_presence(
    frames: &FrameManager,
    buffers: &BufferManager,
    fid: FrameId,
    wid: WindowId,
) -> Result<WindowChromePresence, Flow> {
    let window = get_leaf(frames, fid, wid)?;
    let frame = frames.get(fid).expect("live window has a frame");
    let buffer = window
        .buffer_id()
        .and_then(|id| buffers.get(id))
        .ok_or_else(|| {
            signal(
                LispCondition::Error,
                vec![Value::string("Window buffer is not live")],
            )
        })?;
    Ok(WindowChromePresence::resolve(
        window,
        buffer,
        frame,
        is_minibuffer_window(frames, fid, wid),
    ))
}

/// Integer frame column width. GNU `FRAME_COLUMN_WIDTH` is an int
/// (`src/frame.h`).
pub(super) fn frame_column_width(frame: &crate::window::Frame) -> i64 {
    WindowBodyCellSize::new(frame.char_width, frame.char_height)
        .along_whole_pixels(WindowBodyAxis::Width)
}

/// GNU's `total - occupied >= min_safe` (`window.h:670`).
///
/// `set_window_margins` (`window.c:8448`), `set_window_fringes`
/// (`window.c:8535`), and both axes of `set_window_scroll_bars`
/// (`window.c:8765`, `window.c:8793`) share this comparison. An exact
/// remainder of `min_safe` fits. A negative remainder does not.
pub(crate) fn fits_min_safe(total: i64, occupied: i64, min_safe: i64) -> bool {
    match total.checked_sub(occupied) {
        Some(rest) => rest >= min_safe,
        None => false,
    }
}

fn margin_pixels(window: &Window, column: i64) -> i64 {
    match window {
        Window::Leaf { margins, .. } => (margins.left() as i64)
            .saturating_add(margins.right() as i64)
            .saturating_mul(column),
        Window::Internal { .. } => 0,
    }
}

fn right_divider_pixels(frame: &crate::window::Frame, wid: WindowId) -> i64 {
    if window_is_rightmost(frame, wid) {
        0
    } else {
        frame.effective_divider_width(FrameDivider::Right).max(0)
    }
}

/// Width reserved when a fringe or scroll-bar argument is nil.
///
/// GNU stores nil as -1 and the fit check substitutes the frame default
/// (`window.c:8539`, `window.c:8769`, `frame.h:1335`).
fn frame_scroll_bar_area_width(frame: &crate::window::Frame) -> i64 {
    if frame_vertical_scroll_bar_side(frame).is_none() {
        0
    } else {
        i64::from(frame_config_scroll_bar_width(frame)).max(0)
    }
}

fn frame_scroll_bar_area_height(frame: &crate::window::Frame) -> i64 {
    if frame_has_horizontal_scroll_bar(frame) {
        i64::from(frame_config_scroll_bar_height(frame)).max(0)
    } else {
        0
    }
}

/// GNU `set_window_margins` (`window.c:8448-8452`). The divider and the TTY
/// separator are not part of this check.
pub(crate) fn margins_fit(
    frames: &FrameManager,
    fid: FrameId,
    wid: WindowId,
    left: usize,
    right: usize,
) -> bool {
    let Some(frame) = frames.get(fid) else {
        return false;
    };
    let Some(window) = frame.find_window(wid) else {
        return false;
    };
    let column = frame_column_width(frame).max(1);
    let fringes = frames
        .window_fringes(wid)
        .map(|(left_fringe, right_fringe, _, _)| left_fringe.max(0) + right_fringe.max(0))
        .unwrap_or(0);
    let scroll = frames.window_scroll_bar_area_width(wid).max(0);
    let margin_px = (left as i64)
        .saturating_add(right as i64)
        .saturating_mul(column);
    fits_min_safe(
        window_width_pixels(window),
        fringes.saturating_add(scroll).saturating_add(margin_px),
        column.saturating_mul(2),
    )
}

/// GNU `set_window_fringes` (`window.c:8535-8541`). `None` is nil, the frame
/// default fringe. The right divider is included; a TTY never reaches this.
pub(crate) fn fringe_widths_fit(
    frames: &FrameManager,
    wid: WindowId,
    new_left: Option<i32>,
    new_right: Option<i32>,
) -> bool {
    let Some(fid) = frames.find_window_frame_id(wid) else {
        return false;
    };
    let Some(frame) = frames.get(fid) else {
        return false;
    };
    let Some(window) = frame.find_window(wid) else {
        return false;
    };
    let column = frame_column_width(frame).max(1);
    let left_px = i64::from(new_left.unwrap_or_else(|| frame_default_left_fringe_width(frame)));
    let right_px = i64::from(new_right.unwrap_or_else(|| frame_default_right_fringe_width(frame)));
    let scroll = frames.window_scroll_bar_area_width(wid).max(0);
    fits_min_safe(
        window_width_pixels(window),
        margin_pixels(window, column)
            .saturating_add(scroll)
            .saturating_add(right_divider_pixels(frame, wid))
            .saturating_add(left_px)
            .saturating_add(right_px),
        column.saturating_mul(2),
    )
}

/// GNU `set_window_scroll_bars` width check (`window.c:8765-8770`).
/// `None` subtracts `FRAME_SCROLL_BAR_AREA_WIDTH`, which is 0 when the frame
/// has no vertical scroll bar.
pub(crate) fn scroll_bar_width_fits(
    frames: &FrameManager,
    wid: WindowId,
    new_width: Option<i32>,
) -> bool {
    let Some(fid) = frames.find_window_frame_id(wid) else {
        return false;
    };
    let Some(frame) = frames.get(fid) else {
        return false;
    };
    let Some(window) = frame.find_window(wid) else {
        return false;
    };
    let column = frame_column_width(frame).max(1);
    let width_px = match new_width {
        Some(width) => i64::from(width),
        None => frame_scroll_bar_area_width(frame),
    };
    let fringes = frames
        .window_fringes(wid)
        .map(|(left_fringe, right_fringe, _, _)| left_fringe.max(0) + right_fringe.max(0))
        .unwrap_or(0);
    fits_min_safe(
        window_width_pixels(window),
        margin_pixels(window, column)
            .saturating_add(fringes)
            .saturating_add(right_divider_pixels(frame, wid))
            .saturating_add(width_px),
        column.saturating_mul(2),
    )
}

/// GNU `set_window_scroll_bars` height check (`window.c:8793-8798`).
///
/// `chrome` is the tab, header, and mode lines. The bottom divider and the
/// current horizontal bar are not subtracted. `None` is
/// `FRAME_SCROLL_BAR_AREA_HEIGHT`.
pub(crate) fn scroll_bar_height_fits(
    frames: &FrameManager,
    wid: WindowId,
    new_height: Option<i32>,
    chrome: i64,
) -> bool {
    let Some(fid) = frames.find_window_frame_id(wid) else {
        return false;
    };
    let Some(frame) = frames.get(fid) else {
        return false;
    };
    let Some(window) = frame.find_window(wid) else {
        return false;
    };
    let bar = match new_height {
        Some(height) => i64::from(height),
        None => frame_scroll_bar_area_height(frame),
    };
    let min_safe = frame_line_height(frame).max(1);
    fits_min_safe(
        window_height_pixels(window),
        chrome.max(0).saturating_add(bar),
        min_safe,
    )
}

/// Sum of the live tab, header, and mode lines for one scroll-bar fit.
///
/// GNU `WINDOW_{TAB,HEADER,MODE}_LINE_HEIGHT` (`window.h:1020-1043`) is zero
/// unless the window currently wants that line. A minibuffer wants none, so
/// this sum is zero there without a separate branch.
pub(crate) fn scroll_bar_fit_chrome(
    frames: &FrameManager,
    buffers: &BufferManager,
    fid: FrameId,
    wid: WindowId,
) -> Result<ScrollBarFitChrome, Flow> {
    let mut sum = 0i64;
    for line in CHROME_LINES {
        sum = sum.saturating_add(chrome_height_pixels(frames, buffers, fid, wid, line)?);
    }
    Ok(ScrollBarFitChrome { pixels: sum })
}

/// GNU `extract_dimension` (`window.c:8430-8434`). `nil` is the stored
/// sentinel, reported to the fit check as `None`. Any other value must be an
/// integer in `0..=INT_MAX`.
pub(crate) fn extract_optional_dimension(value: &Value) -> Result<Option<i32>, Flow> {
    if value.is_nil() {
        return Ok(None);
    }
    extract_dimension(value).map(Some)
}

/// GNU `extract_dimension` (`src/window.c:8430-8434`): nil is -1 (the frame
/// default), everything else goes through `check_integer_range (d, 0,
/// INT_MAX)`. A bignum is an INTEGERP, so an out-of-range bignum is
/// `args-out-of-range` carrying the original value, never
/// `wrong-type-argument integerp`.
pub(crate) fn extract_dimension(value: &Value) -> Result<i32, Flow> {
    if value.is_nil() {
        return Ok(-1);
    }
    let in_range = value
        .as_int()
        .filter(|n| (0..=i64::from(i32::MAX)).contains(n));
    if let Some(n) = in_range {
        return Ok(n as i32);
    }
    let integer = value.as_int().is_some() || value.as_bignum().is_some();
    if !integer {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integerp"), *value],
        ));
    }
    Err(signal(
        LispCondition::ArgsOutOfRange,
        vec![*value, Value::fixnum(0), Value::fixnum(i64::from(i32::MAX))],
    ))
}

/// Text-area width of a leaf window in pixels.
///
/// GNU `window_body_width` (`src/window.c:1096-1138`): total minus the right
/// divider, the vertical scroll-bar area or (on a TTY, when that area is
/// absent) the one-pixel separator, margins in whole columns, and fringes on
/// a window-system frame. Clamped at zero. Shared with auto-hscroll.
pub(crate) fn window_body_width_pixels(frames: &FrameManager, fid: FrameId, w: &Window) -> i64 {
    let Some(frame) = frames.get(fid) else {
        return window_width_pixels(w).max(0);
    };
    match w {
        Window::Leaf { margins, .. } => {
            let column = frame_column_width(frame);
            let graphical = frame.effective_window_system().is_some();
            let fringes = if graphical {
                fringe_width_pixels(frames, w.id())
            } else {
                0
            };
            let scroll = frames.window_scroll_bar_area_width(w.id()).max(0);
            let rightmost = window_is_rightmost(frame, w.id());
            let divider = if rightmost {
                0
            } else {
                frame.effective_divider_width(FrameDivider::Right).max(0)
            };
            // The C expression is a boolean, so the separator is 1 pixel.
            // On a TTY that pixel is one column (`FRAME_COLUMN_WIDTH` is 1).
            let tty_separator = if !graphical && scroll == 0 && !rightmost && divider == 0 {
                1
            } else {
                0
            };
            let margin_px = (margins.left() as i64 + margins.right() as i64).saturating_mul(column);
            (window_width_pixels(w) - divider - scroll - tty_separator - margin_px - fringes).max(0)
        }
        Window::Internal { .. } => window_width_pixels(w).max(0),
    }
}

/// GNU `window_box_width (w, TEXT_AREA)` (`src/xdisp.c:1279-1299`).
///
/// Same deductions as the body width except the TTY separator column, which
/// `window_box_width` does not subtract. Fringes come off on every frame;
/// a TTY frame's fringe fields are zero.
pub(super) fn window_text_width_pixels(frames: &FrameManager, fid: FrameId, w: &Window) -> i64 {
    let Some(frame) = frames.get(fid) else {
        return window_width_pixels(w).max(0);
    };
    match w {
        Window::Leaf { margins, .. } => {
            let column = frame_column_width(frame);
            let scroll = frames.window_scroll_bar_area_width(w.id()).max(0);
            let divider = if window_is_rightmost(frame, w.id()) {
                0
            } else {
                frame.effective_divider_width(FrameDivider::Right).max(0)
            };
            let margin_px = (margins.left() as i64 + margins.right() as i64).saturating_mul(column);
            let fringes = fringe_width_pixels(frames, w.id());
            (window_width_pixels(w) - scroll - divider - margin_px - fringes).max(0)
        }
        Window::Internal { .. } => window_width_pixels(w).max(0),
    }
}

fn fringe_width_pixels(frames: &FrameManager, wid: WindowId) -> i64 {
    frames
        .window_fringes(wid)
        .map(|(left, right, _, _)| left.max(0) + right.max(0))
        .unwrap_or(0)
}

/// GNU `window_box_height` uses committed bounds and currently requested chrome,
/// not the rectangle of the previous presentation.
pub(super) fn current_body_height_pixels(
    frames: &FrameManager,
    buffers: &BufferManager,
    fid: FrameId,
    wid: WindowId,
) -> Result<i64, Flow> {
    let window = get_leaf(frames, fid, wid)?;
    let frame = frames.get(fid).expect("live window has a frame");
    let mut height = window_height_pixels(window);
    for line in CHROME_LINES {
        height -= chrome_height_pixels(frames, buffers, fid, wid, line)?;
    }
    height -= frames.window_scroll_bar_area_height(wid);
    if !window_is_bottommost(frame, wid) {
        height -= frame.effective_divider_width(FrameDivider::Bottom);
    }
    Ok(height.max(0))
}

pub(super) fn chrome_height_pixels(
    frames: &FrameManager,
    buffers: &BufferManager,
    fid: FrameId,
    wid: WindowId,
    line: WindowChromeLine,
) -> Result<i64, Flow> {
    // The publication read lives in this function and in the nested helper
    // below it. The architecture guard keys those two items exactly; a nested
    // function of the same name elsewhere is a different item.
    fn published_window_regions<'a>(
        frames: &'a FrameManager,
        fid: FrameId,
        wid: WindowId,
    ) -> Result<Option<crate::window::geometry::PublishedWindowRegions<'a>>, Flow> {
        let frame = frames
            .get(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        let Some(snapshot) = frame.redisplay_snapshot(wid) else {
            return Ok(None);
        };
        Ok(snapshot
            .regions_materialized
            .then(|| crate::window::geometry::PublishedWindowRegions::new(&snapshot.regions)))
    }

    fn published_geometry<T>(
        result: Result<T, crate::window::geometry::GeometryError>,
    ) -> Result<T, Flow> {
        result.map_err(|error| {
            signal(
                "error",
                vec![Value::string(format!(
                    "GUI geometry invariant violated: {error:?}"
                ))],
            )
        })
    }

    // GNU `WINDOW_{MODE,HEADER,TAB}_LINE_HEIGHT` (window.h:1020-1043) gates
    // recorded chrome heights behind live `window_wants_*_line`.
    let presence = live_chrome_presence(frames, buffers, fid, wid)?;
    if !presence.contains(line) {
        return Ok(0);
    }
    if let Some(regions) = published_window_regions(frames, fid, wid)? {
        let published = published_geometry(regions.chrome_height_pixels(line))?;
        if published > 0 {
            return Ok(published);
        }
    }
    let frame = frames.get(fid).expect("live window has a frame");
    // A missing/zero recorded height is not evidence that a requested line
    // is absent. GNU estimates its height until redisplay measures it.
    let measured = frame
        .redisplay_snapshot(wid)
        .map(|snapshot| match line {
            WindowChromeLine::ModeLine => snapshot.mode_line_height,
            WindowChromeLine::HeaderLine => snapshot.header_line_height,
            WindowChromeLine::TabLine => snapshot.tab_line_height,
        })
        .filter(|height| *height > 0);
    Ok(measured.unwrap_or(frame.char_height.max(1.0) as i64))
}

/// Vertical text-area box `(window_y, window_height)` for scroll-bar placement,
/// excluding tab-line, header-line, mode-line, and horizontal scroll bar
/// (GNU `window_box (w, ANY_AREA, 0, &window_y, 0, &window_height)` at
/// `src/xterm.c:16998`).
pub fn window_scroll_bar_box_y_and_height(
    frames: &FrameManager,
    buffers: &BufferManager,
    fid: FrameId,
    wid: WindowId,
) -> Option<(i32, i32)> {
    let frame = frames.get(fid)?;
    let window = frame.find_window(wid)?;
    let display = window.display()?;
    let bounds = window.bounds();
    let total_height = bounds.height.round() as i64;
    if total_height <= 0 {
        return None;
    }
    let tab_h = chrome_height_pixels(frames, buffers, fid, wid, WindowChromeLine::TabLine)
        .unwrap_or(0)
        .max(0);
    let header_h = chrome_height_pixels(frames, buffers, fid, wid, WindowChromeLine::HeaderLine)
        .unwrap_or(0)
        .max(0);
    let mode_h = chrome_height_pixels(frames, buffers, fid, wid, WindowChromeLine::ModeLine)
        .unwrap_or(0)
        .max(0);
    let sb = neovm_eval::emacs_core::eval::data::window_state::resolve_window_scroll_bar_geometry(
        frame, display, false,
    );
    let top_inset = tab_h.saturating_add(header_h);
    let bottom_inset = mode_h.saturating_add(sb.horizontal_area_height.max(0));
    let y = (bounds.y.round() as i64).saturating_add(top_inset);
    let height = total_height
        .saturating_sub(top_inset)
        .saturating_sub(bottom_inset)
        .max(0);
    Some((y as i32, height as i32))
}
