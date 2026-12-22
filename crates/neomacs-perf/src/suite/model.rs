//! Suite domain types, calibration math, and request validation.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use strum::{Display, EnumCount, EnumIter, IntoEnumIterator, IntoStaticStr, VariantArray};

use crate::{
    ComparisonMetricSummary, ComparisonRequest, ComparisonSampleCount, CounterScope, MachinePolicy,
    MeasurementProvenance, MetricName, PerfError, ResolvedGuardTools, ScenarioId,
    VerifiedBaselineManifest, scenario,
};

use super::definitions::{
    ORG_EDITING_GUARD_SCENARIOS, REGEX_BUFFER_GUARD_SCENARIOS,
    SCROLLING_LONG_LINES_GUARD_SCENARIOS, SCROLLING_LONG_LINES_JITLOCK_GUARD_SCENARIOS,
    STANDARD_SCENARIOS,
};

pub(crate) const SUITE_ARTIFACT_SCHEMA_VERSION: u32 = 1;

#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Display,
    EnumCount,
    EnumIter,
    Eq,
    IntoStaticStr,
    PartialEq,
    Serialize,
    VariantArray,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum SuiteId {
    Standard,
    OrgEditingGuard,
    /// Instruction-gated regression guard for Issue #702's long-line truncated
    /// scrolling band (`scrolling-long-lines`, mean 179.3 chars, 55% > 200
    /// cols, 30-col right margin, `hl-line-mode`, 200x50 TUI).
    ScrollingLongLinesGuard,
    /// Instruction-gated regression guard for Issue #702's lazy `jit-lock`
    /// long-line truncated scrolling band (`scrolling-long-lines-jitlock`,
    /// 10,000 lines/overlays, byte-compiled `jit-lock`, 200x50 TUI).
    ScrollingLongLinesJitlockGuard,
    /// Instruction-gated regression guard for whole-buffer regexp work.
    RegexBufferGuard,
}

impl SuiteId {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    pub const fn scenarios(self) -> &'static [SuiteScenario] {
        match self {
            Self::Standard => STANDARD_SCENARIOS,
            Self::OrgEditingGuard => ORG_EDITING_GUARD_SCENARIOS,
            Self::ScrollingLongLinesGuard => SCROLLING_LONG_LINES_GUARD_SCENARIOS,
            Self::ScrollingLongLinesJitlockGuard => SCROLLING_LONG_LINES_JITLOCK_GUARD_SCENARIOS,
            Self::RegexBufferGuard => REGEX_BUFFER_GUARD_SCENARIOS,
        }
    }

    pub const fn requires_baseline_manifest(self) -> bool {
        match self {
            Self::Standard
            | Self::ScrollingLongLinesGuard
            | Self::ScrollingLongLinesJitlockGuard
            | Self::RegexBufferGuard => false,
            Self::OrgEditingGuard => true,
        }
    }

    /// Whether this suite enables guard provenance hardening: canonical
    /// candidate executable resolution, pinned absolute `perf`/`taskset`
    /// resolution with `PATH` shadowing rejection, and the closed empty guard
    /// environment.
    pub const fn uses_guard_hardening(self) -> bool {
        match self {
            Self::Standard => false,
            Self::OrgEditingGuard
            | Self::ScrollingLongLinesGuard
            | Self::ScrollingLongLinesJitlockGuard
            | Self::RegexBufferGuard => true,
        }
    }

    pub const fn required_counter_scope(self) -> Option<CounterScope> {
        match self {
            Self::Standard
            | Self::OrgEditingGuard
            | Self::ScrollingLongLinesGuard
            | Self::ScrollingLongLinesJitlockGuard
            | Self::RegexBufferGuard => Some(CounterScope::EditLoop),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnknownSuiteId(String);

impl fmt::Display for UnknownSuiteId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "unknown performance suite `{}`", self.0)
    }
}

impl std::error::Error for UnknownSuiteId {}

impl FromStr for SuiteId {
    type Err = UnknownSuiteId;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::iter()
            .find(|id| id.as_str() == value)
            .ok_or_else(|| UnknownSuiteId(value.to_string()))
    }
}

/// Why a suite row cannot be gated on instruction count alone.
///
/// Only rows whose contract is an actual elapsed-time property (input-to-present
/// latency, vsync cadence, or stall-avoidance deadline) remain time-gated; every
/// compute/editing/rendering-work row converts to `SuiteGateMetric::Instructions`.
#[derive(Clone, Copy, Debug, Deserialize, Display, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum NonConvertibleTimingReason {
    /// Per-keystroke command-dispatch-to-redisplay `p99` tail-latency
    /// distribution across 1,000 `self-insert-command` + `font-lock-ensure` +
    /// `(redisplay t)` steps under headless Weston (capturing GC, redisplay,
    /// and GPU-submission tail stalls that an aggregate instruction count
    /// cannot express).
    InputToRedisplayLatency,
}

/// Which metric (and gating mode) a suite row applies.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SuiteGateMetric {
    /// Gate on the scenario's default primary metric (legacy wall/CPU mode).
    #[default]
    ScenarioPrimary,
    /// Gate on retired user-space instructions (`MetricName::Instructions`),
    /// requiring `--hardware-counters` and rejecting any run that omits it.
    /// Wall/CPU time and cycles remain recorded in `context_metrics` with full
    /// spread (median + MAD) for human interpretation, never as a pass gate.
    Instructions,
    /// Non-gating report row: executes the full scenario and still rejects the
    /// suite if any correctness or infrastructure invariant fails (state
    /// assertion), while reporting the primary timing metric (with median, MAD,
    /// and full sample span) and hardware-counter context without failing the
    /// suite on timing regressions or drift.
    NonGatingReport,
}

impl SuiteGateMetric {
    pub const fn requires_hardware_counters(self) -> bool {
        matches!(self, Self::Instructions)
    }

    pub const fn is_gating(self) -> bool {
        matches!(self, Self::ScenarioPrimary | Self::Instructions)
    }

    pub fn metric_for(self, scenario_id: ScenarioId) -> MetricName {
        match self {
            Self::ScenarioPrimary | Self::NonGatingReport => scenario(scenario_id).primary_metric,
            Self::Instructions => MetricName::Instructions,
        }
    }
}

/// Measured multi-run A/A calibration inputs for an instruction-gated row.
///
/// Budgets are computed directly in code from these recorded measurements rather
/// than hand-typed as unverified literals:
/// - `budget = ceil_to_0.5%(max(tier_floor, 10 * max_rel_mad, 2 * max_span))`
/// - `drift  = ceil_to_0.5%(max(0.5, 2 * max_aa_drift, max_span))` when strictly
///   less than `budget`, else `None` (a drift ceiling >= per-run budget is
///   redundant).
///
/// The `tier_floor_percent` (`1.0%` for deterministic rows) is an explicit
/// noise-independent engineering policy tolerance for routine compiler/codegen
/// churn and instruction-for-cycle trade-offs, shared identically between
/// `SuiteId::Standard` and `SuiteId::OrgEditingGuard`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InstructionCalibration {
    /// Independent clean A/A runs backing these maxima (must be >= 2).
    pub runs: u32,
    /// Maximum samples per side across the calibration runs (must be >= 5).
    pub samples_per_side: u32,
    /// Maximum relative MAD (% of median) across baseline/candidate arms and runs.
    pub max_rel_mad_percent: f64,
    /// Maximum within-run sample span `(max - min) / min * 100` across runs.
    pub max_span_percent: f64,
    /// Maximum `|A/A percent_change|` across runs.
    pub max_aa_delta_percent: f64,
    /// Maximum `|drift|` between clean A/A runs.
    pub max_aa_drift_percent: f64,
    /// Noise-independent engineering floor (`%`).
    pub tier_floor_percent: f64,
}

const fn max_f64(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a >= b {
        a
    } else {
        b
    }
}

const fn ceil_to_half_percent(value: f64) -> f64 {
    if !value.is_finite() || value <= 0.0 {
        return f64::NAN;
    }
    let doubled = value * 2.0;
    let truncated = doubled as u64;
    let ceiled = if doubled - (truncated as f64) > 1e-12 {
        truncated + 1
    } else {
        truncated
    };
    (ceiled as f64) / 2.0
}

impl InstructionCalibration {
    pub const fn budget_percent(&self) -> f64 {
        let raw = max_f64(
            self.tier_floor_percent,
            max_f64(10.0 * self.max_rel_mad_percent, 2.0 * self.max_span_percent),
        );
        ceil_to_half_percent(raw)
    }

    pub const fn drift_budget_percent(&self) -> Option<f64> {
        let budget = self.budget_percent();
        let raw = max_f64(
            0.5,
            max_f64(2.0 * self.max_aa_drift_percent, self.max_span_percent),
        );
        let drift = ceil_to_half_percent(raw);
        if drift.is_finite() && budget.is_finite() && drift < budget {
            Some(drift)
        } else {
            None
        }
    }

    /// Deny-by-default validation: every calibrated instruction row must come
    /// from >= `min_runs` independent runs with >= 5 samples per side, finite
    /// non-negative measurements, a positive floor, and a computed budget
    /// strictly wider than its observed A/A span.
    pub fn validate(&self, min_runs: u32) -> Result<(), String> {
        if self.runs < min_runs {
            return Err(format!(
                "calibration requires at least {min_runs} independent clean A/A runs, got {}",
                self.runs
            ));
        }
        if self.samples_per_side < 5 {
            return Err(format!(
                "calibration requires at least 5 samples per side, got {}",
                self.samples_per_side
            ));
        }
        for (name, value) in [
            ("max_rel_mad_percent", self.max_rel_mad_percent),
            ("max_span_percent", self.max_span_percent),
            ("max_aa_delta_percent", self.max_aa_delta_percent),
            ("max_aa_drift_percent", self.max_aa_drift_percent),
        ] {
            if !value.is_finite() || value < 0.0 {
                return Err(format!(
                    "{name} must be finite and non-negative, got {value}"
                ));
            }
        }
        if !self.tier_floor_percent.is_finite() || self.tier_floor_percent <= 0.0 {
            return Err(format!(
                "tier_floor_percent must be finite and positive, got {}",
                self.tier_floor_percent
            ));
        }
        let budget = self.budget_percent();
        if !budget.is_finite() || budget <= 0.0 {
            return Err(format!(
                "computed budget_percent must be finite and positive, got {budget}"
            ));
        }
        if budget <= self.max_span_percent {
            return Err(format!(
                "computed budget ({budget:.2}%) must strictly exceed observed max_span_percent ({:.3}%)",
                self.max_span_percent
            ));
        }
        if let Some(drift) = self.drift_budget_percent()
            && (!drift.is_finite() || drift <= 0.0 || drift <= self.max_aa_drift_percent)
        {
            return Err(format!(
                "computed drift_budget_percent ({drift:.2}%) must exceed observed max_aa_drift_percent ({:.2}%)",
                self.max_aa_drift_percent
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SuiteScenario {
    pub scenario: ScenarioId,
    pub maximum_regression_percent: f64,
    /// How far this row may move against the PREVIOUS suite run before the
    /// suite fails, or `None` to record the drift without gating on it.
    ///
    /// The budget above compares the candidate against the baseline within one
    /// run, so a row that regresses a little every time never trips it. This is
    /// the ratchet that catches the accumulation, sized from multi-run clean
    /// A/A drift + span so clean A/A runs never false-trip it.
    pub maximum_drift_percent: Option<f64>,
    pub gate_metric: SuiteGateMetric,
    /// Per-row counter scope override when `EditLoop` does not cover the
    /// workload's measured phase (for example, `Startup` must count
    /// `WholeProcess` instructions because `editor-workloads.el` only runs a
    /// single `(redisplay t)` inside the edit-loop gate after startup ends).
    pub counter_scope_override: Option<CounterScope>,
    /// Required explanation whenever `gate_metric` is not `Instructions`.
    pub non_convertible_reason: Option<NonConvertibleTimingReason>,
    /// Required multi-run calibration descriptor for every `Instructions` row.
    pub calibration: Option<InstructionCalibration>,
}

impl SuiteScenario {
    /// Resolve the hardware counter scope for this row, preserving main-thread
    /// selection when a whole-process override applies.
    pub const fn effective_counter_scope(
        &self,
        requested: Option<CounterScope>,
    ) -> Option<CounterScope> {
        match (requested, self.counter_scope_override) {
            (Some(req), Some(CounterScope::WholeProcess)) if req.main_thread_only() => {
                Some(CounterScope::WholeProcessMainThread)
            }
            (Some(_), Some(override_scope)) => Some(override_scope),
            (counters, _) => counters,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SuiteRequest {
    pub(crate) suite: SuiteId,
    pub(crate) baseline_editor: PathBuf,
    pub(crate) candidate_editor: PathBuf,
    pub(crate) samples: ComparisonSampleCount,
    pub(crate) timeout: Duration,
    pub(crate) machine: MachinePolicy,
    pub(crate) counters: Option<CounterScope>,
    pub(crate) previous_suite: Option<PathBuf>,
    pub(crate) baseline_manifest: Option<PathBuf>,
    #[cfg(test)]
    pub(crate) guard_path_override: Option<std::ffi::OsString>,
}

impl SuiteRequest {
    pub fn new(
        suite: SuiteId,
        baseline_editor: impl Into<PathBuf>,
        candidate_editor: impl Into<PathBuf>,
        samples: ComparisonSampleCount,
    ) -> Self {
        Self {
            suite,
            baseline_editor: baseline_editor.into(),
            candidate_editor: candidate_editor.into(),
            samples,
            timeout: Duration::from_secs(300),
            machine: MachinePolicy::default(),
            counters: None,
            previous_suite: None,
            baseline_manifest: None,
            #[cfg(test)]
            guard_path_override: None,
        }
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

    pub fn with_previous_suite(mut self, previous_suite: Option<PathBuf>) -> Self {
        self.previous_suite = previous_suite;
        self
    }

    pub fn with_baseline_manifest(mut self, baseline_manifest: Option<PathBuf>) -> Self {
        self.baseline_manifest = baseline_manifest;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_guard_path_override(mut self, path: Option<std::ffi::OsString>) -> Self {
        self.guard_path_override = path;
        self
    }

    pub(super) fn guard_path_env(&self) -> Option<std::ffi::OsString> {
        #[cfg(test)]
        if let Some(override_path) = &self.guard_path_override {
            return Some(override_path.clone());
        }
        std::env::var_os("PATH")
    }

    /// Reject invalid suite configurations before any artifact directory or
    /// editor process is created.
    pub fn validate(&self) -> Result<(), PerfError> {
        let instruction_scenarios: Vec<ScenarioId> = self
            .suite
            .scenarios()
            .iter()
            .filter(|row| row.gate_metric.requires_hardware_counters())
            .map(|row| row.scenario)
            .collect();
        if !instruction_scenarios.is_empty() && self.counters.is_none() {
            return Err(PerfError::HardwareCountersRequired {
                suite: self.suite,
                scenarios: instruction_scenarios,
            });
        }
        if let (Some(expected), Some(actual)) = (self.suite.required_counter_scope(), self.counters)
        {
            let allowed = match self.suite {
                SuiteId::Standard => {
                    matches!(
                        actual,
                        CounterScope::EditLoop | CounterScope::EditLoopMainThread
                    )
                }
                SuiteId::OrgEditingGuard
                | SuiteId::ScrollingLongLinesGuard
                | SuiteId::ScrollingLongLinesJitlockGuard
                | SuiteId::RegexBufferGuard => actual == expected,
            };
            if !allowed {
                return Err(PerfError::CounterScopeMismatch {
                    suite: self.suite,
                    expected,
                    actual,
                });
            }
        }
        for row in self.suite.scenarios() {
            if row.gate_metric == SuiteGateMetric::Instructions {
                match row.calibration {
                    Some(calibration) => {
                        if let Err(reason) = calibration.validate(2) {
                            return Err(PerfError::SuiteCalibrationInvalid {
                                suite: self.suite,
                                scenario: row.scenario,
                                reason,
                            });
                        }
                    }
                    None if matches!(self.suite, SuiteId::Standard | SuiteId::OrgEditingGuard) => {
                        return Err(PerfError::SuiteCalibrationInvalid {
                            suite: self.suite,
                            scenario: row.scenario,
                            reason: "instruction-gated row is missing InstructionCalibration"
                                .to_string(),
                        });
                    }
                    None => {}
                }
                if !row.maximum_regression_percent.is_finite()
                    || row.maximum_regression_percent <= 0.0
                {
                    return Err(PerfError::SuiteCalibrationInvalid {
                        suite: self.suite,
                        scenario: row.scenario,
                        reason: format!(
                            "maximum_regression_percent must be finite and positive, got {}",
                            row.maximum_regression_percent
                        ),
                    });
                }
            }
        }
        if self.suite.requires_baseline_manifest() && self.baseline_manifest.is_none() {
            return Err(PerfError::BaselineManifestRequired { suite: self.suite });
        }
        Ok(())
    }

    pub(crate) fn comparison_request_for(
        &self,
        suite_scenario: &SuiteScenario,
        expected_baseline: Option<VerifiedBaselineManifest>,
        guard_tools: Option<ResolvedGuardTools>,
        canonical_candidate_editor: Option<&Path>,
    ) -> ComparisonRequest {
        let spec = scenario(suite_scenario.scenario);
        // Thread canonical absolute editor paths for manifest-pinned runs into
        // every downstream provenance check and execution command so verify and
        // exec cannot resolve relative paths against different directories
        // (process CWD vs workspace_root) on either arm.
        let baseline_editor = expected_baseline
            .as_ref()
            .map_or(self.baseline_editor.as_path(), |verified| {
                verified.binary_path.as_path()
            });
        let candidate_editor =
            canonical_candidate_editor.unwrap_or(self.candidate_editor.as_path());
        ComparisonRequest::new(
            suite_scenario.scenario,
            baseline_editor,
            candidate_editor,
            self.samples,
            spec.default_iterations,
        )
        .with_frontend(spec.default_frontend)
        .with_timeout(self.timeout)
        .with_machine_policy(self.machine.clone())
        .with_counters(suite_scenario.effective_counter_scope(self.counters))
        .with_primary_metric(
            suite_scenario
                .gate_metric
                .metric_for(suite_scenario.scenario),
        )
        .with_expected_baseline(expected_baseline)
        .with_guard_tools(guard_tools)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SuiteScenarioResult {
    pub scenario: ScenarioId,
    pub maximum_regression_percent: f64,
    /// Carried from the suite definition so the verdict can ratchet without
    /// re-deriving it, and so the artifact records what gate was in force.
    #[serde(default)]
    pub maximum_drift_percent: Option<f64>,
    #[serde(default)]
    pub gate_metric: SuiteGateMetric,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub non_convertible_reason: Option<NonConvertibleTimingReason>,
    /// Iteration count executed per run so readers can compute per-operation /
    /// per-key instruction rates directly from `gate_summary`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iterations: Option<u32>,
    pub percent_change: Option<f64>,
    /// Full median + MAD spread summary for the gating metric.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_summary: Option<ComparisonMetricSummary>,
    /// Non-gating context summaries (wall/CPU time and cycles with full median
    /// and MAD spread). Reported for human inspection; never evaluated by
    /// `evaluate_suite`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_metrics: Vec<ComparisonMetricSummary>,
    pub comparison_artifact: PathBuf,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SuiteHistoryLink {
    pub path: PathBuf,
    pub retained_path: PathBuf,
    pub suite_id: String,
    pub sha256: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Display, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SuiteDriftSkipReason {
    #[strum(to_string = "previous suite id differs from current suite")]
    SuiteChanged,
    #[strum(to_string = "previous baseline editor differs from current baseline")]
    BaselineEditorChanged,
    #[strum(to_string = "previous hardware counter scope differs from current")]
    CounterScopeChanged,
    #[strum(to_string = "scenario missing from previous suite artifact")]
    PreviousRowMissing,
    #[strum(to_string = "gate_metric changed between previous and current suite")]
    GateMetricChanged,
    #[strum(to_string = "scenario iteration count changed since previous suite")]
    IterationsChanged,
    #[strum(to_string = "previous scenario measurement was missing or invalid")]
    PreviousValueInvalid,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SuiteDriftSkip {
    pub scenario: ScenarioId,
    pub reason: SuiteDriftSkipReason,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SuiteDrift {
    pub scenario: ScenarioId,
    pub previous_percent_change: f64,
    pub current_percent_change: f64,
    pub drift_percent: f64,
    pub maximum_drift_percent: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SuiteRegression {
    pub scenario: ScenarioId,
    pub maximum_regression_percent: f64,
    pub actual_regression_percent: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum SuiteVerdict {
    Passed,
    Regressed {
        regressions: Vec<SuiteRegression>,
    },
    /// The suite is inside every per-run budget but has moved against the
    /// previous run by more than an armed row allows. This is the failure the
    /// budgets cannot see: repeated small regressions that each pass.
    Drifted {
        drifts: Vec<SuiteDrift>,
    },
    Rejected {
        scenarios: Vec<ScenarioId>,
    },
}

impl SuiteVerdict {
    pub const fn is_passed(&self) -> bool {
        matches!(self, Self::Passed)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SuiteArtifact {
    pub schema_version: u32,
    pub suite_id: String,
    pub suite: SuiteId,
    pub baseline_editor: PathBuf,
    pub candidate_editor: PathBuf,
    pub samples_per_side: ComparisonSampleCount,
    pub machine: MachinePolicy,
    pub counters: Option<CounterScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_loadavg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<MeasurementProvenance>,
    pub started_unix_ms: u128,
    pub total_elapsed_us: u128,
    pub previous_suite: Option<SuiteHistoryLink>,
    #[serde(default)]
    pub baseline_manifest: Option<VerifiedBaselineManifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_tools: Option<ResolvedGuardTools>,
    pub scenarios: Vec<SuiteScenarioResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_drifts: Vec<SuiteDriftSkip>,
    pub verdict: SuiteVerdict,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SuiteReport {
    pub artifact: SuiteArtifact,
    pub artifact_path: PathBuf,
}
