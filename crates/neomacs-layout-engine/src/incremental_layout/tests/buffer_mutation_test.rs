use super::scroll_classifier_tests::synthetic_matrix;
use super::*;
use neovm_core::buffer::{BufferId, EmacsByteRange, LispCharPos1};
use neovm_core::emacs_core::Context;
use neovm_core::emacs_core::value::Value;

fn retained_snapped_to(buffer: &Buffer) -> RetainedWindowMatrix {
    let mut matrix = synthetic_matrix(0, 4);
    matrix.key.buffer_id = buffer.id().0;
    matrix.key.chars_modified_tick = buffer.chars_modified_tick();
    matrix.key.props_modified_tick = buffer.props_modified_tick();
    matrix.text_props_mutation_tick = Some(buffer.text_props_mutation_tick());
    matrix.unchanged_modified_tick = Some(buffer.unchanged_modified_tick());
    matrix
}

fn setup_buffer(text: &str) -> (Context, BufferId) {
    let mut ctx = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buf_id = ctx.buffer_manager_mut().create_buffer("*mutation-witness*");
    ctx.buffer_manager_mut().set_current(buf_id);
    {
        let buf = ctx.buffer_manager_mut().get_mut(buf_id).expect("buffer");
        buf.insert(text);
        buf.reset_unchanged_region();
    }
    (ctx, buf_id)
}

#[test]
fn classify_reports_unchanged_when_all_ticks_match() {
    let (ctx, buf_id) = setup_buffer("abcdef\nghijkl\n");
    let buf = ctx.buffer_manager().get(buf_id).expect("buffer");
    let retained = retained_snapped_to(buf);

    assert!(retained.buffer_ticks_unchanged(buf));
    assert!(retained.prove_damage_baseline(buf).is_some());
    assert_eq!(
        retained.classify_buffer_mutation(buf),
        Some(RetainedBufferMutationRelation::Unchanged)
    );
}

#[test]
fn classify_rejects_mismatched_buffer_id_even_with_matching_ticks() {
    let (mut ctx, buf_a) = setup_buffer("same\n");
    let buf_b = ctx.buffer_manager_mut().create_buffer("*other-buffer*");
    {
        let buf = ctx.buffer_manager_mut().get_mut(buf_b).expect("buffer b");
        buf.insert("same\n");
        buf.reset_unchanged_region();
    }
    let retained_a = {
        let buf = ctx.buffer_manager().get(buf_a).expect("buffer a");
        retained_snapped_to(buf)
    };
    let buf = ctx.buffer_manager().get(buf_b).expect("buffer b");
    assert!(!retained_a.buffer_ticks_unchanged(buf));
    assert!(retained_a.prove_damage_baseline(buf).is_none());
    assert!(retained_a.classify_buffer_mutation(buf).is_none());
}

#[test]
fn classify_fails_closed_when_retained_baseline_ticks_are_missing() {
    let (mut ctx, buf_id) = setup_buffer("abcdef\nghijkl\n");
    let base = {
        let buf = ctx.buffer_manager().get(buf_id).expect("buffer");
        retained_snapped_to(buf)
    };

    // Missing `text_props_mutation_tick` fails closed even when buffer is unchanged.
    let mut missing_props_tick = base.clone();
    missing_props_tick.text_props_mutation_tick = None;
    {
        let buf = ctx.buffer_manager().get(buf_id).expect("buffer");
        assert!(!missing_props_tick.buffer_ticks_unchanged(buf));
        assert!(missing_props_tick.prove_damage_baseline(buf).is_none());
        assert!(missing_props_tick.classify_buffer_mutation(buf).is_none());
    }

    // Missing `unchanged_modified_tick` still allows `Unchanged` when all three
    // live ticks match, but fails closed as soon as the buffer mutates.
    let mut missing_unchanged_tick = base;
    missing_unchanged_tick.unchanged_modified_tick = None;
    {
        let buf = ctx.buffer_manager().get(buf_id).expect("buffer");
        assert_eq!(
            missing_unchanged_tick.classify_buffer_mutation(buf),
            Some(RetainedBufferMutationRelation::Unchanged)
        );
        assert!(missing_unchanged_tick.prove_damage_baseline(buf).is_none());
    }
    ctx.eval_str("(save-excursion (goto-char (point-max)) (insert \"z\"))")
        .expect("append");
    let buf = ctx.buffer_manager().get(buf_id).expect("buffer");
    assert!(
        missing_unchanged_tick
            .classify_buffer_mutation(buf)
            .is_none()
    );
}

#[test]
fn classify_folds_gnu_beg_unchanged_one_char_before_property_start() {
    // Regression test for the bug where `validate_published_snapshot_base_with_policy`
    // read only `effective_dirty_char_start()` and missed `gnu_beg_unchanged()`'s
    // GNU `textprop.c:87` `prop_beg_unchanged - 1` rule.
    let (mut ctx, buf_id) = setup_buffer("line-one\nline-two\n");
    let retained = {
        let buf = ctx.buffer_manager().get(buf_id).expect("buffer");
        retained_snapped_to(buf)
    };

    // Put a face property starting at 1-based char 10 (0-based char 9, the 'l'
    // of "line-two"). `effective_dirty_char_start()` is 9, while
    // `gnu_beg_unchanged()` is `9 - 1 = 8` (1-based pos 9, the preceding '\n').
    ctx.eval_str("(put-text-property 10 14 'face 'bold)")
        .expect("put-text-property");

    let buf = ctx.buffer_manager().get(buf_id).expect("buffer");
    assert_eq!(buf.effective_dirty_char_start(), Some(9));
    assert_eq!(buf.gnu_beg_unchanged(), Some(8));

    assert_eq!(
        retained.classify_buffer_mutation(buf),
        Some(RetainedBufferMutationRelation::TrackedDirty {
            dirty_start: LispCharPos1::new(9),
        }),
        "unified witness must fold gnu_beg_unchanged() (0-based 8 -> 1-based 9)"
    );
}

#[test]
fn classify_clamps_property_start_at_bob_without_underflow() {
    let (mut ctx, buf_id) = setup_buffer("abcdef\n");
    let retained = {
        let buf = ctx.buffer_manager().get(buf_id).expect("buffer");
        retained_snapped_to(buf)
    };

    ctx.eval_str("(put-text-property 1 3 'face 'bold)")
        .expect("put-text-property at BOB");

    let buf = ctx.buffer_manager().get(buf_id).expect("buffer");
    assert_eq!(
        retained.classify_buffer_mutation(buf),
        Some(RetainedBufferMutationRelation::TrackedDirty {
            dirty_start: LispCharPos1::new(1),
        })
    );
}

#[test]
fn classify_catches_direct_interval_tree_writes_and_fails_closed_on_baseline_reset() {
    let (mut ctx, buf_id) = setup_buffer("0123456789abcdef\n");
    let retained = {
        let buf = ctx.buffer_manager().get(buf_id).expect("buffer");
        retained_snapped_to(buf)
    };

    // Direct interval-tree mutation advances `text_props_mutation_tick` and
    // records `text_props_dirty_start`, without bumping `props_modified_tick`.
    {
        let buf = ctx.buffer_manager_mut().get_mut(buf_id).expect("buffer");
        let start = buf.lisp_pos_to_emacs_byte_pos(LispCharPos1::new(7));
        let end = buf.lisp_pos_to_emacs_byte_pos(LispCharPos1::new(10));
        buf.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(start, end),
            Value::symbol("display"),
            Value::string("X"),
        );
    }

    let buf = ctx.buffer_manager().get(buf_id).expect("buffer");
    assert!(!retained.buffer_ticks_unchanged(buf));
    assert_eq!(
        retained.classify_buffer_mutation(buf),
        Some(RetainedBufferMutationRelation::TrackedDirty {
            dirty_start: LispCharPos1::new(7),
        })
    );
    let proof = retained
        .prove_damage_baseline(buf)
        .expect("baseline holds after direct interval write");
    assert_eq!(
        proof.combined_dirty_char_start_0(12, None),
        6,
        "combined bound must be tightened by direct interval-tree write at 0-based char 6"
    );

    // Another frame resetting the buffer's damage accumulator advances
    // `unchanged_text_props_mutation_tick` (even without moving
    // `unchanged_modified_tick`). Both `prove_damage_baseline` and
    // `classify_buffer_mutation` must fail closed even after a later edit.
    {
        let buf = ctx.buffer_manager_mut().get_mut(buf_id).expect("buffer");
        buf.reset_unchanged_region();
    }
    ctx.eval_str("(save-excursion (goto-char (point-max)) (insert \"tail\"))")
        .expect("append");

    let buf = ctx.buffer_manager().get(buf_id).expect("buffer");
    assert!(retained.prove_damage_baseline(buf).is_none());
    assert!(retained.classify_buffer_mutation(buf).is_none());
}

#[test]
fn prove_damage_baseline_fails_closed_when_unchanged_modified_tick_drifts() {
    let (mut ctx, buf_id) = setup_buffer("hello\nworld\n");
    let retained = {
        let buf = ctx.buffer_manager().get(buf_id).expect("buffer");
        retained_snapped_to(buf)
    };

    ctx.eval_str("(save-excursion (goto-char 1) (insert \"!\"))")
        .expect("edit");
    {
        let buf = ctx.buffer_manager_mut().get_mut(buf_id).expect("buffer");
        buf.reset_unchanged_region();
    }
    ctx.eval_str("(save-excursion (goto-char (point-max)) (insert \"?\"))")
        .expect("append");

    let buf = ctx.buffer_manager().get(buf_id).expect("buffer");
    assert!(retained.prove_damage_baseline(buf).is_none());
    assert!(retained.classify_buffer_mutation(buf).is_none());
}

#[test]
fn combined_dirty_char_start_folds_pre_fontify_live_and_gnu_beg_unchanged() {
    let (mut ctx, buf_id) = setup_buffer("0123456789abcdefghij\n");
    let retained = {
        let buf = ctx.buffer_manager().get(buf_id).expect("buffer");
        retained_snapped_to(buf)
    };

    // Put a tracked property at 1-based pos 11 (0-based 10 -> gnu_beg_unchanged 9).
    ctx.eval_str("(put-text-property 11 15 'face 'bold)")
        .expect("put-text-property");

    let buf = ctx.buffer_manager().get(buf_id).expect("buffer");
    let proof = retained.prove_damage_baseline(buf).expect("baseline holds");

    // Live `gnu_beg_unchanged` (9) tightens a larger pre-fontify span (15).
    assert_eq!(proof.combined_dirty_char_start_0(15, None), 9);
    // An earlier `pre_fontify_gnu_beg_unchanged` (4) tightens further.
    assert_eq!(proof.combined_dirty_char_start_0(15, Some(4)), 4);
    // An even earlier `pre_fontify_dirty_start` (2) wins.
    assert_eq!(proof.combined_dirty_char_start_0(2, Some(4)), 2);
}
