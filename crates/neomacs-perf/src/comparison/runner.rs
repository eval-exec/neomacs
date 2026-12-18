//! Interleaved comparison runner on `PerfHarness` and child provenance loading.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use serde::Deserialize;

use crate::{
    EditorProvenance, NativeVideoComparisonIdentity, PerfError, PerfHarness,
    artifact_store::{unix_time_ms, write_json_atomically},
    host::{collect_host_provenance, validate_cohort_load_policy},
};

use super::evaluate::evaluate_comparison;
use super::guard::extract_execution_environment;
use super::model::{
    COMPARISON_ARTIFACT_SCHEMA_VERSION, ComparisonArtifact, ComparisonObservation,
    ComparisonReport, ComparisonRequest, ComparisonRun, ComparisonRunOutcome, ComparisonRunRole,
    comparison_schedule,
};

static COMPARISON_SEQUENCE: AtomicU64 = AtomicU64::new(0);

impl PerfHarness {
    pub fn compare(&self, request: &ComparisonRequest) -> Result<ComparisonReport, PerfError> {
        let preflight_host = collect_host_provenance(&request.machine);
        validate_cohort_load_policy(request.scenario, &request.machine, &preflight_host)?;
        let started = Instant::now();
        let started_unix_ms = unix_time_ms();
        let sequence = COMPARISON_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let comparison_id = format!(
            "{}-compare-{started_unix_ms}-{}-{sequence}",
            request.scenario,
            std::process::id()
        );
        let directory = self
            .workspace_root
            .join("tmp/perf-comparisons")
            .join(&comparison_id);
        fs::create_dir_all(&directory).map_err(|source| PerfError::CreateArtifactDirectory {
            path: directory.clone(),
            source,
        })?;

        let input = request.build_input();
        let mut observations = Vec::with_capacity(request.samples_per_side.get() as usize * 2);
        for (role, sample_index) in comparison_schedule(request.samples_per_side) {
            let run_request = request.run_request_for(role);
            let report = self.run(&run_request)?;
            let run = comparison_run_from_child(role, sample_index, &report);
            observations.push(ComparisonObservation {
                run,
                verdict: report.artifact.verdict,
            });
        }
        let verdict = evaluate_comparison(&input, &observations);
        let runs = observations
            .into_iter()
            .map(|observation| observation.run)
            .collect();
        let artifact = ComparisonArtifact {
            schema_version: COMPARISON_ARTIFACT_SCHEMA_VERSION,
            comparison_id,
            input,
            host_loadavg: preflight_host.loadavg,
            provenance: preflight_host.provenance,
            started_unix_ms,
            total_elapsed_us: started.elapsed().as_micros(),
            verdict,
            runs,
        };
        let artifact_path = directory.join("comparison.json");
        write_json_atomically(&artifact_path, &artifact)?;
        Ok(ComparisonReport {
            artifact,
            artifact_path,
        })
    }
}

pub(crate) fn comparison_run_from_child(
    role: ComparisonRunRole,
    sample_index: u32,
    report: &crate::RunReport,
) -> ComparisonRun {
    let child_provenance = read_child_provenance(&report.artifact_path);
    let child = &report.artifact;
    let outcome = ComparisonRunOutcome::from(&child.verdict);
    ComparisonRun {
        role,
        sample_index,
        run_id: child.run_id.clone(),
        artifact_path: report.artifact_path.clone(),
        scenario: child.scenario,
        frontend: child.frontend,
        editor: child.editor.clone(),
        iterations: child.iterations,
        editor_provenance: child_provenance
            .as_ref()
            .map(|provenance| provenance.editor.clone()),
        execution_environment: child_provenance
            .as_ref()
            .and_then(|p| p.passthrough_environment.as_ref())
            .map(extract_execution_environment),
        passthrough_environment: child_provenance
            .as_ref()
            .and_then(|p| p.passthrough_environment.clone()),
        native_video_input: child_provenance.and_then(|provenance| provenance.comparison_identity),
        native_video_execution: child.native_video_execution.clone(),
        outcome,
    }
}

#[derive(Deserialize)]
struct ComparisonInputProvenance {
    editor: EditorProvenance,
    #[serde(default)]
    passthrough_environment: Option<BTreeMap<String, String>>,
    #[serde(default)]
    comparison_identity: Option<NativeVideoComparisonIdentity>,
}

fn read_child_provenance(artifact_path: &Path) -> Option<ComparisonInputProvenance> {
    let path = artifact_path.parent()?.join("input-provenance.json");
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}
