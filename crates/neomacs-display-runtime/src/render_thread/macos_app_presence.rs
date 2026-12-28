//! Whether macOS lists the process as an application (Dock icon, Cmd-Tab and
//! menu bar).
//!
//! GNU's Nextstep port appears with its frames: `ns_delete_terminal`
//! (`src/nsterm.m:5871`) hides the application when the last graphical frame
//! goes away, and `x-create-frame` (`src/nsfns.m:1504`) shows it again. Only a
//! daemon outlives its last window.

use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

/// Whether macOS presents the process as a foreground application in the Dock,
/// Cmd-Tab switcher, and menu bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AppPresence {
    /// Show the process as a regular application. Apply before creating a
    /// window, which cannot be activated while the process is hidden.
    Visible,
    /// Hide the process after its last window closed.
    Hidden,
}

impl AppPresence {
    const fn activation_policy(self) -> NSApplicationActivationPolicy {
        match self {
            Self::Visible => NSApplicationActivationPolicy::Regular,
            Self::Hidden => NSApplicationActivationPolicy::Prohibited,
        }
    }
}

pub(super) fn apply(presence: AppPresence) {
    let policy = presence.activation_policy();
    // Unit tests drive the window registry from other threads.
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    if app.activationPolicy() != policy && !app.setActivationPolicy(policy) {
        tracing::warn!(?presence, ?policy, "macOS refused the activation policy");
    }
}
