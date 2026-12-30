//! Typed child creation for pipe and pseudoterminal children.
//!
//! GNU `emacs_spawn` (`src/callproc.c:36-46, 1458-1505`) prefers
//! `posix_spawn` whenever the child needs no pseudoterminal and the platform
//! provides `POSIX_SPAWN_SETSID` plus `posix_spawn_file_actions_addchdir(_np)`
//! (`USABLE_POSIX_SPAWN`).  Both Linux glibc (2.29+) and macOS (10.15+, where
//! `<sys/spawn.h>` defines `POSIX_SPAWN_SETSID` and `<spawn.h>` provides
//! `posix_spawn_file_actions_addchdir_np`) satisfy that contract and run
//! `USABLE_POSIX_SPAWN == 1` in GNU Emacs 31.1.  Pseudoterminal children need
//! post-fork controlling-terminal/termios setup that `posix_spawn` cannot
//! express, so they take the explicit fork driver (`src/callproc.c:1527-1537`).
//!
//! This module mirrors that split as a typed pipeline:
//!
//! `ChildCommand` (mutable builder)
//!   -> `PreparedSpawn` (validated executable, arguments, environment, cwd,
//!      typed `SpawnIo`, platform `LaunchPolicy`)
//!   -> platform backend (`unix::{posix, fork}` or `std_command`)
//!   -> the selected driver.
//!
//! `std::process::Command` with a `pre_exec` closure forces the classic
//! `fork` path: the parent copies its page tables, then blocks while the
//! child tears the copy down in `execve`.  On macOS (where `vfork` is
//! deprecated and behaves identically to `fork` since macOS 12.0), that cost
//! grows with the session's VM mappings and made `call-process` degrade over
//! a session's lifetime (issue #1030).  A typed launch plan prevents that
//! fallback from returning: `pre_exec` is not part of the builder or plan,
//! every pipe child on Linux glibc and macOS goes through `posix_spawn` in
//! its own session, and every directory, environment, signal, and descriptor
//! decision is prepared in the parent before the child is created.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output};
use std::sync::Arc;

use neovm_eval::emacs_core::eval::data::process_spawn::{ChildStdio, SpawnedChild};

std::cfg_select! {
    unix => {
        mod unix;
        use unix as sys;
        pub(crate) use unix::{InterruptibleWaitStep, PtySpawnIo};
        #[cfg(test)]
        use unix::{LaunchDriver, prepare_executable_with_current_dir};
        #[cfg(all(test, target_os = "linux"))]
        use unix::exit_wake_fd;
    }
    _ => {
        mod std_command;
        use std_command as sys;
    }
}

/// Typed spawn failure.  Callers that must translate an OS errno (for
/// example the PTY exec-diagnostic path) can ask for it explicitly without
/// stringifying the error first.
#[derive(Debug)]
pub(crate) enum SpawnError {
    /// A validated string field contained an interior NUL byte.
    InvalidInput { field: &'static str },
    /// An OS call failed before the child was launched.
    Os(io::Error),
    /// Platform-specific launch failure (uninhabited on non-Unix).
    Platform(sys::PlatformSpawnError),
}

impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidInput { field } => write!(f, "{field} contains an interior NUL byte"),
            Self::Os(error) => error.fmt(f),
            Self::Platform(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for SpawnError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Os(error) => Some(error),
            Self::InvalidInput { .. } | Self::Platform(_) => None,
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
            SpawnError::InvalidInput { field } => io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{field} contains an interior NUL byte"),
            ),
            SpawnError::Os(error) => error,
            SpawnError::Platform(error) => error.into_io_error(),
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

    #[cfg(all(test, unix))]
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

    #[cfg(unix)]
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
    if sys::os_str_contains_nul(value) {
        Err(SpawnError::InvalidInput { field })
    } else {
        Ok(())
    }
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

/// Typed descriptor layout: pipes and platform-specific child shapes
/// (such as Unix pseudoterminals) cannot be combined through a late
/// fork-command downgrade.  On non-Unix platforms `sys::PlatformIo` is
/// uninhabited, so only `Pipes` can be constructed.
enum SpawnIo {
    Pipes(PipeIo),
    Platform(sys::PlatformIo),
}

struct PipeIo {
    stdin: ChildStdio,
    stdout: ChildStdio,
    stderr: ChildStdio,
}

fn validate_io(io: &SpawnIo) -> Result<(), SpawnError> {
    match io {
        SpawnIo::Pipes(_) => Ok(()),
        SpawnIo::Platform(platform_io) => sys::validate_platform_io(platform_io),
    }
}

/// Immutable spawn specification produced by [`ChildCommand::prepare`].
struct PreparedSpawn {
    executable: sys::PreparedExecutable,
    args: PreparedArgs,
    environment: PreparedEnvironment,
    cwd: Option<ChildCwd>,
    io: SpawnIo,
    policy: sys::LaunchPolicy,
}

impl PreparedSpawn {
    fn launch(self) -> Result<SpawnedChild, SpawnError> {
        sys::launch(self)
    }

    #[cfg(all(test, unix))]
    fn launch_with_driver(self, driver: LaunchDriver) -> Result<SpawnedChild, SpawnError> {
        unix::launch_with_driver(self, driver)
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
    #[cfg(all(test, unix))]
    driver_override: Option<LaunchDriver>,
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
            #[cfg(all(test, unix))]
            driver_override: None,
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

    #[cfg(all(test, unix))]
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

    #[cfg(all(test, unix))]
    fn force_driver(&mut self, driver: LaunchDriver) -> &mut Self {
        self.driver_override = Some(driver);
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
    #[cfg(all(test, unix))]
    pub(crate) fn output(&mut self) -> io::Result<Output> {
        let io = SpawnIo::Pipes(PipeIo {
            stdin: self.stdin.take().unwrap_or(ChildStdio::Null),
            stdout: self.stdout.take().unwrap_or(ChildStdio::Piped),
            stderr: self.stderr.take().unwrap_or(ChildStdio::Piped),
        });
        let child = self.spawn_with(io).map_err(io::Error::from)?;
        neovm_eval::emacs_core::eval::ReclaimSuspendedToken::with_for_test(|token| {
            child.wait_with_output(token)
        })
    }

    fn spawn_with(&mut self, io: SpawnIo) -> Result<SpawnedChild, SpawnError> {
        let prepared = self.prepare(io)?;
        #[cfg(all(test, unix))]
        if let Some(driver) = self.driver_override {
            return prepared.launch_with_driver(driver);
        }
        prepared.launch()
    }

    fn prepare(&mut self, io: SpawnIo) -> Result<PreparedSpawn, SpawnError> {
        sys::before_prepare()?;
        let program = std::mem::take(&mut self.program);
        let raw_args = std::mem::take(&mut self.args);
        let env = std::mem::replace(&mut self.env, EnvironmentPlan::Inherit);
        let raw_cwd = self.cwd.take();

        validate_no_nul(&program, "program")?;
        validate_io(&io)?;
        let environment = env.prepare()?;
        let cwd = raw_cwd.map(ChildCwd::new).transpose()?;
        let args = PreparedArgs::new(raw_args)?;
        let executable = sys::prepare_executable(
            &program,
            &environment,
            cwd.as_ref().map(|cwd| cwd.0.as_path()),
        )?;

        Ok(PreparedSpawn {
            executable,
            args,
            environment,
            cwd,
            io,
            policy: sys::LaunchPolicy::platform_default(),
        })
    }

    /// Whether the default pipe driver on this platform avoids classic
    /// fork/page-copy launch (used by regression tests).
    #[cfg(all(test, unix))]
    fn default_pipe_driver_for_test() -> LaunchDriver {
        unix::default_pipe_driver()
    }
}

/// Child wait/kill IO for the evaluator-owned spawn state (peer ruling
/// 16:2xZ).  Declared in the portable spawn module and implemented per
/// platform in `unix::wait` and `std_command`; the state type lives in eval
/// data and only its fields are read here.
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
    fn wait_with_output(
        self,
        token: &neovm_eval::emacs_core::eval::ReclaimSuspendedToken,
    ) -> io::Result<Output>;
}

#[cfg(all(test, unix))]
#[path = "../tests/spawn_test.rs"]
mod tests;

#[cfg(all(test, windows))]
#[path = "../tests/windows_spawn_test.rs"]
mod windows_tests;
