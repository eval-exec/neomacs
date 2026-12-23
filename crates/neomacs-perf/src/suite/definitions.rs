//! Committed suite definitions and multi-run A/A calibration tables.

use crate::{CounterScope, ScenarioId};

use super::model::{
    InstructionCalibration, NonConvertibleTimingReason, SuiteGateMetric, SuiteScenario,
};

const ORG_EDITING_CALIBRATION: InstructionCalibration = InstructionCalibration {
    runs: 2,
    samples_per_side: 5,
    max_rel_mad_percent: 0.0073,
    max_span_percent: 0.068,
    max_aa_delta_percent: 0.00,
    max_aa_drift_percent: 0.00,
    tier_floor_percent: 1.0,
};

const ORG_EDITING_HEAVY_CALIBRATION: InstructionCalibration = InstructionCalibration {
    runs: 2,
    samples_per_side: 5,
    max_rel_mad_percent: 0.0259,
    max_span_percent: 0.075,
    max_aa_delta_percent: 0.01,
    max_aa_drift_percent: 0.00,
    tier_floor_percent: 1.0,
};

// All 22 instruction-gated rows compute their budgets directly in Rust via
// `InstructionCalibration::budget_percent()` and `drift_budget_percent()` from
// multi-run clean A/A maxima on Matrix (Intel i9-14900K, Linux 6.18.64, CPU 0,
// governor=performance):
// - 2 independent full-suite n=5 clean A/A runs (loadavg 53.9->25.7 and
//   27.6->9.4), plus
// - an additional n=10 clean A/A run for all 5 bimodal/higher-spread rows
//   (`startup`, `mx-tab-completion`, `magit-status-heavy`,
//   `rust-lsp-typing-heavy`, `sustained-editing`).
//
// `GuiInputLatency` stays in the suite as `SuiteGateMetric::NonGatingReport`:
// it still executes all 1,000 edits + redisplays under Weston (failing the
// suite on any correctness/infra rejection) while reporting its `p99` latency
// and full span non-gating because clean A/A spanned 73.0%-411.6%
// (`(max - min) / min * 100`).
pub(super) const STANDARD_SCENARIOS: &[SuiteScenario] = &[
    instruction_calibrated(
        ScenarioId::RustLspTyping,
        InstructionCalibration {
            runs: 4,
            samples_per_side: 5,
            max_rel_mad_percent: 0.0567,
            max_span_percent: 0.620,
            max_aa_delta_percent: 0.07,
            max_aa_drift_percent: 0.07,
            tier_floor_percent: 1.0,
        },
    ),
    instruction_calibrated(
        ScenarioId::RustLspTypingHeavy,
        InstructionCalibration {
            runs: 3,
            samples_per_side: 10,
            max_rel_mad_percent: 0.3960,
            max_span_percent: 1.710,
            max_aa_delta_percent: 0.06,
            max_aa_drift_percent: 0.04,
            tier_floor_percent: 1.0,
        },
    ),
    instruction_calibrated(
        ScenarioId::MxTabCompletion,
        InstructionCalibration {
            runs: 3,
            samples_per_side: 10,
            max_rel_mad_percent: 1.2655,
            max_span_percent: 4.865,
            max_aa_delta_percent: 1.78,
            max_aa_drift_percent: 3.45,
            tier_floor_percent: 1.0,
        },
    ),
    instruction_calibrated(
        ScenarioId::MxTabCompletionSteady,
        InstructionCalibration {
            runs: 4,
            samples_per_side: 5,
            max_rel_mad_percent: 0.2065,
            max_span_percent: 0.470,
            max_aa_delta_percent: 0.21,
            max_aa_drift_percent: 0.27,
            tier_floor_percent: 1.0,
        },
    ),
    instruction_calibrated(
        ScenarioId::Scrolling,
        InstructionCalibration {
            runs: 2,
            samples_per_side: 5,
            max_rel_mad_percent: 0.1706,
            max_span_percent: 0.649,
            max_aa_delta_percent: 0.17,
            max_aa_drift_percent: 0.22,
            tier_floor_percent: 1.0,
        },
    ),
    instruction_calibrated(
        ScenarioId::BytecodeCallLoop,
        InstructionCalibration {
            runs: 2,
            samples_per_side: 5,
            max_rel_mad_percent: 0.0001,
            max_span_percent: 0.000,
            max_aa_delta_percent: 0.00,
            max_aa_drift_percent: 0.00,
            tier_floor_percent: 1.0,
        },
    ),
    instruction_calibrated(
        ScenarioId::EditingSimulation,
        InstructionCalibration {
            runs: 2,
            samples_per_side: 5,
            max_rel_mad_percent: 0.0059,
            max_span_percent: 0.036,
            max_aa_delta_percent: 0.00,
            max_aa_drift_percent: 0.00,
            tier_floor_percent: 1.0,
        },
    ),
    // Startup work happens before the edit-loop gate opens; counting
    // WholeProcess instructions gates real startup instead of an empty redisplay.
    instruction_calibrated_with_scope(
        ScenarioId::Startup,
        InstructionCalibration {
            runs: 5,
            samples_per_side: 10,
            max_rel_mad_percent: 2.9247,
            max_span_percent: 16.134,
            max_aa_delta_percent: 13.68,
            max_aa_drift_percent: 16.69,
            tier_floor_percent: 1.0,
        },
        CounterScope::WholeProcess,
    ),
    instruction_calibrated(
        ScenarioId::SustainedEditing,
        InstructionCalibration {
            runs: 5,
            samples_per_side: 10,
            max_rel_mad_percent: 0.1554,
            max_span_percent: 5.285,
            max_aa_delta_percent: 0.07,
            max_aa_drift_percent: 0.12,
            tier_floor_percent: 1.0,
        },
    ),
    // Non-convertible & non-gating report: p99 command-dispatch-to-redisplay
    // tail latency under Weston spanned 73.0%-411.6% (`(max - min) / min * 100`)
    // on clean A/A. Keep the row in the suite as a correctness/state assertion
    // (rejecting failed redisplays) while reporting p99 latency + span non-gating.
    non_gating_report(
        ScenarioId::GuiInputLatency,
        NonConvertibleTimingReason::InputToRedisplayLatency,
    ),
    instruction_calibrated_ratcheted(ScenarioId::OrgEditing, ORG_EDITING_CALIBRATION),
    instruction_calibrated_ratcheted(ScenarioId::OrgEditingHeavy, ORG_EDITING_HEAVY_CALIBRATION),
    instruction_calibrated_ratcheted(
        ScenarioId::MagitStatus,
        InstructionCalibration {
            runs: 2,
            samples_per_side: 5,
            max_rel_mad_percent: 0.0640,
            max_span_percent: 0.191,
            max_aa_delta_percent: 0.04,
            max_aa_drift_percent: 0.02,
            tier_floor_percent: 1.0,
        },
    ),
    instruction_calibrated_ratcheted(
        ScenarioId::OrgJournalOpen,
        InstructionCalibration {
            runs: 2,
            samples_per_side: 5,
            max_rel_mad_percent: 0.0101,
            max_span_percent: 0.116,
            max_aa_delta_percent: 0.02,
            max_aa_drift_percent: 0.02,
            tier_floor_percent: 1.0,
        },
    ),
    instruction_calibrated_ratcheted(
        ScenarioId::LargeFileEditing,
        InstructionCalibration {
            runs: 2,
            samples_per_side: 5,
            max_rel_mad_percent: 0.0085,
            max_span_percent: 0.034,
            max_aa_delta_percent: 0.01,
            max_aa_drift_percent: 0.01,
            tier_floor_percent: 1.0,
        },
    ),
    instruction_calibrated_ratcheted(
        ScenarioId::Indentation,
        InstructionCalibration {
            runs: 2,
            samples_per_side: 5,
            max_rel_mad_percent: 0.0278,
            max_span_percent: 0.074,
            max_aa_delta_percent: 0.01,
            max_aa_drift_percent: 0.01,
            tier_floor_percent: 1.0,
        },
    ),
    instruction_calibrated_ratcheted(
        ScenarioId::RegexSearch,
        InstructionCalibration {
            runs: 2,
            samples_per_side: 5,
            max_rel_mad_percent: 0.0443,
            max_span_percent: 0.188,
            max_aa_delta_percent: 0.00,
            max_aa_drift_percent: 0.00,
            tier_floor_percent: 1.0,
        },
    ),
    instruction_calibrated_ratcheted(
        ScenarioId::MagitStatusCompiled,
        InstructionCalibration {
            runs: 2,
            samples_per_side: 5,
            max_rel_mad_percent: 0.1442,
            max_span_percent: 0.335,
            max_aa_delta_percent: 0.07,
            max_aa_drift_percent: 0.08,
            tier_floor_percent: 1.0,
        },
    ),
    instruction_calibrated_ratcheted(
        ScenarioId::MagitStatusHeavy,
        InstructionCalibration {
            runs: 3,
            samples_per_side: 10,
            max_rel_mad_percent: 0.5535,
            max_span_percent: 2.427,
            max_aa_delta_percent: 1.67,
            max_aa_drift_percent: 1.86,
            tier_floor_percent: 1.0,
        },
    ),
    instruction_calibrated_ratcheted(
        ScenarioId::FileOpen,
        InstructionCalibration {
            runs: 2,
            samples_per_side: 5,
            max_rel_mad_percent: 0.0145,
            max_span_percent: 0.037,
            max_aa_delta_percent: 0.00,
            max_aa_drift_percent: 0.00,
            tier_floor_percent: 1.0,
        },
    ),
    instruction_calibrated_ratcheted(
        ScenarioId::ProcessOutput,
        InstructionCalibration {
            runs: 2,
            samples_per_side: 5,
            max_rel_mad_percent: 0.0498,
            max_span_percent: 0.148,
            max_aa_delta_percent: 0.02,
            max_aa_drift_percent: 0.01,
            tier_floor_percent: 1.0,
        },
    ),
    instruction_calibrated_ratcheted(
        ScenarioId::OrgJournalOpenCompiled,
        InstructionCalibration {
            runs: 2,
            samples_per_side: 5,
            max_rel_mad_percent: 0.0514,
            max_span_percent: 0.157,
            max_aa_delta_percent: 0.03,
            max_aa_drift_percent: 0.05,
            tier_floor_percent: 1.0,
        },
    ),
    instruction_calibrated_ratcheted(
        ScenarioId::LspJsonRpc,
        InstructionCalibration {
            runs: 2,
            samples_per_side: 5,
            max_rel_mad_percent: 0.1364,
            max_span_percent: 0.375,
            max_aa_delta_percent: 0.15,
            max_aa_drift_percent: 0.14,
            tier_floor_percent: 1.0,
        },
    ),
];

pub(super) const ORG_EDITING_GUARD_SCENARIOS: &[SuiteScenario] = &[
    instruction_calibrated(ScenarioId::OrgEditing, ORG_EDITING_CALIBRATION),
    instruction_calibrated(ScenarioId::OrgEditingHeavy, ORG_EDITING_HEAVY_CALIBRATION),
];

/// Issue #702 long-line truncated scroll regression guard.
///
/// Gates strictly on retired user-space instructions (`MetricName::Instructions`,
/// `CounterScope::EditLoop`) with a +2.0% regression budget: retired
/// instructions on this deterministic loop are load-insensitive (< 0.1%
/// run-to-run variance) unlike TUI wall time (5-17% under ambient host load),
/// so +2.0% catches real layout/horizon/right-edge/overlay regressions without
/// flaking on allocator/GC boundary drift.
///
/// Scope boundary: `scrolling-long-lines` runs in `fundamental-mode` with
/// pre-propertized lines, so this guard covers the layout/truncation/horizon/
/// right-edge-marker/overlay-route path (84.6% of instructions / 52.1% of
/// cycles in Issue #702). It does NOT exercise `jit-lock` lazy fontification
/// or guard `RowsFontificationDemand::ensure` CoW/realloc (`58.99%` of cache
/// misses on 71k-line Magit logs).
pub(super) const SCROLLING_LONG_LINES_GUARD_SCENARIOS: &[SuiteScenario] =
    &[instruction_gated(ScenarioId::ScrollingLongLines, 2.0)];

/// Issue #702 long-line truncated scroll + lazy `jit-lock` regression guard.
///
/// Complements `SCROLLING_LONG_LINES_GUARD_SCENARIOS` by gating the live
/// `jit-lock` `put-text-property` + 10,000-overlay B+ tree + `IntervalTree`
/// fontification path on retired user-space instructions
/// (`MetricName::Instructions`, `CounterScope::EditLoop`, +2.0% budget).
pub(super) const SCROLLING_LONG_LINES_JITLOCK_GUARD_SCENARIOS: &[SuiteScenario] =
    &[instruction_gated(
        ScenarioId::ScrollingLongLinesJitlock,
        2.0,
    )];

/// Whole-buffer regexp regression guard.
///
/// The standard board's `regex-search` row runs one pattern whose literal
/// prefix keeps the matcher idle. These rows cover candidate scanning, the
/// matcher's loops, backward and folded searches, and `looking-at`. They use
/// the fixed budget of the other standalone guards until they have an A/A
/// calibration on the controlled Linux host.
pub(super) const REGEX_BUFFER_GUARD_SCENARIOS: &[SuiteScenario] = &[
    instruction_gated(ScenarioId::RegexBufferForward, 2.0),
    instruction_gated(ScenarioId::RegexBufferForwardCasefold, 2.0),
    instruction_gated(ScenarioId::RegexBufferNumbers, 2.0),
    instruction_gated(ScenarioId::RegexBufferBackward, 2.0),
    instruction_gated(ScenarioId::RegexBufferLookingAt, 2.0),
];

/// A standalone guard row gated directly on retired user-space instructions
/// with an explicit fixed regression budget.
const fn instruction_gated(scenario: ScenarioId, maximum_regression_percent: f64) -> SuiteScenario {
    SuiteScenario {
        scenario,
        maximum_regression_percent,
        maximum_drift_percent: None,
        gate_metric: SuiteGateMetric::Instructions,
        counter_scope_override: None,
        non_convertible_reason: None,
        calibration: None,
    }
}

/// A row whose contract is a genuine elapsed-time / tail-latency property that
/// instruction counts cannot express and whose relative A/A noise cannot gate
/// CI reliably: kept in the suite as a correctness/state assertion with
/// non-gating latency + span reporting.
const fn non_gating_report(
    scenario: ScenarioId,
    reason: NonConvertibleTimingReason,
) -> SuiteScenario {
    SuiteScenario {
        scenario,
        maximum_regression_percent: 0.0,
        maximum_drift_percent: None,
        gate_metric: SuiteGateMetric::NonGatingReport,
        counter_scope_override: None,
        non_convertible_reason: Some(reason),
        calibration: None,
    }
}

/// A deterministic row gated on retired user-space instructions with both
/// per-run budget and drift ratchet derived in code from multi-run calibration.
const fn instruction_calibrated_ratcheted(
    scenario: ScenarioId,
    calibration: InstructionCalibration,
) -> SuiteScenario {
    SuiteScenario {
        scenario,
        maximum_regression_percent: calibration.budget_percent(),
        maximum_drift_percent: calibration.drift_budget_percent(),
        gate_metric: SuiteGateMetric::Instructions,
        counter_scope_override: None,
        non_convertible_reason: None,
        calibration: Some(calibration),
    }
}

/// A deterministic row gated directly on retired user-space instructions using
/// a budget derived in code from multi-run calibration.
const fn instruction_calibrated(
    scenario: ScenarioId,
    calibration: InstructionCalibration,
) -> SuiteScenario {
    SuiteScenario {
        scenario,
        maximum_regression_percent: calibration.budget_percent(),
        maximum_drift_percent: None,
        gate_metric: SuiteGateMetric::Instructions,
        counter_scope_override: None,
        non_convertible_reason: None,
        calibration: Some(calibration),
    }
}

/// An instruction-gated row that requires a specific hardware counter scope.
const fn instruction_calibrated_with_scope(
    scenario: ScenarioId,
    calibration: InstructionCalibration,
    counter_scope: CounterScope,
) -> SuiteScenario {
    SuiteScenario {
        scenario,
        maximum_regression_percent: calibration.budget_percent(),
        maximum_drift_percent: None,
        gate_metric: SuiteGateMetric::Instructions,
        counter_scope_override: Some(counter_scope),
        non_convertible_reason: None,
        calibration: Some(calibration),
    }
}
