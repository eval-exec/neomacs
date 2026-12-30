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

/// Outcome of applying a far-edge startup placement to a newly created window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FarEdgePlacementOutcome {
    /// Nothing to apply (no placement, already fixed, or no display yet).
    NotApplied,
    /// Called `set_outer_position` on the native window; holds the window's
    /// immediately reported `outer_position()` in physical coordinates when
    /// available.
    Applied {
        reported_outer_position: Option<(i32, i32)>,
    },
}

/// Decision for a far-edge startup placement when the primary window becomes
/// active after async GPU startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartupFarEdgeActivation {
    /// The window moved away from its startup position during GPU startup
    /// (for example, the user dragged it): leave it where it is.
    LeaveMovedWindowAlone,
    /// The window is already at the resolved far-edge coordinate: do not issue
    /// a redundant move, only keep `placement` for macOS toolbar adjustment.
    KeepInPlace,
    /// Reapply the far-edge placement (for example, outer decorations changed
    /// its size after creation, or no baseline position could be observed).
    Reapply,
}

/// Move a window that was just created to an offset from a far edge. The
/// creation attributes cannot express one, and the offset needs a window that
/// has its final size.
pub(super) fn place_at_far_edge(
    window: &dyn Window,
    placement: Option<WindowPlacement>,
) -> FarEdgePlacementOutcome {
    if let Some(placement) = placement
        && placement.fixed().is_none()
        && let Some((x, y)) = resolve(window, placement)
    {
        window.set_outer_position(window_position_from_emacs_pixels(x, y));
        let reported_outer_position = window.outer_position().ok().map(|p| (p.x, p.y));
        return FarEdgePlacementOutcome::Applied {
            reported_outer_position,
        };
    }
    FarEdgePlacementOutcome::NotApplied
}

pub(super) fn decide_startup_far_edge_activation(
    placed_outer_position: Option<(i32, i32)>,
    current_outer_position: Option<(i32, i32)>,
    current_emacs_position: Option<(i32, i32)>,
    resolved_emacs_position: Option<(i32, i32)>,
) -> StartupFarEdgeActivation {
    if current_emacs_position.is_some() && current_emacs_position == resolved_emacs_position {
        return StartupFarEdgeActivation::KeepInPlace;
    }
    if let (Some(placed), Some(current)) = (placed_outer_position, current_outer_position)
        && current != placed
    {
        return StartupFarEdgeActivation::LeaveMovedWindowAlone;
    }
    StartupFarEdgeActivation::Reapply
}

pub(super) fn activation_decision(
    window: &dyn Window,
    placement: WindowPlacement,
    placed_outer_position: Option<(i32, i32)>,
) -> StartupFarEdgeActivation {
    let scale = effective_window_scale_factor(window.scale_factor());
    let current_outer_position = window.outer_position().ok().map(|p| (p.x, p.y));
    let current_emacs_position = current_outer_position
        .map(|(x, y)| super::state::emacs_pixels_from_window_position(x, y, scale));
    let resolved_emacs_position = resolve(window, placement);
    decide_startup_far_edge_activation(
        placed_outer_position,
        current_outer_position,
        current_emacs_position,
        resolved_emacs_position,
    )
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

#[cfg(test)]
mod tests {
    use super::{StartupFarEdgeActivation, decide_startup_far_edge_activation};

    #[test]
    fn activation_keeps_window_in_place_when_already_at_resolved_far_edge() {
        assert_eq!(
            decide_startup_far_edge_activation(
                Some((900, 500)),
                Some((900, 500)),
                Some((900, 500)),
                Some((900, 500)),
            ),
            StartupFarEdgeActivation::KeepInPlace
        );
        // X11 async move that settled at the resolved far-edge after creation.
        assert_eq!(
            decide_startup_far_edge_activation(
                Some((0, 0)),
                Some((900, 500)),
                Some((900, 500)),
                Some((900, 500)),
            ),
            StartupFarEdgeActivation::KeepInPlace
        );
    }

    #[test]
    fn activation_leaves_window_alone_when_user_dragged_during_gpu_startup() {
        assert_eq!(
            decide_startup_far_edge_activation(
                Some((900, 500)),
                Some((300, 200)),
                Some((300, 200)),
                Some((900, 500)),
            ),
            StartupFarEdgeActivation::LeaveMovedWindowAlone
        );
    }

    #[test]
    fn activation_reapplies_when_window_stayed_put_but_outer_size_changed_or_position_unreadable() {
        // Window stayed at startup placement, but late WM decorations shifted
        // the resolved far-edge coordinate.
        assert_eq!(
            decide_startup_far_edge_activation(
                Some((900, 500)),
                Some((900, 500)),
                Some((900, 500)),
                Some((900, 472)),
            ),
            StartupFarEdgeActivation::Reapply
        );
        // Platforms like Wayland where `outer_position()` is unavailable.
        assert_eq!(
            decide_startup_far_edge_activation(None, None, None, Some((900, 500))),
            StartupFarEdgeActivation::Reapply
        );
    }
}
