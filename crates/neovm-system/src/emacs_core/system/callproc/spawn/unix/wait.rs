//! POSIX `waitpid` ownership, signalling, and interruptible pipe draining
//! for native Unix children.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::process::ExitStatusExt;
use std::process::{ExitStatus, Output};

use neovm_eval::emacs_core::eval::ReclaimSuspendedToken;
use neovm_eval::emacs_core::eval::data::process_spawn::{ChildWaitBackend, SpawnedChild};

use super::super::SpawnedChildIo;

/// Step yielded by [`SpawnedChildIo::wait_with_output_interruptible`]
/// so the evaluator keeps its QSBR pin active during `Attention` (`maybe_quit` /
/// Lisp heap reads / signal hooks) and suspends it strictly around `OsBlock`
/// (`libc::poll` / `waitpid`) (G6 / N1).
pub(crate) enum InterruptibleWaitStep<'a> {
    Attention,
    OsBlock(&'a mut dyn FnMut(&ReclaimSuspendedToken)),
}

impl SpawnedChildIo for SpawnedChild {
    fn wait(&mut self) -> io::Result<ExitStatus> {
        let result = match &mut self.wait {
            ChildWaitBackend::Reapable { status } => {
                if let Some(status) = status {
                    return Ok(*status);
                }
                wait_blocking(self.pid.as_u32()).inspect(|collected| *status = Some(*collected))
            }
            ChildWaitBackend::Std(std_child) => std_child.wait(),
        };
        revoke_lost_child(self, &result);
        result
    }

    /// Non-blocking status probe.  The Unix reaper also probes by PID directly
    /// for stop/continue detail; synchronous ownership stays on this handle.
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let result = match &mut self.wait {
            ChildWaitBackend::Reapable { status } => {
                if status.is_some() {
                    return Ok(*status);
                }
                wait_nonblocking(self.pid.as_u32()).inspect(|collected| {
                    if collected.is_some() {
                        *status = *collected;
                    }
                })
            }
            ChildWaitBackend::Std(std_child) => std_child.try_wait(),
        };
        revoke_lost_child(self, &result);
        result
    }

    /// Force the child to exit.  Like `std::process::Child::kill`, a child
    /// that has already been reaped is left alone and `Ok(())` is returned.
    fn kill(&mut self) -> io::Result<()> {
        // Retention was established BEFORE creation; opening a pidfd on an
        // ambiguously recycled PID afterward cannot restore ownership.
        // No other editor owner may reap this child or enable auto-reap during
        // its lifetime.  Fail closed if that contract was broken.
        if !self.signal_authority.is_owned() || !super::super::super::child_exit_status_retained()?
        {
            self.signal_authority.revoke();
            return Err(io::Error::from_raw_os_error(libc::ECHILD));
        }
        if self.try_wait()?.is_some() {
            return Ok(());
        }
        match &mut self.wait {
            ChildWaitBackend::Reapable { status } => {
                if status.is_some() {
                    return Ok(());
                }
                kill_pid(self.pid.as_u32())
            }
            ChildWaitBackend::Std(std_child) => std_child.kill(),
        }
    }

    /// Synchronous evaluator-owned wait.  Attention is serviced on that owner,
    /// never in the handler or a worker.  On interruption/error this exact,
    /// unreaped child is killed and reaped before control unwinds into the host.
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
            // waitable.  Do not then fall back to an uninterruptible waitpid,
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
            let _ = step(InterruptibleWaitStep::OsBlock(&mut |_token| {
                let _ = self.wait();
            }));
        }
        result
    }

    /// Close stdin, drain stdout and stderr to completion, then wait.
    #[cfg(test)]
    fn wait_with_output(mut self, token: &ReclaimSuspendedToken) -> io::Result<Output> {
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

/// ECHILD revokes numeric signalling; it is not an exit status.
fn revoke_lost_child<T>(child: &mut SpawnedChild, result: &io::Result<T>) {
    if result
        .as_ref()
        .is_err_and(|error| error.raw_os_error() == Some(libc::ECHILD))
    {
        child.signal_authority.revoke();
    }
}

std::cfg_select! {
    target_os = "linux" => {
        /// A descriptor that becomes readable when this child exits.  Opened only
        /// after a WNOHANG probe found the child unreaped, so the PID still names
        /// it; `None` (no pidfd support, or ownership already lost) makes the
        /// caller fall back to short naps.
        pub(in super::super) fn exit_wake_fd(child: &SpawnedChild) -> Option<OwnedFd> {
            use std::os::fd::FromRawFd;

            if !child.signal_authority.is_owned() {
                return None;
            }
            // SAFETY: pidfd_open has no pointer arguments.
            let fd = unsafe {
                libc::syscall(libc::SYS_pidfd_open, child.pid.as_u32() as libc::pid_t, 0)
            };
            // SAFETY: a non-negative return is a fresh descriptor owned here.
            (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) })
        }
    }
    _ => {
        pub(in super::super) fn exit_wake_fd(_child: &SpawnedChild) -> Option<OwnedFd> {
            None
        }
    }
}

/// Read both output pipes to EOF without letting either fill and block the
/// child.
#[cfg(test)]
fn drain_pipes(
    token: &ReclaimSuspendedToken,
    stdout: Option<File>,
    stderr: Option<File>,
) -> io::Result<(Vec<u8>, Vec<u8>)> {
    drain_pipes_with_attention(stdout, stderr, None, -1, &mut |step| {
        if let InterruptibleWaitStep::OsBlock(block) = step {
            block(token);
        }
        Ok(())
    })
}

/// Multiplex all synchronous pipes and the evaluator's signal wake.  A bounded
/// poll also services non-signal attention and the pipe-less wait case.
fn drain_pipes_with_attention(
    stdout: Option<File>,
    stderr: Option<File>,
    wake: Option<libc::c_int>,
    timeout: libc::c_int,
    step: &mut impl FnMut(InterruptibleWaitStep<'_>) -> io::Result<()>,
) -> io::Result<(Vec<u8>, Vec<u8>)> {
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
        step(InterruptibleWaitStep::OsBlock(&mut |_token| {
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
/// readable, or `timeout` milliseconds pass.  An interrupted poll returns so
/// the caller re-services attention.
fn wait_for_exit_or_wake(
    exit: Option<&OwnedFd>,
    wake: Option<libc::c_int>,
    timeout: libc::c_int,
    step: &mut impl FnMut(InterruptibleWaitStep<'_>) -> io::Result<()>,
) -> io::Result<()> {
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
    step(InterruptibleWaitStep::OsBlock(&mut |_token| {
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

fn set_nonblocking(fd: RawFd) -> io::Result<()> {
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
fn read_available(file: &mut File, buffer: &mut Vec<u8>) -> io::Result<bool> {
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

fn wait_blocking(pid: u32) -> io::Result<ExitStatus> {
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

fn wait_nonblocking(pid: u32) -> io::Result<Option<ExitStatus>> {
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

fn kill_pid(pid: u32) -> io::Result<()> {
    // SAFETY: plain syscall on a pid this handle owns and has not reaped.
    if unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
