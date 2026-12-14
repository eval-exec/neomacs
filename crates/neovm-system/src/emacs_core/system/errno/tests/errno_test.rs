use super::*;

/// The invariant the whole module exists for: the text GNU's boundary
/// emits, and specifically NOT Rust's rendering of the same failure.
#[test]
fn strerror_text_is_gnus_without_rusts_os_error_suffix() {
    let text = emacs_strerror(libc::ENOENT);
    assert_eq!(text, "No such file or directory");
    assert!(
        !text.contains("os error"),
        "must not carry Rust's \"(os error N)\" suffix: {text}"
    );
}

/// The regression shape: a Rust `io::Error` rendered through `Errno` must
/// agree with `strerror`, while rendering it directly does not.
#[test]
fn errno_from_io_matches_strerror_where_rust_display_does_not() {
    let io = std::io::Error::from_raw_os_error(libc::ENOENT);
    assert_ne!(
        io.to_string(),
        emacs_strerror(libc::ENOENT),
        "precondition: Rust's Display must differ, or this test proves nothing"
    );
    assert_eq!(Errno::from_io(&io).message(), emacs_strerror(libc::ENOENT));
    assert_eq!(
        Errno::new(libc::ENOENT).to_string(),
        "No such file or directory"
    );
}

/// Regression for GitHub #915: Win32 error codes live in a different number
/// space from POSIX `errno`.  `ERROR_PATH_NOT_FOUND` is 3, which read directly
/// as an errno is `ESRCH` ("No such process") instead of `ENOENT`.
///
/// Every row carries its primary provenance: either GNU Emacs 31.1
/// (`a360712c9d`) `src/w32.c` or Microsoft UCRT `ucrt/misc/errno.cpp`
/// (`errtable[]` + `MIN_EACCES_RANGE..=MAX_EACCES_RANGE` +
/// `MIN_EXEC_ERROR..=MAX_EXEC_ERROR`).
#[test]
fn win32_error_codes_map_to_posix_errnos_not_raw_numbers() {
    // Specifically prove #915: ERROR_PATH_NOT_FOUND (3) must NOT be ESRCH.
    assert_ne!(Errno::from_win32_error(3), Some(Errno::new(libc::ESRCH)));
    assert_eq!(
        Errno::from_win32_error(3).map(Errno::message).as_deref(),
        Some("No such file or directory")
    );

    let table: &[(u32, libc::c_int, &str, &str)] = &[
        // (win32_code, expected_errno, win32_name, provenance)
        (0, 0, "ERROR_SUCCESS", "fileio.c:327"),
        (1, libc::EINVAL, "ERROR_INVALID_FUNCTION", "UCRT"),
        (2, libc::ENOENT, "ERROR_FILE_NOT_FOUND", "UCRT; w32.c:4155"),
        (
            3,
            libc::ENOENT,
            "ERROR_PATH_NOT_FOUND",
            "UCRT; w32.c:3804,4156",
        ),
        (4, libc::EMFILE, "ERROR_TOO_MANY_OPEN_FILES", "UCRT"),
        (5, libc::EACCES, "ERROR_ACCESS_DENIED", "UCRT; w32.c:3800"),
        (6, libc::EBADF, "ERROR_INVALID_HANDLE", "UCRT"),
        (7, libc::ENOMEM, "ERROR_ARENA_TRASHED", "UCRT"),
        (8, libc::ENOMEM, "ERROR_NOT_ENOUGH_MEMORY", "UCRT"),
        (9, libc::ENOMEM, "ERROR_INVALID_BLOCK", "UCRT"),
        (10, libc::E2BIG, "ERROR_BAD_ENVIRONMENT", "UCRT"),
        (11, libc::ENOEXEC, "ERROR_BAD_FORMAT", "UCRT"),
        (12, libc::EINVAL, "ERROR_INVALID_ACCESS", "UCRT"),
        (13, libc::EINVAL, "ERROR_INVALID_DATA", "UCRT"),
        (
            15,
            libc::ENOENT,
            "ERROR_INVALID_DRIVE",
            "UCRT; w32.c:3805,4157",
        ),
        (16, libc::EACCES, "ERROR_CURRENT_DIRECTORY", "UCRT"),
        (17, libc::EXDEV, "ERROR_NOT_SAME_DEVICE", "UCRT; w32.c:4634"),
        (18, libc::ENOENT, "ERROR_NO_MORE_FILES", "UCRT; w32.c:4322"),
        (19, libc::EACCES, "ERROR_WRITE_PROTECT", "UCRT 19..=36"),
        (20, libc::EACCES, "ERROR_BAD_UNIT", "UCRT 19..=36"),
        (21, libc::ENOENT, "ERROR_NOT_READY", "w32.c:3806,4158"),
        (
            32,
            libc::EACCES,
            "ERROR_SHARING_VIOLATION",
            "UCRT 19..=36; w32.c:6061",
        ),
        (33, libc::EACCES, "ERROR_LOCK_VIOLATION", "UCRT"),
        (
            36,
            libc::EACCES,
            "ERROR_SHARING_BUFFER_EXCEEDED",
            "UCRT 19..=36",
        ),
        (50, libc::ENOTSUP, "ERROR_NOT_SUPPORTED", "w32.c:6702,6722"),
        (
            53,
            libc::ENOENT,
            "ERROR_BAD_NETPATH",
            "UCRT; w32.c:3807,4159",
        ),
        (55, libc::ENOENT, "ERROR_DEV_NOT_EXIST", "w32.c:6051"),
        (
            65,
            libc::EACCES,
            "ERROR_NETWORK_ACCESS_DENIED",
            "UCRT; w32.c:3801",
        ),
        (
            67,
            libc::ENOENT,
            "ERROR_BAD_NET_NAME",
            "UCRT; w32.c:3808,4160",
        ),
        (80, libc::EEXIST, "ERROR_FILE_EXISTS", "UCRT; w32.c:6195"),
        (82, libc::EACCES, "ERROR_CANNOT_MAKE", "UCRT"),
        (83, libc::EACCES, "ERROR_FAIL_I24", "UCRT"),
        (87, libc::EINVAL, "ERROR_INVALID_PARAMETER", "UCRT"),
        (89, libc::EAGAIN, "ERROR_NO_PROC_SLOTS", "UCRT"),
        (108, libc::EACCES, "ERROR_DRIVE_LOCKED", "UCRT"),
        (109, libc::EPIPE, "ERROR_BROKEN_PIPE", "UCRT"),
        (112, libc::ENOSPC, "ERROR_DISK_FULL", "UCRT; w32.c:6214"),
        (114, libc::EBADF, "ERROR_INVALID_TARGET_HANDLE", "UCRT"),
        (
            123,
            libc::ENOENT,
            "ERROR_INVALID_NAME",
            "w32.c:4141,4318,6054",
        ),
        (128, libc::ECHILD, "ERROR_WAIT_NO_CHILDREN", "UCRT"),
        (129, libc::ECHILD, "ERROR_CHILD_NOT_COMPLETE", "UCRT"),
        (130, libc::EBADF, "ERROR_DIRECT_ACCESS_HANDLE", "UCRT"),
        (131, libc::EINVAL, "ERROR_NEGATIVE_SEEK", "UCRT"),
        (132, libc::EACCES, "ERROR_SEEK_ON_DEVICE", "UCRT"),
        (145, libc::ENOTEMPTY, "ERROR_DIR_NOT_EMPTY", "UCRT"),
        (158, libc::EACCES, "ERROR_NOT_LOCKED", "UCRT"),
        (
            161,
            libc::ENOENT,
            "ERROR_BAD_PATHNAME",
            "UCRT; w32.c:4142,4319",
        ),
        (164, libc::EAGAIN, "ERROR_MAX_THRDS_REACHED", "UCRT"),
        (167, libc::EACCES, "ERROR_LOCK_FAILED", "UCRT"),
        (170, libc::EAGAIN, "ERROR_BUSY", "w32.c:4097"),
        (183, libc::EEXIST, "ERROR_ALREADY_EXISTS", "UCRT"),
        (
            188,
            libc::ENOEXEC,
            "ERROR_INVALID_STARTING_CODESEG",
            "UCRT 188..=202",
        ),
        (
            202,
            libc::ENOEXEC,
            "ERROR_INFLOOP_IN_RELOC_CHAIN",
            "UCRT 188..=202",
        ),
        (206, libc::ENOENT, "ERROR_FILENAME_EXCED_RANGE", "UCRT"),
        (215, libc::EAGAIN, "ERROR_NESTING_NOT_ALLOWED", "UCRT"),
        (1113, libc::EILSEQ, "ERROR_NO_UNICODE_TRANSLATION", "UCRT"),
        (1142, libc::EMLINK, "ERROR_TOO_MANY_LINKS", "w32.c:4631"),
        (
            1300,
            libc::EPERM,
            "ERROR_NOT_ALL_ASSIGNED",
            "w32.c:6211,6826",
        ),
        (
            1314,
            libc::EPERM,
            "ERROR_PRIVILEGE_NOT_HELD",
            "w32.c:4915,6210",
        ),
        (1816, libc::ENOMEM, "ERROR_NOT_ENOUGH_QUOTA", "UCRT"),
        (
            4392,
            libc::ENOENT,
            "ERROR_INVALID_REPARSE_DATA",
            "w32.c:6204",
        ),
        (10004, libc::EINTR, "WSAEINTR", "w32.c:7942"),
        (10009, libc::EBADF, "WSAEBADF", "w32.c:7940"),
        (10013, libc::EACCES, "WSAEACCES", "w32.c:7939"),
        (10014, libc::EFAULT, "WSAEFAULT", "w32.c:7941"),
        (10022, libc::EINVAL, "WSAEINVAL", "w32.c:7943"),
        (10024, libc::EMFILE, "WSAEMFILE", "w32.c:7944"),
        (10035, libc::EWOULDBLOCK, "WSAEWOULDBLOCK", "w32.c:7947"),
        (10048, libc::EADDRINUSE, "WSAEADDRINUSE", "w32.c:7986"),
        (10054, libc::ECONNRESET, "WSAECONNRESET", "w32.c:7992"),
        (10057, libc::ENOTCONN, "WSAENOTCONN", "w32.c:7948"),
        (10060, libc::ETIMEDOUT, "WSAETIMEDOUT", "w32.c:7998"),
        (10061, libc::ECONNREFUSED, "WSAECONNREFUSED", "w32.c:7999"),
        (10063, libc::ENAMETOOLONG, "WSAENAMETOOLONG", "w32.c:7945"),
        (10066, libc::ENOTEMPTY, "WSAENOTEMPTY", "w32.c:7946"),
    ];
    for &(win32_code, expected, name, source) in table {
        assert_eq!(
            Errno::from_win32_error(win32_code),
            Some(Errno::new(expected)),
            "{name} ({win32_code}, source: {source}) must map to expected POSIX errno"
        );
    }

    // Verify full UCRT contiguous ranges (19..=36 except w32.c's 21, and 188..=202).
    for code in 19..=36 {
        let expected = if code == 21 {
            libc::ENOENT
        } else {
            libc::EACCES
        };
        assert_eq!(
            Errno::from_win32_error(code),
            Some(Errno::new(expected)),
            "UCRT 19..=36 range code {code}"
        );
    }
    for code in 188..=202 {
        assert_eq!(
            Errno::from_win32_error(code),
            Some(Errno::new(libc::ENOEXEC)),
            "UCRT 188..=202 range code {code}"
        );
    }

    // Unmapped codes must return None rather than leaking raw Win32 numbers.
    assert_eq!(Errno::from_win32_error(0xFFFF_FFFF), None);
}

#[test]
fn errno_from_io_classifies_error_kinds_without_raw_os_error() {
    use std::io::{Error, ErrorKind};

    assert_eq!(
        Errno::from_io(&Error::new(ErrorKind::NotFound, "missing")),
        Errno::new(libc::ENOENT)
    );
    assert_eq!(
        Errno::from_io(&Error::new(ErrorKind::PermissionDenied, "denied")),
        Errno::new(libc::EACCES)
    );
    assert_eq!(
        Errno::from_io(&Error::new(ErrorKind::AlreadyExists, "exists")),
        Errno::new(libc::EEXIST)
    );
    assert_eq!(
        Errno::from_io(&Error::new(ErrorKind::InvalidInput, "invalid")),
        Errno::new(libc::EINVAL)
    );
    assert_eq!(
        Errno::from_io(&Error::new(ErrorKind::NotADirectory, "not a dir")),
        Errno::new(libc::ENOTDIR)
    );
    assert_eq!(
        Errno::from_io(&Error::other("opaque")),
        Errno::new(libc::EIO)
    );
}

/// GNU `get_file_errno_data` (`src/fileio.c:265-290`): the condition is
/// chosen from the errno alone, exactly once.
#[test]
fn errno_condition_follows_gnu_report_file_errno() {
    assert_eq!(
        Errno::new(libc::ENOENT).condition(),
        FileErrnoCondition::FileMissing
    );
    assert_eq!(
        Errno::new(libc::EEXIST).condition(),
        FileErrnoCondition::FileAlreadyExists
    );
    assert_eq!(
        Errno::new(libc::EACCES).condition(),
        FileErrnoCondition::PermissionDenied
    );
    for errno in [libc::ENOEXEC, libc::EIO, libc::ENOTDIR, libc::EINVAL] {
        assert_eq!(
            Errno::new(errno).condition(),
            FileErrnoCondition::FileError,
            "errno {errno}"
        );
    }
    assert_eq!(FileErrnoCondition::FileMissing.symbol(), "file-missing");
    assert_eq!(
        FileErrnoCondition::FileAlreadyExists.symbol(),
        "file-already-exists"
    );
    assert_eq!(
        FileErrnoCondition::PermissionDenied.symbol(),
        "permission-denied"
    );
    assert_eq!(FileErrnoCondition::FileError.symbol(), "file-error");
}
