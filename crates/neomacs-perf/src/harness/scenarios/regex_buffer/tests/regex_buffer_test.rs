use super::*;
use crate::{PerfHarness, RunVerdict, SuiteGateMetric, SuiteId};
use serde_json::{Value, json};
use std::num::NonZeroU32;

// Printed by the pinned GNU Emacs 31.1 oracle for the committed fixture.
const CASES: &[(ScenarioId, u32, u32)] = &[
    (ScenarioId::RegexBufferForward, 5_601, 43_784_905),
    (ScenarioId::RegexBufferForwardCasefold, 5_801, 120_753_505),
    (ScenarioId::RegexBufferNumbers, 160, 91_376_504),
    (ScenarioId::RegexBufferBackward, 6_201, 87_738_099),
    (ScenarioId::RegexBufferLookingAt, 1_200, 151_338_160),
];

fn valid_result(scenario: ScenarioId) -> Value {
    let &(_, matches, checksum) = CASES.iter().find(|&&(id, _, _)| id == scenario).unwrap();
    json!({
        "schema_version": 1, "scenario": scenario, "status": "ok", "error": null,
        "iterations": 10, "completed_operations": 10,
        "elapsed_us": 20, "elapsed_wall_us": 25,
        "matches": matches, "match_checksum": checksum,
        "buffer_size": 100_542, "buffer_bytes": 101_342,
        "bytecode_compiled": true,
    })
}

fn verdict(scenario: ScenarioId, result: &Value) -> RunVerdict {
    let root = crate::workspace_root().join("tmp");
    fs::create_dir_all(&root).unwrap();
    let workspace = tempfile::Builder::new()
        .prefix("regex-buffer-")
        .tempdir_in(root)
        .unwrap();
    let request = RunRequest::new(scenario, "/unused/editor", NonZeroU32::new(10).unwrap());
    PerfHarness::new(workspace.path())
        .record_fixture_result(&request, &result.to_string())
        .unwrap()
        .artifact
        .verdict
}

#[test]
fn regex_buffer_accepts_the_oracle_matches_and_measures_per_pass() {
    for &(scenario, _, _) in CASES {
        let RunVerdict::Valid { measurements } = verdict(scenario, &valid_result(scenario)) else {
            panic!("valid {scenario} rejected")
        };
        let per_pass = measurements
            .iter()
            .find(|m| m.name == crate::MetricName::PerOperationWallTime)
            .unwrap();
        assert_eq!(per_pass.value, 2.5);
    }
}

#[test]
fn regex_buffer_rejects_wrong_matches_text_and_work_counts() {
    for &(scenario, _, _) in CASES {
        for (key, wrong) in [
            ("schema_version", json!(2)),
            ("scenario", json!("regex-search")),
            ("iterations", json!(9)),
            ("completed_operations", json!(9)),
            ("matches", json!(1)),
            ("match_checksum", json!(1)),
            ("buffer_size", json!(1)),
            ("buffer_bytes", json!(1)),
            ("bytecode_compiled", json!(false)),
            ("elapsed_us", json!(0)),
            ("elapsed_wall_us", json!(0)),
        ] {
            let mut result = valid_result(scenario);
            result[key] = wrong;
            assert!(
                matches!(
                    verdict(scenario, &result),
                    RunVerdict::CorrectnessMismatch { .. }
                ),
                "{scenario}: wrong {key} published measurements"
            );
        }
    }
}

#[test]
fn regex_buffer_rows_gate_instructions_outside_the_standard_board() {
    let rows = SuiteId::RegexBufferGuard.scenarios();
    let guarded: Vec<_> = rows.iter().map(|row| row.scenario).collect();
    let cases: Vec<_> = CASES.iter().map(|&(id, _, _)| id).collect();
    assert_eq!(guarded, cases);
    for row in rows {
        assert_eq!(row.gate_metric, SuiteGateMetric::Instructions);
        assert_eq!(row.maximum_regression_percent, 2.0);
        assert!(
            !SuiteId::Standard
                .scenarios()
                .iter()
                .any(|standard| standard.scenario == row.scenario)
        );
    }
    assert!(SuiteId::RegexBufferGuard.uses_guard_hardening());
}
