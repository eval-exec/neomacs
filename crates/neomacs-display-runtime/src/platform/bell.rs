//! The bells of the window systems (GNU `ring_bell_hook`).
//!
//! GNU Emacs 31.1 contracts:
//! - macOS (`src/nsterm.m:1345-1467`): `NSBeep`, or a caution image over the
//!   frame for half a second.
//! - Linux X11 (`src/xterm.c:11552-11690`): `XkbBell`.
//! - Linux Wayland (`src/pgtkterm.c:3906-3919`): GTK's error bell. GDK rings
//!   it through the compositor, as `xdg-system-bell-v1` does here.
//! - Windows (`src/w32term.c:3092-3115`): `Beep` on the Lisp thread, which
//!   does not reach this module, or a flashing title bar.
//!
//! X11 and Wayland frames that are asked to flash make the sound.

use neomacs_display_protocol::bell::BellStyle;
use winit::window::Window;

use crate::render_thread::lifecycle::PlatformMonitorTracker;

/// Rings the bell of the window system. It holds what a bell leaves on the
/// screen for a while.
#[derive(Default)]
pub(crate) struct WindowBell {
    #[cfg(target_os = "macos")]
    macos: super::macos::bell::MacosBell,
}

impl WindowBell {
    /// Ring for a frame in `window`, which is `None` when the frame has no
    /// native window yet.
    pub(crate) fn ring(
        &mut self,
        style: BellStyle,
        window: Option<&dyn Window>,
        monitor_tracker: &mut PlatformMonitorTracker,
    ) {
        std::cfg_select! {
            target_os = "macos" => {
                let _ = monitor_tracker;
                self.macos.ring(style, window);
            }
            target_os = "linux" => {
                let (BellStyle::Audible | BellStyle::Visible) = style;
                monitor_tracker.ring_system_bell(window);
            }
            target_os = "windows" => {
                let _ = monitor_tracker;
                match style {
                    // The Lisp thread makes the sound itself.
                    BellStyle::Audible => {}
                    BellStyle::Visible => {
                        if let Some(window) = window {
                            super::windows::bell::flash(window);
                        }
                    }
                }
            }
            _ => {
                let _ = (style, window, monitor_tracker);
            }
        }
    }
}
