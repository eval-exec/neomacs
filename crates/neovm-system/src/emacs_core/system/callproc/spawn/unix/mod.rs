//! Unix native child-launch backend (`posix_spawn` + explicit `fork` + `waitpid`).

mod fork;
mod wait;

std::cfg_select! {
    any(all(target_os = "linux", target_env = "gnu"), target_os = "macos") => {
        mod posix;
    }
    _ => {}
}

use std::ffi::{CString, OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use neovm_eval::emacs_core::eval::data::process_spawn::{ChildStdio, SpawnedChild};

use super::{
    ChildCommand, PipeIo, PreparedEnvironment, PreparedSpawn, SpawnError, SpawnIo, validate_no_nul,
};

pub(crate) use wait::InterruptibleWaitStep;
#[cfg(all(test, target_os = "linux"))]
pub(super) use wait::exit_wake_fd;

/// Unix-specific launch errors carried inside [`SpawnError::Platform`].
#[derive(Debug)]
pub(crate) enum PlatformSpawnError {
    /// No executable was found by the Unix search policy.
    ProgramNotFound { program: OsString },
    /// The requested launch policy cannot be expressed by the selected driver.
    Unsupported { feature: &'static str },
}

impl PlatformSpawnError {
    pub(super) fn into_io_error(self) -> io::Error {
        match self {
            Self::ProgramNotFound { .. } => io::Error::from_raw_os_error(libc::ENOENT),
            Self::Unsupported { feature } => io::Error::new(
                io::ErrorKind::Unsupported,
                format!("unsupported spawn feature: {feature}"),
            ),
        }
    }
}

impl std::fmt::Display for PlatformSpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProgramNotFound { program } => {
                write!(
                    f,
                    "No such file or directory: {}",
                    program.to_string_lossy()
                )
            }
            Self::Unsupported { feature } => write!(f, "unsupported spawn feature: {feature}"),
        }
    }
}

impl SpawnError {
    #[cfg(test)]
    pub(crate) fn kind(&self) -> io::ErrorKind {
        match self {
            Self::InvalidInput { .. } => io::ErrorKind::InvalidInput,
            Self::Os(error) => error.kind(),
            Self::Platform(PlatformSpawnError::ProgramNotFound { .. }) => io::ErrorKind::NotFound,
            Self::Platform(PlatformSpawnError::Unsupported { .. }) => io::ErrorKind::Unsupported,
        }
    }

    pub(crate) fn raw_os_error(&self) -> Option<i32> {
        match self {
            Self::Os(error) => error.raw_os_error(),
            Self::Platform(PlatformSpawnError::ProgramNotFound { .. }) => Some(libc::ENOENT),
            Self::InvalidInput { .. } | Self::Platform(PlatformSpawnError::Unsupported { .. }) => {
                None
            }
        }
    }
}

pub(super) fn os_str_contains_nul(value: &OsStr) -> bool {
    value.as_bytes().contains(&0)
}

pub(super) fn before_prepare() -> Result<(), SpawnError> {
    super::super::retain_child_exit_status().map_err(SpawnError::from)
}

/// Resolved Unix executable: `prepare()` resolves it to an absolute path using
/// the *child's* environment, cwd, and then the editor's PATH fallback.  This
/// keeps macOS's `posix_spawnp` (which searches the parent's cwd/PATH) from
/// observing a different command than the one the child environment named.
pub(super) struct PreparedExecutable {
    pub(super) path: PathBuf,
    argv0: OsString,
}

/// Pseudoterminal launch request consumed by [`ChildCommand::spawn_pty`].
pub(crate) struct PtySpawnIo {
    pub(crate) tty_path: PathBuf,
    pub(crate) rows: u16,
    pub(crate) cols: u16,
    pub(crate) stderr: Option<File>,
}

/// Platform-specific IO payload for Unix (`SpawnIo::Platform`).
pub(super) struct PlatformIo {
    tty_path: PathBuf,
    rows: u16,
    cols: u16,
    /// `None` merges stderr onto the PTY slave; `Some(file)` keeps stderr on
    /// an independent pipe (`make-process :stderr`).
    stderr: Option<File>,
}

pub(super) fn validate_platform_io(pty: &PlatformIo) -> Result<(), SpawnError> {
    validate_no_nul(pty.tty_path.as_os_str(), "PTY path")
}

impl ChildCommand {
    /// Spawn a pseudoterminal child.  The PTY path has its own typed layout
    /// and explicitly takes the fork driver, matching GNU's PTY fallback
    /// (`src/callproc.c:1458-1460,1527-1537`).
    pub(crate) fn spawn_pty(mut self, pty: PtySpawnIo) -> Result<SpawnedChild, SpawnError> {
        let io = SpawnIo::Platform(PlatformIo {
            tty_path: pty.tty_path,
            rows: pty.rows,
            cols: pty.cols,
            stderr: pty.stderr,
        });
        self.spawn_with(io)
    }
}

/// Session isolation requested by the prepared spawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SessionPolicy {
    /// `setsid` / `POSIX_SPAWN_SETSID`: own session, own process group, no
    /// controlling terminal.
    NewSession,
}

/// Child signal-mask policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SignalMaskPolicy {
    /// Clear the inherited mask in the child (GNU `unblock_child_signal`).
    Clear,
}

/// Signal hygiene applied to the child before exec.
#[derive(Clone, Copy)]
pub(super) struct ChildSignalPolicy {
    pub(super) reset_to_default: &'static [libc::c_int],
    pub(super) mask: SignalMaskPolicy,
}

impl ChildSignalPolicy {
    fn gnu() -> Self {
        Self {
            reset_to_default: super::super::CHILD_DEFAULT_SIGNALS,
            mask: SignalMaskPolicy::Clear,
        }
    }
}

/// Typed Unix launch requirements carried from preparation into the selected
/// driver.
pub(super) struct LaunchPolicy {
    pub(super) session: SessionPolicy,
    pub(super) signals: ChildSignalPolicy,
}

impl LaunchPolicy {
    pub(super) fn platform_default() -> Self {
        Self {
            session: SessionPolicy::NewSession,
            signals: ChildSignalPolicy::gnu(),
        }
    }
}

/// Exhaustive Unix driver vocabulary.  `PosixSpawn` is only selectable on
/// Linux glibc, macOS, or under `cfg(test)` so non-glibc/BSD targets have no
/// unreachable driver variant in production builds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaunchDriver {
    #[cfg(any(
        all(target_os = "linux", target_env = "gnu"),
        target_os = "macos",
        test
    ))]
    PosixSpawn,
    ForkExec,
}

pub(super) fn default_pipe_driver() -> LaunchDriver {
    std::cfg_select! {
        any(all(target_os = "linux", target_env = "gnu"), target_os = "macos") => LaunchDriver::PosixSpawn,
        _ => LaunchDriver::ForkExec,
    }
}

pub(super) fn launch(prepared: PreparedSpawn) -> Result<SpawnedChild, SpawnError> {
    UnixLaunch::new(prepared)?.launch_default()
}

#[cfg(test)]
pub(super) fn launch_with_driver(
    prepared: PreparedSpawn,
    driver: LaunchDriver,
) -> Result<SpawnedChild, SpawnError> {
    UnixLaunch::new(prepared)?.launch_with(driver)
}

pub(super) fn prepare_executable(
    program: &OsStr,
    environment: &PreparedEnvironment,
    cwd: Option<&Path>,
) -> Result<PreparedExecutable, SpawnError> {
    prepare_executable_with_current_dir(program, environment, cwd, std::env::current_dir)
}

fn resolve_base_dir<'a>(
    cached: &'a mut Option<PathBuf>,
    cwd: Option<&Path>,
    get_current_dir: &mut impl FnMut() -> io::Result<PathBuf>,
) -> Result<&'a Path, SpawnError> {
    if cached.is_none() {
        let resolved = match cwd {
            Some(cwd) if cwd.is_absolute() => cwd.to_path_buf(),
            Some(cwd) => get_current_dir().map_err(SpawnError::from)?.join(cwd),
            None => get_current_dir().map_err(SpawnError::from)?,
        };
        *cached = Some(resolved);
    }
    Ok(cached
        .as_deref()
        .expect("cached base dir initialized immediately above"))
}

pub(super) fn prepare_executable_with_current_dir(
    program: &OsStr,
    environment: &PreparedEnvironment,
    cwd: Option<&Path>,
    mut get_current_dir: impl FnMut() -> io::Result<PathBuf>,
) -> Result<PreparedExecutable, SpawnError> {
    let argv0 = program.to_os_string();
    let has_slash = program.as_bytes().contains(&b'/');
    let mut cached_base: Option<PathBuf> = None;

    let path = if has_slash {
        let requested = PathBuf::from(program);
        if requested.is_absolute() {
            requested
        } else {
            resolve_base_dir(&mut cached_base, cwd, &mut get_current_dir)?.join(requested)
        }
    } else {
        let mut saw_permission_denied = false;
        let mut resolve_in_path = |path_env: &OsStr| -> Option<PathBuf> {
            for dir in std::env::split_paths(path_env) {
                let candidate = if dir.as_os_str().is_empty() {
                    PathBuf::from(program)
                } else {
                    dir.join(program)
                };
                let candidate = if candidate.is_absolute() {
                    candidate
                } else {
                    match resolve_base_dir(&mut cached_base, cwd, &mut get_current_dir) {
                        Ok(base) => base.join(candidate),
                        Err(_) => continue,
                    }
                };
                match check_executable_file(&candidate) {
                    ExecutableProbe::Executable => return Some(candidate),
                    ExecutableProbe::PermissionDenied => saw_permission_denied = true,
                    ExecutableProbe::NotFound => {}
                }
            }
            None
        };

        let mut found = environment
            .lookup(OsStr::new("PATH"))
            .and_then(&mut resolve_in_path);
        if found.is_none() {
            // Existing `posix_spawnp` fallback: when the child PATH does not
            // resolve the program, search the editor's PATH.
            let parent_path = std::env::var_os("PATH");
            found = parent_path
                .as_deref()
                .and_then(&mut resolve_in_path)
                .or_else(|| resolve_in_path(OsStr::new("/bin:/usr/bin")));
        }
        match found {
            Some(path) => path,
            None if saw_permission_denied => {
                return Err(SpawnError::Os(io::Error::from_raw_os_error(libc::EACCES)));
            }
            None => {
                return Err(SpawnError::Platform(PlatformSpawnError::ProgramNotFound {
                    program: argv0,
                }));
            }
        }
    };
    debug_assert!(path.is_absolute());
    // The path is built from validated components, but check once here so the
    // invariant is guaranteed before drivers build C strings.
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| SpawnError::InvalidInput { field: "program" })?;
    drop(c_path);
    Ok(PreparedExecutable { path, argv0 })
}

enum ExecutableProbe {
    Executable,
    PermissionDenied,
    NotFound,
}

fn check_executable_file(candidate: &Path) -> ExecutableProbe {
    if !candidate.is_file() {
        return ExecutableProbe::NotFound;
    }
    let Ok(c_path) = CString::new(candidate.as_os_str().as_bytes()) else {
        return ExecutableProbe::NotFound;
    };
    // SAFETY: `c_path` is a valid NUL-terminated C string.
    if unsafe { libc::access(c_path.as_ptr(), libc::X_OK) } == 0 {
        ExecutableProbe::Executable
    } else if io::Error::last_os_error().raw_os_error() == Some(libc::EACCES) {
        ExecutableProbe::PermissionDenied
    } else {
        ExecutableProbe::NotFound
    }
}

/// Unix launch data shared by all native drivers.  All strings and pointer
/// arrays are built in the parent before any child is created.
pub(super) struct UnixLaunch {
    pub(super) exec: UnixExec,
    pub(super) io: PreparedIo,
    pub(super) policy: LaunchPolicy,
}

pub(super) struct UnixExec {
    pub(super) program: CString,
    pub(super) argv: CStringArray,
    pub(super) envp: CStringArray,
    pub(super) cwd: Option<CString>,
}

pub(super) struct CStringArray {
    _items: Vec<CString>,
    ptrs: Vec<*mut libc::c_char>,
}

impl CStringArray {
    fn new(items: Vec<CString>) -> Self {
        let mut ptrs: Vec<*mut libc::c_char> =
            items.iter().map(|item| item.as_ptr().cast_mut()).collect();
        ptrs.push(std::ptr::null_mut());
        Self {
            _items: items,
            ptrs,
        }
    }

    pub(super) fn as_ptr(&self) -> *const *mut libc::c_char {
        self.ptrs.as_ptr()
    }
}

pub(super) enum PreparedIo {
    Pipes(PipeSlots),
    Pty(PreparedPty),
}

pub(super) struct PipeSlots {
    pub(super) stdin: Slot,
    pub(super) stdout: Slot,
    pub(super) stderr: Slot,
}

impl PipeSlots {
    fn new(pipe: PipeIo) -> io::Result<Self> {
        Ok(Self {
            stdin: slot(pipe.stdin, true)?,
            stdout: slot(pipe.stdout, false)?,
            stderr: slot(pipe.stderr, false)?,
        })
    }

    pub(super) fn raw_actions(&self) -> [RawAction; 3] {
        [
            self.stdin.action.into_raw(),
            self.stdout.action.into_raw(),
            self.stderr.action.into_raw(),
        ]
    }
}

pub(super) struct Slot {
    pub(super) action: SlotAction,
    /// Keeps a dup source alive until the driver has consumed it.
    _child_end: Option<OwnedFd>,
    parent_end: Option<File>,
}

#[derive(Clone, Copy)]
pub(super) enum SlotAction {
    Inherit,
    Null,
    Dup(RawFd),
}

impl SlotAction {
    fn into_raw(self) -> RawAction {
        match self {
            Self::Inherit => RawAction::Inherit,
            Self::Null => RawAction::Null,
            Self::Dup(fd) => RawAction::Dup(fd),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum RawAction {
    Inherit,
    Null,
    Dup(RawFd),
}

pub(super) struct PreparedPty {
    pub(super) tty: CString,
    pub(super) rows: u16,
    pub(super) cols: u16,
    pub(super) stderr: Option<OwnedFd>,
}

impl PreparedPty {
    fn new(pty: PlatformIo) -> Result<Self, SpawnError> {
        let tty = CString::new(pty.tty_path.as_os_str().as_bytes())
            .map_err(|_| SpawnError::InvalidInput { field: "PTY path" })?;
        let stderr = pty
            .stderr
            .map(|file| crate::emacs_core::cloexec_pipe::ensure_fd_above_stdio(OwnedFd::from(file)))
            .transpose()
            .map_err(SpawnError::from)?;
        Ok(Self {
            tty,
            rows: pty.rows,
            cols: pty.cols,
            stderr,
        })
    }
}

fn slot(stdio: ChildStdio, child_reads: bool) -> io::Result<Slot> {
    Ok(match stdio {
        ChildStdio::Inherit => Slot {
            action: SlotAction::Inherit,
            _child_end: None,
            parent_end: None,
        },
        ChildStdio::Null => Slot {
            action: SlotAction::Null,
            _child_end: None,
            parent_end: None,
        },
        ChildStdio::File(file) => {
            let child_end =
                crate::emacs_core::cloexec_pipe::ensure_fd_above_stdio(OwnedFd::from(file))?;
            let action = SlotAction::Dup(child_end.as_raw_fd());
            Slot {
                action,
                _child_end: Some(child_end),
                parent_end: None,
            }
        }
        ChildStdio::Piped => {
            let (read_end, write_end) =
                crate::emacs_core::cloexec_pipe::cloexec_pipe_above_stdio()?;
            let (child_end, parent_end) = if child_reads {
                (read_end, write_end)
            } else {
                (write_end, read_end)
            };
            Slot {
                action: SlotAction::Dup(OwnedFd::as_raw_fd(&child_end)),
                _child_end: Some(child_end),
                parent_end: Some(File::from(parent_end)),
            }
        }
    })
}

impl UnixLaunch {
    fn new(prepared: PreparedSpawn) -> Result<Self, SpawnError> {
        let PreparedSpawn {
            executable,
            args,
            environment,
            cwd,
            io,
            policy,
        } = prepared;

        let c_string = |value: &OsStr, field: &'static str| {
            CString::new(value.as_bytes()).map_err(|_| SpawnError::InvalidInput { field })
        };
        let program = c_string(executable.path.as_os_str(), "program")?;
        let mut argv = Vec::with_capacity(args.0.len() + 1);
        argv.push(c_string(&executable.argv0, "program")?);
        for arg in &args.0 {
            argv.push(c_string(arg, "argument")?);
        }
        let env_slice = environment.as_slice();
        let mut envp = Vec::with_capacity(env_slice.len());
        for (name, value) in env_slice {
            let (name, value) = (name.as_os_str().as_bytes(), value.as_os_str().as_bytes());
            let mut entry = Vec::with_capacity(name.len() + value.len() + 2);
            entry.extend_from_slice(name);
            entry.push(b'=');
            entry.extend_from_slice(value);
            envp.push(CString::new(entry).map_err(|_| SpawnError::InvalidInput {
                field: "environment entry",
            })?);
        }
        let cwd = cwd
            .map(|cwd| c_string(cwd.0.as_os_str(), "working directory"))
            .transpose()?;
        let io = match io {
            SpawnIo::Pipes(pipe) => {
                PreparedIo::Pipes(PipeSlots::new(pipe).map_err(SpawnError::from)?)
            }
            SpawnIo::Platform(pty) => PreparedIo::Pty(PreparedPty::new(pty)?),
        };
        Ok(Self {
            exec: UnixExec {
                program,
                argv: CStringArray::new(argv),
                envp: CStringArray::new(envp),
                cwd,
            },
            io,
            policy,
        })
    }

    fn launch_default(self) -> Result<SpawnedChild, SpawnError> {
        let driver = match &self.io {
            PreparedIo::Pipes(_) => default_pipe_driver(),
            PreparedIo::Pty(_) => LaunchDriver::ForkExec,
        };
        self.launch_with(driver)
    }

    fn launch_with(self, driver: LaunchDriver) -> Result<SpawnedChild, SpawnError> {
        if matches!(self.io, PreparedIo::Pty(_)) && driver != LaunchDriver::ForkExec {
            return Err(SpawnError::Platform(PlatformSpawnError::Unsupported {
                feature: "pseudoterminal setup requires the fork driver",
            }));
        }
        match driver {
            #[cfg(any(
                all(target_os = "linux", target_env = "gnu"),
                target_os = "macos",
                test
            ))]
            LaunchDriver::PosixSpawn => launch_posix(self),
            LaunchDriver::ForkExec => fork::ForkExecPlan::new(self)?.spawn(),
        }
    }
}

#[cfg(any(
    all(target_os = "linux", target_env = "gnu"),
    target_os = "macos",
    test
))]
std::cfg_select! {
    any(all(target_os = "linux", target_env = "gnu"), target_os = "macos") => {
        fn launch_posix(launch: UnixLaunch) -> Result<SpawnedChild, SpawnError> {
            posix::PosixSpawnPlan::new(launch)?.spawn()
        }
    }
    _ => {
        fn launch_posix(_launch: UnixLaunch) -> Result<SpawnedChild, SpawnError> {
            Err(SpawnError::Platform(PlatformSpawnError::Unsupported {
                feature: "posix_spawn launch driver on this platform",
            }))
        }
    }
}

pub(super) fn finish_spawn(pid: libc::pid_t, io: PreparedIo) -> Result<SpawnedChild, SpawnError> {
    if pid <= 0 {
        return Err(SpawnError::Os(io::Error::other(
            "spawn returned an invalid pid",
        )));
    }
    let (stdin, stdout, stderr) = match io {
        PreparedIo::Pipes(mut slots) => (
            slots
                .stdin
                .parent_end
                .take()
                .map(neovm_eval::emacs_core::eval::data::process_state::PollRegistration::new),
            slots.stdout.parent_end.take(),
            slots.stderr.parent_end.take(),
        ),
        PreparedIo::Pty(_) => (None, None, None),
    };
    SpawnedChild::from_reapable(pid as u32, stdin, stdout, stderr).map_err(SpawnError::from)
}
