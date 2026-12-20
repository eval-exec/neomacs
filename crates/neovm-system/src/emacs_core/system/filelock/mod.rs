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

use super::fileio::{
    NativeFileRoots, find_file_name_handler_lisp_for_eval, lisp_file_name_to_path_buf,
};
use neovm_value::error::{EvalResult, Flow, FlowKind, FlowResultExt, signal};
use neovm_value::value::{Value, ValueKind};

/// GNU reports a lock failure with `report_file_errno` (filelock.c:648, 776),
/// so the DATA must be exactly what `get_file_errno_data` (fileio.c) builds:
/// `(ACTION STRERROR FILENAME)`, with the errno choosing the condition symbol
/// and STRERROR being the bare libc text.  Reuse that port rather than
/// re-deriving the shape here — an ad-hoc triple got the order wrong and
/// leaked Rust's "(os error N)" suffix.
fn file_lock_error(context: &str, filename: Value, err: io::Error) -> Flow {
    super::fileio::signal_file_action_error_value(err, context, filename)
}

/// GNU `lock_file_1` takes the user from `Fuser_login_name (Qnil)` — the
/// Lisp value, not the OS environment — substituting "" for a non-string.
fn lock_user_name(eval: &neovm_eval::emacs_core::eval::Context) -> String {
    eval.visible_variable_value_or_nil("user-login-name")
        .as_utf8_str()
        .unwrap_or("")
        .to_string()
}

/// GNU `lock_file_1` and `current_lock_owner` take the host from
/// `Fsystem_name ()` — the Lisp variable, which a sandbox or
/// --no-build-details can rebind — mapping '@' to '-' and substituting ""
/// for a non-string.  Reading the OS hostname here instead makes a
/// same-(system-name) lock look like a foreign host whose staleness can
/// never be verified.
fn lock_host_name(eval: &neovm_eval::emacs_core::eval::Context) -> String {
    eval.visible_variable_value_or_nil("system-name")
        .as_utf8_str()
        .unwrap_or("")
        .replace('@', "-")
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn current_lock_info_string(user: &str, host: &str) -> String {
    let prefix = format!("{}@{}.{}", user, host, std::process::id());
    let boot_time = system_boot_time_sec();
    if boot_time == 0 {
        prefix
    } else {
        format!("{prefix}:{boot_time}")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
struct ParsedLockInfo {
    user: String,
    host: String,
    pid: u32,
    boot_time: i64,
}

/// Parse USER@HOST.PID:BOOT.  GNU (current_lock_owner) takes the LAST `@`
/// (the user may contain one) and the last `.` after it, and rejects any
/// trailing bytes after the pid or boot integer as EINVAL.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn parse_lock_info(contents: &str) -> Option<ParsedLockInfo> {
    let trimmed = contents.trim();
    let (user, rest) = trimmed.rsplit_once('@')?;
    let (host, pid_and_boot) = rest.rsplit_once('.')?;
    let mut parts = pid_and_boot.split(':');
    let pid = parts.next()?.parse().ok()?;
    let boot_time = match parts.next() {
        None => 0,
        Some(boot) => boot.parse().ok()?,
    };
    if parts.next().is_some() {
        return None;
    }
    Some(ParsedLockInfo {
        user: user.to_string(),
        host: host.to_string(),
        pid,
        boot_time,
    })
}

/// Identity of another process holding a lock, parsed from the
/// USER@HOST.PID:BOOT lockfile contents.  GNU keeps the raw bytes plus
/// parse offsets (`lock_info_type`); the two consumers need two different
/// projections of it, so carry the parsed fields and derive each string.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
struct LockClasher {
    user: String,
    host: String,
    pid: u32,
}

impl LockClasher {
    /// GNU `lock_file` rewrites ".PID" into " (pid PID)" and drops the boot
    /// time before handing the clasher to `ask-user-about-lock`.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn opponent(&self) -> String {
        format!("{}@{} (pid {})", self.user, self.host, self.pid)
    }

    /// Borrowed lock owner's user (peer #1005 field remediation): the field
    /// is private in every arm; the moved filelock oracle reads this getter.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    fn user_for_test(&self) -> &String {
        &self.user
    }

    /// Copied lock owner's pid (peer #1005 field remediation).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    fn pid_for_test(&self) -> u32 {
        self.pid
    }
}

/// Read surfaces for the moved filelock oracle (peer #1005 field
/// remediation): every field is private in every arm; the oracle reads the
/// parsed lock tuple through these getters.
#[cfg(any(test, feature = "test-support"))]
impl ParsedLockInfo {
    /// Borrowed lock owner's user.
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    fn user_for_test(&self) -> &String {
        &self.user
    }

    /// Borrowed lock owner's host.
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    fn host_for_test(&self) -> &String {
        &self.host
    }

    /// Copied lock owner's pid.
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    fn pid_for_test(&self) -> u32 {
        self.pid
    }

    /// Copied lock owner's boot time.
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    fn boot_time_for_test(&self) -> i64 {
        self.boot_time
    }
}

/// GNU's literal answer enum from filelock.c: 0 (free) / I_OWN_IT /
/// ANOTHER_OWNS_IT, with errno values carried separately as `io::Error`.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
enum LockOwner {
    None,
    Current,
    Other(LockClasher),
}

/// GNU returns EINVAL for lock contents that do not parse as
/// USER@HOST.PID:BOOT.  `lock_file` deliberately ignores that errno (no
/// prompt), while file-locked-p and unlock-file report it as a file-error.
fn invalid_lock_contents_error() -> io::Error {
    // Carry ErrorKind::InvalidInput so `Errno::from_io` maps it to POSIX
    // EINVAL on every platform (on Windows `from_raw_os_error(libc::EINVAL)`
    // would inject Win32 code 22 = ERROR_BAD_COMMAND instead of EINVAL).
    io::Error::new(io::ErrorKind::InvalidInput, "invalid lock file contents")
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
    let expanded = super::fileio::builtin_expand_file_name(eval, vec![filename])?;
    eval.push_specpdl_root(expanded);
    if !eval.obarray().fboundp("make-lock-file-name") {
        // Preserve the existing bootstrap fallback before files.el is loaded.
        let string = eval.expect_lisp_string(expanded)?;
        return Ok(
            fallback_make_lock_file_name(&lisp_file_name_to_path_buf(string))
                .map(NativeLockFileName::Bootstrap),
        );
    }
    let lock_file_name = eval.apply(Value::symbol("make-lock-file-name"), vec![expanded])?;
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
                if let Some(end) = string.as_bytes().iter().position(|byte| *byte == 0) {
                    let prefix = neovm_value::heap_types::LispString::from_unibyte(
                        string.as_bytes()[..end].to_vec(),
                    );
                    lisp_file_name_to_path_buf(&prefix)
                } else {
                    lisp_file_name_to_path_buf(string)
                }
            }
            Self::Bootstrap(path) => path.clone(),
        }
    }
}

fn read_lock_contents(lock_path: &Path) -> io::Result<String> {
    match fs::read_link(lock_path) {
        Ok(target) => Ok(target.to_string_lossy().into_owned()),
        Err(link_err) => match fs::read_to_string(lock_path) {
            Ok(contents) => Ok(contents),
            Err(_) => Err(link_err),
        },
    }
}

/// HOST is the Lisp `(system-name)` with '@' mapped to '-', exactly as
/// lock files are written; staleness is decidable only for locks on it.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn current_lock_owner(lock_path: &Path, host: &str) -> Result<LockOwner, io::Error> {
    match fs::symlink_metadata(lock_path) {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(LockOwner::None),
        Err(err) => return Err(err),
    }

    let contents = read_lock_contents(lock_path)?;
    if contents.is_empty() {
        // GNU zaps an empty lock file (a buggy-filesystem leftover,
        // <https://bugs.gnu.org/72641>) and reports the file free.
        return match fs::remove_file(lock_path) {
            Ok(()) => Ok(LockOwner::None),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(LockOwner::None),
            Err(err) => Err(err),
        };
    }
    let Some(info) = parse_lock_info(&contents) else {
        return Err(invalid_lock_contents_error());
    };

    // GNU filelock.c current_lock_owner: staleness is decidable only for
    // locks on THIS host. Same host + our pid = ours (GNU compares host and
    // pid, not the user). Same host + a LIVE pid whose boot time matches (or
    // is absent) = another live Emacs. Anything else — dead pid, unparseable
    // pid, or a boot time from a previous boot — is a stale lock left by a
    // crashed or killed session: zap the lockfile and report the file free,
    // NEVER prompt (an interactive session would otherwise hang every user
    // who reopens a file their crashed session had locked).
    let clasher = LockClasher {
        user: info.user.clone(),
        host: info.host.clone(),
        pid: info.pid,
    };
    if info.host != host {
        return Ok(LockOwner::Other(clasher));
    }
    if info.pid == std::process::id() {
        return Ok(LockOwner::Current);
    }
    let pid_alive = process_is_alive(info.pid);
    let boot_matches = info.boot_time == 0 || (info.boot_time - system_boot_time_sec()).abs() <= 1;
    if pid_alive && boot_matches {
        return Ok(LockOwner::Other(clasher));
    }
    match fs::remove_file(lock_path) {
        Ok(()) => Ok(LockOwner::None),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(LockOwner::None),
        Err(err) => Err(err),
    }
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

fn create_lock_file(lock_path: &Path, contents: &str, force: bool) -> io::Result<()> {
    if force {
        match fs::remove_file(lock_path) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }

    #[cfg(unix)]
    {
        #[expect(
            clippy::disallowed_methods,
            reason = "Emacs lock file: coordination content, not a published artifact."
        )]
        match std::os::unix::fs::symlink(contents, lock_path) {
            Ok(()) => return Ok(()),
            Err(err)
                if matches!(
                    err.raw_os_error(),
                    Some(libc::ENOSYS) | Some(libc::EOPNOTSUPP) | Some(libc::ENAMETOOLONG)
                ) => {}
            Err(err) => return Err(err),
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
    let mut file = options.open(lock_path)?;
    io::Write::write_all(&mut file, contents.as_bytes())
}

enum LockAttempt {
    Acquired,
    OtherOwner(LockClasher),
    Unavailable,
}

/// Atomically acquire LOCK_PATH, mirroring GNU `lock_if_free`.
///
/// A stale lock is removed by `current_lock_owner`, after which acquisition is
/// retried.  Native filesystem errors are represented as `Unavailable` because
/// GNU `lock_file` deliberately ignores the errno returned by `lock_if_free`:
/// inability to publish an advisory lock must not replace the file operation's
/// own result.
fn lock_if_free(lock_path: &Path, contents: &str, host: &str) -> LockAttempt {
    loop {
        match create_lock_file(lock_path, contents, false) {
            Ok(()) => return LockAttempt::Acquired,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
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
    host: &str,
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
    let lock_info = current_lock_info_string(&lock_user_name(eval), &host);
    match lock_if_free(&lock_path.path(), &lock_info, &host) {
        LockAttempt::Acquired | LockAttempt::Unavailable => Ok(Value::NIL),
        LockAttempt::OtherOwner(clasher) => {
            // GNU calls ask-user-about-lock with calln: any signal it raises
            // — the batch-mode file-locked signal from userlock.el above all
            // — propagates and aborts the modification.  Never swallow it.
            let attack = eval.apply(
                Value::symbol("ask-user-about-lock"),
                vec![filename, Value::string(clasher.opponent())],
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
        LockOwner::Current => match fs::remove_file(lock_path.path()) {
            Ok(()) => Ok(Value::NIL),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Value::NIL),
            Err(err) => Err(file_lock_error("Unlocking file", filename, err)),
        },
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
                LockOwner::Other(clasher) => Ok(Value::string(clasher.user)),
            }
        })()
    };
    drop(roots);
    result
}

#[doc(hidden)]
#[inline]
pub fn builtin_lock_file(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_lock_file_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_lock_file_slice(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("lock-file", &args, 1)?;
    let _ = eval.expect_lisp_string(args[0])?;
    lock_file(eval, args[0])
}

#[doc(hidden)]
#[inline]
pub fn builtin_unlock_file(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_unlock_file_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_unlock_file_slice(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("unlock-file", &args, 1)?;
    let _ = eval.expect_lisp_string(args[0])?;
    unlock_file(eval, args[0])
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[inline]
pub(crate) fn builtin_file_locked_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_file_locked_p_slice(eval, &args)
}

#[doc(hidden)]
pub(crate) fn builtin_file_locked_p_slice(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("file-locked-p", &args, 1)?;
    let _ = eval.expect_lisp_string(args[0])?;
    file_locked_p(eval, args[0])
}

#[doc(hidden)]
#[inline]
pub fn builtin_lock_buffer(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_lock_buffer_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_lock_buffer_slice(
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
#[inline]
pub fn builtin_unlock_buffer(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_unlock_buffer_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_unlock_buffer_slice(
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
