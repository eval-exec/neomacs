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
//! No request of X11 or Wayland flashes a frame. GNU draws that itself, and here
//! the compositor does ([`BellFlash`]).

use neomacs_display_protocol::bell::BellStyle;
use std::time::Duration;
use winit::window::Window;

use super::{PlatformWindowBackend, backend_for_window};
use crate::render_thread::lifecycle::PlatformMonitorTracker;

/// A visible bell that the compositor draws, by the GNU port it follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BellFlash {
    /// `XTflash` (`src/xterm.c:11552-11656`).
    X11,
    /// `pgtk_flash` (`src/pgtkterm.c:3814-3901`).
    Pgtk,
}

impl BellFlash {
    fn for_backend(backend: PlatformWindowBackend) -> Option<Self> {
        match backend {
            PlatformWindowBackend::LinuxX11 { .. } => Some(Self::X11),
            PlatformWindowBackend::LinuxWayland => Some(Self::Pgtk),
            PlatformWindowBackend::MacOsAppKit
            | PlatformWindowBackend::WindowsWin32
            | PlatformWindowBackend::Unavailable => None,
        }
    }

    /// How long the frame stays inverted.
    pub(crate) fn duration(self) -> Duration {
        match self {
            Self::X11 => Duration::from_millis(150),
            Self::Pgtk => Duration::from_millis(50),
        }
    }

    /// Whether input ends the flash early.
    pub(crate) fn ends_at_input(self) -> bool {
        match self {
            Self::X11 => true,
            Self::Pgtk => false,
        }
    }
}

/// Rings the bell of the window system. It holds what a bell leaves on the
/// screen for a while.
#[derive(Default)]
pub(crate) struct WindowBell {
    #[cfg(target_os = "macos")]
    macos: super::macos::bell::MacosBell,
}

impl WindowBell {
    /// Ring for a frame in `window`, which is `None` when the frame has no
    /// native window yet. A result is a flash that the caller must draw.
    #[must_use]
    pub(crate) fn ring(
        &mut self,
        style: BellStyle,
        window: Option<&dyn Window>,
        monitor_tracker: &mut PlatformMonitorTracker,
    ) -> Option<BellFlash> {
        if style == BellStyle::Visible
            && let Some(flash) = BellFlash::for_backend(backend_for_window(window))
        {
            return Some(flash);
        }
        std::cfg_select! {
            target_os = "macos" => {
                let _ = monitor_tracker;
                self.macos.ring(style, window);
            }
            target_os = "linux" => {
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
                let _ = (window, monitor_tracker);
            }
        }
        None
    }
}
