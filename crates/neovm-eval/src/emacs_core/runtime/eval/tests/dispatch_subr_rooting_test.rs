//! Regression tests for `Context::dispatch_subr_value` / `dispatch_subr_id` /
//! `dispatch_subr` argument rooting and predicate fast-path rooting (Step 0 of
//! typed-rooting follow-up #22689).

use super::*;

/// Install a variable watcher on `print-escape-nonascii` that forces a full GC
/// and overwrites reclaimed string/cons slots with churn objects.
fn install_print_escape_gc_watcher(ev: &mut Context) {
    ev.eval_str(
        r#"(add-variable-watcher
             'print-escape-nonascii
             (lambda (_sym _new _op _where)
               (garbage-collect)
               (let ((i 0))
                 (while (< i 256)
                   (make-string 48 ?z)
                   (cons i i)
                   (setq i (1+ i))))))"#,
    )
    .expect("install print-escape-nonascii GC watcher");
}

/// Lisp-reachable UAF via `safe_run_hook_if_bound` -> `report_safe_hook_error`
/// (`hook_runtime/mod.rs:53-68`) -> `builtins::dispatch_builtin(self, "message", args)`
/// -> `Context::dispatch_subr_value`:
///
/// `report_safe_hook_error` allocates fresh unrooted `args[0]`
/// (`"Error in %s (%S): %S"`) and `args[3]` (`error_object`) and hands them to
/// `dispatch_builtin("message", args)`. Inside `message` -> `format-message` ->
/// `do_format` (`%S`), `try_specbind(print-escape-nonascii, t)` runs watchers
/// (or GC stress) and collects the unrooted format string and error cons unless
/// `dispatch_subr_value` roots `args`.
#[test]
fn safe_run_hook_error_reporting_roots_message_args_across_watcher_gc() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    install_print_escape_gc_watcher(&mut ev);
    ev.eval_str(
        r#"(setq test-dispatch-rooting-hook
                 (list (lambda ()
                         (error "hook-boom-%s" (make-string 48 ?x)))))"#,
    )
    .expect("setup failing safe hook");

    let hook_sym = intern("test-dispatch-rooting-hook");
    ev.safe_run_hook_if_bound(hook_sym)
        .expect("safe hook error reporting must root its message args across GC");
}

/// Direct `dispatch_subr_value` / `dispatch_subr_id` / `dispatch_subr` must
/// root heap arguments across safepoints inside the dispatched builtin.
#[test]
fn dispatch_subr_value_roots_heap_args_across_watcher_gc() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    install_print_escape_gc_watcher(&mut ev);

    let format_sym = intern("format");
    let format_subr = <Value as SubrValueExt>::subr_from_sym_id(format_sym);

    // 1. `dispatch_subr_value`
    let fmt1 = Value::string("v:%S:%S");
    let a1 = Value::cons(
        Value::string("alpha-payload-1111111111111111"),
        Value::fixnum(1),
    );
    let b1 = Value::string("beta-payload-22222222222222222");
    let out1 = ev
        .dispatch_subr_value(format_subr, vec![fmt1, a1, b1])
        .expect("format subr registered")
        .expect("dispatch_subr_value format succeeds");
    assert_eq!(
        out1.as_utf8_str(),
        Some(r#"v:("alpha-payload-1111111111111111" . 1):"beta-payload-22222222222222222""#)
    );

    // 2. `dispatch_subr_id`
    let fmt2 = Value::string("id:%S");
    let a2 = Value::string("gamma-payload-3333333333333333");
    let out2 = ev
        .dispatch_subr_id(format_sym, vec![fmt2, a2])
        .expect("format subr registered")
        .expect("dispatch_subr_id format succeeds");
    assert_eq!(
        out2.as_utf8_str(),
        Some(r#"id:"gamma-payload-3333333333333333""#)
    );

    // 3. `dispatch_subr`
    let fmt3 = Value::string("name:%S");
    let a3 = Value::string("delta-payload-4444444444444444");
    let out3 = ev
        .dispatch_subr("format", vec![fmt3, a3])
        .expect("format subr registered")
        .expect("dispatch_subr format succeeds");
    assert_eq!(
        out3.as_utf8_str(),
        Some(r#"name:"delta-payload-4444444444444444""#)
    );
}

/// Predicate fast paths (`sort_predicate.rs:222`, `assoc_predicate.rs:233`,
/// `apply1_resolved_subr` at `apply.rs:4406`, `apply2_resolved_subr` at
/// `apply.rs:4458`) all push `SpecBinding::Backtrace1`/`Backtrace2` via
/// `push_backtrace_frame` before invoking `apply_subr_object_with_entry`, so
/// their arguments remain rooted across watcher GC and `NEOVM_GC_STRESS=1`.
#[test]
fn predicate_fast_paths_keep_args_rooted_across_watcher_gc() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    install_print_escape_gc_watcher(&mut ev);

    // `apply1_resolved_subr` with a subr (`prin1-to-string`) whose safepoint
    // triggers the `print-escape-nonascii` GC watcher.
    let prin1_sym = intern("prin1-to-string");
    let prin1_subr = <Value as SubrValueExt>::subr_from_sym_id(prin1_sym);
    let epoch = ev.dispatch_projection().function_epoch();
    let arg0 = Value::string("apply1-payload-5555555555555555");
    let res1 = ev
        .apply1_resolved_subr(Value::from_sym_id(prin1_sym), prin1_subr, epoch, arg0)
        .expect("apply1_resolved_subr keeps arg0 rooted via Backtrace1");
    assert_eq!(
        res1.as_utf8_str(),
        Some(r#""apply1-payload-5555555555555555""#)
    );

    // `apply2_resolved_subr` with `format` (2-arg subr call whose `%S` triggers
    // the watcher GC).
    let fmt_sym = intern("format");
    let fmt_subr = <Value as SubrValueExt>::subr_from_sym_id(fmt_sym);
    let fmt_arg = Value::string("p2:%S");
    let val_arg = Value::string("apply2-payload-6666666666666666");
    let res2 = ev
        .apply2_resolved_subr(
            Value::from_sym_id(fmt_sym),
            fmt_subr,
            epoch,
            fmt_arg,
            val_arg,
        )
        .expect("apply2_resolved_subr keeps args rooted via Backtrace2");
    assert_eq!(
        res2.as_utf8_str(),
        Some(r#"p2:"apply2-payload-6666666666666666""#)
    );

    // Lisp-level `sort` (`sort_predicate.rs`) and `assoc` (`assoc_predicate.rs`)
    // with freshly allocated strings and `format` as predicate/testfn.
    let sorted = ev
        .eval_str(
            r#"(sort (list (concat "c-" (make-string 24 ?c))
                           (concat "a-" (make-string 24 ?a))
                           (concat "b-" (make-string 24 ?b)))
                     #'string-lessp)"#,
        )
        .expect("sort with string-lessp succeeds");
    assert!(sorted.is_cons());

    let found = ev
        .eval_str(
            r#"(assoc (concat "k-" (make-string 24 ?k))
                      (list (cons (concat "j-" (make-string 24 ?j)) 1)
                            (cons (concat "k-" (make-string 24 ?k)) 2))
                      #'string-equal)"#,
        )
        .expect("assoc with string-equal succeeds");
    assert!(found.is_cons());
}
