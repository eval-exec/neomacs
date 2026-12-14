//! Pure comparison evaluation, invariance checks, and descriptive statistics.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    EditorProvenance, MetricName, MetricUnit, NativeVideoComparisonIdentity,
    NativeVideoExecutionIdentity, PortableDumpProvenance, ScenarioId, scenario,
};

use super::guard::{
    validate_baseline_manifest_provenance, validate_candidate_guard_provenance,
    validate_guard_run_environment,
};
use super::model::{
    ComparisonInput, ComparisonMetricSummary, ComparisonObservation, ComparisonPairedSample,
    ComparisonRejection, ComparisonRunRole, ComparisonVerdict,
};

pub(crate) fn evaluate_comparison(
    input: &ComparisonInput,
    observations: &[ComparisonObservation],
) -> ComparisonVerdict {
    let mut reasons = Vec::new();
    for role in [ComparisonRunRole::Baseline, ComparisonRunRole::Candidate] {
        let mut actual_indexes = observations
            .iter()
            .filter_map(|observation| {
                (observation.run.role == role).then_some(observation.run.sample_index)
            })
            .collect::<Vec<_>>();
        actual_indexes.sort_unstable();
        let actual_count = actual_indexes.len() as u32;
        if actual_count != input.samples_per_side.get() {
            reasons.push(ComparisonRejection::WrongSampleCount {
                role,
                expected: input.samples_per_side.get(),
                actual: actual_count,
            });
        }
        let expected_indexes = (0..input.samples_per_side.get()).collect::<Vec<_>>();
        if actual_indexes != expected_indexes {
            reasons.push(ComparisonRejection::WrongSampleIndexes {
                role,
                expected: expected_indexes,
                actual: actual_indexes,
            });
        }
    }

    let mut run_ids = BTreeSet::new();
    let mut artifact_paths = BTreeSet::new();
    let mut baseline_provenance: Option<EditorProvenance> = None;
    let mut candidate_provenance: Option<EditorProvenance> = None;
    let mut native_video_input: Option<NativeVideoComparisonIdentity> = None;
    let mut native_video_execution: Option<NativeVideoExecutionIdentity> = None;
    let mut execution_environments = BTreeMap::new();
    let mut samples = Vec::with_capacity(observations.len());
    let expected_unit = input.primary_metric.canonical_unit();
    for observation in observations {
        let run = &observation.run;
        if !run_ids.insert(run.run_id.clone()) {
            reasons.push(ComparisonRejection::DuplicateRunId {
                run_id: run.run_id.clone(),
            });
        }
        if !artifact_paths.insert(run.artifact_path.clone()) {
            reasons.push(ComparisonRejection::DuplicateArtifactPath {
                artifact_path: run.artifact_path.clone(),
            });
        }
        if run.scenario != input.scenario {
            reasons.push(ComparisonRejection::ScenarioMismatch {
                role: run.role,
                sample_index: run.sample_index,
                run_id: run.run_id.clone(),
                expected: input.scenario,
                actual: run.scenario,
            });
        }
        if run.frontend != input.frontend {
            reasons.push(ComparisonRejection::FrontendMismatch {
                role: run.role,
                sample_index: run.sample_index,
                run_id: run.run_id.clone(),
                expected: input.frontend,
                actual: run.frontend,
            });
        }
        let expected_editor = match run.role {
            ComparisonRunRole::Baseline => &input.baseline_editor,
            ComparisonRunRole::Candidate => &input.candidate_editor,
        };
        if run.editor != *expected_editor {
            reasons.push(ComparisonRejection::EditorMismatch {
                role: run.role,
                sample_index: run.sample_index,
                run_id: run.run_id.clone(),
                expected: expected_editor.clone(),
                actual: run.editor.clone(),
            });
        }
        if run.iterations != input.iterations.get() {
            reasons.push(ComparisonRejection::IterationsMismatch {
                role: run.role,
                sample_index: run.sample_index,
                run_id: run.run_id.clone(),
                expected: input.iterations.get(),
                actual: run.iterations,
            });
        }
        let overrides = match run.role {
            ComparisonRunRole::Baseline => &input.baseline_execution_overrides,
            ComparisonRunRole::Candidate => &input.candidate_execution_overrides,
        };
        let environment_check = match &run.execution_environment {
            None => Err("missing execution environment provenance".to_owned()),
            Some(actual) => overrides.validate_recorded(actual).and_then(|()| {
                match execution_environments.get(&run.role) {
                    Some(expected) if expected != actual => {
                        Err("execution settings changed between samples of the same arm".to_owned())
                    }
                    Some(_) => Ok(()),
                    None => {
                        execution_environments.insert(run.role, actual.clone());
                        Ok(())
                    }
                }
            }),
        };
        if let Err(reason) = environment_check {
            reasons.push(ComparisonRejection::ExecutionEnvironmentMismatch {
                role: run.role,
                sample_index: run.sample_index,
                run_id: run.run_id.clone(),
                reason,
            });
        }
        if let Some(expected_baseline) = &input.expected_baseline
            && let Err(reason) = validate_guard_run_environment(expected_baseline, input, run)
        {
            reasons.push(ComparisonRejection::BaselineManifestProvenanceMismatch {
                role: run.role,
                sample_index: run.sample_index,
                run_id: run.run_id.clone(),
                reason,
            });
        }
        match &run.editor_provenance {
            None => reasons.push(ComparisonRejection::MissingEditorProvenance {
                role: run.role,
                sample_index: run.sample_index,
                run_id: run.run_id.clone(),
            }),
            Some(actual) => {
                if actual.portable_dump == PortableDumpProvenance::Unknown {
                    reasons.push(ComparisonRejection::MissingPortableDumpProvenance {
                        role: run.role,
                        sample_index: run.sample_index,
                        run_id: run.run_id.clone(),
                    });
                }
                if let Some(expected_baseline) = &input.expected_baseline {
                    match run.role {
                        ComparisonRunRole::Baseline => {
                            if let Err(reason) = validate_baseline_manifest_provenance(
                                expected_baseline,
                                &input.baseline_editor,
                                actual,
                            ) {
                                reasons.push(
                                    ComparisonRejection::BaselineManifestProvenanceMismatch {
                                        role: run.role,
                                        sample_index: run.sample_index,
                                        run_id: run.run_id.clone(),
                                        reason,
                                    },
                                );
                            }
                        }
                        ComparisonRunRole::Candidate => {
                            if let Err(reason) = validate_candidate_guard_provenance(
                                expected_baseline,
                                &input.candidate_editor,
                                actual,
                            ) {
                                reasons.push(
                                    ComparisonRejection::BaselineManifestProvenanceMismatch {
                                        role: run.role,
                                        sample_index: run.sample_index,
                                        run_id: run.run_id.clone(),
                                        reason,
                                    },
                                );
                            }
                        }
                    }
                }
                let expected = match run.role {
                    ComparisonRunRole::Baseline => &mut baseline_provenance,
                    ComparisonRunRole::Candidate => &mut candidate_provenance,
                };
                match expected {
                    Some(expected) if expected != actual => {
                        reasons.push(ComparisonRejection::EditorProvenanceMismatch {
                            role: run.role,
                            sample_index: run.sample_index,
                            run_id: run.run_id.clone(),
                            expected: expected.clone(),
                            actual: actual.clone(),
                        });
                    }
                    Some(_) => {}
                    None => *expected = Some(actual.clone()),
                }
            }
        }
        if input.scenario == ScenarioId::SustainedNativeVideo {
            match &run.native_video_input {
                None => reasons.push(ComparisonRejection::MissingNativeVideoInput {
                    role: run.role,
                    sample_index: run.sample_index,
                    run_id: run.run_id.clone(),
                }),
                Some(actual) => match &native_video_input {
                    Some(expected) if expected != actual => {
                        reasons.push(ComparisonRejection::NativeVideoInputMismatch {
                            role: run.role,
                            sample_index: run.sample_index,
                            run_id: run.run_id.clone(),
                            expected: expected.clone(),
                            actual: actual.clone(),
                        });
                    }
                    Some(_) => {}
                    None => native_video_input = Some(actual.clone()),
                },
            }
            match &run.native_video_execution {
                None => reasons.push(ComparisonRejection::MissingNativeVideoExecution {
                    role: run.role,
                    sample_index: run.sample_index,
                    run_id: run.run_id.clone(),
                }),
                Some(actual) => match &native_video_execution {
                    Some(expected) if expected != actual => {
                        reasons.push(ComparisonRejection::NativeVideoExecutionMismatch {
                            role: run.role,
                            sample_index: run.sample_index,
                            run_id: run.run_id.clone(),
                            expected: expected.clone(),
                            actual: actual.clone(),
                        });
                    }
                    Some(_) => {}
                    None => native_video_execution = Some(actual.clone()),
                },
            }
        }

        let Some(measurements) = observation.verdict.measurements() else {
            reasons.push(ComparisonRejection::InvalidRun {
                role: run.role,
                sample_index: run.sample_index,
                run_id: run.run_id.clone(),
            });
            continue;
        };
        let mut seen_metrics = BTreeSet::new();
        let mut duplicate_metrics = BTreeSet::new();
        for measurement in measurements {
            if !seen_metrics.insert(measurement.name) && duplicate_metrics.insert(measurement.name)
            {
                reasons.push(ComparisonRejection::DuplicateMetric {
                    role: run.role,
                    sample_index: run.sample_index,
                    run_id: run.run_id.clone(),
                    metric: measurement.name,
                });
            }
            let value_is_invalid = !measurement.value.is_finite()
                || measurement.value < 0.0
                || (measurement.name == input.primary_metric && measurement.value == 0.0)
                || (measurement.name.canonical_unit() == MetricUnit::Count
                    && measurement.value.fract() != 0.0);
            if value_is_invalid {
                reasons.push(ComparisonRejection::InvalidMetricValue {
                    role: run.role,
                    sample_index: run.sample_index,
                    run_id: run.run_id.clone(),
                    metric: measurement.name,
                });
            }
            let canonical_unit = measurement.name.canonical_unit();
            if measurement.unit != canonical_unit {
                reasons.push(ComparisonRejection::MetricUnitMismatch {
                    role: run.role,
                    sample_index: run.sample_index,
                    run_id: run.run_id.clone(),
                    expected: canonical_unit,
                    actual: measurement.unit,
                });
            }
        }
        let matching = measurements
            .iter()
            .filter(|measurement| measurement.name == input.primary_metric)
            .collect::<Vec<_>>();
        let measurement = match matching.as_slice() {
            [] => {
                reasons.push(ComparisonRejection::MissingMetric {
                    role: run.role,
                    sample_index: run.sample_index,
                    run_id: run.run_id.clone(),
                    metric: input.primary_metric,
                });
                continue;
            }
            [measurement] => *measurement,
            _ => continue,
        };
        if !measurement.value.is_finite() || measurement.value <= 0.0 {
            continue;
        }
        if measurement.unit != expected_unit {
            continue;
        }
        samples.push((run.role, run.sample_index, measurement.value));
    }

    if let (Some(baseline), Some(candidate)) = (&baseline_provenance, &candidate_provenance)
        && baseline.portable_dump != PortableDumpProvenance::Unknown
        && candidate.portable_dump != PortableDumpProvenance::Unknown
        && !baseline
            .portable_dump
            .same_load_state(&candidate.portable_dump)
    {
        reasons.push(ComparisonRejection::PortableDumpStateMismatch {
            baseline: baseline.portable_dump.clone(),
            candidate: candidate.portable_dump.clone(),
        });
    }

    for parity_metric in scenario(input.scenario).cross_editor_parity_metrics {
        let metric = parity_metric.metric_name();
        let mut baseline_values =
            parity_metric_values(observations, ComparisonRunRole::Baseline, metric);
        let mut candidate_values =
            parity_metric_values(observations, ComparisonRunRole::Candidate, metric);
        baseline_values.sort_by(f64::total_cmp);
        candidate_values.sort_by(f64::total_cmp);
        if baseline_values != candidate_values {
            reasons.push(ComparisonRejection::CrossEditorParityMismatch {
                metric,
                baseline_values: render_metric_values(&baseline_values),
                candidate_values: render_metric_values(&candidate_values),
            });
        }
    }

    if !reasons.is_empty() {
        return ComparisonVerdict::Rejected { reasons };
    }

    let summary = summarize_metric_samples(input.primary_metric, expected_unit, &samples);
    let context_metrics = collect_context_metrics(input, observations);
    ComparisonVerdict::Valid {
        summary,
        context_metrics,
    }
}

fn summarize_metric_samples(
    metric: MetricName,
    unit: MetricUnit,
    samples: &[(ComparisonRunRole, u32, f64)],
) -> ComparisonMetricSummary {
    let mut paired_values = BTreeMap::new();
    for &(role, sample_index, value) in samples {
        let pair = paired_values.entry(sample_index).or_insert([None, None]);
        pair[match role {
            ComparisonRunRole::Baseline => 0,
            ComparisonRunRole::Candidate => 1,
        }] = Some(value);
    }
    let paired_samples = paired_values
        .into_iter()
        .map(|(sample_index, pair)| {
            let [Some(baseline), Some(candidate)] = pair else {
                unreachable!("validated comparison has both roles at every sample index")
            };
            let ratio = candidate / baseline;
            ComparisonPairedSample {
                sample_index,
                baseline,
                candidate,
                candidate_to_baseline_ratio: ratio,
                percent_change: (ratio - 1.0) * 100.0,
            }
        })
        .collect();

    let mut baseline_samples = samples
        .iter()
        .filter_map(|(role, _, value)| (*role == ComparisonRunRole::Baseline).then_some(*value))
        .collect::<Vec<_>>();
    let mut candidate_samples = samples
        .iter()
        .filter_map(|(role, _, value)| (*role == ComparisonRunRole::Candidate).then_some(*value))
        .collect::<Vec<_>>();
    baseline_samples.sort_by(f64::total_cmp);
    candidate_samples.sort_by(f64::total_cmp);
    let baseline_median = median(baseline_samples.iter().copied());
    let candidate_median = median(candidate_samples.iter().copied());
    let baseline_mad = median_absolute_deviation(&baseline_samples, baseline_median);
    let candidate_mad = median_absolute_deviation(&candidate_samples, candidate_median);
    let ratio = candidate_median / baseline_median;
    ComparisonMetricSummary {
        metric,
        unit,
        baseline_samples,
        candidate_samples,
        paired_samples,
        baseline_median,
        candidate_median,
        baseline_median_absolute_deviation: baseline_mad,
        candidate_median_absolute_deviation: candidate_mad,
        candidate_to_baseline_ratio: ratio,
        percent_change: (ratio - 1.0) * 100.0,
    }
}

fn is_cpu_time_metric(metric: MetricName) -> bool {
    matches!(
        metric,
        MetricName::PerEditCpuTime
            | MetricName::PerCompletionCpuTime
            | MetricName::PerBytecodeCallCpuTime
            | MetricName::PerOperationCpuTime
            | MetricName::WorkloadCpuTime
    )
}

/// Summarize non-gating secondary metrics that are present with valid positive
/// values on every observation: the scenario's default wall/CPU metric (when
/// gating on instructions), wall time (`WorkloadWallTime` / `ProcessWallTime`)
/// for CPU-time-primary scenarios so every converted row reports wall-time
/// spread alongside CPU time, retired instructions (when gating on latency
/// with hardware counters enabled), and CPU cycles.
fn collect_context_metrics(
    input: &ComparisonInput,
    observations: &[ComparisonObservation],
) -> Vec<ComparisonMetricSummary> {
    let scenario_primary = scenario(input.scenario).primary_metric;
    let mut candidates = Vec::with_capacity(5);
    let mut push_unique = |metric: MetricName| {
        if metric != input.primary_metric && !candidates.contains(&metric) {
            candidates.push(metric);
        }
    };
    push_unique(scenario_primary);
    if is_cpu_time_metric(scenario_primary) {
        push_unique(MetricName::WorkloadWallTime);
        push_unique(MetricName::ProcessWallTime);
    }
    push_unique(MetricName::Instructions);
    push_unique(MetricName::CpuCycles);
    let expected_count = input.samples_per_side.get() as usize * 2;
    let mut summaries = Vec::new();
    for metric in candidates {
        let unit = metric.canonical_unit();
        let mut samples = Vec::with_capacity(expected_count);
        let mut all_present = true;
        for observation in observations {
            let Some(measurements) = observation.verdict.measurements() else {
                all_present = false;
                break;
            };
            let Some(measurement) = measurements.iter().find(|m| m.name == metric) else {
                all_present = false;
                break;
            };
            if !measurement.value.is_finite()
                || measurement.value <= 0.0
                || measurement.unit != unit
            {
                all_present = false;
                break;
            }
            samples.push((
                observation.run.role,
                observation.run.sample_index,
                measurement.value,
            ));
        }
        if all_present && samples.len() == expected_count {
            summaries.push(summarize_metric_samples(metric, unit, &samples));
        }
    }
    summaries
}

fn parity_metric_values(
    observations: &[ComparisonObservation],
    role: ComparisonRunRole,
    metric: MetricName,
) -> Vec<f64> {
    observations
        .iter()
        .filter(|observation| observation.run.role == role)
        .filter_map(|observation| {
            let measurements = observation.verdict.measurements()?;
            let mut matching = measurements
                .iter()
                .filter(|measurement| measurement.name == metric);
            let measurement = matching.next()?;
            matching.next().is_none().then_some(measurement.value)
        })
        .collect()
}

fn render_metric_values(values: &[f64]) -> Vec<String> {
    values.iter().map(ToString::to_string).collect()
}

fn median(values: impl Iterator<Item = f64>) -> f64 {
    let mut values = values.collect::<Vec<_>>();
    values.sort_by(f64::total_cmp);
    let midpoint = values.len() / 2;
    if values.len().is_multiple_of(2) {
        (values[midpoint - 1] + values[midpoint]) / 2.0
    } else {
        values[midpoint]
    }
}

fn median_absolute_deviation(values: &[f64], center: f64) -> f64 {
    median(values.iter().map(|value| (value - center).abs()))
}
