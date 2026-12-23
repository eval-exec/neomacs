//! Diagnostic batch rows for three measured hot paths. They stay out of the
//! standard suite: the rows publish timings for costs the editor still pays,
//! and they check only results both GNU Emacs and Neomacs currently share.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use neomacs_melpa_test_support::MelpaSandbox;
use serde::{Deserialize, Serialize};

use crate::catalog::AuditHotPathScenario;
use crate::harness::{
    CorrectnessMismatch, EditorProvenance, HostProvenance, Measurement, MetricName,
    PreparedScenario, PreparedWorkload, RunRequest, SCENARIO_RESULT_SCHEMA_VERSION, ScenarioId,
    ScenarioOutcome, ScenarioStatus, collect_editor_provenance, collect_host_provenance,
    deserialize_optional_error, mismatch, prepare_gui_runtime_directory, scenario_outcome,
    sha256_file,
};

pub(crate) const FILE_BUFFER_COUNT: usize = 800;
pub(crate) const ASCII_LINE_BYTES: usize = 3200;

pub(crate) fn prepare(
    workspace_root: &Path,
    request: &RunRequest,
    run_directory: &Path,
) -> Result<PreparedScenario, String> {
    let sandbox = MelpaSandbox::new(&format!("perf-{}", request.scenario))?;
    let editor = collect_editor_provenance(request.editor(), &sandbox)?;
    let workload_source = "crates/neomacs-perf/fixtures/audit-hot-path.el";
    let fixture_source = workspace_root.join(workload_source);
    if !fixture_source.is_file() {
        return Err(format!(
            "missing committed performance fixture {}",
            fixture_source.display()
        ));
    }
    let fixture = run_directory.join("audit-hot-path.el");
    #[expect(
        clippy::disallowed_methods,
        reason = "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact."
    )]
    fs::copy(&fixture_source, &fixture).map_err(|error| {
        format!(
            "failed to copy performance fixture {} to {}: {error}",
            fixture_source.display(),
            fixture.display()
        )
    })?;
    let provenance = run_directory.join("input-provenance.json");
    let provenance_manifest = AuditHotPathInputProvenanceManifest {
        editor,
        host: collect_host_provenance(request.machine_policy()),
        workload_source,
        workload_source_sha256: sha256_file(&fixture)?,
        file_buffer_count: FILE_BUFFER_COUNT,
        ascii_line_bytes: ASCII_LINE_BYTES,
        environment_policy: "closed-v1",
        passthrough_environment: request
            .benchmark_environment()
            .into_iter()
            .map(|(name, value)| (name.to_string(), value.to_string_lossy().into_owned()))
            .collect(),
    };
    let provenance_json = serde_json::to_vec_pretty(&provenance_manifest)
        .map_err(|error| format!("failed to serialize input provenance: {error}"))?;
    #[expect(
        clippy::disallowed_methods,
        reason = "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact."
    )]
    fs::write(&provenance, provenance_json).map_err(|error| {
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
        workload: PreparedWorkload::FixtureOnly,
    })
}

#[derive(Serialize)]
struct AuditHotPathInputProvenanceManifest<'a> {
    editor: EditorProvenance,
    host: HostProvenance,
    workload_source: &'a str,
    workload_source_sha256: String,
    file_buffer_count: usize,
    ascii_line_bytes: usize,
    environment_policy: &'a str,
    passthrough_environment: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(try_from = "AuditHotPathResultWire")]
pub(crate) struct AuditHotPathResult {
    wire: AuditHotPathResultWire,
    outcome: ScenarioOutcome,
    gc_window: [u64; 6],
}

#[cfg(test)]
impl AuditHotPathResult {
    pub(crate) const fn elapsed_us(&self) -> u64 {
        self.wire.elapsed_us
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AuditHotPathResultWire {
    schema_version: u32,
    scenario: ScenarioId,
    status: ScenarioStatus,
    iterations: u32,
    elapsed_us: u64,
    elapsed_wall_us: u64,
    completed_operations: u32,
    file_buffer_count: usize,
    ascii_line_bytes: usize,
    eq_reuse_count: u32,
    gcs_done_start: u64,
    gcs_done_end: u64,
    gcs_done_delta: u64,
    gc_elapsed_us_start: u64,
    gc_elapsed_us_end: u64,
    gc_elapsed_us_delta: u64,
    bytecode_compiled: bool,
    #[serde(deserialize_with = "deserialize_optional_error", rename = "error")]
    error: Option<String>,
}

impl TryFrom<AuditHotPathResultWire> for AuditHotPathResult {
    type Error = String;

    fn try_from(mut wire: AuditHotPathResultWire) -> Result<Self, Self::Error> {
        let gc_window = [
            wire.gcs_done_start,
            wire.gcs_done_end,
            wire.gcs_done_delta,
            wire.gc_elapsed_us_start,
            wire.gc_elapsed_us_end,
            wire.gc_elapsed_us_delta,
        ];
        super::validate_gc_window(gc_window.map(Some))?;
        let outcome = scenario_outcome(wire.status, wire.error.take())?;
        Ok(Self {
            wire,
            outcome,
            gc_window,
        })
    }
}

pub(crate) fn validate(
    request: &RunRequest,
    scenario: AuditHotPathScenario,
    result: &AuditHotPathResult,
) -> Vec<CorrectnessMismatch> {
    let r = &result.wire;
    let mut mismatches = Vec::new();
    mismatch(
        &mut mismatches,
        "scenario-result-schema",
        SCENARIO_RESULT_SCHEMA_VERSION,
        r.schema_version,
    );
    mismatch(
        &mut mismatches,
        "scenario-id",
        scenario.scenario_id(),
        r.scenario,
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
        r.iterations,
    );
    mismatch(
        &mut mismatches,
        "completed-operations",
        request.iterations.get(),
        r.completed_operations,
    );
    mismatch(
        &mut mismatches,
        "file-buffer-count",
        FILE_BUFFER_COUNT,
        r.file_buffer_count,
    );
    mismatch(
        &mut mismatches,
        "ascii-line-bytes",
        ASCII_LINE_BYTES,
        r.ascii_line_bytes,
    );
    mismatch(
        &mut mismatches,
        "bytecode-compiled",
        true,
        r.bytecode_compiled,
    );
    match scenario {
        AuditHotPathScenario::GetFileBufferManyBuffers
        | AuditHotPathScenario::FindCompositionLongAsciiLine => {
            mismatch(&mut mismatches, "eq-reuse-count", 0, r.eq_reuse_count);
        }
        AuditHotPathScenario::FindCompositionCombiningRepeat => {
            if r.eq_reuse_count >= r.iterations {
                mismatches.push(CorrectnessMismatch {
                    invariant: "eq-reuse-count".to_string(),
                    expected: format!("< {}", r.iterations),
                    actual: r.eq_reuse_count.to_string(),
                });
            }
        }
    }
    crate::harness::require_positive_phase(&mut mismatches, "elapsed-cpu-time", r.elapsed_us);
    crate::harness::require_positive_phase(&mut mismatches, "elapsed-wall-time", r.elapsed_wall_us);
    mismatches
}

pub(crate) fn measurements(result: &AuditHotPathResult, process_us: u128) -> Vec<Measurement> {
    let r = &result.wire;
    let mut measurements = [
        (MetricName::ProcessWallTime, process_us as f64),
        (MetricName::WorkloadCpuTime, r.elapsed_us as f64),
        (MetricName::WorkloadWallTime, r.elapsed_wall_us as f64),
        (
            MetricName::PerOperationCpuTime,
            r.elapsed_us as f64 / f64::from(r.iterations),
        ),
        (
            MetricName::PerOperationWallTime,
            r.elapsed_wall_us as f64 / f64::from(r.iterations),
        ),
        (
            MetricName::OperationCount,
            f64::from(r.completed_operations),
        ),
        (MetricName::Iterations, f64::from(r.iterations)),
    ]
    .into_iter()
    .map(|(name, value)| Measurement {
        name,
        value,
        unit: name.canonical_unit(),
    })
    .collect::<Vec<_>>();
    super::append_gc_window_measurements(&mut measurements, result.gc_window.map(Some));
    measurements
}

#[cfg(test)]
#[path = "audit_hot_path/tests/audit_hot_path_test.rs"]
mod tests;
