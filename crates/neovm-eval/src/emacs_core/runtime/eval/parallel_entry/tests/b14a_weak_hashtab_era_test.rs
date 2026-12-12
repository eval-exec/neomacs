//! B14a regression tests: weak hash tables admitted unconditionally in the live
//! parallel era (no `retire_empty_dead_windows_table` workaround, preserved
//! `window-dead-windows-table` identity and zero spurious GC on era open, all
//! four weakness modes, pdump-loaded pre- and post-partition permanent weak
//! tables, custom `:test` callback with inhibited GC matching GNU 31.1, and
//! parallel owners interleaved with weak-table GC).

use crate::emacs_core::eval::{Context, ThreadingMode};
use crate::emacs_core::pdump::{dump_to_file, load_from_dump_with_proof};
use crate::emacs_core::print::print_value;
use crate::emacs_core::threads::with_parallel_admission_enabled_for_test;

fn green_b14a_context() -> Context {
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
    print_value(&val).into_lisp_text()
}

/// Row 1: Opening a live parallel era MUST preserve `window-dead-windows-table`
/// intact (`hash-table-p == t`, `eq` identity preserved before/during/after
/// era, usable via `puthash` while era is open) and MUST NOT run a spurious
/// `gc_collect_exact` (`gcs-done` unchanged, `post-gc-hook` not fired).
///
/// Crucially, `saved` is captured only in Rust (NOT in a Lisp `let` binding),
/// matching normal Emacs startup where `window-dead-windows-table` is the sole
/// root of the boot table.
///
/// Attested GNU Emacs 31.1 oracle (linux-gtk3, mirror `a360712c9d`):
/// `(3 t value t t 0)` for `(res hash-table-p weakness eq-saved gcs-unchanged hooks)`.
#[test]
fn b14a_row1_era_open_preserves_window_dead_windows_table_identity_and_no_spurious_gc() {
    with_parallel_admission_enabled_for_test(|| {
        let mut ctx = green_b14a_context();
        let saved_bits = ctx
            .builtin_var_value_by_name("window-dead-windows-table")
            .expect("boot installs window-dead-windows-table");
        assert!(saved_bits.is_hash_table());

        let out = eval_printed(
            &mut ctx,
            r#"(let ((gcs-before gcs-done)
                     (hooks 0))
                 (let ((post-gc-hook (list (lambda () (setq hooks (1+ hooks))))))
                   (let* ((th (neomacs-make-parallel-thread (lambda () (+ 1 2)) "b14a-r1"))
                          (res (thread-join th))
                          (par (neomacs-thread-parallel-p th))
                          (is-ht (hash-table-p window-dead-windows-table))
                          (weak (and is-ht (hash-table-weakness window-dead-windows-table)))
                          (put-ok (and is-ht
                                       (progn
                                         (puthash 999 (list 'dead-win) window-dead-windows-table)
                                         (equal (gethash 999 window-dead-windows-table)
                                                '(dead-win)))))
                          (gcs-unchanged (= gcs-before gcs-done)))
                     (list res par is-ht weak put-ok gcs-unchanged hooks))))"#,
        );
        assert!(
            ctx.green_control().era_is_open(),
            "live parallel era must be open"
        );
        let during = ctx
            .builtin_var_value_by_name("window-dead-windows-table")
            .expect("window-dead-windows-table during era");
        assert_eq!(
            during, saved_bits,
            "window-dead-windows-table must remain the exact same object while the era is open"
        );
        if std::env::var_os("NEOVM_GC_STRESS").is_none() {
            assert_eq!(
                out, "(3 t t value t t 0)",
                "era open must preserve window-dead-windows-table intact without spurious GC"
            );
        } else {
            assert!(
                out.starts_with("(3 t t value t "),
                "unexpected stress output: {out}"
            );
        }

        // After era teardown, the exact original `window-dead-windows-table`
        // object remains installed (no recreation on teardown).
        ctx.green_teardown();
        let after = ctx
            .builtin_var_value_by_name("window-dead-windows-table")
            .expect("window-dead-windows-table after teardown");
        assert_eq!(
            after, saved_bits,
            "window-dead-windows-table eq identity must survive era open and teardown"
        );
    });
}

/// Row 2: A NON-EMPTY `window-dead-windows-table` populated BEFORE era open is
/// admitted into the live parallel era without refusal and swept accurately by
/// stopped GC (surviving value retained, unreachable value removed).
#[test]
fn b14a_row2_non_empty_dead_windows_table_admitted_and_swept_in_live_era() {
    with_parallel_admission_enabled_for_test(|| {
        let mut ctx = green_b14a_context();
        let saved = ctx
            .builtin_var_value_by_name("window-dead-windows-table")
            .expect("window-dead-windows-table");

        let out = eval_printed(
            &mut ctx,
            r#"(progn
                 (fset 'b14a-r2-add-ephemeral
                       (lambda ()
                         (puthash 202 (cons 'ephemeral 'win) window-dead-windows-table)
                         nil))
                 (let ((kept (cons 'kept 'win)))
                   (puthash 101 kept window-dead-windows-table)
                   (b14a-r2-add-ephemeral)
                   (let* ((before (hash-table-count window-dead-windows-table))
                          (th (neomacs-make-parallel-thread (lambda () (+ 20 22)) "b14a-r2"))
                          (res (thread-join th))
                          (par (neomacs-thread-parallel-p th)))
                     (garbage-collect)
                     (list before
                           res
                           par
                           (hash-table-count window-dead-windows-table)
                           (eq (gethash 101 window-dead-windows-table) kept)
                           (gethash 202 window-dead-windows-table)))))"#,
        );
        if std::env::var_os("NEOVM_GC_STRESS").is_none() {
            assert_eq!(out, "(2 42 t 1 t nil)");
        } else {
            assert!(
                out == "(2 42 t 1 t nil)" || out == "(1 42 t 1 t nil)",
                "unexpected GC_STRESS output: {out}"
            );
        }
        assert!(ctx.green_control().era_is_open());

        ctx.green_teardown();
        assert_eq!(
            ctx.builtin_var_value_by_name("window-dead-windows-table"),
            Some(saved)
        );
    });
}

/// Row 3: All four GNU weakness modes (`key`, `value`, `key-or-value`,
/// `key-and-value`) — both pre-era tenured tables and in-era young tables —
/// are admitted without refusal and swept per GNU semantics on stopped GC.
#[test]
fn b14a_row3_all_four_weakness_modes_exact_counts_in_live_era() {
    with_parallel_admission_enabled_for_test(|| {
        let mut ctx = green_b14a_context();
        let out = eval_printed(
            &mut ctx,
            r#"(progn
                 (fset 'b14a-r3b-populate
                       (lambda (tk tv tor tand k1 k2 v1 v2)
                         (puthash k1 (cons 'val-kept-by-key 1) tk)
                         (puthash (cons 'dead-k 1) v1 tk)

                         (puthash (cons 'key-kept-by-val 2) v1 tv)
                         (puthash k1 (cons 'dead-v 2) tv)

                         (puthash k1 (cons 'dead-v 3) tor)
                         (puthash (cons 'dead-k 3) v1 tor)
                         (puthash (cons 'dead-k 4) (cons 'dead-v 4) tor)

                         (puthash k1 v1 tand)
                         (puthash k2 (cons 'dead-v 5) tand)
                         (puthash (cons 'dead-k 5) v2 tand)
                         nil))
                 (let ((tk (make-hash-table :test 'eq :weakness 'key))
                       (tv (make-hash-table :test 'eq :weakness 'value))
                       (tor (make-hash-table :test 'eq :weakness 'key-or-value))
                       (tand (make-hash-table :test 'eq :weakness 'key-and-value))
                       (k1 (cons 'k 1))
                       (k2 (cons 'k 2))
                       (v1 (cons 'v 1))
                       (v2 (cons 'v 2)))
                   (fset 'b14a-r3b-populate-young
                         (lambda (young-wk k1)
                           (puthash k1 'young-keep young-wk)
                           (puthash (cons 'young-dead 9) 'drop young-wk)
                           nil))
                   ;; Promote all 4 weak tables before opening the live era.
                   (garbage-collect)
                   (b14a-r3b-populate tk tv tor tand k1 k2 v1 v2)
                   (let* ((th (neomacs-make-parallel-thread (lambda () (* 6 7)) "b14a-r3b"))
                          (res (thread-join th))
                          (par (neomacs-thread-parallel-p th))
                          (young-wk (make-hash-table :test 'eq :weakness 'key)))
                     (b14a-r3b-populate-young young-wk k1)
                     (garbage-collect)
                     (list res
                           par
                           (hash-table-count tk)
                           (hash-table-count tv)
                           (hash-table-count tor)
                           (hash-table-count tand)
                           (hash-table-count young-wk)
                           (gethash k1 young-wk)))))"#,
        );
        assert_eq!(out, "(42 t 1 1 2 1 1 young-keep)");
        ctx.green_teardown();
    });
}

/// Row 4: Pdump-loaded weak hash tables (`eql`/`equal` across weakness modes
/// plus `window-dead-windows-table`) are eagerly hydrated at load and admitted
/// in the live era both BEFORE partition (`!dump_blackened`) and AFTER
/// partition (`dump_blackened`, permanent weak tables in
/// `always_swept_weak_tables_set`), sweeping runtime-inserted dead entries
/// while keeping dumped live entries intact.
#[test]
fn b14a_row4_pdump_loaded_weak_tables_hydrated_and_admitted_in_live_era() {
    with_parallel_admission_enabled_for_test(|| {
        crate::test_utils::init_test_tracing();
        let dir = tempfile::tempdir().expect("tempdir");
        let dump_path = dir.path().join("b14a-weak.pdmp");

        // Build a Context with populated weak hash tables and dump it.
        {
            let mut src = Context::new(crate::test_utils::unit_runtime());
            src.setup_thread_locals();
            let _ = eval_printed(
                &mut src,
                r#"(progn
                     (defvar b14a-pdump-live-k (cons 'pdump-k 1))
                     (defvar b14a-pdump-wk (make-hash-table :test 'equal :weakness 'key))
                     (defvar b14a-pdump-wv (make-hash-table :test 'eql :weakness 'value))
                     (puthash b14a-pdump-live-k 'alive b14a-pdump-wk)
                     (puthash 88 'stay b14a-pdump-wv)
                     t)"#,
            );
            dump_to_file(&src, &dump_path).expect("dump pdmp with weak tables");
        }

        // Subcase A: immediately after pdump load (pre-partition).
        {
            let mut restored =
                load_from_dump_with_proof(&dump_path, crate::test_utils::unit_runtime())
                    .expect("load pdmp pre-partition");
            restored.set_green_threading_mode_at_construction_for_test();
            restored.setup_thread_locals();
            restored
                .start_green_threads()
                .expect("start Green threads on restored pdump");
            let saved_dwt = restored
                .builtin_var_value_by_name("window-dead-windows-table")
                .expect("dumped window-dead-windows-table");
            let out = eval_printed(
                &mut restored,
                r#"(progn
                     (fset 'b14a-r4a-add-dead
                           (lambda ()
                             (puthash (cons 'rt-dead-k 2) 'gone b14a-pdump-wk)
                             (puthash 77 (cons 'rt-dead-v 3) b14a-pdump-wv)
                             (puthash 555 (cons 'rt-dead-win 4) window-dead-windows-table)
                             nil))
                     (let* ((th (neomacs-make-parallel-thread (lambda () (+ 10 5)) "b14a-r4a"))
                            (res (thread-join th))
                            (par (neomacs-thread-parallel-p th)))
                       (b14a-r4a-add-dead)
                       (garbage-collect)
                       (list res
                             par
                             (hash-table-count b14a-pdump-wk)
                             (gethash b14a-pdump-live-k b14a-pdump-wk)
                             (hash-table-count b14a-pdump-wv)
                             (gethash 88 b14a-pdump-wv)
                             (hash-table-count window-dead-windows-table))))"#,
            );
            assert_eq!(out, "(15 t 1 alive 1 stay 0)");
            assert_eq!(
                restored.builtin_var_value_by_name("window-dead-windows-table"),
                Some(saved_dwt)
            );
            restored.green_teardown();
        }

        // Subcase B: AFTER first partition GC (permanent image-resident weak
        // tables registered in `always_swept_weak_tables_set`).
        {
            let mut restored =
                load_from_dump_with_proof(&dump_path, crate::test_utils::unit_runtime())
                    .expect("load pdmp post-partition");
            restored.set_green_threading_mode_at_construction_for_test();
            restored.setup_thread_locals();
            // Trigger first partition cycle -> makes image-resident weak tables permanent.
            restored.gc_collect_exact();
            restored
                .start_green_threads()
                .expect("start Green threads after partition");
            let saved_dwt = restored
                .builtin_var_value_by_name("window-dead-windows-table")
                .expect("permanent window-dead-windows-table");
            let out = eval_printed(
                &mut restored,
                r#"(progn
                     (fset 'b14a-r4b-insert-dead
                           (lambda ()
                             (puthash (cons 'post-part-dead 9) 'drop b14a-pdump-wk)
                             (puthash 999 (cons 'post-part-win 9) window-dead-windows-table)
                             nil))
                     (b14a-r4b-insert-dead)
                     (let* ((th (neomacs-make-parallel-thread (lambda () (+ 20 5)) "b14a-r4b"))
                            (res (thread-join th))
                            (par (neomacs-thread-parallel-p th)))
                       (garbage-collect)
                       (list res
                             par
                             (hash-table-count b14a-pdump-wk)
                             (gethash b14a-pdump-live-k b14a-pdump-wk)
                             (hash-table-count window-dead-windows-table))))"#,
            );
            assert_eq!(out, "(25 t 1 alive 0)");
            assert_eq!(
                restored.builtin_var_value_by_name("window-dead-windows-table"),
                Some(saved_dwt)
            );
            restored.green_teardown();
        }
    });
}

/// Row 5: Custom `:test` weak hash table whose predicate invokes
/// `(garbage-collect)` inside an open parallel era matches attested GNU Emacs
/// 31.1 oracle behavior `(2 keep 2 1)` without refusing or poisoning the era.
#[test]
fn b14a_row5_custom_user_test_weak_table_with_gc_inside_callback_matches_gnu() {
    with_parallel_admission_enabled_for_test(|| {
        let mut ctx = green_b14a_context();
        let out = eval_printed(
            &mut ctx,
            r#"(progn
                 (define-hash-table-test 'b14a-r5-test
                   (lambda (a b) (garbage-collect) (equal a b))
                   (function sxhash-equal))
                 (fset 'b14a-r5-add-dead
                       (lambda (ht)
                         (puthash (cons 3 4) 'drop ht)
                         nil))
                 (let* ((ht (make-hash-table :test 'b14a-r5-test :weakness 'key))
                        (live (cons 1 2))
                        (th (neomacs-make-parallel-thread (lambda () (+ 1 1)) "b14a-r5"))
                        (res (thread-join th))
                        (par (neomacs-thread-parallel-p th)))
                   (puthash live 'keep ht)
                   (b14a-r5-add-dead ht)
                   (let ((before (hash-table-count ht))
                         (hit (gethash (cons 1 2) ht))
                         (after-during (hash-table-count ht)))
                     (garbage-collect)
                     (list res par before hit after-during (hash-table-count ht)))))"#,
        );
        if std::env::var_os("NEOVM_GC_STRESS").is_none() {
            assert_eq!(out, "(2 t 2 keep 2 1)");
        } else {
            assert!(
                out == "(2 t 2 keep 2 1)" || out == "(2 t 2 keep 1 1)" || out == "(2 t 1 keep 1 1)",
                "unexpected GC_STRESS output: {out}"
            );
        }
        assert!(ctx.green_control().era_is_open());
        ctx.green_teardown();
    });
}

/// Row 6: Multiple parallel opt-in owners interleaved with live weak hash
/// table allocation, mutation, and stopped GC (passes under both default and
/// `NEOVM_GC_STRESS=1`).
#[test]
fn b14a_row6_parallel_owners_and_live_weak_tables_under_gc() {
    with_parallel_admission_enabled_for_test(|| {
        let mut ctx = green_b14a_context();
        let out = eval_printed(
            &mut ctx,
            r#"(progn
                 (fset 'b14a-r6-churn
                       (lambda (ht live-k)
                         (let ((i 0))
                           (while (< i 20)
                             (puthash (cons 'ephemeral i) i ht)
                             (setq i (1+ i))))
                         (puthash live-k 'pinned ht)
                         nil))
                 (let ((ht (make-hash-table :test 'eq :weakness 'key))
                       (live-k (cons 'pinned-key 1))
                       (sum 0)
                       (all-par t)
                       (round 0))
                   (while (< round 4)
                     (b14a-r6-churn ht live-k)
                     (let* ((r round)
                            (t1 (neomacs-make-parallel-thread
                                 (list 'lambda nil (list '+ r 10)) "b14a-r6-a"))
                            (t2 (neomacs-make-parallel-thread
                                 (list 'lambda nil (list '+ r 20)) "b14a-r6-b")))
                       (setq sum (+ sum (thread-join t1) (thread-join t2)))
                       (if (null (and (neomacs-thread-parallel-p t1)
                                      (neomacs-thread-parallel-p t2)))
                           (setq all-par nil)))
                     (garbage-collect)
                     (setq round (1+ round)))
                   (list all-par sum (hash-table-count ht) (gethash live-k ht))))"#,
        );
        // sum = sum_{r=0..4} ((r+10) + (r+20)) = 4*30 + 2*(0+1+2+3) = 120 + 12 = 132
        assert_eq!(out, "(t 132 1 pinned)");
        ctx.green_teardown();
    });
}
