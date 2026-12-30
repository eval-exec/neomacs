//! Non-Unix (`std::process::Command`) child-launch backend.
//!
//! Windows keeps `Command`'s native process creation (including
//! `CreateProcess`/PATHEXT search and `CREATE_NEW_PROCESS_GROUP`), modeled as
//! an explicit backend rather than inline `#[cfg(not(unix))]` branches inside
//! the portable spawn pipeline.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, ExitStatus, Output, Stdio};

use neovm_eval::emacs_core::eval::data::process_spawn::{
    ChildStdio, ChildWaitBackend, SpawnedChild,
};

use super::{PipeIo, PreparedEnvironment, PreparedSpawn, SpawnError, SpawnIo, SpawnedChildIo};

/// Uninhabited platform error marker: non-Unix launch errors are always
/// `SpawnError::InvalidInput` or `SpawnError::Os`.
#[derive(Debug)]
pub(crate) enum PlatformSpawnError {}

impl PlatformSpawnError {
    pub(super) fn into_io_error(self) -> io::Error {
        match self {}
    }
}

impl std::fmt::Display for PlatformSpawnError {
    fn fmt(&self, _f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {}
    }
}

std::cfg_select! {
    windows => {
        pub(super) fn os_str_contains_nul(value: &OsStr) -> bool {
            use std::os::windows::ffi::OsStrExt;
            value.encode_wide().any(|unit| unit == 0)
        }

        fn build_command(program: OsString, cwd: Option<&Path>) -> Command {
            use std::os::windows::process::CommandExt;

            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

            let program = neovm_value::system_vocab::file_names::unixtodos_filename_os(
                program.as_os_str(),
            );
            let mut command = Command::new(program);
            if let Some(cwd) = cwd {
                command.current_dir(
                    neovm_value::system_vocab::file_names::swap_unix_slashes_to_dos_os(
                        cwd.as_os_str(),
                    ),
                );
            }
            command.creation_flags(CREATE_NEW_PROCESS_GROUP);
            command
        }
    }
    _ => {
        pub(super) fn os_str_contains_nul(value: &OsStr) -> bool {
            value.to_string_lossy().contains('\0')
        }

        fn build_command(program: OsString, cwd: Option<&Path>) -> Command {
            let mut command = Command::new(program);
            if let Some(cwd) = cwd {
                command.current_dir(cwd);
            }
            command
        }
    }
}

pub(super) fn before_prepare() -> Result<(), SpawnError> {
    Ok(())
}

/// On non-Unix platforms `std::process::Command` preserves native executable
/// search (Windows `CreateProcess`/PATHEXT rules), so the program is carried
/// verbatim into [`StdCommandPlan`].
pub(super) struct PreparedExecutable {
    program: OsString,
}

pub(super) fn prepare_executable(
    program: &OsStr,
    _environment: &PreparedEnvironment,
    _cwd: Option<&Path>,
) -> Result<PreparedExecutable, SpawnError> {
    Ok(PreparedExecutable {
        program: program.to_os_string(),
    })
}

/// Uninhabited platform IO marker: non-Unix platforms only support pipe spawns.
pub(super) enum PlatformIo {}

pub(super) fn validate_platform_io(io: &PlatformIo) -> Result<(), SpawnError> {
    match *io {}
}

/// Non-Unix launch policy (no POSIX session/signal policy required).
pub(super) struct LaunchPolicy;

impl LaunchPolicy {
    pub(super) fn platform_default() -> Self {
        Self
    }
}

pub(super) fn launch(prepared: PreparedSpawn) -> Result<SpawnedChild, SpawnError> {
    StdCommandPlan::new(prepared).spawn()
}

struct StdCommandPlan {
    executable: PreparedExecutable,
    args: super::PreparedArgs,
    environment: PreparedEnvironment,
    cwd: Option<super::ChildCwd>,
    pipes: PipeIo,
}

impl StdCommandPlan {
    fn new(prepared: PreparedSpawn) -> Self {
        let PreparedSpawn {
            executable,
            args,
            environment,
            cwd,
            io,
            policy: LaunchPolicy,
        } = prepared;
        let pipes = match io {
            SpawnIo::Pipes(pipes) => pipes,
            SpawnIo::Platform(never) => match never {},
        };
        Self {
            executable,
            args,
            environment,
            cwd,
            pipes,
        }
    }

    fn spawn(self) -> Result<SpawnedChild, SpawnError> {
        let Self {
            executable,
            args,
            environment,
            cwd,
            pipes:
                PipeIo {
                    stdin,
                    stdout,
                    stderr,
                },
        } = self;

        let mut command =
            build_command(executable.program, cwd.as_ref().map(|cwd| cwd.0.as_path()));
        command.args(&args.0);
        command.env_clear();
        for (name, value) in environment.as_slice() {
            command.env(name, value);
        }
        command.stdin(std_stdio(stdin));
        command.stdout(std_stdio(stdout));
        command.stderr(std_stdio(stderr));
        let child = command.spawn().map_err(SpawnError::from)?;
        SpawnedChild::from_std(child).map_err(SpawnError::from)
    }
}

fn std_stdio(stdio: ChildStdio) -> Stdio {
    match stdio {
        ChildStdio::Inherit => Stdio::inherit(),
        ChildStdio::Null => Stdio::null(),
        ChildStdio::Piped => Stdio::piped(),
        ChildStdio::File(file) => Stdio::from(file),
    }
}

impl SpawnedChildIo for SpawnedChild {
    fn wait(&mut self) -> io::Result<ExitStatus> {
        let ChildWaitBackend::Std(std_child) = &mut self.wait;
        std_child.wait()
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let ChildWaitBackend::Std(std_child) = &mut self.wait;
        std_child.try_wait()
    }

    fn kill(&mut self) -> io::Result<()> {
        let ChildWaitBackend::Std(std_child) = &mut self.wait;
        std_child.kill()
    }

    fn wait_with_output(
        mut self,
        token: &neovm_eval::emacs_core::eval::ReclaimSuspendedToken,
    ) -> io::Result<Output> {
        drop(self.stdin.take());
        let (stdout, stderr) = drain_pipes(token, self.stdout.take(), self.stderr.take())?;
        let status = self.wait()?;
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }
}

/// Drain stdout and stderr concurrently using a helper thread for stderr so
/// neither pipe buffer fills and deadlocks the child.
fn drain_pipes(
    token: &neovm_eval::emacs_core::eval::ReclaimSuspendedToken,
    stdout: Option<File>,
    stderr: Option<File>,
) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let stderr_reader = stderr.map(|mut stderr| {
        std::thread::spawn(move || {
            let mut err = Vec::new();
            stderr.read_to_end(&mut err).map(|_| err)
        })
    });
    let mut out = Vec::new();
    if let Some(mut stdout) = stdout {
        token.read_to_end(&mut stdout, &mut out)?;
    }
    let err = match stderr_reader {
        Some(reader) => token
            .join_thread(reader)
            .map_err(|_| io::Error::other("stderr reader thread panicked"))??,
        None => Vec::new(),
    };
    Ok((out, err))
}
