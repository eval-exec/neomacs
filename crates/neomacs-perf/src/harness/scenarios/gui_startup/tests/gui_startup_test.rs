use std::num::NonZeroU32;

use crate::{Frontend, RunRequest, ScenarioId};

use super::*;

const LAUNCH: u64 = 1_700_000_000_000_000;

fn request() -> RunRequest {
    RunRequest::new(
        ScenarioId::GuiStartup,
        "fake-neomacs",
        NonZeroU32::new(1).expect("non-zero iterations"),
    )
    .with_frontend(Frontend::Gui {
        width: 1200,
        height: 800,
    })
}

/// A Neomacs timeline: the healthy order, each milestone `step` ms apart.
fn renderer_timeline(skip: Option<StartupMilestone>) -> String {
    <StartupMilestone as strum::VariantArray>::VARIANTS
        .iter()
        .enumerate()
        .filter(|(_, milestone)| Some(**milestone) != skip)
        .map(|(index, milestone)| {
            format!(
                r#"{{"milestone":"{milestone}","unix_us":{}}}"#,
                LAUNCH + 10_000 + index as u64 * 50_000
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn result_json(renderer_timeline: Option<&str>) -> String {
    let renderer_timeline = renderer_timeline
        .map(|text| serde_json::to_string(text).expect("encode timeline text"))
        .unwrap_or_else(|| "null".to_owned());
    format!(
        r#"{{
          "schema_version": 1,
          "scenario": "gui-startup",
          "status": "ok",
          "iterations": 1,
          "launch_unix_us": {LAUNCH},
          "before_init_unix_us": {},
          "after_init_unix_us": {},
          "window_setup_unix_us": {},
          "first_redisplay_unix_us": {},
          "renderer_timeline": {renderer_timeline},
          "error": null
        }}"#,
        LAUNCH + 60_000,
        LAUNCH + 90_000,
        LAUNCH + 120_000,
        LAUNCH + 200_000,
    )
}

fn metric(measurements: &[Measurement], name: MetricName) -> Option<f64> {
    measurements
        .iter()
        .find(|measurement| measurement.name == name)
        .map(|measurement| measurement.value)
}

fn invariants(mismatches: &[CorrectnessMismatch]) -> Vec<&str> {
    mismatches
        .iter()
        .map(|mismatch| mismatch.invariant.as_str())
        .collect()
}

#[test]
fn gnu_first_frame_is_its_first_forced_redisplay() {
    let result: GuiStartupResult =
        serde_json::from_str(&result_json(None)).expect("GNU result parses");
    assert!(validate(&request(), &result).is_empty());
    let measurements = measurements(&result, 400_000);
    assert_eq!(
        metric(&measurements, MetricName::LaunchToFirstFrame),
        Some(200_000.0)
    );
    assert_eq!(
        metric(&measurements, MetricName::LaunchToBeforeInit),
        Some(60_000.0)
    );
    assert_eq!(
        metric(&measurements, MetricName::LaunchToWindowSetup),
        Some(120_000.0)
    );
    assert_eq!(metric(&measurements, MetricName::LaunchToGpuDevice), None);
    for measurement in &measurements {
        assert_eq!(measurement.unit, measurement.name.canonical_unit());
    }
}

#[test]
fn neomacs_first_frame_is_the_presentation_its_renderer_recorded() {
    let timeline = renderer_timeline(None);
    let result: GuiStartupResult =
        serde_json::from_str(&result_json(Some(&timeline))).expect("Neomacs result parses");
    assert!(validate(&request(), &result).is_empty());
    let measurements = measurements(&result, 400_000);
    // FirstFramePresented is the seventh milestone: 10 ms + 6 * 50 ms.
    assert_eq!(
        metric(&measurements, MetricName::LaunchToFirstFrame),
        Some(310_000.0)
    );
    assert_eq!(
        metric(&measurements, MetricName::LaunchToFirstRedisplay),
        Some(200_000.0)
    );
    assert_eq!(
        metric(&measurements, MetricName::LaunchToProcessEntered),
        Some(10_000.0)
    );
    assert_eq!(
        metric(&measurements, MetricName::LaunchToRendererReady),
        Some(260_000.0)
    );
    assert_eq!(
        measurements
            .iter()
            .filter(|measurement| measurement.name == MetricName::LaunchToFirstFrame)
            .count(),
        1,
        "one first-frame sample per run"
    );
}

#[test]
fn an_incomplete_renderer_timeline_is_a_correctness_mismatch() {
    let timeline = renderer_timeline(Some(StartupMilestone::GpuDeviceReady));
    let result: GuiStartupResult =
        serde_json::from_str(&result_json(Some(&timeline))).expect("result parses");
    let mismatches = validate(&request(), &result);
    assert_eq!(invariants(&mismatches), ["renderer-timeline-complete"]);
    assert!(mismatches[0].actual.contains("gpu-device-ready"));
}

#[test]
fn a_causally_impossible_renderer_timeline_is_rejected() {
    // The renderer is stamped before the device it was built on.
    let timeline = renderer_timeline(None).replace(
        &format!(r#""gpu-device-ready","unix_us":{}"#, LAUNCH + 210_000),
        &format!(r#""gpu-device-ready","unix_us":{}"#, LAUNCH + 290_000),
    );
    let result: GuiStartupResult =
        serde_json::from_str(&result_json(Some(&timeline))).expect("result parses");
    let mismatches = validate(&request(), &result);
    assert_eq!(invariants(&mismatches), ["renderer-timeline-causal"]);
    assert_eq!(
        mismatches[0].expected,
        "gpu-device-ready before renderer-ready"
    );
}

#[test]
fn lisp_phases_out_of_order_or_before_launch_are_rejected() {
    let swapped = result_json(None)
        .replace(
            &format!(r#""after_init_unix_us": {}"#, LAUNCH + 90_000),
            &format!(r#""after_init_unix_us": {}"#, LAUNCH + 130_000),
        )
        .replace(
            &format!(r#""before_init_unix_us": {}"#, LAUNCH + 60_000),
            &format!(r#""before_init_unix_us": {}"#, LAUNCH - 1),
        );
    let result: GuiStartupResult = serde_json::from_str(&swapped).expect("result parses");
    assert_eq!(
        invariants(&validate(&request(), &result)),
        ["before-init-after-launch", "window-setup-after-after-init"]
    );
}

#[test]
fn a_malformed_or_duplicated_timeline_is_an_invalid_result_not_a_sample() {
    let timeline = format!(
        "{}\n{}",
        renderer_timeline(None),
        r#"{"milestone":"process-entered","unix_us":1}"#
    );
    let error = serde_json::from_str::<GuiStartupResult>(&result_json(Some(&timeline)))
        .expect_err("a duplicated milestone must not parse");
    assert!(error.to_string().contains("process-entered"), "{error}");
}

#[test]
fn startup_is_one_iteration_per_process() {
    let request = RunRequest::new(
        ScenarioId::GuiStartup,
        "fake-neomacs",
        NonZeroU32::new(3).expect("non-zero iterations"),
    )
    .with_frontend(Frontend::Gui {
        width: 1200,
        height: 800,
    });
    let result: GuiStartupResult = serde_json::from_str(&result_json(None)).expect("result parses");
    assert_eq!(invariants(&validate(&request, &result)), ["iterations"]);
}

#[test]
fn a_failed_fixture_reports_its_error_and_no_phase_samples() {
    let failed = result_json(None)
        .replace(r#""status": "ok""#, r#""status": "error""#)
        .replace(
            r#""error": null"#,
            r#""error": "window-setup-hook never ran""#,
        )
        .replace(
            &format!(r#""window_setup_unix_us": {}"#, LAUNCH + 120_000),
            r#""window_setup_unix_us": null"#,
        )
        .replace(
            &format!(r#""first_redisplay_unix_us": {}"#, LAUNCH + 200_000),
            r#""first_redisplay_unix_us": null"#,
        );
    let result: GuiStartupResult = serde_json::from_str(&failed).expect("result parses");
    let mismatches = validate(&request(), &result);
    assert_eq!(invariants(&mismatches), ["scenario-outcome"]);
    assert_eq!(mismatches[0].actual, "error: window-setup-hook never ran");
    assert_eq!(
        measurements(&result, 400_000)
            .iter()
            .map(|measurement| measurement.name)
            .collect::<Vec<_>>(),
        [MetricName::ProcessWallTime],
        "a failed startup yields no phase samples"
    );
}

#[test]
fn a_completed_run_missing_any_stamp_is_an_invalid_result() {
    for field in [
        "launch_unix_us",
        "before_init_unix_us",
        "after_init_unix_us",
        "window_setup_unix_us",
        "first_redisplay_unix_us",
    ] {
        let json = result_json(None);
        let start = json
            .find(&format!(r#""{field}": "#))
            .expect("field present");
        let end = start + json[start..].find(',').expect("field ends");
        let missing = format!(r#"{}"{field}": null{}"#, &json[..start], &json[end..]);
        let error = serde_json::from_str::<GuiStartupResult>(&missing)
            .expect_err("an ok run without a stamp must not parse");
        assert!(error.to_string().contains(field), "{field}: {error}");
    }
}

#[test]
fn lisp_stamps_are_indexed_by_declaration_order() {
    for (index, &milestone) in <LispMilestone as strum::VariantArray>::VARIANTS
        .iter()
        .enumerate()
    {
        assert_eq!(milestone as usize, index, "{milestone:?}");
    }
}

#[test]
fn every_renderer_milestone_reports_a_distinct_microsecond_metric() {
    let mut seen = Vec::new();
    for &milestone in <StartupMilestone as strum::VariantArray>::VARIANTS {
        let name = renderer_metric(milestone);
        assert_eq!(name.canonical_unit(), crate::MetricUnit::Microseconds);
        assert!(!seen.contains(&name), "{milestone} reuses {name:?}");
        seen.push(name);
    }
    for &milestone in <LispMilestone as strum::VariantArray>::VARIANTS {
        assert!(
            !seen.contains(&milestone.metric()),
            "{milestone:?} collides"
        );
        seen.push(milestone.metric());
    }
}

#[test]
fn the_probe_follows_the_editor_kind_and_refuses_an_unknown_one() {
    let directory = Path::new("/run/perf");
    assert!(matches!(
        StartupProbe::for_editor(EditorKind::Neomacs, directory),
        Ok(StartupProbe::RendererTimeline(path)) if path == directory.join(TIMELINE_FILE)
    ));
    assert!(matches!(
        StartupProbe::for_editor(EditorKind::GnuEmacs, directory),
        Ok(StartupProbe::SynchronousRedisplay)
    ));
    assert!(StartupProbe::for_editor(EditorKind::Unknown, directory).is_err());
}

#[test]
fn launch_preparation_clears_a_previous_attempts_timeline_and_stamps_the_launch() {
    let scratch =
        neomacs_test_env::TestScratchDir::bounded("gui-startup-launch").expect("create scratch");
    let path = scratch.path().join(
        ::neomacs_test_env::RelativeTestPath::new(TIMELINE_FILE).expect("relative timeline path"),
    );
    #[expect(clippy::disallowed_methods, reason = "test scratch input")]
    fs::write(&path, "stale\n").expect("seed stale timeline");
    let probe = StartupProbe::RendererTimeline(path.clone());
    let mut command = Command::new("true");
    probe.add_environment(&mut command);
    let before = UnixMicros::now();
    probe.prepare_launch(&mut command).expect("prepare launch");
    assert!(!path.exists(), "the stale timeline must be gone");
    let environment: BTreeMap<_, _> = command
        .get_envs()
        .filter_map(|(name, value)| Some((name.to_str()?, value?.to_str()?)))
        .collect();
    assert_eq!(
        environment.get(STARTUP_TIMELINE_ENV).copied(),
        path.to_str()
    );
    let stamped: u64 = environment[LAUNCH_ENV].parse().expect("integer stamp");
    assert!(stamped >= before.get());
    // No file is not an error: the first attempt has none to clear.
    probe
        .prepare_launch(&mut command)
        .expect("prepare without a file");
}
