//! Native `perf record` / `perf report` capture and callgrind capture.
//!
//! The profiler is chosen by the typed [`NativeProfiler`]; the backend-specific
//! names, wrapping and collection stay in the feature-gated `callgrind` module,
//! while a run artifact becomes a verdict in `verdict`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::{
    ArtifactFile, ArtifactKind, NativeProfiler, PerfCaptureConfiguration, ProfileReportStyle,
    ProfileScope,
    profile_gate::{GateBackend, ProfileGate},
};

use super::{callgrind, launcher::relative_artifact_path, verdict};

pub(crate) struct PerfCapture {
    profiler: NativeProfiler,
    configuration: PerfCaptureConfiguration,
    data: PathBuf,
    report: PathBuf,
    scope: ProfileScope,
    report_style: ProfileReportStyle,
    timeout: Duration,
    gate: Option<ProfileGate>,
}

impl PerfCapture {
    pub(crate) fn new(
        directory: &Path,
        profiler: NativeProfiler,
        configuration: PerfCaptureConfiguration,
        scope: ProfileScope,
        timeout: Duration,
    ) -> Self {
        let (data, report) = if profiler.is_callgrind() {
            callgrind::data_and_report(directory)
        } else {
            (
                directory.join("perf.data"),
                directory.join("perf-report.txt"),
            )
        };
        Self {
            profiler,
            configuration,
            data,
            report,
            scope,
            report_style: ProfileReportStyle::default(),
            timeout,
            gate: None,
        }
    }

    pub(super) fn with_report_style(mut self, report_style: ProfileReportStyle) -> Self {
        self.report_style = report_style;
        self
    }

    pub(crate) fn wrap(
        &mut self,
        mut command: Command,
        route: crate::CaptureRoute,
    ) -> Result<Command, String> {
        if self.scope == ProfileScope::EditLoop {
            let backend = if self.profiler.is_callgrind() {
                #[cfg(feature = "callgrind")]
                {
                    let directory = self
                        .data
                        .parent()
                        .expect("profile data has a parent directory")
                        .to_path_buf();
                    let (user, host) = callgrind::client_vgdb_identity(&command);
                    GateBackend::Callgrind {
                        vgdb_prefix: callgrind::vgdb_prefix(&directory),
                        user,
                        host,
                    }
                }
                #[cfg(not(feature = "callgrind"))]
                {
                    return Err(
                        "callgrind profiling is not compiled in; rebuild neomacs-perf with --features callgrind"
                            .to_string(),
                    );
                }
            } else {
                GateBackend::Perf
            };
            self.gate = Some(ProfileGate::start_with(
                self.data
                    .parent()
                    .expect("profile data has a parent directory"),
                self.timeout,
                backend,
            )?);
        }
        if self.profiler.is_callgrind() {
            if let crate::CaptureRoute::Adapter(prefix) = route {
                return Err(format!(
                    "callgrind profiling cannot wrap the {prefix} adapter: the adapter would stay outside valgrind; use the batch frontend"
                ));
            }
            let mut profiled = callgrind::wrap(
                command,
                &self.data,
                self.scope == ProfileScope::WholeProcess,
            );
            self.configure_gate_environment(&mut profiled, None);
            return Ok(profiled);
        }
        if let crate::CaptureRoute::Adapter(prefix) = route {
            command.env(format!("{prefix}_PERF_RECORD"), &self.data);
            for (name, value) in self.configuration.adapter_record_environment(prefix) {
                match value {
                    Some(value) => {
                        command.env(name, value);
                    }
                    None => {
                        command.env_remove(name);
                    }
                }
            }
            self.configure_gate_environment(&mut command, Some(prefix));
            return Ok(command);
        }

        let mut profiled = Command::new("perf");
        let control = self.gate.as_ref().map(|gate| {
            let paths = gate.control_paths();
            (paths.command.as_path(), paths.acknowledgement.as_path())
        });
        profiled.args(self.configuration.record_arguments(&self.data, control));
        profiled.arg(command.get_program());
        profiled.args(command.get_args());
        if let Some(directory) = command.get_current_dir() {
            profiled.current_dir(directory);
        }
        profiled.env_clear();
        for (name, value) in command.get_envs() {
            match value {
                Some(value) => {
                    profiled.env(name, value);
                }
                None => {
                    profiled.env_remove(name);
                }
            }
        }
        self.configure_gate_environment(&mut profiled, None);
        Ok(profiled)
    }

    fn configure_gate_environment(&self, command: &mut Command, adapter_prefix: Option<&str>) {
        let Some(gate) = &self.gate else {
            return;
        };
        command.env("NEOMACS_PERF_GATE_PORT", gate.endpoint().port().to_string());
        if let Some(prefix) = adapter_prefix {
            let paths = gate.control_paths();
            command.env(
                format!("{prefix}_PERF_CONTROL"),
                format!(
                    "fifo:{},{}",
                    paths.command.display(),
                    paths.acknowledgement.display()
                ),
            );
        }
    }

    pub(super) fn finish_gate(&mut self) -> Result<(), String> {
        match &mut self.gate {
            Some(gate) => gate.finish(),
            None => Ok(()),
        }
    }

    pub(crate) fn cancel_gate(&mut self) {
        self.gate.take();
    }

    pub(super) fn collect(&self) -> Result<Vec<ArtifactFile>, ProfileCaptureError> {
        if self.profiler.is_callgrind() {
            return callgrind::collect(&self.data, &self.report);
        }
        if !self.data.is_file() {
            return Err(ProfileCaptureError {
                message: format!(
                    "perf record did not produce profile data {}",
                    self.data.display()
                ),
                files: Vec::new(),
            });
        }
        let mut files = vec![ArtifactFile {
            kind: ArtifactKind::NativeProfileData,
            path: relative_artifact_path(&self.data),
        }];
        let output = Command::new("perf")
            .args(self.report_style.report_arguments(&self.data))
            .env("LC_ALL", "C")
            .env("PERF_PAGER", "cat")
            .output()
            .map_err(|error| ProfileCaptureError {
                message: format!("failed to launch perf report: {error}"),
                files: files.clone(),
            })?;
        let mut report = output.stdout;
        if !output.stderr.is_empty() {
            report.extend_from_slice(b"\n# perf report stderr\n");
            report.extend_from_slice(&output.stderr);
        }
        #[expect(
            clippy::disallowed_methods,
            reason = "native hotspot report written into this profile run's own artifact directory; read only by the harness, not a published product."
        )]
        fs::write(&self.report, &report).map_err(|error| ProfileCaptureError {
            message: format!(
                "failed to write native hotspot report {}: {error}",
                self.report.display()
            ),
            files: files.clone(),
        })?;
        files.push(ArtifactFile {
            kind: ArtifactKind::NativeProfileReport,
            path: relative_artifact_path(&self.report),
        });
        if !output.status.success() {
            return Err(ProfileCaptureError {
                message: format!("perf report exited with status {}", output.status),
                files,
            });
        }
        verdict::perf_data_sample_count(&self.data).map_err(|message| ProfileCaptureError {
            message,
            files: files.clone(),
        })?;
        Ok(files)
    }
}

pub(super) struct ProfileCaptureError {
    pub(super) message: String,
    pub(super) files: Vec<ArtifactFile>,
}
