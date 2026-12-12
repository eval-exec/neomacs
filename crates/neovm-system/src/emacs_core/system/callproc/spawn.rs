//! Child creation for pipe-stdio children -- GNU `emacs_spawn` (src/callproc.c).
//!
//! GNU prefers `posix_spawn` whenever the child needs no pseudoterminal:
//!
//! ```c
//! bool use_posix_spawn = pty_name == NULL;
//! ...
//! posix_spawnattr_setflags (attributes, POSIX_SPAWN_SETSID
//!                                       | POSIX_SPAWN_SETSIGDEF
//!                                       | POSIX_SPAWN_SETSIGMASK);
//! ```
//!
//! with `adddup2` for the three standard descriptors and `addchdir(_np)` for
//! the working directory.  Only pty children take the `vfork` path.
//!
//! `std::process::Command` cannot express `setsid` on stable Rust without a
//! `pre_exec` closure, and any `pre_exec` closure forces the classic `fork`
//! path: the parent copies its page tables (milliseconds for a large heap),
//! then blocks on the exec handshake while the child tears that copy down
//! again inside `execve`.  On the magit-status workload that was 3.5 ms in
//! `clone` plus 4.2 ms in the handshake per `git` spawn, 22 spawns per
//! refresh, against GNU's 0.9 ms round trip including `git` itself.
//! `posix_spawn` shares the address space until `exec` (`CLONE_VM |
//! CLONE_VFORK`) and costs tens of microseconds regardless of heap size.
//!
//! The platform split is resolved ONCE here.  glibc Linux takes the
//! `posix_spawn` engine; every other platform keeps `std::process::Command`
//! with the same session isolation applied by
//! [`super::isolate_child_command`].  Pseudoterminal children need post-fork
//! setup `posix_spawn` cannot express, so they take
//! [`ChildCommand::into_forking_command`] -- GNU's `vfork` fallback.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output};

use neovm_eval::emacs_core::eval::data::process_spawn::{ChildBackend, ChildStdio, SpawnedChild};

/// Environment edits with `std::process::Command` semantics: `env_clear`
/// drops the inherited environment and every earlier edit; later edits win.
#[derive(Default)]
struct ChildEnv {
    clear: bool,
    /// Set by [`ChildCommand::set_exact_env`]: the child starts from exactly
    /// these variables (the Lisp layer's resolved, de-duplicated list) rather
    /// than from nothing or the editor's own, and `edits` apply on top.
    base: Option<std::sync::Arc<[(OsString, OsString)]>>,
    edits: BTreeMap<OsString, Option<OsString>>,
}

impl ChildEnv {
    /// The variables themselves when they are an exact list with nothing
    /// applied on top -- the `call-process` shape -- so a spawn can hand them
    /// to the child as they are, in `process-environment` order.
    fn exact_without_edits(&self) -> Option<&[(OsString, OsString)]> {
        self.base.as_deref().filter(|_| self.edits.is_empty())
    }

    /// The child's complete environment, inherited unless cleared, with the
    /// recorded edits applied.
    fn materialize(&self) -> BTreeMap<OsString, OsString> {
        let mut env: BTreeMap<OsString, OsString> = if self.clear {
            BTreeMap::new()
        } else {
            std::env::vars_os().collect()
        };
        for (name, value) in self.base.iter().flat_map(|base| base.iter()) {
            env.insert(name.clone(), value.clone());
        }
        for (name, value) in &self.edits {
            match value {
                Some(value) => {
                    env.insert(name.clone(), value.clone());
                }
                None => {
                    env.remove(name);
                }
            }
        }
        env
    }

    fn apply_to_command(&self, command: &mut std::process::Command) {
        if self.clear {
            command.env_clear();
        }
        for (name, value) in self.base.iter().flat_map(|base| base.iter()) {
            command.env(name, value);
        }
        for (name, value) in &self.edits {
            match value {
                Some(value) => {
                    command.env(name, value);
                }
                None => {
                    command.env_remove(name);
                }
            }
        }
    }
}

/// A pipe-stdio child to be spawned in its own session, built with the
/// subset of the `std::process::Command` API the process layer uses.
///
/// A command spawns once: [`ChildCommand::spawn`] moves the configured
/// descriptors into the child.
pub(crate) struct ChildCommand {
    program: OsString,
    args: Vec<OsString>,
    env: ChildEnv,
    cwd: Option<PathBuf>,
    stdin: Option<ChildStdio>,
    stdout: Option<ChildStdio>,
    stderr: Option<ChildStdio>,
}

impl ChildCommand {
    pub(crate) fn new<S: AsRef<OsStr>>(program: S) -> Self {
        Self {
            program: program.as_ref().to_os_string(),
            args: Vec::new(),
            env: ChildEnv::default(),
            cwd: None,
            stdin: None,
            stdout: None,
            stderr: None,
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
        self.env.edits.insert(
            key.as_ref().to_os_string(),
            Some(value.as_ref().to_os_string()),
        );
        self
    }

    pub(crate) fn env_remove<K: AsRef<OsStr>>(&mut self, key: K) -> &mut Self {
        self.env.edits.insert(key.as_ref().to_os_string(), None);
        self
    }

    #[cfg(test)]
    pub(crate) fn env_clear(&mut self) -> &mut Self {
        self.env.clear = true;
        self.env.base = None;
        self.env.edits.clear();
        self
    }

    /// Give the child exactly `vars` (unique names), replacing the inherited
    /// environment and every earlier edit -- `env_clear` plus `envs`, without
    /// copying each variable into the edit map.
    pub(crate) fn set_exact_env(
        &mut self,
        vars: std::sync::Arc<[(OsString, OsString)]>,
    ) -> &mut Self {
        self.env.clear = true;
        self.env.base = Some(vars);
        self.env.edits.clear();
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

    /// Spawn the child in its own session.  Unset descriptors are inherited,
    /// as with `std::process::Command::spawn`.
    pub(crate) fn spawn(&mut self) -> io::Result<SpawnedChild> {
        let stdin = self.stdin.take().unwrap_or(ChildStdio::Inherit);
        let stdout = self.stdout.take().unwrap_or(ChildStdio::Inherit);
        let stderr = self.stderr.take().unwrap_or(ChildStdio::Inherit);
        self.spawn_with(stdin, stdout, stderr)
    }

    /// Spawn, wait, and collect the output.  Unset descriptors default the
    /// way `std::process::Command::output` defaults them: stdin closed,
    /// stdout and stderr captured.
    #[cfg(test)]
    pub(crate) fn output(&mut self) -> io::Result<Output> {
        let stdin = self.stdin.take().unwrap_or(ChildStdio::Null);
        let stdout = self.stdout.take().unwrap_or(ChildStdio::Piped);
        let stderr = self.stderr.take().unwrap_or(ChildStdio::Piped);
        self.spawn_with(stdin, stdout, stderr)?.wait_with_output()
    }

    /// The `posix_spawn` engine needs `POSIX_SPAWN_SETSID` (glibc 2.26) and
    /// `posix_spawn_file_actions_addchdir_np` (glibc 2.29).  GNU gates the
    /// same way (`USABLE_POSIX_SPAWN`).
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    fn spawn_with(
        &self,
        stdin: ChildStdio,
        stdout: ChildStdio,
        stderr: ChildStdio,
    ) -> io::Result<SpawnedChild> {
        super::retain_child_exit_status()?;
        posix::spawn(self, stdin, stdout, stderr)
    }

    /// Elsewhere the child forks through `std::process::Command`, with the
    /// same session isolation applied in the forked child.
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    fn spawn_with(
        &self,
        stdin: ChildStdio,
        stdout: ChildStdio,
        stderr: ChildStdio,
    ) -> io::Result<SpawnedChild> {
        #[cfg(unix)]
        super::retain_child_exit_status()?;
        let mut command = self.forking_command();
        command.stdin(std_stdio(stdin));
        command.stdout(std_stdio(stdout));
        command.stderr(std_stdio(stderr));
        command.spawn().map(SpawnedChild::from_std)
    }

    /// The same child as a `std::process::Command` that will `fork`, with
    /// the session isolation already installed.  For children that need
    /// post-fork setup `posix_spawn` cannot express (a pty as controlling
    /// terminal); GNU likewise falls back to `vfork` for pty children.
    pub(crate) fn into_forking_command(mut self) -> io::Result<std::process::Command> {
        #[cfg(unix)]
        super::retain_child_exit_status()?;
        let mut command = self.forking_command();
        if let Some(stdin) = self.stdin.take() {
            command.stdin(std_stdio(stdin));
        }
        if let Some(stdout) = self.stdout.take() {
            command.stdout(std_stdio(stdout));
        }
        if let Some(stderr) = self.stderr.take() {
            command.stderr(std_stdio(stderr));
        }
        Ok(command)
    }

    fn forking_command(&self) -> std::process::Command {
        // GNU `sys_spawnve` (`src/w32proc.c:2746-2756`) converts `cmdname` /
        // `argv[0]` with `unixtodos_filename` (swapping `/` -> `\` and
        // lower-casing a leading drive letter without stripping `\\?\`).
        // Without this, passing `c:/windows/system32/cmd.exe` causes `cmd.exe`
        // to parse `/c` inside `/cmd.exe` as a command switch.
        // GNU `create_child` (`src/w32proc.c:2134-2141`) separately converts
        // `/` -> `\` on `dir` without altering drive case or prefixes.
        #[cfg(windows)]
        let mut command = std::process::Command::new(
            neovm_value::system_vocab::file_names::unixtodos_filename_os(self.program.as_os_str()),
        );
        #[cfg(not(windows))]
        let mut command = std::process::Command::new(&self.program);
        command.args(&self.args);
        self.env.apply_to_command(&mut command);
        if let Some(dir) = &self.cwd {
            #[cfg(windows)]
            command.current_dir(
                neovm_value::system_vocab::file_names::swap_unix_slashes_to_dos_os(dir.as_os_str()),
            );
            #[cfg(not(windows))]
            command.current_dir(dir);
        }
        super::isolate_child_command(&mut command);
        command
    }

    /// Whether spawning goes through `posix_spawn` on this platform.
    #[cfg(test)]
    pub(crate) fn uses_posix_spawn() -> bool {
        cfg!(all(target_os = "linux", target_env = "gnu"))
    }
}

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
        let result = match &mut self.backend {
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            ChildBackend::Pid { status } => {
                if let Some(status) = status {
                    return Ok(*status);
                }
                posix::wait_blocking(self.pid).inspect(|collected| *status = Some(*collected))
            }
            ChildBackend::Std(child) => child.wait(),
        };
        revoke_lost_child(self, &result);
        result
    }

    /// Non-blocking status probe. The Unix reaper also probes by PID directly
    /// for stop/continue detail; synchronous ownership stays on this handle.
    #[cfg_attr(unix, allow(dead_code))]
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let result = match &mut self.backend {
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            ChildBackend::Pid { status } => {
                if status.is_some() {
                    return Ok(*status);
                }
                posix::wait_nonblocking(self.pid).inspect(|collected| {
                    if collected.is_some() {
                        *status = *collected;
                    }
                })
            }
            ChildBackend::Std(child) => child.try_wait(),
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
            if !self.signal_authority || !super::child_exit_status_retained()? {
                self.signal_authority = false;
                return Err(io::Error::from_raw_os_error(libc::ECHILD));
            }
            if self.try_wait()?.is_some() {
                return Ok(());
            }
        }
        match &mut self.backend {
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            ChildBackend::Pid { status } => {
                if status.is_some() {
                    return Ok(());
                }
                posix::kill(self.pid)
            }
            ChildBackend::Std(child) => child.kill(),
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
        if result.is_err() {
            if self.kill().is_ok() {
                let _ = step(InterruptibleWaitStep::OsBlock(&mut || {
                    let _ = self.wait();
                }));
            }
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
        child.signal_authority = false;
    }
}

/// A descriptor that becomes readable when this child exits. Opened only
/// after a WNOHANG probe found the child unreaped, so the PID still names
/// it; `None` (no pidfd support, or ownership already lost) makes the
/// caller fall back to short naps.
#[cfg(target_os = "linux")]
fn exit_wake_fd(child: &SpawnedChild) -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;

    if !child.signal_authority {
        return None;
    }
    // SAFETY: pidfd_open has no pointer arguments.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, child.pid as libc::pid_t, 0) };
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

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod posix {
    //! The `posix_spawn` engine and the pid-based waiting its children use.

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

    pub(super) fn spawn(
        command: &ChildCommand,
        stdin: ChildStdio,
        stdout: ChildStdio,
        stderr: ChildStdio,
    ) -> io::Result<SpawnedChild> {
        engine::spawn(command, stdin, stdout, stderr)
    }

    mod engine {
        use super::*;
        use std::ffi::CString;
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
        use std::os::unix::ffi::OsStrExt;

        /// What the child's descriptor becomes, plus the editor's end of a
        /// pipe when one was requested.
        struct Slot {
            action: SlotAction,
            /// Keeps a dup source alive until `posix_spawn` has consumed it.
            _child_end: Option<OwnedFd>,
            parent_end: Option<File>,
        }

        enum SlotAction {
            Inherit,
            Null,
            Dup(RawFd),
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
                ChildStdio::File(file) => Slot {
                    action: SlotAction::Dup(file.as_raw_fd()),
                    _child_end: Some(OwnedFd::from(file)),
                    parent_end: None,
                },
                ChildStdio::Piped => {
                    let (read_end, write_end) = cloexec_pipe()?;
                    let (child_end, parent_end) = if child_reads {
                        (read_end, write_end)
                    } else {
                        (write_end, read_end)
                    };
                    Slot {
                        action: SlotAction::Dup(child_end.as_raw_fd()),
                        _child_end: Some(child_end),
                        parent_end: Some(File::from(parent_end)),
                    }
                }
            })
        }

        fn cloexec_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
            let mut fds: [libc::c_int; 2] = [-1, -1];
            // SAFETY: `fds` is a valid two-element out array.
            if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `pipe2` succeeded, so both descriptors are open and owned
            // by nothing else.
            Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
        }

        fn c_string(value: &OsStr, what: &str) -> io::Result<CString> {
            CString::new(value.as_bytes()).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{what} contains an interior NUL byte"),
                )
            })
        }

        /// Owner of a `posix_spawn_file_actions_t`, destroyed on every exit.
        struct FileActions(libc::posix_spawn_file_actions_t);

        impl FileActions {
            fn new() -> io::Result<Self> {
                let mut actions =
                    std::mem::MaybeUninit::<libc::posix_spawn_file_actions_t>::uninit();
                // SAFETY: `init` fully initializes the out-pointer on success.
                check(unsafe { libc::posix_spawn_file_actions_init(actions.as_mut_ptr()) })?;
                // SAFETY: initialized just above.
                Ok(Self(unsafe { actions.assume_init() }))
            }

            fn apply(&mut self, target: RawFd, action: &SlotAction) -> io::Result<()> {
                match action {
                    SlotAction::Inherit => Ok(()),
                    SlotAction::Null => {
                        let flags = if target == libc::STDIN_FILENO {
                            libc::O_RDONLY
                        } else {
                            libc::O_WRONLY
                        };
                        // SAFETY: the path is a valid NUL-terminated C string.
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
                        libc::posix_spawn_file_actions_adddup2(&mut self.0, *source, target)
                    }),
                }
            }

            fn chdir(&mut self, dir: &CString) -> io::Result<()> {
                // SAFETY: `dir` is a valid NUL-terminated C string that outlives
                // the spawn.
                check(unsafe {
                    libc::posix_spawn_file_actions_addchdir_np(&mut self.0, dir.as_ptr())
                })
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

        /// Owner of a `posix_spawnattr_t` carrying GNU's attribute set.
        struct Attributes(libc::posix_spawnattr_t);

        impl Attributes {
            /// GNU `emacs_posix_spawn_init_attributes`: own session, default
            /// dispositions for the signals the editor ignores (SIGINT, SIGQUIT,
            /// SIGPIPE, SIGPROF), and an empty signal mask in the child.
            fn gnu() -> io::Result<Self> {
                let mut attributes = std::mem::MaybeUninit::<libc::posix_spawnattr_t>::uninit();
                // SAFETY: `init` fully initializes the out-pointer on success.
                check(unsafe { libc::posix_spawnattr_init(attributes.as_mut_ptr()) })?;
                // SAFETY: initialized just above.
                let mut this = Self(unsafe { attributes.assume_init() });
                let flags = libc::POSIX_SPAWN_SETSID as libc::c_int
                    | libc::POSIX_SPAWN_SETSIGDEF
                    | libc::POSIX_SPAWN_SETSIGMASK;
                // SAFETY: FFI on an initialized attributes object.
                check(unsafe {
                    libc::posix_spawnattr_setflags(&mut this.0, flags as libc::c_short)
                })?;

                let mut defaults = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
                let mut empty = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
                // SAFETY: `sigemptyset`/`sigaddset` initialize and edit the sets
                // through valid pointers; both sets are then fully initialized.
                unsafe {
                    libc::sigemptyset(defaults.as_mut_ptr());
                    for &signal in super::super::super::CHILD_DEFAULT_SIGNALS {
                        libc::sigaddset(defaults.as_mut_ptr(), signal);
                    }
                    libc::sigemptyset(empty.as_mut_ptr());
                    check(libc::posix_spawnattr_setsigdefault(
                        &mut this.0,
                        defaults.as_ptr(),
                    ))?;
                    check(libc::posix_spawnattr_setsigmask(
                        &mut this.0,
                        empty.as_ptr(),
                    ))?;
                }
                Ok(this)
            }
        }

        impl Drop for Attributes {
            fn drop(&mut self) {
                // SAFETY: initialized in `gnu`; destroyed exactly once here.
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

        /// `std::process::Command` resolves a bare program name against a
        /// `PATH` set *for the child* before falling back to the editor's own
        /// `PATH` (`execvp`).  Mirror that: search the child's `PATH` here;
        /// otherwise let `posix_spawnp` search the editor's.
        fn resolve_program(program: &OsStr, path: Option<&OsStr>) -> Option<PathBuf> {
            if program.as_bytes().contains(&b'/') {
                return None;
            }
            let path = path?;
            std::env::split_paths(path)
                .map(|dir| dir.join(program))
                .find(|candidate| is_executable_file(candidate))
        }

        fn is_executable_file(candidate: &Path) -> bool {
            let Ok(c_path) = CString::new(candidate.as_os_str().as_bytes()) else {
                return false;
            };
            // SAFETY: `c_path` is a valid NUL-terminated C string.
            candidate.is_file() && unsafe { libc::access(c_path.as_ptr(), libc::X_OK) } == 0
        }

        pub(super) fn spawn(
            command: &ChildCommand,
            stdin: ChildStdio,
            stdout: ChildStdio,
            stderr: ChildStdio,
        ) -> io::Result<SpawnedChild> {
            // The child's variables: the exact list itself when nothing was
            // edited on top of it (every `call-process`), else the
            // materialized map.
            let materialized;
            let vars: Vec<(&OsStr, &OsStr)> = match command.env.exact_without_edits() {
                Some(list) => list
                    .iter()
                    .map(|(name, value)| (name.as_os_str(), value.as_os_str()))
                    .collect(),
                None => {
                    materialized = command.env.materialize();
                    materialized
                        .iter()
                        .map(|(name, value)| (name.as_os_str(), value.as_os_str()))
                        .collect()
                }
            };
            let child_path = vars
                .iter()
                .find(|(name, _)| *name == OsStr::new("PATH"))
                .map(|(_, value)| *value);
            let resolved = resolve_program(&command.program, child_path);
            let search_path = resolved.is_none();
            let file = c_string(
                resolved
                    .as_deref()
                    .map_or(command.program.as_os_str(), Path::as_os_str),
                "program",
            )?;
            let argv: Vec<CString> = std::iter::once(c_string(&command.program, "program"))
                .chain(command.args.iter().map(|arg| c_string(arg, "argument")))
                .collect::<io::Result<_>>()?;
            let envp: Vec<CString> = vars
                .iter()
                .map(|(name, value)| {
                    // `NAME=VALUE` plus the NUL `CString` appends, sized once:
                    // growing an exact `to_vec` for `=`, the value and the
                    // NUL reallocated up to three times per variable, per
                    // spawn.
                    let (name, value) = (name.as_bytes(), value.as_bytes());
                    let mut entry = Vec::with_capacity(name.len() + value.len() + 2);
                    entry.extend_from_slice(name);
                    entry.push(b'=');
                    entry.extend_from_slice(value);
                    CString::new(entry).map_err(|_| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "environment entry contains an interior NUL byte",
                        )
                    })
                })
                .collect::<io::Result<_>>()?;
            let cwd = command
                .cwd
                .as_deref()
                .map(|dir| c_string(dir.as_os_str(), "working directory"))
                .transpose()?;

            let mut stdin = slot(stdin, true)?;
            let mut stdout = slot(stdout, false)?;
            let mut stderr = slot(stderr, false)?;

            let mut actions = FileActions::new()?;
            actions.apply(libc::STDIN_FILENO, &stdin.action)?;
            actions.apply(libc::STDOUT_FILENO, &stdout.action)?;
            actions.apply(libc::STDERR_FILENO, &stderr.action)?;
            if let Some(cwd) = &cwd {
                actions.chdir(cwd)?;
            }
            let attributes = Attributes::gnu()?;

            let mut argv_ptrs: Vec<*mut libc::c_char> =
                argv.iter().map(|arg| arg.as_ptr().cast_mut()).collect();
            argv_ptrs.push(std::ptr::null_mut());
            let mut envp_ptrs: Vec<*mut libc::c_char> =
                envp.iter().map(|entry| entry.as_ptr().cast_mut()).collect();
            envp_ptrs.push(std::ptr::null_mut());

            let mut pid: libc::pid_t = 0;
            // SAFETY: every pointer refers to a NUL-terminated string or a
            // NULL-terminated array that outlives the call; the actions and
            // attributes are initialized; `pid` is a valid out-pointer.
            let code = unsafe {
                if search_path {
                    libc::posix_spawnp(
                        &mut pid,
                        file.as_ptr(),
                        &actions.0,
                        &attributes.0,
                        argv_ptrs.as_ptr(),
                        envp_ptrs.as_ptr(),
                    )
                } else {
                    libc::posix_spawn(
                        &mut pid,
                        file.as_ptr(),
                        &actions.0,
                        &attributes.0,
                        argv_ptrs.as_ptr(),
                        envp_ptrs.as_ptr(),
                    )
                }
            };
            check(code)?;

            Ok(SpawnedChild {
                pid: pid as u32,
                stdin: stdin
                    .parent_end
                    .take()
                    .map(neovm_eval::emacs_core::eval::data::process_state::PollRegistration::new),
                stdin_nonblocking: false,
                stdout: stdout.parent_end.take(),
                stderr: stderr.parent_end.take(),
                backend: ChildBackend::Pid { status: None },
                signal_authority: true,
            })
        }
    }
}

#[cfg(all(test, unix))]
#[path = "tests/spawn_test.rs"]
mod tests;

#[cfg(all(test, windows))]
#[path = "tests/windows_spawn_test.rs"]
mod windows_tests;
