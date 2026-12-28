//! Shared non-Unix (`windows` + fallback) helpers for `fileio::sys`.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::Path;

use neovm_eval::emacs_core::eval::Context;
use neovm_value::error::Flow;
use neovm_value::heap_types::LispString;
use neovm_value::value::Value;

use crate::emacs_core::timefns::UnixTimestamp;

use super::super::local_copy::LocalCopy;
use super::super::overwrite::TargetExistence;
use super::super::{path_to_lisp_file_name, signal_file_action_error_value};

pub(in super::super) fn query_process_umask() -> Option<u32> {
    None
}

pub(in super::super) fn set_process_umask(_mask: u32) {}

pub(in super::super) fn apply_open_creation_mode(
    _options: &mut fs::OpenOptions,
    _creation_mode: u32,
) {
}

pub(in super::super) fn create_dir_with_mode(path: &Path, _mode: u32) -> io::Result<()> {
    fs::create_dir(path)
}

pub(in super::super) fn file_system_info(_path: &Path) -> io::Result<(i64, i64, i64)> {
    Ok((0, 0, 0))
}

/// Non-Unix directory reader backed by `fs::read_dir`, synthesizing `.` and `..`.
pub(in super::super) struct DirectoryNameReader {
    names: std::vec::IntoIter<LispString>,
}

impl DirectoryNameReader {
    pub(in super::super) fn open(directory: &LispString, path: &Path) -> Result<Self, Flow> {
        let entries = fs::read_dir(path).map_err(|err| {
            signal_file_action_error_value(
                err,
                "Opening directory",
                Value::heap_string(directory.clone()),
            )
        })?;
        let mut names = vec![
            LispString::from_unibyte(b".".to_vec()),
            LispString::from_unibyte(b"..".to_vec()),
        ];
        for entry in entries {
            let entry = entry.map_err(|err| {
                signal_file_action_error_value(
                    err,
                    "Reading directory entry",
                    Value::heap_string(directory.clone()),
                )
            })?;
            // Keep the host entry bytes intact here.  Public directory
            // primitives apply GNU's DECODE_FILE step before matching or
            // returning names.
            names.push(path_to_lisp_file_name(Path::new(&entry.file_name())));
        }
        Ok(Self {
            names: names.into_iter(),
        })
    }

    pub(in super::super) fn next_name(
        &mut self,
        _ctx: &mut Context,
    ) -> Result<Option<LispString>, Flow> {
        Ok(self.names.next())
    }
}

pub(in super::super) fn metadata_modes(meta: &fs::Metadata) -> u32 {
    if meta.permissions().readonly() {
        0o444
    } else {
        0o644
    }
}

pub(in super::super) fn metadata_permission_bits(meta: &fs::Metadata) -> u32 {
    metadata_modes(meta)
}

pub(in super::super) fn metadata_nlinks(_meta: &fs::Metadata) -> u64 {
    1
}

pub(in super::super) fn file_readable(path: &Path) -> bool {
    // GNU's Windows faccessat(R_OK) checks file attributes, so directories
    // are readable even though opening them as regular files fails.
    fs::metadata(path).is_ok()
}

pub(in super::super) fn file_writable(path: &Path) -> bool {
    match fs::metadata(path) {
        // GNU's Windows faccessat(W_OK) is an attribute query: content
        // writability is denied only by FILE_ATTRIBUTE_READONLY.  In
        // particular, a directory must not be opened as a regular file.
        Ok(metadata) => !metadata.permissions().readonly(),
        // If FILENAME does not exist, GNU asks whether its parent is a
        // directory.  The parent's read-only attribute does not control
        // whether entries can be created within a Windows directory.
        Err(err) if err.kind() == ErrorKind::NotFound => path.parent().is_some_and(Path::is_dir),
        Err(_) => false,
    }
}

pub(in super::super) fn file_accessible_directory(path: &Path) -> bool {
    path.is_dir() && fs::read_dir(path).is_ok()
}

pub(in super::super) fn file_executable(path: &Path) -> bool {
    path.exists()
}

pub(in super::super) fn access_file(path: &Path) -> io::Result<()> {
    fs::File::open(path).map(|_| ())
}

pub(in super::super) fn set_file_modes(path: &Path, mode: i64, _nofollow: bool) -> io::Result<()> {
    let mut perms = fs::metadata(path)?.permissions();
    let writable = (mode & 0o222) != 0;
    perms.set_readonly(!writable);
    fs::set_permissions(path, perms)
}

pub(super) fn build_file_times(timestamp: Option<UnixTimestamp>) -> io::Result<fs::FileTimes> {
    let t = match timestamp {
        Some(timestamp) => std::time::SystemTime::try_from(timestamp)
            .map_err(|error| io::Error::new(ErrorKind::InvalidInput, error))?,
        None => std::time::SystemTime::now(),
    };
    Ok(fs::FileTimes::new().set_accessed(t).set_modified(t))
}

/// The `WINDOWSNT` arm of GNU `Fcopy_file` (`src/fileio.c:2321-2341`), whose
/// `w32_copy_file` is CopyFile.
pub(in super::super) fn copy_local_file(
    eval: &mut Context,
    copy: LocalCopy<'_>,
) -> Result<(), Flow> {
    copy.existing.permit_replacing(
        eval,
        copy.target,
        TargetExistence::Unchecked,
        LocalCopy::QUESTION,
    )?;
    #[expect(
        clippy::disallowed_methods,
        reason = "GNU copy-file: copies onto the user-named target; not the artifact seam."
    )]
    fs::copy(copy.source_path, copy.target_path)
        .map_err(|error| copy.both_error("Copying file", super::copy_errno(&error)))?;
    super::apply_copy_timestamps(copy.timestamps, copy.source_path, copy.target_path)
        .map_err(|_| copy.cannot_set_date())
}

pub(in super::super) fn add_link(from: &Path, to: &Path) -> io::Result<()> {
    #[expect(
        clippy::disallowed_methods,
        reason = "GNU add-name-to-file: links the user-named files; not the artifact seam."
    )]
    fs::hard_link(from, to)
}
