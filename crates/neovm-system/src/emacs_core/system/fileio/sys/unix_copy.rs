//! `copy-file` on Unix: the `#else /* not WINDOWSNT */` arm of GNU
//! `Fcopy_file` (`src/fileio.c:2342-2554`).

use std::fs::{File, FileTimes, Metadata, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::fd::IntoRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, fchown};
use std::path::Path;

use neovm_eval::emacs_core::eval::Context;
use neovm_value::error::Flow;

use super::super::default_file_mode_mask;
use super::super::local_copy::{CopyOwnership, CopyPermissions, CopyTimestamps, LocalCopy};
use super::super::overwrite::TargetExistence;
use crate::emacs_core::errno::Errno;

const COPY_BUFFER_BYTES: usize = 1 << 18;

/// The file being written, and whether this copy created it.
enum CopyTarget {
    Created(File),
    Existing(File),
}

impl CopyTarget {
    fn file(&self) -> &File {
        match self {
            Self::Created(file) | Self::Existing(file) => file,
        }
    }

    fn into_file(self) -> File {
        match self {
            Self::Created(file) | Self::Existing(file) => file,
        }
    }
}

pub(in super::super) fn copy_local_file(
    eval: &mut Context,
    copy: LocalCopy<'_>,
) -> Result<(), Flow> {
    let source = open_source(copy.source_path)
        .map_err(|error| copy.source_error("Opening input file", error))?;
    let source_status = source
        .metadata()
        .map_err(|error| copy.source_error("Input file status", error))?;
    if !source_status.is_file() {
        return Err(
            copy.not_a_regular_file(Errno::new(if source_status.is_dir() {
                libc::EISDIR
            } else {
                libc::EINVAL
            })),
        );
    }

    // Until the owner is right, let nobody else read a copy that is to have
    // the source's owner.
    let creation_mode = source_status.mode()
        & match copy.ownership {
            CopyOwnership::CurrentUser => 0o777,
            CopyOwnership::Preserve => 0o700,
        };
    let target = open_target(eval, &copy, &source_status, creation_mode)?;

    eval.maybe_quit()?;
    copy_contents(eval, &copy, &source, target.file())?;
    set_owner_and_mode(&copy, &source, &source_status, &target, creation_mode)?;

    match copy.timestamps {
        CopyTimestamps::Refresh => {}
        CopyTimestamps::Preserve => source_status
            .accessed()
            .and_then(|accessed| {
                let times = FileTimes::new()
                    .set_accessed(accessed)
                    .set_modified(source_status.modified()?);
                target.file().set_times(times)
            })
            .map_err(|_| copy.cannot_set_date())?,
    }

    close(target.into_file()).map_err(|error| copy.target_error("Write error", error))
}

fn open_source(path: &Path) -> io::Result<File> {
    #[expect(
        clippy::disallowed_methods,
        reason = "GNU copy-file: opens the user-named source for reading; nothing is published."
    )]
    // Without O_NONBLOCK, opening a FIFO would wait for a writer before the
    // regular-file check can reject it.
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

fn open_target(
    eval: &mut Context,
    copy: &LocalCopy<'_>,
    source_status: &Metadata,
    creation_mode: u32,
) -> Result<CopyTarget, Flow> {
    const OPENING: &str = "Opening output file";

    #[expect(
        clippy::disallowed_methods,
        reason = "GNU copy-file: creates the user-named target; not the artifact seam."
    )]
    let created = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(creation_mode)
        .open(copy.target_path);
    match created {
        Ok(file) => return Ok(CopyTarget::Created(file)),
        Err(error) if error.raw_os_error() == Some(libc::EEXIST) => {}
        Err(error) => return Err(copy.target_error(OPENING, error)),
    }

    copy.existing.permit_replacing(
        eval,
        copy.target,
        TargetExistence::Known,
        LocalCopy::QUESTION,
    )?;
    #[expect(
        clippy::disallowed_methods,
        reason = "GNU copy-file: writes over the user-named target in place, which keeps its inode, mode and links."
    )]
    let file = OpenOptions::new()
        .write(true)
        .open(copy.target_path)
        .map_err(|error| copy.target_error(OPENING, error))?;
    let target_status = file
        .metadata()
        .map_err(|error| copy.target_error("Output file status", error))?;
    if (source_status.dev(), source_status.ino()) == (target_status.dev(), target_status.ino()) {
        return Err(copy.same_file());
    }
    // GNU opens with O_TRUNC, so it has already emptied the file when it finds
    // that both names are the same one.  Truncating after that check signals
    // the same error and keeps the contents.
    if target_status.is_file() {
        file.set_len(0)
            .map_err(|error| copy.target_error(OPENING, error))?;
    }
    Ok(CopyTarget::Existing(file))
}

fn copy_contents(
    eval: &mut Context,
    copy: &LocalCopy<'_>,
    mut source: &File,
    mut target: &File,
) -> Result<(), Flow> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        if rustix::fs::ioctl_ficlone(target, source).is_ok() {
            return Ok(());
        }
        // A failure here is not reported: the loop below continues where this
        // one stops, and names the file at fault.
        const MOST_AT_ONCE: usize = 1 << 30;
        while matches!(
            rustix::fs::copy_file_range(source, None, target, None, MOST_AT_ONCE),
            Ok(copied) if copied > 0
        ) {
            eval.maybe_quit()?;
        }
    }

    let mut buffer = vec![0; COPY_BUFFER_BYTES];
    loop {
        match source.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(length) => target
                .write_all(&buffer[..length])
                .map_err(|error| copy.target_error("Write error", error))?,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(copy.source_error("Read error", error)),
        }
        eval.maybe_quit()?;
    }
}

/// GNU `src/fileio.c:2451-2496`.
fn set_owner_and_mode(
    copy: &LocalCopy<'_>,
    source: &File,
    source_status: &Metadata,
    target: &CopyTarget,
    creation_mode: u32,
) -> Result<(), Flow> {
    let umask = default_file_mode_mask();
    let mut preserved_mode = source_status.mode() & 0o7777;
    let mut default_mode = source_status.mode() & 0o777 & !umask;
    match copy.ownership {
        CopyOwnership::CurrentUser => {}
        CopyOwnership::Preserve => {
            let (owner, group) = (source_status.uid(), source_status.gid());
            if fchown(target.file(), Some(owner), Some(group)).is_err() {
                // Changing only the group is sometimes allowed.  Drop the bits
                // that would act for the wrong owner or group.
                if fchown(target.file(), None, Some(group)).is_ok() {
                    preserved_mode &= !0o4000;
                } else {
                    preserved_mode = others_as_group(preserved_mode & !0o6000);
                    default_mode = others_as_group(default_mode);
                }
            }
        }
    }

    match (copy.permissions, target) {
        (CopyPermissions::Preserve, _) => {
            super::copy_permissions(copy, source, target.file(), preserved_mode)
        }
        (CopyPermissions::Default, CopyTarget::Existing(_)) => Ok(()),
        (CopyPermissions::Default, CopyTarget::Created(_))
            if creation_mode & !umask == default_mode =>
        {
            Ok(())
        }
        (CopyPermissions::Default, CopyTarget::Created(file)) => file
            .set_permissions(Permissions::from_mode(default_mode))
            .map_err(|error| copy.target_error("Copying permissions to", error)),
    }
}

/// Give the group the permissions of others, since the group is wrong.
fn others_as_group(mode: u32) -> u32 {
    mode & !0o070 | (mode & 0o007) << 3
}

/// Close FILE and report the error, which dropping it would hide.
fn close(file: File) -> io::Result<()> {
    // SAFETY: `into_raw_fd` gives up ownership, so this is the only close.
    if unsafe { libc::close(file.into_raw_fd()) } == 0 {
        return Ok(());
    }
    match io::Error::last_os_error() {
        // The descriptor is closed all the same.
        error if error.kind() == io::ErrorKind::Interrupted => Ok(()),
        error => Err(error),
    }
}
