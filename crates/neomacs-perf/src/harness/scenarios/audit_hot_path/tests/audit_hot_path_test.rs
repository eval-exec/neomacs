use super::*;
use crate::{MetricName, PerfHarness, RunVerdict};
use neomacs_test_env::TestScratchDir;
use serde_json::{Value, json};
use std::num::NonZeroU32;

fn valid_result(scenario: ScenarioId) -> Value {
    json!({
        "schema_version": 1, "scenario": scenario, "status": "ok", "error": null,
        "iterations": 10, "elapsed_us": 20, "elapsed_wall_us": 25,
        "completed_operations": 10,
        "file_buffer_count": FILE_BUFFER_COUNT,
        "ascii_line_bytes": ASCII_LINE_BYTES,
        "eq_reuse_count": 0,
        "gcs_done_start": 4, "gcs_done_end": 6, "gcs_done_delta": 2,
        "gc_elapsed_us_start": 100, "gc_elapsed_us_end": 180, "gc_elapsed_us_delta": 80,
        "bytecode_compiled": true,
    })
}

fn workspace() -> TestScratchDir {
    TestScratchDir::new("audit-hot-path-result").expect("workspace-local scratch")
}

#[test]
fn audit_hot_path_accepts_all_three_valid_scenarios() {
    let workspace = workspace();
    let harness = PerfHarness::new(workspace.path());
    for scenario in [
        ScenarioId::GetFileBufferManyBuffers,
        ScenarioId::FindCompositionLongAsciiLine,
        ScenarioId::FindCompositionCombiningRepeat,
    ] {
        let request = RunRequest::new(scenario, "/unused/editor", NonZeroU32::new(10).unwrap());
        let report = harness
            .record_fixture_result(&request, &valid_result(scenario).to_string())
            .unwrap();
        let RunVerdict::Valid { measurements } = report.artifact.verdict else {
            panic!("valid {scenario} rejected")
        };
        let metric = measurements
            .iter()
            .find(|measurement| measurement.name == MetricName::PerOperationWallTime)
            .unwrap();
        assert_eq!(metric.value, 2.5);
        let gcs = measurements
            .iter()
            .find(|measurement| measurement.name == MetricName::GcsDoneDelta)
            .unwrap();
        assert_eq!(gcs.value, 2.0);
    }
}

#[test]
fn audit_hot_path_rejects_incomplete_or_changed_work_before_publishing_timings() {
    let workspace = workspace();
    let harness = PerfHarness::new(workspace.path());
    let scenario = ScenarioId::GetFileBufferManyBuffers;
    let request = RunRequest::new(scenario, "/unused/editor", NonZeroU32::new(10).unwrap());
    for (key, wrong) in [
        ("iterations", json!(9)),
        ("completed_operations", json!(9)),
        ("file_buffer_count", json!(1)),
        ("ascii_line_bytes", json!(1)),
        ("eq_reuse_count", json!(1)),
        ("eq_reuse_count", json!(10)),
        ("eq_reuse_count", json!(11)),
        ("bytecode_compiled", json!(false)),
        ("elapsed_us", json!(0)),
        ("elapsed_wall_us", json!(0)),
        ("scenario", json!("find-composition-long-ascii-line")),
    ] {
        let mut result = valid_result(scenario);
        result[key] = wrong;
        let report = harness
            .record_fixture_result(&request, &result.to_string())
            .unwrap();
        assert!(
            matches!(
                report.artifact.verdict,
                RunVerdict::CorrectnessMismatch { .. }
            ),
            "changed {key} must be rejected"
        );
    }
    let combining = ScenarioId::FindCompositionCombiningRepeat;
    let combining_request =
        RunRequest::new(combining, "/unused/editor", NonZeroU32::new(10).unwrap());
    let mut max_valid_reuse = valid_result(combining);
    max_valid_reuse["eq_reuse_count"] = json!(9);
    let report = harness
        .record_fixture_result(&combining_request, &max_valid_reuse.to_string())
        .unwrap();
    assert!(
        matches!(report.artifact.verdict, RunVerdict::Valid { .. }),
        "eq_reuse_count == iterations - 1 must be accepted for combining repeat"
    );
    for invalid_reuse in [10u32, 11u32] {
        let mut invalid = valid_result(combining);
        invalid["eq_reuse_count"] = json!(invalid_reuse);
        let report = harness
            .record_fixture_result(&combining_request, &invalid.to_string())
            .unwrap();
        assert!(
            matches!(
                report.artifact.verdict,
                RunVerdict::CorrectnessMismatch { .. }
            ),
            "eq_reuse_count == {invalid_reuse} must be rejected for combining repeat"
        );
    }
    let mut error_result = valid_result(scenario);
    error_result["status"] = json!("error");
    error_result["error"] = json!("simulated workload error");
    let error_report = harness
        .record_fixture_result(&request, &error_result.to_string())
        .unwrap();
    assert!(
        matches!(
            error_report.artifact.verdict,
            RunVerdict::CorrectnessMismatch { .. }
        ),
        "structured workload error must surface as CorrectnessMismatch"
    );
    let mut inconsistent = valid_result(scenario);
    inconsistent["gcs_done_delta"] = json!(1);
    let error = harness
        .record_fixture_result(&request, &inconsistent.to_string())
        .expect_err("inconsistent GC boundaries must be rejected");
    assert!(
        error
            .to_string()
            .contains("inconsistent edit-loop GC boundaries"),
        "{error}"
    );
}
