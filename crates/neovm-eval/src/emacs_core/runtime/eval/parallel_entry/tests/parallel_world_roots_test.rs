//! Regression and drift-guard tests proving that stopped parallel-era GC
//! (`Baton::collect_parallel_world_roots`) traces every shared registry in
//! `GreenBootstrap::registries` (ccl, charset, terminal, font, hash_table_test,
//! file_notify, dynamic_module) and every `GlobalState` dispatch table
//! (`native_menu_bar_dispatch`, `native_tool_bar_dispatch`).

use crate::emacs_core::builtins::file_notify::{
    collect_file_notify_registry_gc_roots, register_watch_for_test, unregister_watch_for_test,
};
use crate::emacs_core::eval::data::dynamic_module_registry::{GlobalRefEntry, emacs_value_tag};
use crate::emacs_core::eval::keyboard::{NativeMenuBarEventKey, NativeToolBarItemSignature};
use crate::emacs_core::eval::{Context, ThreadingMode};
use crate::emacs_core::print::print_value;
use crate::emacs_core::threads::with_parallel_admission_enabled_for_test;
use neovm_value::display_vocab::LFaceAttr;
use neovm_value::intern::{intern, make_uninterned_symbol};
use neovm_value::value::Value;
use std::collections::BTreeMap;

fn green_parallel_roots_context() -> Context {
    crate::test_utils::init_test_tracing();
    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.start_green_threads()
        .expect("start Green threads on Main");
    ctx
}

fn eval_printed(ctx: &mut Context, code: &str) -> String {
    let val = ctx
        .eval_str(code)
        .unwrap_or_else(|err| panic!("eval failed for `{code}`: {err:?}"));
    print_value(&val)
}

/// Focused UAF regression row:
/// Main registers custom `define-hash-table-test` lambdas (which live ONLY in
/// `hash_table_test_registry`), opens a live parallel era with a parallel owner,
/// forces parallel-era GC + cons churn to sweep/clobber any unmarked conses,
/// and then uses `make-hash-table :test` + `puthash` + `gethash` from a
/// parallel owner.
#[test]
fn parallel_era_gc_roots_define_hash_table_test_lambda() {
    with_parallel_admission_enabled_for_test(|| {
        let mut ctx = green_parallel_roots_context();
        let out = eval_printed(
            &mut ctx,
            r#"(progn
                 (define-hash-table-test 'pw-custom-eq
                   (lambda (a b) (equal a b))
                   (lambda (x) (sxhash-equal x)))
                 ;; Open the live parallel era via a parallel owner.
                 (let ((warm (neomacs-make-parallel-thread (lambda () (+ 1 2)) "pw-warm")))
                   (thread-join warm))
                 ;; Force multiple parallel-era stopped GCs interleaved with cons
                 ;; allocation so any unmarked lambda cons cells are swept and
                 ;; overwritten immediately.
                 (let ((round 0))
                   (while (< round 3)
                     (let ((i 0))
                       (while (< i 4000)
                         (cons (+ i 1000) (+ i 2000))
                         (setq i (1+ i))))
                     (garbage-collect)
                     (setq round (1+ round))))
                 ;; Now use the custom hash-table test from a parallel owner.
                 (let* ((th (neomacs-make-parallel-thread
                              (lambda ()
                                (let ((ht (make-hash-table :test 'pw-custom-eq)))
                                  (puthash (list 'k 1) (list 77 'ok) ht)
                                  (gethash (list 'k 1) ht)))
                              "pw-hashtab"))
                        (val (thread-join th)))
                   (list (neomacs-thread-parallel-p th) val)))"#,
        );
        assert!(
            ctx.green_control().era_is_open(),
            "live parallel era must be open"
        );
        assert_eq!(out, "(t (77 ok))");
        ctx.green_teardown();
    });
}

/// Drift-guard test: register an otherwise-unreferenced heap value in EVERY
/// ONE of the 7 shared registries (`ccl`, `charset`, `terminal`, `font`,
/// `hash_table_test`, `file_notify`, `dynamic_module`) plus BOTH `GlobalState`
/// native dispatch tables (`native_menu_bar_dispatch`,
/// `native_tool_bar_dispatch`), open the live parallel era, force multiple
/// stopped parallel-era GCs with heavy heap churn, and assert every value
/// survives intact.
#[test]
fn parallel_era_gc_roots_all_seven_shared_registries_and_global_dispatch_tables() {
    with_parallel_admission_enabled_for_test(|| {
        let mut ctx = green_parallel_roots_context();

        // 1. ccl_registry: register a freshly allocated CCL program vector.
        let _ = eval_printed(
            &mut ctx,
            r#"(register-ccl-program 'pw-ccl-probe (vector 1 2 3 4))"#,
        );
        let ccl_before = {
            let mut roots = Vec::new();
            neovm_text::emacs_core::ccl::collect_ccl_registry_gc_roots(
                &ctx.ccl_registry,
                &mut roots,
            );
            assert!(
                !roots.is_empty(),
                "ccl_registry must hold registered vector"
            );
            roots
        };

        // 2. charset_registry: attach a freshly allocated cons property via C builtin.
        let _ = eval_printed(
            &mut ctx,
            r#"(set-charset-plist 'ascii (list 'pw-charset-probe (cons 'charset-ok 202)))"#,
        );

        // 3. terminal_registry: attach a freshly allocated cons terminal param.
        // (`eval_str` is used instead of `eval_printed` while the synthetic
        // terminal entry is present because `unit_runtime()`'s absent-layer
        // display hook refuses `print_special_handle` on a non-empty terminal
        // registry; we verify the surviving cons directly and remove the
        // synthetic entry before printing.)
        let term_key = Value::symbol("pw-term-probe");
        let term_val = Value::cons(Value::symbol("term-ok"), Value::fixnum(303));
        ctx.terminal_registry
            .borrow_mut()
            .ensure_terminal(0)
            .params
            .push((term_key, term_val));

        // 4. font_registry: attach a freshly allocated cons face override.
        let font_val = Value::cons(Value::symbol("font-ok"), Value::fixnum(404));
        let font_face_sym = intern("pw-font-probe-face");
        ctx.font_registry
            .borrow_mut()
            .selected_overrides
            .entry(font_face_sym)
            .or_default()
            .insert(LFaceAttr::Foreground, font_val);

        // 5. hash_table_test_registry: register custom test lambdas.
        ctx.eval_str(
            r#"(define-hash-table-test 'pw-all7-eq
                 (lambda (a b) (equal a b))
                 (lambda (x) (sxhash-equal x)))"#,
        )
        .expect("define-hash-table-test");

        // 6. file_notify_registry: register a watch with freshly allocated cons + string.
        let fn_cb = Value::cons(Value::symbol("fn-cb-ok"), Value::fixnum(606));
        let fn_name = Value::string("pw-file-notify-probe-path");
        register_watch_for_test(&ctx.file_notify_registry, 999_001, 1, fn_cb, fn_name);

        // 7. dynamic_module_registry: register a global-ref entry holding a fresh cons.
        let dynmod_val = Value::cons(Value::symbol("dynmod-ok"), Value::fixnum(707));
        let mut dynmod_tag = Box::new(emacs_value_tag::new(dynmod_val));
        let dynmod_slot = {
            let heap_id = ctx.tagged_heap.tagged_heap_identity();
            let mut reg = ctx.dynamic_module_registry.borrow_mut();
            let idx = reg.len();
            // SAFETY: `dynmod_tag` lives on the heap for the rest of this test
            // and we clear the registry slot before dropping `dynmod_tag`.
            let entry = unsafe { GlobalRefEntry::new(dynmod_val, heap_id, &mut *dynmod_tag) };
            reg.push(Some(entry));
            idx
        };

        // 8 & 9. GlobalState::native_menu_bar_dispatch and
        // GlobalState::native_tool_bar_dispatch: uninterned command symbols
        // stored ONLY in each dispatch table, paired with entries in a
        // `:weakness key` hash table plus an unrooted negative-control symbol.
        // Because uninterned symbol names live in the leaked intern registry,
        // checking only `print_value` would be vacuous; weak-key survival
        // directly tests `marked_symbols` liveness from each table's
        // `trace_roots_with` call (and fails immediately if either call is
        // removed, while the unrooted negative control proves the weak table
        // really was swept during the parallel-era collection).
        let menu_sym = make_uninterned_symbol("pw-menu-bar-probe");
        let tool_sym = make_uninterned_symbol("pw-tool-bar-probe");
        let dead_sym = make_uninterned_symbol("pw-unrooted-weak-control");
        {
            let mut entries = BTreeMap::new();
            entries.insert(1u32, vec![NativeMenuBarEventKey::Symbol(menu_sym)]);
            ctx.global_state_mut().native_menu_bar_dispatch.update(
                1,
                1,
                Some("pw-menu".to_string()),
                entries,
            );
        }
        {
            let items = vec![NativeToolBarItemSignature {
                key: "pw-tool".to_string(),
                event_key: NativeMenuBarEventKey::Symbol(tool_sym),
                label: "PW".to_string(),
                help: String::new(),
                image: None,
                enabled: true,
                selected: false,
                item_type: neomacs_display_protocol::ui_types::ToolBarItemType::Button,
            }];
            let _ = ctx
                .global_state_mut()
                .native_tool_bar_dispatch
                .publish_if_changed(1, true, false, &items);
        }
        {
            ctx.eval_str(
                r#"(defvar pw--weak-dispatch-ht (make-hash-table :test 'eq :weakness 'key))"#,
            )
            .expect("create weak-key dispatch table");
            // `pw--weak-dispatch-ht` roots `ht_val` across the evals below;
            // each fresh payload cons is inserted immediately before the next
            // `eval_str` so it stays rooted even under `NEOVM_GC_STRESS=1`.
            let ht_val = ctx.eval_str("pw--weak-dispatch-ht").expect("read weak ht");
            let menu_payload = ctx
                .eval_str(r#"(cons 88 'menu-bar-live)"#)
                .expect("menu payload");
            ctx.apply(
                Value::symbol("puthash"),
                vec![Value::from_sym_id(menu_sym), menu_payload, ht_val],
            )
            .expect("puthash menu_sym");
            let tool_payload = ctx
                .eval_str(r#"(cons 99 'tool-bar-live)"#)
                .expect("tool payload");
            ctx.apply(
                Value::symbol("puthash"),
                vec![Value::from_sym_id(tool_sym), tool_payload, ht_val],
            )
            .expect("puthash tool_sym");
            let dead_payload = ctx
                .eval_str(r#"(cons 11 'should-be-swept)"#)
                .expect("dead payload");
            ctx.apply(
                Value::symbol("puthash"),
                vec![Value::from_sym_id(dead_sym), dead_payload, ht_val],
            )
            .expect("puthash dead_sym");
        }

        // Open the live parallel era and force 3 parallel-era stopped GCs
        // interleaved with heavy cons/string/vector churn so any unrooted heap
        // object is swept and its slot overwritten.
        let out_val = ctx
            .eval_str(
                r#"(progn
                     (let ((warm (neomacs-make-parallel-thread (lambda () (+ 10 20)) "pw-all7-warm")))
                       (thread-join warm))
                     (let ((round 0))
                       (while (< round 3)
                         (let ((i 0))
                           (while (< i 4000)
                             (cons (+ i 10) (+ i 20))
                             (make-string 16 ?x)
                             (make-vector 4 i)
                             (make-symbol "pw-churn-sym")
                             (setq i (1+ i))))
                         (garbage-collect)
                         (setq round (1+ round))))
                     (let* ((charset-v (plist-get (charset-plist 'ascii) 'pw-charset-probe))
                            (ht-th (neomacs-make-parallel-thread
                                     (lambda ()
                                       (let ((ht (make-hash-table :test 'pw-all7-eq)))
                                         (puthash (list 'a 1) (list 505 'ht-ok) ht)
                                         (gethash (list 'a 1) ht)))
                                     "pw-all7-ht"))
                            (ht-v (thread-join ht-th)))
                       (list (neomacs-thread-parallel-p ht-th) charset-v ht-v)))"#,
            )
            .expect("parallel-era GC and lookup");
        assert!(
            ctx.green_control().era_is_open(),
            "live parallel era must be open"
        );

        // Verify 3 (terminal_registry): stored terminal param cons survived intact,
        // then clear the synthetic terminal entry before calling `print_value`.
        {
            let mut reg = ctx.terminal_registry.borrow_mut();
            let stored = reg
                .terminals
                .get(&0)
                .and_then(|t| {
                    t.params
                        .iter()
                        .find(|(k, _)| *k == term_key)
                        .map(|(_, v)| *v)
                })
                .expect("terminal_registry param present");
            assert!(stored.is_cons(), "terminal param cons must survive GC");
            assert_eq!(stored.cons_car(), Value::symbol("term-ok"));
            assert_eq!(stored.cons_cdr(), Value::fixnum(303));
            reg.terminals.clear();
            reg.creation_order.clear();
        }
        assert_eq!(print_value(&out_val), "(t (charset-ok . 202) (505 ht-ok))");

        // Verify 1 (ccl_registry): stored vector survived intact.
        {
            let mut roots = Vec::new();
            neovm_text::emacs_core::ccl::collect_ccl_registry_gc_roots(
                &ctx.ccl_registry,
                &mut roots,
            );
            assert_eq!(roots.len(), ccl_before.len());
            let mut saw_probe = false;
            for v in roots {
                if print_value(&v) == "[1 2 3 4]" {
                    saw_probe = true;
                }
            }
            assert!(
                saw_probe,
                "ccl_registry vector [1 2 3 4] must survive parallel-era GC"
            );
        }

        // Verify 4 (font_registry): stored cons survived intact.
        {
            let stored = ctx
                .font_registry
                .borrow()
                .selected_overrides
                .get(&font_face_sym)
                .and_then(|m| m.get(&LFaceAttr::Foreground))
                .copied()
                .expect("font_registry override present");
            assert_eq!(print_value(&stored), "(font-ok . 404)");
        }

        // Verify 6 (file_notify_registry): stored callback cons and path string survived intact.
        {
            let mut roots = Vec::new();
            collect_file_notify_registry_gc_roots(&ctx.file_notify_registry, &mut roots);
            let printed: Vec<String> = roots.iter().map(print_value).collect();
            assert!(
                printed.iter().any(|s| s == "(fn-cb-ok . 606)"),
                "file_notify callback cons must survive parallel-era GC (got {printed:?})"
            );
            assert!(
                printed.iter().any(|s| s == "\"pw-file-notify-probe-path\""),
                "file_notify path string must survive parallel-era GC (got {printed:?})"
            );
        }
        unregister_watch_for_test(&ctx.file_notify_registry, 999_001, 1);

        // Verify 7 (dynamic_module_registry): stored cons survived intact.
        {
            let stored = ctx.dynamic_module_registry.borrow()[dynmod_slot]
                .as_ref()
                .expect("dynamic_module entry present")
                .value();
            assert_eq!(print_value(&stored), "(dynmod-ok . 707)");
        }
        ctx.dynamic_module_registry.borrow_mut()[dynmod_slot] = None;
        drop(dynmod_tag);

        // Verify 8 & 9 (GlobalState native menu-bar / tool-bar dispatch tables):
        // the unrooted negative-control symbol was swept from the `:weakness key`
        // table during parallel-era GC, while both dispatch-table symbols stayed
        // marked and kept their fresh heap cons payloads alive.
        {
            let ht_val = ctx.eval_str("pw--weak-dispatch-ht").expect("read weak ht");
            let dead_got = ctx
                .apply(
                    Value::symbol("gethash"),
                    vec![Value::from_sym_id(dead_sym), ht_val],
                )
                .expect("gethash dead_sym");
            assert!(
                dead_got.is_nil(),
                "unrooted negative-control symbol must be swept from weak-key table during parallel-era GC (got {})",
                print_value(&dead_got)
            );
            let menu_got = ctx
                .apply(
                    Value::symbol("gethash"),
                    vec![Value::from_sym_id(menu_sym), ht_val],
                )
                .expect("gethash menu_sym");
            assert_eq!(
                print_value(&menu_got),
                "(88 . menu-bar-live)",
                "native_menu_bar_dispatch uninterned symbol must stay marked in weak-key table across parallel-era GC"
            );
            let tool_got = ctx
                .apply(
                    Value::symbol("gethash"),
                    vec![Value::from_sym_id(tool_sym), ht_val],
                )
                .expect("gethash tool_sym");
            assert_eq!(
                print_value(&tool_got),
                "(99 . tool-bar-live)",
                "native_tool_bar_dispatch uninterned symbol must stay marked in weak-key table across parallel-era GC"
            );
        }

        ctx.green_teardown();
    });
}
