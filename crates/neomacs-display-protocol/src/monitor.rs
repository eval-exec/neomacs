//! Which physical monitor is meant, between the window system and Lisp.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

/// Names one monitor of a monitor snapshot. It is the window system's own
/// number where there is one, so it says nothing outside of that connection.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct MonitorId(u64);

impl MonitorId {
    pub const fn new(native: u64) -> Self {
        Self(native)
    }
}

/// The monitor that shows each frame, by Emacs frame id, as the window system
/// reports it. The window thread writes it and the evaluator reads it.
///
/// It holds the frames of a window system that does not tell a client where
/// its windows are, which is Wayland. Elsewhere the position of a frame
/// decides, as in GNU Emacs, and the frame is absent here.
#[derive(Clone, Debug, Default)]
pub struct FrameMonitors(Arc<Mutex<HashMap<u64, MonitorId>>>);

impl FrameMonitors {
    /// Replace the whole relation, so a closed or renamed frame leaves nothing.
    pub fn publish(&self, frames: HashMap<u64, MonitorId>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = frames;
    }

    pub fn monitor_of(&self, frame: u64) -> Option<MonitorId> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&frame)
            .copied()
    }
}

#[cfg(test)]
#[path = "monitor/tests/monitor_test.rs"]
mod tests;
