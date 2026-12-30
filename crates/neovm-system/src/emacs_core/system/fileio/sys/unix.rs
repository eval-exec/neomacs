//! Unix filesystem backend for `fileio`.

use std::ffi::CString;
use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use neovm_eval::emacs_core::eval::Context;
use neovm_value::error::Flow;
use neovm_value::heap_types::LispString;
use neovm_value::value::Value;

use crate::emacs_core::errno::Errno;
use crate::emacs_core::timefns::UnixTimestamp;

use super::super::directory_stream::{DirectoryNextError, DirectoryStream};
#[cfg(not(target_vendor = "apple"))]
use super::super::local_copy::LocalCopy;
use super::super::{
    EncodedOsPath, FileTimeSymlinks, LstatFileIdentity, signal_file_action_error_value,
};

fn path_to_cstring(path: &Path) -> Result<CString, std::ffi::NulError> {
    CString::new(path.as_os_str().as_bytes())
}

pub(in super::super) fn query_process_umask() -> Option<u32> {
    // SAFETY: `umask` has no pointer arguments and immediately restores `old`.
    let old = unsafe {
        let old = libc::umask(0);
        libc::umask(old);
        old
    };
    Some(old as u32)
}

pub(in super::super) fn set_process_umask(mask: u32) {
    // SAFETY: `umask` takes only a mode bitmask.
    unsafe {
        libc::umask(mask as libc::mode_t);
    }
}

pub(in super::super) fn apply_open_creation_mode(
    options: &mut fs::OpenOptions,
    creation_mode: u32,
) {
    options.mode(creation_mode);
}

pub(in super::super) fn create_dir_with_mode(path: &Path, mode: u32) -> io::Result<()> {
    fs::DirBuilder::new().mode(mode).create(path)
}

pub(in super::super) fn file_system_info(path: &Path) -> io::Result<(i64, i64, i64)> {
    fn saturating_i64(v: u128) -> i64 {
        if v > i64::MAX as u128 {
            i64::MAX
        } else {
            v as i64
        }
    }

    let c_path = path_to_cstring(path)
        .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "embedded NUL in file name"))?;
    // SAFETY: `statvfs` is a C POD struct zero-initialized before being filled by libc.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is NUL-terminated and `stats` is a valid writable out-pointer.
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut stats as *mut libc::statvfs) } != 0 {
        return Err(io::Error::last_os_error());
    }

    let block_size = if stats.f_frsize > 0 {
        stats.f_frsize as u128
    } else {
        stats.f_bsize as u128
    };
    let total = (stats.f_blocks as u128) * block_size;
    let free = (stats.f_bfree as u128) * block_size;
    let available = (stats.f_bavail as u128) * block_size;
    Ok((
        saturating_i64(total),
        saturating_i64(free),
        saturating_i64(available),
    ))
}

/// Unix directory stream reader preserving native `.` / `..` positions.
pub(in super::super) struct DirectoryNameReader {
    directory: LispString,
    stream: DirectoryStream,
}

impl DirectoryNameReader {
    pub(in super::super) fn open(directory: &LispString, path: &Path) -> Result<Self, Flow> {
        let stream = DirectoryStream::open(path).map_err(|error| {
            let (action, err) = error.into_parts();
            signal_file_action_error_value(err, action, Value::heap_string(directory.clone()))
        })?;
        Ok(Self {
            directory: directory.clone(),
            stream,
        })
    }

    pub(in super::super) fn next_name(
        &mut self,
        ctx: &mut Context,
    ) -> Result<Option<LispString>, Flow> {
        self.stream
            .next_name(|| ctx.maybe_quit())
            .map_err(|err| match err {
                DirectoryNextError::Quit(flow) => flow,
                DirectoryNextError::Io(err) => signal_file_action_error_value(
                    err,
                    "Reading directory",
                    Value::heap_string(self.directory.clone()),
                ),
            })
    }
}

pub(in super::super) fn copy_symlink_target(
    _from_path: &Path,
    target: &Path,
    to_path: &Path,
) -> io::Result<()> {
    #[expect(
        clippy::disallowed_methods,
        reason = "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam."
    )]
    std::os::unix::fs::symlink(target, to_path)
}

pub(in super::super) fn lstat_file_identity(
    _path: &Path,
    sym_meta: &fs::Metadata,
) -> LstatFileIdentity {
    LstatFileIdentity {
        nlinks: sym_meta.nlink(),
        inode: sym_meta.ino(),
        device: sym_meta.dev(),
    }
}

pub(in super::super) fn metadata_modes(meta: &fs::Metadata) -> u32 {
    meta.permissions().mode()
}

pub(in super::super) fn metadata_permission_bits(meta: &fs::Metadata) -> u32 {
    meta.permissions().mode() & 0o7777
}

pub(in super::super) fn metadata_nlinks(meta: &fs::Metadata) -> u64 {
    meta.nlink()
}

pub(in super::super) fn file_readable(path: &Path) -> bool {
    let Ok(c_path) = path_to_cstring(path) else {
        return false;
    };
    // SAFETY: `c_path` is a valid NUL-terminated C string.
    unsafe { libc::access(c_path.as_ptr(), libc::R_OK) == 0 }
}

pub(in super::super) fn file_writable(path: &Path) -> bool {
    let Ok(c_path) = path_to_cstring(path) else {
        return false;
    };
    // SAFETY: `c_path` is a valid NUL-terminated C string.
    if unsafe { libc::access(c_path.as_ptr(), libc::W_OK) == 0 } {
        return true;
    }
    if io::Error::last_os_error().kind() != ErrorKind::NotFound {
        return false;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    let Ok(c_parent) = path_to_cstring(parent) else {
        return false;
    };
    let mode = libc::W_OK | libc::X_OK;
    // SAFETY: `c_parent` is a valid NUL-terminated C string.
    unsafe { libc::access(c_parent.as_ptr(), mode) == 0 }
}

pub(in super::super) fn file_accessible_directory(path: &Path) -> bool {
    if !path.is_dir() {
        return false;
    }
    let Ok(c_path) = path_to_cstring(path) else {
        return false;
    };
    let mode = libc::R_OK | libc::X_OK;
    // SAFETY: `c_path` is a valid NUL-terminated C string.
    unsafe { libc::access(c_path.as_ptr(), mode) == 0 }
}

pub(in super::super) fn file_executable(path: &Path) -> bool {
    let Ok(c_path) = path_to_cstring(path) else {
        return false;
    };
    // SAFETY: `c_path` is a valid NUL-terminated C string.
    unsafe { libc::access(c_path.as_ptr(), libc::X_OK) == 0 }
}

pub(in super::super) fn access_file(path: &Path) -> io::Result<()> {
    let c_path = path_to_cstring(path).map_err(|err| {
        io::Error::new(
            ErrorKind::InvalidInput,
            format!("embedded NUL in file name: {err}"),
        )
    })?;
    // SAFETY: `c_path` is a valid NUL-terminated C string.
    if unsafe { libc::access(c_path.as_ptr(), libc::R_OK) == 0 } {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

std::cfg_select! {
    target_vendor = "apple" => {
        /// GNU `file_name_case_insensitive_err` (src/fileio.c:2647-2686).
        ///
        /// `Some(true)`/`Some(false)` are GNU's `-1`/`0` answers; `None` is
        /// GNU's `1`, "no answer for this path, climb to the parent and ask
        /// again".
        fn case_insensitive_probe(path: &Path) -> Option<bool> {
            let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
            // SAFETY: `c_path` is a valid NUL-terminated path and `pathconf`
            // only reads it.
            let result = unsafe { libc::pathconf(c_path.as_ptr(), libc::_PC_CASE_SENSITIVE) };
            if result >= 0 {
                // GNU: `return - (res == 0)` -- 0 means case-insensitive.
                return Some(result == 0);
            }
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL) {
                // The file system could not answer; GNU assumes
                // case-sensitivity on macOS when the probe is inconclusive.
                Some(false)
            } else {
                None
            }
        }

        /// GNU `Ffile_name_directory` (src/fileio.c) as the case probe's climb
        /// uses it: the directory part of `path`, keeping its trailing
        /// separator.
        ///
        /// A name that already ends in a separator IS its own directory part,
        /// so GNU returns it unchanged and `file-name-case-insensitive-p`'s
        /// climb stops on its `parent == filename` guard.  This is observable:
        /// on Darwin a missing path reached through a directory form answers
        /// nil, while the same path without the trailing separator climbs to
        /// the existing parent and answers that filesystem's case behavior.
        fn case_probe_parent(path: &Path) -> Option<std::path::PathBuf> {
            let bytes = path.as_os_str().as_bytes();
            if bytes.is_empty() {
                return None;
            }
            if bytes.last() == Some(&b'/') {
                // The filesystem root is its own directory part; report no
                // parent so the caller's fixed-point guard terminates the climb.
                return path.parent().map(|_| path.to_path_buf());
            }
            let separator = bytes.iter().rposition(|byte| *byte == b'/')?;
            Some(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(
                &bytes[..separator + 1],
            )))
        }

        pub(in super::super) fn file_name_case_insensitive(path: &Path) -> bool {
            let mut probe = path.to_path_buf();
            loop {
                match case_insensitive_probe(&probe) {
                    Some(answer) => return answer,
                    None => {
                        let Some(parent) = case_probe_parent(&probe) else {
                            return false;
                        };
                        if parent == probe {
                            return false;
                        }
                        probe = parent;
                    }
                }
            }
        }
    }
    _ => {
        pub(in super::super) fn file_name_case_insensitive(_path: &Path) -> bool {
            false
        }
    }
}

pub(in super::super) fn set_file_modes(path: &Path, mode: i64, nofollow: bool) -> io::Result<()> {
    if nofollow {
        let c_path = path_to_cstring(path).map_err(|err| {
            io::Error::new(
                ErrorKind::InvalidInput,
                format!("embedded NUL in file name: {err}"),
            )
        })?;
        // SAFETY: `c_path` is NUL-terminated; `AT_FDCWD` resolves relative paths.
        let result = unsafe {
            libc::fchmodat(
                libc::AT_FDCWD,
                c_path.as_ptr(),
                (mode as libc::mode_t) & 0o7777,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    } else {
        fs::set_permissions(path, fs::Permissions::from_mode((mode as u32) & 0o7777))
    }
}

pub(in super::super) fn set_file_times(
    path: &Path,
    timestamp: Option<UnixTimestamp>,
    symlinks: FileTimeSymlinks,
) -> io::Result<()> {
    let c_path = path_to_cstring(path)
        .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "embedded NUL in file name"))?;

    let mut ts = [
        libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
        libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
    ];
    if let Some(timestamp) = timestamp {
        let secs = timestamp.seconds();
        let nanos = timestamp.nanoseconds();
        let tv_sec = secs as libc::time_t;
        if i64::from(tv_sec) != secs {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "timestamp out of range for time_t",
            ));
        }
        ts[0].tv_sec = tv_sec;
        ts[1].tv_sec = tv_sec;
        ts[0].tv_nsec = nanos as libc::c_long;
        ts[1].tv_nsec = nanos as libc::c_long;
    } else {
        ts[0].tv_nsec = libc::UTIME_NOW as libc::c_long;
        ts[1].tv_nsec = libc::UTIME_NOW as libc::c_long;
    }
    // SAFETY: `c_path` is NUL-terminated, `ts` has two initialized entries,
    // and both borrowed arrays remain alive through the syscall.
    let result = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            c_path.as_ptr(),
            ts.as_ptr(),
            match symlinks {
                FileTimeSymlinks::Follow => 0,
                FileTimeSymlinks::NoFollow => libc::AT_SYMLINK_NOFOLLOW,
            },
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub(in super::super) fn symlink_attempt(
    target: &LispString,
    link_path: &Path,
) -> Option<Result<(), Errno>> {
    #[expect(
        clippy::disallowed_methods,
        reason = "GNU make-symbolic-link primitive: creates the user-named symlink with GNU semantics; not the artifact publication seam."
    )]
    Some(
        std::os::unix::fs::symlink(
            EncodedOsPath::from_encoded_bytes(target.as_bytes()),
            link_path,
        )
        .map_err(|err| Errno::from_io(&err)),
    )
}

/// Give TARGET the mode MODE.  This build has no ACL support to copy more.
#[cfg(not(target_vendor = "apple"))]
pub(super) fn copy_permissions(
    copy: &LocalCopy<'_>,
    _source: &fs::File,
    target: &fs::File,
    mode: u32,
) -> Result<(), Flow> {
    target
        .set_permissions(fs::Permissions::from_mode(mode))
        .map_err(|error| copy.target_error("Copying permissions to", error))
}

/// Rename unless the new name exists, as one atomic step
/// (`renameat_noreplace`, GNU `src/sysdep.c:2375-2397`).
pub(in super::super) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    std::cfg_select! {
        any(target_vendor = "apple", target_os = "linux", target_os = "android") => {
            use rustix::fs::{CWD, RenameFlags, renameat_with};
            Ok(renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?)
        }
        _ => {
            let _ = (from, to);
            Err(io::Error::from_raw_os_error(libc::ENOSYS))
        }
    }
}

/// link(2) itself.  `std::fs::hard_link` avoids it on macOS because it follows
/// a symbolic link there, which is what GNU `add-name-to-file` does.
pub(in super::super) fn add_link(from: &Path, to: &Path) -> io::Result<()> {
    Ok(rustix::fs::link(from, to)?)
}
