//! Foundation backend for `system-move-file-to-trash`.

use std::ffi::CString;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr::NonNull;

use objc2::rc::autoreleasepool;
use objc2_foundation::{NSError, NSFileManager, NSPOSIXErrorDomain, NSURL, NSUnderlyingErrorKey};

/// Move PATH to the Trash of the volume it is on.  A symbolic link is moved
/// itself, not its target.
///
/// GNU reports a failure with whatever `errno` AppKit left behind
/// (`src/nsfns.m:2605`).  This returns the cause instead.
pub(in super::super) fn move_to_trash(path: &Path) -> io::Result<()> {
    let is_directory = std::fs::symlink_metadata(path)?.is_dir();
    // The file-system representation keeps the exact bytes of the name.
    let name = CString::new(path.as_os_str().as_bytes())?;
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
            .map_err(|error| io_error(&error))
    })
}

/// Return the POSIX error behind ERROR, or its description if there is none.
fn io_error(error: &NSError) -> io::Error {
    // SAFETY: both statics are initialized by Foundation and never written.
    let (posix_domain, underlying_key) = unsafe { (NSPOSIXErrorDomain, NSUnderlyingErrorKey) };
    if &*error.domain() == posix_domain
        && let Ok(errno) = i32::try_from(error.code())
    {
        return io::Error::from_raw_os_error(errno);
    }
    if let Some(underlying) = error
        .userInfo()
        .objectForKey(underlying_key)
        .and_then(|value| value.downcast::<NSError>().ok())
    {
        return io_error(&underlying);
    }
    /// `NSFileWriteNoPermissionError` (Foundation/FoundationErrors.h).
    const WRITE_NO_PERMISSION: isize = 513;
    if error.code() == WRITE_NO_PERMISSION {
        return io::Error::from_raw_os_error(libc::EACCES);
    }
    io::Error::new(ErrorKind::Other, error.localizedDescription().to_string())
}
