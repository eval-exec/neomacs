//! Unconstructible edit-loop profile gate for non-Linux targets.
//!
//! Wrapping [`std::convert::Infallible`] proves at compile time that no
//! [`ProfileGateBackend`] can exist outside Linux.

use super::{GateBackend, PerfControlPaths};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

pub(super) struct ProfileGateBackend(Infallible);

impl ProfileGateBackend {
    pub(super) fn start(_directory: &Path, _timeout: Duration) -> Result<Self, String> {
        Err("edit-loop profile control requires Linux perf".to_string())
    }

    pub(super) fn start_with(
        _directory: &Path,
        _timeout: Duration,
        _backend: GateBackend,
    ) -> Result<Self, String> {
        Err("edit-loop profile control requires Linux".to_string())
    }

    pub(super) const fn endpoint(&self) -> SocketAddr {
        match self.0 {}
    }

    pub(super) const fn control_paths(&self) -> &PerfControlPaths {
        match self.0 {}
    }

    pub(super) fn finish(&mut self) -> Result<(), String> {
        match self.0 {}
    }
}
