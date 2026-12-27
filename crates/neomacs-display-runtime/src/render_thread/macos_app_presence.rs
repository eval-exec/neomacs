//! Whether macOS lists the process as an application (Dock icon, Cmd-Tab and
//! menu bar).
//!
//! GNU's Nextstep port appears with its frames: `ns_delete_terminal`
//! (`src/nsterm.m:5871`) hides the application when the last graphical frame
//! goes away, and `x-create-frame` (`src/nsfns.m:1504`) shows it again. Only a
//! daemon outlives its last window.

use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

/// Show the process as an application. Call before creating a window, which
/// cannot be activated while the process is hidden.
pub(super) fn show() {
    set(NSApplicationActivationPolicy::Regular);
}

/// Hide the process after its last window closed.
pub(super) fn hide() {
    set(NSApplicationActivationPolicy::Prohibited);
}

fn set(policy: NSApplicationActivationPolicy) {
    // Unit tests drive the window registry from other threads.
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    if app.activationPolicy() != policy && !app.setActivationPolicy(policy) {
        tracing::warn!(?policy, "macOS refused the activation policy");
    }
}
