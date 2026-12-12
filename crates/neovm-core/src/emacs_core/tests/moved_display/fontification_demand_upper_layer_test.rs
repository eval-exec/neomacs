//! fontification_demand_test tests re-homed to the core upper-layer harness.
//!
//! Re-homed from neovm-display (display upper-layer re-home).
use crate::emacs_core::xdisp::*;
use neovm_edit::buffer::BufferId;
use neovm_edit::buffer::CharLen;
use neovm_edit::buffer::CharPos0;
use neovm_edit::buffer::CharRange;
use neovm_edit::emacs_core::textprop::FontificationBoundaryMode;
use neovm_eval::emacs_core::eval::Context;
const NO_MARK_HOOK: &str = r#"
(setq fontification-functions
  (list (lambda (pos) (setq ttykey-demand-calls (cons pos ttykey-demand-calls)))))
"#;

#[test]
fn truthy_and_defer_certify_exact_clamped_character_extent_without_callbacks() {
    for value in ["t", "'defer", "\"truthy\""] {
        let (mut eval, buffer) = scene(NO_MARK_HOOK);
        eval.eval_str(&format!(
            "(put-text-property 1 (point-max) 'fontified {value})"
        ))
        .unwrap();
        let (outcome, witness) = observed(&mut eval, buffer, -100, i64::MAX);
        assert_eq!(outcome, RedisplayFontificationOutcome::Unchanged);
        let RedisplayFontificationWitness::NoDemand(coverage) = witness else {
            panic!("all effective values are non-nil: {witness:?}");
        };
        assert!(coverage.covers(buffer, chars(0, 10)));
        assert!(
            !coverage.covers(buffer, chars(0, 11)),
            "EOB is not source text"
        );
        assert_eq!(
            coverage.spans().collect::<Vec<_>>(),
            vec![(buffer, chars(0, 10))]
        );
        assert!(eval.eval_str("ttykey-demand-calls").unwrap().is_nil());
    }
}

fn assert_resolved_truthy_demand_observation(setup: &str) {
    for mode in [
        FontificationBoundaryMode::Off,
        FontificationBoundaryMode::On,
    ] {
        let mut observations = Vec::new();
        for observe in [false, true] {
            let (mut eval, buffer) = scene(NO_MARK_HOOK);
            eval.eval_str(setup).expect("effective non-nil fallback");
            assert!(
                eval.eval_str(
                    "(and (get-char-property 1 'fontified)
                          (get-char-property 10 'fontified))"
                )
                .unwrap()
                .is_truthy(),
                "both ends must use an effective non-nil fallback: {setup}"
            );
            let outcome = if observe {
                let mut demand = RedisplayFontificationDemand::new();
                let outcome = neovm_display::test_support::authority::ensure_fontified_for_redisplay_inner_for_test(
                    &mut eval,
                    buffer,
                    0,
                    10,
                    mode,
                    &mut demand,
                )
                .expect("observed resolved fallback walk");
                let witness = demand.finish();
                let RedisplayFontificationWitness::NoDemand(coverage) = witness else {
                    panic!("effective truthy values require no callback: {setup}: {witness:?}");
                };
                assert!(coverage.covers(buffer, chars(0, 10)));
                assert!(!coverage.covers(buffer, chars(0, 11)));
                outcome
            } else {
                neovm_display::test_support::authority::ensure_fontified_for_redisplay_with_mode_for_test(&mut eval, buffer, 0, 10, mode)
                    .expect("legacy resolved fallback walk")
            };
            assert_eq!(outcome, RedisplayFontificationOutcome::Unchanged);
            let calls = eval.eval_str("ttykey-demand-calls").unwrap();
            assert!(calls.is_nil(), "fallback must suppress callbacks: {setup}");
            observations.push((
                outcome,
                neovm_eval::emacs_core::print::print_value(&calls).into_lisp_text(),
            ));
        }
        assert_eq!(observations[0], observations[1], "{mode:?}: {setup}");
    }
}

fn chars(start: usize, end: usize) -> CharRange {
    CharRange::from_start_len(CharPos0::new(start), CharLen::new(end - start))
}

fn observed(
    eval: &mut Context,
    buffer: BufferId,
    start: i64,
    end: i64,
) -> (RedisplayFontificationOutcome, RedisplayFontificationWitness) {
    let mut demand = RedisplayFontificationDemand::new();
    let outcome = ensure_fontified_for_redisplay_with_demand(eval, buffer, start, end, &mut demand)
        .expect("canonical observed walk");
    (outcome, demand.finish())
}

fn scene(setup: &str) -> (Context, BufferId) {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    eval.eval_str("(insert \"abcdefghij\") (setq ttykey-demand-calls nil ttykey-demand-source-name (buffer-name))").unwrap();
    eval.eval_str(setup).unwrap();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    (eval, buffer)
}

/// GNU visits only the iterator stops whose `fontified` is nil: with
/// "abcdefghij", fontified t everywhere except 2-4 and 7-9, and a hook that
/// never marks, one `(redisplay t)` enters the hook at 2 and 7 only
/// (attested oracle, tmux 160x40; 8 calls across redisplay passes, positions
/// (2 7)).  The list is consed, so the trace is (7 2).
#[test]
fn nil_islands_enter_only_gnu_stops_even_when_callbacks_leave_nil() {
    let setup = format!(
        "{NO_MARK_HOOK} (put-text-property 1 (point-max) 'fontified t) \
        (put-text-property 2 4 'fontified nil) (put-text-property 7 9 'fontified nil)"
    );
    let mut traces = Vec::new();
    for observe in [false, true] {
        let (mut eval, buffer) = scene(&setup);
        let outcome = if observe {
            let (outcome, witness) = observed(&mut eval, buffer, 0, 10);
            assert!(matches!(
                witness,
                RedisplayFontificationWitness::CallbacksRan
            ));
            outcome
        } else {
            ensure_fontified_for_redisplay(&mut eval, buffer, 0, 10).unwrap()
        };
        assert_eq!(outcome, RedisplayFontificationOutcome::CallbacksUnchanged);
        traces.push(
            neovm_eval::emacs_core::print::print_value(
                &eval.eval_str("ttykey-demand-calls").unwrap(),
            )
            .into_lisp_text(),
        );
    }
    assert_eq!(traces, vec!["(7 2)", "(7 2)"]);
}

#[test]
fn actual_error_and_switching_callbacks_are_observed_and_source_restoration_is_unchanged() {
    for body in [
        "(signal 'error '(\"intentional fontifier error\"))",
        "(set-buffer (get-buffer-create \"*ttykey-demand-switch*\"))",
    ] {
        let setup = format!(
            r#"
        (setq fontification-functions
          (list (lambda (pos) (setq ttykey-demand-calls (cons pos ttykey-demand-calls)) {body})
                (lambda (pos) (setq ttykey-demand-calls (cons pos ttykey-demand-calls))
                  (save-current-buffer
                    (set-buffer ttykey-demand-source-name)
                    (put-text-property 1 (point-max) 'fontified t)))))
        "#
        );
        let mut traces = Vec::new();
        for observe in [false, true] {
            let (mut eval, buffer) = scene(&setup);
            let saved = eval
                .buffer_manager_mut()
                .create_buffer("*ttykey-demand-saved*");
            eval.set_current_buffer_unrecorded(saved).unwrap();
            let outcome = if observe {
                let (outcome, witness) = observed(&mut eval, buffer, 0, 10);
                assert!(matches!(
                    witness,
                    RedisplayFontificationWitness::CallbacksRan
                ));
                outcome
            } else {
                ensure_fontified_for_redisplay(&mut eval, buffer, 0, 10).unwrap()
            };
            assert_eq!(outcome, RedisplayFontificationOutcome::Fontified);
            assert_eq!(eval.buffer_manager().current_buffer_id(), Some(saved));
            traces.push(
                neovm_eval::emacs_core::print::print_value(
                    &eval.eval_str("ttykey-demand-calls").unwrap(),
                )
                .into_lisp_text(),
            );
        }
        assert_eq!(traces, vec!["(1 1)", "(1 1)"]);
    }
}

#[test]
fn sparse_requests_preserve_gaps_and_refuse_empty_eob_requests() {
    let (mut eval, buffer) = scene(NO_MARK_HOOK);
    eval.eval_str("(put-text-property 1 (point-max) 'fontified t)")
        .unwrap();
    let mut demand = RedisplayFontificationDemand::new();
    for (start, end) in [(0, 2), (7, 10)] {
        ensure_fontified_for_redisplay_with_demand(&mut eval, buffer, start, end, &mut demand)
            .unwrap();
    }
    let RedisplayFontificationWitness::NoDemand(coverage) = demand.finish() else {
        panic!("complete spans");
    };
    assert!(coverage.covers(buffer, chars(0, 2)));
    assert!(coverage.covers(buffer, chars(7, 10)));
    assert!(!coverage.covers(buffer, chars(0, 10)));
    let (_, witness) = observed(&mut eval, buffer, 10, i64::MAX);
    assert!(matches!(witness, RedisplayFontificationWitness::Unknown));
}

#[test]
fn nil_hooks_memory_full_and_overlays_never_construct_positive_witness() {
    for refusal in [
        "(setq fontification-functions nil)",
        "(setq memory-full t)",
        "(make-overlay 1 2)",
    ] {
        let (mut eval, buffer) = scene(NO_MARK_HOOK);
        eval.eval_str("(put-text-property 1 (point-max) 'fontified t)")
            .unwrap();
        eval.eval_str(refusal).unwrap();
        let (_, witness) = observed(&mut eval, buffer, 0, 10);
        assert!(
            matches!(witness, RedisplayFontificationWitness::Unknown),
            "{refusal}: {witness:?}"
        );
    }
}

#[test]
fn no_request_retry_abort_and_span_budget_cannot_publish_coverage() {
    assert!(matches!(
        RedisplayFontificationDemand::new().finish(),
        RedisplayFontificationWitness::Unknown
    ));
    let (mut eval, buffer) = scene(NO_MARK_HOOK);
    eval.eval_str("(put-text-property 1 (point-max) 'fontified t)")
        .unwrap();
    let mut aborted = RedisplayFontificationDemand::new();
    ensure_fontified_for_redisplay_with_demand(&mut eval, buffer, 0, 10, &mut aborted).unwrap();
    aborted.abort();
    assert!(matches!(
        aborted.finish(),
        RedisplayFontificationWitness::Aborted
    ));
    let mut budget = RedisplayFontificationDemand::new();
    for _ in 0..65 {
        ensure_fontified_for_redisplay_with_demand(&mut eval, buffer, 0, 1, &mut budget).unwrap();
    }
    assert!(matches!(
        budget.finish(),
        RedisplayFontificationWitness::Unknown
    ));
}

#[test]
fn first_and_last_nil_stops_are_callbacks_and_eob_is_not_source_coverage() {
    let setup = format!(
        "{NO_MARK_HOOK} (put-text-property 1 (point-max) 'fontified t) \
        (put-text-property 1 2 'fontified nil) (put-text-property 10 11 'fontified nil)"
    );
    let mut traces = Vec::new();
    for observe in [false, true] {
        let (mut eval, buffer) = scene(&setup);
        let outcome = if observe {
            let (outcome, witness) = observed(&mut eval, buffer, 0, i64::MAX);
            assert!(matches!(
                witness,
                RedisplayFontificationWitness::CallbacksRan
            ));
            outcome
        } else {
            ensure_fontified_for_redisplay(&mut eval, buffer, 0, i64::MAX).unwrap()
        };
        assert_eq!(outcome, RedisplayFontificationOutcome::CallbacksUnchanged);
        traces.push(
            neovm_eval::emacs_core::print::print_value(
                &eval.eval_str("ttykey-demand-calls").unwrap(),
            )
            .into_lisp_text(),
        );
    }
    assert_eq!(traces, vec!["(10 1)", "(10 1)"]);
}

#[test]
fn local_nil_shadows_default_and_local_t_expands_default_without_observer_changes() {
    let mut traces = Vec::new();
    for observe in [false, true] {
        let (mut eval, buffer) = scene(
            r#"
            (set-default 'fontification-functions
              (list (lambda (pos) (setq ttykey-demand-calls (cons pos ttykey-demand-calls)))))
            (make-local-variable 'fontification-functions)
            (setq fontification-functions nil)
        "#,
        );
        let mut demand = RedisplayFontificationDemand::new();
        let outcome = if observe {
            ensure_fontified_for_redisplay_with_demand(&mut eval, buffer, 0, 1, &mut demand)
                .unwrap()
        } else {
            ensure_fontified_for_redisplay(&mut eval, buffer, 0, 1).unwrap()
        };
        assert_eq!(outcome, RedisplayFontificationOutcome::Unchanged);
        if observe {
            assert!(matches!(
                demand.finish(),
                RedisplayFontificationWitness::Unknown
            ));
        }
        assert!(eval.eval_str("ttykey-demand-calls").unwrap().is_nil());
        eval.eval_str("(setq fontification-functions '(t))")
            .unwrap();
        let outcome = if observe {
            let (outcome, witness) = observed(&mut eval, buffer, 0, 1);
            assert!(matches!(
                witness,
                RedisplayFontificationWitness::CallbacksRan
            ));
            outcome
        } else {
            ensure_fontified_for_redisplay(&mut eval, buffer, 0, 1).unwrap()
        };
        assert_eq!(outcome, RedisplayFontificationOutcome::CallbacksUnchanged);
        traces.push(
            neovm_eval::emacs_core::print::print_value(
                &eval.eval_str("ttykey-demand-calls").unwrap(),
            )
            .into_lisp_text(),
        );
    }
    assert_eq!(traces, vec!["(1)", "(1)"]);
}

#[test]
fn observer_preserves_both_existing_explicit_boundary_modes() {
    for mode in [
        FontificationBoundaryMode::Off,
        FontificationBoundaryMode::On,
    ] {
        for setup in [
            format!("{NO_MARK_HOOK} (put-text-property 1 (point-max) 'fontified 'defer)"),
            format!("{NO_MARK_HOOK} (put-text-property 1 4 'fontified t)"),
        ] {
            let (mut plain, source) = scene(&setup);
            let expected =
                neovm_display::test_support::authority::ensure_fontified_for_redisplay_with_mode_for_test(&mut plain, source, 0, 10, mode).unwrap();
            let expected_calls = neovm_eval::emacs_core::print::print_value(
                &plain.eval_str("ttykey-demand-calls").unwrap(),
            )
            .into_lisp_text();
            drop(plain);
            let (mut observed_ctx, source) = scene(&setup);
            let mut demand = RedisplayFontificationDemand::new();
            let actual = neovm_display::test_support::authority::ensure_fontified_for_redisplay_inner_for_test(
                &mut observed_ctx,
                source,
                0,
                10,
                mode,
                &mut demand,
            )
            .unwrap();
            assert_eq!(actual, expected);
            assert_eq!(
                neovm_eval::emacs_core::print::print_value(
                    &observed_ctx.eval_str("ttykey-demand-calls").unwrap()
                )
                .into_lisp_text(),
                expected_calls
            );
            let witness = demand.finish();
            assert!(
                matches!(witness, RedisplayFontificationWitness::NoDemand(_))
                    || matches!(witness, RedisplayFontificationWitness::CallbacksRan)
            );
        }
    }
}

#[test]
fn category_truthy_values_produce_observed_no_demand_in_both_boundary_modes() {
    assert_resolved_truthy_demand_observation(
        "(put 'ttykey-demand-category 'fontified t)
         (put-text-property 1 (point-max) 'category 'ttykey-demand-category)",
    );
}

#[test]
fn default_truthy_values_produce_observed_no_demand_in_both_boundary_modes() {
    assert_resolved_truthy_demand_observation(
        "(set (make-local-variable 'default-text-properties) '(fontified t))",
    );
}

#[test]
fn alias_truthy_values_produce_observed_no_demand_in_both_boundary_modes() {
    assert_resolved_truthy_demand_observation(
        "(set (make-local-variable 'char-property-alias-alist)
              '((fontified ttykey-demand-alias)))
         (put-text-property 1 (point-max) 'ttykey-demand-alias t)",
    );
}

#[test]
fn actual_source_killing_callback_preserves_legacy_outcome_and_never_no_demand() {
    for mode in [
        FontificationBoundaryMode::Off,
        FontificationBoundaryMode::On,
    ] {
        let mut observations = Vec::new();
        for observe in [false, true] {
            let (mut eval, source) = scene(
                "(setq kill-buffer-hook nil kill-buffer-query-functions nil
                       fontification-functions
                       (list (lambda (pos)
                         (setq ttykey-demand-calls (cons pos ttykey-demand-calls))
                         (kill-buffer (current-buffer)))))",
            );
            let saved = eval
                .buffer_manager_mut()
                .create_buffer("*ttykey-demand-saved*");
            eval.set_current_buffer_unrecorded(saved).unwrap();
            let mut demand = RedisplayFontificationDemand::new();
            let result = if observe {
                let result = neovm_display::test_support::authority::ensure_fontified_for_redisplay_inner_for_test(
                    &mut eval,
                    source,
                    0,
                    10,
                    mode,
                    &mut demand,
                );
                // Match the public observed wrapper's error ownership.
                if result.is_err() {
                    demand.abort();
                }
                result
            } else {
                neovm_display::test_support::authority::ensure_fontified_for_redisplay_with_mode_for_test(&mut eval, source, 0, 10, mode)
            };
            assert!(
                eval.buffer_manager().get(source).is_none(),
                "the actual hook must kill its source"
            );
            assert_eq!(eval.buffer_manager().current_buffer_id(), Some(saved));
            if observe {
                let witness = demand.finish();
                assert!(
                    !matches!(witness, RedisplayFontificationWitness::NoDemand(_)),
                    "a killed source cannot publish positive evidence: {witness:?}"
                );
            }
            let outcome = match result {
                Ok(outcome) => format!("{outcome:?}"),
                Err(flow) => neovm_eval::emacs_core::print::format_flow_with_eval(&mut eval, &flow)
                    .into_lisp_text(),
            };
            let calls = neovm_eval::emacs_core::print::print_value(
                &eval.eval_str("ttykey-demand-calls").unwrap(),
            )
            .into_lisp_text();
            assert_eq!(calls, "(1)", "the real killing hook must run exactly once");
            observations.push((outcome, calls));
        }
        assert_eq!(observations[0], observations[1], "{mode:?}");
    }
}

/// The accessible `[point-min, point-max]` a `fontification-functions` callback
/// sees for one long-line buffer, plus the callback count.
fn observed_long_line_fontification_range(
    line_len: usize,
    from_char0: i64,
    window_point: Option<i64>,
) -> (i64, i64, i64, i64, i64, bool) {
    let mut eval = crate::test_utils::new_context();
    eval.eval_str("(setq long-line-threshold 50000)")
        .expect("set the long-line threshold");
    let buffer = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buffer)
        .expect("buffer")
        .insert(&"a".repeat(line_len));
    eval.eval_str(
        r#"
(defvar p640-calls 0)
(defvar p640-seen-min nil)
(defvar p640-seen-max nil)
(setq p640-calls 0 p640-seen-min nil p640-seen-max nil)
;; The reported state: sql-mode + toggle-truncate-lines. GNU's narrowing
;; itself has no truncate-lines condition (src/xdisp.c:4702).
(setq truncate-lines t)
(setq fontification-functions
      (list (lambda (pos)
              (setq p640-calls (1+ p640-calls)
                    p640-seen-min (point-min)
                    p640-seen-max (point-max))
              (put-text-property pos (min (point-max) (+ pos 100000)) 'fontified t)
              nil)))
"#,
    )
    .expect("install the fontification probe");
    let point_before = eval
        .eval_str("(point)")
        .expect("point before fontification")
        .as_int()
        .expect("fixnum");
    match window_point {
        Some(window_point) => ensure_fontified_for_redisplay_for_window(
            &mut eval,
            buffer,
            from_char0,
            from_char0 + 1,
            window_point,
        )
        .expect("fontify"),
        None => ensure_fontified_for_redisplay(&mut eval, buffer, from_char0, from_char0 + 1)
            .expect("fontify"),
    };
    let calls = eval
        .eval_str("p640-calls")
        .expect("probe calls")
        .as_int()
        .expect("fixnum");
    let min = eval
        .eval_str("p640-seen-min")
        .expect("probe point-min")
        .as_int()
        .expect("fixnum");
    let max = eval
        .eval_str("p640-seen-max")
        .expect("probe point-max")
        .as_int()
        .expect("fixnum");
    let point_after = eval
        .eval_str("(point)")
        .expect("point after fontification")
        .as_int()
        .expect("fixnum");
    let clip_after = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .mode_line_clip_changed();
    (calls, min, max, point_before, point_after, clip_after)
}

/// GNU `handle_fontified_prop` (`src/xdisp.c:4702-4719`): in a buffer with a
/// long line, a fontification function runs on a labeled narrowing around its
/// position (`long-line-optimizations-region-size`, extended back to the line
/// start by `long-line-optimizations-bol-search-limit`). The range a callback
/// can see must therefore be bounded and must NOT grow with the long line.
#[test]
fn fontification_callback_range_is_bounded_and_flat_on_a_long_line() {
    crate::test_utils::init_test_tracing();
    // Same callback position, two line lengths above the threshold. GNU's
    // narrowed window is exactly the same for both.
    let (calls_short, min_short, max_short, point_short_before, point_short, clip_short) =
        observed_long_line_fontification_range(700_000, 400_000, None);
    let (calls_long, min_long, max_long, point_long_before, point_long, clip_long) =
        observed_long_line_fontification_range(1_400_000, 400_000, None);
    assert!(calls_short >= 1, "the probe was never entered");
    assert!(calls_long >= 1, "the probe was never entered");
    assert_eq!(
        (min_short, max_short),
        (min_long, max_long),
        "the fontification range grew with the long line: {min_short}..{max_short} vs {min_long}..{max_long}"
    );
    // GNU `get_large_narrowing_begv/zv` (src/xdisp.c:3793-3822) for a
    // callback at Lisp position 400001: 400001 - 250000 = 150001, walked back
    // by the 128-character BOL search limit to 149873, and
    // min(400001 + 250000, ZV) = 650001.
    assert_eq!(
        (min_short, max_short),
        (149_873, 650_001),
        "GNU's large-narrowing bounds for the callback position"
    );
    // The buffer-start boundary must stay inside the narrowed region: with a
    // 0-based conversion the range started at 2 and a callback at position 1
    // ran outside its own narrowing, which made every layout retry fontify
    // the first position again.
    let (calls_start, min_start, max_start, point_start_before, point_start, clip_start) =
        observed_long_line_fontification_range(700_000, 0, None);
    assert!(calls_start >= 1, "the probe was never entered");
    assert_eq!(
        (min_start, max_start),
        (1, 250_001),
        "the callback at point-min must be inside GNU's narrowed region"
    );
    assert_eq!(
        point_start, point_start_before,
        "the point-min callback moved point"
    );
    assert!(!clip_start, "the point-min callback left clip_changed");
    // The callback narrowed far from point must not move window point, and
    // the transient restriction must not leave the frame marked clipped.
    assert_eq!(
        point_short, point_short_before,
        "fontification narrowing moved point"
    );
    assert_eq!(
        point_long, point_long_before,
        "fontification narrowing moved point"
    );
    assert!(
        !clip_short && !clip_long,
        "transient narrowing left clip_changed"
    );
    assert!(
        max_short - min_short <= 500_000 + 128,
        "fontification range {} exceeds long-line-optimizations-region-size plus the BOL search limit",
        max_short - min_short
    );
}

/// GNU's fontification narrowing is centred on the redisplayed window's
/// point, not on the fontified position (`reseat`, src/xdisp.c:8008-8011;
/// `handle_fontified_prop`, src/xdisp.c:4702-4715). A fontified position
/// inside that cached region must see the window-point bounds; centring on
/// the position would shift them by the distance between the two.
#[test]
fn fontification_narrowing_is_centred_on_window_point() {
    crate::test_utils::init_test_tracing();
    // Point at Lisp 400000, fontifying from Lisp 390001. GNU's cache is
    // 400000 +/- 250000 = 150000..650000, walked back by the 128-character BOL
    // search limit to 149872 (the line has no newline). Centring on the
    // fontified position would give 139873..640001.
    let (calls, min, max, point_before, point_after, clip) =
        observed_long_line_fontification_range(1_200_000, 390_000, Some(400_000));
    assert!(calls >= 1, "the probe was never entered");
    assert_eq!(
        (min, max),
        (149_872, 650_000),
        "fontification-functions must see the window-point-centred region"
    );
    assert_eq!(point_after, point_before, "fontification moved point");
    assert!(!clip, "the transient narrowing left clip_changed");
}

/// GNU installs the labeled long-line restriction only when it changes the
/// restriction (`begv != BEG || zv != Z`, src/xdisp.c:4713 and
/// src/keyboard.c:1994). A long-line buffer smaller than
/// `long-line-optimizations-region-size` covers the whole buffer, so no
/// restriction is installed and no save/restore work happens.
#[test]
fn full_buffer_long_line_region_installs_no_narrowing() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    eval.eval_str("(setq long-line-threshold 50000)")
        .expect("set the long-line threshold");
    let buffer = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buffer)
        .expect("buffer")
        .insert(&"a".repeat(60_000));
    eval.refresh_long_line_optimizations(buffer);
    let bounds = eval
        .long_line_narrowing_bounds(1)
        .expect("a 60k line is above the threshold");
    assert!(
        bounds.covers_whole_buffer(),
        "a buffer smaller than the region is the whole-buffer no-op case: {bounds:?}"
    );
    assert!(
        eval.enter_long_line_narrowing(1, "full-buffer-noop")
            .is_none(),
        "GNU installs no restriction when it would cover the whole buffer"
    );

    // Control: once the buffer is larger than the region, the restriction
    // is installed and can be undone.
    eval.edit
        .buffers
        .get_mut(buffer)
        .expect("buffer")
        .insert(&"a".repeat(1_200_000));
    eval.refresh_long_line_optimizations(buffer);
    let bounds = eval
        .long_line_narrowing_bounds(1)
        .expect("a 1.26M line is above the threshold");
    assert!(!bounds.covers_whole_buffer(), "{bounds:?}");
    let narrowing = eval
        .enter_long_line_narrowing(1, "large-restriction")
        .expect("a bounded region installs the labeled restriction");
    eval.exit_long_line_narrowing(narrowing);
}
