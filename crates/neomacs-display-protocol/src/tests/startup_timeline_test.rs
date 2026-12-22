use super::*;

fn line(milestone: StartupMilestone, micros: u64) -> String {
    serde_json::to_string(&StartupTimelineRecord {
        milestone,
        unix_us: UnixMicros::new(micros),
    })
    .expect("encode record")
}

#[test]
fn milestones_serialize_as_kebab_case_and_round_trip() {
    let encoded = line(StartupMilestone::FirstFramePresented, 1_700_000_000_000_042);
    assert_eq!(
        encoded,
        r#"{"milestone":"first-frame-presented","unix_us":1700000000000042}"#
    );
    let timeline = StartupTimeline::parse(&encoded).expect("parse one record");
    assert_eq!(
        timeline.get(StartupMilestone::FirstFramePresented),
        Some(UnixMicros::new(1_700_000_000_000_042))
    );
    for milestone in StartupMilestone::VARIANTS {
        assert_eq!(milestone.to_string(), milestone.as_str());
    }
}

#[test]
fn parse_reports_missing_milestones_in_startup_order() {
    let text = [
        line(StartupMilestone::RendererReady, 30),
        String::new(),
        line(StartupMilestone::ProcessEntered, 10),
    ]
    .join("\n");
    let timeline = StartupTimeline::parse(&text).expect("parse with a blank line");
    assert_eq!(
        timeline.missing().collect::<Vec<_>>(),
        vec![
            StartupMilestone::EvaluatorReady,
            StartupMilestone::NativeWindowCreated,
            StartupMilestone::GpuAdaptersEnumerated,
            StartupMilestone::GpuDeviceReady,
            StartupMilestone::FirstFramePresented,
        ]
    );
}

#[test]
fn parse_rejects_a_milestone_recorded_twice() {
    let text = [
        line(StartupMilestone::ProcessEntered, 10),
        line(StartupMilestone::ProcessEntered, 11),
    ]
    .join("\n");
    assert_eq!(
        StartupTimeline::parse(&text),
        Err(StartupTimelineError::Duplicate(
            StartupMilestone::ProcessEntered
        ))
    );
}

#[test]
fn parse_rejects_unknown_fields_and_milestones() {
    for bad in [
        r#"{"milestone":"process-entered","unix_us":1,"extra":2}"#,
        r#"{"milestone":"window-shown","unix_us":1}"#,
        r#"{"milestone":"process-entered","unix_us":-1}"#,
    ] {
        assert!(
            matches!(
                StartupTimeline::parse(bad),
                Err(StartupTimelineError::Malformed { line: 1, .. })
            ),
            "{bad} must be malformed"
        );
    }
}

#[test]
fn micros_since_refuses_a_backwards_interval() {
    let early = UnixMicros::new(100);
    let late = UnixMicros::new(250);
    assert_eq!(late.micros_since(early), Some(150));
    assert_eq!(early.micros_since(late), None);
}

#[test]
fn recorder_appends_each_milestone_once() {
    let scratch = neomacs_test_env::TestScratchDir::bounded("startup-timeline")
        .expect("create startup timeline scratch");
    let path = scratch.path().join("timeline.jsonl");
    let recorder = Recorder::new(path.clone());
    recorder.record(StartupMilestone::ProcessEntered, UnixMicros::new(5));
    recorder.record(StartupMilestone::ProcessEntered, UnixMicros::new(6));
    recorder.record(StartupMilestone::RendererReady, UnixMicros::new(9));
    let text = std::fs::read_to_string(&path).expect("read timeline");
    assert_eq!(text.lines().count(), 2, "{text}");
    let timeline = StartupTimeline::parse(&text).expect("parse recorded timeline");
    assert_eq!(
        timeline.get(StartupMilestone::ProcessEntered),
        Some(UnixMicros::new(5))
    );
    assert_eq!(
        timeline.get(StartupMilestone::RendererReady),
        Some(UnixMicros::new(9))
    );
}

#[test]
fn every_requirement_is_an_earlier_variant_so_a_healthy_order_is_causal() {
    for milestone in StartupMilestone::VARIANTS {
        for required in milestone.requires() {
            assert!(
                required < milestone,
                "{milestone} requires later {required}"
            );
        }
    }
}

#[test]
fn causality_violations_name_the_broken_pair_and_ignore_independent_order() {
    // GPU bring-up before the window and the evaluator is allowed.
    let early_gpu = [
        line(StartupMilestone::ProcessEntered, 10),
        line(StartupMilestone::GpuAdaptersEnumerated, 20),
        line(StartupMilestone::GpuDeviceReady, 30),
        line(StartupMilestone::EvaluatorReady, 40),
        line(StartupMilestone::NativeWindowCreated, 50),
        line(StartupMilestone::RendererReady, 60),
        line(StartupMilestone::FirstFramePresented, 70),
    ]
    .join("\n");
    let timeline = StartupTimeline::parse(&early_gpu).expect("parse early-gpu timeline");
    assert_eq!(timeline.causality_violations().count(), 0);
    assert_eq!(timeline.missing().count(), 0);

    // A renderer stamped before the window it draws into is not.
    let broken = [
        line(StartupMilestone::ProcessEntered, 10),
        line(StartupMilestone::RendererReady, 20),
        line(StartupMilestone::NativeWindowCreated, 30),
    ]
    .join("\n");
    let timeline = StartupTimeline::parse(&broken).expect("parse broken timeline");
    assert_eq!(
        timeline.causality_violations().collect::<Vec<_>>(),
        vec![(
            StartupMilestone::NativeWindowCreated,
            StartupMilestone::RendererReady
        )]
    );
}
