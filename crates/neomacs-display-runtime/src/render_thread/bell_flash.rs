//! When a frame shows the visible bell that the compositor draws.

use neomacs_display_protocol::frame_time::{EventTime, FrameSample};

use crate::platform::bell::BellFlash;

/// The visible bell of one frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum BellFlashState {
    #[default]
    Off,
    /// The bell rang; no frame has shown it. The time runs from the first
    /// frame that does, so a slow frame cannot swallow the flash.
    Requested(BellFlash),
    Showing {
        flash: BellFlash,
        since: EventTime,
    },
}

impl BellFlashState {
    /// Start FLASH. A flash that is up starts again.
    pub(crate) fn request(&mut self, flash: BellFlash) {
        *self = Self::Requested(flash);
    }

    /// Step to the frame that SAMPLE times.
    pub(crate) fn advance(&mut self, sample: FrameSample) {
        *self = match *self {
            Self::Off => Self::Off,
            Self::Requested(flash) => Self::Showing {
                flash,
                since: sample.presentation_time(),
            },
            Self::Showing { flash, since }
                if sample.since_at_presentation(since) < flash.duration() =>
            {
                Self::Showing { flash, since }
            }
            Self::Showing { .. } => Self::Off,
        };
    }

    /// The user typed or used the mouse. Return whether that ended the flash.
    pub(crate) fn note_input(&mut self) -> bool {
        let ends = matches!(self, Self::Showing { flash, .. } if flash.ends_at_input());
        if ends {
            *self = Self::Off;
        }
        ends
    }

    /// Give the flash up. Return whether there was one.
    pub(crate) fn cancel(&mut self) -> bool {
        std::mem::take(self).is_on()
    }

    pub(crate) fn is_on(self) -> bool {
        match self {
            Self::Off => false,
            Self::Requested(_) | Self::Showing { .. } => true,
        }
    }
}

#[cfg(test)]
#[path = "tests/bell_flash_test.rs"]
mod tests;
