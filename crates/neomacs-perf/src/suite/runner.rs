//! Suite execution on `PerfHarness`, candidate resolution, and history linking.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use sha2::{Digest, Sha256};

use crate::artifact_store::{unix_time_ms, write_json_atomically};
use crate::host::{collect_host_provenance, validate_cohort_load_policy};
use crate::{BaselineManifest, ComparisonVerdict, PerfError, PerfHarness, resolve_guard_tools};

use super::evaluate::{SuiteEvaluationContext, evaluate_suite_with_context};
use super::model::{
    SUITE_ARTIFACT_SCHEMA_VERSION, SuiteArtifact, SuiteHistoryLink, SuiteReport, SuiteRequest,
    SuiteScenarioResult,
};

static SUITE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

impl PerfHarness {
    pub fn suite(&self, request: &SuiteRequest) -> Result<SuiteReport, PerfError> {
        request.validate()?;
        let preflight_host = collect_host_provenance(&request.machine);
        for suite_scenario in request.suite.scenarios() {
            validate_cohort_load_policy(
                suite_scenario.scenario,
                &request.machine,
                &preflight_host,
            )?;
        }
        let baseline_manifest = match request.baseline_manifest.as_deref() {
            Some(path) => {
                let (manifest, manifest_sha256) = BaselineManifest::load(path)?;
                Some(manifest.verify_editor(path, manifest_sha256, &request.baseline_editor)?)
            }
            None => None,
        };
        let use_guard_hardening =
            baseline_manifest.is_some() || request.suite.uses_guard_hardening();
        let canonical_candidate = if use_guard_hardening {
            Some(resolve_canonical_candidate_editor(
                &request.candidate_editor,
            )?)
        } else {
            None
        };
        let guard_tools = if use_guard_hardening {
            Some(resolve_guard_tools(
                request.guard_path_env().as_deref(),
                request.machine.cpu.is_some(),
            )?)
        } else {
            None
        };
        let started = Instant::now();
        let started_unix_ms = unix_time_ms();
        let sequence = SUITE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let suite_id = format!(
            "{}-{started_unix_ms}-{}-{sequence}",
            request.suite,
            std::process::id()
        );
        let directory = self.workspace_root.join("tmp/perf-suites").join(&suite_id);
        fs::create_dir_all(&directory).map_err(|source| PerfError::CreateArtifactDirectory {
            path: directory.clone(),
            source,
        })?;

        // The previous artifact was retained and linked but never read back,
        // so the suite had history and no ratchet. Keep both: the link for
        // provenance, the parsed artifact for the drift comparison.
        let (previous_suite, previous_artifact) = match request.previous_suite.as_deref() {
            Some(path) => {
                let (link, bytes) = read_history(path)?;
                let retained = directory.join(&link.retained_path);
                #[expect(
                    clippy::disallowed_methods,
                    reason = "Copy of the previous suite artifact into a directory this call just created."
                )]
                fs::write(&retained, &bytes).map_err(|source| PerfError::WriteArtifact {
                    path: retained,
                    source,
                })?;
                let parsed = serde_json::from_slice::<SuiteArtifact>(&bytes).map_err(|error| {
                    PerfError::InvalidSuiteHistory {
                        path: path.to_path_buf(),
                        message: error.to_string(),
                    }
                })?;
                (Some(link), Some(parsed))
            }
            None => (None, None),
        };
        let mut scenario_results = Vec::with_capacity(request.suite.scenarios().len());
        for suite_scenario in request.suite.scenarios() {
            let comparison = request.comparison_request_for(
                suite_scenario,
                baseline_manifest.clone(),
                guard_tools.clone(),
                canonical_candidate.as_deref(),
            );
            let report = self.compare(&comparison)?;
            let (percent_change, gate_summary, context_metrics) = match &report.artifact.verdict {
                ComparisonVerdict::Valid {
                    summary,
                    context_metrics,
                } => (
                    Some(summary.percent_change),
                    Some(summary.clone()),
                    context_metrics.clone(),
                ),
                ComparisonVerdict::Rejected { .. } => (None, None, Vec::new()),
            };
            scenario_results.push(SuiteScenarioResult {
                scenario: suite_scenario.scenario,
                maximum_regression_percent: suite_scenario.maximum_regression_percent,
                maximum_drift_percent: suite_scenario.maximum_drift_percent,
                gate_metric: suite_scenario.gate_metric,
                non_convertible_reason: suite_scenario.non_convertible_reason,
                iterations: Some(report.artifact.input.iterations.get()),
                percent_change,
                gate_summary,
                context_metrics,
                comparison_artifact: report.artifact_path,
            });
        }
        let baseline_editor = baseline_manifest.as_ref().map_or_else(
            || request.baseline_editor.clone(),
            |v| v.binary_path.clone(),
        );
        let (verdict, skipped_drifts) = evaluate_suite_with_context(
            &scenario_results,
            previous_artifact.as_ref(),
            Some(SuiteEvaluationContext {
                suite: request.suite,
                baseline_editor: &baseline_editor,
                counters: request.counters,
            }),
        );
        let artifact = SuiteArtifact {
            schema_version: SUITE_ARTIFACT_SCHEMA_VERSION,
            suite_id,
            suite: request.suite,
            baseline_editor,
            candidate_editor: canonical_candidate
                .unwrap_or_else(|| request.candidate_editor.clone()),
            samples_per_side: request.samples,
            machine: request.machine.clone(),
            counters: request.counters,
            host_loadavg: preflight_host.loadavg,
            provenance: preflight_host.provenance,
            started_unix_ms,
            total_elapsed_us: started.elapsed().as_micros(),
            previous_suite,
            baseline_manifest,
            guard_tools,
            scenarios: scenario_results,
            skipped_drifts,
            verdict,
        };
        let artifact_path = directory.join("suite.json");
        write_json_atomically(&artifact_path, &artifact)?;
        Ok(SuiteReport {
            artifact,
            artifact_path,
        })
    }
}

fn resolve_canonical_candidate_editor(path: &Path) -> Result<PathBuf, PerfError> {
    let canonical = fs::canonicalize(path).map_err(|error| PerfError::CandidateEditorInvalid {
        path: path.to_path_buf(),
        reason: format!("cannot resolve candidate binary: {error}"),
    })?;
    let metadata = fs::metadata(&canonical).map_err(|error| PerfError::CandidateEditorInvalid {
        path: canonical.clone(),
        reason: format!("cannot stat candidate binary: {error}"),
    })?;
    if !metadata.is_file() {
        return Err(PerfError::CandidateEditorInvalid {
            path: canonical,
            reason: "candidate editor path is not a regular file".to_owned(),
        });
    }
    Ok(canonical)
}

#[cfg(test)]
pub(crate) fn read_history_link(path: &Path) -> Result<SuiteHistoryLink, PerfError> {
    read_history(path).map(|(link, _)| link)
}

fn read_history(path: &Path) -> Result<(SuiteHistoryLink, Vec<u8>), PerfError> {
    let bytes = fs::read(path).map_err(|error| PerfError::InvalidSuiteHistory {
        path: path.to_path_buf(),
        message: error.to_string(),
    })?;
    let artifact = serde_json::from_slice::<SuiteArtifact>(&bytes).map_err(|error| {
        PerfError::InvalidSuiteHistory {
            path: path.to_path_buf(),
            message: error.to_string(),
        }
    })?;
    if artifact.schema_version != SUITE_ARTIFACT_SCHEMA_VERSION {
        return Err(PerfError::InvalidSuiteHistory {
            path: path.to_path_buf(),
            message: format!(
                "unsupported suite artifact schema version {}; expected {}",
                artifact.schema_version, SUITE_ARTIFACT_SCHEMA_VERSION
            ),
        });
    }
    let sha256 = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((
        SuiteHistoryLink {
            path: path.to_path_buf(),
            retained_path: PathBuf::from("previous-suite.json"),
            suite_id: artifact.suite_id,
            sha256,
        },
        bytes,
    ))
}
