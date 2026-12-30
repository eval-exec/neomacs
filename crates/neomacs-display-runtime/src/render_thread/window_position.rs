//! Turn a [`WindowPlacement`] into the coordinates of a native window.

use neomacs_display_protocol::WindowPlacement;
use winit::window::Window;

use super::state::{
    effective_window_scale_factor, emacs_pixels_from_window_size, window_position_from_emacs_pixels,
};

/// The Emacs position `placement` asks for, or `None` when it counts from a
/// far edge and no display is known.
///
/// The outer size is the window's current one, title bar included. GNU does
/// the same in `ns_set_offset` (`src/nsterm.m`), `x_calc_absolute_position`
/// (`src/xterm.c`) and `w32_calc_absolute_position` (`src/w32term.c`).
pub(super) fn resolve(window: &dyn Window, placement: WindowPlacement) -> Option<(i32, i32)> {
    if let Some(fixed) = placement.fixed() {
        return Some(fixed);
    }
    let scale = effective_window_scale_factor(window.scale_factor());
    let outer = window.outer_size();
    let outer = emacs_pixels_from_window_size(outer.width, outer.height, scale);
    Some(placement.resolve(display_end(window)?, outer))
}

/// Whether the window is where `placement` puts it.
#[cfg(target_os = "macos")]
pub(super) fn is_at(window: &dyn Window, placement: WindowPlacement) -> bool {
    let scale = effective_window_scale_factor(window.scale_factor());
    window.outer_position().is_ok_and(|position| {
        let position =
            super::state::emacs_pixels_from_window_position(position.x, position.y, scale);
        resolve(window, placement) == Some(position)
    })
}

/// Move a window that was just created to an offset from a far edge. The
/// creation attributes cannot express one, and the offset needs a window that
/// has its final size.
pub(super) fn place_at_far_edge(window: &dyn Window, placement: Option<WindowPlacement>) {
    if let Some(placement) = placement
        && placement.fixed().is_none()
        && let Some((x, y)) = resolve(window, placement)
    {
        window.set_outer_position(window_position_from_emacs_pixels(x, y));
    }
}

/// The right and bottom ends of the display. GNU NS counts from the screen
/// with the menu bar, wherever the window is.
#[cfg(target_os = "macos")]
fn display_end(_window: &dyn Window) -> Option<(i32, i32)> {
    let main = super::macos_monitors::collect_macos_monitors()
        .into_iter()
        .next()?;
    let points = |pixels: i32| (f64::from(pixels) / main.scale).round() as i32;
    Some((points(main.x + main.width), points(main.y + main.height)))
}

/// The right and bottom ends of the display. GNU X11 and W32 count from the
/// ends of the whole desktop.
#[cfg(not(target_os = "macos"))]
fn display_end(window: &dyn Window) -> Option<(i32, i32)> {
    let scale = effective_window_scale_factor(window.scale_factor());
    window
        .available_monitors()
        .filter_map(|monitor| {
            let origin = monitor.position()?;
            let size = monitor.current_video_mode()?.size();
            Some((
                origin.x.saturating_add_unsigned(size.width),
                origin.y.saturating_add_unsigned(size.height),
            ))
        })
        .reduce(|a, b| (a.0.max(b.0), a.1.max(b.1)))
        .map(|(x, y)| super::state::emacs_pixels_from_window_position(x, y, scale))
}
