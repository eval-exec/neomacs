//! Scenario implementations: each module owns one workload family's
//! preparation, result schema, invariants, and measurements.

pub(crate) mod audit_hot_path;
pub(crate) mod bounded_search;
pub(crate) mod builtin_call;
pub(crate) mod bytecode;
pub(crate) mod editor_workload;
pub(crate) mod elisp_benchmarks;
pub(crate) mod green_thread;
pub(crate) mod gui_startup;
pub(crate) mod image_preview;
pub(crate) mod mx_tab;
pub(crate) mod org_journal;
pub(crate) mod regex_buffer;
pub(crate) mod rust_lsp;
pub(crate) mod scale_stress;
pub(crate) mod scrolling;
pub(crate) mod search_shape;
pub(crate) mod sustained_native_video;
pub(crate) mod vm_loop;

use serde::Deserialize;
use strum::Display;

use crate::CorrectnessMismatch;

/// The per-keystroke latency budget behind
/// [`crate::MetricName::InputLatencyOverBudgetCount`]: one millisecond, the
/// point at which a keystroke stops feeling immediate and past which every GNU
/// sample in this scenario but a handful lies.
pub(super) const INPUT_LATENCY_BUDGET_US: u64 = 1_000;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(super) enum ScenarioStatus {
    Ok,
    Error,
}

#[derive(Debug, Display, Eq, PartialEq)]
pub(super) enum ScenarioOutcome {
    #[strum(to_string = "ok")]
    Ok,
    #[strum(to_string = "error: {0}")]
    Error(String),
}

pub(super) fn scenario_outcome(
    status: ScenarioStatus,
    error: Option<String>,
) -> Result<ScenarioOutcome, String> {
    match (status, error) {
        (ScenarioStatus::Ok, None) => Ok(ScenarioOutcome::Ok),
        (ScenarioStatus::Ok, Some(_)) => Err("status `ok` requires a null error".to_string()),
        (ScenarioStatus::Error, Some(message)) if !message.trim().is_empty() => {
            Ok(ScenarioOutcome::Error(message))
        }
        (ScenarioStatus::Error, Some(_)) => {
            Err("status `error` requires a non-empty error".to_string())
        }
        (ScenarioStatus::Error, None) => {
            Err("status `error` requires a non-null error".to_string())
        }
    }
}

pub(super) fn deserialize_optional_error<'de, D>(
    deserializer: D,
) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer)
}

pub(super) fn require_positive_phase(
    mismatches: &mut Vec<CorrectnessMismatch>,
    invariant: &str,
    actual: u64,
) {
    if actual == 0 {
        mismatches.push(CorrectnessMismatch {
            invariant: invariant.to_string(),
            expected: "positive".to_string(),
            actual: actual.to_string(),
        });
    }
}

pub(super) fn mismatch<T>(
    mismatches: &mut Vec<CorrectnessMismatch>,
    invariant: &str,
    expected: T,
    actual: T,
) where
    T: PartialEq + std::fmt::Display,
{
    if expected != actual {
        mismatches.push(CorrectnessMismatch {
            invariant: invariant.to_string(),
            expected: expected.to_string(),
            actual: actual.to_string(),
        });
    }
}

pub(super) fn nearest_rank(sorted_samples: &[u64], percentile: f64) -> u64 {
    let rank = (percentile * sorted_samples.len() as f64).ceil() as usize;
    sorted_samples[rank.saturating_sub(1).min(sorted_samples.len() - 1)]
}

/// Omitted fields are legacy; a present field must be an unsigned integer.
/// In particular, six explicit nulls must not look like a legacy record.
fn deserialize_gc_boundary<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    <u64 as serde::Deserialize>::deserialize(deserializer).map(Some)
}

/// Legacy results omit every boundary. New results report complete, monotonic
/// count/time triples; a malformed delta cannot masquerade as no collection.
fn validate_gc_window(fields: [Option<u64>; 6]) -> Result<(), String> {
    if fields.iter().all(Option::is_none) {
        return Ok(());
    }
    let [
        Some(count_start),
        Some(count_end),
        Some(count_delta),
        Some(time_start),
        Some(time_end),
        Some(time_delta),
    ] = fields
    else {
        return Err("incomplete edit-loop GC boundaries".to_string());
    };
    if count_end.checked_sub(count_start) != Some(count_delta)
        || time_end.checked_sub(time_start) != Some(time_delta)
    {
        return Err("inconsistent edit-loop GC boundaries".to_string());
    }
    Ok(())
}

/// Preserve zero deltas and omit the whole optional series for legacy results.
fn append_gc_window_measurements(
    measurements: &mut Vec<crate::Measurement>,
    fields: [Option<u64>; 6],
) {
    use crate::MetricName;
    let names = [
        MetricName::GcsDoneStart,
        MetricName::GcsDoneEnd,
        MetricName::GcsDoneDelta,
        MetricName::GcElapsedStart,
        MetricName::GcElapsedEnd,
        MetricName::GcElapsedDelta,
    ];
    for (name, value) in names.into_iter().zip(fields) {
        if let Some(value) = value {
            measurements.push(crate::Measurement {
                name,
                value: value as f64,
                unit: name.canonical_unit(),
            });
        }
    }
}

#[cfg(test)]
#[path = "tests/gc_boundary_test.rs"]
mod gc_window_tests;
