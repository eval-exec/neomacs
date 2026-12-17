//! Typed child creation for pipe and pseudoterminal children.
//!
//! GNU `emacs_spawn` (`src/callproc.c`) chooses one of three native launch
//! mechanisms:
//!
//! * `posix_spawn` for pipe children where the platform supports
//!   `POSIX_SPAWN_SETSID` and `posix_spawn_file_actions_addchdir_np`
//!   (`USABLE_POSIX_SPAWN`, `src/callproc.c:36-46, 1458-1505`);
//! * `vfork` for non-pty children on platforms without usable `posix_spawn`
//!   (Darwin: `src/callproc.c:1527-1537`);
//! * `fork` for pseudoterminal children on Darwin and as the explicit
//!   fallback when no fast native launch primitive is available.
//!
//! This module mirrors that split as a typed pipeline:
//!
//! `ChildCommand` (mutable builder)
//!   -> `PreparedSpawn` (validated absolute executable, arguments,
//!      environment, cwd, typed `SpawnIo`, `LaunchPolicy`)
//!   -> `LaunchPlan` (`PosixSpawn`, `Vfork`, `ForkExec`, or the non-Unix
//!      `StdCommand` fallback)
//!   -> the selected driver.
//!
//! `std::process::Command` with a `pre_exec` closure forces the classic
//! `fork` path: the parent copies its page tables, then blocks while the
//! child tears the copy down in `execve`.  On macOS that cost grows with the
//! editor's heap and made `call-process` degrade over a session's lifetime
//! (issue #1030).  A typed launch plan cannot silently introduce that
//! fallback: `pre_exec` is not part of the builder or the plan, and every
//! directory, environment, signal, and descriptor decision is executable data
//! prepared in the parent before the child is created.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output};
use std::sync::Arc;

use neovm_eval::emacs_core::eval::data::process_spawn::{
    ChildStdio, ChildWaitBackend, SpawnedChild,
};

/// Typed spawn failure.  Callers that must translate an OS errno (for
/// example the PTY exec-diagnostic path) can ask for it explicitly without
/// stringifying the error first.
#[derive(Debug)]
pub(crate) enum SpawnError {
    /// No executable was found by the platform search policy.
    ProgramNotFound { program: OsString },
    /// A validated string field contained an interior NUL byte.
    InvalidInput { field: &'static str },
    /// The requested launch policy cannot be expressed by the selected driver.
    Unsupported { feature: &'static str },
    /// An OS call failed before the child was launched.
    Os(io::Error),
}

impl SpawnError {
    #[allow(dead_code)]
    pub(crate) fn kind(&self) -> io::ErrorKind {
        match self {
            Self::ProgramNotFound { .. } => io::ErrorKind::NotFound,
            Self::InvalidInput { .. } => io::ErrorKind::InvalidInput,
            Self::Unsupported { .. } => io::ErrorKind::Unsupported,
            Self::Os(error) => error.kind(),
        }
    }

    pub(crate) fn raw_os_error(&self) -> Option<i32> {
        match self {
            Self::Os(error) => error.raw_os_error(),
            #[cfg(unix)]
            Self::ProgramNotFound { .. } => Some(libc::ENOENT),
            _ => None,
        }
    }
}

impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProgramNotFound { program } => {
                write!(
                    f,
                    "Searching for program: No such file or directory, {}",
                    program.to_string_lossy()
                )
            }
            Self::InvalidInput { field } => write!(f, "{field} contains an interior NUL byte"),
            Self::Unsupported { feature } => write!(f, "unsupported spawn feature: {feature}"),
            Self::Os(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for SpawnError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Os(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for SpawnError {
    fn from(error: io::Error) -> Self {
        Self::Os(error)
    }
}

impl From<SpawnError> for io::Error {
    fn from(error: SpawnError) -> Self {
        match error {
            SpawnError::ProgramNotFound { .. } => io::Error::new(
                io::ErrorKind::NotFound,
                "Searching for program: No such file or directory",
            ),
            SpawnError::InvalidInput { field } => io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{field} contains an interior NUL byte"),
            ),
            SpawnError::Unsupported { feature } => io::Error::new(
                io::ErrorKind::Unsupported,
                format!("unsupported spawn feature: {feature}"),
            ),
            SpawnError::Os(error) => error,
        }
    }
}

/// Environment edits with `std::process::Command` semantics: `env_clear`
/// drops the inherited environment and every earlier edit; later edits win.
#[derive(Default)]
struct EnvEdits(BTreeMap<OsString, Option<OsString>>);

/// Starting environment before edits or an exact replacement.
enum EnvironmentBase {
    Inherited,
    Exact(Arc<[(OsString, OsString)]>),
}

/// The builder's environment specification.  The final state is an enum so
/// "clear + exact base + edits" is represented as one explicit transition,
/// not three fields whose combinations have to be re-interpreted.
#[derive(Default)]
enum EnvironmentPlan {
    #[default]
    Inherit,
    Exact(Arc<[(OsString, OsString)]>),
    Edited {
        base: EnvironmentBase,
        edits: EnvEdits,
    },
}

impl EnvironmentPlan {
    fn edit(&mut self, name: OsString, value: Option<OsString>) {
        match self {
            Self::Inherit => {
                let mut edits = EnvEdits::default();
                edits.0.insert(name, value);
                *self = Self::Edited {
                    base: EnvironmentBase::Inherited,
                    edits,
                };
            }
            Self::Exact(base) => {
                let base = EnvironmentBase::Exact(Arc::clone(base));
                let mut edits = EnvEdits::default();
                edits.0.insert(name, value);
                *self = Self::Edited { base, edits };
            }
            Self::Edited { edits, .. } => {
                edits.0.insert(name, value);
            }
        }
    }

    fn set_exact(&mut self, vars: Arc<[(OsString, OsString)]>) {
        *self = Self::Exact(vars);
    }

    #[cfg(test)]
    fn clear(&mut self) {
        *self = Self::Exact(Arc::from([]));
    }

    fn prepare(self) -> Result<PreparedEnvironment, SpawnError> {
        let prepared = match self {
            Self::Inherit => {
                let vars: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
                PreparedEnvironment::Materialized(vars.into_iter().collect())
            }
            Self::Exact(vars) => PreparedEnvironment::Exact(vars),
            Self::Edited { base, edits } => {
                let mut env: BTreeMap<OsString, OsString> = match base {
                    EnvironmentBase::Inherited => std::env::vars_os().collect(),
                    EnvironmentBase::Exact(vars) => vars.iter().cloned().collect(),
                };
                for (name, value) in &edits.0 {
                    match value {
                        Some(value) => {
                            env.insert(name.clone(), value.clone());
                        }
                        None => {
                            env.remove(name);
                        }
                    }
                }
                PreparedEnvironment::Materialized(env.into_iter().collect())
            }
        };
        prepared.validate()?;
        Ok(prepared)
    }
}

/// Validated child environment snapshot in final child order.  An exact
/// `call-process` list keeps its `process-environment` order and avoids
/// copying the entries until the driver encodes them.
enum PreparedEnvironment {
    Exact(Arc<[(OsString, OsString)]>),
    Materialized(Vec<(OsString, OsString)>),
}

impl PreparedEnvironment {
    fn as_slice(&self) -> &[(OsString, OsString)] {
        match self {
            Self::Exact(vars) => vars,
            Self::Materialized(vars) => vars,
        }
    }

    fn lookup(&self, name: &OsStr) -> Option<&OsStr> {
        self.as_slice()
            .iter()
            .find(|(key, _)| key.as_os_str() == name)
            .map(|(_, value)| value.as_os_str())
    }

    fn validate(&self) -> Result<(), SpawnError> {
        for (name, value) in self.as_slice() {
            validate_no_nul(name, "environment variable name")?;
            validate_no_nul(value, "environment variable value")?;
        }
        Ok(())
    }
}

fn validate_no_nul(value: &OsStr, field: &'static str) -> Result<(), SpawnError> {
    if os_str_contains_nul(value) {
        Err(SpawnError::InvalidInput { field })
    } else {
        Ok(())
    }
}

#[cfg(unix)]
fn os_str_contains_nul(value: &OsStr) -> bool {
    use std::os::unix::ffi::OsStrExt;
    value.as_bytes().contains(&0)
}

#[cfg(windows)]
fn os_str_contains_nul(value: &OsStr) -> bool {
    use std::os::windows::ffi::OsStrExt;
    value.encode_wide().any(|unit| unit == 0)
}

#[cfg(not(any(unix, windows)))]
fn os_str_contains_nul(value: &OsStr) -> bool {
    value.to_string_lossy().contains('\0')
}

/// Validated positional arguments (argv[0] lives in the executable plan so
/// the requested name and the resolved file cannot drift apart).
struct PreparedArgs(Vec<OsString>);

impl PreparedArgs {
    fn new(args: Vec<OsString>) -> Result<Self, SpawnError> {
        for arg in &args {
            validate_no_nul(arg, "argument")?;
        }
        Ok(Self(args))
    }
}

/// Validated working directory for the child.
struct ChildCwd(PathBuf);

impl ChildCwd {
    fn new(path: PathBuf) -> Result<Self, SpawnError> {
        validate_no_nul(path.as_os_str(), "working directory")?;
        Ok(Self(path))
    }
}

/// The executable handed to the driver.
///
/// On Unix `prepare()` resolves it to an absolute path using the *child's*
/// environment, cwd, and then the editor's PATH fallback.  This keeps
/// macOS's `posix_spawnp` (which searches the parent's cwd/PATH) from
/// observing a different command than the one the child environment named.
#[cfg(unix)]
struct PreparedExecutable {
    path: PathBuf,
    argv0: OsString,
}

/// On non-Unix platforms `std::process::Command` preserves the native
/// executable search (Windows `CreateProcess`/PATHEXT rules), so the program
/// is carried verbatim into the explicit `StdCommand` plan.
#[cfg(not(unix))]
struct PreparedExecutable {
    program: OsString,
}

/// Typed descriptor layout: pipes and a pseudoterminal are different child
/// shapes and cannot be combined through a late fork-command downgrade.
enum SpawnIo {
    Pipes(PipeIo),
    #[cfg(unix)]
    Pty(PtyIo),
}

struct PipeIo {
    stdin: ChildStdio,
    stdout: ChildStdio,
    stderr: ChildStdio,
}

#[cfg(unix)]
struct PtyIo {
    tty_path: PathBuf,
    rows: u16,
    cols: u16,
    /// `None` merges stderr onto the PTY slave; `Some(file)` keeps stderr on
    /// an independent pipe (`make-process :stderr`).
    stderr: Option<File>,
}

/// Pseudoterminal launch request consumed by [`ChildCommand::spawn_pty`].
#[cfg(unix)]
pub(crate) struct PtySpawnIo {
    pub(crate) tty_path: PathBuf,
    pub(crate) rows: u16,
    pub(crate) cols: u16,
    pub(crate) stderr: Option<File>,
}

/// Session isolation requested by the prepared spawn.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionPolicy {
    /// `setsid`: own session, own process group, no controlling terminal.
    NewSession,
    /// GNU's Darwin `vfork` fallback (`src/callproc.c:1527-1571`,
    /// `src/process.c:2121-2138`): `setsid` cannot run after Darwin's
    /// `vfork`, so detach the controlling terminal with `TIOCNOTTY` and lead
    /// a new process group.  This prevents interactive children from
    /// suspending the editor or hanging as background jobs (#132) without
    /// copying the parent's page tables.  Tests on other Unixes force this
    /// policy through the explicit drivers.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    DetachedProcessGroup,
}

/// Child signal-mask policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SignalMaskPolicy {
    /// Clear the inherited mask in the child (GNU `unblock_child_signal`).
    Clear,
    /// Leave the child's inherited mask unchanged.
    #[allow(dead_code)]
    Inherit,
}

/// Signal hygiene applied to the child before exec.
#[cfg(unix)]
#[derive(Clone, Copy)]
struct ChildSignalPolicy {
    reset_to_default: &'static [libc::c_int],
    mask: SignalMaskPolicy,
}

#[cfg(unix)]
impl ChildSignalPolicy {
    fn gnu() -> Self {
        Self {
            reset_to_default: super::CHILD_DEFAULT_SIGNALS,
            mask: SignalMaskPolicy::Clear,
        }
    }
}

/// Typed launch requirements carried from preparation into the selected
/// driver.
struct LaunchPolicy {
    #[cfg(unix)]
    session: SessionPolicy,
    #[cfg(unix)]
    signals: ChildSignalPolicy,
}

impl LaunchPolicy {
    #[cfg(unix)]
    fn gnu(session: SessionPolicy) -> Self {
        Self {
            session,
            signals: ChildSignalPolicy::gnu(),
        }
    }

    #[cfg(not(unix))]
    fn platform_default() -> Self {
        Self {}
    }
}

/// Immutable spawn specification produced by `ChildCommand::prepare`.
struct PreparedSpawn {
    executable: PreparedExecutable,
    args: PreparedArgs,
    environment: PreparedEnvironment,
    cwd: Option<ChildCwd>,
    io: SpawnIo,
    policy: LaunchPolicy,
}

/// Exhaustive driver vocabulary.  The enum exists on every platform; only
/// variants implemented for the target are selectable at compile time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaunchDriver {
    #[cfg(unix)]
    PosixSpawn,
    #[cfg(unix)]
    Vfork,
    #[cfg(unix)]
    ForkExec,
    #[cfg(not(unix))]
    StdCommand,
}

#[cfg(unix)]
fn default_pipe_driver() -> LaunchDriver {
    if cfg!(all(target_os = "linux", target_env = "gnu")) {
        LaunchDriver::PosixSpawn
    } else if cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
        LaunchDriver::Vfork
    } else {
        LaunchDriver::ForkExec
    }
}

#[cfg(not(unix))]
fn default_pipe_driver() -> LaunchDriver {
    LaunchDriver::StdCommand
}

#[cfg(unix)]
fn default_session_policy(io: &SpawnIo) -> SessionPolicy {
    #[cfg(target_os = "macos")]
    if matches!(io, SpawnIo::Pipes(_)) && default_pipe_driver() == LaunchDriver::Vfork {
        return SessionPolicy::DetachedProcessGroup;
    }
    let _ = io;
    SessionPolicy::NewSession
}

fn validate_io(io: &SpawnIo) -> Result<(), SpawnError> {
    match io {
        SpawnIo::Pipes(_) => Ok(()),
        #[cfg(unix)]
        SpawnIo::Pty(pty) => validate_no_nul(pty.tty_path.as_os_str(), "PTY path"),
    }
}

/// A child to be spawned in its own session/process group, built with the
/// subset of the `std::process::Command` API the process layer uses.
///
/// A command spawns once: [`ChildCommand::spawn`] moves the configured
/// descriptors into the typed launch plan.
pub(crate) struct ChildCommand {
    program: OsString,
    args: Vec<OsString>,
    env: EnvironmentPlan,
    cwd: Option<PathBuf>,
    stdin: Option<ChildStdio>,
    stdout: Option<ChildStdio>,
    stderr: Option<ChildStdio>,
    #[cfg(test)]
    driver_override: Option<LaunchDriver>,
    #[cfg(all(test, unix))]
    session_override: Option<SessionPolicy>,
}

impl ChildCommand {
    pub(crate) fn new<S: AsRef<OsStr>>(program: S) -> Self {
        Self {
            program: program.as_ref().to_os_string(),
            args: Vec::new(),
            env: EnvironmentPlan::default(),
            cwd: None,
            stdin: None,
            stdout: None,
            stderr: None,
            #[cfg(test)]
            driver_override: None,
            #[cfg(all(test, unix))]
            session_override: None,
        }
    }

    pub(crate) fn arg<S: AsRef<OsStr>>(&mut self, arg: S) -> &mut Self {
        self.args.push(arg.as_ref().to_os_string());
        self
    }

    pub(crate) fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        for arg in args {
            self.arg(arg);
        }
        self
    }

    pub(crate) fn env<K: AsRef<OsStr>, V: AsRef<OsStr>>(&mut self, key: K, value: V) -> &mut Self {
        self.env.edit(
            key.as_ref().to_os_string(),
            Some(value.as_ref().to_os_string()),
        );
        self
    }

    pub(crate) fn env_remove<K: AsRef<OsStr>>(&mut self, key: K) -> &mut Self {
        self.env.edit(key.as_ref().to_os_string(), None);
        self
    }

    #[cfg(test)]
    pub(crate) fn env_clear(&mut self) -> &mut Self {
        self.env.clear();
        self
    }

    /// Give the child exactly `vars` (unique names), replacing the inherited
    /// environment and every earlier edit -- `env_clear` plus `envs`, without
    /// copying each variable into the edit map.
    pub(crate) fn set_exact_env(&mut self, vars: Arc<[(OsString, OsString)]>) -> &mut Self {
        self.env.set_exact(vars);
        self
    }

    pub(crate) fn current_dir<P: AsRef<Path>>(&mut self, dir: P) -> &mut Self {
        self.cwd = Some(dir.as_ref().to_path_buf());
        self
    }

    pub(crate) fn stdin<T: Into<ChildStdio>>(&mut self, stdio: T) -> &mut Self {
        self.stdin = Some(stdio.into());
        self
    }

    pub(crate) fn stdout<T: Into<ChildStdio>>(&mut self, stdio: T) -> &mut Self {
        self.stdout = Some(stdio.into());
        self
    }

    pub(crate) fn stderr<T: Into<ChildStdio>>(&mut self, stdio: T) -> &mut Self {
        self.stderr = Some(stdio.into());
        self
    }

    #[cfg(test)]
    fn force_driver(&mut self, driver: LaunchDriver) -> &mut Self {
        self.driver_override = Some(driver);
        self
    }

    #[cfg(all(test, unix))]
    fn force_session_policy(&mut self, policy: SessionPolicy) -> &mut Self {
        self.session_override = Some(policy);
        self
    }

    /// Spawn the child in its own session.  Unset descriptors are inherited,
    /// as with `std::process::Command::spawn`.
    pub(crate) fn spawn(&mut self) -> Result<SpawnedChild, SpawnError> {
        let io = SpawnIo::Pipes(PipeIo {
            stdin: self.stdin.take().unwrap_or(ChildStdio::Inherit),
            stdout: self.stdout.take().unwrap_or(ChildStdio::Inherit),
            stderr: self.stderr.take().unwrap_or(ChildStdio::Inherit),
        });
        self.spawn_with(io)
    }

    /// Spawn, wait, and collect the output.  Unset descriptors default the
    /// way `std::process::Command::output` defaults them: stdin closed,
    /// stdout and stderr captured.
    #[cfg(test)]
    pub(crate) fn output(&mut self) -> io::Result<Output> {
        let io = SpawnIo::Pipes(PipeIo {
            stdin: self.stdin.take().unwrap_or(ChildStdio::Null),
            stdout: self.stdout.take().unwrap_or(ChildStdio::Piped),
            stderr: self.stderr.take().unwrap_or(ChildStdio::Piped),
        });
        self.spawn_with(io)
            .map_err(io::Error::from)?
            .wait_with_output()
    }

    /// Spawn a pseudoterminal child.  The PTY path has its own typed layout
    /// and explicitly takes the fork driver, matching GNU's PTY fallback
    /// (`src/callproc.c:1458-1460,1527-1537`).
    #[cfg(unix)]
    pub(crate) fn spawn_pty(mut self, pty: PtySpawnIo) -> Result<SpawnedChild, SpawnError> {
        let io = SpawnIo::Pty(PtyIo {
            tty_path: pty.tty_path,
            rows: pty.rows,
            cols: pty.cols,
            stderr: pty.stderr,
        });
        self.spawn_with(io)
    }

    fn spawn_with(&mut self, io: SpawnIo) -> Result<SpawnedChild, SpawnError> {
        let prepared = self.prepare(io)?;
        #[cfg(test)]
        if let Some(driver) = self.driver_override {
            return prepared.launch_with_driver(driver);
        }
        prepared.launch()
    }

    fn prepare(&mut self, io: SpawnIo) -> Result<PreparedSpawn, SpawnError> {
        #[cfg(unix)]
        super::retain_child_exit_status().map_err(SpawnError::from)?;
        let program = std::mem::take(&mut self.program);
        let raw_args = std::mem::take(&mut self.args);
        let env = std::mem::replace(&mut self.env, EnvironmentPlan::Inherit);
        let raw_cwd = self.cwd.take();

        validate_no_nul(&program, "program")?;
        validate_io(&io)?;
        let environment = env.prepare()?;
        let cwd = raw_cwd.map(ChildCwd::new).transpose()?;
        let args = PreparedArgs::new(raw_args)?;
        let executable = prepare_executable(
            &program,
            &environment,
            cwd.as_ref().map(|cwd| cwd.0.as_path()),
        )?;

        #[cfg(unix)]
        let session = {
            #[cfg(test)]
            {
                self.session_override
                    .unwrap_or_else(|| default_session_policy(&io))
            }
            #[cfg(not(test))]
            {
                default_session_policy(&io)
            }
        };
        #[cfg(unix)]
        let policy = LaunchPolicy::gnu(session);
        #[cfg(not(unix))]
        let policy = LaunchPolicy::platform_default();
        let _ = &policy;

        Ok(PreparedSpawn {
            executable,
            args,
            environment,
            cwd,
            io,
            policy,
        })
    }

    /// Whether the default pipe driver on this platform avoids classic
    /// fork/page-copy launch (used by regression tests).
    #[cfg(test)]
    fn default_pipe_driver_for_test() -> LaunchDriver {
        default_pipe_driver()
    }
}

impl PreparedSpawn {
    fn launch(self) -> Result<SpawnedChild, SpawnError> {
        #[cfg(unix)]
        {
            UnixLaunch::new(self)?.launch_default()
        }
        #[cfg(not(unix))]
        {
            StdCommandPlan::new(self)?.spawn()
        }
    }

    #[cfg(test)]
    fn launch_with_driver(self, driver: LaunchDriver) -> Result<SpawnedChild, SpawnError> {
        #[cfg(unix)]
        {
            UnixLaunch::new(self)?.launch_with(driver)
        }
        #[cfg(not(unix))]
        {
            let _ = driver;
            StdCommandPlan::new(self)?.spawn()
        }
    }
}

#[cfg(unix)]
fn prepare_executable(
    program: &OsStr,
    environment: &PreparedEnvironment,
    cwd: Option<&Path>,
) -> Result<PreparedExecutable, SpawnError> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let argv0 = program.to_os_string();
    let base = match cwd {
        Some(cwd) => absolutize(cwd)?,
        None => std::env::current_dir().map_err(SpawnError::from)?,
    };
    let has_slash = program.as_bytes().contains(&b'/');

    let resolve_in_path = |path_env: &OsStr| -> Option<PathBuf> {
        for dir in std::env::split_paths(path_env) {
            let candidate = if dir.as_os_str().is_empty() {
                PathBuf::from(program)
            } else {
                dir.join(program)
            };
            let candidate = if candidate.is_absolute() {
                candidate
            } else {
                base.join(candidate)
            };
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
        None
    };

    let path = if has_slash {
        let requested = PathBuf::from(program);
        if requested.is_absolute() {
            requested
        } else {
            base.join(requested)
        }
    } else {
        let mut found = environment
            .lookup(OsStr::new("PATH"))
            .and_then(resolve_in_path);
        if found.is_none() {
            // Existing `posix_spawnp` fallback: when the child PATH does not
            // resolve the program, search the editor's PATH.
            let parent_path = std::env::var_os("PATH");
            found = parent_path
                .as_deref()
                .and_then(resolve_in_path)
                .or_else(|| resolve_in_path(OsStr::new("/bin:/usr/bin")));
        }
        match found {
            Some(path) => path,
            None => {
                return Err(SpawnError::ProgramNotFound { program: argv0 });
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

#[cfg(unix)]
fn absolutize(path: &Path) -> Result<PathBuf, SpawnError> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        Ok(std::env::current_dir()
            .map_err(SpawnError::from)?
            .join(path))
    }
}

#[cfg(unix)]
fn is_executable_file(candidate: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    if !candidate.is_file() {
        return false;
    }
    let Ok(c_path) = CString::new(candidate.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c_path` is a valid NUL-terminated C string.
    unsafe { libc::access(c_path.as_ptr(), libc::X_OK) == 0 }
}

#[cfg(not(unix))]
fn prepare_executable(
    program: &OsStr,
    _environment: &PreparedEnvironment,
    _cwd: Option<&Path>,
) -> Result<PreparedExecutable, SpawnError> {
    Ok(PreparedExecutable {
        program: program.to_os_string(),
    })
}

/// Unix launch data shared by all native drivers.  All strings and pointer
/// arrays are built in the parent before any child is created.
#[cfg(unix)]
struct UnixLaunch {
    exec: UnixExec,
    io: PreparedIo,
    policy: LaunchPolicy,
}

#[cfg(unix)]
struct UnixExec {
    program: std::ffi::CString,
    argv: CStringArray,
    envp: CStringArray,
    cwd: Option<std::ffi::CString>,
}

#[cfg(unix)]
struct CStringArray {
    _items: Vec<std::ffi::CString>,
    ptrs: Vec<*mut libc::c_char>,
}

#[cfg(unix)]
impl CStringArray {
    fn new(items: Vec<std::ffi::CString>) -> Self {
        let mut ptrs: Vec<*mut libc::c_char> =
            items.iter().map(|item| item.as_ptr().cast_mut()).collect();
        ptrs.push(std::ptr::null_mut());
        Self {
            _items: items,
            ptrs,
        }
    }

    fn as_ptr(&self) -> *const *mut libc::c_char {
        self.ptrs.as_ptr()
    }
}

#[cfg(unix)]
enum PreparedIo {
    Pipes(PipeSlots),
    Pty(PreparedPty),
}

#[cfg(unix)]
struct PipeSlots {
    stdin: Slot,
    stdout: Slot,
    stderr: Slot,
}

#[cfg(unix)]
impl PipeSlots {
    fn new(pipe: PipeIo) -> io::Result<Self> {
        Ok(Self {
            stdin: slot(pipe.stdin, true)?,
            stdout: slot(pipe.stdout, false)?,
            stderr: slot(pipe.stderr, false)?,
        })
    }

    fn raw_actions(&self) -> [RawAction; 3] {
        [
            self.stdin.action.into_raw(),
            self.stdout.action.into_raw(),
            self.stderr.action.into_raw(),
        ]
    }
}

#[cfg(unix)]
struct Slot {
    action: SlotAction,
    /// Keeps a dup source alive until the driver has consumed it.
    _child_end: Option<std::os::fd::OwnedFd>,
    parent_end: Option<File>,
}

#[cfg(unix)]
#[derive(Clone, Copy)]
enum SlotAction {
    Inherit,
    Null,
    Dup(std::os::fd::RawFd),
}

#[cfg(unix)]
impl SlotAction {
    fn into_raw(self) -> RawAction {
        match self {
            Self::Inherit => RawAction::Inherit,
            Self::Null => RawAction::Null,
            Self::Dup(fd) => RawAction::Dup(fd),
        }
    }
}

#[cfg(unix)]
#[derive(Clone, Copy)]
enum RawAction {
    Inherit,
    Null,
    Dup(std::os::fd::RawFd),
}

#[cfg(unix)]
struct PreparedPty {
    tty: std::ffi::CString,
    rows: u16,
    cols: u16,
    stderr: Option<File>,
}

#[cfg(unix)]
impl PreparedPty {
    fn new(pty: PtyIo) -> Result<Self, SpawnError> {
        use std::os::unix::ffi::OsStrExt;
        let tty = std::ffi::CString::new(pty.tty_path.as_os_str().as_bytes())
            .map_err(|_| SpawnError::InvalidInput { field: "PTY path" })?;
        Ok(Self {
            tty,
            rows: pty.rows,
            cols: pty.cols,
            stderr: pty.stderr,
        })
    }
}

#[cfg(unix)]
fn slot(stdio: ChildStdio, child_reads: bool) -> io::Result<Slot> {
    use std::os::fd::{AsRawFd, OwnedFd};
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
            let action = SlotAction::Dup(file.as_raw_fd());
            Slot {
                action,
                _child_end: Some(OwnedFd::from(file)),
                parent_end: None,
            }
        }
        ChildStdio::Piped => {
            let (read_end, write_end) = cloexec_pipe_above_stdio()?;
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

#[cfg(unix)]
fn cloexec_pipe_above_stdio() -> io::Result<(std::os::fd::OwnedFd, std::os::fd::OwnedFd)> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    let mut fds: [libc::c_int; 2] = [-1, -1];
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // SAFETY: `fds` is a valid two-element out array.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        // Darwin has no `pipe2`; create the pair and mark both ends
        // close-on-exec before any other thread can leak them into a child.
        // SAFETY: `fds` is a valid two-element out array.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        for fd in fds {
            // SAFETY: plain fcntl on the freshly opened descriptors.
            if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
                let error = io::Error::last_os_error();
                // SAFETY: both descriptors are owned here and must be closed
                // on the error path.
                unsafe {
                    libc::close(fds[0]);
                    libc::close(fds[1]);
                }
                return Err(error);
            }
        }
    }
    // SAFETY: the pipe call succeeded, so both descriptors are open and owned
    // by nothing else.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    let ensure = |fd: OwnedFd| -> io::Result<OwnedFd> {
        if fd.as_raw_fd() > libc::STDERR_FILENO {
            return Ok(fd);
        }
        // Move pipe ends out of the stdio range so later dup2 actions can
        // never clobber the pipe or exec-error channel.
        // SAFETY: `fd` is a valid open descriptor; F_DUPFD returns a new
        // owned descriptor at or above 3.
        let duplicated = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD, 3) };
        if duplicated == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `duplicated` is a fresh descriptor returned by fcntl.
        let duplicated = unsafe { OwnedFd::from_raw_fd(duplicated) };
        // SAFETY: mark the duplicated descriptor close-on-exec.
        if unsafe { libc::fcntl(duplicated.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            return Err(io::Error::last_os_error());
        }
        drop(fd);
        Ok(duplicated)
    };
    Ok((ensure(read)?, ensure(write)?))
}

#[cfg(unix)]
impl UnixLaunch {
    fn new(prepared: PreparedSpawn) -> Result<Self, SpawnError> {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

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
            SpawnIo::Pty(pty) => PreparedIo::Pty(PreparedPty::new(pty)?),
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
            return Err(SpawnError::Unsupported {
                feature: "pseudoterminal setup requires the fork driver",
            });
        }
        match driver {
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            LaunchDriver::PosixSpawn => LaunchPlan::PosixSpawn(PosixSpawnPlan::new(self)?).spawn(),
            #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
            LaunchDriver::PosixSpawn => Err(SpawnError::Unsupported {
                feature: "posix_spawn launch driver on this platform",
            }),
            #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
            LaunchDriver::Vfork => LaunchPlan::Vfork(VforkPlan::new(self)?).spawn(),
            #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
            LaunchDriver::Vfork => Err(SpawnError::Unsupported {
                feature: "vfork launch driver on this architecture",
            }),
            LaunchDriver::ForkExec => LaunchPlan::ForkExec(ForkExecPlan::new(self)?).spawn(),
        }
    }
}

/// Exhaustive driver plan: selecting the mechanism is one match, and each
/// variant carries only a plan that its driver can actually execute.
#[cfg(unix)]
enum LaunchPlan {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    PosixSpawn(PosixSpawnPlan),
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    Vfork(VforkPlan),
    ForkExec(ForkExecPlan),
}

#[cfg(unix)]
impl LaunchPlan {
    fn spawn(self) -> Result<SpawnedChild, SpawnError> {
        match self {
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            Self::PosixSpawn(plan) => plan.spawn(),
            #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
            Self::Vfork(plan) => plan.spawn(),
            Self::ForkExec(plan) => plan.spawn(),
        }
    }
}

#[cfg(all(unix, target_os = "linux", target_env = "gnu"))]
struct PosixSpawnPlan(UnixLaunch);

#[cfg(all(unix, target_os = "linux", target_env = "gnu"))]
impl PosixSpawnPlan {
    fn new(launch: UnixLaunch) -> Result<Self, SpawnError> {
        match launch.io {
            PreparedIo::Pipes(_) => {}
            PreparedIo::Pty(_) => {
                return Err(SpawnError::Unsupported {
                    feature: "posix_spawn cannot attach a pseudoterminal",
                });
            }
        }
        if launch.policy.session != SessionPolicy::NewSession {
            return Err(SpawnError::Unsupported {
                feature: "posix_spawn driver requires NewSession isolation",
            });
        }
        Ok(Self(launch))
    }

    fn spawn(self) -> Result<SpawnedChild, SpawnError> {
        posix::spawn(self.0)
    }
}

#[cfg(all(unix, any(target_arch = "x86_64", target_arch = "aarch64")))]
struct VforkPlan(UnixLaunch);

#[cfg(all(unix, any(target_arch = "x86_64", target_arch = "aarch64")))]
impl VforkPlan {
    fn new(launch: UnixLaunch) -> Result<Self, SpawnError> {
        match launch.io {
            PreparedIo::Pipes(_) => {}
            PreparedIo::Pty(_) => {
                return Err(SpawnError::Unsupported {
                    feature: "vfork pseudoterminal setup is not supported",
                });
            }
        }
        #[cfg(target_os = "macos")]
        if launch.policy.session == SessionPolicy::NewSession {
            return Err(SpawnError::Unsupported {
                feature: "Darwin vfork cannot create a new session; detach the controlling tty instead",
            });
        }
        Ok(Self(launch))
    }

    fn spawn(self) -> Result<SpawnedChild, SpawnError> {
        vfork::spawn(self.0)
    }
}

#[cfg(unix)]
struct ForkExecPlan(UnixLaunch);

#[cfg(unix)]
impl ForkExecPlan {
    fn new(launch: UnixLaunch) -> Result<Self, SpawnError> {
        Ok(Self(launch))
    }

    fn spawn(self) -> Result<SpawnedChild, SpawnError> {
        fork::spawn(self.0)
    }
}

/// Non-Unix fallback driver.  Windows keeps `Command`'s native process
/// creation (including `CREATE_NEW_PROCESS_GROUP`), but it is an explicit
/// plan variant rather than a hidden fallback inside the Unix path.
#[cfg(not(unix))]
struct StdCommandPlan(PreparedSpawn);

#[cfg(not(unix))]
impl StdCommandPlan {
    fn new(prepared: PreparedSpawn) -> Result<Self, SpawnError> {
        match prepared.io {
            SpawnIo::Pipes(_) => Ok(Self(prepared)),
        }
    }

    fn spawn(self) -> Result<SpawnedChild, SpawnError> {
        use std::process::Command;

        let PreparedSpawn {
            executable,
            args,
            environment,
            cwd,
            io,
            policy,
        } = self.0;
        let _ = policy;
        let SpawnIo::Pipes(PipeIo {
            stdin,
            stdout,
            stderr,
        }) = io;
        #[cfg(windows)]
        let program = neovm_value::system_vocab::file_names::unixtodos_filename_os(
            executable.program.as_os_str(),
        );
        #[cfg(not(windows))]
        let program = executable.program;
        let mut command = Command::new(program);
        command.args(&args.0);
        command.env_clear();
        for (name, value) in environment.as_slice() {
            command.env(name, value);
        }
        if let Some(cwd) = cwd {
            #[cfg(windows)]
            command.current_dir(
                neovm_value::system_vocab::file_names::swap_unix_slashes_to_dos_os(
                    cwd.0.as_os_str(),
                ),
            );
            #[cfg(not(windows))]
            command.current_dir(&cwd.0);
        }
        command.stdin(std_stdio(stdin));
        command.stdout(std_stdio(stdout));
        command.stderr(std_stdio(stderr));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            command.creation_flags(CREATE_NEW_PROCESS_GROUP);
        }
        let child = command.spawn().map_err(SpawnError::from)?;
        SpawnedChild::from_std(child).map_err(SpawnError::from)
    }
}

#[cfg(not(unix))]
fn std_stdio(stdio: ChildStdio) -> std::process::Stdio {
    match stdio {
        ChildStdio::Inherit => std::process::Stdio::inherit(),
        ChildStdio::Null => std::process::Stdio::null(),
        ChildStdio::Piped => std::process::Stdio::piped(),
        ChildStdio::File(file) => std::process::Stdio::from(file),
    }
}

/// Step yielded by [`SpawnedChildIo::wait_with_output_interruptible`] so the
/// evaluator keeps its QSBR pin active during `Attention` (`maybe_quit` / Lisp
/// heap reads / signal hooks) and suspends it strictly around `OsBlock`
/// (`libc::poll` / `waitpid`) (G6 / N1).
#[cfg(unix)]
pub(crate) enum InterruptibleWaitStep<'a> {
    Attention,
    OsBlock(&'a mut dyn FnMut()),
}

/// Child wait/kill IO for the evaluator-owned spawn state (peer ruling
/// 16:2xZ).  Declared and implemented in the system layer; the state type
/// lives in eval data and only its fields are read here.
pub(crate) trait SpawnedChildIo {
    fn wait(&mut self) -> io::Result<ExitStatus>;
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>>;
    fn kill(&mut self) -> io::Result<()>;
    #[cfg(unix)]
    fn wait_with_output_interruptible(
        self,
        step: impl FnMut(InterruptibleWaitStep<'_>) -> io::Result<()>,
    ) -> io::Result<Output>;
    #[cfg(any(test, not(unix)))]
    fn wait_with_output(self) -> io::Result<Output>;
}

impl SpawnedChildIo for SpawnedChild {
    fn wait(&mut self) -> io::Result<ExitStatus> {
        let result = match &mut self.wait {
            #[cfg(unix)]
            ChildWaitBackend::Reapable { status } => {
                if let Some(status) = status {
                    return Ok(*status);
                }
                unix_wait::wait_blocking(self.pid.as_u32())
                    .inspect(|collected| *status = Some(*collected))
            }
            ChildWaitBackend::Std(child) => child.wait(),
        };
        revoke_lost_child(self, &result);
        result
    }

    /// Non-blocking status probe. The Unix reaper also probes by PID directly
    /// for stop/continue detail; synchronous ownership stays on this handle.
    #[cfg_attr(unix, allow(dead_code))]
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let result = match &mut self.wait {
            #[cfg(unix)]
            ChildWaitBackend::Reapable { status } => {
                if status.is_some() {
                    return Ok(*status);
                }
                unix_wait::wait_nonblocking(self.pid.as_u32()).inspect(|collected| {
                    if collected.is_some() {
                        *status = *collected;
                    }
                })
            }
            ChildWaitBackend::Std(child) => child.try_wait(),
        };
        revoke_lost_child(self, &result);
        result
    }

    /// Force the child to exit.  Like `std::process::Child::kill`, a child
    /// that has already been reaped is left alone and `Ok(())` is returned.
    fn kill(&mut self) -> io::Result<()> {
        #[cfg(unix)]
        {
            // Retention was established BEFORE creation; opening a pidfd on
            // an ambiguously recycled PID afterward cannot restore ownership.
            // No other editor owner may reap this child or enable auto-reap
            // during its lifetime. Fail closed if that contract was broken.
            if !self.signal_authority.is_owned() || !super::child_exit_status_retained()? {
                self.signal_authority.revoke();
                return Err(io::Error::from_raw_os_error(libc::ECHILD));
            }
            if self.try_wait()?.is_some() {
                return Ok(());
            }
        }
        match &mut self.wait {
            #[cfg(unix)]
            ChildWaitBackend::Reapable { status } => {
                if status.is_some() {
                    return Ok(());
                }
                unix_wait::kill(self.pid.as_u32())
            }
            ChildWaitBackend::Std(child) => child.kill(),
        }
    }

    /// Synchronous evaluator-owned wait. Attention is serviced on that owner,
    /// never in the handler or a worker. On interruption/error this exact,
    /// unreaped child is killed and reaped before control unwinds into the host.
    #[cfg(unix)]
    fn wait_with_output_interruptible(
        mut self,
        mut step: impl FnMut(InterruptibleWaitStep<'_>) -> io::Result<()>,
    ) -> io::Result<Output> {
        drop(self.stdin.take());
        let result = (|| {
            let wake = crate::emacs_core::os_signal::install().self_pipe_read_fd();
            let (stdout, stderr) = drain_pipes_with_attention(
                self.stdout.take(),
                self.stderr.take(),
                wake,
                50,
                &mut step,
            )?;
            // The child can close both pipes before exiting, and even a child
            // that exits normally closes them a moment before it becomes
            // waitable. Do not then fall back to an uninterruptible waitpid,
            // but do wake on the exit itself: GNU blocks in waitpid
            // (sysdep.c get_child_status), and a fixed nap here charged every
            // synchronous call-process its full length.
            let mut exit = None;
            let mut nap = 1;
            let status = loop {
                step(InterruptibleWaitStep::Attention)?;
                if let Some(status) = self.try_wait()? {
                    break status;
                }
                let exit = exit.get_or_insert_with(|| exit_wake_fd(&self));
                let timeout = if exit.is_some() {
                    50
                } else {
                    let timeout = nap;
                    nap = (nap * 2).min(10);
                    timeout
                };
                wait_for_exit_or_wake(exit.as_ref(), wake, timeout, &mut step)?;
            };
            Ok(Output {
                status,
                stdout,
                stderr,
            })
        })();
        if result.is_err() && self.kill().is_ok() {
            let _ = step(InterruptibleWaitStep::OsBlock(&mut || {
                let _ = self.wait();
            }));
        }
        result
    }

    /// Close stdin, drain stdout and stderr to completion, then wait.
    #[cfg(any(test, not(unix)))]
    fn wait_with_output(mut self) -> io::Result<Output> {
        drop(self.stdin.take());
        let (stdout, stderr) = drain_pipes(self.stdout.take(), self.stderr.take())?;
        let status = self.wait()?;
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }
}

/// ECHILD revokes numeric signalling; it is not an exit status.
fn revoke_lost_child<T>(child: &mut SpawnedChild, result: &io::Result<T>) {
    #[cfg(unix)]
    if result
        .as_ref()
        .is_err_and(|error| error.raw_os_error() == Some(libc::ECHILD))
    {
        child.signal_authority.revoke();
    }
}

/// A descriptor that becomes readable when this child exits. Opened only
/// after a WNOHANG probe found the child unreaped, so the PID still names
/// it; `None` (no pidfd support, or ownership already lost) makes the
/// caller fall back to short naps.
#[cfg(target_os = "linux")]
fn exit_wake_fd(child: &SpawnedChild) -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;

    if !child.signal_authority.is_owned() {
        return None;
    }
    // SAFETY: pidfd_open has no pointer arguments.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, child.pid.as_u32() as libc::pid_t, 0) };
    // SAFETY: a non-negative return is a fresh descriptor owned here.
    (fd >= 0).then(|| unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as libc::c_int) })
}

#[cfg(all(unix, not(target_os = "linux")))]
fn exit_wake_fd(_child: &SpawnedChild) -> Option<std::os::fd::OwnedFd> {
    None
}

/// Read both output pipes to EOF without letting either fill and block the
/// child.  Unix multiplexes with `poll`; elsewhere a helper thread drains
/// stderr while this thread drains stdout.
#[cfg(all(unix, test))]
fn drain_pipes(stdout: Option<File>, stderr: Option<File>) -> io::Result<(Vec<u8>, Vec<u8>)> {
    drain_pipes_with_attention(stdout, stderr, None, -1, &mut |step| {
        if let InterruptibleWaitStep::OsBlock(block) = step {
            block();
        }
        Ok(())
    })
}

/// Multiplex all synchronous pipes and the evaluator's signal wake. A bounded
/// poll also services non-signal attention and the pipe-less wait case.
#[cfg(unix)]
fn drain_pipes_with_attention(
    stdout: Option<File>,
    stderr: Option<File>,
    wake: Option<libc::c_int>,
    timeout: libc::c_int,
    step: &mut impl FnMut(InterruptibleWaitStep<'_>) -> io::Result<()>,
) -> io::Result<(Vec<u8>, Vec<u8>)> {
    use std::os::fd::AsRawFd;
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut sources = [stdout.map(|f| (f, &mut out)), stderr.map(|f| (f, &mut err))];
    for (file, _) in sources.iter().flatten() {
        set_nonblocking(file.as_raw_fd())?;
    }
    while sources.iter().any(Option::is_some) {
        step(InterruptibleWaitStep::Attention)?;
        let mut fds: Vec<libc::pollfd> = sources
            .iter()
            .flatten()
            .map(|(file, _)| libc::pollfd {
                fd: file.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        if let Some(fd) = wake {
            fds.push(libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
        }
        let mut poll_rc = 0;
        let mut poll_err = None;
        step(InterruptibleWaitStep::OsBlock(&mut || {
            // SAFETY: initialized pollfd array with its exact length.
            poll_rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
            if poll_rc < 0 {
                poll_err = Some(io::Error::last_os_error());
            }
        }))?;
        if poll_rc < 0 {
            let error = poll_err.unwrap_or_else(io::Error::last_os_error);
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if let Some(fd) = wake
            && fds.iter().any(|p| p.fd == fd && p.revents != 0)
        {
            crate::emacs_core::os_signal::drain_wake_pipe(fd);
        }
        step(InterruptibleWaitStep::Attention)?;
        for source in &mut sources {
            if let Some((file, buffer)) = source
                && fds
                    .iter()
                    .any(|p| p.fd == file.as_raw_fd() && p.revents != 0)
                && read_available(file, buffer)?
            {
                *source = None;
            }
        }
    }
    Ok((out, err))
}

/// Block until the child's exit descriptor or the evaluator's signal wake is
/// readable, or `timeout` milliseconds pass. An interrupted poll returns so
/// the caller re-services attention.
#[cfg(unix)]
fn wait_for_exit_or_wake(
    exit: Option<&std::os::fd::OwnedFd>,
    wake: Option<libc::c_int>,
    timeout: libc::c_int,
    step: &mut impl FnMut(InterruptibleWaitStep<'_>) -> io::Result<()>,
) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let mut fds: Vec<libc::pollfd> = exit
        .map(AsRawFd::as_raw_fd)
        .into_iter()
        .chain(wake)
        .map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    let mut poll_rc = 0;
    let mut poll_err = None;
    step(InterruptibleWaitStep::OsBlock(&mut || {
        // SAFETY: initialized pollfd array with its exact length.
        poll_rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if poll_rc < 0 {
            poll_err = Some(io::Error::last_os_error());
        }
    }))?;
    if poll_rc < 0 {
        let error = poll_err.unwrap_or_else(io::Error::last_os_error);
        if error.kind() == io::ErrorKind::Interrupted {
            return Ok(());
        }
        return Err(error);
    }
    if let Some(fd) = wake
        && fds.iter().any(|p| p.fd == fd && p.revents != 0)
    {
        crate::emacs_core::os_signal::drain_wake_pipe(fd);
    }
    Ok(())
}

#[cfg(unix)]
fn set_nonblocking(fd: std::os::fd::RawFd) -> io::Result<()> {
    // SAFETY: plain `fcntl` calls on a descriptor this function's caller owns.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags == -1 {
            return Err(io::Error::last_os_error());
        }
        if libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Read what a non-blocking pipe has ready; `Ok(true)` at EOF.
#[cfg(unix)]
fn read_available(file: &mut File, buffer: &mut Vec<u8>) -> io::Result<bool> {
    use std::io::Read;

    let mut chunk = [0u8; 8192];
    // A continuously writing child must not starve evaluator attention.
    for _ in 0..64 {
        match file.read(&mut chunk) {
            Ok(0) => return Ok(true),
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

#[cfg(not(unix))]
fn drain_pipes(stdout: Option<File>, stderr: Option<File>) -> io::Result<(Vec<u8>, Vec<u8>)> {
    use std::io::Read;

    let stderr_reader = stderr.map(|mut stderr| {
        std::thread::spawn(move || {
            let mut err = Vec::new();
            stderr.read_to_end(&mut err).map(|_| err)
        })
    });
    let mut out = Vec::new();
    if let Some(mut stdout) = stdout {
        stdout.read_to_end(&mut out)?;
    }
    let err = match stderr_reader {
        Some(reader) => reader
            .join()
            .map_err(|_| io::Error::other("stderr reader thread panicked"))??,
        None => Vec::new(),
    };
    Ok((out, err))
}

/// POSIX `waitpid` ownership and signalling for native Unix children.
#[cfg(unix)]
mod unix_wait {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    pub(super) fn wait_blocking(pid: u32) -> io::Result<ExitStatus> {
        loop {
            let mut status: libc::c_int = 0;
            // SAFETY: `status` is a valid out-pointer for the duration of the call.
            let reaped = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, 0) };
            if reaped == -1 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            return Ok(ExitStatus::from_raw(status));
        }
    }

    pub(super) fn wait_nonblocking(pid: u32) -> io::Result<Option<ExitStatus>> {
        loop {
            let mut status: libc::c_int = 0;
            // SAFETY: as above; `WNOHANG` makes the call non-blocking.
            let reaped = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, libc::WNOHANG) };
            if reaped == -1 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            if reaped == 0 {
                return Ok(None);
            }
            return Ok(Some(ExitStatus::from_raw(status)));
        }
    }

    pub(super) fn kill(pid: u32) -> io::Result<()> {
        // SAFETY: plain syscall on a pid this handle owns and has not reaped.
        if unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

/// Child-side launch recipe shared by the `vfork` and `fork` drivers.  Every
/// pointer refers to data owned by the parent's `UnixLaunch` or the
/// stack-local setup value, both alive until the child has exec'd (or exited
/// through the error channel).
#[cfg(unix)]
struct RawChildSetup {
    program: *const libc::c_char,
    argv: *const *const libc::c_char,
    envp: *const *const libc::c_char,
    cwd: *const libc::c_char,
    stdio: RawStdio,
    session: RawSession,
    reset_signals: *const libc::c_int,
    reset_signal_count: usize,
    clear_signal_mask: bool,
    error_fd: libc::c_int,
}

#[cfg(unix)]
#[derive(Clone, Copy)]
enum RawSession {
    NewSession,
    DetachedGroup,
}

#[cfg(unix)]
#[derive(Clone, Copy)]
enum RawStdio {
    Pipes {
        actions: [RawAction; 3],
    },
    Pty {
        tty: *const libc::c_char,
        rows: u16,
        cols: u16,
        merge_stderr: bool,
        stderr_fd: libc::c_int,
    },
}

#[cfg(unix)]
impl RawChildSetup {
    fn new(launch: &UnixLaunch, error_fd: libc::c_int) -> Self {
        let stdio = match &launch.io {
            PreparedIo::Pipes(slots) => RawStdio::Pipes {
                actions: slots.raw_actions(),
            },
            PreparedIo::Pty(pty) => RawStdio::Pty {
                tty: pty.tty.as_ptr(),
                rows: pty.rows,
                cols: pty.cols,
                merge_stderr: pty.stderr.is_none(),
                stderr_fd: pty
                    .stderr
                    .as_ref()
                    .map(std::os::fd::AsRawFd::as_raw_fd)
                    .unwrap_or(-1),
            },
        };
        let session = match launch.policy.session {
            SessionPolicy::NewSession => RawSession::NewSession,
            SessionPolicy::DetachedProcessGroup => RawSession::DetachedGroup,
        };
        let signals = launch.policy.signals;
        Self {
            program: launch.exec.program.as_ptr(),
            argv: launch.exec.argv.as_ptr() as *const *const libc::c_char,
            envp: launch.exec.envp.as_ptr() as *const *const libc::c_char,
            cwd: launch
                .exec
                .cwd
                .as_ref()
                .map_or(std::ptr::null(), |cwd| cwd.as_ptr()),
            stdio,
            session,
            reset_signals: signals.reset_to_default.as_ptr(),
            reset_signal_count: signals.reset_to_default.len(),
            clear_signal_mask: matches!(signals.mask, SignalMaskPolicy::Clear),
            error_fd,
        }
    }
}

#[cfg(unix)]
fn current_errno() -> i32 {
    io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO)
}

/// Write the child's setup/exec errno to the parent's CLOEXEC pipe.  Runs in
/// the child context, so it uses only `write` and never allocates.
#[cfg(unix)]
fn report_child_error(fd: libc::c_int, errno: i32) {
    let bytes = errno.to_ne_bytes();
    let mut offset = 0;
    while offset < bytes.len() {
        // SAFETY: `fd` is the inherited error-pipe write end and `bytes` is a
        // valid buffer for the requested length.
        let wrote =
            unsafe { libc::write(fd, bytes[offset..].as_ptr().cast(), bytes.len() - offset) };
        if wrote > 0 {
            offset += wrote as usize;
        } else if wrote == -1 && current_errno() == libc::EINTR {
            continue;
        } else {
            break;
        }
    }
}

/// Parent-side read of the exec-error pipe: EOF means the child's `execve`
/// succeeded (the CLOEXEC write end closed); four bytes carry the errno.
#[cfg(unix)]
fn read_exec_error(fd: std::os::fd::OwnedFd) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    let mut bytes = [0u8; 4];
    let mut read = 0;
    while read < bytes.len() {
        // SAFETY: `fd` is a valid open descriptor and `bytes[read..]` is a
        // valid writable buffer for the requested length.
        let n = unsafe {
            libc::read(
                fd.as_raw_fd(),
                bytes[read..].as_mut_ptr().cast(),
                bytes.len() - read,
            )
        };
        if n == 0 {
            if read == 0 {
                return Ok(());
            }
            return Err(io::Error::other("short child exec error channel"));
        }
        if n < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        read += n as usize;
    }
    Err(io::Error::from_raw_os_error(i32::from_ne_bytes(bytes)))
}

#[cfg(unix)]
unsafe fn reap_failed_child(pid: libc::pid_t) {
    loop {
        let mut status: libc::c_int = 0;
        // SAFETY: `pid` is the child just created by this process and not
        // reaped elsewhere.
        let reaped = unsafe { libc::waitpid(pid, &mut status, 0) };
        if reaped == -1 && current_errno() == libc::EINTR {
            continue;
        }
        break;
    }
}

#[cfg(unix)]
fn finish_spawn(pid: libc::pid_t, io: PreparedIo) -> Result<SpawnedChild, SpawnError> {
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

#[cfg(unix)]
unsafe fn dissociate_controlling_tty() {
    // SAFETY: plain libc calls in the child; `/dev/tty` is NUL-terminated.
    let fd = unsafe { libc::open(c"/dev/tty".as_ptr(), libc::O_RDWR) };
    if fd >= 0 {
        // SAFETY: `fd` is an open descriptor; TIOCNOTTY takes no pointer.
        unsafe {
            libc::ioctl(fd, libc::TIOCNOTTY as _, 0);
            libc::close(fd);
        }
    }
    // GNU `child_setup` (`src/callproc.c:1289`) leads a new process group
    // even when Darwin's vfork refused `setsid`.
    // SAFETY: setpgid on the child's own pid; failure is ignored as in GNU.
    unsafe {
        libc::setpgid(0, 0);
    }
}

#[cfg(unix)]
unsafe fn apply_raw_action(target: libc::c_int, action: RawAction) -> Result<(), i32> {
    match action {
        RawAction::Inherit => Ok(()),
        RawAction::Null => {
            let flags = if target == libc::STDIN_FILENO {
                libc::O_RDONLY
            } else {
                libc::O_WRONLY
            };
            // SAFETY: plain open of the NUL-terminated null device.
            let fd = unsafe { libc::open(c"/dev/null".as_ptr(), flags) };
            if fd == -1 {
                return Err(current_errno());
            }
            if fd != target {
                // SAFETY: both descriptors are valid; dup2 closes any old
                // target and clears close-on-exec on the new target.
                if unsafe { libc::dup2(fd, target) } == -1 {
                    let errno = current_errno();
                    // SAFETY: close the newly opened temporary descriptor.
                    unsafe {
                        libc::close(fd);
                    }
                    return Err(errno);
                }
                // SAFETY: `fd` was opened by this child just above.
                unsafe {
                    libc::close(fd);
                }
            }
            Ok(())
        }
        RawAction::Dup(source) => {
            if source != target {
                // SAFETY: dup2 on descriptors inherited from the parent.
                if unsafe { libc::dup2(source, target) } == -1 {
                    return Err(current_errno());
                }
            }
            Ok(())
        }
    }
}

/// Child-side setup before execve.  Async-signal-safe only: no allocation,
/// no locks, no Rust destructors.  Errors are raw errnos returned to
/// `child_entry`, which reports them over the CLOEXEC error pipe.
#[cfg(unix)]
unsafe fn setup_child(setup: &RawChildSetup) -> Result<(), i32> {
    match setup.session {
        RawSession::NewSession => {
            // SAFETY: setsid has no pointer arguments.
            if unsafe { libc::setsid() } == -1 {
                return Err(current_errno());
            }
        }
        RawSession::DetachedGroup => {
            // SAFETY: child-context libc syscalls only.
            unsafe {
                dissociate_controlling_tty();
            }
        }
    }

    let signals: &[libc::c_int] = if setup.reset_signal_count == 0 {
        &[]
    } else {
        // SAFETY: the parent built this static slice and kept it alive across
        // the launch until exec/exit.
        unsafe { std::slice::from_raw_parts(setup.reset_signals, setup.reset_signal_count) }
    };
    // SAFETY: sigaction is a C POD struct; zero-init clears sa_flags.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = libc::SIG_DFL;
    // SAFETY: `action.sa_mask` is a writable sigset_t.
    if unsafe { libc::sigemptyset(&mut action.sa_mask) } != 0 {
        return Err(current_errno());
    }
    for &signal in signals {
        // SAFETY: initialized action; restoring default disposition in child.
        if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
            return Err(current_errno());
        }
    }
    if setup.clear_signal_mask {
        let mut empty = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
        // SAFETY: `empty` is a valid writable sigset_t.
        if unsafe { libc::sigemptyset(empty.as_mut_ptr()) } != 0 {
            return Err(current_errno());
        }
        // SAFETY: initialized empty signal set; clears the child's mask.
        if unsafe { libc::sigprocmask(libc::SIG_SETMASK, empty.as_ptr(), std::ptr::null_mut()) }
            != 0
        {
            return Err(current_errno());
        }
    }

    match setup.stdio {
        RawStdio::Pipes { actions } => {
            for (target, action) in [
                (libc::STDIN_FILENO, actions[0]),
                (libc::STDOUT_FILENO, actions[1]),
                (libc::STDERR_FILENO, actions[2]),
            ] {
                // SAFETY: raw fd actions prepared by the parent.
                unsafe {
                    apply_raw_action(target, action)?;
                }
            }
        }
        RawStdio::Pty {
            tty,
            rows,
            cols,
            merge_stderr,
            stderr_fd,
        } => {
            if stderr_fd >= 0 {
                // SAFETY: dup2 on descriptors inherited from the parent.
                if unsafe { libc::dup2(stderr_fd, libc::STDERR_FILENO) } == -1 {
                    return Err(current_errno());
                }
            }
            let tty = unsafe { std::ffi::CStr::from_ptr(tty) };
            // SAFETY: runs in the post-setsid/pre-exec child context with
            // prebuilt async-signal-safe inputs.
            if let Err(error) = unsafe {
                crate::emacs_core::process::sys::establish_pty_controlling_terminal(
                    tty,
                    merge_stderr,
                    rows,
                    cols,
                )
            } {
                return Err(error.raw_os_error().unwrap_or(libc::EIO));
            }
        }
    }

    if !setup.cwd.is_null() {
        // SAFETY: parent kept the NUL-terminated path alive.
        if unsafe { libc::chdir(setup.cwd) } == -1 {
            return Err(current_errno());
        }
    }
    Ok(())
}

#[cfg(unix)]
unsafe extern "C" fn child_entry(setup: *mut RawChildSetup) -> ! {
    // SAFETY: the parent passes a live pointer for the duration of the child's
    // pre-exec phase.
    let setup = unsafe { &*setup };
    // SAFETY: child context; only async-signal-safe syscalls below.
    if let Err(errno) = unsafe { setup_child(setup) } {
        report_child_error(setup.error_fd, errno);
        // SAFETY: `_exit` does not run Rust destructors/atexit handlers.
        unsafe { libc::_exit(127) };
    }
    // SAFETY: prebuilt NUL-terminated exec arguments.
    unsafe { libc::execve(setup.program, setup.argv, setup.envp) };
    let errno = current_errno();
    report_child_error(setup.error_fd, errno);
    // SAFETY: as above.
    unsafe { libc::_exit(127) };
}

/// Explicit fork driver: used for pseudoterminal children (GNU also uses
/// `fork` on Darwin for PTYs) and as the fallback where no lighter native
/// driver exists.
#[cfg(unix)]
mod fork {
    use super::*;
    use std::os::fd::AsRawFd;

    pub(super) fn spawn(launch: UnixLaunch) -> Result<SpawnedChild, SpawnError> {
        let (read_fd, write_fd) = cloexec_pipe_above_stdio()?;
        let setup = RawChildSetup::new(&launch, write_fd.as_raw_fd());
        // SAFETY: plain fork; no allocator or lock is used in the child before
        // exec/_exit.
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(io::Error::last_os_error().into());
        }
        if pid == 0 {
            // SAFETY: in the child; `child_entry` never returns.  Do not drop
            // any parent-owned values here (the child exits through execve or
            // `_exit`, so no Rust destructors run).
            unsafe { child_entry(&setup as *const RawChildSetup as *mut RawChildSetup) }
        }
        drop(write_fd);
        match read_exec_error(read_fd) {
            Ok(()) => finish_spawn(pid, launch.io),
            Err(error) => {
                // SAFETY: the failed child has written its errno and exited.
                unsafe { reap_failed_child(pid) };
                Err(error.into())
            }
        }
    }
}

#[cfg(all(unix, any(target_arch = "x86_64", target_arch = "aarch64")))]
mod vfork {
    use super::*;
    use std::os::fd::AsRawFd;

    const CHILD_STACK_SIZE: usize = 128 * 1024;

    // libc does not declare vfork on Darwin; our own extern declaration names
    // the same C symbol on every supported Unix.
    unsafe extern "C" {
        fn vfork() -> libc::pid_t;
    }

    #[cfg(target_arch = "x86_64")]
    #[unsafe(naked)]
    unsafe extern "C" fn vfork_switch_stack(
        stack_top: *mut u8,
        arg: *mut RawChildSetup,
    ) -> libc::pid_t {
        // Save the callee-saved registers we use before vfork, then switch
        // the child to its own stack before calling any Rust code.  The parent
        // resumes on the untouched original stack; shared stack frames can
        // never be clobbered by the vfork child.  The child entry is called
        // directly (not through a register) so CET/shadow-stack toolchains do
        // not need an endbr64 landing pad.
        core::arch::naked_asm!(
            "push rbx",
            "push r12",
            "push r13",
            "mov rbx, rdi",
            "mov r12, rsi",
            "call {vfork}",
            "test eax, eax",
            "jnz 2f",
            "mov rsp, rbx",
            "mov rdi, r12",
            "call {entry}",
            "ud2",
            "2:",
            "pop r13",
            "pop r12",
            "pop rbx",
            "ret",
            vfork = sym vfork,
            entry = sym child_entry,
        )
    }

    #[cfg(target_arch = "aarch64")]
    #[unsafe(naked)]
    unsafe extern "C" fn vfork_switch_stack(
        stack_top: *mut u8,
        arg: *mut RawChildSetup,
    ) -> libc::pid_t {
        core::arch::naked_asm!(
            "sub sp, sp, #32",
            "stp x19, x20, [sp, #0]",
            "stp x29, x30, [sp, #16]",
            "mov x19, x0",
            "mov x20, x1",
            "bl {vfork}",
            "cbnz x0, 2f",
            "mov sp, x19",
            "mov x0, x20",
            "bl {entry}",
            "brk #0",
            "2:",
            "ldp x29, x30, [sp, #16]",
            "ldp x19, x20, [sp, #0]",
            "add sp, sp, #32",
            "ret",
            vfork = sym vfork,
            entry = sym child_entry,
        )
    }

    pub(super) fn spawn(launch: UnixLaunch) -> Result<SpawnedChild, SpawnError> {
        let (read_fd, write_fd) = cloexec_pipe_above_stdio()?;
        let setup = RawChildSetup::new(&launch, write_fd.as_raw_fd());
        let mut child_stack = vec![0u8; CHILD_STACK_SIZE + 16];
        let stack_top = (child_stack.as_mut_ptr() as usize + child_stack.len()) & !15usize;
        // SAFETY: the child branch switches to `child_stack` before calling
        // Rust, and the setup/launch data stay alive in the parent (which is
        // suspended by vfork) until exec/_exit completes.
        let pid = unsafe {
            vfork_switch_stack(
                stack_top as *mut u8,
                &setup as *const RawChildSetup as *mut RawChildSetup,
            )
        };
        std::hint::black_box(&child_stack);
        drop(write_fd);
        if pid < 0 {
            return Err(io::Error::last_os_error().into());
        }
        match read_exec_error(read_fd) {
            Ok(()) => finish_spawn(pid, launch.io),
            Err(error) => {
                // SAFETY: the failed child has written its errno and exited.
                unsafe { reap_failed_child(pid) };
                Err(error.into())
            }
        }
    }
}

#[cfg(all(unix, target_os = "linux", target_env = "gnu"))]
mod posix {
    //! GNU `posix_spawn` driver for pipe children.

    use super::*;
    use std::os::fd::RawFd;

    struct FileActions(libc::posix_spawn_file_actions_t);

    impl FileActions {
        fn new() -> io::Result<Self> {
            let mut actions = std::mem::MaybeUninit::<libc::posix_spawn_file_actions_t>::uninit();
            // SAFETY: `init` fully initializes the out-pointer on success.
            check(unsafe { libc::posix_spawn_file_actions_init(actions.as_mut_ptr()) })?;
            // SAFETY: initialized just above.
            Ok(Self(unsafe { actions.assume_init() }))
        }

        fn apply(&mut self, target: RawFd, action: SlotAction) -> io::Result<()> {
            match action {
                SlotAction::Inherit => Ok(()),
                SlotAction::Null => {
                    let flags = if target == libc::STDIN_FILENO {
                        libc::O_RDONLY
                    } else {
                        libc::O_WRONLY
                    };
                    // SAFETY: `/dev/null` is NUL-terminated and `self.0` is
                    // an initialized actions object.
                    check(unsafe {
                        libc::posix_spawn_file_actions_addopen(
                            &mut self.0,
                            target,
                            c"/dev/null".as_ptr(),
                            flags,
                            0,
                        )
                    })
                }
                // SAFETY: plain FFI on an initialized actions object.
                SlotAction::Dup(source) => check(unsafe {
                    libc::posix_spawn_file_actions_adddup2(&mut self.0, source, target)
                }),
            }
        }

        fn chdir(&mut self, dir: &std::ffi::CString) -> io::Result<()> {
            // SAFETY: `dir` is a valid NUL-terminated C string that outlives
            // the spawn.
            check(unsafe { libc::posix_spawn_file_actions_addchdir_np(&mut self.0, dir.as_ptr()) })
        }
    }

    impl Drop for FileActions {
        fn drop(&mut self) {
            // SAFETY: initialized in `new`; destroyed exactly once here.
            unsafe {
                libc::posix_spawn_file_actions_destroy(&mut self.0);
            }
        }
    }

    struct Attributes(libc::posix_spawnattr_t);

    impl Attributes {
        fn from_policy(policy: &LaunchPolicy) -> io::Result<Self> {
            let mut attributes = std::mem::MaybeUninit::<libc::posix_spawnattr_t>::uninit();
            // SAFETY: `init` fully initializes the out-pointer on success.
            check(unsafe { libc::posix_spawnattr_init(attributes.as_mut_ptr()) })?;
            // SAFETY: initialized just above.
            let mut this = Self(unsafe { attributes.assume_init() });

            let mut flags: libc::c_int = 0;
            match policy.session {
                SessionPolicy::NewSession => flags |= libc::POSIX_SPAWN_SETSID as libc::c_int,
                SessionPolicy::DetachedProcessGroup => {}
            }
            let signals = policy.signals;
            if !signals.reset_to_default.is_empty() {
                flags |= libc::POSIX_SPAWN_SETSIGDEF;
            }
            if matches!(signals.mask, SignalMaskPolicy::Clear) {
                flags |= libc::POSIX_SPAWN_SETSIGMASK;
            }
            // SAFETY: FFI on an initialized attributes object.
            check(unsafe { libc::posix_spawnattr_setflags(&mut this.0, flags as libc::c_short) })?;

            let mut defaults = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
            let mut empty = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
            // SAFETY: sigemptyset/sigaddset initialize valid pointers.
            unsafe {
                libc::sigemptyset(defaults.as_mut_ptr());
                for &signal in signals.reset_to_default {
                    libc::sigaddset(defaults.as_mut_ptr(), signal);
                }
                libc::sigemptyset(empty.as_mut_ptr());
            }
            if flags & libc::POSIX_SPAWN_SETSIGDEF != 0 {
                // SAFETY: `defaults` initialized; attributes live here.
                check(unsafe {
                    libc::posix_spawnattr_setsigdefault(&mut this.0, defaults.as_ptr())
                })?;
            }
            if flags & libc::POSIX_SPAWN_SETSIGMASK != 0 {
                // SAFETY: `empty` initialized; sets the child's signal mask.
                check(unsafe { libc::posix_spawnattr_setsigmask(&mut this.0, empty.as_ptr()) })?;
            }
            Ok(this)
        }
    }

    impl Drop for Attributes {
        fn drop(&mut self) {
            // SAFETY: initialized in `from_policy`; destroyed exactly once.
            unsafe {
                libc::posix_spawnattr_destroy(&mut self.0);
            }
        }
    }

    fn check(code: libc::c_int) -> io::Result<()> {
        if code == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(code))
        }
    }

    pub(super) fn spawn(launch: UnixLaunch) -> Result<SpawnedChild, SpawnError> {
        let UnixLaunch { exec, io, policy } = launch;
        let PreparedIo::Pipes(slots) = &io else {
            return Err(SpawnError::Unsupported {
                feature: "posix_spawn cannot attach a pseudoterminal",
            });
        };
        let mut actions = FileActions::new().map_err(SpawnError::from)?;
        actions
            .apply(libc::STDIN_FILENO, slots.stdin.action)
            .map_err(SpawnError::from)?;
        actions
            .apply(libc::STDOUT_FILENO, slots.stdout.action)
            .map_err(SpawnError::from)?;
        actions
            .apply(libc::STDERR_FILENO, slots.stderr.action)
            .map_err(SpawnError::from)?;
        if let Some(cwd) = &exec.cwd {
            actions.chdir(cwd).map_err(SpawnError::from)?;
        }
        let attributes = Attributes::from_policy(&policy).map_err(SpawnError::from)?;

        let mut pid: libc::pid_t = 0;
        // SAFETY: every pointer refers to NUL-terminated strings or
        // NULL-terminated arrays that outlive the call; actions and attributes
        // are initialized; `exec.program` is an absolute resolved path.
        let code = unsafe {
            libc::posix_spawn(
                &mut pid,
                exec.program.as_ptr(),
                &actions.0,
                &attributes.0,
                exec.argv.as_ptr(),
                exec.envp.as_ptr(),
            )
        };
        check(code).map_err(SpawnError::from)?;
        drop(attributes);
        drop(actions);
        finish_spawn(pid, io)
    }
}

#[cfg(all(test, unix))]
#[path = "tests/spawn_test.rs"]
mod tests;

#[cfg(all(test, windows))]
#[path = "tests/windows_spawn_test.rs"]
mod windows_tests;
