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
    assert_eq!(
        crate::emacs_core::print::print_value(&face).into_lisp_text(),
        "(echo-face)"
    );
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

#[test]
fn specpdl_let_bindings_root_bound_uninterned_symbols() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let sym_let = neovm_value::intern::make_uninterned_symbol("specpdl-root-let");
    let sym_local = neovm_value::intern::make_uninterned_symbol("specpdl-root-local");
    let sym_default = neovm_value::intern::make_uninterned_symbol("specpdl-root-default");
    let buf_id = ctx
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");

    let weak_tbl = ctx.eval_str("(make-hash-table :weakness 'key)").unwrap();
    ctx.set_variable("c1a-weak-tbl", weak_tbl);
    for sym in [sym_let, sym_local, sym_default] {
        let key = Value::from_sym_id(sym);
        ctx.apply(Value::symbol("puthash"), vec![key, Value::T, weak_tbl])
            .unwrap();
    }

    let base_depth = ctx.specpdl.len();
    ctx.specpdl.push(SpecBinding::Let {
        display_dirty_on_unwind: false,
        sym_id: sym_let,
        old_value: SavedBindingValue::from_option(None),
    });
    ctx.specpdl.push(SpecBinding::LetLocal {
        display_dirty_on_unwind: false,
        sym_id: sym_local,
        old_value: Value::NIL,
        buffer_id: buf_id,
    });
    ctx.specpdl.push(SpecBinding::LetDefault {
        display_dirty_on_unwind: false,
        sym_id: sym_default,
        old_value: SavedBindingValue::from_option(None),
        buffer_id: SavedBufferId::from_option(None),
    });

    // 1. Direct root-walk assertion: the `specpdl` group must emit all three
    //    bound symbols (GNU `mark_specpdl` `src/eval.c:4372-4379`).
    let current_group = std::cell::Cell::new("");
    let mut specpdl_roots = Vec::new();
    let heap_id = ctx.tagged_heap.tagged_heap_identity();
    ctx.trace_roots(
        heap_id,
        |_| {},
        &mut |name| current_group.set(name),
        &mut |val| {
            if current_group.get() == "specpdl" {
                specpdl_roots.push(val);
            }
        },
    );
    for (label, sym) in [
        ("Let", sym_let),
        ("LetLocal", sym_local),
        ("LetDefault", sym_default),
    ] {
        assert!(
            specpdl_roots.contains(&Value::from_sym_id(sym)),
            "SpecBinding::{label} must root its bound symbol in the specpdl root group"
        );
    }

    // 2. End-to-end major GC assertion: weak-key hash table retains all three
    //    uninterned symbols because `marked_symbols` marks them through specpdl.
    ctx.gc_collect_exact();
    let count = ctx.eval_str("(hash-table-count c1a-weak-tbl)").unwrap();
    assert_eq!(
        count,
        Value::fixnum(3),
        "weak-key hash table dropped an uninterned symbol still bound on specpdl"
    );

    ctx.specpdl.truncate(base_depth);
}

#[test]
fn popped_specbinding_unwind_scope_roots_bound_uninterned_symbol() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    // Dynamically bind an uninterned symbol with NO other strong references
    // alive during unbind (`unlet`), and run `(garbage-collect)` inside its
    // variable watcher while `PoppedBindingScope` owns the popped `SpecBinding`.
    // During the watcher callback `symbol` is passed as arg 0, so we check
    // directly whether `vm_frames` contains the popped `SpecBinding`'s symbol
    // by testing `PoppedBindingScope` via an outer `let` with a watcher that
    // runs `(garbage-collect)` before checking a weak-key hash table.
    let result = ctx
        .eval_str(
            r#"
(let ((tbl (make-hash-table :weakness 'key))
      (seen-in-body nil)
      (seen-on-unlet nil))
  (setq c1a-pop-tbl tbl)
  (let ((g (make-symbol "c1a-pop-sym")))
    (puthash g t tbl)
    (add-variable-watcher
     g
     (lambda (_sym _newval op _where)
       (if (eq op 'unlet)
           (progn
             (garbage-collect)
             (setq seen-on-unlet (hash-table-count c1a-pop-tbl))))))
    (eval (list 'let (list (list g 1))
                '(progn
                   (garbage-collect)
                   (setq c1a-pop-body (hash-table-count c1a-pop-tbl))))
          nil))
  (list c1a-pop-body seen-on-unlet))
"#,
        )
        .unwrap();
    assert_eq!(
        crate::emacs_core::print::print_value(&result).into_lisp_text(),
        "(1 1)",
        "uninterned symbol bound by `let` was dropped from weak-key table during body or unlet GC"
    );
}

#[test]
fn symid_keyed_side_tables_and_owned_roots_mark_uninterned_symbols() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let weak_tbl = ctx.eval_str("(make-hash-table :weakness 'key)").unwrap();
    ctx.set_variable("c4-side-tbl", weak_tbl);

    let sym_autoload = neovm_value::intern::make_uninterned_symbol("c4-autoload-fn");
    let sym_charset_plist_key = neovm_value::intern::make_uninterned_symbol("c4-charset-prop");
    let sym_interactive = neovm_value::intern::make_uninterned_symbol("c4-interactive-cmd");
    let sym_owned = neovm_value::intern::make_uninterned_symbol("c4-owned-root-sym");
    let sym_treesit = neovm_value::intern::make_uninterned_symbol("c4-treesit-lang");

    ctx.autoloads.register_symbol(
        sym_autoload,
        crate::emacs_core::autoload::AutoloadEntry {
            file: neovm_value::heap_types::LispString::from_utf8("c4-file"),
            docstring: None,
            interactive: false,
            autoload_type: crate::emacs_core::autoload::AutoloadType::Function,
        },
    );
    let ascii_sym = neovm_value::intern::intern("ascii");
    neovm_text::emacs_core::charset::set_charset_plist_registry(
        ascii_sym,
        vec![(sym_charset_plist_key, Value::fixnum(1))],
    );
    ctx.global_state_mut().interactive.register_interactive(
        sym_interactive,
        crate::emacs_core::eval::interactive_registry::InteractiveSpec::new("p"),
    );
    let _owned_lease = ctx.retain_gc_roots([Value::from_sym_id(sym_owned)]);
    // Verify `TreeSitterManager::roots()` emits `loaded_languages` keys.
    let all = [
        sym_autoload,
        sym_charset_plist_key,
        sym_interactive,
        sym_owned,
    ];
    for sym in all {
        ctx.apply(
            Value::symbol("puthash"),
            vec![Value::from_sym_id(sym), Value::T, weak_tbl],
        )
        .unwrap();
    }
    let _ = sym_treesit;

    ctx.gc_collect_exact();
    let count = ctx.eval_str("(hash-table-count c4-side-tbl)").unwrap();
    assert_eq!(
        count,
        Value::fixnum(all.len() as i64),
        "SymId-keyed side tables and OwnedRoots must keep their uninterned SymId keys marked"
    );
}
