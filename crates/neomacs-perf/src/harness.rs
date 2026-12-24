use std::collections::BTreeMap;
use std::fs;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[cfg(test)]
use neomacs_melpa_test_support::MelpaSandbox;
use neomacs_melpa_test_support::{group_output_with_timeout, output_with_timeout};
use thiserror::Error;

#[cfg(test)]
use crate::EditorCapabilities;
use crate::{
    ArtifactFile, ArtifactKind, CorrectnessMismatch, CounterScope, EditorKind, EditorProvenance,
    Frontend, HostProvenance, MachinePolicy, Measurement, MetricName, MetricUnit, ProfileArtifact,
    ProfileRejection, ProfileReport, ProfileRequest, ProfileVerdict, RunArtifact, RunVerdict,
    ScenarioId,
    artifact_store::{unix_time_ms, write_json_atomically},
    counters::PerfStatCapture,
    host::{collect_host_provenance, validate_cohort_load_policy, validate_machine_policy},
    native_video::NativeVideoExecutionIdentity,
    scenario,
};

mod capture;
mod dispatch;
mod font_cache;
mod launcher;
mod passthrough;
mod prepared;
mod provenance;
pub(crate) mod scenarios;

#[cfg(feature = "callgrind")]
mod callgrind;
#[cfg(not(feature = "callgrind"))]
#[path = "harness/callgrind_off.rs"]
mod callgrind;
mod verdict;

#[cfg(test)]
pub(crate) use capture::PerfCapture;
#[cfg(not(test))]
use capture::PerfCapture;
#[cfg(test)]
use dispatch::ScenarioResult;
use dispatch::{parse_scenario_result, prepare_scenario, result_verdict};
#[cfg(test)]
pub(crate) use launcher::configure_benchmark_environment;
pub(crate) use launcher::configure_benchmark_environment_from;
#[cfg(test)]
use launcher::frontend_command;
use launcher::{
    GUI_LAUNCH_ATTEMPTS, command_error_details, frontend_artifacts_if_present, frontend_name,
    prepare_gui_runtime_directory, relative_artifact_path, start_bench_session,
    write_process_output,
};
pub(crate) use passthrough::benchmark_passthrough_environment;
#[cfg(test)]
pub(crate) use passthrough::passthrough_from;
use prepared::{PreparedScenario, PreparedWorkload};
use provenance::{
    GrammarProvenance, HarnessProvenance, PackageProvenance, collect_harness_provenance,
};
pub(crate) use provenance::{
    collect_editor_provenance, collect_editor_provenance_with_environment,
    ensure_uninstrumented_editor_version, sha256_file,
};
#[cfg(test)]
pub(crate) use provenance::{validate_harness_build, validate_harness_revision};
use scenarios::{
    INPUT_LATENCY_BUDGET_US, ScenarioOutcome, ScenarioStatus, deserialize_optional_error, mismatch,
    nearest_rank, require_positive_phase, scenario_outcome,
};
#[cfg(test)]
pub(crate) use verdict::perf_data_sample_count;
pub(crate) use verdict::profile_verdict;

pub(crate) const ARTIFACT_SCHEMA_VERSION: u32 = 6;
const SCENARIO_RESULT_SCHEMA_VERSION: u32 = 1;
static RUN_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunRequest {
    scenario: ScenarioId,
    editor: PathBuf,
    editor_arguments: Vec<String>,
    iterations: NonZeroU32,
    frontend: Option<Frontend>,
    timeout: Duration,
    machine: MachinePolicy,
    counters: Option<CounterScope>,
    video_file: Option<PathBuf>,
    journal_file: Option<PathBuf>,
    execution_overrides: crate::ExecutionOverrides,
    inherited_environment: BTreeMap<String, std::ffi::OsString>,
    resolved_taskset: Option<PathBuf>,
    resolved_perf: Option<PathBuf>,
}

impl RunRequest {
    pub fn new(scenario: ScenarioId, editor: impl Into<PathBuf>, iterations: NonZeroU32) -> Self {
        Self {
            scenario,
            editor: editor.into(),
            editor_arguments: Vec::new(),
            iterations,
            frontend: None,
            timeout: Duration::from_secs(300),
            machine: MachinePolicy::default(),
            counters: None,
            video_file: None,
            journal_file: None,
            execution_overrides: crate::ExecutionOverrides::default(),
            inherited_environment: benchmark_passthrough_environment().into_iter().collect(),
            resolved_taskset: None,
            resolved_perf: None,
        }
    }

    /// Explicit argv is separate from the closed environment and never shell parsed.
    pub fn with_editor_arguments(mut self, arguments: Vec<String>) -> Self {
        self.editor_arguments = arguments;
        self
    }

    pub fn editor_arguments(&self) -> &[String] {
        &self.editor_arguments
    }

    pub fn with_frontend(mut self, frontend: Frontend) -> Self {
        self.frontend = Some(frontend);
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_machine_policy(mut self, machine: MachinePolicy) -> Self {
        self.machine = machine;
        self
    }

    pub fn with_counters(mut self, counters: Option<CounterScope>) -> Self {
        self.counters = counters;
        self
    }

    pub fn with_video_file(mut self, video_file: Option<PathBuf>) -> Self {
        self.video_file = video_file;
        self
    }

    pub fn with_journal_file(mut self, journal_file: Option<PathBuf>) -> Self {
        self.journal_file = journal_file;
        self
    }

    pub fn with_execution_overrides(mut self, overrides: crate::ExecutionOverrides) -> Self {
        self.execution_overrides = overrides;
        self
    }

    pub(crate) fn with_inherited_environment(
        mut self,
        environment: BTreeMap<String, std::ffi::OsString>,
    ) -> Self {
        self.inherited_environment = environment;
        self
    }

    pub(crate) fn with_resolved_tools(
        mut self,
        taskset: Option<PathBuf>,
        perf: Option<PathBuf>,
    ) -> Self {
        self.resolved_taskset = taskset;
        self.resolved_perf = perf;
        self
    }

    pub(crate) fn resolved_taskset(&self) -> Option<&Path> {
        self.resolved_taskset.as_deref()
    }

    pub(crate) fn resolved_perf(&self) -> Option<&Path> {
        self.resolved_perf.as_deref()
    }

    /// One request-owned environment supplies both execution and provenance.
    pub(crate) fn benchmark_environment(&self) -> BTreeMap<String, std::ffi::OsString> {
        let mut environment = self.inherited_environment.clone();
        self.execution_overrides.apply_to(&mut environment);
        if self.scenario == ScenarioId::BytecodeCallLoop {
            environment.insert("NEOVM_JIT".to_owned(), "0".into());
        }
        environment
    }

    pub const fn scenario(&self) -> ScenarioId {
        self.scenario
    }

    pub fn editor(&self) -> &Path {
        &self.editor
    }

    pub const fn iterations(&self) -> NonZeroU32 {
        self.iterations
    }

    pub fn frontend(&self) -> Frontend {
        self.frontend
            .unwrap_or_else(|| scenario(self.scenario).default_frontend)
    }

    pub const fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn machine_policy(&self) -> &MachinePolicy {
        &self.machine
    }

    pub const fn counters(&self) -> Option<CounterScope> {
        self.counters
    }

    pub fn video_file(&self) -> Option<&Path> {
        self.video_file.as_deref()
    }

    pub fn journal_file(&self) -> Option<&Path> {
        self.journal_file.as_deref()
    }

    fn validate_scenario_input(&self) -> Result<(), String> {
        if self.scenario == ScenarioId::BytecodeCallLoop {
            self.execution_overrides.validate_forced_interpreter()?;
        }
        if self.scenario == ScenarioId::OrgJournalTyping
            && !matches!(self.frontend(), Frontend::Gui { .. })
        {
            return Err("org-journal-typing requires the GUI frontend (--frontend gui)".to_owned());
        }
        if matches!(
            self.scenario,
            ScenarioId::ImagePreview | ScenarioId::GuiStartup
        ) && !matches!(self.frontend(), Frontend::Gui { .. })
        {
            return Err(format!(
                "{} requires the GUI frontend (--frontend gui)",
                self.scenario
            ));
        }
        match (self.scenario, self.video_file.as_ref()) {
            (ScenarioId::SustainedNativeVideo, None) => Err(
                "sustained-native-video requires --video-file pointing to a readable video"
                    .to_owned(),
            ),
            (ScenarioId::SustainedNativeVideo, Some(_)) | (_, None) => Ok(()),
            (scenario, Some(path)) => Err(format!(
                "scenario {scenario} does not accept native-video input {}",
                path.display()
            )),
        }?;
        match (self.scenario.target(), self.journal_file.as_ref()) {
            (crate::catalog::ScenarioTarget::OrgJournal(_), Some(path)) if path.is_file() => Ok(()),
            (crate::catalog::ScenarioTarget::OrgJournal(_), Some(path)) => Err(format!(
                "{} requires an existing readable journal file at {}",
                self.scenario,
                path.display()
            )),
            (_, None) => Ok(()),
            (_, Some(path)) => Err(format!(
                "scenario {} does not accept journal input {}",
                self.scenario,
                path.display()
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RunReport {
    pub artifact: RunArtifact,
    pub artifact_path: PathBuf,
}

#[derive(Debug, Error)]
pub enum PerfError {
    #[error("failed to create performance artifact directory {path}: {source}")]
    CreateArtifactDirectory {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("failed to write performance artifact {path}: {source}")]
    WriteArtifact {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("scenario `{scenario}` emitted an invalid result document: {source}")]
    InvalidScenarioResult {
        scenario: ScenarioId,
        source: serde_json::Error,
    },
    #[error("failed to serialize performance artifact: {0}")]
    SerializeArtifact(serde_json::Error),
    #[error("invalid previous performance suite {path}: {message}")]
    InvalidSuiteHistory { path: PathBuf, message: String },
    #[error(
        "suite `{suite}` gates on hardware instruction counts ({scenarios:?}) and requires --hardware-counters"
    )]
    HardwareCountersRequired {
        suite: crate::SuiteId,
        scenarios: Vec<ScenarioId>,
    },
    #[error(
        "suite `{suite}` requires --baseline-manifest pointing to a frozen baseline manifest JSON"
    )]
    BaselineManifestRequired { suite: crate::SuiteId },
    #[error("invalid performance baseline manifest {path}: {message}")]
    InvalidBaselineManifest { path: PathBuf, message: String },
    #[error("baseline manifest {manifest} verification failed for {subject} at {path}: {reason}")]
    BaselineManifestMismatch {
        manifest: PathBuf,
        subject: &'static str,
        path: PathBuf,
        reason: String,
    },
    #[error("guard host tool `{tool}` resolution failed: {reason}")]
    GuardToolPathViolation { tool: &'static str, reason: String },
    #[error("invalid candidate editor {path}: {reason}")]
    CandidateEditorInvalid { path: PathBuf, reason: String },
    #[error("suite `{suite}` requires --counter-scope {expected:?}, got {actual:?}")]
    CounterScopeMismatch {
        suite: crate::SuiteId,
        expected: CounterScope,
        actual: CounterScope,
    },
    #[error(
        "refusing to run cohort-gated scenario `{scenario}` locally at high load (1m loadavg {loadavg_1m:.2} >= {threshold:.2}; /proc/loadavg = `{loadavg}`): run on dedicated idle treeroot, or pass --allow-local to record an explicit provenance=local-UNTRUSTED run"
    )]
    HighLoadLocalRefused {
        scenario: ScenarioId,
        loadavg_1m: f64,
        threshold: f64,
        loadavg: String,
    },
    #[error("suite `{suite}` row `{scenario}` has invalid instruction calibration: {reason}")]
    SuiteCalibrationInvalid {
        suite: crate::SuiteId,
        scenario: ScenarioId,
        reason: String,
    },
}

#[derive(Clone, Debug)]
pub struct PerfHarness {
    pub(crate) workspace_root: PathBuf,
}

impl PerfHarness {
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
        }
    }

    pub fn run(&self, request: &RunRequest) -> Result<RunReport, PerfError> {
        let preflight_host = collect_host_provenance(&request.machine);
        validate_cohort_load_policy(request.scenario, &request.machine, &preflight_host)?;
        let context = RunContext::create(&self.workspace_root, request)?;
        if let Err(message) = request.validate_scenario_input() {
            return context.infrastructure_failure(message, Vec::new());
        }
        if let Err(message) = validate_machine_policy(&request.machine, &context.host) {
            return context.infrastructure_failure(message, Vec::new());
        }
        if !request.editor.is_file() {
            return context.infrastructure_failure(
                format!("missing editor executable {}", request.editor.display()),
                Vec::new(),
            );
        }

        self.run_prepared_scenario(request, context, None)
    }

    pub fn profile(&self, request: &ProfileRequest) -> Result<ProfileReport, PerfError> {
        let run_request = RunRequest::new(request.scenario, &request.editor, request.iterations)
            .with_execution_overrides(request.execution_overrides.clone())
            .with_frontend(request.frontend())
            .with_timeout(request.timeout)
            .with_machine_policy(request.machine.clone())
            .with_video_file(request.video_file.clone())
            .with_journal_file(request.journal_file.clone());
        let context = RunContext::create_in(
            &self.workspace_root,
            &run_request,
            ArtifactNamespace::Profiles,
        )?;
        let platform_rejection = request.profiler.platform_rejection();
        let run = if let Err(message) = run_request.validate_scenario_input() {
            context.infrastructure_failure(message, Vec::new())?
        } else if let Some(reason) = &platform_rejection {
            context.infrastructure_failure(
                format!("native profiler is unavailable: {reason:?}"),
                Vec::new(),
            )?
        } else if !request.editor.is_file() {
            context.infrastructure_failure(
                format!("missing editor executable {}", request.editor.display()),
                Vec::new(),
            )?
        } else {
            let mut capture = PerfCapture::new(
                &context.directory,
                request.profiler,
                request.configuration,
                request.scope,
                request.timeout,
            )
            .with_report_style(request.report_style);
            self.run_prepared_scenario(&run_request, context, Some(&mut capture))?
        };
        self.publish_profile(request, run, platform_rejection)
    }

    fn publish_profile(
        &self,
        request: &ProfileRequest,
        run: RunReport,
        forced_rejection: Option<ProfileRejection>,
    ) -> Result<ProfileReport, PerfError> {
        let verdict = forced_rejection.map_or_else(
            || profile_verdict(&run, request.profiler),
            |reason| ProfileVerdict::Rejected { reason },
        );
        let artifact = ProfileArtifact {
            schema_version: ProfileArtifact::SCHEMA_VERSION,
            profile_id: run.artifact.run_id.clone(),
            scenario: request.scenario,
            frontend: request.frontend(),
            editor: request.editor.clone(),
            video_file: request.video_file.clone(),
            iterations: request.iterations,
            profiler: request.profiler,
            scope: request.scope,
            report_style: request.report_style,
            configuration: request.configuration,
            run_artifact_path: PathBuf::from("artifact.json"),
            verdict,
        };
        let artifact_path = run
            .artifact_path
            .parent()
            .expect("run artifact has a parent directory")
            .join("profile.json");
        write_json_atomically(&artifact_path, &artifact)?;
        Ok(ProfileReport {
            artifact,
            artifact_path,
            run,
        })
    }

    /// Validate and persist a result produced by a frontend adapter.
    ///
    /// Out-of-process adapters publish the result file before the harness sees
    /// it. Keeping validation and artifact publication together prevents an
    /// adapter from turning a mismatch into a valid sample.
    #[cfg(test)]
    pub(crate) fn record_fixture_result(
        &self,
        request: &RunRequest,
        raw_result: &str,
    ) -> Result<RunReport, PerfError> {
        let result = parse_scenario_result(request.scenario, raw_result).map_err(|source| {
            PerfError::InvalidScenarioResult {
                scenario: request.scenario,
                source,
            }
        })?;
        let context = RunContext::create(&self.workspace_root, request)?;

        let scenario_result_path = context.directory.join("scenario-result.json");
        #[expect(
            clippy::disallowed_methods,
            reason = "scenario fixture result recorded in this run's own artifact directory; not a published product."
        )]
        fs::write(&scenario_result_path, raw_result).map_err(|source| {
            PerfError::WriteArtifact {
                path: scenario_result_path.clone(),
                source,
            }
        })?;

        let verdict = result_verdict(request, &result, u128::from(result.elapsed_us()));
        context.publish(
            u128::from(result.elapsed_us()),
            result.native_video_execution_identity(),
            verdict,
            vec![ArtifactFile {
                kind: ArtifactKind::ScenarioResult,
                path: PathBuf::from("scenario-result.json"),
            }],
        )
    }

    fn run_prepared_scenario(
        &self,
        request: &RunRequest,
        context: RunContext,
        mut profile: Option<&mut PerfCapture>,
    ) -> Result<RunReport, PerfError> {
        let mut files = Vec::new();
        let (prepared, font_cache) =
            match prepare_scenario(&self.workspace_root, request, &context.directory) {
                Ok(prepared) => prepared,
                Err(message) => return context.infrastructure_failure(message, files),
            };
        files.extend(prepared.input_artifacts());
        files.push(font_cache.seed_artifact());

        let capture_route =
            crate::CaptureRoute::for_frontend(request.frontend(), prepared.uses_native_display());
        // GUI launches carry a real startup race: the editor's Wayland
        // surface handshake fails intermittently, which is a LAUNCH flake,
        // not a measurement. A flaky attempt retries whole -- fresh display
        // session, fresh editor -- and only a run whose fixture never wrote
        // its sentinel is eligible. Once the sentinel exists the workload's
        // outcome is real and is never thrown away.
        let retried_launches =
            matches!(request.frontend(), Frontend::Gui { .. }) && !prepared.uses_native_display();
        let mut attempt = 0;
        let (output, process_wall_us, mut counters) = loop {
            attempt += 1;
            let bench_session = if retried_launches {
                match start_bench_session(request, &prepared) {
                    Ok(session) => Some(session),
                    Err(message) => {
                        if attempt < GUI_LAUNCH_ATTEMPTS {
                            continue;
                        }
                        return context.infrastructure_failure(message, files);
                    }
                }
            } else {
                None
            };
            let frontend = launcher::frontend_command(
                request,
                &self.workspace_root,
                &prepared,
                bench_session.as_ref(),
            );
            let mut counters = request.counters().map(|scope| {
                PerfStatCapture::new(&context.directory, scope, request.timeout())
                    .with_perf_program(request.resolved_perf())
            });
            let mut command = match profile.as_deref_mut() {
                Some(profile) => match profile.wrap(frontend, capture_route) {
                    Ok(command) => command,
                    Err(message) => return context.infrastructure_failure(message, files),
                },
                None => match counters.as_mut() {
                    Some(counters) => match counters.wrap(frontend, capture_route) {
                        Ok(command) => command,
                        Err(message) => return context.infrastructure_failure(message, files),
                    },
                    None => frontend,
                },
            };
            if let Err(message) = prepared.prepare_launch(&mut command) {
                return context.infrastructure_failure(message, files);
            }
            let process_started = Instant::now();
            let execution = if profile.is_some() || counters.is_some() {
                group_output_with_timeout(&mut command, request.timeout)
            } else {
                output_with_timeout(&mut command, request.timeout)
            };
            let output = match execution {
                Ok(output) => output,
                Err(error) => {
                    if let Some(profile) = profile.as_deref_mut() {
                        profile.cancel_gate();
                    }
                    if let Some(counters) = counters.as_mut() {
                        counters.cancel_gate();
                    }
                    let (message, output) = command_error_details(error, request.timeout);
                    if let Some(output) = output {
                        files.extend(write_process_output(&context.directory, &output)?);
                    }
                    files.extend(frontend_artifacts_if_present(&prepared));
                    return context.infrastructure_failure(message, files);
                }
            };
            let process_wall_us = process_started.elapsed().as_micros();
            let launch_flake =
                !output.status.success() && !prepared.sentinel.is_file() && retried_launches;
            if launch_flake && attempt < GUI_LAUNCH_ATTEMPTS {
                if let Some(profile) = profile.as_deref_mut() {
                    profile.cancel_gate();
                }
                if let Some(counters) = counters.as_mut() {
                    counters.cancel_gate();
                }
                drop(bench_session);
                continue;
            }
            break (output, process_wall_us, counters);
        };
        files.extend(write_process_output(&context.directory, &output)?);
        files.extend(frontend_artifacts_if_present(&prepared));
        let dump_status = crate::portable_dump::status_path(&prepared.provenance);
        if dump_status.is_file() {
            files.push(ArtifactFile {
                kind: ArtifactKind::PortableDumpStatus,
                path: relative_artifact_path(&dump_status),
            });
        }
        if !output.status.success() {
            // A profiler can fail to open the requested PMU before it launches
            // the editor. No client will connect to the edit-loop gate then;
            // cancel it before joining instead of waiting for the deadline.
            if let Some(profile) = profile.as_deref_mut() {
                profile.cancel_gate();
            }
            if let Some(counters) = counters.as_mut() {
                counters.cancel_gate();
            }
            return context.infrastructure_failure(
                format!(
                    "{} {} exited with status {} after {attempt} launch attempt(s)",
                    frontend_name(request.frontend()),
                    capture_route.process_role(),
                    output.status
                ),
                files,
            );
        }
        if let Some(profile) = profile {
            if let Err(message) = profile.finish_gate() {
                return context.infrastructure_failure(message, files);
            }
            match profile.collect() {
                Ok(profile_files) => files.extend(profile_files),
                Err(error) => {
                    files.extend(error.files);
                    return context.infrastructure_failure(error.message, files);
                }
            }
        }
        let counter_measurements = if let Some(counters) = counters.as_mut() {
            if let Err(message) = counters.finish_gate() {
                return context.infrastructure_failure(message, files);
            }
            match counters.collect() {
                Ok((measurements, artifact)) => {
                    files.push(artifact);
                    Some(measurements)
                }
                Err(message) => return context.infrastructure_failure(message, files),
            }
        } else {
            None
        };

        if let Err(message) = font_cache.verify_no_rescan() {
            return context.infrastructure_failure(message, files);
        }
        if let Err(message) = prepared.verify_inputs_unchanged() {
            return context.infrastructure_failure(message, files);
        }
        if let Err(message) = crate::portable_dump::verify_run(&prepared.provenance) {
            return context.infrastructure_failure(message, files);
        }
        if let Err(message) = prepared.verify_external_journal_unchanged() {
            return context.infrastructure_failure(message, files);
        }
        if !prepared.sentinel.is_file() {
            return context.infrastructure_failure(
                "scenario process exited without publishing its completion sentinel".to_string(),
                files,
            );
        }
        let raw_result = match fs::read_to_string(&prepared.result) {
            Ok(result) => result,
            Err(error) => {
                return context.infrastructure_failure(
                    format!(
                        "completed scenario did not publish a readable result {}: {error}",
                        prepared.result.display()
                    ),
                    files,
                );
            }
        };
        files.push(ArtifactFile {
            kind: ArtifactKind::ScenarioResult,
            path: relative_artifact_path(&prepared.result),
        });
        let result = match parse_scenario_result(request.scenario, &raw_result) {
            Ok(result) => result,
            Err(error) => {
                return context.infrastructure_failure(
                    format!("scenario emitted invalid result JSON: {error}"),
                    files,
                );
            }
        };
        let native_video_execution = result.native_video_execution_identity();
        let mut verdict = result_verdict(request, &result, process_wall_us);
        if let (RunVerdict::Valid { measurements }, Some(counter_measurements)) =
            (&mut verdict, counter_measurements)
        {
            measurements.extend(counter_measurements);
        }
        context.publish(context.elapsed_us(), native_video_execution, verdict, files)
    }
}

struct RunContext {
    request: RunRequest,
    run_id: String,
    started_unix_ms: u128,
    started: Instant,
    directory: PathBuf,
    host: HostProvenance,
}

impl RunContext {
    fn create(workspace_root: &Path, request: &RunRequest) -> Result<Self, PerfError> {
        Self::create_in(workspace_root, request, ArtifactNamespace::Benchmarks)
    }

    fn create_in(
        workspace_root: &Path,
        request: &RunRequest,
        namespace: ArtifactNamespace,
    ) -> Result<Self, PerfError> {
        let started = Instant::now();
        let started_unix_ms = unix_time_ms();
        let run_id = next_run_id(request.scenario, started_unix_ms);
        let directory = workspace_root.join(namespace.relative_root()).join(&run_id);
        fs::create_dir_all(&directory).map_err(|source| PerfError::CreateArtifactDirectory {
            path: directory.clone(),
            source,
        })?;
        Ok(Self {
            request: request.clone(),
            run_id,
            started_unix_ms,
            started,
            directory,
            host: collect_host_provenance(request.machine_policy()),
        })
    }

    fn elapsed_us(&self) -> u128 {
        self.started.elapsed().as_micros()
    }

    fn infrastructure_failure(
        &self,
        message: String,
        files: Vec<ArtifactFile>,
    ) -> Result<RunReport, PerfError> {
        self.publish(
            self.elapsed_us(),
            None,
            RunVerdict::InfrastructureFailure { message },
            files,
        )
    }

    fn publish(
        &self,
        total_elapsed_us: u128,
        native_video_execution: Option<NativeVideoExecutionIdentity>,
        verdict: RunVerdict,
        files: Vec<ArtifactFile>,
    ) -> Result<RunReport, PerfError> {
        let artifact = RunArtifact {
            schema_version: ARTIFACT_SCHEMA_VERSION,
            run_id: self.run_id.clone(),
            scenario: self.request.scenario,
            frontend: self.request.frontend(),
            editor: self.request.editor.clone(),
            host: self.host.clone(),
            iterations: self.request.iterations.get(),
            started_unix_ms: self.started_unix_ms,
            total_elapsed_us,
            native_video_execution,
            verdict,
            files,
        };
        let artifact_path = self.directory.join("artifact.json");
        write_json_atomically(&artifact_path, &artifact)?;
        Ok(RunReport {
            artifact,
            artifact_path,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ArtifactNamespace {
    Benchmarks,
    Profiles,
}

impl ArtifactNamespace {
    const fn relative_root(self) -> &'static str {
        match self {
            Self::Benchmarks => "tmp/perf",
            Self::Profiles => "tmp/perf-profiles",
        }
    }
}

fn next_run_id(scenario: ScenarioId, unix_ms: u128) -> String {
    let sequence = RUN_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!(
        "{}-{unix_ms}-{}-{sequence}",
        scenario.as_str(),
        std::process::id()
    )
}

#[cfg(test)]
#[path = "harness/tests/harness_test.rs"]
mod tests;

#[cfg(test)]
#[path = "harness/tests/editor_arguments_test.rs"]
mod editor_arguments_tests;

#[cfg(test)]
#[path = "harness/tests/result_elapsed.rs"]
mod result_elapsed;
