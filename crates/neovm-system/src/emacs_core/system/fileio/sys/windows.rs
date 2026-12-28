//! Windows filesystem backend for `fileio`.

use std::fs;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

use neovm_value::heap_types::LispString;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ENCRYPTION_FAILED, ERROR_FILE_NOT_FOUND,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES,
};

use crate::emacs_core::errno::Errno;
use crate::emacs_core::timefns::UnixTimestamp;

use super::super::local_copy::CopyTimestamps;
use super::super::{FileTimeSymlinks, LstatFileIdentity};
use super::non_unix::build_file_times;

pub(in super::super) use super::non_unix::{
    DirectoryNameReader, access_file, add_link, apply_open_creation_mode, copy_local_file,
    create_dir_with_mode, file_accessible_directory, file_executable, file_readable,
    file_system_info, file_writable, metadata_modes, metadata_nlinks, metadata_permission_bits,
    query_process_umask, set_file_modes, set_process_umask,
};

pub(in super::super) fn copy_symlink_target(
    from_path: &Path,
    target: &Path,
    to_path: &Path,
) -> io::Result<()> {
    #[expect(
        clippy::disallowed_methods,
        reason = "GNU file or process primitive: creates the user-named symbolic link with GNU semantics; not the artifact seam."
    )]
    if fs::metadata(from_path).map(|m| m.is_dir()).unwrap_or(false) {
        std::os::windows::fs::symlink_dir(target, to_path)
    } else {
        std::os::windows::fs::symlink_file(target, to_path)
    }
}

pub(in super::super) fn lstat_file_identity(
    path: &Path,
    _sym_meta: &fs::Metadata,
) -> LstatFileIdentity {
    crate::emacs_core::w32::filesystem::lstat_identity(path)
        .map(|id| LstatFileIdentity {
            nlinks: id.nlinks,
            inode: id.inode,
            device: id.device,
        })
        .unwrap_or(LstatFileIdentity {
            nlinks: 1,
            inode: 0,
            device: 0,
        })
}

pub(in super::super) fn file_name_case_insensitive(_path: &Path) -> bool {
    true
}

pub(in super::super) fn set_file_times(
    path: &Path,
    timestamp: Option<UnixTimestamp>,
    symlinks: FileTimeSymlinks,
) -> io::Result<()> {
    // GNU's w32 utimensat replacement requests metadata write access,
    // not GENERIC_WRITE (src/w32.c:5998-6034).  That distinction lets
    // `set-file-times' work on a read-only file without racing another
    // observer by temporarily changing its attributes.  OpenOptionsExt is
    // a safe wrapper around the same CreateFileW contract.
    let flags = match symlinks {
        FileTimeSymlinks::Follow => FILE_FLAG_BACKUP_SEMANTICS,
        FileTimeSymlinks::NoFollow => FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "GNU set-file-times on Windows: opens the user-named path for a FILE_WRITE_ATTRIBUTES metadata update; not an artifact publication."
    )]
    let file = fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(flags)
        .open(path)?;
    file.set_times(build_file_times(timestamp)?)
}

pub(in super::super) fn symlink_attempt(
    target: &LispString,
    link_path: &Path,
) -> Option<Result<(), Errno>> {
    let target_str = neovm_value::emacs_char::to_utf8_lossy(target.as_bytes());
    Some(crate::emacs_core::w32::filesystem::symlink(&target_str, link_path).map_err(Errno::new))
}

/// The error number `w32_copy_file` gives a failed CopyFile (GNU
/// `src/w32.c:6961-6977`), which is not the C library's usual translation: a
/// missing target directory and a locked file are both EPERM.
pub(super) fn copy_errno(error: &io::Error) -> Errno {
    let code = error
        .raw_os_error()
        .and_then(|code| u32::try_from(code).ok());
    Errno::new(match code {
        Some(ERROR_FILE_NOT_FOUND) => libc::ENOENT,
        Some(ERROR_ACCESS_DENIED) => libc::EACCES,
        Some(ERROR_ENCRYPTION_FAILED) => libc::EIO,
        _ => libc::EPERM,
    })
}

pub(in super::super) fn apply_copy_timestamps(
    policy: CopyTimestamps,
    _source: &Path,
    destination: &Path,
) -> io::Result<()> {
    match policy {
        // CopyFileW already preserves the source modification time.
        CopyTimestamps::Preserve => Ok(()),
        // GNU w32_copy_file explicitly counters CopyFileW's default when
        // KEEP-TIME is nil (src/w32.c:6982-7029).
        CopyTimestamps::Refresh => set_file_times(destination, None, FileTimeSymlinks::Follow),
    }
}

/// `sys_rename_replace (SRC, DST, 0)` (GNU `src/w32.c:4776`).
pub(in super::super) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    crate::emacs_core::w32::filesystem::rename_noreplace(from, to)
}
