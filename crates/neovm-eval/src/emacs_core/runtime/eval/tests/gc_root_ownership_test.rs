use super::*;

fn scratch_roots(ctx: &Context) -> Vec<Value> {
    let mut roots = Vec::new();
    collect_thread_local_gc_roots(
        &mut roots,
        ctx.tagged_heap.tagged_heap_identity(),
        ctx.tagged_heap.gc_collections(),
        neovm_value::tagged::gc::CacheRootScan::snapshot(
            ctx.tagged_heap.mark_in_progress() || ctx.tagged_heap.sweep_in_progress(),
        ),
        &mut Vec::new(),
    );
    roots
        .into_iter()
        .filter_map(|(value, origin)| (origin == "scratch-thread-local").then_some(value))
        .collect()
}

#[test]
fn gc_scratch_roots_exclude_a_dropped_heap() {
    let saved = save_scratch_gc_roots();
    let old = {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        let value = ctx.eval_str("(make-hash-table)").unwrap();
        push_scratch_gc_root(value);
        assert!(scratch_roots(&ctx).contains(&value));
        value
    };
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    // Compare only tagged words. The old Box was freed when its Context died.
    assert!(
        !scratch_roots(&ctx).contains(&old),
        "scratch roots outlived their heap"
    );
    ctx.gc_collect_exact();
    restore_scratch_gc_roots(saved);
}

#[test]
fn gc_scratch_root_slots_preserve_each_live_heaps_roots() {
    let saved = save_scratch_gc_roots();
    let mut first = Context::new(crate::test_utils::unit_runtime());
    let a = first.eval_str("(vector 'first)").unwrap();
    let slot = push_scratch_gc_root_slot(a);
    push_scratch_gc_roots(&[a]);
    let parked_first = first.park_for_test();
    let mut second = Context::new(crate::test_utils::unit_runtime());
    let b = second.eval_str("(vector 'second)").unwrap();
    push_scratch_gc_roots(&[b]);
    assert_eq!(scratch_roots(&second), vec![b]);
    let parked_second = second.park_for_test();
    let mut first = parked_first.resume_for_test().expect("resume first");
    let replacement = first.eval_str("(vector 'replacement)").unwrap();
    set_scratch_gc_root(slot, replacement);
    assert_eq!(scratch_roots(&first), vec![replacement, a]);
    first.gc_collect_exact();
    let _parked_first = first.park_for_test();
    let mut second = parked_second.resume_for_test().expect("resume second");
    second.gc_collect_exact();
    assert_eq!(a.as_vector_data().unwrap().at(0), Value::symbol("first"));
    assert_eq!(b.as_vector_data().unwrap().at(0), Value::symbol("second"));
    assert_eq!(
        replacement.as_vector_data().unwrap().at(0),
        Value::symbol("replacement")
    );
    restore_scratch_gc_roots(saved);
}

#[test]
fn gc_scratch_roots_without_an_active_heap_share_only_immediates() {
    let saved = save_scratch_gc_roots();
    let old = {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        ctx.eval_str("(make-hash-table)").unwrap()
    };
    assert!(neovm_value::tagged::gc::current_tagged_heap_identity().is_none());
    push_scratch_gc_roots(&[Value::fixnum(7), old]);
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let roots = scratch_roots(&ctx);
    assert!(roots.len() == 1 && roots[0] == Value::fixnum(7));
    ctx.gc_collect_exact();
    restore_scratch_gc_roots(saved);
}

fn propertized_echo_message(ctx: &mut Context) -> Vec<Value> {
    let value = ctx
        .eval_str("(propertize \"echo text\" 'face '(echo-face))")
        .unwrap();
    ctx.set_current_message(Some(value.as_lisp_string().unwrap().clone()));
    let mut plists = Vec::new();
    ctx.current_message
        .as_ref()
        .unwrap()
        .intervals()
        .for_each_root(|plist| plists.push(plist));
    assert!(!plists.is_empty());
    plists
}

#[test]
fn gc_preserves_echo_message_interval_plists_without_the_source_string() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let plists = propertized_echo_message(&mut ctx);
    for _ in 0..3 {
        ctx.gc_collect_exact();
        for &plist in &plists {
            assert!(
                ctx.tagged_heap.owns_heap_value_for_test(plist),
                "current-message retained a reclaimed interval plist"
            );
        }
    }
    let value = ctx.current_message_value().unwrap();
    let face = value
        .as_lisp_string()
        .unwrap()
        .intervals()
        .get_property_at_char_pos(neovm_edit::buffer::CharPos0::ZERO, Value::symbol("face"))
        .unwrap();
    assert_eq!(crate::emacs_core::print::print_value(&face), "(echo-face)");
}

#[test]
fn gc_preserves_redisplay_message_snapshot_interval_plists() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let plists = propertized_echo_message(&mut ctx);
    let signature = ctx.redisplay_signature();
    ctx.set_current_message(None);
    *ctx.last_redisplay_signature = Some(signature);
    for _ in 0..3 {
        ctx.gc_collect_exact();
        for &plist in &plists {
            assert!(
                ctx.tagged_heap.owns_heap_value_for_test(plist),
                "redisplay snapshot retained a reclaimed interval plist"
            );
        }
    }
}

#[test]
fn gc_preserves_retained_load_name_interval_plists() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let value = ctx
        .eval_str("(propertize \"retained-load.el\" 'face '(load-face))")
        .unwrap();
    ctx.loads_in_progress
        .push(value.as_lisp_string().unwrap().clone());
    let mut plists = Vec::new();
    ctx.loads_in_progress
        .iter()
        .next()
        .expect("the load just pushed")
        .intervals()
        .for_each_root(|plist| plists.push(plist));
    assert!(!plists.is_empty());
    for _ in 0..3 {
        ctx.gc_collect_exact();
        for &plist in &plists {
            assert!(
                ctx.tagged_heap.owns_heap_value_for_test(plist),
                "load bookkeeping retained a reclaimed interval plist"
            );
        }
    }
}

/// `apply_lambda`'s specpdl root is load-bearing on the symbol-cell call
/// path: the callee can clear its own function cell (and the `fset`
/// `function-history` record) while that cell is the only strong reference
/// to the running closure. No lexical binding may hold it, so the installer
/// puts an unbound inner lambda straight into the cell.
///
/// The weak table entry must survive the collection the callee forces. The
/// committed test stops there: this collector never
/// drops a weak key that has already survived one collection, so a post-call
/// collection assertion would test that separate divergence, not this root.
#[test]
fn apply_lambda_keeps_a_callable_alive_after_its_cell_is_cleared() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.eval_str(
        r#"
(progn
  (setq jitcall26-tbl (make-hash-table :weakness 'key))
  (setq jitcall26-seen nil)
  (fset 'jitcall26-probe
        (lambda ()
          (setq jitcall26-seen (hash-table-count jitcall26-tbl))))
  (fset 'jitcall26-install
        (lambda ()
          (puthash (symbol-function 'jitcall26-install) t jitcall26-tbl)
          (fset 'jitcall26-install
                (lambda ()
                  (fset 'jitcall26-install nil)
                  (put 'jitcall26-install 'function-history nil)
                  (garbage-collect)
                  (funcall 'jitcall26-probe)
                  42))
          (funcall 'jitcall26-install)
          nil))
  nil)
"#,
    )
    .unwrap();
    ctx.eval_str("(funcall 'jitcall26-install)").unwrap();
    let seen = ctx.eval_str("jitcall26-seen").unwrap();
    assert_eq!(
        seen,
        Value::fixnum(1),
        "the running outer closure was collected while its only strong \
         reference was the function cell the callee cleared"
    );
}
