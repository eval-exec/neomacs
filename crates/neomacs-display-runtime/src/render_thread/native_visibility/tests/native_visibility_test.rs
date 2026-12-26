use super::*;
use crate::render_thread::frame_sched::{
    Cadence, DemandReason, FrameCoordinator, FrameDemand, Invalidation, LayerMask, NativeWindowId,
    PacingAction,
};
use neomacs_display_protocol::frame_time::observe_platform_now;
use std::time::Duration;

#[test]
fn reconcile_observation_restores_iconified_window_across_platforms() {
    let vis = NativeWindowVisibility::from_requested(WindowVisibility::Iconified);
    assert_eq!(
        vis,
        NativeWindowVisibility::Iconified(IconifyConfirmation::PendingMinimizeAck)
    );
    // Unconfirmed initial/programmatic minimize stays scheduler-eligible until
    // the OS confirms it (protects tiling WMs that ignore set_minimized(true)).
    assert!(vis.is_scheduler_visible());

    // Focus moving away while the OS explicitly reports `is_minimized == Some(false)`
    // (e.g. X11 tiling WM ignoring `set_minimized(true)`) must NOT falsely
    // confirm minimize or emit `Iconified`.
    let (vis, effects) = vis.reconcile_observation(NativeVisibilityObservation::FocusChanged {
        focused: false,
        is_minimized: Some(false),
    });
    assert_eq!(
        vis,
        NativeWindowVisibility::Iconified(IconifyConfirmation::PendingMinimizeAck)
    );
    assert_eq!(effects, NativeVisibilityEffects::NONE);

    // Stale pre-minimize RedrawRequested or SurfaceResized while waiting for OS
    // minimize acknowledgment must NOT falsely deiconify.
    let (vis, effects) = vis.reconcile_observation(NativeVisibilityObservation::RedrawRequested {
        is_minimized: Some(false),
    });
    assert_eq!(
        vis,
        NativeWindowVisibility::Iconified(IconifyConfirmation::PendingMinimizeAck)
    );
    assert_eq!(effects, NativeVisibilityEffects::NONE);

    let (vis, effects) = vis.reconcile_observation(NativeVisibilityObservation::SurfaceResized {
        non_empty: true,
        is_minimized: Some(false),
    });
    assert_eq!(
        vis,
        NativeWindowVisibility::Iconified(IconifyConfirmation::PendingMinimizeAck)
    );
    assert_eq!(effects, NativeVisibilityEffects::NONE);

    // Windows WM_KILLFOCUS / X11 Unmap / macOS miniaturize confirms programmatic
    // minimization and emits Iconified once (matching GNU `xterm.c:20072` /
    // `w32term.c:5822` so `special-event-map` iconify handlers run for C-z).
    let (vis, effects) = vis.reconcile_observation(NativeVisibilityObservation::FocusChanged {
        focused: false,
        is_minimized: Some(true),
    });
    assert_eq!(
        vis,
        NativeWindowVisibility::Iconified(IconifyConfirmation::Confirmed)
    );
    assert_eq!(
        effects,
        NativeVisibilityEffects {
            iconify_transition: Some(WindowIconifyTransition::Iconified),
            scheduler_visible: Some(false),
            restore_refresh: RestoreRefresh::None,
        }
    );

    // Subsequent minimize-confirmed observations do NOT emit duplicate Iconified.
    let (vis, effects) = vis.reconcile_observation(NativeVisibilityObservation::OccludedChanged {
        occluded: true,
        is_minimized: Some(true),
    });
    assert_eq!(
        vis,
        NativeWindowVisibility::Iconified(IconifyConfirmation::Confirmed)
    );
    assert_eq!(effects, NativeVisibilityEffects::NONE);

    // Restoring from Windows taskbar / macOS dock / X11 / Wayland delivers
    // Focused(true) -> transitions to Visible, emits Deiconified, restores
    // scheduler visibility, and requests surface + geometry refresh.
    let (vis, effects) = vis.reconcile_observation(NativeVisibilityObservation::FocusChanged {
        focused: true,
        is_minimized: Some(false),
    });
    assert_eq!(vis, NativeWindowVisibility::Visible);
    assert_eq!(
        effects,
        NativeVisibilityEffects {
            iconify_transition: Some(WindowIconifyTransition::Deiconified),
            scheduler_visible: Some(true),
            restore_refresh: RestoreRefresh::SurfaceFullscreenAndPosition,
        }
    );

    // A second Focused(true) while already Visible is a no-op.
    let (vis, effects) = vis.reconcile_observation(NativeVisibilityObservation::FocusChanged {
        focused: true,
        is_minimized: Some(false),
    });
    assert_eq!(vis, NativeWindowVisibility::Visible);
    assert_eq!(effects, NativeVisibilityEffects::NONE);
}

#[test]
fn reconcile_observation_handles_non_activating_restore_wayland_and_win32_moved() {
    let confirmed = NativeWindowVisibility::Iconified(IconifyConfirmation::Confirmed);

    // Non-activating Windows restore (SW_SHOWNOACTIVATE) delivers RedrawRequested.
    let (vis, effects) =
        confirmed.reconcile_observation(NativeVisibilityObservation::RedrawRequested {
            is_minimized: Some(false),
        });
    assert_eq!(vis, NativeWindowVisibility::Visible);
    assert_eq!(
        effects.iconify_transition,
        Some(WindowIconifyTransition::Deiconified)
    );
    assert_eq!(effects.scheduler_visible, Some(true));
    assert_eq!(
        effects.restore_refresh,
        RestoreRefresh::SurfaceFullscreenAndPosition
    );

    // macOS / X11 un-occluded restore without focus.
    let (vis, effects) =
        confirmed.reconcile_observation(NativeVisibilityObservation::OccludedChanged {
            occluded: false,
            is_minimized: Some(false),
        });
    assert_eq!(vis, NativeWindowVisibility::Visible);
    assert_eq!(
        effects.iconify_transition,
        Some(WindowIconifyTransition::Deiconified)
    );

    // Wayland (`is_minimized == None`) non-activating restore: Occluded(true)
    // confirms programmatic minimize once, then Occluded(false) restores
    // visibility without requiring focus or user input.
    let (vis, effects) = NativeWindowVisibility::from_requested(WindowVisibility::Iconified)
        .reconcile_observation(NativeVisibilityObservation::OccludedChanged {
            occluded: true,
            is_minimized: None,
        });
    assert_eq!(
        vis,
        NativeWindowVisibility::Iconified(IconifyConfirmation::Confirmed)
    );
    assert_eq!(
        effects.iconify_transition,
        Some(WindowIconifyTransition::Iconified)
    );
    let (vis, effects) = vis.reconcile_observation(NativeVisibilityObservation::OccludedChanged {
        occluded: false,
        is_minimized: None,
    });
    assert_eq!(vis, NativeWindowVisibility::Visible);
    assert_eq!(
        effects.iconify_transition,
        Some(WindowIconifyTransition::Deiconified)
    );
    assert_eq!(effects.scheduler_visible, Some(true));
    assert_eq!(
        effects.restore_refresh,
        RestoreRefresh::SurfaceFullscreenAndPosition
    );

    // Wayland / tiling WM that ignores set_minimized(true): user input recovers.
    let pending = NativeWindowVisibility::Iconified(IconifyConfirmation::PendingMinimizeAck);
    let (vis, effects) = pending
        .reconcile_observation(NativeVisibilityObservation::UserInput { is_minimized: None });
    assert_eq!(vis, NativeWindowVisibility::Visible);
    assert_eq!(
        effects.iconify_transition,
        Some(WindowIconifyTransition::Deiconified)
    );

    // OS-initiated titlebar minimize (Visible -> Iconified).
    let (vis, effects) = NativeWindowVisibility::Visible.reconcile_observation(
        NativeVisibilityObservation::FocusChanged {
            focused: false,
            is_minimized: Some(true),
        },
    );
    assert_eq!(
        vis,
        NativeWindowVisibility::Iconified(IconifyConfirmation::Confirmed)
    );
    assert_eq!(
        effects,
        NativeVisibilityEffects {
            iconify_transition: Some(WindowIconifyTransition::Iconified),
            scheduler_visible: Some(false),
            restore_refresh: RestoreRefresh::None,
        }
    );

    // Unfocused Win32 programmatic minimize (`PendingMinimizeAck` with no
    // FocusChanged(false)): WM_WINDOWPOSCHANGED -> Moved(-32000, -32000) with
    // `is_minimized == Some(true)` confirms minimize, then passive restore
    // Moved(x, y) with `is_minimized == Some(false)` restores visibility while
    // leaving outer-position publication to `WindowEvent::Moved` so a restore
    // to a changed coordinate still fires `move-frame-functions`.
    let pending = NativeWindowVisibility::from_requested(WindowVisibility::Iconified);
    let (vis, effects) =
        pending.reconcile_observation(NativeVisibilityObservation::PositionChanged {
            is_minimized: Some(false),
        });
    assert_eq!(
        vis,
        NativeWindowVisibility::Iconified(IconifyConfirmation::PendingMinimizeAck)
    );
    assert_eq!(effects, NativeVisibilityEffects::NONE);
    let (vis, effects) = vis.reconcile_observation(NativeVisibilityObservation::PositionChanged {
        is_minimized: Some(true),
    });
    assert_eq!(
        vis,
        NativeWindowVisibility::Iconified(IconifyConfirmation::Confirmed)
    );
    assert_eq!(
        effects.iconify_transition,
        Some(WindowIconifyTransition::Iconified)
    );
    let (vis, effects) = vis.reconcile_observation(NativeVisibilityObservation::PositionChanged {
        is_minimized: Some(false),
    });
    assert_eq!(vis, NativeWindowVisibility::Visible);
    assert_eq!(
        effects,
        NativeVisibilityEffects {
            iconify_transition: Some(WindowIconifyTransition::Deiconified),
            scheduler_visible: Some(true),
            restore_refresh: RestoreRefresh::SurfaceAndFullscreenOnly,
        }
    );
    assert!(effects.restore_refresh.needs_surface_refresh());
    assert!(!effects.restore_refresh.publishes_position());

    // Explicitly invisible (`make-frame-invisible`) frames never transition.
    for obs in [
        NativeVisibilityObservation::FocusChanged {
            focused: true,
            is_minimized: Some(false),
        },
        NativeVisibilityObservation::OccludedChanged {
            occluded: false,
            is_minimized: Some(false),
        },
        NativeVisibilityObservation::PositionChanged {
            is_minimized: Some(false),
        },
        NativeVisibilityObservation::UserInput { is_minimized: None },
    ] {
        let (vis, effects) = NativeWindowVisibility::Invisible.reconcile_observation(obs);
        assert_eq!(vis, NativeWindowVisibility::Invisible);
        assert_eq!(effects, NativeVisibilityEffects::NONE);
    }
}

#[test]
fn programmatic_requests_preserve_confirmed_iconify_and_drive_scheduler_and_restore_refresh() {
    // Visible -> Iconified keeps scheduler eligibility until the OS confirms
    // the minimize (so a tiling WM that ignores set_minimized(true) never
    // freezes repainting).
    let (vis, effects) =
        NativeWindowVisibility::Visible.apply_programmatic_request(WindowVisibility::Iconified);
    assert_eq!(
        vis,
        NativeWindowVisibility::Iconified(IconifyConfirmation::PendingMinimizeAck)
    );
    assert_eq!(effects, NativeVisibilityEffects::NONE);

    // Redundant programmatic Iconified on an already-Confirmed frame MUST keep
    // Confirmed (never downgrade back to PendingMinimizeAck and double-emit).
    let confirmed = NativeWindowVisibility::Iconified(IconifyConfirmation::Confirmed);
    let (vis, effects) = confirmed.apply_programmatic_request(WindowVisibility::Iconified);
    assert_eq!(vis, confirmed);
    assert_eq!(effects, NativeVisibilityEffects::NONE);

    // Programmatic make-frame-visible from Confirmed/Invisible restores
    // scheduler visibility (`Some(true)`) + swapchain/geometry refresh;
    // from PendingMinimizeAck it keeps eligibility (`None`) + refresh.
    let (vis, effects) = NativeWindowVisibility::Iconified(IconifyConfirmation::PendingMinimizeAck)
        .apply_programmatic_request(WindowVisibility::Visible);
    assert_eq!(vis, NativeWindowVisibility::Visible);
    assert_eq!(
        effects,
        NativeVisibilityEffects {
            iconify_transition: None,
            scheduler_visible: None,
            restore_refresh: RestoreRefresh::SurfaceFullscreenAndPosition,
        }
    );
    for hidden in [
        NativeWindowVisibility::Iconified(IconifyConfirmation::Confirmed),
        NativeWindowVisibility::Invisible,
    ] {
        let (vis, effects) = hidden.apply_programmatic_request(WindowVisibility::Visible);
        assert_eq!(vis, NativeWindowVisibility::Visible);
        assert_eq!(
            effects,
            NativeVisibilityEffects {
                iconify_transition: None,
                scheduler_visible: Some(true),
                restore_refresh: RestoreRefresh::SurfaceFullscreenAndPosition,
            }
        );
    }

    // PendingMinimizeAck -> Invisible suspends scheduler eligibility;
    // Confirmed -> Invisible is already ineligible.
    let (vis, effects) = NativeWindowVisibility::Iconified(IconifyConfirmation::PendingMinimizeAck)
        .apply_programmatic_request(WindowVisibility::Invisible);
    assert_eq!(vis, NativeWindowVisibility::Invisible);
    assert_eq!(
        effects,
        NativeVisibilityEffects {
            iconify_transition: None,
            scheduler_visible: Some(false),
            restore_refresh: RestoreRefresh::None,
        }
    );
    assert_eq!(
        confirmed.apply_programmatic_request(WindowVisibility::Invisible),
        (
            NativeWindowVisibility::Invisible,
            NativeVisibilityEffects::NONE
        )
    );

    // Position publication is allowed ONLY when Visible and not OS-minimized.
    assert!(NativeWindowVisibility::Visible.allows_position_publication(Some(false)));
    assert!(NativeWindowVisibility::Visible.allows_position_publication(None));
    assert!(!NativeWindowVisibility::Visible.allows_position_publication(Some(true)));
    assert!(!confirmed.allows_position_publication(Some(false)));
    assert!(!NativeWindowVisibility::Invisible.allows_position_publication(Some(false)));
}

#[test]
fn reconcile_adoption_seeds_scheduler_and_republishes_pre_adoption_minimize_once() {
    assert_eq!(
        NativeWindowVisibility::Iconified(IconifyConfirmation::Confirmed)
            .reconcile_adoption(Some(true)),
        (
            NativeWindowVisibility::Iconified(IconifyConfirmation::Confirmed),
            NativeVisibilityEffects {
                iconify_transition: Some(WindowIconifyTransition::Iconified),
                scheduler_visible: Some(false),
                restore_refresh: RestoreRefresh::None,
            },
        )
    );
    assert_eq!(
        NativeWindowVisibility::Visible.reconcile_adoption(Some(true)),
        (
            NativeWindowVisibility::Iconified(IconifyConfirmation::Confirmed),
            NativeVisibilityEffects {
                iconify_transition: Some(WindowIconifyTransition::Iconified),
                scheduler_visible: Some(false),
                restore_refresh: RestoreRefresh::None,
            },
        )
    );
    assert_eq!(
        NativeWindowVisibility::Iconified(IconifyConfirmation::PendingMinimizeAck)
            .reconcile_adoption(Some(true)),
        (
            NativeWindowVisibility::Iconified(IconifyConfirmation::Confirmed),
            NativeVisibilityEffects {
                iconify_transition: Some(WindowIconifyTransition::Iconified),
                scheduler_visible: Some(false),
                restore_refresh: RestoreRefresh::None,
            },
        )
    );
    assert_eq!(
        NativeWindowVisibility::Iconified(IconifyConfirmation::PendingMinimizeAck)
            .reconcile_adoption(Some(false)),
        (
            NativeWindowVisibility::Iconified(IconifyConfirmation::PendingMinimizeAck),
            NativeVisibilityEffects {
                iconify_transition: None,
                scheduler_visible: Some(true),
                restore_refresh: RestoreRefresh::None,
            },
        )
    );
    assert_eq!(
        NativeWindowVisibility::Visible.reconcile_adoption(Some(false)),
        (
            NativeWindowVisibility::Visible,
            NativeVisibilityEffects {
                iconify_transition: None,
                scheduler_visible: Some(true),
                restore_refresh: RestoreRefresh::None,
            },
        )
    );
    assert_eq!(
        NativeWindowVisibility::Invisible.reconcile_adoption(Some(true)),
        (
            NativeWindowVisibility::Invisible,
            NativeVisibilityEffects {
                iconify_transition: None,
                scheduler_visible: Some(false),
                restore_refresh: RestoreRefresh::None,
            },
        )
    );
}

#[test]
fn native_visibility_effects_drive_frame_coordinator_eligibility_and_recovery_redraw() {
    let mut coordinator = FrameCoordinator::new();
    let win = NativeWindowId(0x1000);
    let now = observe_platform_now();

    // Programmatic C-z iconify stays eligible until the OS confirms minimize
    // (protects tiling WMs that ignore set_minimized(true)).
    let (vis, pending_effects) =
        NativeWindowVisibility::Visible.apply_programmatic_request(WindowVisibility::Iconified);
    assert_eq!(pending_effects, NativeVisibilityEffects::NONE);
    assert!(coordinator.is_eligible(win));

    // Once the OS confirms minimize, FrameCoordinator suspends eligibility.
    let (vis, ack) = vis.reconcile_observation(NativeVisibilityObservation::FocusChanged {
        focused: false,
        is_minimized: Some(true),
    });
    assert_eq!(ack.scheduler_visible, Some(false));
    assert_eq!(
        coordinator.set_visible(win, ack.scheduler_visible.unwrap()),
        PacingAction::Sleep
    );
    assert!(!coordinator.is_eligible(win));

    // Demand arriving while minimized is retained without waking the display.
    let demand = FrameDemand {
        invalidation: Invalidation::CompositeOnly {
            layers: LayerMask::ROOT_CONTENT,
        },
        cadence: Cadence::NextPresentation,
        reason: DemandReason::EditorCommit,
    };
    assert_eq!(
        coordinator.submit_demand(win, demand, now),
        PacingAction::Sleep
    );

    // Restoring the window regains eligibility and issues one recovery redraw.
    let (vis, restore) = vis.reconcile_observation(NativeVisibilityObservation::FocusChanged {
        focused: true,
        is_minimized: Some(false),
    });
    assert_eq!(vis, NativeWindowVisibility::Visible);
    assert_eq!(restore.scheduler_visible, Some(true));
    assert_eq!(
        coordinator.set_visible(win, restore.scheduler_visible.unwrap()),
        PacingAction::RequestRedraw
    );
    assert!(coordinator.is_eligible(win));

    // Verify deadlines remain quiet when hidden with future wakeups.
    let (_vis, hide) = vis.apply_programmatic_request(WindowVisibility::Invisible);
    assert_eq!(
        coordinator.set_visible(win, hide.scheduler_visible.unwrap()),
        PacingAction::Sleep
    );
    assert!(!coordinator.is_eligible(win));
    let _ = coordinator.submit_demand(
        win,
        FrameDemand {
            invalidation: Invalidation::CompositeOnly {
                layers: LayerMask::CURSOR_EFFECTS,
            },
            cadence: Cadence::At(now.plus(Duration::from_millis(500))),
            reason: DemandReason::FiniteEffect,
        },
        now,
    );
    let service = coordinator.service_deadlines(now.plus(Duration::from_millis(600)));
    assert!(service.redraw.is_empty());
    assert_eq!(
        service.wake,
        crate::render_thread::frame_sched::LoopWake::Idle
    );
}
