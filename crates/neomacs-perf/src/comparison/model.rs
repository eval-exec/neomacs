//! Pure domain types and request builders for two-editor comparisons.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{
    EditorProvenance, Frontend, MeasurementProvenance, MetricName, MetricUnit,
    NativeVideoComparisonIdentity, NativeVideoExecutionIdentity, PortableDumpProvenance,
    RunRequest, RunVerdict, ScenarioId, scenario,
};

pub(crate) const COMPARISON_ARTIFACT_SCHEMA_VERSION: u32 = 8;

/// Immutable parameters shared by every run in one comparison.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonInput {
    pub scenario: ScenarioId,
    pub frontend: Frontend,
    pub iterations: NonZeroU32,
    pub samples_per_side: ComparisonSampleCount,
    pub primary_metric: MetricName,
    pub baseline_editor: PathBuf,
    pub candidate_editor: PathBuf,
    pub machine: crate::MachinePolicy,
    pub counters: Option<crate::CounterScope>,
    pub video_file: Option<PathBuf>,
    pub journal_file: Option<PathBuf>,
    pub baseline_execution_overrides: crate::ExecutionOverrides,
    pub candidate_execution_overrides: crate::ExecutionOverrides,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_baseline: Option<crate::VerifiedBaselineManifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_tools: Option<crate::ResolvedGuardTools>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ComparisonRunRole {
    Baseline,
    Candidate,
}

/// One underlying workload run retained by a comparison artifact.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonRun {
    pub role: ComparisonRunRole,
    pub sample_index: u32,
    pub run_id: String,
    pub artifact_path: PathBuf,
    pub scenario: ScenarioId,
    pub frontend: Frontend,
    pub editor: PathBuf,
    pub iterations: u32,
    pub editor_provenance: Option<EditorProvenance>,
    pub execution_environment: Option<BTreeMap<String, String>>,
    /// Full recorded passthrough environment from child `input-provenance.json`.
    /// Set-compared against the closed constructed guard environment when
    /// `ComparisonInput.expected_baseline` is `Some`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passthrough_environment: Option<BTreeMap<String, String>>,
    pub native_video_input: Option<NativeVideoComparisonIdentity>,
    pub native_video_execution: Option<NativeVideoExecutionIdentity>,
    pub outcome: ComparisonRunOutcome,
}

/// Classification only; detailed child results remain in the linked run artifact.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ComparisonRunOutcome {
    Valid,
    CorrectnessMismatch,
    InfrastructureFailure,
}

impl From<&RunVerdict> for ComparisonRunOutcome {
    fn from(verdict: &RunVerdict) -> Self {
        match verdict {
            RunVerdict::Valid { .. } => Self::Valid,
            RunVerdict::CorrectnessMismatch { .. } => Self::CorrectnessMismatch,
            RunVerdict::InfrastructureFailure { .. } => Self::InfrastructureFailure,
        }
    }
}

/// Evaluation-only data. It is deliberately not serializable so rejected
/// comparisons cannot accidentally embed valid child measurements.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ComparisonObservation {
    pub(crate) run: ComparisonRun,
    pub(crate) verdict: RunVerdict,
}

/// Descriptive primary-metric values paired by the scheduled sample index.
/// These retain pairing when the marginal sample arrays below are sorted.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonPairedSample {
    pub sample_index: u32,
    pub baseline: f64,
    pub candidate: f64,
    pub candidate_to_baseline_ratio: f64,
    pub percent_change: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonMetricSummary {
    pub metric: MetricName,
    pub unit: MetricUnit,
    pub baseline_samples: Vec<f64>,
    pub candidate_samples: Vec<f64>,
    pub paired_samples: Vec<ComparisonPairedSample>,
    pub baseline_median: f64,
    pub candidate_median: f64,
    pub baseline_median_absolute_deviation: f64,
    pub candidate_median_absolute_deviation: f64,
    pub candidate_to_baseline_ratio: f64,
    pub percent_change: f64,
}

/// The minimum useful descriptive repetition count per editor.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct ComparisonSampleCount(NonZeroU32);

impl ComparisonSampleCount {
    pub const MINIMUM: u32 = 3;

    pub const fn new(value: u32) -> Option<Self> {
        match NonZeroU32::new(value) {
            Some(value) if value.get() >= Self::MINIMUM => Some(Self(value)),
            Some(_) | None => None,
        }
    }

    pub const fn get(self) -> u32 {
        self.0.get()
    }
}

impl TryFrom<u32> for ComparisonSampleCount {
    type Error = String;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::new(value)
            .ok_or_else(|| format!("comparison sample count must be at least {}", Self::MINIMUM))
    }
}

impl From<ComparisonSampleCount> for u32 {
    fn from(value: ComparisonSampleCount) -> Self {
        value.get()
    }
}

impl fmt::Display for ComparisonSampleCount {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.get().fmt(formatter)
    }
}

impl FromStr for ComparisonSampleCount {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value
            .parse::<u32>()
            .map_err(|_| {
                format!("comparison sample count must be an unsigned integer, got `{value}`")
            })?
            .try_into()
    }
}

/// Machine-readable record for one interleaved two-editor comparison.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonArtifact {
    pub schema_version: u32,
    pub comparison_id: String,
    pub input: ComparisonInput,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_loadavg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<MeasurementProvenance>,
    pub started_unix_ms: u128,
    pub total_elapsed_us: u128,
    pub verdict: ComparisonVerdict,
    pub runs: Vec<ComparisonRun>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComparisonRequest {
    pub(super) scenario: ScenarioId,
    baseline_editor: PathBuf,
    candidate_editor: PathBuf,
    pub(super) samples_per_side: ComparisonSampleCount,
    iterations: NonZeroU32,
    frontend: Option<Frontend>,
    timeout: Duration,
    pub(super) machine: crate::MachinePolicy,
    counters: Option<crate::CounterScope>,
    primary_metric: Option<MetricName>,
    expected_baseline: Option<crate::VerifiedBaselineManifest>,
    guard_tools: Option<crate::ResolvedGuardTools>,
    video_file: Option<PathBuf>,
    journal_file: Option<PathBuf>,
    baseline_execution_overrides: crate::ExecutionOverrides,
    candidate_execution_overrides: crate::ExecutionOverrides,
    inherited_environment: BTreeMap<String, std::ffi::OsString>,
}

impl ComparisonRequest {
    pub fn new(
        scenario: ScenarioId,
        baseline_editor: impl Into<PathBuf>,
        candidate_editor: impl Into<PathBuf>,
        samples_per_side: ComparisonSampleCount,
        iterations: NonZeroU32,
    ) -> Self {
        Self {
            scenario,
            baseline_editor: baseline_editor.into(),
            candidate_editor: candidate_editor.into(),
            samples_per_side,
            iterations,
            frontend: None,
            timeout: Duration::from_secs(300),
            machine: crate::MachinePolicy::default(),
            counters: None,
            primary_metric: None,
            expected_baseline: None,
            guard_tools: None,
            video_file: None,
            journal_file: None,
            baseline_execution_overrides: crate::ExecutionOverrides::default(),
            candidate_execution_overrides: crate::ExecutionOverrides::default(),
            inherited_environment: crate::harness::benchmark_passthrough_environment()
                .into_iter()
                .collect(),
        }
    }

    pub fn with_frontend(mut self, frontend: Frontend) -> Self {
        self.frontend = Some(frontend);
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_machine_policy(mut self, machine: crate::MachinePolicy) -> Self {
        self.machine = machine;
        self
    }

    pub fn with_counters(mut self, counters: Option<crate::CounterScope>) -> Self {
        self.counters = counters;
        self
    }

    pub fn with_primary_metric(mut self, metric: MetricName) -> Self {
        self.primary_metric = Some(metric);
        self
    }

    pub fn with_expected_baseline(
        mut self,
        expected_baseline: Option<crate::VerifiedBaselineManifest>,
    ) -> Self {
        self.expected_baseline = expected_baseline;
        self
    }

    pub fn with_guard_tools(mut self, guard_tools: Option<crate::ResolvedGuardTools>) -> Self {
        self.guard_tools = guard_tools;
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

    pub fn with_execution_overrides(
        mut self,
        baseline: crate::ExecutionOverrides,
        candidate: crate::ExecutionOverrides,
    ) -> Self {
        self.baseline_execution_overrides = baseline;
        self.candidate_execution_overrides = candidate;
        self
    }

    pub fn frontend(&self) -> Frontend {
        self.frontend
            .unwrap_or_else(|| scenario(self.scenario).default_frontend)
    }

    #[cfg(test)]
    pub(crate) fn with_inherited_environment(
        mut self,
        inherited_environment: BTreeMap<String, std::ffi::OsString>,
    ) -> Self {
        self.inherited_environment = inherited_environment;
        self
    }

    /// Construct the closed inherited environment for a manifest-pinned guard
    /// comparison.
    ///
    /// Built explicitly from scratch rather than inheriting-and-subtracting from
    /// `BENCHMARK_PASSTHROUGH_ENVIRONMENT` / `NEOVM_JIT_*`. Empty by design:
    /// `command.env_clear()` plus `MelpaSandbox::process_environment()` already
    /// pin `HOME`, `TMPDIR`, `LANG`, `LC_ALL`, `TZ`, and `TERM` deterministically,
    /// while `perf` and `taskset` are resolved once to canonical absolute paths
    /// outside the child environment. Neither arm inherits `PATH`,
    /// `LD_LIBRARY_PATH` / `DYLD_*`, `NEOMACS_RUNTIME_ROOT`, `NEOVM_JIT*`,
    /// `NEOVM_GC_*`, or any other tuning knob.
    pub(crate) fn guard_constructed_environment() -> BTreeMap<String, std::ffi::OsString> {
        BTreeMap::new()
    }

    /// Resolve the inherited environment for one comparison arm.
    ///
    /// Guard comparisons construct a closed environment identically for BOTH
    /// `Baseline` and `Candidate` arms; non-guard comparisons (`SuiteId::Standard`,
    /// standalone `perf compare`) keep the inherited passthrough environment.
    ///
    /// - Manifest-pinned guards (`expected_baseline.is_some()`) use the strictly
    ///   empty `guard_constructed_environment()` (stripping `LD_LIBRARY_PATH`,
    ///   `PATH`, `NEOVM_*`, and `NEOMACS_*`).
    /// - Non-manifest hardened guards (`guard_tools.is_some()`) strip all
    ///   `NEOVM_*` and `NEOMACS_*` runtime/JIT/redisplay overrides, narrow
    ///   `PATH` to the canonical parent directories of resolved `perf`,
    ///   `taskset`, and `python3` for TUI adapters (`pty-run.py`), and preserve
    ///   only loader library paths (`LD_LIBRARY_PATH`/`DYLD_*`) identically on
    ///   both arms so dynamically-linked Nix/dev binaries can launch.
    pub(crate) fn run_inherited_environment(
        &self,
        _role: ComparisonRunRole,
    ) -> BTreeMap<String, std::ffi::OsString> {
        if self.expected_baseline.is_some() {
            Self::guard_constructed_environment()
        } else if let Some(tools) = &self.guard_tools {
            let mut env = Self::guard_constructed_environment();
            for loader_var in [
                "LD_LIBRARY_PATH",
                "DYLD_LIBRARY_PATH",
                "DYLD_FALLBACK_LIBRARY_PATH",
            ] {
                if let Some(value) = self.inherited_environment.get(loader_var) {
                    env.insert(loader_var.to_owned(), value.clone());
                }
            }
            if matches!(self.frontend(), Frontend::Tui { .. })
                && let Some(path) = Self::guard_tui_tool_path(tools)
            {
                env.insert("PATH".to_owned(), path);
            }
            env
        } else {
            self.inherited_environment.clone()
        }
    }

    fn guard_tui_tool_path(tools: &crate::ResolvedGuardTools) -> Option<std::ffi::OsString> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        let mut push_parent = |path: &Path| {
            if let Some(parent) = path.parent() {
                let dir = parent.to_path_buf();
                if !dirs.contains(&dir) {
                    dirs.push(dir);
                }
            }
        };
        push_parent(&tools.perf_path);
        if let Some(taskset) = &tools.taskset_path {
            push_parent(taskset);
        }
        if let Some(path_env) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_env) {
                let candidate = dir.join("python3");
                if candidate.is_file()
                    && let Ok(canonical) = fs::canonicalize(&candidate)
                {
                    push_parent(&canonical);
                    break;
                }
            }
        }
        std::env::join_paths(dirs).ok()
    }

    pub(crate) fn run_request_for(&self, role: ComparisonRunRole) -> RunRequest {
        let editor = match role {
            ComparisonRunRole::Baseline => &self.baseline_editor,
            ComparisonRunRole::Candidate => &self.candidate_editor,
        };
        let overrides = match role {
            ComparisonRunRole::Baseline => &self.baseline_execution_overrides,
            ComparisonRunRole::Candidate => &self.candidate_execution_overrides,
        };
        let taskset_path = self
            .guard_tools
            .as_ref()
            .and_then(|tools| tools.taskset_path.clone());
        let perf_path = self
            .guard_tools
            .as_ref()
            .map(|tools| tools.perf_path.clone());
        RunRequest::new(self.scenario, editor, self.iterations)
            .with_inherited_environment(self.run_inherited_environment(role))
            .with_resolved_tools(taskset_path, perf_path)
            .with_execution_overrides(overrides.clone())
            .with_frontend(self.frontend())
            .with_timeout(self.timeout)
            .with_machine_policy(self.machine.clone())
            .with_counters(self.counters)
            .with_video_file(self.video_file.clone())
            .with_journal_file(self.journal_file.clone())
    }

    pub(crate) fn build_input(&self) -> ComparisonInput {
        ComparisonInput {
            scenario: self.scenario,
            frontend: self.frontend(),
            iterations: self.iterations,
            samples_per_side: self.samples_per_side,
            primary_metric: self
                .primary_metric
                .unwrap_or_else(|| scenario(self.scenario).primary_metric),
            baseline_editor: self.baseline_editor.clone(),
            candidate_editor: self.candidate_editor.clone(),
            machine: self.machine.clone(),
            counters: self.counters,
            video_file: self.video_file.clone(),
            journal_file: self.journal_file.clone(),
            baseline_execution_overrides: self.baseline_execution_overrides.clone(),
            candidate_execution_overrides: self.candidate_execution_overrides.clone(),
            expected_baseline: self.expected_baseline.clone(),
            guard_tools: self.guard_tools.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ComparisonReport {
    pub artifact: ComparisonArtifact,
    pub artifact_path: PathBuf,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ComparisonRejection {
    WrongSampleCount {
        role: ComparisonRunRole,
        expected: u32,
        actual: u32,
    },
    WrongSampleIndexes {
        role: ComparisonRunRole,
        expected: Vec<u32>,
        actual: Vec<u32>,
    },
    DuplicateRunId {
        run_id: String,
    },
    DuplicateArtifactPath {
        artifact_path: PathBuf,
    },
    ScenarioMismatch {
        role: ComparisonRunRole,
        sample_index: u32,
        run_id: String,
        expected: ScenarioId,
        actual: ScenarioId,
    },
    FrontendMismatch {
        role: ComparisonRunRole,
        sample_index: u32,
        run_id: String,
        expected: Frontend,
        actual: Frontend,
    },
    EditorMismatch {
        role: ComparisonRunRole,
        sample_index: u32,
        run_id: String,
        expected: PathBuf,
        actual: PathBuf,
    },
    IterationsMismatch {
        role: ComparisonRunRole,
        sample_index: u32,
        run_id: String,
        expected: u32,
        actual: u32,
    },
    ExecutionEnvironmentMismatch {
        role: ComparisonRunRole,
        sample_index: u32,
        run_id: String,
        reason: String,
    },
    MissingEditorProvenance {
        role: ComparisonRunRole,
        sample_index: u32,
        run_id: String,
    },
    EditorProvenanceMismatch {
        role: ComparisonRunRole,
        sample_index: u32,
        run_id: String,
        expected: EditorProvenance,
        actual: EditorProvenance,
    },
    BaselineManifestProvenanceMismatch {
        role: ComparisonRunRole,
        sample_index: u32,
        run_id: String,
        reason: String,
    },
    MissingPortableDumpProvenance {
        role: ComparisonRunRole,
        sample_index: u32,
        run_id: String,
    },
    PortableDumpStateMismatch {
        baseline: PortableDumpProvenance,
        candidate: PortableDumpProvenance,
    },
    MissingNativeVideoInput {
        role: ComparisonRunRole,
        sample_index: u32,
        run_id: String,
    },
    NativeVideoInputMismatch {
        role: ComparisonRunRole,
        sample_index: u32,
        run_id: String,
        expected: NativeVideoComparisonIdentity,
        actual: NativeVideoComparisonIdentity,
    },
    MissingNativeVideoExecution {
        role: ComparisonRunRole,
        sample_index: u32,
        run_id: String,
    },
    NativeVideoExecutionMismatch {
        role: ComparisonRunRole,
        sample_index: u32,
        run_id: String,
        expected: NativeVideoExecutionIdentity,
        actual: NativeVideoExecutionIdentity,
    },
    InvalidRun {
        role: ComparisonRunRole,
        sample_index: u32,
        run_id: String,
    },
    MissingMetric {
        role: ComparisonRunRole,
        sample_index: u32,
        run_id: String,
        metric: MetricName,
    },
    DuplicateMetric {
        role: ComparisonRunRole,
        sample_index: u32,
        run_id: String,
        metric: MetricName,
    },
    InvalidMetricValue {
        role: ComparisonRunRole,
        sample_index: u32,
        run_id: String,
        metric: MetricName,
    },
    MetricUnitMismatch {
        role: ComparisonRunRole,
        sample_index: u32,
        run_id: String,
        expected: MetricUnit,
        actual: MetricUnit,
    },
    CrossEditorParityMismatch {
        metric: MetricName,
        baseline_values: Vec<String>,
        candidate_values: Vec<String>,
    },
}

/// Aggregate outcome. Statistics exist only when every underlying run is valid.
///
/// **`Valid` means the runs completed and the workload checksums matched. It
/// does NOT mean the number is trustworthy.** A wall- or CPU-time metric is
/// hostage to whatever else the machine is doing; only instruction counts and
/// cycles (`--hardware-counters`) are deterministic. Gate on those and read
/// time as a secondary signal.
///
/// The comparison interleaves baseline and candidate samples, which makes the
/// BASELINE a control worth reading before believing any delta: if both sides
/// inflated and both MADs blew out, the machine was loaded and the run should
/// be discarded; if the baseline sat in its usual band and only the candidate
/// moved, the effect is real. See the crate README, "Which number decides".
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ComparisonVerdict {
    Valid {
        summary: ComparisonMetricSummary,
        /// Non-gating context summaries (for example, the scenario's wall/CPU
        /// time and CPU cycles with full median + MAD spread when `summary`
        /// gates on `MetricName::Instructions`). Reported for human context;
        /// never used as a pass/fail gate.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        context_metrics: Vec<ComparisonMetricSummary>,
    },
    Rejected {
        reasons: Vec<ComparisonRejection>,
    },
}

impl ComparisonVerdict {
    pub const fn is_valid(&self) -> bool {
        matches!(self, Self::Valid { .. })
    }
}

/// Interleave pairs and reverse odd pairs to reduce time-order bias.
pub fn comparison_schedule(
    samples_per_side: ComparisonSampleCount,
) -> Vec<(ComparisonRunRole, u32)> {
    let mut schedule = Vec::with_capacity(samples_per_side.get() as usize * 2);
    for sample_index in 0..samples_per_side.get() {
        if sample_index.is_multiple_of(2) {
            schedule.push((ComparisonRunRole::Baseline, sample_index));
            schedule.push((ComparisonRunRole::Candidate, sample_index));
        } else {
            schedule.push((ComparisonRunRole::Candidate, sample_index));
            schedule.push((ComparisonRunRole::Baseline, sample_index));
        }
    }
    schedule
}
