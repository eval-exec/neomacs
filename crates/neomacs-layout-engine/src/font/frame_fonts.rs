//! Which frames may measure with fonts.
//!
//! GNU realizes fonts only for window-system frames.  A terminal frame has
//! one-cell columns and lines (`src/frame.c:1184-1185`) and its faces carry no
//! font (`realize_tty_face`, `src/xfaces.c`), so no face can make a terminal
//! row taller or a terminal glyph wider than one cell.  Whether fonts exist is
//! therefore a property of the frame, not of the process: a daemon that holds
//! a graphical connection still lays out its `neomacsclient -nw` frames in
//! cells.
//!
//! The layout engine owns at most one [`FontMetricsService`] in a
//! [`FontServiceSlot`].  Layout code never sees the slot; it receives a
//! [`FrameFonts`] for the frame it lays out, which carries the service only
//! for a window-system frame and can only be used, not filled or replaced.

use super::metrics::FontMetricsService;
use crate::display_row::face_state::DisplayRowMeasurementMode;

/// The font measurement available to one layout pass.
///
/// Constructed only by [`FontServiceSlot::frame_fonts`] (and test helpers), so
/// code below the engine cannot obtain fonts a frame is not entitled to, and
/// cannot install a service of its own.
pub(crate) struct FrameFonts<'a>(Option<&'a mut FontMetricsService>);

impl<'a> FrameFonts<'a> {
    /// Cell geometry: a terminal frame, or a process without graphical fonts.
    pub(crate) const fn cells() -> Self {
        Self(None)
    }

    /// Lend this access to a callee for a shorter lifetime.
    pub(crate) fn reborrow(&mut self) -> FrameFonts<'_> {
        FrameFonts(self.0.as_deref_mut())
    }

    pub(crate) fn as_mut(&mut self) -> Option<&mut FontMetricsService> {
        self.0.as_deref_mut()
    }

    pub(crate) fn as_ref(&self) -> Option<&FontMetricsService> {
        self.0.as_deref()
    }

    /// The service for the whole of `'a`, consuming this access.
    pub(crate) fn into_service(self) -> Option<&'a mut FontMetricsService> {
        self.0
    }

    pub(crate) fn is_some(&self) -> bool {
        self.0.is_some()
    }

    /// The test-side equivalent of an engine slot: a window-system frame's
    /// fonts when `service` is present, cells otherwise.
    #[cfg(test)]
    pub(crate) fn of_optional(service: &'a mut Option<FontMetricsService>) -> Self {
        Self(service.as_mut())
    }
}

/// The engine's font service and whether the frame being laid out may use
/// it.  The three states are exhaustive: a withheld service is never also
/// visible, and an absent one never reappears without being installed.
#[derive(Default)]
pub(crate) enum FontServiceSlot {
    /// This process has no graphical fonts (terminal-only Neomacs).
    #[default]
    Absent,
    /// Visible to layout: no frame pass is active, or the frame being laid out
    /// is a window-system frame.
    Active(FontMetricsService),
    /// Held back while a terminal frame is laid out.
    Withheld(FontMetricsService),
}

/// How entering one frame's [`DisplayRowMeasurementMode`] changed a
/// [`FontServiceSlot`], so leaving restores exactly the enclosing state (a
/// terminal frame's mode line can lay out a window-system frame).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlotTransition {
    Unchanged,
    Withheld,
    Revealed,
}

impl FontServiceSlot {
    pub(crate) fn active(service: FontMetricsService) -> Self {
        Self::Active(service)
    }

    /// The fonts the frame currently being laid out may use.
    pub(crate) fn frame_fonts(&mut self) -> FrameFonts<'_> {
        match self {
            Self::Active(service) => FrameFonts(Some(service)),
            Self::Absent | Self::Withheld(_) => FrameFonts::cells(),
        }
    }

    /// The fonts visible to layout right now, for frame-scoped read-only queries.
    pub(crate) fn visible(&self) -> Option<&FontMetricsService> {
        match self {
            Self::Active(service) => Some(service),
            Self::Absent | Self::Withheld(_) => None,
        }
    }

    /// Whether layout currently sees concrete fonts.
    pub(crate) fn is_visible(&self) -> bool {
        matches!(self, Self::Active(_))
    }

    /// Whether FRAME is a window-system frame and concrete fonts are currently
    /// visible to layout (single canonical gate shared by scroll and auxiliary
    /// coverage producers).
    pub(crate) fn has_concrete_fonts_for(&self, frame: &neovm_core::window::Frame) -> bool {
        DisplayRowMeasurementMode::of_frame(frame) == DisplayRowMeasurementMode::ConcreteFont
            && self.is_visible()
    }

    /// The process-wide service regardless of whether a terminal frame is
    /// currently withholding it from layout: used for configuration, cache
    /// pruning, and process-level font queries.
    pub(crate) fn owned(&self) -> Option<&FontMetricsService> {
        match self {
            Self::Active(service) | Self::Withheld(service) => Some(service),
            Self::Absent => None,
        }
    }

    /// Mutable access to the process-wide service regardless of the frame
    /// being laid out (symmetric with [`Self::owned`]).
    pub(crate) fn owned_mut(&mut self) -> Option<&mut FontMetricsService> {
        match self {
            Self::Active(service) | Self::Withheld(service) => Some(service),
            Self::Absent => None,
        }
    }

    pub(crate) fn is_absent(&self) -> bool {
        matches!(self, Self::Absent)
    }

    /// Install a service.  A withheld service is replaced in place so the
    /// enclosing frame scope still restores visibility correctly.
    pub(crate) fn install(&mut self, service: FontMetricsService) {
        *self = match std::mem::take(self) {
            Self::Withheld(_) => Self::Withheld(service),
            Self::Absent | Self::Active(_) => Self::Active(service),
        };
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::Absent;
    }

    pub(crate) fn enter(&mut self, mode: DisplayRowMeasurementMode) -> SlotTransition {
        match (mode, std::mem::take(self)) {
            (DisplayRowMeasurementMode::LogicalCells, Self::Active(service)) => {
                *self = Self::Withheld(service);
                SlotTransition::Withheld
            }
            (DisplayRowMeasurementMode::ConcreteFont, Self::Withheld(service)) => {
                *self = Self::Active(service);
                SlotTransition::Revealed
            }
            (_, unchanged) => {
                *self = unchanged;
                SlotTransition::Unchanged
            }
        }
    }

    pub(crate) fn leave(&mut self, transition: SlotTransition) {
        *self = match (transition, std::mem::take(self)) {
            (SlotTransition::Withheld, Self::Withheld(service)) => Self::Active(service),
            (SlotTransition::Revealed, Self::Active(service)) => Self::Withheld(service),
            // A nested scope always restores before its parent leaves, and
            // `clear` during a pass ends every scope's claim on the service.
            (_, current) => current,
        };
    }
}

#[cfg(test)]
#[path = "tests/frame_fonts_test.rs"]
mod tests;
