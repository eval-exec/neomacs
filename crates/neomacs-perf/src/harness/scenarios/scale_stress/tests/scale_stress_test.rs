//! The scale rows publish only correctness-checked, complete answer sets.

use super::*;
use crate::catalog::{ScaleStressScenario, ScenarioTarget};
use crate::{MetricName, scenario};
use serde_json::{Value, json};
use std::num::NonZeroU32;
use strum::{IntoEnumIterator, VariantArray};

fn scale_rows() -> Vec<ScenarioId> {
    ScenarioId::iter()
        .filter(|id| matches!(id.target(), ScenarioTarget::ScaleStress(_)))
        .collect()
}

fn valid_result(scenario: ScenarioId, answer_count: u64) -> Value {
    json!({
        "schema_version": 1, "scenario": scenario.as_str(), "status": "ok",
        "iterations": 3, "elapsed_us": 300, "elapsed_wall_us": 600,
        "gcs_done_start": 4, "gcs_done_end": 6, "gcs_done_delta": 2,
        "gc_elapsed_us_start": 10, "gc_elapsed_us_end": 30,
        "gc_elapsed_us_delta": 20, "answer_count": answer_count,
        "answer_sha256": "0".repeat(64), "error": null
    })
}

fn scale(id: ScenarioId) -> ScaleStressScenario {
    match id.target() {
        ScenarioTarget::ScaleStress(scenario) => scenario,
        other => panic!("{id} is not a scale row: {other:?}"),
    }
}

#[test]
fn every_scale_variant_maps_back_to_its_scenario_id() {
    for &scenario in ScaleStressScenario::VARIANTS {
        assert_eq!(scale(scenario.scenario_id()), scenario);
        assert!(scenario.answer_count() > 0);
    }
}

fn request(scenario: ScenarioId) -> RunRequest {
    RunRequest::new(
        scenario,
        "/unused/editor",
        NonZeroU32::new(3).expect("nonzero iterations"),
    )
}

#[test]
fn every_scale_row_is_a_batch_report_with_a_pinned_answer_count() {
    let rows = scale_rows();
    assert_eq!(
        rows.len(),
        14,
        "the ported Romacs rows plus the backward fold and the unskippable property scan"
    );
    for id in rows {
        assert!(
            id.as_str().starts_with("scale-"),
            "{id} belongs to the scale family"
        );
        assert!(
            id.target() == ScenarioTarget::ScaleStress(scale(id)),
            "{id} round-trips through its typed target"
        );
        let spec = scenario(id);
        assert_eq!(spec.default_frontend, crate::Frontend::Batch);
        assert_eq!(spec.primary_metric, MetricName::PerOperationWallTime);
        assert!(
            !crate::suite::SuiteId::Standard
                .scenarios()
                .iter()
                .any(|entry| entry.scenario == id),
            "{id} has no calibrated baseline and must stay out of the standard mean"
        );
    }
}

#[test]
fn every_scale_row_has_a_fixture_branch() {
    let fixture = fs::read_to_string(crate::workspace_root().join(FIXTURE))
        .expect("committed scale-stress fixture");
    for id in scale_rows() {
        assert!(
            fixture.contains(&format!("(\"{}\"\n", id.as_str())),
            "fixture dispatches on {id}"
        );
    }
}

#[test]
fn a_complete_answer_set_publishes_per_iteration_wall_and_cpu() {
    let id = ScenarioId::ScaleFoldMotion;
    let result: ScaleStressResult = serde_json::from_value(valid_result(id, 48)).unwrap();
    assert!(validate_scale_stress_result(&request(id), scale(id), &result).is_empty());
    let measurements = valid_scale_stress_measurements(&result, 9_000);
    for (name, expected) in [
        (MetricName::WorkloadWallTime, 600.0),
        (MetricName::PerOperationWallTime, 200.0),
        (MetricName::WorkloadCpuTime, 300.0),
        (MetricName::PerOperationCpuTime, 100.0),
        (MetricName::GcsDoneDelta, 2.0),
        (MetricName::GcElapsedDelta, 20.0),
    ] {
        let found: Vec<_> = measurements.iter().filter(|m| m.name == name).collect();
        assert_eq!(found.len(), 1, "one {name:?} measurement");
        assert_eq!(found[0].value, expected);
    }
}

#[test]
fn a_short_answer_set_is_a_correctness_failure_not_a_speed_up() {
    let id = ScenarioId::ScaleOverlayButtons;
    let result: ScaleStressResult = serde_json::from_value(valid_result(id, 63)).unwrap();
    let mismatches = validate_scale_stress_result(&request(id), scale(id), &result);
    assert!(
        mismatches.iter().any(|m| m.invariant == "answer-count"),
        "{mismatches:?}"
    );
}

#[test]
fn a_fixture_error_is_reported_as_an_error_outcome() {
    let id = ScenarioId::ScaleJsonLines;
    let mut raw = valid_result(id, 0);
    raw["status"] = json!("error");
    raw["error"] = json!("scale-stress answer check failed: columns");
    let result: ScaleStressResult = serde_json::from_value(raw).unwrap();
    let mismatches = validate_scale_stress_result(&request(id), scale(id), &result);
    assert!(
        mismatches.iter().any(|m| m.invariant == "scenario-outcome"),
        "{mismatches:?}"
    );
}
