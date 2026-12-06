use super::*;

fn row(index: i64, start: i64, end: i64) -> DisplayRowSnapshot {
    DisplayRowSnapshot {
        row: index,
        start_buffer_pos: Some(LispCharPos1::new(start)),
        end_buffer_pos: Some(LispCharPos1::new(end)),
        ..DisplayRowSnapshot::default()
    }
}

#[test]
fn measurement_probe_is_not_itself_a_viewport_commit() {
    let initial = vec![row(0, 1, 10), row(1, 11, 20), row(2, 21, 30)];
    let ViewportDecision::NeedMoreMeasurement(measurement) = ForwardViewportMeasurement::begin(
        &initial,
        ResolvedWindowStart::from_layout_charpos(1),
        ScrollPolicy::Unlimited,
        neovm_core::window::ScrollMargin::default(),
    ) else {
        panic!("display uncertainty should request measurement")
    };
    assert_eq!(measurement.probe_window_start(), LayoutCharPos0::new(30));

    let probe = vec![row(0, 30, 39), row(1, 40, 49), row(2, 50, 59)];
    assert_eq!(
        measurement.observe(&probe, LispCharPos1::new(45), false),
        ViewportDecision::Commit {
            window_start: ResolvedWindowStart::from_layout_charpos(20)
        },
        "point is two rows below the old bottom, so policy advances two old rows"
    );
}

#[test]
fn default_policy_places_point_relative_without_a_forward_probe() {
    let initial = vec![row(0, 1, 10), row(1, 11, 20), row(2, 21, 30)];
    assert_eq!(
        ForwardViewportMeasurement::begin(
            &initial,
            ResolvedWindowStart::from_layout_charpos(1),
            ScrollPolicy::Recenter,
            neovm_core::window::ScrollMargin::default(),
        ),
        ViewportDecision::PlaceRelativeToPoint {
            lines_above_point: 1,
            fallback_window_start: ResolvedWindowStart::from_layout_charpos(1),
        },
        "GNU's default policy skips try_scrolling and measures backward from point"
    );
}

#[test]
fn trailing_non_buffer_row_does_not_hide_the_last_probe_boundary() {
    let mut initial = vec![row(0, 1, 10), row(1, 11, 20), row(2, 21, 30)];
    initial.push(DisplayRowSnapshot::default());

    let ViewportDecision::NeedMoreMeasurement(measurement) = ForwardViewportMeasurement::begin(
        &initial,
        ResolvedWindowStart::from_layout_charpos(1),
        ScrollPolicy::Unlimited,
        neovm_core::window::ScrollMargin::default(),
    ) else {
        panic!("an EOB/filler row must not discard the preceding measured boundary")
    };

    assert_eq!(measurement.probe_window_start(), LayoutCharPos0::new(30));
    assert_eq!(measurement.rows_before_probe, 3);
    assert_eq!(measurement.viewport_rows, 4);
}

#[test]
fn bounded_forward_probe_switches_to_point_relative_placement() {
    let initial = vec![row(0, 1, 10), row(1, 11, 20), row(2, 21, 30)];
    let ViewportDecision::NeedMoreMeasurement(measurement) = ForwardViewportMeasurement::begin(
        &initial,
        ResolvedWindowStart::from_layout_charpos(1),
        ScrollPolicy::Conservative { max_lines: 2 },
        neovm_core::window::ScrollMargin::default(),
    ) else {
        panic!("bounded conservative scrolling should measure nearby rows")
    };
    let probe = vec![row(0, 30, 39), row(1, 40, 49), row(2, 50, 59)];
    assert_eq!(
        measurement.observe(&probe, LispCharPos1::new(90), true),
        ViewportDecision::PlaceRelativeToPoint {
            lines_above_point: 1,
            fallback_window_start: ResolvedWindowStart::from_layout_charpos(1),
        },
        "once the nearest possible point row exceeds scroll_max, GNU recenters"
    );
}

#[test]
fn measured_point_without_enough_progress_never_accepts_the_probe() {
    let initial = vec![row(0, 1, 10)];
    let ViewportDecision::NeedMoreMeasurement(measurement) = ForwardViewportMeasurement::begin(
        &initial,
        ResolvedWindowStart::from_layout_charpos(1),
        ScrollPolicy::Unlimited,
        neovm_core::window::ScrollMargin::default(),
    ) else {
        panic!("display uncertainty should request measurement")
    };
    let probe = vec![
        row(0, 10, 10),
        row(1, 10, 10),
        row(2, 10, 10),
        row(3, 10, 10),
        row(4, 10, 99),
    ];

    assert_eq!(
        measurement.observe(&probe, LispCharPos1::new(99), false),
        ViewportDecision::PlaceRelativeToPoint {
            lines_above_point: 0,
            fallback_window_start: ResolvedWindowStart::from_layout_charpos(1),
        },
        "a transient probe must not become the presentation when its rows cannot supply a policy-approved start"
    );
}

fn probe_measurement() -> ForwardViewportMeasurement {
    let initial = vec![row(0, 1, 10), row(1, 11, 20), row(2, 21, 30)];
    let ViewportDecision::NeedMoreMeasurement(measurement) = ForwardViewportMeasurement::begin(
        &initial,
        ResolvedWindowStart::from_layout_charpos(1),
        ScrollPolicy::Conservative { max_lines: 30 },
        neovm_core::window::ScrollMargin::default(),
    ) else {
        panic!("a bounded conservative policy measures forward first")
    };
    measurement
}

#[test]
fn budget_left_keeps_the_producer_decision() {
    let measurement = probe_measurement();
    assert_eq!(
        ViewportDecision::NeedMoreMeasurement(measurement.clone())
            .resolve_with_budget(1, ViewportAttemptStart::Semantic(1)),
        Some(ViewportDecision::NeedMoreMeasurement(measurement))
    );
    let placement = ViewportDecision::PlaceRelativeToPoint {
        lines_above_point: 0,
        fallback_window_start: ResolvedWindowStart::from_layout_charpos(1),
    };
    assert_eq!(
        placement
            .clone()
            .resolve_with_budget(1, ViewportAttemptStart::MeasurementProbe { origin: 1 }),
        Some(placement)
    );
}

#[test]
fn spent_budget_ends_the_leaf_at_a_semantic_start() {
    // The hang behind "SPC SPC after a resize": with no retries left the
    // producer kept asking for a placement that resolved to the start it
    // already had. GNU reaches `done:` instead (xdisp.c:21384-21398).
    let measurement = probe_measurement();
    assert_eq!(
        ViewportDecision::NeedMoreMeasurement(measurement)
            .resolve_with_budget(0, ViewportAttemptStart::Semantic(1)),
        None
    );
    assert_eq!(
        ViewportDecision::PlaceRelativeToPoint {
            lines_above_point: 0,
            fallback_window_start: ResolvedWindowStart::from_layout_charpos(1),
        }
        .resolve_with_budget(0, ViewportAttemptStart::Semantic(1)),
        None
    );
}

#[test]
fn spent_budget_never_publishes_a_measurement_probe() {
    let measurement = probe_measurement();
    let fallback = measurement.fallback_placement();
    assert!(matches!(
        fallback,
        ViewportDecision::PlaceRelativeToPoint { .. }
    ));
    assert_eq!(
        ViewportDecision::NeedMoreMeasurement(measurement)
            .resolve_with_budget(0, ViewportAttemptStart::MeasurementProbe { origin: 1 }),
        Some(fallback.clone())
    );
    assert_eq!(
        fallback
            .clone()
            .resolve_with_budget(0, ViewportAttemptStart::MeasurementProbe { origin: 1 }),
        Some(fallback)
    );
}

#[test]
fn settled_decisions_need_no_retry_at_any_budget() {
    for budget in [0, 1] {
        for start in [
            ViewportAttemptStart::Semantic(1),
            ViewportAttemptStart::MeasurementProbe { origin: 1 },
        ] {
            assert_eq!(
                ViewportDecision::Keep.resolve_with_budget(budget, start),
                None
            );
            assert_eq!(
                ViewportDecision::Commit {
                    window_start: ResolvedWindowStart::from_layout_charpos(1)
                }
                .resolve_with_budget(budget, start),
                None
            );
        }
    }
}

fn sized_row(index: i64, start: i64, end: i64, y: i64, height: i64) -> DisplayRowSnapshot {
    DisplayRowSnapshot {
        row: index,
        y,
        height,
        start_buffer_pos: Some(LispCharPos1::new(start)),
        end_buffer_pos: Some(LispCharPos1::new(end)),
        ..DisplayRowSnapshot::default()
    }
}

#[test]
fn continuation_snap_picks_nearest_wrap_start_at_or_before_point() {
    // 202-char logical line wrapped into rows starting at Lisp 1, 80, 159 (0-based: 0, 79, 158).
    // DisplayRowSnapshot::end_buffer_pos is inclusive 1-based.
    // target_start = 121 (Lisp 122), point = 171 (Lisp 172): 158 is closer than 79 (37 < 42).
    let rows = vec![
        sized_row(0, 1, 79, 0, 16),
        sized_row(1, 80, 158, 16, 16),
        sized_row(2, 159, 202, 32, 16),
        sized_row(3, 203, 203, 48, 16),
    ];
    let m = ContinuationStartMeasurement::new(
        121,
        171,
        202,
        0,
        ContinuationStartTrigger::ModifiedBeforeStart,
    );
    assert_eq!(
        m.observe(&rows, 320),
        ContinuationStartOutcome::Resolved {
            snapped: 158,
            set_force_start: true,
        }
    );
}

#[test]
fn continuation_snap_falls_back_to_pos_before_point_when_nearest_wrap_exceeds_point() {
    // Case f1: 75 'a' + composed '@' + " ta" wraps at Lisp 89 (0-based 88),
    // target_start = 78 (Lisp 79), point = 86 (Lisp 87).
    // Nearest row start is 88 (> 86), so GNU falls back to pos_before_pt = 0 (Lisp 1).
    let rows = vec![
        sized_row(0, 1, 88, 0, 16),
        sized_row(1, 89, 91, 16, 16),
        sized_row(2, 92, 92, 32, 16),
    ];
    let m = ContinuationStartMeasurement::new(
        78,
        86,
        91,
        0,
        ContinuationStartTrigger::WindowsOrBuffersChanged,
    );
    assert_eq!(
        m.observe(&rows, 320),
        ContinuationStartOutcome::Resolved {
            snapped: 0,
            set_force_start: false,
        }
    );
}

#[test]
fn continuation_snap_truncated_line_snaps_to_line_start() {
    let rows = vec![sized_row(0, 1, 201, 0, 16), sized_row(1, 202, 202, 16, 16)];
    let m = ContinuationStartMeasurement::new(
        79,
        169,
        201,
        0,
        ContinuationStartTrigger::WindowsOrBuffersChanged,
    );
    assert_eq!(
        m.observe(&rows, 320),
        ContinuationStartOutcome::Resolved {
            snapped: 0,
            set_force_start: false,
        }
    );
}

#[test]
fn continuation_snap_continues_across_multiple_viewport_probes() {
    // Giant line spanning 2 viewport heights before reaching target_start = 150.
    let m = ContinuationStartMeasurement::new(
        150,
        180,
        250,
        0,
        ContinuationStartTrigger::WindowsOrBuffersChanged,
    );
    let pass1 = vec![sized_row(0, 1, 50, 0, 16), sized_row(1, 51, 100, 16, 16)];
    let ContinuationStartOutcome::NeedMore(m2) = m.observe(&pass1, 32) else {
        panic!("expected NeedMore when target_start lies past first probe viewport");
    };
    assert_eq!(m2.probe_start(), 100);
    let pass2 = vec![
        sized_row(0, 101, 150, 0, 16),
        sized_row(1, 151, 200, 16, 16),
    ];
    assert_eq!(
        m2.observe(&pass2, 32),
        ContinuationStartOutcome::Resolved {
            snapped: 150,
            set_force_start: false,
        }
    );
}

#[test]
fn continuation_snap_modified_before_start_declines_when_point_not_fully_visible() {
    // Viewport height is 16px (1 row), snapped = 79 (y=16), point = 171 is on row y=32 (rel_bottom=32 > 16).
    let rows = vec![
        sized_row(0, 1, 79, 0, 16),
        sized_row(1, 80, 158, 16, 16),
        sized_row(2, 159, 202, 32, 16),
    ];
    let m = ContinuationStartMeasurement::new(
        100,
        171,
        202,
        0,
        ContinuationStartTrigger::ModifiedBeforeStart,
    );
    assert_eq!(m.observe(&rows, 16), ContinuationStartOutcome::Keep);
}

#[test]
fn continuation_snap_modified_before_start_probes_for_point_visibility() {
    // Viewport height is 32px (2 rows). First probe from line_start=0 sees
    // rows 0..79 (y=0..16) and 79..158 (y=16..32), picking snapped=79, while
    // point=171 lies on the next row (158..202) which IS within 32px of snapped=79.
    let pass1 = vec![sized_row(0, 1, 79, 0, 16), sized_row(1, 80, 158, 16, 16)];
    let m = ContinuationStartMeasurement::new(
        100,
        171,
        202,
        0,
        ContinuationStartTrigger::ModifiedBeforeStart,
    );
    let ContinuationStartOutcome::NeedMore(m2) = m.observe(&pass1, 32) else {
        panic!("expected NeedMore to measure point visibility starting from snapped");
    };
    assert_eq!(m2.probe_start(), 158);
    let pass2 = vec![sized_row(0, 159, 202, 0, 16)];
    assert_eq!(
        m2.observe(&pass2, 32),
        ContinuationStartOutcome::Resolved {
            snapped: 79,
            set_force_start: true,
        }
    );
}
