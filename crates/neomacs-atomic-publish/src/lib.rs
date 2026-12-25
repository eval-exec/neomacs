//! Shared atomic file publication seam.
//!
//! Publishing a replacement file onto a stable path (`dest`) while another
//! reader may still hold the previous file open fails on Windows when using
//! `tempfile::NamedTempFile::persist` (which calls
//! `MoveFileExW(MOVEFILE_REPLACE_EXISTING)` and returns `ERROR_ACCESS_DENIED`).
//!
//! This crate routes atomic publication through one seam:
//! 1. Stage the replacement in `dest`'s parent directory.
//! 2. On Windows, clear `FILE_ATTRIBUTE_TEMPORARY` before rename (matching
//!    `tempfile::persist`).
//! 3. Replace `dest` with `std::fs::rename`, which on Windows retries
//!    `ERROR_ACCESS_DENIED` with `FileRenameInfoEx` POSIX semantics so open
//!    readers keep the old inode while `dest` points to the new file.
//!
//! # Windows reader contract
//!
//! POSIX rename over an open destination on Windows requires readers to open
//! the destination with `FILE_SHARE_DELETE` (which Rust's `std::fs::File::open`
//! sets by default). A reader that opens the file without `FILE_SHARE_DELETE`
//! will still cause `rename` to fail with `ERROR_ACCESS_DENIED`.

#![allow(
    clippy::disallowed_methods,
    reason = "This crate is the publication seam: it is the one place allowed to call the direct filesystem publication functions."
)]

use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use tempfile::NamedTempFile;

pub mod non_publishing;

pub use non_publishing::{
    LockFile, StageDir, append_diagnostic, create_diagnostic_log, gnu_user_file_write,
    open_diagnostic_log, open_existing_lock_file, open_lock_file, write_diagnostic,
    write_in_owned_stage,
};

/// Typed error returned by atomic file publication.
#[derive(Debug)]
pub enum PublishError {
    /// Destination has no parent directory in which to stage a temporary file.
    MissingParent { dest: PathBuf },
    /// Failed to create or write the staged temporary file.
    Stage { dest: PathBuf, source: io::Error },
    /// Failed to clear `FILE_ATTRIBUTE_TEMPORARY` on Windows before rename.
    ClearTemporaryAttribute {
        staged: PathBuf,
        dest: PathBuf,
        source: io::Error,
    },
    /// Failed to atomically rename the staged file onto the destination.
    Rename {
        staged: PathBuf,
        dest: PathBuf,
        source: io::Error,
    },
}

impl PublishError {
    /// Underlying `io::Error`, if any.
    pub fn io_error(&self) -> Option<&io::Error> {
        match self {
            Self::MissingParent { .. } => None,
            Self::Stage { source, .. }
            | Self::ClearTemporaryAttribute { source, .. }
            | Self::Rename { source, .. } => Some(source),
        }
    }

    /// Convert into an `io::Error`, preserving the underlying `ErrorKind`.
    pub fn into_io_error(self) -> io::Error {
        let kind = self
            .io_error()
            .map_or(io::ErrorKind::InvalidInput, io::Error::kind);
        io::Error::new(kind, self)
    }
}

impl fmt::Display for PublishError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingParent { dest } => {
                write!(f, "destination {} has no parent directory", dest.display())
            }
            Self::Stage { dest, source } => {
                write!(f, "failed to stage file for {}: {source}", dest.display())
            }
            Self::ClearTemporaryAttribute {
                staged,
                dest,
                source,
            } => write!(
                f,
                "failed to clear FILE_ATTRIBUTE_TEMPORARY on {} before publishing {}: {source}",
                staged.display(),
                dest.display()
            ),
            Self::Rename {
                staged,
                dest,
                source,
            } => write!(
                f,
                "failed to publish {} -> {}: {source}",
                staged.display(),
                dest.display()
            ),
        }
    }
}

impl std::error::Error for PublishError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.io_error().map(|err| err as _)
    }
}

impl From<PublishError> for io::Error {
    fn from(err: PublishError) -> Self {
        err.into_io_error()
    }
}

/// Outcome of a create-once publication (`publish_new_tempfile`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishNewOutcome {
    /// Destination did not exist and was atomically created.
    Created,
    /// Destination already existed and was left untouched.
    AlreadyExists,
}

/// Atomically publish a staged `NamedTempFile` onto `dest` only if `dest` does
/// not already exist (create-once semantics).
pub fn publish_new_tempfile(
    staged: NamedTempFile,
    dest: &Path,
) -> Result<PublishNewOutcome, PublishError> {
    clear_temporary_attribute(staged.path()).map_err(|source| {
        PublishError::ClearTemporaryAttribute {
            staged: staged.path().to_path_buf(),
            dest: dest.to_path_buf(),
            source,
        }
    })?;
    match staged.persist_noclobber(dest) {
        Ok(_) => Ok(PublishNewOutcome::Created),
        Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {
            Ok(PublishNewOutcome::AlreadyExists)
        }
        Err(err) => Err(PublishError::Rename {
            staged: err.file.path().to_path_buf(),
            dest: dest.to_path_buf(),
            source: err.error,
        }),
    }
}

/// Atomically publish a staged `NamedTempFile` onto `dest`.
///
/// If publication fails, the temporary file is removed on drop.
pub fn publish_staged_tempfile(staged: NamedTempFile, dest: &Path) -> Result<(), PublishError> {
    let temp_path = staged.into_temp_path();
    publish_staged_path(temp_path.as_ref(), dest)?;
    let _ = temp_path.keep();
    Ok(())
}

/// Atomically publish an already-staged file at `staged` onto `dest`.
pub fn publish_staged_path(staged: &Path, dest: &Path) -> Result<(), PublishError> {
    clear_temporary_attribute(staged).map_err(|source| PublishError::ClearTemporaryAttribute {
        staged: staged.to_path_buf(),
        dest: dest.to_path_buf(),
        source,
    })?;
    std::fs::rename(staged, dest).map_err(|source| PublishError::Rename {
        staged: staged.to_path_buf(),
        dest: dest.to_path_buf(),
        source,
    })
}

/// Stage a copy of `source` in `dest`'s parent directory, preserve the source
/// permissions, fsync it, and atomically publish it onto `dest`.
///
/// This is the file-content counterpart of [`write_atomically`]: build and
/// install steps that carry an existing file to a stable destination use it
/// instead of copying onto the destination in place.
pub fn copy_atomically(source: &Path, dest: &Path) -> Result<(), PublishError> {
    let parent = dest.parent().ok_or_else(|| PublishError::MissingParent {
        dest: dest.to_path_buf(),
    })?;
    let mut staged = NamedTempFile::new_in(parent).map_err(|source_err| PublishError::Stage {
        dest: dest.to_path_buf(),
        source: source_err,
    })?;
    let mut input = std::fs::File::open(source).map_err(|source_err| PublishError::Stage {
        dest: dest.to_path_buf(),
        source: source_err,
    })?;
    io::copy(&mut input, staged.as_file_mut()).map_err(|source_err| PublishError::Stage {
        dest: dest.to_path_buf(),
        source: source_err,
    })?;
    let permissions = input
        .metadata()
        .map_err(|source_err| PublishError::Stage {
            dest: dest.to_path_buf(),
            source: source_err,
        })?
        .permissions();
    staged
        .as_file()
        .set_permissions(permissions)
        .and_then(|()| staged.as_file().sync_all())
        .map_err(|source_err| PublishError::Stage {
            dest: dest.to_path_buf(),
            source: source_err,
        })?;
    // A read-only source would make both the staged file and (on a replace) the
    // destination read-only, which blocks the rename and leaves a temp file
    // that NamedTempFile's Drop cannot delete. Clear the attribute on both
    // before publishing; the published bytes are unchanged.
    #[cfg(windows)]
    {
        clear_readonly_attribute(staged.path()).map_err(|source_err| PublishError::Stage {
            dest: dest.to_path_buf(),
            source: source_err,
        })?;
        clear_readonly_attribute(dest).map_err(|source_err| PublishError::Stage {
            dest: dest.to_path_buf(),
            source: source_err,
        })?;
    }
    publish_staged_tempfile(staged, dest)?;
    #[cfg(unix)]
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Clear the Windows read-only attribute; a missing path is already
/// replaceable.
#[cfg(windows)]
fn clear_readonly_attribute(path: &Path) -> io::Result<()> {
    let permissions = match std::fs::metadata(path) {
        Ok(metadata) => metadata.permissions(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if !permissions.readonly() {
        return Ok(());
    }
    let mut permissions = permissions;
    permissions.set_readonly(false);
    std::fs::set_permissions(path, permissions)
}

/// Unix permission mode applied to a newly staged publication before rename.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StagedFileMode {
    /// Keep `NamedTempFile`'s default private permissions (`0o600` on Unix).
    Private,
    /// Set world-readable data-file permissions (`0o644` on Unix) so installed
    /// runtime artifacts (for example `etc/DOC`) remain readable after a root
    /// install regardless of the build environment's umask.
    PublicReadable,
}

fn write_atomically_with_mode(
    dest: &Path,
    bytes: &[u8],
    mode: StagedFileMode,
) -> Result<(), PublishError> {
    let parent = dest.parent().ok_or_else(|| PublishError::MissingParent {
        dest: dest.to_path_buf(),
    })?;
    let mut staged = NamedTempFile::new_in(parent).map_err(|source| PublishError::Stage {
        dest: dest.to_path_buf(),
        source,
    })?;
    staged
        .write_all(bytes)
        .and_then(|()| staged.flush())
        .and_then(|()| {
            #[cfg(unix)]
            if matches!(mode, StagedFileMode::PublicReadable) {
                use std::os::unix::fs::PermissionsExt;
                staged
                    .as_file()
                    .set_permissions(std::fs::Permissions::from_mode(0o644))?;
            }
            #[cfg(not(unix))]
            let _ = mode;
            staged.as_file().sync_all()
        })
        .map_err(|source| PublishError::Stage {
            dest: dest.to_path_buf(),
            source,
        })?;
    publish_staged_tempfile(staged, dest)?;
    #[cfg(unix)]
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Stage `bytes` in `dest`'s parent directory and atomically publish onto `dest`.
pub fn write_atomically(dest: &Path, bytes: &[u8]) -> Result<(), PublishError> {
    write_atomically_with_mode(dest, bytes, StagedFileMode::Private)
}

/// Stage `bytes` in `dest`'s parent directory with world-readable permissions
/// (`0o644` on Unix) and atomically publish onto `dest`.
///
/// Use this for installed runtime data files (such as `etc/DOC`) that packaging
/// scripts preserve via `cp -a` and ordinary users must be able to read after a
/// root installation.
pub fn write_public_atomically(dest: &Path, bytes: &[u8]) -> Result<(), PublishError> {
    write_atomically_with_mode(dest, bytes, StagedFileMode::PublicReadable)
}

/// Stage `bytes` and atomically publish them onto an existing file while
/// keeping that file's permissions (for example an executable's mode bits).
///
/// A destination that does not exist is published with the staged file's
/// permissions, like [`write_atomically`].
pub fn rewrite_atomically(dest: &Path, bytes: &[u8]) -> Result<(), PublishError> {
    let parent = dest.parent().ok_or_else(|| PublishError::MissingParent {
        dest: dest.to_path_buf(),
    })?;
    let mut staged = NamedTempFile::new_in(parent).map_err(|source| PublishError::Stage {
        dest: dest.to_path_buf(),
        source,
    })?;
    staged
        .write_all(bytes)
        .and_then(|()| staged.flush())
        .and_then(|()| {
            let permissions = match std::fs::metadata(dest) {
                Ok(metadata) => metadata.permissions(),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    staged.as_file().metadata()?.permissions()
                }
                Err(error) => return Err(error),
            };
            staged.as_file().set_permissions(permissions)
        })
        .and_then(|()| staged.as_file().sync_all())
        .map_err(|source| PublishError::Stage {
            dest: dest.to_path_buf(),
            source,
        })?;
    publish_staged_tempfile(staged, dest)?;
    #[cfg(unix)]
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

#[cfg(windows)]
fn clear_temporary_attribute(path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_TEMPORARY, GetFileAttributesW,
        INVALID_FILE_ATTRIBUTES, SetFileAttributesW,
    };

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 path buffer valid for the call.
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return Err(io::Error::last_os_error());
    }
    if attrs & FILE_ATTRIBUTE_TEMPORARY == 0 {
        return Ok(());
    }
    let cleared = attrs & !FILE_ATTRIBUTE_TEMPORARY;
    let next = if cleared == 0 {
        FILE_ATTRIBUTE_NORMAL
    } else {
        cleared
    };
    // SAFETY: `wide` is a NUL-terminated UTF-16 path buffer valid for the call.
    if unsafe { SetFileAttributesW(wide.as_ptr(), next) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn clear_temporary_attribute(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Read;

    #[test]
    fn copy_atomically_replaces_destination_with_source_bytes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let source = dir.path().join("source.bin");
        let dest = dir.path().join("dest.bin");
        std::fs::write(&source, b"new contents").expect("write source");
        std::fs::write(&dest, b"old contents").expect("write dest");
        copy_atomically(&source, &dest).expect("copy and publish");
        assert_eq!(std::fs::read(&dest).expect("read dest"), b"new contents");
    }

    #[test]
    fn publish_atomically_replaces_file_while_reader_holds_old_handle() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = dir.path().join("published.bin");
        write_atomically(&dest, b"first-generation-bytes").expect("initial publish");

        let mut reader = File::open(&dest).expect("open first generation");

        write_atomically(&dest, b"second-generation-bytes")
            .expect("replace while reader holds previous file open");

        let mut old_bytes = Vec::new();
        reader.read_to_end(&mut old_bytes).expect("read old handle");
        assert_eq!(old_bytes, b"first-generation-bytes");

        let new_bytes = std::fs::read(&dest).expect("read new destination");
        assert_eq!(new_bytes, b"second-generation-bytes");
    }

    #[test]
    fn write_public_atomically_sets_readable_mode_and_preserves_open_readers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = dir.path().join("DOC");
        write_public_atomically(&dest, b"v1").expect("initial public publish");

        let mut reader = File::open(&dest).expect("open v1");
        write_public_atomically(&dest, b"v2").expect("replace public file");

        let mut old_bytes = Vec::new();
        reader.read_to_end(&mut old_bytes).expect("read v1 handle");
        assert_eq!(old_bytes, b"v1");
        assert_eq!(std::fs::read(&dest).expect("read v2"), b"v2");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dest)
                .expect("stat DOC")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o644);
        }
    }
}
