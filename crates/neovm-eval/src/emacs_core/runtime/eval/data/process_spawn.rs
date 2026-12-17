//! Callproc spawn state owned by the evaluator layer (stage-4 W2/E6c-A1
//! TYPE-DOWN).
//!
//! Peer ruling 16:2xZ: the process state unit extends down to the spawn
//! vocabulary so the future `neovm-eval` crate can name every field of the
//! process state.  Only type definitions and their state conversions live
//! here; the spawn logic itself (`ChildCommand`, typed launch plans, and
//! native drivers) and the child wait/kill IO stay in
//! `emacs_core::system::callproc` as the `SpawnedChildIo` extension trait,
//! implemented for this type in the upper crate (orphan-legal: the trait is
//! core-local).
//!
//! `ChildStdio`'s `os_pipe` conversions are the only new external dependency
//! this unit introduces; it is an eval-only entry copied verbatim from
//! core's workspace dependency (no features added), so workspace feature
//! unification is unchanged.

use std::fmt;
use std::fs::File;
use std::io;
use std::num::NonZeroU32;
use std::process::ExitStatus;

use super::process_state::PollRegistration;

/// One standard descriptor of the child, mirroring `std::process::Stdio`.
pub enum ChildStdio {
    /// Share the editor's descriptor.
    Inherit,
    /// Connect to `/dev/null` (or the platform's null device).
    Null,
    /// A fresh pipe whose editor end lands on the [`SpawnedChild`].
    Piped,
    /// An open file or pipe end the child receives as its descriptor.
    File(File),
}

impl From<File> for ChildStdio {
    fn from(file: File) -> Self {
        Self::File(file)
    }
}

impl From<os_pipe::PipeWriter> for ChildStdio {
    fn from(writer: os_pipe::PipeWriter) -> Self {
        Self::File(pipe_writer_into_file(writer))
    }
}

impl From<os_pipe::PipeReader> for ChildStdio {
    fn from(reader: os_pipe::PipeReader) -> Self {
        Self::File(pipe_reader_into_file(reader))
    }
}

#[cfg(unix)]
fn pipe_writer_into_file(writer: os_pipe::PipeWriter) -> File {
    File::from(std::os::fd::OwnedFd::from(writer))
}

#[cfg(unix)]
fn pipe_reader_into_file(reader: os_pipe::PipeReader) -> File {
    File::from(std::os::fd::OwnedFd::from(reader))
}

#[cfg(windows)]
fn pipe_writer_into_file(writer: os_pipe::PipeWriter) -> File {
    File::from(std::os::windows::io::OwnedHandle::from(writer))
}

#[cfg(windows)]
fn pipe_reader_into_file(reader: os_pipe::PipeReader) -> File {
    File::from(std::os::windows::io::OwnedHandle::from(reader))
}

/// Numeric process id owned by a live, unreaped child handle.
///
/// Keeping the id non-zero in its own type prevents callers from conflating
/// "not spawned" (`0`) with a live child, and documents that the id may only
/// be signalled while [`SignalAuthority`] is [`SignalAuthority::Owned`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OwnedChildPid(NonZeroU32);

impl OwnedChildPid {
    pub fn new(pid: u32) -> Option<Self> {
        NonZeroU32::new(pid).map(Self)
    }

    pub fn as_u32(self) -> u32 {
        self.0.get()
    }
}

impl fmt::Display for OwnedChildPid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Whether numeric signalling is still safe for a child handle.
///
/// Observing `ECHILD` permanently revokes authority: the pid may since have
/// been recycled by the OS and must never be signalled again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalAuthority {
    Owned,
    Revoked,
}

impl SignalAuthority {
    pub fn is_owned(self) -> bool {
        matches!(self, Self::Owned)
    }

    pub fn revoke(&mut self) {
        *self = Self::Revoked;
    }
}

/// A spawned child: its pid, the editor's ends of any piped descriptors, and
/// the typed handle that waits for or kills it.
pub struct SpawnedChild {
    pub pid: OwnedChildPid,
    pub stdin: Option<PollRegistration<File>>,
    /// Cached `O_NONBLOCK` state of `stdin` so `process-send-string` avoids
    /// redundant `fcntl(F_GETFL/F_SETFL)` syscalls on every write.
    pub stdin_nonblocking: bool,
    pub stdout: Option<File>,
    pub stderr: Option<File>,
    pub wait: ChildWaitBackend,
    /// ECHILD revokes numeric signalling; it is not an exit status.
    pub signal_authority: SignalAuthority,
}

/// Backend that owns reaping for this handle.
pub enum ChildWaitBackend {
    /// Reaped with `waitpid`; `status` caches the exit once collected so a
    /// later `kill` can never signal a reused pid.  Used by every native Unix
    /// launch driver (`posix_spawn`, `vfork`, and `fork`).
    #[cfg(unix)]
    Reapable { status: Option<ExitStatus> },
    /// A handle created by `std::process::Command` (the non-Unix fallback).
    Std(std::process::Child),
}

impl SpawnedChild {
    /// Adopt a child spawned through `std::process::Command`, moving its
    /// piped descriptors onto this handle.
    pub fn from_std(mut child: std::process::Child) -> io::Result<Self> {
        let pid = OwnedChildPid::new(child.id())
            .ok_or_else(|| io::Error::other("spawned child has pid 0"))?;
        let stdin = child
            .stdin
            .take()
            .map(|pipe| PollRegistration::new(std_pipe_into_file(pipe)));
        let stdout = child.stdout.take().map(std_pipe_into_file);
        let stderr = child.stderr.take().map(std_pipe_into_file);
        Ok(Self {
            pid,
            stdin,
            stdin_nonblocking: false,
            stdout,
            stderr,
            wait: ChildWaitBackend::Std(child),
            signal_authority: SignalAuthority::Owned,
        })
    }

    /// Adopt a native Unix child whose pid the caller reaps with `waitpid`.
    #[cfg(unix)]
    pub fn from_reapable(
        pid: u32,
        stdin: Option<PollRegistration<File>>,
        stdout: Option<File>,
        stderr: Option<File>,
    ) -> io::Result<Self> {
        let pid =
            OwnedChildPid::new(pid).ok_or_else(|| io::Error::other("spawned child has pid 0"))?;
        Ok(Self {
            pid,
            stdin,
            stdin_nonblocking: false,
            stdout,
            stderr,
            wait: ChildWaitBackend::Reapable { status: None },
            signal_authority: SignalAuthority::Owned,
        })
    }

    pub fn id(&self) -> u32 {
        self.pid.as_u32()
    }
}

#[cfg(unix)]
fn std_pipe_into_file<T: Into<std::os::fd::OwnedFd>>(pipe: T) -> File {
    File::from(pipe.into())
}

#[cfg(windows)]
fn std_pipe_into_file<T: Into<std::os::windows::io::OwnedHandle>>(pipe: T) -> File {
    File::from(pipe.into())
}
