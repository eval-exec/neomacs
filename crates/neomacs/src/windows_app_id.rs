//! Process-level Windows Shell `AppUserModelID` registration.
//!
//! Matches GNU Emacs's `SetCurrentProcessExplicitAppUserModelID` calls in
//! `nt/runemacs.c` and `lib-src/emacsclient.c` so `runneomacs.exe`,
//! `neomacs.exe`, and `neomacsclient.exe` share one Windows taskbar identity
//! (`com.neomacs.Neomacs`).

use neomacs_display_protocol::WindowsAppUserModelId;
use windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;

/// Register Neomacs's canonical `AppUserModelID` on the current Windows process.
///
/// Must run once at process entry before any window, dialog, or shell
/// integration call so Windows associates all subsequently created `HWND`s
/// with the same taskbar group and pinned shortcut.
pub(crate) fn apply_neomacs_process_identity() {
    let wide = WindowsAppUserModelId::NEOMACS.to_wide_nul();
    // SAFETY: `wide` is a live NUL-terminated UTF-16 buffer for the duration
    // of the synchronous Win32 Shell call.
    let _hr = unsafe { SetCurrentProcessExplicitAppUserModelID(wide.as_ptr()) };
}
