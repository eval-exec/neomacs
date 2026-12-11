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
use crate::window::{WindowChromeLine, WindowChromePresence};

const CHROME_LINES: [WindowChromeLine; 3] = [
    WindowChromeLine::ModeLine,
    WindowChromeLine::HeaderLine,
    WindowChromeLine::TabLine,
];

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

/// Body height from live bounds and requested chrome.
///
/// The previous publication's text-body rectangle is not an input. A stale
/// outer height or chrome bit must not freeze the answer.
pub(super) fn body_height_pixels(
    frames: &FrameManager,
    buffers: &BufferManager,
    fid: FrameId,
    wid: WindowId,
) -> Result<i64, Flow> {
    current_body_height_pixels(frames, buffers, fid, wid)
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
