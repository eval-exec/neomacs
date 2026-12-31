//! Thread-safe POSIX `*_r` lookup helpers (`getpwuid_r`, `getgrgid_r`, and the
//! shared `ERANGE` retry loop).
//!
//! Follow-up callers outside this wave's audited scope (`file_name_expand.rs`,
//! `file_names.rs`) can route `getpwnam_r`/`getpwuid_r` through
//! [`retry_erange_lookup`] in a subsequent cleanup.

#[cfg(all(unix, not(miri)))]
use std::ffi::CStr;
#[cfg(unix)]
use std::mem::MaybeUninit;

use crate::foreign_bytes::ForeignBytes;

/// Run a POSIX `*_r` entry lookup that populates an output struct `T` using a
/// caller-supplied scratch buffer and returns `libc::ERANGE` when that buffer
/// is too small.
///
/// The scratch buffer starts at 1 KiB and doubles up to 1 MiB. When `call`
/// returns `0` with a non-null `result` pointer, `extract` runs while the
/// scratch buffer is still live so any C string pointers inside `entry` remain
/// valid.
///
/// # Safety
/// - `T` must be a C struct valid to initialize via `call` starting from
///   zeroed bytes (e.g. `libc::passwd`, `libc::group`, `libc::servent`).
/// - Whenever `call` returns `0` and writes a non-null `result` pointer, the
///   struct at `entry` must be validly initialized for reading by `extract`.
#[cfg(unix)]
pub unsafe fn retry_erange_lookup<T, R>(
    mut call: impl FnMut(*mut T, *mut libc::c_char, libc::size_t, *mut *mut T) -> libc::c_int,
    extract: impl FnOnce(&T) -> Option<R>,
) -> Option<R> {
    let mut buf_len = 1024usize;
    loop {
        let mut buf = vec![0u8; buf_len];
        let mut entry = MaybeUninit::<T>::zeroed();
        let mut result: *mut T = std::ptr::null_mut();
        let rc = call(
            entry.as_mut_ptr(),
            buf.as_mut_ptr().cast(),
            buf_len,
            &mut result,
        );
        if rc == 0 {
            if result.is_null() {
                return None;
            }
            // SAFETY: guaranteed by the caller's `# Safety` contract when
            // `rc == 0` and `result` is non-null; `buf` remains live across
            // `extract`.
            let initialized = unsafe { entry.assume_init_ref() };
            return extract(initialized);
        }
        if rc == libc::ERANGE && buf_len < (1 << 20) {
            buf_len *= 2;
            continue;
        }
        return None;
    }
}

/// Thread-safe `getpwuid_r` lookup returning the bytes of `pw_name`.
///
/// Under Miri (`#[cfg(miri)]`), returns `None`: Miri does not implement POSIX
/// `getpwuid_r`/`getgrgid_r` shims (same convention as
/// `runtime_identity/mod.rs`), and callers treat `None` as an absent lookup.
#[cfg(all(unix, not(miri)))]
pub fn lookup_user_name(uid: u32) -> Option<ForeignBytes> {
    // SAFETY:
    // - `libc::passwd` is a C POD struct; `getpwuid_r` initializes `entry` and
    //   writes string data into `buf` when it returns `0` with a non-null
    //   `result`.
    // - `entry`, `buf` (with `len` bytes), and `result` are valid
    //   out-parameters supplied by `retry_erange_lookup`.
    // - When `pwd.pw_name` is non-null, it points to a NUL-terminated C string
    //   inside the live scratch buffer for the duration of the extract closure.
    unsafe {
        retry_erange_lookup::<libc::passwd, ForeignBytes>(
            |entry, buf, len, result| libc::getpwuid_r(uid as libc::uid_t, entry, buf, len, result),
            |pwd| {
                if pwd.pw_name.is_null() {
                    return None;
                }
                Some(ForeignBytes::from_c_str(CStr::from_ptr(pwd.pw_name)))
            },
        )
    }
}

#[cfg(any(not(unix), miri))]
pub fn lookup_user_name(_uid: u32) -> Option<ForeignBytes> {
    None
}

/// Thread-safe `getpwuid_r` lookup returning `pw_dir`, the home directory in
/// the user database, whatever `HOME` says.
#[cfg(all(unix, not(miri)))]
pub fn lookup_user_home(uid: u32) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;

    // SAFETY: as for `lookup_user_name`, with `pw_dir` in place of `pw_name`.
    unsafe {
        retry_erange_lookup::<libc::passwd, std::path::PathBuf>(
            |entry, buf, len, result| libc::getpwuid_r(uid as libc::uid_t, entry, buf, len, result),
            |pwd| {
                if pwd.pw_dir.is_null() {
                    return None;
                }
                let dir = CStr::from_ptr(pwd.pw_dir).to_bytes();
                (!dir.is_empty()).then(|| std::ffi::OsStr::from_bytes(dir).into())
            },
        )
    }
}

#[cfg(any(not(unix), miri))]
pub fn lookup_user_home(_uid: u32) -> Option<std::path::PathBuf> {
    None
}

/// Thread-safe `getgrgid_r` lookup returning the bytes of `gr_name`.
///
/// Under Miri (`#[cfg(miri)]`), returns `None`: Miri does not implement POSIX
/// `getpwuid_r`/`getgrgid_r` shims (same convention as
/// `runtime_identity/mod.rs`), and callers treat `None` as an absent lookup.
#[cfg(all(unix, not(miri)))]
pub fn lookup_group_name(gid: u32) -> Option<ForeignBytes> {
    // SAFETY:
    // - `libc::group` is a C POD struct; `getgrgid_r` initializes `entry` and
    //   writes string data into `buf` when it returns `0` with a non-null
    //   `result`.
    // - `entry`, `buf` (with `len` bytes), and `result` are valid
    //   out-parameters supplied by `retry_erange_lookup`.
    // - When `grp.gr_name` is non-null, it points to a NUL-terminated C string
    //   inside the live scratch buffer for the duration of the extract closure.
    unsafe {
        retry_erange_lookup::<libc::group, ForeignBytes>(
            |entry, buf, len, result| libc::getgrgid_r(gid as libc::gid_t, entry, buf, len, result),
            |grp| {
                if grp.gr_name.is_null() {
                    return None;
                }
                Some(ForeignBytes::from_c_str(CStr::from_ptr(grp.gr_name)))
            },
        )
    }
}

#[cfg(any(not(unix), miri))]
pub fn lookup_group_name(_gid: u32) -> Option<ForeignBytes> {
    None
}

/// One walk through the user or the group database of the system.
///
/// `getpwent` and `getgrent` keep their place in one static of the C library
/// and return a pointer into another, so only one walk may run at a time.  A
/// value of this type is that walk: it holds the lock, starts at the first
/// entry, and closes the database when it is dropped.
#[cfg(all(unix, not(miri)))]
struct AccountWalk<D: AccountDatabase> {
    _only_walk: std::sync::MutexGuard<'static, ()>,
    _database: std::marker::PhantomData<D>,
}

/// The three calls of the C library for one of the databases.
#[cfg(all(unix, not(miri)))]
trait AccountDatabase {
    /// # Safety
    /// The caller holds the lock of [`AccountWalk`].
    unsafe fn rewind();

    /// The name in the next entry, or null after the last one.
    ///
    /// # Safety
    /// The caller holds the lock of [`AccountWalk`].  The pointer is valid
    /// until the next call into the same database.
    unsafe fn next_name() -> *const libc::c_char;

    /// # Safety
    /// The caller holds the lock of [`AccountWalk`].
    unsafe fn close();
}

#[cfg(all(unix, not(miri)))]
enum Users {}

#[cfg(all(unix, not(miri)))]
impl AccountDatabase for Users {
    unsafe fn rewind() {
        // SAFETY: takes no arguments; the caller holds the lock.
        unsafe { libc::setpwent() }
    }

    unsafe fn next_name() -> *const libc::c_char {
        // SAFETY: the caller holds the lock; a non-null entry is initialized.
        unsafe {
            libc::getpwent()
                .as_ref()
                .map_or(std::ptr::null(), |entry| entry.pw_name.cast_const())
        }
    }

    unsafe fn close() {
        // SAFETY: takes no arguments; the caller holds the lock.
        unsafe { libc::endpwent() }
    }
}

#[cfg(all(unix, not(miri)))]
enum Groups {}

#[cfg(all(unix, not(miri)))]
impl AccountDatabase for Groups {
    unsafe fn rewind() {
        // SAFETY: takes no arguments; the caller holds the lock.
        unsafe { libc::setgrent() }
    }

    unsafe fn next_name() -> *const libc::c_char {
        // SAFETY: the caller holds the lock; a non-null entry is initialized.
        unsafe {
            libc::getgrent()
                .as_ref()
                .map_or(std::ptr::null(), |entry| entry.gr_name.cast_const())
        }
    }

    unsafe fn close() {
        // SAFETY: takes no arguments; the caller holds the lock.
        unsafe { libc::endgrent() }
    }
}

#[cfg(all(unix, not(miri)))]
impl<D: AccountDatabase> AccountWalk<D> {
    fn start() -> Self {
        static ONLY_WALK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let walk = Self {
            _only_walk: ONLY_WALK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            _database: std::marker::PhantomData,
        };
        // SAFETY: `walk` holds the lock.
        unsafe { D::rewind() };
        walk
    }
}

#[cfg(all(unix, not(miri)))]
impl<D: AccountDatabase> Iterator for AccountWalk<D> {
    type Item = ForeignBytes;

    fn next(&mut self) -> Option<ForeignBytes> {
        // SAFETY: `self` holds the lock, and the name is copied before the
        // next call into the database.
        unsafe {
            let name = D::next_name();
            (!name.is_null()).then(|| ForeignBytes::from_c_str(CStr::from_ptr(name)))
        }
    }
}

#[cfg(all(unix, not(miri)))]
impl<D: AccountDatabase> Drop for AccountWalk<D> {
    fn drop(&mut self) {
        // SAFETY: `self` still holds the lock.
        unsafe { D::close() }
    }
}

/// The names of all users the system knows, from every source it is set up to
/// ask (`getpwent`), in its order.  Empty where there is no such call.
pub fn user_names() -> Vec<ForeignBytes> {
    std::cfg_select! {
        all(unix, not(miri)) => { AccountWalk::<Users>::start().collect() }
        _ => { Vec::new() }
    }
}

/// The names of all groups the system knows (`getgrent`), in its order.
/// Empty where there is no such call.
pub fn group_names() -> Vec<ForeignBytes> {
    std::cfg_select! {
        all(unix, not(miri)) => { AccountWalk::<Groups>::start().collect() }
        _ => { Vec::new() }
    }
}
