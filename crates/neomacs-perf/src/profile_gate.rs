//! Edit-loop profile gate controlling native profilers (`perf`, `callgrind`).
//!
//! Shared vocabulary lives here; the Linux FIFO/poll worker lives in
//! `profile_gate/linux.rs`, while non-Linux targets compile against an
//! unconstructible `Infallible` backend in `profile_gate/unsupported.rs`.

use std::cfg_select;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

cfg_select! {
    target_os = "linux" => {
        #[path = "profile_gate/linux.rs"]
        mod platform;
    }
    _ => {
        #[path = "profile_gate/unsupported.rs"]
        mod platform;
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PerfControlPaths {
    pub(crate) command: PathBuf,
    pub(crate) acknowledgement: PathBuf,
}

/// Which native profiler the edit-loop gate drives.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum GateBackend {
    /// `perf record --control fifo:...`; enable/disable are acknowledged by
    /// perf through the acknowledgement FIFO.
    Perf,
    /// valgrind's callgrind; enable/disable run `callgrind_control -i on/off`
    /// against the run's own vgdb prefix.
    #[cfg(feature = "callgrind")]
    Callgrind {
        vgdb_prefix: PathBuf,
        user: std::ffi::OsString,
        host: std::ffi::OsString,
    },
}

pub(crate) struct ProfileGate {
    backend: platform::ProfileGateBackend,
}

impl ProfileGate {
    pub(crate) fn start(directory: &Path, timeout: Duration) -> Result<Self, String> {
        platform::ProfileGateBackend::start(directory, timeout).map(|backend| Self { backend })
    }

    pub(crate) fn start_with(
        directory: &Path,
        timeout: Duration,
        backend: GateBackend,
    ) -> Result<Self, String> {
        platform::ProfileGateBackend::start_with(directory, timeout, backend)
            .map(|backend| Self { backend })
    }

    pub(crate) const fn endpoint(&self) -> SocketAddr {
        self.backend.endpoint()
    }

    pub(crate) const fn control_paths(&self) -> &PerfControlPaths {
        self.backend.control_paths()
    }

    pub(crate) fn finish(&mut self) -> Result<(), String> {
        self.backend.finish()
    }
}

/// vgdb names the shared-memory file from `USER`, `LOGNAME` and `HOSTNAME`.
/// The harness pins those in the measured child's environment (the MELPA
/// sandbox identity), so valgrind and the control client must agree on the
/// same values; this helper supplies the fallback when the child has none.
#[cfg(feature = "callgrind")]
pub(crate) fn vgdb_identity_environment() -> [(&'static str, std::ffi::OsString); 3] {
    let user = std::env::var_os("USER")
        .or_else(|| std::env::var_os("LOGNAME"))
        .unwrap_or_else(|| std::ffi::OsString::from("neomacs"));
    // valgrind names the shared-memory file with the kernel hostname, not the
    // inherited HOSTNAME shell variable, so read the same source it does.
    let host = cfg_select! {
        target_os = "linux" => {
            std::fs::read_to_string("/proc/sys/kernel/hostname")
                .ok()
                .map(|name| std::ffi::OsString::from(name.trim()))
                .filter(|name| !name.is_empty())
                .or_else(|| std::env::var_os("HOSTNAME"))
                .unwrap_or_else(|| std::ffi::OsString::from("localhost"))
        }
        _ => {
            std::env::var_os("HOSTNAME")
                .or_else(|| std::env::var_os("HOST"))
                .unwrap_or_else(|| std::ffi::OsString::from("localhost"))
        }
    };
    [
        ("USER", user.clone()),
        ("LOGNAME", user),
        ("HOSTNAME", host),
    ]
}
