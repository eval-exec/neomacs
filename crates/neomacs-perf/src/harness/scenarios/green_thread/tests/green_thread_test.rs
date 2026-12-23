use super::*;
use crate::{PerfHarness, RunVerdict};
use serde_json::{Value, json};
use std::num::NonZeroU32;

fn valid_result(variant: GreenThreadScenario, n: u32) -> Value {
    let minimum_waits = match variant {
        GreenThreadScenario::Yield => u64::from(n - 1),
        GreenThreadScenario::MutexHandoff => 0,
    };
    json!({
        "schema_version": 1, "scenario": variant.scenario_id(), "variant": variant,
        "status": "ok", "error": null, "iterations": n, "elapsed_wall_us": 80,
        "completed_operations": u64::from(n) * 2, "counts": [n, n],
        "sequence": u64::from(n) * 2, "final_turn": 0,
        "helpers_compiled": true, "thunks_compiled": true,
        "workers_joined": true, "workers_distinct": true, "workers_live": [false, false],
        "workers": [
            {"id": 0, "status": "ok", "completed": n, "wait_calls": minimum_waits, "error": null},
            {"id": 1, "status": "ok", "completed": n, "wait_calls": minimum_waits + 9999, "error": null}
        ]
    })
}

fn request(variant: GreenThreadScenario, n: u32) -> RunRequest {
    RunRequest::new(
        variant.scenario_id(),
        "/unused/editor",
        NonZeroU32::new(n).unwrap(),
    )
}

#[test]
fn input_provenance_preserves_request_editor_arguments_verbatim() {
    use crate::harness::editor_arguments_tests::{test_editor, test_host};

    let arguments = vec![
        "--eval".to_owned(),
        "(setq gc-cons-threshold 1234567)".to_owned(),
        "--eval".to_owned(),
        "(setq perf-ping-pong-note \"space = unicode λ; $(literal)\")".to_owned(),
    ];
    for variant in [
        GreenThreadScenario::Yield,
        GreenThreadScenario::MutexHandoff,
    ] {
        let request = RunRequest::new(
            variant.scenario_id(),
            "/explicit artifact/neomacs",
            NonZeroU32::new(1).unwrap(),
        )
        .with_inherited_environment(BTreeMap::new())
        .with_editor_arguments(arguments.clone());
        let manifest = InputProvenance {
            editor: test_editor(),
            host: test_host(),
            workload_source: "crates/neomacs-perf/src/harness/scenarios/green_thread.rs",
            workload_source_sha256: "generator-sha".to_owned(),
            generated_fixture_sha256: "fixture-sha".to_owned(),
            variant,
            rounds_per_worker: request.iterations().get(),
            logical_turns: u64::from(request.iterations().get()) * 2,
            execution_policy: "editor-default-green-threads; yield/wait calls are not physical park counts",
            environment_policy: "closed-v1",
            editor_arguments: request.editor_arguments(),
            passthrough_environment: BTreeMap::new(),
        };
        let encoded = serde_json::to_value(manifest).expect("serialize actual input manifest");
        assert_eq!(
            encoded["editor_arguments"],
            json!(request.editor_arguments())
        );
        assert_eq!(encoded["editor"]["path"], "/explicit artifact/neomacs");
        assert_eq!(encoded["variant"], json!(variant));
    }
}

#[test]
fn generated_programs_match_the_complete_reviewable_elisp() {
    for (variant, expected) in [
        (GreenThreadScenario::Yield, include_str!("yield.el")),
        (
            GreenThreadScenario::MutexHandoff,
            include_str!("mutex-handoff.el"),
        ),
    ] {
        let program = generate(variant);
        assert_eq!(program, expected);
        assert!(program.starts_with(";;; -*- lexical-binding: t; -*-\n"));
        assert!(!program.contains("@MODE@"));
        assert!(!program.contains("@SCENARIO@"));
        assert!(!program.contains("neomacs-make-parallel-thread"));
        assert!(program.contains("(setq results (list (thread-join a) (thread-join b)))"));
    }
}

#[test]
fn typed_results_use_two_n_turns_and_do_not_require_a_fixed_wait_count() {
    for variant in [
        GreenThreadScenario::Yield,
        GreenThreadScenario::MutexHandoff,
    ] {
        for n in [1, 10, u32::MAX] {
            let result: PingPongResult = serde_json::from_value(valid_result(variant, n)).unwrap();
            assert!(validate(&request(variant, n), variant, &result).is_empty());
            let values = measurements(&result, 100);
            let metric = |name| values.iter().find(|m| m.name == name).unwrap().value;
            assert_eq!(metric(MetricName::Iterations), f64::from(n));
            assert_eq!(metric(MetricName::OperationCount), f64::from(n) * 2.0);
            assert_eq!(metric(MetricName::ProcessWallTime), 100.0);
            assert_eq!(metric(MetricName::WorkloadWallTime), 80.0);
            assert_eq!(
                metric(MetricName::PerOperationWallTime),
                80.0 / (f64::from(n) * 2.0)
            );
        }
    }
}

#[test]
fn incorrect_progress_or_worker_proof_never_publishes_measurements() {
    let workspace_tmp = crate::workspace_root().join("tmp");
    std::fs::create_dir_all(&workspace_tmp).unwrap();
    let scratch = tempfile::Builder::new()
        .prefix("neomacs-perf-green-ping-pong-")
        .tempdir_in(workspace_tmp)
        .unwrap();
    let harness = PerfHarness::new(scratch.path());
    for variant in [
        GreenThreadScenario::Yield,
        GreenThreadScenario::MutexHandoff,
    ] {
        let mut mutations = vec![
            ("/schema_version", json!(2)),
            ("/elapsed_wall_us", json!(0)),
            ("/scenario", json!("startup")),
            (
                "/variant",
                json!(if variant == GreenThreadScenario::Yield {
                    "mutex-handoff"
                } else {
                    "yield"
                }),
            ),
            ("/iterations", json!(9)),
            ("/completed_operations", json!(19)),
            ("/sequence", json!(18)),
            ("/counts/0", json!(9)),
            ("/counts/1", json!(11)),
            ("/final_turn", json!(1)),
            ("/helpers_compiled", json!(false)),
            ("/thunks_compiled", json!(false)),
            ("/workers_joined", json!(false)),
            ("/workers_distinct", json!(false)),
            ("/workers_live/0", json!(true)),
            ("/workers_live/1", json!(true)),
            ("/workers/0/id", json!(1)),
            ("/workers/1/completed", json!(9)),
            ("/workers/0/status", json!("error")),
            ("/workers/1/error", json!("worker failed")),
        ];
        if variant == GreenThreadScenario::Yield {
            mutations.push(("/workers/0/wait_calls", json!(8)));
        }
        for (pointer, replacement) in mutations {
            let mut raw = valid_result(variant, 10);
            *raw.pointer_mut(pointer).unwrap() = replacement;
            let report = harness
                .record_fixture_result(&request(variant, 10), &raw.to_string())
                .unwrap();
            assert!(
                report.artifact.verdict.measurements().is_none(),
                "{variant:?} {pointer} published measurements"
            );
            assert!(
                matches!(
                    report.artifact.verdict,
                    RunVerdict::CorrectnessMismatch { .. }
                ),
                "{variant:?} {pointer} was accepted"
            );
        }
    }
}

#[test]
fn wire_requires_all_fields_and_consistent_error_state() {
    let good = valid_result(GreenThreadScenario::Yield, 10);
    for key in good.as_object().unwrap().keys() {
        let mut raw = good.clone();
        raw.as_object_mut().unwrap().remove(key);
        assert!(
            serde_json::from_value::<PingPongResult>(raw).is_err(),
            "missing {key}"
        );
    }
    for key in good["workers"][0].as_object().unwrap().keys() {
        let mut raw = good.clone();
        raw["workers"][0].as_object_mut().unwrap().remove(key);
        assert!(
            serde_json::from_value::<PingPongResult>(raw).is_err(),
            "missing worker {key}"
        );
    }
    for (pointer, replacement) in [
        ("/variant", json!("unknown")),
        ("/workers", json!([])),
        ("/workers/0/wait_calls", json!(-1)),
        ("/counts", json!([10])),
        ("/sequence", json!(20.5)),
        ("/error", json!("error with ok status")),
    ] {
        let mut raw = good.clone();
        *raw.pointer_mut(pointer).unwrap() = replacement;
        assert!(
            serde_json::from_value::<PingPongResult>(raw).is_err(),
            "{pointer}"
        );
    }
    for pointer in ["", "/workers/0"] {
        let mut raw = good.clone();
        raw.pointer_mut(pointer)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("unrecognized_proof".to_owned(), json!(true));
        assert!(
            serde_json::from_value::<PingPongResult>(raw).is_err(),
            "extra field at {pointer}"
        );
    }
    let mut missing_error = good.clone();
    missing_error["status"] = json!("error");
    assert!(serde_json::from_value::<PingPongResult>(missing_error).is_err());
    let mut failure = good;
    failure["status"] = json!("error");
    failure["error"] = json!("explicit worker failure");
    let result: PingPongResult = serde_json::from_value(failure).unwrap();
    assert!(
        !validate(
            &request(GreenThreadScenario::Yield, 10),
            GreenThreadScenario::Yield,
            &result
        )
        .is_empty()
    );
}

#[test]
fn unsupported_frontends_and_counter_scopes_fail_before_editor_discovery() {
    for variant in [
        GreenThreadScenario::Yield,
        GreenThreadScenario::MutexHandoff,
    ] {
        for request in [
            request(variant, 1).with_frontend(Frontend::Tui {
                rows: 24,
                columns: 80,
            }),
            request(variant, 1).with_counters(Some(CounterScope::EditLoop)),
            request(variant, 1).with_counters(Some(CounterScope::WholeProcessMainThread)),
        ] {
            assert!(
                prepare(
                    Path::new("/unused/workspace"),
                    &request,
                    variant,
                    Path::new("/unused/run")
                )
                .err()
                .unwrap()
                .contains("batch and whole-process")
            );
        }
    }
}
