//! The `scale-*` rows: ordinary editing primitives at extreme input sizes.
//!
//! Ported from the batch workloads Romacs published in its
//! `doc/benchmarks.md` ("Editing at scale", December 2026). Like
//! `elisp_benchmarks`, this repository did not design them, and they probe
//! the O(n)-inside-a-primitive cases (folds, overlays, very long lines, deep
//! Org buffers) that the in-house rows never reach.
//!
//! The fixture checks every answer against a value derived from how its input
//! was built, requires every iteration to return the same answers, and
//! reports their SHA-256 so runs of two editors can be compared for agreement
//! as well as for speed. This module re-checks the answer COUNT per row, so a
//! fixture that silently answered fewer questions cannot pass as a speed-up.
//!
//! All rows stay out of `STANDARD_SCENARIOS`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use neomacs_melpa_test_support::MelpaSandbox;
use serde::{Deserialize, Serialize};

use crate::catalog::ScaleStressScenario;
use crate::harness::{
    CorrectnessMismatch, EditorProvenance, HostProvenance, Measurement, MetricName, MetricUnit,
    PreparedScenario, PreparedWorkload, RunRequest, SCENARIO_RESULT_SCHEMA_VERSION, ScenarioId,
    ScenarioOutcome, ScenarioStatus, collect_editor_provenance, collect_host_provenance,
    deserialize_optional_error, mismatch, prepare_gui_runtime_directory, scenario_outcome,
    sha256_file,
};

const FIXTURE: &str = "crates/neomacs-perf/fixtures/scale-stress.el";
const ORG_NEWS: &str = "etc/ORG-NEWS";

fn copy_input(source: &Path, destination: &Path) -> Result<(), String> {
    if !source.is_file() {
        return Err(format!("missing committed input {}", source.display()));
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact."
    )]
    fs::copy(source, destination).map_err(|error| {
        format!(
            "failed to copy {} to {}: {error}",
            source.display(),
            destination.display()
        )
    })?;
    Ok(())
}

pub(crate) fn prepare(
    workspace_root: &Path,
    request: &RunRequest,
    run_directory: &Path,
) -> Result<PreparedScenario, String> {
    let sandbox = MelpaSandbox::new(&format!("perf-{}", request.scenario))?;
    let editor = collect_editor_provenance(request.editor(), &sandbox)?;

    let fixture_source = workspace_root.join(FIXTURE);
    let fixture = run_directory.join("scale-stress.el");
    copy_input(&fixture_source, &fixture)?;

    // Copied, so the measured input cannot change under a running series and
    // its digest below names exactly what both editors read.
    let org_news_source = workspace_root.join(ORG_NEWS);
    let org_news = run_directory.join("ORG-NEWS");
    copy_input(&org_news_source, &org_news)?;

    let provenance = run_directory.join("input-provenance.json");
    let manifest = ScaleStressInputProvenanceManifest {
        editor,
        host: collect_host_provenance(request.machine_policy()),
        workload_source: FIXTURE,
        workload_source_sha256: sha256_file(&fixture)?,
        org_news_source: ORG_NEWS,
        org_news_sha256: sha256_file(&org_news)?,
        origin: "Romacs doc/benchmarks.md, \"Editing at scale\" (December 2026)",
        environment_policy: "closed-v1",
        passthrough_environment: request
            .benchmark_environment()
            .into_iter()
            .map(|(name, value)| (name.to_string(), value.to_string_lossy().into_owned()))
            .collect(),
    };
    let manifest_json = serde_json::to_vec_pretty(&manifest)
        .map_err(|error| format!("failed to serialize input provenance: {error}"))?;
    #[expect(
        clippy::disallowed_methods,
        reason = "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact."
    )]
    fs::write(&provenance, manifest_json).map_err(|error| {
        format!(
            "failed to write input provenance {}: {error}",
            provenance.display()
        )
    })?;

    Ok(PreparedScenario {
        fixture,
        provenance,
        result: run_directory.join("scenario-result.json"),
        sentinel: run_directory.join("completed"),
        terminal_bytes: run_directory.join("terminal.ansi"),
        gui_app_log: run_directory.join("gui-app.log"),
        gui_weston_log: run_directory.join("weston.log"),
        gui_runtime_directory: prepare_gui_runtime_directory(workspace_root)?,
        sandbox,
        workload: PreparedWorkload::ScaleStress { org_news },
    })
}

#[derive(Debug, Deserialize)]
#[serde(try_from = "ScaleStressResultWire")]
pub(crate) struct ScaleStressResult {
    schema_version: u32,
    scenario: ScenarioId,
    outcome: ScenarioOutcome,
    iterations: u32,
    /// Read by the harness's `#[cfg(test)]` elapsed-time helper.
    pub(crate) elapsed_us: u64,
    elapsed_wall_us: u64,
    gc_window: [u64; 6],
    answer_count: u64,
    answer_sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScaleStressResultWire {
    schema_version: u32,
    scenario: ScenarioId,
    status: ScenarioStatus,
    iterations: u32,
    elapsed_us: u64,
    elapsed_wall_us: u64,
    gcs_done_start: u64,
    gcs_done_end: u64,
    gcs_done_delta: u64,
    gc_elapsed_us_start: u64,
    gc_elapsed_us_end: u64,
    gc_elapsed_us_delta: u64,
    answer_count: u64,
    answer_sha256: String,
    #[serde(deserialize_with = "deserialize_optional_error", rename = "error")]
    error: Option<String>,
}

impl TryFrom<ScaleStressResultWire> for ScaleStressResult {
    type Error = String;

    fn try_from(wire: ScaleStressResultWire) -> Result<Self, Self::Error> {
        let gc_window = [
            wire.gcs_done_start,
            wire.gcs_done_end,
            wire.gcs_done_delta,
            wire.gc_elapsed_us_start,
            wire.gc_elapsed_us_end,
            wire.gc_elapsed_us_delta,
        ];
        super::validate_gc_window(gc_window.map(Some))?;
        Ok(Self {
            schema_version: wire.schema_version,
            scenario: wire.scenario,
            outcome: scenario_outcome(wire.status, wire.error)?,
            iterations: wire.iterations,
            elapsed_us: wire.elapsed_us,
            elapsed_wall_us: wire.elapsed_wall_us,
            gc_window,
            answer_count: wire.answer_count,
            answer_sha256: wire.answer_sha256,
        })
    }
}

#[derive(Serialize)]
struct ScaleStressInputProvenanceManifest<'a> {
    editor: EditorProvenance,
    host: HostProvenance,
    workload_source: &'a str,
    workload_source_sha256: String,
    org_news_source: &'a str,
    org_news_sha256: String,
    origin: &'a str,
    environment_policy: &'a str,
    passthrough_environment: BTreeMap<String, String>,
}

pub(crate) fn validate_scale_stress_result(
    request: &RunRequest,
    scenario: ScaleStressScenario,
    result: &ScaleStressResult,
) -> Vec<CorrectnessMismatch> {
    let mut mismatches = Vec::new();
    mismatch(
        &mut mismatches,
        "scenario-result-schema",
        SCENARIO_RESULT_SCHEMA_VERSION,
        result.schema_version,
    );
    mismatch(
        &mut mismatches,
        "scenario-id",
        request.scenario.workload_str(),
        result.scenario.as_str(),
    );
    mismatch(
        &mut mismatches,
        "scenario-outcome",
        &ScenarioOutcome::Ok,
        &result.outcome,
    );
    mismatch(
        &mut mismatches,
        "iterations",
        request.iterations.get(),
        result.iterations,
    );
    mismatch(
        &mut mismatches,
        "answer-count",
        scenario.answer_count(),
        result.answer_count,
    );
    if result.answer_sha256.len() != 64
        || !result
            .answer_sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        mismatches.push(CorrectnessMismatch {
            invariant: "answer-sha256".to_string(),
            expected: "64 hex digits".to_string(),
            actual: result.answer_sha256.clone(),
        });
    }
    crate::harness::require_positive_phase(
        &mut mismatches,
        "elapsed-wall-time",
        result.elapsed_wall_us,
    );
    mismatches
}

pub(crate) fn valid_scale_stress_measurements(
    result: &ScaleStressResult,
    wall_elapsed_us: u128,
) -> Vec<Measurement> {
    let iterations = u64::from(result.iterations).max(1) as f64;
    let mut measurements = vec![
        Measurement {
            name: MetricName::ProcessWallTime,
            value: wall_elapsed_us as f64,
            unit: MetricUnit::Microseconds,
        },
        Measurement {
            name: MetricName::WorkloadWallTime,
            value: result.elapsed_wall_us as f64,
            unit: MetricUnit::Microseconds,
        },
        Measurement {
            name: MetricName::PerOperationWallTime,
            value: result.elapsed_wall_us as f64 / iterations,
            unit: MetricUnit::MicrosecondsPerOperation,
        },
        Measurement {
            name: MetricName::WorkloadCpuTime,
            value: result.elapsed_us as f64,
            unit: MetricUnit::Microseconds,
        },
        Measurement {
            name: MetricName::PerOperationCpuTime,
            value: result.elapsed_us as f64 / iterations,
            unit: MetricUnit::MicrosecondsPerOperation,
        },
        Measurement {
            name: MetricName::OperationCount,
            value: f64::from(result.iterations),
            unit: MetricUnit::Count,
        },
        Measurement {
            name: MetricName::Iterations,
            value: f64::from(result.iterations),
            unit: MetricUnit::Count,
        },
    ];
    super::append_gc_window_measurements(&mut measurements, result.gc_window.map(Some));
    measurements
}

#[cfg(test)]
#[path = "scale_stress/tests/scale_stress_test.rs"]
mod tests;
