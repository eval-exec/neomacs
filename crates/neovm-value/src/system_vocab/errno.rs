//! GNU's errno-to-text boundary.
//!
//! [`emacs_strerror`] is GNU's `emacs_strerror` (`src/emacs.c:3254`), and it is
//! what every GNU error message that quotes an errno is built from:
//! `report_file_notify_error` (`src/fileio.c:307`), the file-error paths in
//! `fileio.c`, the process diagnostics in `process.c`. Its text is the bare
//! `strerror` string -- "No such file or directory", "Invalid argument".
//!
//! Rust's equivalent is NOT that string. `io::Error`, and every error type
//! that wraps it (`rustix::io::Errno`), append " (os error N)". So a Rust
//! error carried across an interface and stringified at the Lisp boundary
//! emits text GNU never produces:
//!
//! ```text
//!   GNU:   "No such file or directory"
//!   Rust:  "No such file or directory (os error 2)"
//! ```
//!
//! That is a divergence which only appears at the boundary, which is why it
//! keeps recurring: the error is correct where it is raised, and only becomes
//! wrong where it is formatted. [`Errno`] exists so a boundary cannot make
//! that mistake -- it is the only shape the file-notify error constructors
//! accept for an OS failure, and its only rendering is `strerror`.
//!
//! Not a mirror module in the four-population sense, for two reasons: GNU has
//! no `src/errno.c` for a port to mirror (`emacs_strerror` sits among
//! `src/emacs.c`'s other host plumbing), and this has no elisp surface at all
//! -- no subr and no variable. It is the shared machinery three subsystems
//! each used to duplicate by hand (`system/fileio`, `system/process`, and
//! `lisp/native/fns`, whose copy was a live defect rather than a duplicate).

use std::ffi::CStr;

/// An errno, rendered the way GNU's Lisp boundary renders one.
///
/// Not a `String`, deliberately. A caller cannot pass pre-formatted text where
/// an `Errno` is expected, so Rust's `"... (os error N)"` cannot reach Lisp
/// through any error path that takes one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Errno(libc::c_int);

/// GNU `get_file_errno_data`'s choice of Lisp condition for an OS errno
/// (`src/fileio.c:265-290`, reached from `report_file_errno`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileErrnoCondition {
    /// `ENOENT`.
    FileMissing,
    /// `EEXIST`.
    FileAlreadyExists,
    /// `EACCES`.
    PermissionDenied,
    /// Every other errno.
    FileError,
}

impl FileErrnoCondition {
    /// The Lisp condition symbol GNU signals for this class.
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::FileMissing => "file-missing",
            Self::FileAlreadyExists => "file-already-exists",
            Self::PermissionDenied => "permission-denied",
            Self::FileError => "file-error",
        }
    }
}

impl Errno {
    pub const fn new(errno: libc::c_int) -> Self {
        Self(errno)
    }

    /// Recover the POSIX `errno` from a `std::io::Error`.
    ///
    /// On Unix, `error.raw_os_error()` is already a POSIX `errno`.
    ///
    /// On Windows, `error.raw_os_error()` is a Win32 (`GetLastError`) or
    /// Winsock (`WSAGetLastError`) error code, which lives in a different
    /// number space from UCRT's POSIX `errno` (`ERROR_PATH_NOT_FOUND` is 3,
    /// which `strerror(3)` renders as `ESRCH` / `"No such process"`, and
    /// `ERROR_ACCESS_DENIED` is 5, which `strerror(5)` renders as `EIO` /
    /// `"Input/output error"`).  Translate codes in [`Self::from_win32_error`]
    /// first (GNU `src/w32.c` explicit mappings and Microsoft UCRT
    /// `ucrt/misc/errno.cpp`), then fall back to [`Self::from_io_error_kind`]
    /// for codes outside that table:
    ///
    /// - For `file-attributes` (`0 | ENOENT | ENOTDIR` -> `nil`), Rust's
    ///   `ErrorKind` only classifies `ERROR_DIRECTORY` (267) as
    ///   `NotADirectory` -> `ENOTDIR` (matching GNU `stat_worker` at
    ///   `src/w32.c:5687`, whereas UCRT's bare `EINVAL` fallback would signal
    ///   on a non-directory path component); no other unmapped code maps to
    ///   `ENOENT` or `ENOTDIR`.
    /// - For `read_link` (`0 | ENOENT | ENOTDIR | EINVAL` -> `nil`), falling
    ///   back to `EIO` on uncategorized Win32 errors avoids silently turning
    ///   hardware/device errors such as `ERROR_IO_DEVICE` (1117) into `nil`
    ///   the way UCRT's bare `EINVAL` default would.
    pub fn from_io(error: &std::io::Error) -> Self {
        #[cfg(windows)]
        {
            if let Some(code) = error.raw_os_error()
                && let Some(mapped) = Self::from_win32_error(code as u32)
            {
                return mapped;
            }
            Self::from_io_error_kind(error.kind())
        }
        #[cfg(not(windows))]
        {
            error
                .raw_os_error()
                .map(Self)
                .unwrap_or_else(|| Self::from_io_error_kind(error.kind()))
        }
    }

    /// Translate a Win32 (`GetLastError`) or Winsock (`WSAGetLastError`)
    /// error code into the POSIX `errno` that GNU Emacs on Windows observes.
    ///
    /// Every row comes strictly from one of two primary sources:
    /// 1. Explicit assignments in GNU Emacs 31.1
    ///    (`a360712c9d272d950d8d8255ef74570f7e90b7d9`) `src/w32.c` (plus
    ///    Winsock mappings in `src/w32.c:7937-8004` and `nt/inc/sys/socket.h`).
    /// 2. Microsoft UCRT `ucrt/misc/errno.cpp` (`errtable[]`,
    ///    `MIN_EACCES_RANGE..=MAX_EACCES_RANGE` = `19..=36`, and
    ///    `MIN_EXEC_ERROR..=MAX_EXEC_ERROR` = `188..=202`).
    ///
    /// Numeric constants verified against `windows-sys` (`Win32::Foundation`
    /// and `Win32::Networking::WinSock`).  Compiled unconditionally (not
    /// `#[cfg(windows)]`) so the table is unit-tested on Unix hosts as well as
    /// Windows CI.
    pub const fn from_win32_error(win32_code: u32) -> Option<Self> {
        let errno = match win32_code {
            // ERROR_SUCCESS (0): not an error (file_metadata_errno treats 0 as nil).
            0 => 0,

            // --- Explicit GNU src/w32.c overrides / additions ---
            // ERROR_NOT_READY (21): GNU overrides UCRT's 19..=36 EACCES range to
            // ENOENT in readdir (w32.c:3806) and access_attrs (w32.c:4158)
            // (check_directory_access at w32.c:4326 uses ENODEV).
            21 => libc::ENOENT,
            // ERROR_NOT_SUPPORTED (50): w32.c:6702, 6722 (acl_get_file).
            50 => libc::ENOTSUP,
            // ERROR_DEV_NOT_EXIST (55): w32.c:6051 (utimensat).
            55 => libc::ENOENT,
            // ERROR_INVALID_NAME (123): w32.c:4141, 4318, 4363, 6054, 6708, 6720, 6857.
            123 => libc::ENOENT,
            // ERROR_BUSY (170): w32.c:4097 (logon_network_drive).
            170 => libc::EAGAIN,
            // ERROR_TOO_MANY_LINKS (1142): w32.c:4631 (sys_link).
            1142 => libc::EMLINK,
            // ERROR_NOT_ALL_ASSIGNED (1300): w32.c:6211, 6826 (symlink, acl_set_file).
            1300 => libc::EPERM,
            // ERROR_PRIVILEGE_NOT_HELD (1314): w32.c:4915, 4974, 6210 (sys_rename, symlink).
            1314 => libc::EPERM,
            // ERROR_INVALID_REPARSE_DATA (4392): w32.c:6204 (symlink).
            4392 => libc::ENOENT,

            // --- Microsoft UCRT ucrt/misc/errno.cpp errtable[] (verbatim) ---
            1 => libc::EINVAL,      // ERROR_INVALID_FUNCTION
            2 => libc::ENOENT,      // ERROR_FILE_NOT_FOUND (also w32.c:4155, 6047, 6201)
            3 => libc::ENOENT, // ERROR_PATH_NOT_FOUND (also w32.c:3804, 4156, 4321, 6048, 6202)
            4 => libc::EMFILE, // ERROR_TOO_MANY_OPEN_FILES
            5 => libc::EACCES, // ERROR_ACCESS_DENIED (also w32.c:3800, 6060, 6198, 6269, 6445)
            6 => libc::EBADF,  // ERROR_INVALID_HANDLE
            7 => libc::ENOMEM, // ERROR_ARENA_TRASHED
            8 => libc::ENOMEM, // ERROR_NOT_ENOUGH_MEMORY
            9 => libc::ENOMEM, // ERROR_INVALID_BLOCK
            10 => libc::E2BIG, // ERROR_BAD_ENVIRONMENT
            11 => libc::ENOEXEC, // ERROR_BAD_FORMAT
            12 => libc::EINVAL, // ERROR_INVALID_ACCESS
            13 => libc::EINVAL, // ERROR_INVALID_DATA
            15 => libc::ENOENT, // ERROR_INVALID_DRIVE (also w32.c:3805, 4157, 6049)
            16 => libc::EACCES, // ERROR_CURRENT_DIRECTORY
            17 => libc::EXDEV, // ERROR_NOT_SAME_DEVICE (also w32.c:4634)
            18 => libc::ENOENT, // ERROR_NO_MORE_FILES (also w32.c:4322)
            33 => libc::EACCES, // ERROR_LOCK_VIOLATION
            53 => libc::ENOENT, // ERROR_BAD_NETPATH (also w32.c:3807, 4159, 4323, 6050, 6203)
            65 => libc::EACCES, // ERROR_NETWORK_ACCESS_DENIED (also w32.c:3801)
            67 => libc::ENOENT, // ERROR_BAD_NET_NAME (also w32.c:3808, 4160)
            80 => libc::EEXIST, // ERROR_FILE_EXISTS (also w32.c:6195)
            82 => libc::EACCES, // ERROR_CANNOT_MAKE
            83 => libc::EACCES, // ERROR_FAIL_I24
            87 => libc::EINVAL, // ERROR_INVALID_PARAMETER
            89 => libc::EAGAIN, // ERROR_NO_PROC_SLOTS
            108 => libc::EACCES, // ERROR_DRIVE_LOCKED
            109 => libc::EPIPE, // ERROR_BROKEN_PIPE
            112 => libc::ENOSPC, // ERROR_DISK_FULL (also w32.c:6214)
            114 => libc::EBADF, // ERROR_INVALID_TARGET_HANDLE
            128 => libc::ECHILD, // ERROR_WAIT_NO_CHILDREN
            129 => libc::ECHILD, // ERROR_CHILD_NOT_COMPLETE
            130 => libc::EBADF, // ERROR_DIRECT_ACCESS_HANDLE
            131 => libc::EINVAL, // ERROR_NEGATIVE_SEEK
            132 => libc::EACCES, // ERROR_SEEK_ON_DEVICE
            145 => libc::ENOTEMPTY, // ERROR_DIR_NOT_EMPTY
            158 => libc::EACCES, // ERROR_NOT_LOCKED
            161 => libc::ENOENT, // ERROR_BAD_PATHNAME (also w32.c:4142, 4319, 4364)
            164 => libc::EAGAIN, // ERROR_MAX_THRDS_REACHED
            167 => libc::EACCES, // ERROR_LOCK_FAILED
            183 => libc::EEXIST, // ERROR_ALREADY_EXISTS
            206 => libc::ENOENT, // ERROR_FILENAME_EXCED_RANGE
            215 => libc::EAGAIN, // ERROR_NESTING_NOT_ALLOWED
            1113 => libc::EILSEQ, // ERROR_NO_UNICODE_TRANSLATION
            1816 => libc::ENOMEM, // ERROR_NOT_ENOUGH_QUOTA

            // --- Microsoft UCRT ucrt/misc/errno.cpp contiguous ranges ---
            // MIN_EACCES_RANGE (ERROR_WRITE_PROTECT = 19) ..=
            // MAX_EACCES_RANGE (ERROR_SHARING_BUFFER_EXCEEDED = 36),
            // including ERROR_SHARING_VIOLATION (32; also w32.c:6061).
            // (21 ERROR_NOT_READY is matched above per w32.c:3806, 4158.)
            19..=36 => libc::EACCES,
            // MIN_EXEC_ERROR (ERROR_INVALID_STARTING_CODESEG = 188) ..=
            // MAX_EXEC_ERROR (ERROR_INFLOOP_IN_RELOC_CHAIN = 202).
            188..=202 => libc::ENOEXEC,

            // --- GNU src/w32.c:7937-8004 + nt/inc/sys/socket.h Winsock codes ---
            10004 => libc::EINTR,           // WSAEINTR (w32.c:7942)
            10009 => libc::EBADF,           // WSAEBADF (w32.c:7940)
            10013 => libc::EACCES,          // WSAEACCES (w32.c:7939)
            10014 => libc::EFAULT,          // WSAEFAULT (w32.c:7941)
            10022 => libc::EINVAL,          // WSAEINVAL (w32.c:7943)
            10024 => libc::EMFILE,          // WSAEMFILE (w32.c:7944)
            10035 => libc::EWOULDBLOCK,     // WSAEWOULDBLOCK (w32.c:7947)
            10036 => libc::EINPROGRESS,     // WSAEINPROGRESS (w32.c:7974)
            10037 => libc::EALREADY,        // WSAEALREADY (w32.c:7975)
            10038 => libc::ENOTSOCK,        // WSAENOTSOCK (w32.c:7976)
            10039 => libc::EDESTADDRREQ,    // WSAEDESTADDRREQ (w32.c:7977)
            10040 => libc::EMSGSIZE,        // WSAEMSGSIZE (w32.c:7978)
            10041 => libc::EPROTOTYPE,      // WSAEPROTOTYPE (w32.c:7979)
            10042 => libc::ENOPROTOOPT,     // WSAENOPROTOOPT (w32.c:7980)
            10043 => libc::EPROTONOSUPPORT, // WSAEPROTONOSUPPORT (w32.c:7981)
            10045 => libc::EOPNOTSUPP,      // WSAEOPNOTSUPP (w32.c:7983)
            10047 => libc::EAFNOSUPPORT,    // WSAEAFNOSUPPORT (w32.c:7985)
            10048 => libc::EADDRINUSE,      // WSAEADDRINUSE (w32.c:7986)
            10049 => libc::EADDRNOTAVAIL,   // WSAEADDRNOTAVAIL (w32.c:7987)
            10050 => libc::ENETDOWN,        // WSAENETDOWN (w32.c:7988)
            10051 => libc::ENETUNREACH,     // WSAENETUNREACH (w32.c:7989)
            10052 => libc::ENETRESET,       // WSAENETRESET (w32.c:7990)
            10053 => libc::ECONNABORTED,    // WSAECONNABORTED (w32.c:7991)
            10054 => libc::ECONNRESET,      // WSAECONNRESET (w32.c:7992)
            10055 => libc::ENOBUFS,         // WSAENOBUFS (w32.c:7993)
            10056 => libc::EISCONN,         // WSAEISCONN (w32.c:7994)
            10057 => libc::ENOTCONN,        // WSAENOTCONN (w32.c:7948)
            10060 => libc::ETIMEDOUT,       // WSAETIMEDOUT (w32.c:7998)
            10061 => libc::ECONNREFUSED,    // WSAECONNREFUSED (w32.c:7999)
            10062 => libc::ELOOP,           // WSAELOOP (w32.c:8000)
            10063 => libc::ENAMETOOLONG,    // WSAENAMETOOLONG (w32.c:7945)
            10065 => libc::EHOSTUNREACH,    // WSAEHOSTUNREACH (w32.c:8003)
            10066 => libc::ENOTEMPTY,       // WSAENOTEMPTY (w32.c:7946)

            _ => return None,
        };
        Some(Self(errno))
    }

    /// Best-effort POSIX `errno` for a `std::io::ErrorKind` when no mapped OS
    /// error code is available.
    pub const fn from_io_error_kind(kind: std::io::ErrorKind) -> Self {
        use std::io::ErrorKind;
        let errno = match kind {
            ErrorKind::NotFound => libc::ENOENT,
            ErrorKind::PermissionDenied => libc::EACCES,
            ErrorKind::ConnectionRefused => libc::ECONNREFUSED,
            ErrorKind::ConnectionReset => libc::ECONNRESET,
            ErrorKind::HostUnreachable => libc::EHOSTUNREACH,
            ErrorKind::NetworkUnreachable => libc::ENETUNREACH,
            ErrorKind::ConnectionAborted => libc::ECONNABORTED,
            ErrorKind::NotConnected => libc::ENOTCONN,
            ErrorKind::AddrInUse => libc::EADDRINUSE,
            ErrorKind::AddrNotAvailable => libc::EADDRNOTAVAIL,
            ErrorKind::NetworkDown => libc::ENETDOWN,
            ErrorKind::BrokenPipe => libc::EPIPE,
            ErrorKind::AlreadyExists => libc::EEXIST,
            ErrorKind::WouldBlock => libc::EAGAIN,
            ErrorKind::NotADirectory => libc::ENOTDIR,
            ErrorKind::IsADirectory => libc::EISDIR,
            ErrorKind::DirectoryNotEmpty => libc::ENOTEMPTY,
            ErrorKind::ReadOnlyFilesystem => libc::EROFS,
            ErrorKind::InvalidInput => libc::EINVAL,
            ErrorKind::TimedOut => libc::ETIMEDOUT,
            ErrorKind::StorageFull => libc::ENOSPC,
            ErrorKind::NotSeekable => libc::ESPIPE,
            ErrorKind::FileTooLarge => libc::EFBIG,
            ErrorKind::ResourceBusy => libc::EBUSY,
            ErrorKind::ExecutableFileBusy => libc::ETXTBSY,
            ErrorKind::Deadlock => libc::EDEADLK,
            ErrorKind::CrossesDevices => libc::EXDEV,
            ErrorKind::TooManyLinks => libc::EMLINK,
            ErrorKind::ArgumentListTooLong => libc::E2BIG,
            ErrorKind::Interrupted => libc::EINTR,
            ErrorKind::Unsupported => libc::ENOSYS,
            ErrorKind::OutOfMemory => libc::ENOMEM,
            _ => libc::EIO,
        };
        Self(errno)
    }

    pub const fn get(self) -> libc::c_int {
        self.0
    }

    /// GNU `get_file_errno_data` (`src/fileio.c:265-290`): `ENOENT` ->
    /// `file-missing`, `EEXIST` -> `file-already-exists`, `EACCES` ->
    /// `permission-denied`, every other errno -> `file-error`. The final arm
    /// is the open OS errno domain, not a wildcard over a Neomacs enum.
    pub const fn condition(self) -> FileErrnoCondition {
        match self.0 {
            libc::ENOENT => FileErrnoCondition::FileMissing,
            libc::EEXIST => FileErrnoCondition::FileAlreadyExists,
            libc::EACCES => FileErrnoCondition::PermissionDenied,
            _ => FileErrnoCondition::FileError,
        }
    }

    /// The bare `strerror` text, exactly GNU's `emacs_strerror`.
    pub fn message(self) -> String {
        emacs_strerror(self.0)
    }
}

impl std::fmt::Display for Errno {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&emacs_strerror(self.0))
    }
}

/// The bare `strerror` text for `errno`, matching GNU's `emacs_strerror`
/// (`src/emacs.c:3254`; e.g. `ENOENT` -> "No such file or directory").
///
/// Rust's `io::Error::to_string()` appends "(os error N)", which GNU never
/// emits, so go through libc directly.
///
/// On Unix we use XSI `libc::strerror_r` (which `libc` binds to
/// `__xpg_strerror_r` on glibc) so concurrent threads never race on a shared
/// static buffer.  On Windows, UCRT's `strerror` uses per-thread storage.
#[cfg(unix)]
pub fn emacs_strerror(errno: libc::c_int) -> String {
    let mut buf_len = 256usize;
    loop {
        let mut buf = vec![0u8; buf_len];
        // SAFETY: `buf` is valid writable memory of `buf_len` bytes, and
        // `libc::strerror_r` has the XSI `-> c_int` signature on all Unix
        // targets supported by `libc`.
        let rc = unsafe { libc::strerror_r(errno, buf.as_mut_ptr().cast(), buf_len) };
        if rc == 0 {
            let cstr = CStr::from_bytes_until_nul(&buf).unwrap_or(c"");
            return cstr.to_string_lossy().into_owned();
        }
        let err = if rc == -1 {
            std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
        } else {
            rc
        };
        if err == libc::ERANGE && buf_len < 65536 {
            buf_len *= 2;
            continue;
        }
        // On glibc and macOS, `strerror_r` still writes `"Unknown error N"` /
        // `"Unknown error: N"` into `buf` when returning `EINVAL`.
        if let Ok(cstr) = CStr::from_bytes_until_nul(&buf)
            && !cstr.to_bytes().is_empty()
        {
            return cstr.to_string_lossy().into_owned();
        }
        return format!("Unknown error {errno}");
    }
}

#[cfg(not(unix))]
pub fn emacs_strerror(errno: libc::c_int) -> String {
    // SAFETY: Windows UCRT `strerror` returns a pointer to a thread-local C
    // string valid until the next `strerror` call on this thread; the `CStr`
    // borrow and the owned copy both finish before returning.
    unsafe {
        let ptr = libc::strerror(errno);
        if ptr.is_null() {
            String::new()
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    }
}
