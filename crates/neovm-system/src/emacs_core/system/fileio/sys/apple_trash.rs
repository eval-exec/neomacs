//! Foundation backend for `system-move-file-to-trash`.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr::NonNull;

use objc2::rc::{Retained, autoreleasepool};
use objc2_foundation::{
    NSCocoaErrorDomain, NSError, NSFileManager, NSPOSIXErrorDomain, NSURL, NSUnderlyingErrorKey,
};

use crate::emacs_core::errno::Errno;

use super::TrashError;

/// Move PATH to the Trash of the volume it is on.  A symbolic link is moved
/// itself, not its target.
///
/// GNU reports a failure with whatever `errno` AppKit left behind
/// (`src/nsfns.m:2605`).  This returns the actual cause: a mapped POSIX errno
/// when Foundation reports one, or the Foundation localized description when
/// there is no POSIX equivalent.
pub(in super::super) fn move_to_trash(path: &Path) -> Result<(), TrashError> {
    let is_directory = std::fs::symlink_metadata(path)
        .map_err(|err| TrashError::Posix(Errno::from_io(&err)))?
        .is_dir();
    // The file-system representation keeps the exact bytes of the name.
    let name = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| TrashError::Posix(Errno::new(libc::EINVAL)))?;
    let name = NonNull::from(name.as_c_str()).cast();
    autoreleasepool(|_| {
        // SAFETY: `name` points to a NUL-terminated string that outlives the
        // call, and the URL copies it.
        let url = unsafe {
            NSURL::fileURLWithFileSystemRepresentation_isDirectory_relativeToURL(
                name,
                is_directory,
                None,
            )
        };
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, None)
            .map_err(|error| ns_error_to_trash_error(&error))
    })
}

/// Extract a POSIX `Errno` from an `NSError` (walking its bounded
/// `NSUnderlyingErrorKey` chain and mapping well-known `NSCocoaErrorDomain`
/// file errors), or preserve its localized description when no POSIX mapping
/// exists.
fn ns_error_to_trash_error(root: &NSError) -> TrashError {
    /// Maximum `NSUnderlyingErrorKey` chain hops to inspect before falling back.
    const MAX_UNDERLYING_DEPTH: usize = 16;

    // SAFETY: Foundation initializes these error-domain/key statics before
    // `main` and never mutates them.
    let (posix_domain, cocoa_domain, underlying_key) =
        unsafe { (NSPOSIXErrorDomain, NSCocoaErrorDomain, NSUnderlyingErrorKey) };

    let mut current: Option<Retained<NSError>> = None;
    let mut cocoa_errno: Option<Errno> = None;

    for _ in 0..MAX_UNDERLYING_DEPTH {
        let error: &NSError = current.as_deref().unwrap_or(root);
        let domain = error.domain();
        if &*domain == posix_domain
            && let Ok(errno) = i32::try_from(error.code())
        {
            return TrashError::Posix(Errno::new(errno));
        }
        if cocoa_errno.is_none() && &*domain == cocoa_domain {
            cocoa_errno = map_cocoa_file_error_code(error.code());
        }
        let next = error
            .userInfo()
            .objectForKey(underlying_key)
            .and_then(|value| value.downcast::<NSError>().ok());
        match next {
            Some(underlying) => current = Some(underlying),
            None => break,
        }
    }

    if let Some(errno) = cocoa_errno {
        return TrashError::Posix(errno);
    }

    TrashError::Foundation {
        message: root.localizedDescription().to_string(),
    }
}

/// Map standard `NSCocoaErrorDomain` file error codes (`FoundationErrors.h`)
/// to their POSIX equivalents.
fn map_cocoa_file_error_code(code: isize) -> Option<Errno> {
    /// `NSFileNoSuchFileError`
    const FILE_NO_SUCH_FILE: isize = 4;
    /// `NSFileReadNoPermissionError`
    const FILE_READ_NO_PERMISSION: isize = 257;
    /// `NSFileReadNoSuchFileError`
    const FILE_READ_NO_SUCH_FILE: isize = 260;
    /// `NSFileWriteNoPermissionError`
    const FILE_WRITE_NO_PERMISSION: isize = 513;
    /// `NSFileWriteVolumeReadOnlyError`
    const FILE_WRITE_VOLUME_READ_ONLY: isize = 642;

    match code {
        FILE_NO_SUCH_FILE | FILE_READ_NO_SUCH_FILE => Some(Errno::new(libc::ENOENT)),
        FILE_READ_NO_PERMISSION | FILE_WRITE_NO_PERMISSION => Some(Errno::new(libc::EACCES)),
        FILE_WRITE_VOLUME_READ_ONLY => Some(Errno::new(libc::EROFS)),
        _ => None,
    }
}
