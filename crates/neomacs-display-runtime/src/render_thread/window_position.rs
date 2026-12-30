//! Turn a [`WindowPlacement`] into the coordinates of a native window.

use neomacs_display_protocol::WindowPlacement;
#[cfg(not(target_os = "macos"))]
use winit::dpi::PhysicalPosition;
use winit::window::Window;

#[cfg(not(target_os = "macos"))]
use super::state::effective_window_scale_factor;
use super::state::{EmacsPosition, EmacsSize};

/// The Emacs position `placement` asks for, or `None` when it counts from a
/// far edge and no display is known.
///
/// Any [`neomacs_display_protocol::WindowEdgeOffset::Keep`] axis uses
/// `current_override` (for an in-flight programmatic move on an async backend),
/// falling back to the native window's current outer position, or `0`.
///
/// The outer size is the window's current one, title bar included. GNU does
/// the same in `ns_set_offset` (`src/nsterm.m`), `x_calc_absolute_position`
/// (`src/xterm.c`) and `w32_calc_absolute_position` (`src/w32term.c`).
pub(super) fn resolve_with_current(
    window: &dyn Window,
    placement: WindowPlacement,
    current_override: Option<EmacsPosition>,
) -> Option<EmacsPosition> {
    if let Some((x, y)) = placement.fixed() {
        return Some(EmacsPosition::new(x, y));
    }
    let current = if placement.left.is_keep() || placement.top.is_keep() {
        current_override
            .or_else(|| EmacsPosition::observe_live(window))
            .unwrap_or_default()
    } else {
        EmacsPosition::default()
    };
    let (end, outer) = if placement.has_far_edge() {
        (
            display_end(window)?.into_tuple(),
            EmacsSize::observe_live_outer(window).into_tuple(),
        )
    } else {
        ((0, 0), (0, 0))
    };
    let (x, y) = placement.resolve_with_current(current.into_tuple(), end, outer);
    Some(EmacsPosition::new(x, y))
}

/// Saved startup far-edge state recorded right after the primary window was
/// created, placed, and revealed before async GPU startup completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AppliedStartupFarEdge {
    pub placement: WindowPlacement,
    /// Emacs coordinate that `place_at_far_edge` requested on the native window.
    pub requested_emacs_position: EmacsPosition,
    /// Outer window size in Emacs pixels at the time `requested_emacs_position`
    /// was computed.
    pub placed_outer_size: EmacsSize,
    /// Outer position in Emacs pixels observed after initial reveal (including
    /// any OS workarea/Dock clamping performed by `orderFront:` on macOS).
    pub placed_emacs_position: Option<EmacsPosition>,
}

/// Outcome of applying a non-fixed placement to a newly created window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FarEdgePlacementOutcome {
    /// Nothing to apply (no placement, already fixed, or no display yet).
    NotApplied,
    /// Called `set_outer_position` on the native window.
    Applied {
        requested_emacs_position: EmacsPosition,
        placed_outer_size: EmacsSize,
    },
}

/// Decision for an already-applied startup placement when the primary window
/// becomes active after async GPU startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartupFarEdgeActivation {
    /// The window moved to a position unrelated to startup placement (for
    /// example, the user dragged it): leave it where it is.
    LeaveMovedWindowAlone,
    /// The window did not move away from startup placement and its outer size
    /// is unchanged (including macOS Dock clamping on reveal): do not issue a
    /// redundant move; retain `placement` for macOS toolbar adjustment if
    /// applicable.
    KeepInPlace,
    /// Reapply `placement` (for example, late WM decorations changed the outer
    /// size during GPU startup, or `outer_position()` was unreadable).
    Reapply,
}

/// Move a window that was just created when its placement cannot be expressed
/// in creation attributes (`Far` or `Keep` on either axis).
pub(super) fn place_at_far_edge(
    window: &dyn Window,
    placement: Option<WindowPlacement>,
) -> FarEdgePlacementOutcome {
    if let Some(placement) = placement
        && placement.fixed().is_none()
        && let Some(pos) = resolve_with_current(window, placement, None)
    {
        let placed_outer_size = EmacsSize::observe_live_outer(window);
        window.set_outer_position(pos.to_winit_position());
        return FarEdgePlacementOutcome::Applied {
            requested_emacs_position: pos,
            placed_outer_size,
        };
    }
    FarEdgePlacementOutcome::NotApplied
}

pub(super) fn decide_startup_far_edge_activation(
    applied: AppliedStartupFarEdge,
    current_emacs_position: Option<EmacsPosition>,
    current_outer_size: EmacsSize,
    resolved_emacs_position: Option<EmacsPosition>,
) -> StartupFarEdgeActivation {
    let stayed_put = match (applied.placed_emacs_position, current_emacs_position) {
        (Some(placed), Some(current)) => current == placed,
        _ => true,
    };
    let settled_at_requested = current_emacs_position == Some(applied.requested_emacs_position);
    let settled_at_resolved =
        current_emacs_position.is_some() && current_emacs_position == resolved_emacs_position;

    if !stayed_put && !settled_at_requested && !settled_at_resolved {
        return StartupFarEdgeActivation::LeaveMovedWindowAlone;
    }

    if current_emacs_position.is_none() {
        return StartupFarEdgeActivation::Reapply;
    }

    if current_outer_size != applied.placed_outer_size
        && applied.placement.has_far_edge()
        && !settled_at_resolved
    {
        return StartupFarEdgeActivation::Reapply;
    }

    StartupFarEdgeActivation::KeepInPlace
}

pub(super) fn activation_decision(
    window: &dyn Window,
    applied: AppliedStartupFarEdge,
) -> StartupFarEdgeActivation {
    let current_emacs_position = EmacsPosition::observe_live(window);
    let current_outer_size = EmacsSize::observe_live_outer(window);
    let resolved_emacs_position = resolve_with_current(window, applied.placement, None);
    decide_startup_far_edge_activation(
        applied,
        current_emacs_position,
        current_outer_size,
        resolved_emacs_position,
    )
}

/// Saved far-edge placement recorded before a macOS window's first external
/// `NSToolbar` attaches, so attaching the toolbar keeps the window's far edge
/// fixed (both when unclamped and when AppKit constrained the revealed window
/// above the Dock).
#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PlacementBeforeToolBar {
    pub placement: WindowPlacement,
    /// Outer position in Emacs pixels observed after the placement/reveal.
    pub settled_emacs_position: Option<EmacsPosition>,
    /// Outer window size in Emacs pixels at the time `settled_emacs_position`
    /// was observed.
    pub outer_size: EmacsSize,
}

#[cfg(any(target_os = "macos", test))]
impl PlacementBeforeToolBar {
    #[cfg(target_os = "macos")]
    pub(super) fn observe(window: &dyn Window, placement: WindowPlacement) -> Self {
        Self {
            placement,
            settled_emacs_position: EmacsPosition::observe_live(window),
            outer_size: EmacsSize::observe_live_outer(window),
        }
    }

    /// If `current` matches either the observed startup/move baseline or the
    /// live resolved far-edge coordinate, return a refreshed record capturing
    /// `(current, current_outer_size)` as the exact pre-toolbar baseline.
    pub(super) fn refresh_if_matched(
        &self,
        current: EmacsPosition,
        current_outer_size: EmacsSize,
        resolved: Option<EmacsPosition>,
    ) -> Option<Self> {
        if !self.placement.has_far_edge() {
            return None;
        }
        if self.settled_emacs_position == Some(current) || resolved == Some(current) {
            Some(Self {
                placement: self.placement,
                settled_emacs_position: Some(current),
                outer_size: current_outer_size,
            })
        } else {
            None
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn match_and_refresh(&self, window: &dyn Window) -> Option<Self> {
        let current = EmacsPosition::observe_live(window)?;
        let current_outer_size = EmacsSize::observe_live_outer(window);
        let resolved = resolve_with_current(window, self.placement, None);
        self.refresh_if_matched(current, current_outer_size, resolved)
    }

    /// Compute the adjusted outer position after the toolbar changes the
    /// window's outer size from `self.outer_size` to `new_outer_size`.
    pub(super) fn adjust_for_outer_size(
        &self,
        new_outer_size: EmacsSize,
        resolved_after: Option<EmacsPosition>,
    ) -> Option<EmacsPosition> {
        let delta_w = i64::from(new_outer_size.width) - i64::from(self.outer_size.width);
        let delta_h = i64::from(new_outer_size.height) - i64::from(self.outer_size.height);
        let shift = |axis_is_far: bool, old: Option<i32>, delta: i64, resolved: Option<i32>| {
            if axis_is_far {
                old.map(|coord| {
                    (i64::from(coord) - delta).clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                        as i32
                })
                .or(resolved)
            } else {
                old.or(resolved)
            }
        };
        let x = shift(
            self.placement.left.is_far(),
            self.settled_emacs_position.map(|p| p.x),
            delta_w,
            resolved_after.map(|p| p.x),
        )?;
        let y = shift(
            self.placement.top.is_far(),
            self.settled_emacs_position.map(|p| p.y),
            delta_h,
            resolved_after.map(|p| p.y),
        )?;
        Some(EmacsPosition::new(x, y))
    }

    #[cfg(target_os = "macos")]
    pub(super) fn post_tool_bar_position(&self, window: &dyn Window) -> Option<EmacsPosition> {
        let new_outer_size = EmacsSize::observe_live_outer(window);
        let resolved_after =
            resolve_with_current(window, self.placement, self.settled_emacs_position);
        self.adjust_for_outer_size(new_outer_size, resolved_after)
    }
}

/// The right and bottom ends of the display. GNU NS counts from the screen
/// with the menu bar, wherever the window is.
#[cfg(target_os = "macos")]
fn display_end(_window: &dyn Window) -> Option<EmacsPosition> {
    let main = super::macos_monitors::collect_macos_monitors()
        .into_iter()
        .next()?;
    let points = |pixels: i32| (f64::from(pixels) / main.scale).round() as i32;
    Some(EmacsPosition::new(
        points(main.x + main.width),
        points(main.y + main.height),
    ))
}

/// The right and bottom ends of the display. GNU X11 and W32 count from the
/// ends of the whole desktop.
#[cfg(not(target_os = "macos"))]
fn display_end(window: &dyn Window) -> Option<EmacsPosition> {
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
        .map(|(x, y)| EmacsPosition::from_physical(PhysicalPosition::new(x, y), scale))
}

#[cfg(test)]
mod tests {
    use super::{
        AppliedStartupFarEdge, EmacsPosition, EmacsSize, PlacementBeforeToolBar,
        StartupFarEdgeActivation, decide_startup_far_edge_activation,
    };
    use neomacs_display_protocol::{WindowEdgeOffset, WindowPlacement};

    fn far_placement() -> WindowPlacement {
        WindowPlacement {
            left: WindowEdgeOffset::Far(-10),
            top: WindowEdgeOffset::Far(-20),
        }
    }

    #[test]
    fn activation_keeps_window_in_place_when_already_at_startup_position_including_dock_clamp() {
        let applied = AppliedStartupFarEdge {
            placement: far_placement(),
            requested_emacs_position: EmacsPosition::new(1593, 884),
            placed_outer_size: EmacsSize::new(317, 176),
            // AppKit constrained the newly revealed window above the Dock.
            placed_emacs_position: Some(EmacsPosition::new(1593, 814)),
        };
        assert_eq!(
            decide_startup_far_edge_activation(
                applied,
                Some(EmacsPosition::new(1593, 814)),
                EmacsSize::new(317, 176),
                Some(EmacsPosition::new(1593, 884)),
            ),
            StartupFarEdgeActivation::KeepInPlace
        );
    }

    #[test]
    fn activation_leaves_window_alone_when_user_dragged_during_gpu_startup() {
        let applied = AppliedStartupFarEdge {
            placement: far_placement(),
            requested_emacs_position: EmacsPosition::new(900, 500),
            placed_outer_size: EmacsSize::new(317, 176),
            placed_emacs_position: Some(EmacsPosition::new(900, 500)),
        };
        assert_eq!(
            decide_startup_far_edge_activation(
                applied,
                Some(EmacsPosition::new(300, 200)),
                EmacsSize::new(317, 176),
                Some(EmacsPosition::new(900, 500)),
            ),
            StartupFarEdgeActivation::LeaveMovedWindowAlone
        );
    }

    #[test]
    fn activation_reapplies_when_async_move_settled_and_late_decorations_changed_outer_size() {
        // X11 async move reported (0, 0) immediately after set_outer_position,
        // settled at requested (900, 500), and late WM decorations grew outer
        // height by 28px shifting the resolved target to (900, 472).
        let applied = AppliedStartupFarEdge {
            placement: far_placement(),
            requested_emacs_position: EmacsPosition::new(900, 500),
            placed_outer_size: EmacsSize::new(317, 176),
            placed_emacs_position: Some(EmacsPosition::new(0, 0)),
        };
        assert_eq!(
            decide_startup_far_edge_activation(
                applied,
                Some(EmacsPosition::new(900, 500)),
                EmacsSize::new(317, 204),
                Some(EmacsPosition::new(900, 472)),
            ),
            StartupFarEdgeActivation::Reapply
        );
        // Platforms like Wayland where `outer_position()` is unavailable.
        let wayland = AppliedStartupFarEdge {
            placement: far_placement(),
            requested_emacs_position: EmacsPosition::new(900, 500),
            placed_outer_size: EmacsSize::new(317, 176),
            placed_emacs_position: None,
        };
        assert_eq!(
            decide_startup_far_edge_activation(
                wayland,
                None,
                EmacsSize::new(317, 176),
                Some(EmacsPosition::new(900, 500)),
            ),
            StartupFarEdgeActivation::Reapply
        );
    }

    #[test]
    fn toolbar_adjustment_shifts_dock_clamped_and_unclamped_far_edges_by_delta() {
        // Dock-clamped startup window (macmini: 990 - 176 = 814) gains a 20pt
        // toolbar (outer height 196) -> shifts up to 794 (990 - 196).
        let clamped = PlacementBeforeToolBar {
            placement: far_placement(),
            settled_emacs_position: Some(EmacsPosition::new(1593, 814)),
            outer_size: EmacsSize::new(317, 176),
        };
        assert_eq!(
            clamped.adjust_for_outer_size(
                EmacsSize::new(317, 196),
                Some(EmacsPosition::new(1593, 864)),
            ),
            Some(EmacsPosition::new(1593, 794))
        );

        // Unclamped window (`top = -100`: 1080 - 176 - 100 = 804) gains a 20pt
        // toolbar -> shifts up to 784 (1080 - 196 - 100).
        let unclamped = PlacementBeforeToolBar {
            placement: WindowPlacement {
                left: WindowEdgeOffset::Far(-10),
                top: WindowEdgeOffset::Far(-100),
            },
            settled_emacs_position: Some(EmacsPosition::new(1593, 804)),
            outer_size: EmacsSize::new(317, 176),
        };
        assert_eq!(
            unclamped.adjust_for_outer_size(
                EmacsSize::new(317, 196),
                Some(EmacsPosition::new(1593, 784)),
            ),
            Some(EmacsPosition::new(1593, 784))
        );

        // Mixed `left: Far(-10), top: Near(60)` leaves top at 60.
        let mixed = PlacementBeforeToolBar {
            placement: WindowPlacement {
                left: WindowEdgeOffset::Far(-10),
                top: WindowEdgeOffset::Near(60),
            },
            settled_emacs_position: Some(EmacsPosition::new(1593, 60)),
            outer_size: EmacsSize::new(317, 176),
        };
        assert_eq!(
            mixed.adjust_for_outer_size(
                EmacsSize::new(317, 196),
                Some(EmacsPosition::new(1593, 60)),
            ),
            Some(EmacsPosition::new(1593, 60))
        );

        // If a Dock-clamped window moved to its resolved coordinate (or resized)
        // before toolbar attachment, `refresh_if_matched` refreshes the baseline
        // so toolbar attachment shifts from the accepted geometry instead of
        // snapping back to the old Dock-clamped coordinate.
        let refreshed = clamped
            .refresh_if_matched(
                EmacsPosition::new(1593, 884),
                EmacsSize::new(317, 176),
                Some(EmacsPosition::new(1593, 884)),
            )
            .expect("resolved position matches");
        assert_eq!(
            refreshed.adjust_for_outer_size(
                EmacsSize::new(317, 196),
                Some(EmacsPosition::new(1593, 864)),
            ),
            Some(EmacsPosition::new(1593, 864))
        );
        // An unrelated user drag does not match.
        assert_eq!(
            clamped.refresh_if_matched(
                EmacsPosition::new(300, 200),
                EmacsSize::new(317, 176),
                Some(EmacsPosition::new(1593, 884)),
            ),
            None
        );
    }
}
