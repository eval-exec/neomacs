//! The callgrind backend is compiled only with the `callgrind` feature.
//!
//! These fail-closed stubs keep the harness's backend selection
//! type-checked while default builds carry no valgrind integration.
//! `NativeProfiler::is_callgrind` is feature-aware, so no runtime path in a
//! default build reaches them; if one ever does, the capture is rejected
//! instead of reporting a number that no valgrind run produced.

use std::path::{Path, PathBuf};
use std::process::Command;

use super::capture::ProfileCaptureError;
use crate::{ArtifactFile, ProfileRejection, ProfileVerdict};

pub(crate) fn data_and_report(directory: &Path) -> (PathBuf, PathBuf) {
    (
        directory.join("perf.data"),
        directory.join("perf-report.txt"),
    )
}

pub(crate) fn wrap(command: Command, _data: &Path, _instrument_from_start: bool) -> Command {
    command
}

pub(crate) fn collect(
    _data: &Path,
    _report: &Path,
) -> Result<Vec<ArtifactFile>, ProfileCaptureError> {
    Err(ProfileCaptureError {
        message:
            "callgrind support is not compiled in; rebuild neomacs-perf with --features callgrind"
                .to_string(),
        files: Vec::new(),
    })
}

pub(crate) fn verdict(_data_on_disk: &Path, _data: &Path, _report: &Path) -> ProfileVerdict {
    ProfileVerdict::Rejected {
        reason: ProfileRejection::InfrastructureFailure {
            message: "callgrind support is not compiled in; rebuild neomacs-perf with --features callgrind"
                .to_string(),
        },
    }
}
