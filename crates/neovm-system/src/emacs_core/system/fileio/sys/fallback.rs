//! Fallback filesystem backend for targets that are neither Unix nor Windows.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::Path;

use neovm_value::heap_types::LispString;

use crate::emacs_core::errno::Errno;
use crate::emacs_core::timefns::UnixTimestamp;

use super::super::{CopyTimestampPolicy, FileTimeSymlinks, LstatFileIdentity};
use super::non_unix::build_file_times;

pub(in super::super) use super::non_unix::{
    DirectoryNameReader, access_file, apply_open_creation_mode, create_dir_with_mode,
    file_accessible_directory, file_executable, file_readable, file_system_info, file_writable,
    metadata_modes, metadata_nlinks, metadata_permission_bits, query_process_umask, same_file,
    set_file_modes, set_process_umask,
};

pub(in super::super) fn copy_symlink_target(
    _from_path: &Path,
    _target: &Path,
    _to_path: &Path,
) -> io::Result<()> {
    Err(io::Error::from(ErrorKind::Unsupported))
}

pub(in super::super) fn lstat_file_identity(
    _path: &Path,
    _sym_meta: &fs::Metadata,
) -> LstatFileIdentity {
    LstatFileIdentity {
        nlinks: 1,
        inode: 0,
        device: 0,
    }
}

pub(in super::super) fn file_name_case_insensitive(_path: &Path) -> bool {
    false
}

pub(in super::super) fn set_file_times(
    path: &Path,
    timestamp: Option<UnixTimestamp>,
    symlinks: FileTimeSymlinks,
) -> io::Result<()> {
    match symlinks {
        FileTimeSymlinks::Follow => {
            #[expect(
                clippy::disallowed_methods,
                reason = "GNU set-file-times fallback: opens the user-named path to update timestamps; not an artifact publication."
            )]
            let file = fs::OpenOptions::new().write(true).open(path)?;
            file.set_times(build_file_times(timestamp)?)
        }
        FileTimeSymlinks::NoFollow => Err(io::Error::new(
            ErrorKind::Unsupported,
            "nofollow set-file-times is unsupported on this platform",
        )),
    }
}

pub(in super::super) fn symlink_attempt(
    _target: &LispString,
    _link_path: &Path,
) -> Option<Result<(), Errno>> {
    None
}

pub(in super::super) fn apply_copy_timestamp_policy(
    policy: CopyTimestampPolicy,
    source: &fs::Metadata,
    destination: &Path,
) -> io::Result<()> {
    match policy {
        CopyTimestampPolicy::Refresh => Ok(()),
        CopyTimestampPolicy::Preserve => {
            let times = fs::FileTimes::new()
                .set_accessed(source.accessed()?)
                .set_modified(source.modified()?);
            fs::File::open(destination)?.set_times(times)
        }
    }
}
