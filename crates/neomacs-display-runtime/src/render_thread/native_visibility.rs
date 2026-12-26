//! Strongly-typed native OS window visibility and iconification state machine.
//!
//! Models top-level GUI window visibility (`Visible`, `Iconified`, `Invisible`)
//! together with OS minimize acknowledgment (`IconifyConfirmation`) so invalid
//! states (such as an unconfirmed minimize on a visible or withdrawn window)
//! are unrepresentable at compile time.
//!
//! Every visibility change — whether triggered by an OS window event, a
//! programmatic Emacs command (`iconify-frame`, `make-frame-visible`,
//! `make-frame-invisible`), or primary-frame adoption — reduces to an explicit
//! [`NativeVisibilityEffects`] value applied at a single render-thread seam.

use crate::thread_comm::{WindowIconifyTransition, WindowVisibility};

/// Whether the OS has confirmed a programmatic minimize request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IconifyConfirmation {
    /// Programmatic `set_minimized(true)` was just issued; passive events
    /// already in flight (such as a queued `RedrawRequested`, `SurfaceResized`,
    /// or `Moved`) must not falsely deiconify before the OS acknowledges the
    /// minimize.
    PendingMinimizeAck,
    /// The OS confirmed minimization (via `is_minimized() == Some(true)`,
    /// focus loss, occlusion, or an OS-initiated minimize). Any authoritative
    /// restored signal transitions back to [`NativeWindowVisibility::Visible`].
    Confirmed,
}

/// Authoritative native window visibility state for a top-level GUI frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NativeWindowVisibility {
    Visible,
    Iconified(IconifyConfirmation),
    Invisible,
}

/// Native window event observation fed into [`NativeWindowVisibility::reconcile_observation`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NativeVisibilityObservation {
    FocusChanged {
        focused: bool,
        is_minimized: Option<bool>,
    },
    OccludedChanged {
        occluded: bool,
        is_minimized: Option<bool>,
    },
    SurfaceResized {
        non_empty: bool,
        is_minimized: Option<bool>,
    },
    PositionChanged {
        is_minimized: Option<bool>,
    },
    RedrawRequested {
        is_minimized: Option<bool>,
    },
    UserInput {
        is_minimized: Option<bool>,
    },
}

impl NativeVisibilityObservation {
    pub(super) const fn is_minimized(self) -> Option<bool> {
        match self {
            Self::FocusChanged { is_minimized, .. }
            | Self::OccludedChanged { is_minimized, .. }
            | Self::SurfaceResized { is_minimized, .. }
            | Self::PositionChanged { is_minimized }
            | Self::RedrawRequested { is_minimized }
            | Self::UserInput { is_minimized } => is_minimized,
        }
    }
}

/// Surface and geometry refresh required when a frame becomes visible again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum RestoreRefresh {
    /// No surface reconfiguration or geometry refresh needed.
    #[default]
    None,
    /// Reconfigure swapchain, mark dirty, and re-observe fullscreen, but leave
    /// outer-position publication to the caller (e.g. `WindowEvent::Moved`,
    /// which immediately publishes the move with its own `WindowMoveNotify` so
    /// `move-frame-functions` is not shadowed by a prior `PositionOnly` sync).
    SurfaceAndFullscreenOnly,
    /// Reconfigure swapchain, mark dirty, re-observe fullscreen, and publish
    /// the real outer position (`PositionOnly`) for restores that do not carry
    /// a `WindowEvent::Moved` payload.
    SurfaceFullscreenAndPosition,
}

impl RestoreRefresh {
    pub(super) const fn needs_surface_refresh(self) -> bool {
        !matches!(self, Self::None)
    }

    pub(super) const fn publishes_position(self) -> bool {
        matches!(self, Self::SurfaceFullscreenAndPosition)
    }
}

/// Side effects that the render thread must apply atomically after a
/// [`NativeWindowVisibility`] state transition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct NativeVisibilityEffects {
    /// Optional GNU `ICONIFY_EVENT` / `DEICONIFY_EVENT` to send to Emacs.
    pub iconify_transition: Option<WindowIconifyTransition>,
    /// Update `FrameCoordinator::set_visible` to this eligibility when `Some`.
    pub scheduler_visible: Option<bool>,
    /// Swapchain reconfiguration and post-restore geometry synchronization.
    pub restore_refresh: RestoreRefresh,
}

impl NativeVisibilityEffects {
    pub(super) const NONE: Self = Self {
        iconify_transition: None,
        scheduler_visible: None,
        restore_refresh: RestoreRefresh::None,
    };

    pub(super) const fn is_empty(self) -> bool {
        self.iconify_transition.is_none()
            && self.scheduler_visible.is_none()
            && !self.restore_refresh.needs_surface_refresh()
    }
}

/// Outcome of applying `WindowCommand::SetWindowVisibility` through
/// [`super::frame_windows::GuiFrameWindowManager`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SetVisibilityOutcome {
    /// Target frame ID is neither materialized nor queued for creation.
    Unknown,
    /// Target frame is still in `pending_creates`; its initial visibility was
    /// updated and will take effect when materialized.
    PendingCreateUpdated,
    /// Target frame window was updated; apply `effects` using the window's
    /// resolved Emacs frame ID (`target_fid`) and scheduler identity (`sched_id`).
    Applied {
        target_fid: u64,
        sched_id: u64,
        effects: NativeVisibilityEffects,
    },
}

impl NativeWindowVisibility {
    pub(super) const fn from_requested(visibility: WindowVisibility) -> Self {
        match visibility {
            WindowVisibility::Visible => Self::Visible,
            WindowVisibility::Iconified => Self::Iconified(IconifyConfirmation::PendingMinimizeAck),
            WindowVisibility::Invisible => Self::Invisible,
        }
    }

    /// Whether `FrameCoordinator` should treat this window as visible/eligible
    /// for frame presentation and ambient pacing.
    ///
    /// Only explicitly withdrawn (`Invisible`) and OS-confirmed minimized
    /// (`Iconified(Confirmed)`) windows suspend presentation eligibility;
    /// `PendingMinimizeAck` remains eligible until the OS actually confirms
    /// minimization so tiling WMs that ignore `set_minimized(true)` never
    /// freeze a still-mapped window at creation, adoption, or runtime.
    pub(super) const fn is_scheduler_visible(self) -> bool {
        matches!(
            self,
            Self::Visible | Self::Iconified(IconifyConfirmation::PendingMinimizeAck)
        )
    }

    /// Whether an observed outer position reflects a real on-screen window
    /// location safe to publish to Emacs.
    ///
    /// Suppresses publication while iconified, invisible, or reported minimized
    /// by the OS so Win32's off-screen iconic coordinates (`-32000, -32000`)
    /// never overwrite Emacs's `left`/`top` frame parameters.
    pub(super) const fn allows_position_publication(self, live_is_minimized: Option<bool>) -> bool {
        matches!(self, Self::Visible) && !matches!(live_is_minimized, Some(true))
    }

    pub(super) const fn as_window_visibility(self) -> WindowVisibility {
        match self {
            Self::Visible => WindowVisibility::Visible,
            Self::Iconified(_) => WindowVisibility::Iconified,
            Self::Invisible => WindowVisibility::Invisible,
        }
    }

    /// Apply a programmatic Emacs visibility command (`iconify-frame`,
    /// `make-frame-visible`, `make-frame-invisible`).
    ///
    /// Preserves an existing [`IconifyConfirmation`] on redundant
    /// `Iconified -> Iconified` requests so an already-confirmed minimize is
    /// not downgraded back to `PendingMinimizeAck` (which would emit a
    /// duplicate `ICONIFY_EVENT`).
    pub(super) const fn apply_programmatic_request(
        self,
        requested: WindowVisibility,
    ) -> (Self, NativeVisibilityEffects) {
        match (self, requested) {
            (Self::Visible, WindowVisibility::Visible)
            | (Self::Invisible, WindowVisibility::Invisible) => {
                (self, NativeVisibilityEffects::NONE)
            }
            (Self::Iconified(confirmation), WindowVisibility::Iconified) => {
                (Self::Iconified(confirmation), NativeVisibilityEffects::NONE)
            }
            (Self::Visible, WindowVisibility::Iconified) => (
                // Preserve scheduler eligibility until the OS confirms the
                // minimize (`PendingMinimizeAck -> Confirmed`): if a tiling WM
                // ignores `set_minimized(true)`, the still-visible window must
                // keep repainting instead of freezing in `FrameCoordinator`.
                Self::Iconified(IconifyConfirmation::PendingMinimizeAck),
                NativeVisibilityEffects::NONE,
            ),
            (Self::Invisible, WindowVisibility::Iconified) => (
                // `apply_window_visibility(Iconified)` maps the withdrawn window
                // (`set_visible(true); set_minimized(true)`), so keep it
                // scheduler-eligible until the OS confirms minimization.
                Self::Iconified(IconifyConfirmation::PendingMinimizeAck),
                NativeVisibilityEffects {
                    iconify_transition: None,
                    scheduler_visible: Some(true),
                    restore_refresh: RestoreRefresh::None,
                },
            ),
            (
                Self::Visible | Self::Iconified(IconifyConfirmation::PendingMinimizeAck),
                WindowVisibility::Invisible,
            ) => (
                Self::Invisible,
                NativeVisibilityEffects {
                    iconify_transition: None,
                    scheduler_visible: Some(false),
                    restore_refresh: RestoreRefresh::None,
                },
            ),
            (Self::Iconified(IconifyConfirmation::Confirmed), WindowVisibility::Invisible) => {
                (Self::Invisible, NativeVisibilityEffects::NONE)
            }
            (
                Self::Iconified(IconifyConfirmation::PendingMinimizeAck),
                WindowVisibility::Visible,
            ) => (
                Self::Visible,
                NativeVisibilityEffects {
                    iconify_transition: None,
                    scheduler_visible: None,
                    restore_refresh: RestoreRefresh::SurfaceFullscreenAndPosition,
                },
            ),
            (
                Self::Iconified(IconifyConfirmation::Confirmed) | Self::Invisible,
                WindowVisibility::Visible,
            ) => (
                Self::Visible,
                NativeVisibilityEffects {
                    iconify_transition: None,
                    scheduler_visible: Some(true),
                    restore_refresh: RestoreRefresh::SurfaceFullscreenAndPosition,
                },
            ),
        }
    }

    /// Reconcile initial native visibility at primary-frame adoption.
    ///
    /// If a native minimize arrived while the primary window was still unkeyed
    /// (`emacs_frame_id == 0`), `InputRoute::resolve` discarded the pre-adoption
    /// `WindowIconifyChanged` event. Adopting a confirmed-iconified (or
    /// currently OS-minimized) window republishes `Iconified` once for the real
    /// frame ID, while `PendingMinimizeAck` with `live_is_minimized != Some(true)`
    /// waits for OS confirmation so no duplicate notification is sent.
    pub(super) const fn reconcile_adoption(
        self,
        live_is_minimized: Option<bool>,
    ) -> (Self, NativeVisibilityEffects) {
        let (next, transition) = match self {
            Self::Invisible => (Self::Invisible, None),
            Self::Iconified(IconifyConfirmation::Confirmed) => (
                Self::Iconified(IconifyConfirmation::Confirmed),
                Some(WindowIconifyTransition::Iconified),
            ),
            Self::Iconified(IconifyConfirmation::PendingMinimizeAck) => {
                if matches!(live_is_minimized, Some(true)) {
                    (
                        Self::Iconified(IconifyConfirmation::Confirmed),
                        Some(WindowIconifyTransition::Iconified),
                    )
                } else {
                    (
                        Self::Iconified(IconifyConfirmation::PendingMinimizeAck),
                        None,
                    )
                }
            }
            Self::Visible => {
                if matches!(live_is_minimized, Some(true)) {
                    (
                        Self::Iconified(IconifyConfirmation::Confirmed),
                        Some(WindowIconifyTransition::Iconified),
                    )
                } else {
                    (Self::Visible, None)
                }
            }
        };
        (
            next,
            NativeVisibilityEffects {
                iconify_transition: transition,
                scheduler_visible: Some(next.is_scheduler_visible()),
                restore_refresh: RestoreRefresh::None,
            },
        )
    }

    /// Reconcile native OS visibility against an observed window event.
    ///
    /// Mirrors GNU Emacs 31.1 `ICONIFY_EVENT` / `DEICONIFY_EVENT` transitions
    /// across Win32 (`src/w32term.c:5822-5905`), X11 (`src/xterm.c:18786-18810`,
    /// `20072-20081`), AppKit (`src/nsterm.m:8758-8804`), and Wayland
    /// (`src/pgtkterm.c:5598-5677`).
    pub(super) const fn reconcile_observation(
        self,
        observation: NativeVisibilityObservation,
    ) -> (Self, NativeVisibilityEffects) {
        match self {
            // Explicitly withdrawn (`make-frame-invisible`) frames are never
            // iconified or deiconified by OS minimize/restore observations.
            Self::Invisible => (Self::Invisible, NativeVisibilityEffects::NONE),
            Self::Visible => {
                if matches!(observation.is_minimized(), Some(true)) {
                    (
                        Self::Iconified(IconifyConfirmation::Confirmed),
                        NativeVisibilityEffects {
                            iconify_transition: Some(WindowIconifyTransition::Iconified),
                            scheduler_visible: Some(false),
                            restore_refresh: RestoreRefresh::None,
                        },
                    )
                } else {
                    (Self::Visible, NativeVisibilityEffects::NONE)
                }
            }
            Self::Iconified(IconifyConfirmation::PendingMinimizeAck) => {
                if matches!(observation.is_minimized(), Some(true)) {
                    return (
                        Self::Iconified(IconifyConfirmation::Confirmed),
                        NativeVisibilityEffects {
                            iconify_transition: Some(WindowIconifyTransition::Iconified),
                            scheduler_visible: Some(false),
                            restore_refresh: RestoreRefresh::None,
                        },
                    );
                }
                match observation {
                    // Confirm on focus loss only when the backend cannot report
                    // minimized state (Wayland `is_minimized == None`). When
                    // the OS explicitly reports `is_minimized == Some(false)`
                    // (e.g. a tiling WM on X11 that ignored `set_minimized`),
                    // focus moving to another window is not a minimization.
                    // `Occluded(true)` still confirms across all backends
                    // (including non-EWMH X11 WMs whose `UnmapNotify` emits
                    // `Occluded(true)` without setting `_NET_WM_STATE_HIDDEN`).
                    NativeVisibilityObservation::FocusChanged {
                        focused: false,
                        is_minimized: Some(true) | None,
                    }
                    | NativeVisibilityObservation::OccludedChanged { occluded: true, .. } => (
                        Self::Iconified(IconifyConfirmation::Confirmed),
                        NativeVisibilityEffects {
                            iconify_transition: Some(WindowIconifyTransition::Iconified),
                            scheduler_visible: Some(false),
                            restore_refresh: RestoreRefresh::None,
                        },
                    ),
                    NativeVisibilityObservation::FocusChanged { focused: true, .. }
                    | NativeVisibilityObservation::UserInput { .. } => (
                        Self::Visible,
                        NativeVisibilityEffects {
                            iconify_transition: Some(WindowIconifyTransition::Deiconified),
                            scheduler_visible: None,
                            restore_refresh: RestoreRefresh::SurfaceFullscreenAndPosition,
                        },
                    ),
                    NativeVisibilityObservation::FocusChanged {
                        focused: false,
                        is_minimized: Some(false),
                    }
                    | NativeVisibilityObservation::OccludedChanged {
                        occluded: false, ..
                    }
                    | NativeVisibilityObservation::SurfaceResized { .. }
                    | NativeVisibilityObservation::PositionChanged { .. }
                    | NativeVisibilityObservation::RedrawRequested { .. } => (
                        Self::Iconified(IconifyConfirmation::PendingMinimizeAck),
                        NativeVisibilityEffects::NONE,
                    ),
                }
            }
            Self::Iconified(IconifyConfirmation::Confirmed) => {
                if matches!(observation.is_minimized(), Some(true)) {
                    return (
                        Self::Iconified(IconifyConfirmation::Confirmed),
                        NativeVisibilityEffects::NONE,
                    );
                }
                match observation {
                    NativeVisibilityObservation::PositionChanged {
                        is_minimized: Some(false),
                    } => (
                        Self::Visible,
                        NativeVisibilityEffects {
                            iconify_transition: Some(WindowIconifyTransition::Deiconified),
                            scheduler_visible: Some(true),
                            // Leave outer-position publication to the caller
                            // (`WindowEvent::Moved`) so a restore to a changed
                            // coordinate still fires `move-frame-functions`
                            // instead of being shadowed by `PositionOnly`.
                            restore_refresh: RestoreRefresh::SurfaceAndFullscreenOnly,
                        },
                    ),
                    NativeVisibilityObservation::FocusChanged { focused: true, .. }
                    | NativeVisibilityObservation::UserInput { .. }
                    | NativeVisibilityObservation::OccludedChanged {
                        occluded: false, ..
                    }
                    | NativeVisibilityObservation::SurfaceResized {
                        non_empty: true,
                        is_minimized: Some(false),
                    }
                    | NativeVisibilityObservation::RedrawRequested {
                        is_minimized: Some(false),
                    } => (
                        Self::Visible,
                        NativeVisibilityEffects {
                            iconify_transition: Some(WindowIconifyTransition::Deiconified),
                            scheduler_visible: Some(true),
                            restore_refresh: RestoreRefresh::SurfaceFullscreenAndPosition,
                        },
                    ),
                    NativeVisibilityObservation::FocusChanged { focused: false, .. }
                    | NativeVisibilityObservation::OccludedChanged { .. }
                    | NativeVisibilityObservation::SurfaceResized { .. }
                    | NativeVisibilityObservation::PositionChanged { .. }
                    | NativeVisibilityObservation::RedrawRequested { .. } => (
                        Self::Iconified(IconifyConfirmation::Confirmed),
                        NativeVisibilityEffects::NONE,
                    ),
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "native_visibility/tests/native_visibility_test.rs"]
mod tests;
