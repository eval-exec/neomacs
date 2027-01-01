//! `kill-buffer` retires the evaluator's per-buffer redisplay revisions.
//!
//! `body_redisplay_by_buffer` is Neomacs' side table for GNU's per-buffer
//! `clip_changed` and `prevent_redisplay_optimizations_p`.  GNU keeps those
//! flags on the buffer, so they die with it; the side table must drop the
//! same ids or a later buffer that reuses a `BufferId` inherits the dead
//! buffer's revisions and refuses matrix reuse.

use super::*;

#[test]
fn kill_buffer_prunes_redisplay_revisions_of_the_retired_buffer_only() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    // Keep the kill path out of window.el: the bare unit runtime has no
    // `replace-buffer-in-windows`, and this row is about the revision table.
    eval.set_variable("kill-buffer-quit-windows", Value::T);
    let doomed = eval.edit.buffers.create_buffer("*redisplay-doomed*");
    let survivor = eval.edit.buffers.create_buffer("*redisplay-survivor*");
    // kill-buffer asserts that a retirement leaves some current buffer when
    // the target was not current; select the survivor before the kill.
    assert!(eval.edit.buffers.switch_current_unrecorded(survivor));
    for buffer in [doomed, survivor] {
        eval.mark_buffer_body_redisplay(buffer);
        eval.gnu_mark_buffer_prevent_redisplay_optimizations(buffer);
        assert!(
            eval.tracks_buffer_redisplay_revisions(buffer),
            "the probe must record both revisions"
        );
    }

    let result =
        builtin_kill_buffer(&mut eval, &[Value::make_buffer(doomed)]).expect("kill-buffer");
    assert_eq!(result, Value::T);
    assert!(eval.edit.buffers.get(doomed).is_none());
    assert!(
        !eval.tracks_buffer_redisplay_revisions(doomed),
        "a killed buffer's redisplay revisions must be pruned"
    );
    assert_eq!(
        eval.prevent_redisplay_optimizations_revision(doomed),
        Default::default()
    );
    assert!(
        eval.tracks_buffer_redisplay_revisions(survivor),
        "an unrelated live buffer keeps its revisions"
    );
}

/// A kill that retires the current buffer leaves no current buffer, so the
/// switch to the fallback has no previous buffer to compare. The host
/// mirrors must not keep the dead buffer's local binding (GNU selects away
/// from each buffer before killing it, buffer.c:2046-2051, so its swap
/// always runs). Here the current buffer is an indirect buffer whose local
/// depth limit is 300, and killing its base retires it in bulk. Option S r3
/// (lead #22079 item 1): RED before, when the switch with no previous buffer
/// checked only the fallback, and the limit stayed 300.
#[test]
fn killing_the_current_indirect_buffer_leaves_no_stale_mirror() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let default = eval.max_depth_for_test();
    let out = eval.eval_str(
        "(let* ((b (get-buffer-create \" kb-base\"))
                (i (make-indirect-buffer b \" kb-ind\")))
           (set-buffer i)
           (make-local-variable 'max-lisp-eval-depth)
           (setq max-lisp-eval-depth 300)
           (kill-buffer b))",
    );
    assert!(out.is_ok(), "{out:?}");
    let gone = |eval: &mut crate::emacs_core::eval::Context, name: &str| {
        eval.eval_str(&format!("(get-buffer \"{name}\")"))
            .is_ok_and(|value| value.is_nil())
    };
    assert!(
        gone(&mut eval, " kb-ind"),
        "the current indirect buffer died"
    );
    assert!(gone(&mut eval, " kb-base"), "its base died");
    assert_ne!(
        eval.edit.buffers.current_buffer_id(),
        None,
        "a fallback buffer is current"
    );
    assert_eq!(
        eval.max_depth_for_test(),
        default,
        "the mirror left the killed indirect buffer's local limit"
    );
}

#[test]
fn kill_buffer_detaches_and_gc_reclaims_treesit_parsers_end_to_end() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    eval.set_variable("kill-buffer-quit-windows", Value::T);
    let json_sym = neovm_value::intern::intern("json");
    eval.treesit_mut_for_test().cache_loaded_language(
        json_sym,
        neovm_text::emacs_core::treesit::LoadedLanguage::from_loaded_parts(
            tree_sitter_json::LANGUAGE.into(),
            None,
            None,
        ),
    );
    let doomed = eval.edit.buffers.create_buffer("*ts-kill-e2e-doomed*");
    let survivor = eval.edit.buffers.create_buffer("*ts-kill-e2e-survivor*");
    assert!(eval.edit.buffers.switch_current_unrecorded(survivor));
    eval.edit
        .buffers
        .get_mut(doomed)
        .expect("doomed buffer")
        .insert("[1, 2, 3]");

    let parser = neovm_eval::emacs_core::builtins::treesit::builtin_treesit_parser_create(
        &mut eval,
        &[Value::symbol("json"), Value::make_buffer(doomed), Value::T],
    )
    .expect("create parser on doomed buffer");
    let parser_id = neovm_text::emacs_core::treesit::parser_id(parser).expect("parser id");
    let _root = neovm_eval::emacs_core::builtins::treesit::builtin_treesit_parser_root_node(
        &mut eval,
        &[parser],
    )
    .expect("parse doomed buffer");
    assert_eq!(eval.treesit_for_test().live_parser_count(), 1);

    let killed =
        builtin_kill_buffer(&mut eval, &[Value::make_buffer(doomed)]).expect("builtin_kill_buffer");
    assert_eq!(killed, Value::T);
    assert_eq!(
        eval.treesit_for_test().live_parser_count(),
        0,
        "builtin_kill_buffer must detach killed buffer's parsers from the live index"
    );

    eval.gc_collect_exact();
    assert!(
        eval.treesit_for_test().parser(parser_id).is_none(),
        "GC after builtin_kill_buffer must reclaim the unreachable parser"
    );
}
