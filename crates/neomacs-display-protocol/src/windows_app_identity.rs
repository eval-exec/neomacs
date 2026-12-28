//! Canonical Windows Shell taskbar identity and relaunch specification.
//!
//! Windows groups taskbar buttons and resolves pinned shortcuts by
//! Application User Model ID (`AppUserModelID`). Because Neomacs splits the
//! GUI launcher (`runneomacs.exe`, Windows subsystem) from the console-capable
//! editor (`neomacs.exe`, Console subsystem) — matching GNU Emacs's
//! `runemacs.exe` / `emacs.exe` split — all executables, Start Menu shortcuts,
//! and top-level Win32 `HWND`s must share one explicit `AppUserModelID`, and
//! each top-level window must publish `PKEY_AppUserModel_RelaunchCommand`
//! pointing at `runneomacs.exe` when present so pinning works for both
//! installer and portable distributions without duplicate taskbar icons.

use std::path::{Path, PathBuf};

/// Validated Windows `AppUserModelID` (`PKEY_AppUserModel_ID`).
///
/// Follows Microsoft's Application User Model ID contract: non-empty ASCII,
/// no whitespace, dot-separated reverse-DNS/product segments, at most 128
/// UTF-16 code units, and no version suffix so upgrades inherit pinned
/// taskbar icons.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowsAppUserModelId(&'static str);

impl WindowsAppUserModelId {
    /// Maximum length permitted by Windows Shell (`AppUserModelID`).
    pub const MAX_LEN: usize = 128;

    /// Canonical Neomacs Windows `AppUserModelID`, anchored to `neomacs.com`.
    ///
    /// Must match `PRODUCT_APP_USER_MODEL_ID` in `assets/windows-installer.nsi`.
    pub const NEOMACS: Self = Self("com.neomacs.Neomacs");

    /// Return the underlying AppUserModelID string.
    pub const fn as_str(self) -> &'static str {
        self.0
    }

    /// Encode as a NUL-terminated UTF-16 buffer suitable for Win32 `PCWSTR`.
    pub fn to_wide_nul(self) -> Vec<u16> {
        self.0.encode_utf16().chain(std::iter::once(0)).collect()
    }
}

/// Display name published alongside `PKEY_AppUserModel_RelaunchCommand`.
///
/// Microsoft Shell requires `PKEY_AppUserModel_RelaunchDisplayNameResource` to
/// be set whenever `PKEY_AppUserModel_RelaunchCommand` is set; otherwise both
/// properties are ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowsRelaunchDisplayName(&'static str);

impl WindowsRelaunchDisplayName {
    /// Canonical display name matching `PRODUCT_NAME` in `assets/windows-installer.nsi`
    /// and `Name=NEO Emacs` in `neomacs.desktop`.
    pub const NEOMACS: Self = Self("NEO Emacs");

    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

/// Which executable a pinned Windows taskbar button should relaunch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowsRelaunchTarget {
    /// Sibling GUI-subsystem launcher (`runneomacs.exe`) next to `neomacs.exe`.
    /// Avoids flashing a console window when clicking a pinned taskbar icon.
    GuiLauncher(PathBuf),
    /// Direct editor executable fallback when `runneomacs.exe` is not present
    /// alongside the running binary (for example in local `cargo run` dev trees).
    EditorFallback(PathBuf),
}

impl WindowsRelaunchTarget {
    /// File name of the Windows GUI-subsystem launcher sibling.
    pub const GUI_LAUNCHER_FILE_NAME: &'static str = "runneomacs.exe";

    /// Resolve the relaunch target from the running editor executable path.
    ///
    /// Uses the injected `path_exists` predicate so unit tests can exercise
    /// both launcher-present and fallback paths deterministically on any host.
    pub fn resolve(current_exe: &Path, path_exists: impl Fn(&Path) -> bool) -> Self {
        let candidate = sibling_executable_path(current_exe, Self::GUI_LAUNCHER_FILE_NAME);
        if candidate != current_exe && path_exists(&candidate) {
            Self::GuiLauncher(candidate)
        } else {
            Self::EditorFallback(current_exe.to_path_buf())
        }
    }

    pub fn executable_path(&self) -> &Path {
        match self {
            Self::GuiLauncher(path) | Self::EditorFallback(path) => path.as_path(),
        }
    }

    pub const fn is_gui_launcher(&self) -> bool {
        matches!(self, Self::GuiLauncher(_))
    }
}

/// Complete taskbar pinning and relaunch identity for a top-level Windows frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowsTaskbarRelaunchSpec {
    app_id: WindowsAppUserModelId,
    target: WindowsRelaunchTarget,
    relaunch_command: String,
    display_name: WindowsRelaunchDisplayName,
    icon_resource: String,
}

impl WindowsTaskbarRelaunchSpec {
    /// Build a relaunch specification for an editor executable path.
    pub fn for_executable(current_exe: &Path, path_exists: impl Fn(&Path) -> bool) -> Self {
        let target = WindowsRelaunchTarget::resolve(current_exe, path_exists);
        let exe_path = target.executable_path();
        let relaunch_command = quote_windows_relaunch_command(exe_path);
        // Both `neomacs.exe` and `runneomacs.exe` embed the Neomacs icon group
        // as resource index 0 (the first RT_GROUP_ICON entry). Strip any
        // verbatim `\\?\` prefix that Shell resource parsing rejects.
        let normalized_exe = strip_windows_verbatim_prefix(&exe_path.to_string_lossy());
        let icon_resource = format!("{normalized_exe},0");
        Self {
            app_id: WindowsAppUserModelId::NEOMACS,
            target,
            relaunch_command,
            display_name: WindowsRelaunchDisplayName::NEOMACS,
            icon_resource,
        }
    }

    /// Resolve the relaunch specification for the currently running process.
    pub fn for_current_exe() -> Option<Self> {
        let current_exe = std::env::current_exe().ok()?;
        Some(Self::for_executable(&current_exe, |path| path.is_file()))
    }

    pub const fn app_id(&self) -> WindowsAppUserModelId {
        self.app_id
    }

    pub fn target(&self) -> &WindowsRelaunchTarget {
        &self.target
    }

    pub fn relaunch_command(&self) -> &str {
        &self.relaunch_command
    }

    pub const fn display_name(&self) -> WindowsRelaunchDisplayName {
        self.display_name
    }

    pub fn icon_resource(&self) -> &str {
        &self.icon_resource
    }
}

/// Format an executable path as a single quoted Win32 `ShellExecute` /
/// `CreateProcess` command line for `PKEY_AppUserModel_RelaunchCommand`.
///
/// Strips any verbatim `\\?\` extended-length prefix (which ShellExecute and
/// taskbar shortcuts reject) and wraps the path in double quotes so paths
/// containing spaces (such as `...\Programs\NEO Emacs\bin\runneomacs.exe`)
/// launch reliably.
pub fn quote_windows_relaunch_command(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let normalized = strip_windows_verbatim_prefix(&raw);
    let mut quoted = String::with_capacity(normalized.len() + 2);
    quoted.push('"');
    let mut backslashes = 0usize;
    for ch in normalized.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    quoted.push('\\');
                }
                quoted.push('"');
                backslashes = 0;
            }
            other => {
                for _ in 0..backslashes {
                    quoted.push('\\');
                }
                backslashes = 0;
                quoted.push(other);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        quoted.push('\\');
    }
    quoted.push('"');
    quoted
}

/// Replace the final path component with `file_name`, recognizing both `\` and
/// `/` separators so Windows paths resolve identically on non-Windows test hosts.
fn sibling_executable_path(current_exe: &Path, file_name: &str) -> PathBuf {
    let raw = current_exe.to_string_lossy();
    match raw.rfind(['\\', '/']) {
        Some(sep_idx) => {
            let mut sibling = String::with_capacity(sep_idx + 1 + file_name.len());
            sibling.push_str(&raw[..=sep_idx]);
            sibling.push_str(file_name);
            PathBuf::from(sibling)
        }
        None => current_exe.with_file_name(file_name),
    }
}

/// Strip Win32 extended-length path prefixes (`\\?\` and `\\?\UNC\`) that
/// Windows Shell relaunch commands and `.lnk` shortcuts do not accept.
pub fn strip_windows_verbatim_prefix(path: &str) -> String {
    if let Some(unc_tail) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc_tail}")
    } else if let Some(local_tail) = path.strip_prefix(r"\\?\") {
        local_tail.to_owned()
    } else {
        path.to_owned()
    }
}

#[cfg(test)]
#[path = "windows_app_identity/tests/windows_app_identity_test.rs"]
mod tests;
