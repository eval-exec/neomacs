//! Oracle parity for garbage-collect, scan-lists, scan-sexps.
//! GNU src/alloc.c, src/syntax.c.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;
use crate::common::{assert_ok_eq, eval_oracle_and_neovm};

// --- garbage-collect ---

#[test]
fn oracle_garbage_collect_returns_cons() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) =
        crate::common::eval_oracle_and_neovm_expect(r#"(consp (garbage-collect))"#, expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_garbage_collect_has_conses_entry() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(
        r#"(not (null (assq 'conses (garbage-collect))))"#,
        expect,
    );
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_gc_reclaims_unreachable_make_symbol_and_reports_free() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    // C6 (#955): 100k unreachable `(make-symbol ...)` calls followed by
    // `(garbage-collect)` leave the live `symbols` USED count bounded (not
    // +100k), report a non-negative integer FREE count, and advance
    // `symbols-consed` by at least 100k.
    let form = r#"(let* ((before (assq 'symbols (garbage-collect)))
       (consed-before (nth 3 (memory-use-counts)))
       (i 0))
  (while (< i 100000)
    (make-symbol (format "g%d" i))
    (setq i (1+ i)))
  (let* ((after (assq 'symbols (garbage-collect)))
         (consed-after (nth 3 (memory-use-counts)))
         (used-delta (- (nth 2 after) (nth 2 before)))
         (free-after (nth 3 after))
         (consed-delta (- consed-after consed-before)))
    (list (<= used-delta 10)
          (and (integerp free-after) (>= free-after 0))
          (>= consed-delta 100000))))"#;
    let expect = expect_test::expect![[r#""OK (t t t)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_gc_custom_obarray_keeps_and_uninterns_symbols() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    // C2 (#955): custom obarray keeps interned symbols alive across GC and
    // removes them cleanly on `unintern`.
    let form = r#"(let* ((ob (obarray-make))
       (s (intern "x" ob)))
  (garbage-collect)
  (let ((same (eq s (intern-soft "x" ob)))
        (removed (unintern "x" ob)))
    (garbage-collect)
    (list same removed (intern-soft "x" ob))))"#;
    let expect = expect_test::expect![[r#""OK (t t nil)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_gc_read_print_circle_gensym_roundtrip() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    // C3 (#955): circular uninterned symbol `(#1=#:g #1#)` survives GC during
    // a callable reader stream AND after reading, and prints identically with
    // `print-circle` and `print-gensym`.
    let form = r##"(let* ((src "(#1=#:g #1#)")
       (idx 0)
       (x (read (lambda (&optional ch)
                  (if ch
                      (setq idx (1- idx))
                    (when (= idx 8)
                      (garbage-collect))
                    (when (< idx (length src))
                      (prog1 (aref src idx)
                        (setq idx (1+ idx))))))))
       (print-circle t)
       (print-gensym t))
  (garbage-collect)
  (list (eq (car x) (car (cdr x)))
        (prin1-to-string x)))"##;
    let expect = expect_test::expect![[r##""OK (t \"(#1=#:g #1#)\")""##]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_gc_reclaims_self_referencing_unreachable_gensyms() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    // MEDIUM 1 (#955, GNU alloc.c:6997 sweep_symbols): unreachable gensyms
    // whose function/value/plist cells reach themselves (e.g. files.el
    // minibuffer-with-setup-hook) must be reclaimed on GC, while a reachable
    // gensym chain `s1 -> (lambda () s2)` survives.
    let form = r#"(eval
 '(let* ((before (assq 'symbols (garbage-collect)))
         (i 0))
    (while (< i 10000)
      (let ((s (make-symbol "h")))
        (fset s (lambda () s))
        (set s (list s))
        (put s 'self s))
      (setq i (1+ i)))
    (let* ((after (assq 'symbols (garbage-collect)))
           (used-delta (- (nth 2 after) (nth 2 before)))
           (s1 (make-symbol "chain-1"))
           (s2 (make-symbol "chain-2")))
      (fset s1 (let ((target s2)) (lambda () target)))
      (setq s2 nil)
      (garbage-collect)
      (list (<= used-delta 10)
            (symbol-name (funcall s1)))))
 t)"#;
    let expect = expect_test::expect![[r#""OK (t \"chain-2\")""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

/// Issue #1297: calling a symbol by name must not pin its closure across
/// `fmakunbound`, `fset` redefinition, >4096 distinct called symbols, or
/// unreachable self-referencing uninterned symbols.
///
/// Source contract (GNU Emacs 31.1, `src/data.c:792-808, 897-931`,
/// `src/alloc.c:5670-5696`, `src/fns.c:5251-5269`): updating or clearing
/// `symbol->u.s.function` immediately drops the reference so weak hash tables
/// drop unreferenced closures on the next GC.
#[test]
fn oracle_named_call_cache_does_not_pin_superseded_closures_or_freeze_at_cap() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(let ((ht-ctrl (make-hash-table :weakness 'value))
      (ht-fmak (make-hash-table :weakness 'value))
      (ht-redef (make-hash-table :weakness 'value))
      (ht-cap (make-hash-table :weakness 'value))
      (ht-unint (make-hash-table :weakness 'value))
      (cap-ok t)
      (unint-ok t))
  (dotimes (i 50)
    (let* ((sym (intern (format "repro--ncc-ctrl-%d" i)))
           (payload (make-vector 64 i))
           (fn (lambda () (aref payload 0))))
      (puthash i fn ht-ctrl) (fset sym fn) (fmakunbound sym)))
  (dotimes (i 50)
    (let* ((sym (intern (format "repro--ncc-fmak-%d" i)))
           (payload (make-vector 64 i))
           (fn (lambda () (aref payload 0))))
      (puthash i fn ht-fmak) (fset sym fn) (funcall sym) (fmakunbound sym)))
  (dotimes (i 50)
    (let* ((sym (intern (format "repro--ncc-redef-%d" i)))
           (payload (make-vector 64 i))
           (fn (lambda () (aref payload 0))))
      (puthash i fn ht-redef) (fset sym fn) (funcall sym)))
  (dotimes (i 50)
    (fset (intern (format "repro--ncc-redef-%d" i)) (lambda () 'new)))
  (dotimes (i 50)
    (let* ((sym (intern (format "repro--ncc-cap-%d" i)))
           (payload (make-vector 64 i))
           (fn (lambda () (aref payload 0))))
      (puthash i fn ht-cap) (fset sym fn) (funcall sym)))
  (dotimes (i 4150)
    (let ((s (intern (format "repro--ncc-filler-%d" i))))
      (fset s (lambda () i)) (funcall s) (fmakunbound s)))
  (dotimes (i 50)
    (let ((sym (intern (format "repro--ncc-cap-%d" i))))
      (fset sym (lambda () 'cap-new))
      (unless (eq (funcall sym) 'cap-new) (setq cap-ok nil))))
  (dotimes (i 50)
    (let* ((s (make-symbol (format "repro--ncc-unint-%d" i)))
           (fn (lambda () s)))
      (puthash i fn ht-unint) (fset s fn)
      (unless (eq (funcall s) s) (setq unint-ok nil))))
  (dotimes (_ 3) (garbage-collect))
  (list (hash-table-count ht-ctrl)
        (hash-table-count ht-fmak)
        (hash-table-count ht-redef)
        (hash-table-count ht-cap)
        (hash-table-count ht-unint)
        cap-ok
        unint-ok))"#;
    let expect = expect_test::expect![[r#""OK (0 0 0 0 0 t t)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// --- scan-lists ---

#[test]
fn oracle_scan_lists_forward_one() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK 10""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(
        r#"(progn (set-buffer (get-buffer-create "*sl1*")) (erase-buffer) (insert "(a (b) c)") (goto-char 1) (scan-lists 1 1 0))"#,
        expect,
    );
    assert_ok_eq("10", &o, &n);
}

#[test]
fn oracle_scan_lists_backward_one() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK 1""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(
        r#"(progn (set-buffer (get-buffer-create "*sl2*")) (erase-buffer) (insert "(a b)") (goto-char 6) (scan-lists 6 -1 0))"#,
        expect,
    );
    assert_ok_eq("1", &o, &n);
}

#[test]
fn oracle_scan_lists_no_paren_returns_nil() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK nil""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(
        r#"(progn (set-buffer (get-buffer-create "*sl3*")) (erase-buffer) (insert "hello") (goto-char 1) (condition-case nil (scan-lists 1 1 0) (error nil)))"#,
        expect,
    );
    assert_ok_eq("nil", &o, &n);
}

// --- scan-sexps ---

#[test]
fn oracle_scan_sexps_forward_one() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK 8""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(
        r#"(progn (set-buffer (get-buffer-create "*ss1*")) (erase-buffer) (insert "(a b c)") (goto-char 1) (scan-sexps 1 1))"#,
        expect,
    );
    assert_ok_eq("8", &o, &n);
}

#[test]
fn oracle_scan_sexps_backward_one() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK 1""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(
        r#"(progn (set-buffer (get-buffer-create "*ss2*")) (erase-buffer) (insert "(a b)") (goto-char 6) (scan-sexps 6 -1))"#,
        expect,
    );
    assert_ok_eq("1", &o, &n);
}
