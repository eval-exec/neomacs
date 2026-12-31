//! File locking primitives.
//!
//! GNU Emacs owns these in `filelock.c`, and `buffer.c` drives them from
//! `restore-buffer-modified-p` when a file-visiting buffer changes between
//! modified and unmodified states.

use neovm_value::args::LispArgsExt;
use neovm_value::error::{expect_args, expect_args_range};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::fileio::{EncodedOsPath, NativeFileRoots, find_file_name_handler_lisp_for_eval};
use neovm_value::error::{EvalResult, Flow, FlowKind, FlowResultExt, signal};
use neovm_value::foreign_bytes::ForeignBytes;
use neovm_value::system_vocab::errno::Errno;
use neovm_value::value::{Value, ValueKind};

/// GNU reports a lock failure with `report_file_errno` (filelock.c:648, 776),
/// so the DATA must be exactly what `get_file_errno_data` (fileio.c) builds:
/// `(ACTION STRERROR FILENAME)`, with the errno choosing the condition symbol
/// and STRERROR being the bare libc text.  Reuse that port rather than
/// re-deriving the shape here — an ad-hoc triple got the order wrong and
/// leaked Rust's "(os error N)" suffix.
fn file_lock_error(context: &str, filename: Value, errno: Errno) -> Flow {
    super::fileio::get_file_errno_data_from_errno(errno, context, vec![filename])
}

/// GNU's `MAX_LFINFO`: the longest contents of a lock file.
const MAX_LOCK_INFO: usize = 8 * 1024;

/// The C string in a Lisp string, `SSDATA (string)`, or "" for another object.
fn c_string_of(value: Value) -> Vec<u8> {
    let Some(string) = value.as_lisp_string() else {
        return Vec::new();
    };
    let bytes = string.as_bytes();
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    bytes[..end].to_vec()
}

/// GNU `lock_file_1` takes the user from `Fuser_login_name (Qnil)` — the
/// Lisp value, not the OS environment — substituting "" for a non-string.
fn lock_user_name(eval: &neovm_eval::emacs_core::eval::Context) -> ForeignBytes {
    c_string_of(eval.visible_variable_value_or_nil("user-login-name")).into()
}

/// GNU `lock_file_1` and `current_lock_owner` take the host from
/// `Fsystem_name ()` — the Lisp variable, which a sandbox or
/// --no-build-details can rebind — mapping '@' to '-' and substituting ""
/// for a non-string.  Reading the OS hostname here instead makes a
/// same-(system-name) lock look like a foreign host whose staleness can
/// never be verified.
fn lock_host_name(eval: &neovm_eval::emacs_core::eval::Context) -> ForeignBytes {
    let mut name = c_string_of(eval.visible_variable_value_or_nil("system-name"));
    for byte in &mut name {
        if *byte == b'@' {
            *byte = b'-';
        }
    }
    name.into()
}

/// What this Emacs writes into a lock file: `USER@HOST.PID:BOOT`.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn current_lock_info(user: &ForeignBytes, host: &ForeignBytes) -> ForeignBytes {
    let pid = std::process::id();
    let suffix = match system_boot_time_sec() {
        0 => format!(".{pid}"),
        boot_time => format!(".{pid}:{boot_time}"),
    };
    ForeignBytes::from([user.as_bytes(), b"@", host.as_bytes(), suffix.as_bytes()].concat())
}

/// The owner a lock file names.  The user and the host are the bytes another
/// Emacs wrote there, in whatever coding system it ran.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
struct LockInfo {
    user: ForeignBytes,
    host: ForeignBytes,
    /// The process ID as written, which is what the user is shown.
    pid_text: ForeignBytes,
    /// `None` for a number that no process can have.
    pid: Option<u32>,
    boot_time: i64,
}

/// C's `strtoimax`, for text that GNU's `integer_prefixed` accepts: the number
/// at the start of TEXT, or `None` when it is out of range, and what follows.
fn leading_integer(text: &[u8]) -> Option<(Option<i64>, &[u8])> {
    let sign = usize::from(text.first() == Some(&b'-'));
    let digits = text[sign..]
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digits == 0 {
        return None;
    }
    let (number, rest) = text.split_at(sign + digits);
    let number = std::str::from_utf8(number).ok()?.parse().ok();
    Some((number, rest))
}

/// Parse `USER@HOST.PID:BOOT` as GNU `current_lock_owner` does.  The user ends
/// at the last `@` and the host at the last `.` after it, and nothing may
/// follow the last number.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn parse_lock_info(contents: &[u8]) -> Option<LockInfo> {
    // The Linux CIFS client can turn `:` into U+F022 in a symbolic link
    // (GNU bug#24656).
    const CIFS_COLON: &[u8] = "\u{f022}".as_bytes();

    let at = contents.iter().rposition(|byte| *byte == b'@')?;
    let (user, rest) = (&contents[..at], &contents[at + 1..]);
    let dot = rest.iter().rposition(|byte| *byte == b'.')?;
    let (host, numbers) = (&rest[..dot], &rest[dot + 1..]);
    let (pid, after_pid) = leading_integer(numbers)?;
    let boot_time = if after_pid.is_empty() {
        0
    } else {
        let boot = after_pid
            .strip_prefix(b":")
            .or_else(|| after_pid.strip_prefix(CIFS_COLON))?;
        match leading_integer(boot)? {
            (boot_time, []) => boot_time.unwrap_or(i64::MAX),
            _ => return None,
        }
    };
    Some(LockInfo {
        user: user.to_vec().into(),
        host: host.to_vec().into(),
        pid_text: numbers[..numbers.len() - after_pid.len()].to_vec().into(),
        pid: pid.and_then(|pid| u32::try_from(pid).ok()),
        boot_time,
    })
}

impl LockInfo {
    /// GNU `lock_file` rewrites ".PID" into " (pid PID)" and drops the boot
    /// time before handing the clasher to `ask-user-about-lock`.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn opponent(&self) -> ForeignBytes {
        ForeignBytes::from(
            [
                self.user.as_bytes(),
                b"@",
                self.host.as_bytes(),
                b" (pid ",
                self.pid_text.as_bytes(),
                b")",
            ]
            .concat(),
        )
    }
}

/// Read surfaces for the moved filelock oracle (peer #1005 field
/// remediation): every field is private in every arm.
#[cfg(any(test, feature = "test-support"))]
impl LockInfo {
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    fn user_for_test(&self) -> &ForeignBytes {
        &self.user
    }

    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    fn host_for_test(&self) -> &ForeignBytes {
        &self.host
    }

    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    fn pid_for_test(&self) -> Option<u32> {
        self.pid
    }

    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    fn boot_time_for_test(&self) -> i64 {
        self.boot_time
    }
}

/// GNU's literal answer enum from filelock.c: 0 (free) / I_OWN_IT /
/// ANOTHER_OWNS_IT, with errno values carried separately as [`Errno`].
#[cfg_attr(feature = "test-support", visibility::make(pub))]
enum LockOwner {
    None,
    Current,
    Other(LockInfo),
}

/// GNU's `make-lock-file-name` (files.el) prepends ".#" to the non-directory
/// part of FILENAME.  Compute it byte-faithfully on the encoded path so raw
/// unibyte file names survive intact.
fn fallback_make_lock_file_name(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?;
    let mut lock_name = std::ffi::OsString::from(".#");
    lock_name.push(name);
    let mut out = PathBuf::new();
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        out.push(parent);
    }
    out.push(lock_name);
    Some(out)
}

/// GNU `make_lock_file_name` (filelock.c:535-560) is the ONLY place in the
/// lock path that expands FN: `fn = Fexpand_file_name (fn, Qnil)` at :543.
/// Everything else — Fget_truename_buffer, Fverify_visited_file_modtime,
/// Ffile_exists_p, the supersession calln, and the file name reported by
/// report_file_errno — sees the caller's string verbatim.  That matters
/// because `buffer-file-truename` is stored abbreviated ("~/..."), so
/// expanding before the truename lookup makes it miss its own buffer.
fn make_lock_file_name(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    filename: Value,
) -> Result<Option<NativeLockFileName>, Flow> {
    // Call the canonical primitive directly: Fexpand_file_name is not a call
    // through the replaceable Lisp function cell.  Its returned object is the
    // actual argument to make-lock-file-name, including properties and aliases.
    let expanded = super::fileio::builtin_expand_file_name(eval, &[filename])?;
    eval.push_specpdl_root(expanded);
    let make_lock_sym = neovm_value::intern::intern("make-lock-file-name");
    if !eval.should_invoke_preloaded_lisp(make_lock_sym) {
        // Preserve the existing bootstrap fallback before files.el is loaded.
        let string = eval.expect_lisp_string(expanded)?;
        return Ok(
            fallback_make_lock_file_name(&EncodedOsPath::from_gnu_raw_ssdata(string))
                .map(NativeLockFileName::Bootstrap),
        );
    }
    let lock_file_name = eval.apply(Value::from_sym_id(make_lock_sym), vec![expanded])?;
    if lock_file_name.is_nil() {
        return Ok(None);
    }
    eval.push_specpdl_root(lock_file_name);
    let encoded = neovm_text::encoding::encode_file_name_in_context(eval, lock_file_name)?;
    eval.push_specpdl_root(encoded);
    Ok(Some(NativeLockFileName::Encoded(encoded)))
}

/// Keep ENCODE_FILE's actual result alive across later supersession and lock
/// callbacks.  Only native filesystem consumption takes a byte snapshot.
enum NativeLockFileName {
    Encoded(Value),
    Bootstrap(PathBuf),
}

impl NativeLockFileName {
    fn path(&self) -> PathBuf {
        match self {
            Self::Encoded(value) => {
                let string = value
                    .as_lisp_string()
                    .expect("ENCODE_FILE returned a rooted string");
                // ENCODE_FILE rejected NUL before later Lisp callbacks. A
                // retained NOCOPY alias may since have changed; GNU consumes
                // SSDATA here, without revalidating (filelock.c:297,396,504).
                // Preserve the actual Value and truncate only the OS bytes.
                let bytes = match string.as_bytes().iter().position(|byte| *byte == 0) {
                    Some(end) => &string.as_bytes()[..end],
                    None => string.as_bytes(),
                };
                EncodedOsPath::from_encoded_bytes(bytes).into_path_buf()
            }
            Self::Bootstrap(path) => path.clone(),
        }
    }
}

/// GNU `read_lock_data`: the target of the symbolic link, or the contents of
/// a regular file, as far as one byte more than a lock file may have.
#[expect(
    clippy::disallowed_methods,
    reason = "read-only open: the options carry O_NOFOLLOW, and nothing is written"
)]
fn read_lock_contents(lock_path: &Path) -> Result<ForeignBytes, Errno> {
    match fs::read_link(lock_path) {
        Ok(target) => return Ok(ForeignBytes::from_os_str(target.as_os_str())),
        Err(error) => {
            // Windows has no one error for "not a link".
            let errno = Errno::from_io(&error);
            if cfg!(unix) && errno.get() != libc::EINVAL {
                return Err(errno);
            }
        }
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
    let mut contents = Vec::new();
    options
        .open(lock_path)
        .and_then(|file| {
            io::Read::read_to_end(
                &mut io::Read::take(file, MAX_LOCK_INFO as u64 + 1),
                &mut contents,
            )
        })
        .map_err(|error| Errno::from_io(&error))?;
    Ok(contents.into())
}

/// Remove a lock file, which someone else may have done first.
fn remove_lock_file(lock_path: &Path) -> Result<(), Errno> {
    match fs::remove_file(lock_path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Errno::from_io(&error)),
    }
}

/// HOST is the Lisp `(system-name)` with '@' mapped to '-', exactly as
/// lock files are written; staleness is decidable only for locks on it.
///
/// GNU answers EINVAL for contents that do not parse.  `lock_file`
/// deliberately ignores that errno (no prompt), while file-locked-p and
/// unlock-file report it as a file-error.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn current_lock_owner(lock_path: &Path, host: &ForeignBytes) -> Result<LockOwner, Errno> {
    let contents = match read_lock_contents(lock_path) {
        Ok(contents) => contents,
        Err(errno) if matches!(errno.get(), libc::ENOENT | libc::ENOTDIR) => {
            return Ok(LockOwner::None);
        }
        Err(errno) => return Err(errno),
    };
    let contents = contents.as_bytes();
    if contents.is_empty() {
        // GNU zaps an empty lock file (a buggy-filesystem leftover,
        // <https://bugs.gnu.org/72641>) and reports the file free.
        return remove_lock_file(lock_path).map(|()| LockOwner::None);
    }
    if contents.len() > MAX_LOCK_INFO {
        return Err(Errno::new(libc::ENAMETOOLONG));
    }
    let info = parse_lock_info(contents).ok_or(Errno::new(libc::EINVAL))?;

    // GNU filelock.c current_lock_owner: staleness is decidable only for
    // locks on THIS host. Same host + our pid = ours (GNU compares host and
    // pid, not the user). Same host + a LIVE pid whose boot time matches (or
    // is absent) = another live Emacs. Anything else — dead pid, impossible
    // pid, or a boot time from a previous boot — is a stale lock left by a
    // crashed or killed session: zap the lockfile and report the file free,
    // NEVER prompt (an interactive session would otherwise hang every user
    // who reopens a file their crashed session had locked).
    if info.host != *host {
        return Ok(LockOwner::Other(info));
    }
    if info.pid == Some(std::process::id()) {
        return Ok(LockOwner::Current);
    }
    let boot_matches = info.boot_time == 0 || info.boot_time.abs_diff(system_boot_time_sec()) <= 1;
    if info.pid.is_some_and(process_is_alive) && boot_matches {
        return Ok(LockOwner::Other(info));
    }
    remove_lock_file(lock_path).map(|()| LockOwner::None)
}

#[cfg(unix)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn process_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    (unsafe { libc::kill(pid, 0) } == 0)
        || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(windows)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn process_is_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, GetLastError,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_INFORMATION};

    if pid == 0 {
        return false;
    }
    // GNU's sys_kill reports EPERM for these reserved system PIDs, which
    // current_lock_owner interprets as proof that the process exists.
    if pid <= 4 {
        return true;
    }

    let process = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, 0, pid) };
    if !process.is_null() {
        unsafe {
            CloseHandle(process);
        }
        return true;
    }

    match unsafe { GetLastError() } {
        ERROR_INVALID_PARAMETER => false,
        ERROR_ACCESS_DENIED => true,
        // GNU's sys_kill falls through to success for other OpenProcess
        // failures, conservatively retaining a lock it cannot prove stale.
        _ => true,
    }
}

#[cfg(not(any(unix, windows)))]
fn process_is_alive(_pid: u32) -> bool {
    false
}

/// Seconds since the epoch at which this system booted, or 0 when unknown.
/// GNU appends this value to new lock files and uses it to reject a live PID
/// recycled after a reboot.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn system_boot_time_sec() -> i64 {
    static BOOT: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *BOOT.get_or_init(query_system_boot_time_sec)
}

#[cfg(windows)]
fn query_system_boot_time_sec() -> i64 {
    // GNU gnulib checks this boot-touched file before falling back to
    // current time minus GetTickCount64 uptime.
    std::fs::metadata(r"C:\pagefile.sys")
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|duration| i64::try_from(duration.as_secs()).ok())
        .or_else(|| i64::try_from(sysinfo::System::boot_time()).ok())
        .unwrap_or(0)
}

/// The utmp BOOT_TIME record, GNU gnulib's primary boot-time source
/// (lib/boot-time.c get_boot_time_uncached).  systemd stamps this record
/// seconds LATER than the kernel's /proc/stat btime, and GNU's staleness
/// check in current_lock_owner tolerates only one second of skew: reading
/// boot time from any other source makes us zap live GNU locks as stale.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn boot_time_from_utmp_sec() -> Option<i64> {
    // getutxent is not thread-safe; this runs once under the OnceLock in
    // system_boot_time_sec, and nothing else in the process reads utmp.
    unsafe {
        libc::setutxent();
        let mut found = None;
        loop {
            let entry = libc::getutxent();
            if entry.is_null() {
                break;
            }
            if (*entry).ut_type == libc::BOOT_TIME {
                found = Some((*entry).ut_tv.tv_sec as i64);
            }
        }
        libc::endutxent();
        found
    }
}

#[cfg(not(windows))]
fn query_system_boot_time_sec() -> i64 {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Some(utmp_boot) = boot_time_from_utmp_sec() {
        return utmp_boot;
    }
    i64::try_from(sysinfo::System::boot_time()).unwrap_or(0)
}

fn create_lock_file(lock_path: &Path, contents: &ForeignBytes, force: bool) -> Result<(), Errno> {
    if contents.as_bytes().len() > MAX_LOCK_INFO {
        return Err(Errno::new(libc::ENAMETOOLONG));
    }
    if force {
        remove_lock_file(lock_path)?;
    }

    #[cfg(unix)]
    {
        #[expect(
            clippy::disallowed_methods,
            reason = "Emacs lock file: coordination content, not a published artifact."
        )]
        match std::os::unix::fs::symlink(
            <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(contents.as_bytes()),
            lock_path,
        ) {
            Ok(()) => return Ok(()),
            Err(err)
                if matches!(
                    err.raw_os_error(),
                    Some(libc::ENOSYS) | Some(libc::EOPNOTSUPP) | Some(libc::ENAMETOOLONG)
                ) => {}
            Err(err) => return Err(Errno::from_io(&err)),
        }
    }

    // GNU falls back to a regular file only when symbolic links are not
    // supported.  Preserve `lock_file_1`'s atomic EEXIST result: a plain
    // `fs::write` would follow or overwrite an existing lock after the
    // ownership check, reintroducing a check/create race.
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[expect(
        clippy::disallowed_methods,
        reason = "Emacs lock file: coordination content, not a published artifact."
    )]
    options
        .open(lock_path)
        .and_then(|mut file| io::Write::write_all(&mut file, contents.as_bytes()))
        .map_err(|error| Errno::from_io(&error))
}

enum LockAttempt {
    Acquired,
    OtherOwner(LockInfo),
    Unavailable,
}

/// Atomically acquire LOCK_PATH, mirroring GNU `lock_if_free`.
///
/// A stale lock is removed by `current_lock_owner`, after which acquisition is
/// retried.  Native filesystem errors are represented as `Unavailable` because
/// GNU `lock_file` deliberately ignores the errno returned by `lock_if_free`:
/// inability to publish an advisory lock must not replace the file operation's
/// own result.
fn lock_if_free(lock_path: &Path, contents: &ForeignBytes, host: &ForeignBytes) -> LockAttempt {
    loop {
        match create_lock_file(lock_path, contents, false) {
            Ok(()) => return LockAttempt::Acquired,
            Err(errno) if errno.get() == libc::EEXIST => {
                match current_lock_owner(lock_path, host) {
                    Ok(LockOwner::None) => continue,
                    Ok(LockOwner::Current) => return LockAttempt::Acquired,
                    Ok(LockOwner::Other(clasher)) => return LockAttempt::OtherOwner(clasher),
                    Err(_) => return LockAttempt::Unavailable,
                }
            }
            Err(_) => return LockAttempt::Unavailable,
        }
    }
}

/// Where GNU's `lfname` local ends up in `lock_file` (filelock.c:592-599).
///
/// GNU represents all three states as one `Lisp_Object` that is nil in two
/// unrelated cases, and the two nils behave differently: `create-lockfiles`
/// nil skips only the lock file, while a nil from `make-lock-file-name`
/// returns from `lock_file` immediately — before the supersession check.
/// Naming the three states keeps that distinction impossible to collapse.
enum LockFileTarget {
    /// `create-lockfiles` is nil (filelock.c:593): no lock file, but the
    /// supersession check still runs — `lock-file`'s docstring says so.
    LockingDisabled,
    /// `make-lock-file-name` returned nil for this file (filelock.c:597-598):
    /// GNU returns at once, so not even the threat check happens.
    FileExemptFromLocking,
    /// The lock file to acquire.
    At(NativeLockFileName),
}

fn lock_file_target(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    filename: Value,
) -> Result<LockFileTarget, Flow> {
    if !eval
        .visible_variable_value_or_nil("create-lockfiles")
        .is_truthy()
    {
        return Ok(LockFileTarget::LockingDisabled);
    }
    Ok(match make_lock_file_name(eval, filename)? {
        None => LockFileTarget::FileExemptFromLocking,
        Some(path) => LockFileTarget::At(path),
    })
}

/// GNU `lock_file` (filelock.c:601-608): if some live buffer visits FN and
/// its file has changed on disk since it was visited, ask the user — unless
/// this Emacs already owns the lock, in which case we made the change.
///
/// `calln` propagates whatever `userlock--ask-user-about-supersession-threat`
/// signals (file-supersession, or the batch-mode "Cannot resolve conflict"
/// error), which is what aborts the modification.  Never swallow it.
fn check_supersession_threat(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    filename: Value,
    target: &LockFileTarget,
    host: &ForeignBytes,
) -> Result<(), Flow> {
    let file = filename;
    let subject_buf = eval.apply(Value::symbol("get-truename-buffer"), vec![file])?;
    if subject_buf.is_nil() {
        return Ok(());
    }
    if eval
        .apply(
            Value::symbol("verify-visited-file-modtime"),
            vec![subject_buf],
        )?
        .is_truthy()
    {
        return Ok(());
    }
    if eval
        .apply(Value::symbol("file-exists-p"), vec![file])?
        .is_nil()
    {
        return Ok(());
    }
    if let LockFileTarget::At(lock_path) = target
        && matches!(
            current_lock_owner(&lock_path.path(), host),
            Ok(LockOwner::Current)
        )
    {
        return Ok(());
    }
    eval.apply(
        Value::symbol("userlock--ask-user-about-supersession-threat"),
        vec![file],
    )?;
    Ok(())
}

fn lock_file_resolved(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    filename: Value,
) -> Result<Value, Flow> {
    let target = lock_file_target(eval, filename)?;
    if matches!(target, LockFileTarget::FileExemptFromLocking) {
        return Ok(Value::NIL);
    }

    let host = lock_host_name(eval);
    check_supersession_threat(eval, filename, &target, &host)?;

    let LockFileTarget::At(lock_path) = target else {
        return Ok(Value::NIL);
    };
    // Re-read (system-name): the threat check ran Lisp, which may have
    // rebound it, and GNU reads it afresh inside lock_file_1.
    let host = lock_host_name(eval);
    let lock_info = current_lock_info(&lock_user_name(eval), &host);
    match lock_if_free(&lock_path.path(), &lock_info, &host) {
        LockAttempt::Acquired | LockAttempt::Unavailable => Ok(Value::NIL),
        LockAttempt::OtherOwner(clasher) => {
            // GNU calls ask-user-about-lock with calln: any signal it raises
            // — the batch-mode file-locked signal from userlock.el above all
            // — propagates and aborts the modification.  Never swallow it.
            let attack = eval.apply(
                Value::symbol("ask-user-about-lock"),
                vec![filename, clasher.opponent().into_value_by_content()],
            )?;
            if attack.is_truthy() {
                // GNU ignores the result of the forced `lock_file_1` too.  The
                // advisory lock must never mask the operation that requested it.
                let _ = create_lock_file(&lock_path.path(), &lock_info, true);
            }
            Ok(Value::NIL)
        }
    }
}

fn unlock_file_resolved(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    filename: Value,
) -> Result<Value, Flow> {
    let Some(lock_path) = make_lock_file_name(eval, filename)? else {
        return Ok(Value::NIL);
    };

    match current_lock_owner(&lock_path.path(), &lock_host_name(eval))
        .map_err(|err| file_lock_error("Unlocking file", filename, err))?
    {
        LockOwner::None | LockOwner::Other(_) => Ok(Value::NIL),
        LockOwner::Current => remove_lock_file(&lock_path.path())
            .map(|()| Value::NIL)
            .map_err(|errno| file_lock_error("Unlocking file", filename, errno)),
    }
}

/// Handler-aware `lock-file` operation, corresponding to GNU `Flock_file`.
/// Keep this boundary separate from `lock_file_resolved`: internal native
/// filesystem work must never receive a remote or otherwise magic filename.
#[doc(hidden)]
pub fn lock_file(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    filename: Value,
) -> Result<Value, Flow> {
    let mut roots = NativeFileRoots::enter(eval);
    let result = {
        let eval = roots.context();
        eval.push_specpdl_root(filename);
        (|| {
            let operation = Value::symbol("lock-file");
            let handler = {
                let string = eval.expect_lisp_string(filename)?;
                find_file_name_handler_lisp_for_eval(eval, string, operation)
            };
            if !handler.is_nil() {
                return eval.funcall_general(handler, vec![operation, filename]);
            }
            lock_file_resolved(eval, filename)
        })()
    };
    drop(roots);
    result
}

/// Handler-aware `unlock-file` operation, corresponding to GNU
/// `Funlock_file`.  GNU discards a file-name handler's return value.
///
/// GNU wraps the native path in `internal_condition_case_1` for `file-error`
/// and routes any such error to `userlock--handle-unlock-error`
/// (filelock.c:717-720, userlock.el:217), which warns and returns nil — so
/// `unlock-file` itself never signals a file-error.  The handler path is
/// deliberately outside that condition case, exactly as in GNU.
#[doc(hidden)]
pub fn unlock_file(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    filename: Value,
) -> Result<Value, Flow> {
    let mut roots = NativeFileRoots::enter(eval);
    let result = {
        let eval = roots.context();
        eval.push_specpdl_root(filename);
        (|| {
            let operation = Value::symbol("unlock-file");
            let handler = {
                let string = eval.expect_lisp_string(filename)?;
                find_file_name_handler_lisp_for_eval(eval, string, operation)
            };
            if !handler.is_nil() {
                eval.funcall_general(handler, vec![operation, filename])?;
                return Ok(Value::NIL);
            }
            match unlock_file_resolved(eval, filename).kinded() {
                Err(FlowKind::Signal(sig))
                    if neovm_value::errors::signal_matches_condition_value_sym(
                        &eval.obarray(),
                        sig.symbol,
                        &Value::symbol("file-error"),
                        eval.symbol_mode(),
                    ) =>
                {
                    let error_object =
                        Value::cons(Value::symbol(sig.symbol), signal_payload_value(&sig));
                    eval.apply(
                        Value::symbol("userlock--handle-unlock-error"),
                        vec![error_object],
                    )?;
                    Ok(Value::NIL)
                }
                other => other.map_err(Flow::from_kind),
            }
        })()
    };
    drop(roots);
    result
}

/// The `(SYMBOL . DATA)` object a `condition-case` variable would be bound to.
fn signal_payload_value(sig: &neovm_value::error::SignalData) -> Value {
    match &sig.raw_data {
        Some(raw) => *raw,
        None if sig.data.is_empty() => Value::NIL,
        None => Value::list(sig.data.clone()),
    }
}

/// Handler-aware `file-locked-p` operation, corresponding to GNU
/// `Ffile_locked_p`.  Preserve the handler's tri-state result: nil means
/// unlocked, t means owned by this Emacs, and a string names another owner.
fn file_locked_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    filename: Value,
) -> Result<Value, Flow> {
    let mut roots = NativeFileRoots::enter(eval);
    let result = {
        let eval = roots.context();
        eval.push_specpdl_root(filename);
        (|| {
            let operation = Value::symbol("file-locked-p");
            let handler = {
                let string = eval.expect_lisp_string(filename)?;
                find_file_name_handler_lisp_for_eval(eval, string, operation)
            };
            if !handler.is_nil() {
                return eval.funcall_general(handler, vec![operation, filename]);
            }
            let Some(lock_path) = make_lock_file_name(eval, filename)? else {
                return Ok(Value::NIL);
            };
            match current_lock_owner(&lock_path.path(), &lock_host_name(eval))
                .map_err(|err| file_lock_error("Testing file lock", filename, err))?
            {
                LockOwner::None => Ok(Value::NIL),
                LockOwner::Current => Ok(Value::T),
                LockOwner::Other(clasher) => Ok(clasher.user.into_value_by_content()),
            }
        })()
    };
    drop(roots);
    result
}

#[doc(hidden)]
pub fn builtin_lock_file(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("lock-file", &args, 1)?;
    let _ = eval.expect_lisp_string(args[0])?;
    lock_file(eval, args[0])
}

#[doc(hidden)]
pub fn builtin_unlock_file(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("unlock-file", &args, 1)?;
    let _ = eval.expect_lisp_string(args[0])?;
    unlock_file(eval, args[0])
}

#[doc(hidden)]
pub(crate) fn builtin_file_locked_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("file-locked-p", &args, 1)?;
    let _ = eval.expect_lisp_string(args[0])?;
    file_locked_p(eval, args[0])
}

#[doc(hidden)]
pub fn builtin_lock_buffer(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("lock-buffer", &args, 0, 1)?;
    // GNU filelock.c:Flock_buffer defaults both omission and NIL to the
    // current buffer's visited file before testing whether it is modified.
    let filename = if let Some(filename) = args.optional(0) {
        let _ = neovm_eval::emacs_core::builtins::expect_lisp_string(&filename)?;
        Some(filename)
    } else {
        let current = eval
            .edit
            .buffers
            .current_buffer()
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        current
            .buffer_local_value("buffer-file-truename")
            .and_then(|value| match value.kind() {
                ValueKind::String => Some(value),
                _ => None,
            })
    };

    let modified = eval
        .edit
        .buffers
        .current_buffer()
        .is_some_and(|buffer| buffer.modified_state_value().is_truthy());
    if modified && let Some(filename) = filename {
        let _ = lock_file(eval, filename)?;
    }
    Ok(Value::NIL)
}

#[doc(hidden)]
pub fn builtin_unlock_buffer(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("unlock-buffer", &args, 0)?;
    let Some(current) = eval.edit.buffers.current_buffer() else {
        return Ok(Value::NIL);
    };
    if current.modified_state_value().is_truthy()
        && let Some(truename) = current.buffer_local_value("buffer-file-truename")
        && truename.is_string()
    {
        let _ = unlock_file(eval, truename)?;
    }
    Ok(Value::NIL)
}
