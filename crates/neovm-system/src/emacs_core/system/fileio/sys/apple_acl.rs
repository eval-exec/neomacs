//! Apple `libSystem` ACL bindings (`file-acl` / `set-file-acl`).

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::ptr;

use neovm_value::error::{EvalResult, Flow};
use neovm_value::foreign_bytes::ForeignBytes;
use neovm_value::heap_types::LispString;
use neovm_value::value::{Value, ValueKind};

use super::super::get_file_errno_data;
use super::super::local_copy::LocalCopy;

/// `sys/acl.h`: extended ACL entries, the type GNU requests for
/// `file-acl` (`HAVE_ACL_TYPE_EXTENDED`).
const ACL_TYPE_EXTENDED: c_int = 0x0000_0100;
/// `sys/acl.h`: access ACL, the type GNU applies in `set-file-acl`.
const ACL_TYPE_ACCESS: c_int = 0x0000_0000;

/// `acl_t` (`struct __acl *`).
type Acl = *mut c_void;

unsafe extern "C" {
    fn acl_get_file(path: *const c_char, acl_type: c_int) -> Acl;
    fn acl_to_text(acl: Acl, len_p: *mut isize) -> *mut c_char;
    fn acl_from_text(text: *const c_char) -> Acl;
    fn acl_set_file(path: *const c_char, acl_type: c_int, acl: Acl) -> c_int;
    fn acl_free(obj: *mut c_void) -> c_int;
    fn acl_get_fd(fd: c_int) -> Acl;
    fn acl_set_fd(fd: c_int, acl: Acl) -> c_int;
    fn acl_init(count: c_int) -> Acl;
}

/// GNU `lib/acl-errno-valid.c:acl_errno_valid`: does ERRNUM mean the system
/// supports ACLs at all?  EBUSY/EINVAL/ENOSYS/ENOTSUP/EOPNOTSUPP describe a
/// mount or platform without ACLs; ENOENT joins them on Apple.
fn acl_errno_valid(errno: i32) -> bool {
    if matches!(
        errno,
        libc::EBUSY | libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP
    ) {
        return false;
    }
    if errno == libc::ENOENT {
        return false;
    }
    if libc::ENOTSUP != libc::EOPNOTSUPP && errno == libc::ENOTSUP {
        return false;
    }
    true
}

/// GNU passes `SSDATA (ENCODE_FILE (absname))` to the ACL calls: a C string,
/// so an embedded NUL ends the name.
fn acl_c_string(path: &Path) -> CString {
    acl_c_string_bytes(path.as_os_str().as_bytes())
}

fn acl_c_string_bytes(bytes: &[u8]) -> CString {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    CString::new(&bytes[..end]).expect("the prefix before a NUL contains no NUL")
}

/// The Apple `HAVE_ACL_SET_FILE` arm of `Ffile_acl`.
///
/// macOS exposes extended (NFSv4-style) ACLs through `ACL_TYPE_EXTENDED`;
/// `acl_get_file` fails with ENOENT for a file that simply has no extended
/// entries, which GNU maps to nil.
pub(in super::super) fn native_file_acl(filename: &LispString, path: &Path) -> EvalResult {
    let encoded = acl_c_string(path);
    // SAFETY: `encoded` is a valid C string; the returned ACL is freed below.
    let acl = unsafe { acl_get_file(encoded.as_ptr(), ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        let error = io::Error::last_os_error();
        let errno = error.raw_os_error().unwrap_or(0);
        if errno == libc::ENOENT || errno == libc::ENOTDIR || !acl_errno_valid(errno) {
            return Ok(Value::NIL);
        }
        return Err(get_file_errno_data(
            &error,
            "Getting ACLs",
            vec![Value::heap_string(filename.clone())],
        ));
    }
    let mut length: isize = 0;
    // SAFETY: `acl` is live; `length` is an out-parameter.
    let text = unsafe { acl_to_text(acl, &raw mut length) };
    if text.is_null() {
        let error = io::Error::last_os_error();
        // GNU captures errno before acl_free (src/fileio.c:3564-3568).
        // SAFETY: `acl` came from `acl_get_file`.
        unsafe { acl_free(acl) };
        return Err(get_file_errno_data(
            &error,
            "Getting ACLs",
            vec![Value::heap_string(filename.clone())],
        ));
    }
    // SAFETY: `acl_to_text` returned a NUL-terminated buffer of `length` bytes;
    // it is copied before both allocations are freed.
    let text_bytes = ForeignBytes::from_c_str(unsafe { CStr::from_ptr(text) });
    // SAFETY: `text` and `acl` were allocated by `acl_to_text` and `acl_get_file`.
    unsafe {
        acl_free(text as *mut c_void);
        acl_free(acl);
    }
    Ok(text_bytes.into_value_by_content())
}

/// The Apple `HAVE_ACL_SET_FILE` arm of `Fset_file_acl`.
pub(in super::super) fn native_set_file_acl(
    filename: &LispString,
    path: &Path,
    acl_string: &Value,
) -> EvalResult {
    let ValueKind::String = acl_string.kind() else {
        return Ok(Value::NIL);
    };
    let text = acl_string
        .as_lisp_string()
        .expect("ValueKind::String must carry LispString payload");
    let c_text = acl_c_string_bytes(text.as_bytes());
    // SAFETY: `c_text` is a valid C string.
    let acl = unsafe { acl_from_text(c_text.as_ptr()) };
    if acl.is_null() {
        let error = io::Error::last_os_error();
        let errno = error.raw_os_error().unwrap_or(0);
        if !acl_errno_valid(errno) {
            return Ok(Value::NIL);
        }
        return Err(get_file_errno_data(
            &error,
            "Converting ACL",
            vec![Value::heap_string(filename.clone())],
        ));
    }
    let encoded = acl_c_string(path);
    // SAFETY: both arguments are valid; the ACL is freed immediately afterwards.
    let fail = unsafe { acl_set_file(encoded.as_ptr(), ACL_TYPE_ACCESS, acl) } != 0;
    // SAFETY: `acl` came from `acl_from_text`.
    unsafe { acl_free(acl) };
    if fail {
        // GNU reads errno after acl_free (src/fileio.c:3625-3628).
        let error = io::Error::last_os_error();
        let errno = error.raw_os_error().unwrap_or(0);
        if !acl_errno_valid(errno) {
            return Ok(Value::NIL);
        }
        return Err(get_file_errno_data(
            &error,
            "Setting ACL",
            vec![Value::heap_string(filename.clone())],
        ));
    }
    Ok(Value::T)
}

/// An ACL this process owns; dropping it frees it.
struct OwnedAcl(ptr::NonNull<c_void>);

impl OwnedAcl {
    /// The extended ACL of FILE, or `None` when it has none.
    fn of(file: &fs::File) -> io::Result<Option<Self>> {
        // SAFETY: the descriptor is open for the duration of the call.
        match ptr::NonNull::new(unsafe { acl_get_fd(file.as_raw_fd()) }) {
            Some(acl) => Ok(Some(Self(acl))),
            None => match io::Error::last_os_error() {
                error if acl_errno_valid(error.raw_os_error().unwrap_or(0)) => Err(error),
                _ => Ok(None),
            },
        }
    }

    fn empty() -> io::Result<Self> {
        // SAFETY: `acl_init` has no preconditions.
        ptr::NonNull::new(unsafe { acl_init(0) })
            .map(Self)
            .ok_or_else(io::Error::last_os_error)
    }

    fn apply(&self, file: &fs::File) -> io::Result<()> {
        // SAFETY: the descriptor is open and the ACL is live.
        if unsafe { acl_set_fd(file.as_raw_fd(), self.0.as_ptr()) } == 0 {
            return Ok(());
        }
        match io::Error::last_os_error() {
            error if acl_errno_valid(error.raw_os_error().unwrap_or(0)) => Err(error),
            // The file system has no ACLs, so there is nothing to set.
            _ => Ok(()),
        }
    }
}

impl Drop for OwnedAcl {
    fn drop(&mut self) {
        // SAFETY: this value owns the ACL, which nothing uses after this.
        unsafe { acl_free(self.0.as_ptr()) };
    }
}

/// Gnulib `qcopy_acl`, which GNU `copy-file` calls for PRESERVE-PERMISSIONS:
/// give TARGET the mode MODE and SOURCE's ACL, or no ACL when SOURCE has none.
pub(super) fn copy_permissions(
    copy: &LocalCopy<'_>,
    source: &fs::File,
    target: &fs::File,
    mode: u32,
) -> Result<(), Flow> {
    let acl = OwnedAcl::of(source)
        .map_err(|error| copy.source_error("Copying permissions from", error))?;
    target
        .set_permissions(fs::Permissions::from_mode(mode))
        .and_then(|()| match acl {
            Some(acl) => acl.apply(target),
            None => match OwnedAcl::of(target)? {
                Some(_) => OwnedAcl::empty()?.apply(target),
                None => Ok(()),
            },
        })
        .map_err(|error| copy.target_error("Copying permissions to", error))
}
