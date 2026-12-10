//! Safe-facing Windows filesystem operations with GNU Emacs semantics.
//!
//! Rust's standard library deliberately gives `remove_file` POSIX-like
//! behavior on modern Windows: after `DeleteFileW` rejects a read-only file,
//! it retries with `FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE`. GNU's
//! `sys_unlink` instead clears the read-only attribute with `_wchmod` before
//! unlinking (and removes directory symlinks via `_wrmdir`). Besides affecting
//! failure behavior, that preparation is observable through
//! `ReadDirectoryChangesW` and is part of GNU's file-notification contract.
//!
//! Similarly, `symlink` follows GNU Emacs 31.1 `symlink` /
//! `create_symbolic_link` (`src/w32.c:1197-1244, 6106-6225, 7307-7362`):
//! - selects `SYMBOLIC_LINK_FLAG_DIRECTORY` when the target is an existing
//!   directory (probed relative to the link's parent when relative) or ends in
//!   a directory separator;
//! - retries once with a thread-scoped `SeCreateSymbolicLinkPrivilege` guard
//!   (`w32_security::try_enable_thread_privilege`);
//! - maps Win32 `GetLastError()` codes with the exact switch from
//!   `src/w32.c:6190-6220`, read only after the privilege guard has dropped
//!   (`src/w32.c:1240-1242`, then `6188-6196`).
//!
//! Two deliberate Neomacs choices (not credited to `w32.c`):
//! - `SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE` is tried first and retried
//!   without the flag on `ERROR_INVALID_PARAMETER`, rather than gating up front
//!   on `w32_major_version`/`w32_build_number` (`src/w32.c:6111-6117`).
//! - `prepare_windows_symlink_target` preserves the trailing separator on bare
//!   root `\` and drive roots like `C:\`, whereas `src/w32.c:6178-6179` strips
//!   the trailing slash unconditionally.

#[cfg(windows)]
use std::fs;
#[cfg(windows)]
use std::path::{Path, PathBuf};

/// Map a Win32 `GetLastError()` code from `CreateSymbolicLinkW` (or a failed
/// thread-privilege adjustment) to the exact POSIX `errno` switch in GNU Emacs
/// 31.1 `symlink` (`src/w32.c:6190-6220`).
#[cfg(any(windows, test))]
pub(crate) const fn map_symlink_win32_error(w32err: u32) -> i32 {
    match w32err {
        // ERROR_SUCCESS (0): GNU notes CreateSymbolicLink can return FALSE with
        // ERROR_SUCCESS when link and target name the same file (`w32.c:6192-6196`).
        // ERROR_FILE_EXISTS (80). Note: GNU `w32.c:6190-6220` has no
        // ERROR_ALREADY_EXISTS (183) arm, so 183 falls through to EINVAL.
        0 | 80 => libc::EEXIST,
        // ERROR_ACCESS_DENIED (5).
        5 => libc::EACCES,
        // ERROR_FILE_NOT_FOUND (2), ERROR_PATH_NOT_FOUND (3),
        // ERROR_BAD_NETPATH (53), ERROR_INVALID_REPARSE_DATA (4392).
        2 | 3 | 53 | 4392 => libc::ENOENT,
        // ERROR_DIRECTORY (267).
        267 => libc::EISDIR,
        // ERROR_PRIVILEGE_NOT_HELD (1314), ERROR_NOT_ALL_ASSIGNED (1300).
        1314 | 1300 => libc::EPERM,
        // ERROR_DISK_FULL (112).
        112 => libc::ENOSPC,
        _ => libc::EINVAL,
    }
}

/// Whether `target` is absolute in GNU `w32.c:6146` (`IS_DIRECTORY_SEP(s[0])
/// || IS_DEVICE_SEP(s[1])`), so relative directory probing should NOT prepend
/// `linkname`'s parent directory.
#[cfg(any(windows, test))]
pub(crate) fn windows_symlink_target_is_absolute(target: &str) -> bool {
    let bytes = target.as_bytes();
    matches!(bytes.first(), Some(b'/' | b'\\'))
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

/// Normalize a Lisp symlink target for `CreateSymbolicLinkW`:
/// - Empty targets return `Err(ENOENT)` (`w32.c:6126-6130`).
/// - Targets containing an interior NUL return `Err(EINVAL)`.
/// - `/` is converted to `\` because Windows reparse points require native
///   backslashes for path resolution.
/// - A trailing separator hints `SYMBOLIC_LINK_FLAG_DIRECTORY` even for
///   dangling targets (`w32.c:6173-6175`) and is stripped from non-root
///   targets. Preserving the trailing separator on bare root `\` and drive
///   roots like `C:\` is a deliberate Neomacs choice (GNU `w32.c:6178-6179`
///   strips unconditionally).
#[cfg(any(windows, test))]
pub(crate) fn prepare_windows_symlink_target(target: &str) -> Result<(String, bool), i32> {
    if target.is_empty() {
        return Err(libc::ENOENT);
    }
    if target.contains('\0') {
        return Err(libc::EINVAL);
    }
    let ends_in_sep = target.ends_with('/') || target.ends_with('\\');
    let mut native = target.replace('/', "\\");
    if ends_in_sep {
        let is_drive_root = native.len() == 3
            && native.as_bytes()[0].is_ascii_alphabetic()
            && native.as_bytes()[1] == b':'
            && native.as_bytes()[2] == b'\\';
        if native.len() > 1 && !is_drive_root {
            native.pop();
        }
    }
    Ok((native, ends_in_sep))
}

/// Delete one non-directory filesystem entry like GNU's `sys_unlink`
/// (`src/w32.c:5028-5069`), including directory symlinks via `remove_dir`.
///
/// Keep the Windows policy here so portable file-I/O callers cannot silently
/// bypass it by choosing `std::fs::remove_file` directly. The operation uses
/// safe standard-library APIs; `Permissions` preserves all other Windows file
/// attributes while changing only the read-only bit.
#[cfg(windows)]
pub(crate) fn unlink(path: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::FileTypeExt;

    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink_dir() {
        return fs::remove_dir(path);
    }
    if !metadata.file_type().is_symlink() && metadata.permissions().readonly() {
        let mut permissions = metadata.permissions();
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions)?;
    }
    fs::remove_file(path)
}

#[cfg(windows)]
fn encode_wide_path_for_w32(path: &Path) -> Result<Vec<u16>, i32> {
    use std::os::windows::ffi::OsStrExt;

    let mut wide = Vec::with_capacity(path.as_os_str().len() + 1);
    for unit in path.as_os_str().encode_wide() {
        if unit == 0 {
            return Err(libc::EINVAL);
        }
        wide.push(if unit == u16::from(b'/') {
            u16::from(b'\\')
        } else {
            unit
        });
    }
    wide.push(0);
    Ok(wide)
}

#[cfg(windows)]
fn encode_wide_str_for_w32(s: &str) -> Result<Vec<u16>, i32> {
    if s.contains('\0') {
        return Err(libc::EINVAL);
    }
    Ok(s.encode_utf16().chain(std::iter::once(0)).collect())
}

/// Create a Windows symbolic link at `link_path` pointing to `target`,
/// following GNU Emacs 31.1 `symlink` / `create_symbolic_link`
/// (`src/w32.c:1197-1244, 6106-6225, 7307-7362`).
///
/// Returns `Err(posix_errno)` mapped per `w32.c:6190-6220`.
#[cfg(windows)]
pub(crate) fn symlink(target: &str, link_path: &Path) -> Result<(), i32> {
    use windows_sys::Win32::Foundation::{ERROR_INVALID_PARAMETER, GetLastError};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateSymbolicLinkW, SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE,
        SYMBOLIC_LINK_FLAG_DIRECTORY,
    };

    let (native_target, ends_in_sep) = prepare_windows_symlink_target(target)?;

    let is_dir = if ends_in_sep {
        true
    } else {
        let probe_path = if windows_symlink_target_is_absolute(target) {
            PathBuf::from(&native_target)
        } else {
            link_path
                .parent()
                .map(|parent| parent.join(&native_target))
                .unwrap_or_else(|| PathBuf::from(&native_target))
        };
        fs::metadata(&probe_path).is_ok_and(|meta| meta.is_dir())
    };

    let link_w = encode_wide_path_for_w32(link_path)?;
    let target_w = encode_wide_str_for_w32(&native_target)?;

    let base_flags = if is_dir {
        SYMBOLIC_LINK_FLAG_DIRECTORY
    } else {
        0
    };
    let flags_with_unpriv = base_flags | SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE;

    // SAFETY: `link_w` and `target_w` are NUL-terminated UTF-16 buffers with no
    // interior NULs.
    if unsafe { CreateSymbolicLinkW(link_w.as_ptr(), target_w.as_ptr(), flags_with_unpriv) } {
        return Ok(());
    }
    // SAFETY: `GetLastError` reads the calling thread's last-error slot set by
    // the failing `CreateSymbolicLinkW` call above.
    let mut w32err = unsafe { GetLastError() };

    // Deliberate Neomacs choice (GNU `w32.c:6111-6117` checks OS version up
    // front): pre-14972 Windows rejects
    // `SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE` with
    // `ERROR_INVALID_PARAMETER`, so fall back to `base_flags` alone.
    let effective_flags = if w32err == ERROR_INVALID_PARAMETER {
        // SAFETY: `link_w` and `target_w` remain valid NUL-terminated UTF-16 buffers.
        if unsafe { CreateSymbolicLinkW(link_w.as_ptr(), target_w.as_ptr(), base_flags) } {
            return Ok(());
        }
        // SAFETY: `GetLastError` reads the calling thread's last-error slot set
        // by the failing `CreateSymbolicLinkW` call above.
        w32err = unsafe { GetLastError() };
        base_flags
    } else {
        flags_with_unpriv
    };

    // GNU reads `GetLastError` only after `restore_privilege` and
    // `revert_to_self` (`src/w32.c:1240-1242`, then `6188-6196`). The helper
    // drops the guard before that read. A successful enable whose retry still
    // fails leaves `ERROR_SUCCESS` (0 -> `EEXIST`). A failed enable returns
    // the captured `AdjustTokenPrivileges` code (1300 -> `EPERM`). Both
    // branches are that one rule; there is no per-branch last-error emulation.
    match create_symbolic_link_after_privilege(&link_w, &target_w, effective_flags) {
        Ok(()) => return Ok(()),
        Err(code) => w32err = code,
    }

    Err(map_symlink_win32_error(w32err))
}

/// Retry `CreateSymbolicLinkW` with `SeCreateSymbolicLinkPrivilege`.
///
/// `Ok(())` means the retry created the link. `Err` is a Win32 code observed
/// only after the guard is gone: either the enable-failure code returned by
/// `try_enable_thread_privilege` (no guard was constructed) or `GetLastError`
/// after `drop(guard)`. The guard's `Drop` restores the previous privileges
/// and then reverts impersonation (`src/w32.c:1240-1242`).
#[cfg(windows)]
fn create_symbolic_link_after_privilege(
    link_w: &[u16],
    target_w: &[u16],
    flags: u32,
) -> Result<(), u32> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Storage::FileSystem::CreateSymbolicLinkW;

    let guard = match neovm_value::system_vocab::w32_security::try_enable_thread_privilege(
        "SeCreateSymbolicLinkPrivilege",
    ) {
        Ok(guard) => guard,
        Err(priv_err) => return Err(priv_err),
    };
    // SAFETY: both buffers are NUL-terminated UTF-16 with no interior NULs,
    // and they stay alive for this call.
    let created = unsafe { CreateSymbolicLinkW(link_w.as_ptr(), target_w.as_ptr(), flags) };
    // The guard must not be alive across the last-error read. Drop restores
    // the token (`AdjustTokenPrivileges` leaves `ERROR_SUCCESS` on success)
    // and reverts impersonation before the read below.
    drop(guard);
    if created {
        Ok(())
    } else {
        // SAFETY: the privilege guard has been dropped. This is the
        // post-restore last-error slot GNU reads at `w32.c:6188-6189`.
        Err(unsafe { GetLastError() })
    }
}

/// Windows lstat identity fields (`st_nlink`, `st_ino`, `st_dev`) obtained
/// without following symlinks, matching GNU Emacs 31.1 `stat_worker`
/// (`src/w32.c:5427-5481, 5726-5735`).
#[cfg(windows)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct W32LstatIdentity {
    pub(crate) nlinks: u64,
    pub(crate) inode: u64,
    pub(crate) device: u64,
}

/// Query `BY_HANDLE_FILE_INFORMATION` on `path` without following symlinks
/// (`FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT`).
#[cfg(windows)]
pub(crate) fn lstat_identity(path: &Path) -> Option<W32LstatIdentity> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
    };

    let file = fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;

    // SAFETY: `BY_HANDLE_FILE_INFORMATION` is a plain C POD struct.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `file.as_raw_handle()` is a valid open Win32 handle for the
    // duration of this call, and `info` is a writable output struct.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) };
    if ok == 0 {
        return None;
    }

    Some(W32LstatIdentity {
        nlinks: u64::from(info.nNumberOfLinks),
        inode: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        device: u64::from(info.dwVolumeSerialNumber),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gnu_w32_symlink_error_mapping_matches_source_contract() {
        // GNU src/w32.c:6190-6220 (note: ERROR_ALREADY_EXISTS = 183 has no case
        // in GNU's switch and falls through to default EINVAL).
        assert_eq!(map_symlink_win32_error(0), libc::EEXIST);
        assert_eq!(map_symlink_win32_error(80), libc::EEXIST);
        assert_eq!(map_symlink_win32_error(183), libc::EINVAL);
        assert_eq!(map_symlink_win32_error(5), libc::EACCES);
        assert_eq!(map_symlink_win32_error(2), libc::ENOENT);
        assert_eq!(map_symlink_win32_error(3), libc::ENOENT);
        assert_eq!(map_symlink_win32_error(53), libc::ENOENT);
        assert_eq!(map_symlink_win32_error(4392), libc::ENOENT);
        assert_eq!(map_symlink_win32_error(267), libc::EISDIR);
        assert_eq!(map_symlink_win32_error(1314), libc::EPERM);
        assert_eq!(map_symlink_win32_error(1300), libc::EPERM);
        assert_eq!(map_symlink_win32_error(112), libc::ENOSPC);
        assert_eq!(map_symlink_win32_error(9999), libc::EINVAL);
    }

    /// GNU `(make-symbolic-link "x" "C:/.../l")`: the link's parent directory
    /// does not exist, so `CreateSymbolicLinkW` fails. An elevated token that
    /// holds `SeCreateSymbolicLinkPrivilege` is the admin row (`ERROR_SUCCESS`
    /// after restore -> `EEXIST`). A token without the privilege is the
    /// non-admin row (enable failure 1300 -> `EPERM`).
    #[cfg(windows)]
    fn missing_parent_link_errno(label: &str) -> i32 {
        let link = PathBuf::from(format!(
            r"C:\neomacs-c3-missing-{}-{label}\l",
            std::process::id()
        ));
        // Target first, link path second, matching `make-symbolic-link`.
        symlink("x", &link).expect_err("link create must fail")
    }

    #[cfg(windows)]
    #[test]
    fn windows_symlink_admin_nonexistent_target_is_eexist_after_restore() {
        let privileged = neovm_value::system_vocab::w32_security::try_enable_thread_privilege(
            "SeCreateSymbolicLinkPrivilege",
        )
        .is_ok();
        if !privileged {
            eprintln!("admin row not taken: SeCreateSymbolicLinkPrivilege is not enabled");
            return;
        }
        assert_eq!(missing_parent_link_errno("admin"), libc::EEXIST);
    }

    #[cfg(windows)]
    #[test]
    fn windows_symlink_non_admin_nonexistent_target_is_eperm() {
        let privileged = neovm_value::system_vocab::w32_security::try_enable_thread_privilege(
            "SeCreateSymbolicLinkPrivilege",
        )
        .is_ok();
        if privileged {
            eprintln!("non-admin row not taken: SeCreateSymbolicLinkPrivilege is enabled");
            return;
        }
        assert_eq!(missing_parent_link_errno("nonadmin"), libc::EPERM);
    }

    #[test]
    fn windows_symlink_target_preparation_and_nul_rejection() {
        assert_eq!(prepare_windows_symlink_target(""), Err(libc::ENOENT));
        assert_eq!(prepare_windows_symlink_target("a\0b"), Err(libc::EINVAL));
        assert_eq!(
            prepare_windows_symlink_target("sub/file.txt"),
            Ok((r"sub\file.txt".to_string(), false))
        );
        assert_eq!(
            prepare_windows_symlink_target("sub/dir/"),
            Ok((r"sub\dir".to_string(), true))
        );
        // Deliberate Neomacs choice: preserve root trailing backslash (GNU
        // w32.c:6178-6179 strips unconditionally).
        assert_eq!(
            prepare_windows_symlink_target("C:/"),
            Ok((r"C:\".to_string(), true))
        );
        assert!(windows_symlink_target_is_absolute("C:/foo"));
        assert!(windows_symlink_target_is_absolute("/foo"));
        assert!(windows_symlink_target_is_absolute(r"\foo"));
        assert!(!windows_symlink_target_is_absolute("rel/path"));
        assert!(!windows_symlink_target_is_absolute("a"));
    }
}
