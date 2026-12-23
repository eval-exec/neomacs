//! Regexp passes over a generated 100 KB Emacs Lisp buffer: forward, folded,
//! numbers, backward and `looking-at`.
//!
//! `search_shape` times one search of a seven-character buffer; these rows
//! time the scanning between matches and the matcher itself, with the gap in
//! the middle of the text. Each pass reports how many matches it saw and a
//! checksum of their positions, which are pinned below.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use neomacs_melpa_test_support::MelpaSandbox;
use serde::{Deserialize, Serialize};

use crate::catalog::RegexBufferScenario;
use crate::harness::{
    CorrectnessMismatch, EditorProvenance, HostProvenance, Measurement, PreparedScenario,
    PreparedWorkload, RunRequest, SCENARIO_RESULT_SCHEMA_VERSION, ScenarioId, ScenarioOutcome,
    ScenarioStatus, collect_editor_provenance, collect_host_provenance, deserialize_optional_error,
    mismatch, prepare_gui_runtime_directory, scenario_outcome, sha256_file,
};

pub(crate) fn prepare(
    workspace_root: &Path,
    request: &RunRequest,
    run_directory: &Path,
) -> Result<PreparedScenario, String> {
    let sandbox = MelpaSandbox::new(&format!("perf-{}", request.scenario))?;
    let editor = collect_editor_provenance(request.editor(), &sandbox)?;
    let workload_source = "crates/neomacs-perf/fixtures/regex-buffer.el";
    let fixture_source = workspace_root.join(workload_source);
    if !fixture_source.is_file() {
        return Err(format!(
            "missing committed performance fixture {}",
            fixture_source.display()
        ));
    }
    let fixture = run_directory.join(fixture_source.file_name().expect("fixture filename"));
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
    let provenance_manifest = RegexBufferInputProvenanceManifest {
        editor,
        host: collect_host_provenance(request.machine_policy()),
        workload_source,
        workload_source_sha256: sha256_file(&fixture_source)?,
        execution_policy: "editor-default-with-recorded-overrides",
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
struct RegexBufferInputProvenanceManifest<'a> {
    editor: EditorProvenance,
    host: HostProvenance,
    workload_source: &'a str,
    workload_source_sha256: String,
    execution_policy: &'a str,
    environment_policy: &'a str,
    passthrough_environment: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(try_from = "RegexBufferResultWire")]
pub(crate) struct RegexBufferResult {
    wire: RegexBufferResultWire,
    outcome: ScenarioOutcome,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegexBufferResultWire {
    schema_version: u32,
    scenario: ScenarioId,
    status: ScenarioStatus,
    iterations: u32,
    completed_operations: u32,
    elapsed_us: u64,
    elapsed_wall_us: u64,
    matches: u32,
    match_checksum: u32,
    buffer_size: u32,
    buffer_bytes: u32,
    bytecode_compiled: bool,
    #[serde(deserialize_with = "deserialize_optional_error", rename = "error")]
    error: Option<String>,
}

impl TryFrom<RegexBufferResultWire> for RegexBufferResult {
    type Error = String;

    fn try_from(mut wire: RegexBufferResultWire) -> Result<Self, Self::Error> {
        let outcome = scenario_outcome(wire.status, wire.error.take())?;
        Ok(Self { wire, outcome })
    }
}

#[cfg(test)]
impl RegexBufferResult {
    pub(crate) const fn elapsed_us(&self) -> u64 {
        self.wire.elapsed_us
    }
}

/// Matches of one pass and the checksum of their positions, as printed by the
/// pinned GNU Emacs 31.1 oracle for `fixtures/regex-buffer.el`.
const fn expected(pass: RegexBufferScenario) -> (u32, u32) {
    match pass {
        RegexBufferScenario::Forward => (5_601, 43_784_905),
        RegexBufferScenario::ForwardCasefold => (5_801, 120_753_505),
        RegexBufferScenario::Numbers => (160, 91_376_504),
        RegexBufferScenario::Backward => (6_201, 87_738_099),
        RegexBufferScenario::LookingAt => (1_200, 151_338_160),
    }
}

pub(crate) fn validate(
    request: &RunRequest,
    pass: RegexBufferScenario,
    result: &RegexBufferResult,
) -> Vec<CorrectnessMismatch> {
    let r = &result.wire;
    let iterations = request.iterations.get();
    let (matches, checksum) = expected(pass);
    let mut mismatches = Vec::new();
    mismatch(
        &mut mismatches,
        "scenario-result-schema",
        SCENARIO_RESULT_SCHEMA_VERSION,
        r.schema_version,
    );
    mismatch(&mut mismatches, "scenario-id", request.scenario, r.scenario);
    mismatch(
        &mut mismatches,
        "scenario-outcome",
        &ScenarioOutcome::Ok,
        &result.outcome,
    );
    for (name, expected, actual) in [
        ("iterations", iterations, r.iterations),
        ("completed-operations", iterations, r.completed_operations),
        ("matches", matches, r.matches),
        ("match-checksum", checksum, r.match_checksum),
        ("buffer-size", 100_542, r.buffer_size),
        ("buffer-bytes", 101_342, r.buffer_bytes),
    ] {
        mismatch(&mut mismatches, name, expected, actual);
    }
    mismatch(
        &mut mismatches,
        "bytecode-compiled",
        true,
        r.bytecode_compiled,
    );
    crate::harness::require_positive_phase(&mut mismatches, "elapsed-cpu-time", r.elapsed_us);
    crate::harness::require_positive_phase(&mut mismatches, "elapsed-wall-time", r.elapsed_wall_us);
    mismatches
}

pub(crate) fn measurements(result: &RegexBufferResult, process_us: u128) -> Vec<Measurement> {
    let r = &result.wire;
    super::search_shape::search_measurements(
        r.iterations,
        r.completed_operations,
        r.elapsed_us,
        r.elapsed_wall_us,
        process_us,
    )
}

#[cfg(test)]
#[path = "regex_buffer/tests/regex_buffer_test.rs"]
mod tests;
