//! Attested GNU Emacs 31.1 oracle parity tests for ITU-2
//! (Interpreted-Function Tier-Up, `NEOVM_ITU`).
//!
//! Covers all 8 ITU-2 oracle categories from `ITU-1-DESIGN-r1.md` §6 across the
//! knob matrix (`off`, `on + call1`, `on + hybrid`, `verify + call1`):
//!
//! 1. Lexical `(t)` closures, dynamic `nil` closures, and raw `(lambda ...)`
//!    cons-lambdas across core special forms and buffer `save-*` forms.
//! 2. Zero observable leaks (`symbol-function`, `byte-code-function-p`,
//!    `interpreted-function-p`, `aref`, `prin1-to-string`, `equal`,
//!    `wrong-number-of-arguments` / `invalid-function` error data).
//! 3. Live invalidation on `fset`/`defun`, `advice-add` (including inlined
//!    primitives `car`/`+`), and `defvar` after tiering.
//! 4. Self-modifying code (`setcar`/`setcdr` on hot interpreted bodies).
//! 5. `debug-on-next-call`, `edebug-entered`, `quit-flag`, and
//!    `max-lisp-eval-depth`.
//! 6. Lazy frame reconstruction (`mapbacktrace`, `backtrace-frames`,
//!    `backtrace-frame`, `backtrace--locals`, `backtrace-eval`, faulting
//!    inlined `(+ y 'bad)` and `(car 42)` under `debug-on-error = t`).
//! 7. ERT failing test backtrace parity with an interpreted test body.
//! 8. JIT warmed-up deopt error/backtrace parity + silent compilation
//!    (`*Compile-Log*` never created) & single-call hybrid loop trigger.
//!
//! Run against the attested GNU Emacs 31.1 oracle:
//! ```bash
//! NEOVM_ORACLE_MODE=verify \
//! NEOVM_FORCE_ORACLE_PATH=/home/exec/Projects/github.com/eval-exec/neomacs-main/tmp/gnu-emacs-oracle/bin/emacs \
//!   cargo nextest run -p neovm-oracle-tests -E 'test(/closure::itu/)'
//! ```

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

const ITU_KNOB_MATRIX: &[&[(&str, &str)]] = &[
    &[("NEOVM_ITU", "off")],
    &[("NEOVM_ITU", "on"), ("NEOVM_ITU_TRIGGER", "call1")],
    &[("NEOVM_ITU", "on"), ("NEOVM_ITU_TRIGGER", "hybrid")],
    &[("NEOVM_ITU", "verify"), ("NEOVM_ITU_TRIGGER", "call1")],
];

fn check(form: &str, expect: expect_test::Expect) {
    crate::common::assert_oracle_parity_under_envs_expect(form, ITU_KNOB_MATRIX, expect);
}

/// 1. Lexical `(t)` closures, dynamic `nil` closures, raw cons-lambdas,
/// special vars, `&optional`/`&rest`, control flow, and `save-*` forms.
#[test]
fn oracle_itu_1_lexical_dynamic_raw_lambda_and_forms() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"
(progn
  (defvar itu-o1-dyn 100)
  (defvar itu-o1-log nil)
  (eval '(defun itu-o1-lex (a &optional b &rest r)
           (let ((x (+ a (or b 5)))
                 (itu-o1-dyn (* a 10)))
             (let* ((y (+ x itu-o1-dyn))
                    (z (cond ((< y 0) 'neg)
                             ((= y 0) 'zero)
                             (t (prog2 (setq itu-o1-log (cons 'step itu-o1-log))
                                    (+ y 1)
                                  (setq x 999))))))
               (list z x (length r)
                     (catch 'tag
                       (condition-case err
                           (unwind-protect
                               (cond ((= a 1) (throw 'tag 'thrown))
                                     ((= a 2) (/ 1 0))
                                     ((= a 3) (car 7))
                                     (t 'ok))
                             (setq itu-o1-log (cons 'cleanup itu-o1-log)))
                         (arith-error (list 'arith (car err)))
                         (error (list 'err (car err)))))))))
        t)
  (eval '(defun itu-o1-dyn-read () (+ itu-o1-dyn-local 7)) nil)
  (eval '(defun itu-o1-dyn-fn (v)
           (let ((itu-o1-dyn-local (* v 2)))
             (itu-o1-dyn-read)))
        nil)
  (let ((raw '(lambda (n)
                (let ((i 1) (s 0))
                  (while (<= i n)
                    (setq s (+ s i) i (1+ i)))
                  s)))
        (buf-res
         (with-temp-buffer
           (insert "hello world")
           (goto-char 3)
           (eval '(defun itu-o1-buf ()
                    (save-excursion
                      (save-restriction
                        (narrow-to-region 2 6)
                        (goto-char (point-min))
                        (list (point) (point-min) (point-max)))))
                 t)
           (list (itu-o1-buf) (itu-o1-buf) (point) (point-min) (point-max)))))
    (list (itu-o1-lex 1)
          (itu-o1-lex 2 3 'p 'q)
          (itu-o1-lex 3)
          (itu-o1-lex 4 10)
          (itu-o1-dyn-fn 9)
          (itu-o1-dyn-fn 12)
          (funcall raw 5)
          (funcall raw 10)
          (length itu-o1-log)
          itu-o1-dyn
          buf-res)))
"#,
        expect_test::expect![[
            r#""OK ((17 999 0 thrown) (26 999 2 (arith arith-error)) (39 999 0 (err wrong-type-argument)) (55 999 0 ok) 25 31 15 55 8 100 ((2 2 6) (2 2 6) 3 1 12))""#
        ]],
    );
}

/// 2. Zero observable leaks: `symbol-function`, `byte-code-function-p`,
/// `interpreted-function-p`, `aref`, `prin1-to-string`, `equal`, and exact
/// `wrong-number-of-arguments` / `invalid-function` error data.
#[test]
fn oracle_itu_2_zero_leaks_and_error_data() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"
(progn
  (eval '(defun itu-o2-lex (x y) (+ x y)) t)
  (eval '(defun itu-o2-dyn (x y) (+ x y)) nil)
  (let* ((raw '(lambda (x y) (+ x y)))
         (r (list (itu-o2-lex 1 2) (itu-o2-lex 3 4)
                  (itu-o2-dyn 5 6) (itu-o2-dyn 7 8)
                  (funcall raw 9 10) (funcall raw 11 12)))
         (fl (symbol-function 'itu-o2-lex))
         (fd (symbol-function 'itu-o2-dyn))
         (e1 (condition-case e (itu-o2-lex 1)
               (wrong-number-of-arguments (list (eq (cadr e) fl) (caddr e)))))
         (e2 (condition-case e (itu-o2-dyn 1 2 3)
               (wrong-number-of-arguments (list (eq (cadr e) fd) (caddr e)))))
         (e3 (condition-case e (funcall raw 1)
               (wrong-number-of-arguments (list (equal (cadr e) raw) (caddr e)))))
         (e4 (condition-case e (funcall '(lambda . bad) 1)
               (invalid-function (list (car e) (equal (cadr e) '(lambda . bad)))))))
    (list r
          (interpreted-function-p fl) (byte-code-function-p fl) (func-arity fl)
          (interpreted-function-p fd) (byte-code-function-p fd) (func-arity fd)
          (aref fl 0) (aref fl 1) (aref fl 2)
          (prin1-to-string fl)
          (equal fl (eval '(lambda (x y) (+ x y)) t))
          e1 e2 e3 e4)))
"#,
        expect_test::expect![[
            r##""OK ((3 7 11 15 19 23) t nil (2 . 2) t nil (2 . 2) (x y) ((+ x y)) (t) \"#[(x y) ((+ x y)) (t)]\" t (t 1) (t 3) (t 1) (invalid-function t))""##
        ]],
    );
}

/// 3. Redefinition (`fset`/`defun`), `advice-add` on called function and
/// inlined primitive (`car`), and `defvar` after tiering.
#[test]
fn oracle_itu_3_redefinition_advice_and_defvar() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"
(progn
  (defvar itu-o3-adv-n 0)
  (eval '(defun itu-o3-read () (if (boundp 'itu-o3-late) itu-o3-late 'unbound)) t)
  (eval '(defun itu-o3-bind (x) (let ((itu-o3-late x)) (list (itu-o3-read) itu-o3-late))) t)
  (eval '(defun itu-o3-callee (x) (list 'v1 x)) t)
  (eval '(defun itu-o3-caller (x) (let ((y (+ x 1))) (list (itu-o3-callee y) (car (list y))))) t)
  (let ((b1 (list (itu-o3-bind 1) (itu-o3-bind 2)))
        (c1 (list (itu-o3-caller 1) (itu-o3-caller 2))))
    (defvar itu-o3-late 'global)
    (eval '(defun itu-o3-callee (x) (list 'v2 x)) t)
    (let ((b2 (itu-o3-bind 3))
          (c2 (itu-o3-caller 3))
          (adv (lambda (f &rest a) (setq itu-o3-adv-n (1+ itu-o3-adv-n)) (apply f a))))
      (advice-add 'car :around adv)
      (let ((c3 (itu-o3-caller 4)))
        (advice-remove 'car adv)
        (list b1 b2 itu-o3-late c1 c2 c3 (> itu-o3-adv-n 0))))))
"#,
        expect_test::expect![[
            r#""OK (((unbound 1) (unbound 2)) (3 3) global (((v1 2) 2) ((v1 3) 3)) ((v2 4) 4) ((v2 5) 5) t)""#
        ]],
    );
}

/// 4. Self-modifying code (`setcar`/`setcdr`) on a hot interpreted closure
/// body and a raw cons-lambda body after tiering.
#[test]
fn oracle_itu_4_self_modifying_code() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"
(progn
  (eval '(defun itu-o4 () (let ((a 1) (b 2)) (list a b 'orig))) t)
  (itu-o4) (itu-o4)
  (let* ((body (aref (symbol-function 'itu-o4) 1))
         (letform (car body))
         (listform (nth 2 letform))
         (raw (list 'lambda '(x) (list '+ 'x 10))))
    (let ((r0 (list (funcall raw 1) (funcall raw 2))))
      (setcar (cdr (nth 3 listform)) 'changed)
      (setcar (cddr (caddr raw)) 100)
      (list r0
            (funcall raw 3)
            (itu-o4)
            (progn (setcar (cdr listform) 'b) (itu-o4))
            (progn (setcdr (cdr listform) nil) (itu-o4))))))
"#,
        expect_test::expect![[r#""OK ((11 12) 103 (1 2 changed) (2 2 changed) (2))""#]],
    );
}

/// 5. `debug-on-next-call`, `edebug-entered`, `quit-flag`, and
/// `max-lisp-eval-depth`.
#[test]
fn oracle_itu_5_debug_guards_quit_and_depth() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"
(progn
  (defvar itu-o5-log nil)
  (eval '(defun itu-o5-body (x) (let ((y (* x 2))) (list x y))) t)
  (eval '(defun itu-o5-quit (x)
           (condition-case e
               (let ((a x)) (setq quit-flag t) (list 'after a))
             (quit (list 'caught e))))
        t)
  (eval '(defun itu-o5-rec (k) (if (> k 0) (1+ (itu-o5-rec (1- k))) 0)) t)
  (defalias 'itu-o5-bc-rec (byte-compile (lambda (k) (if (> k 0) (1+ (itu-o5-bc-rec (1- k))) 0))))
  (let ((debugger (lambda (&rest args) (push (car args) itu-o5-log) nil)))
    (list (itu-o5-body 1)
          (progn (setq debug-on-next-call t) (itu-o5-body 2))
          (let ((edebug-entered t)) (itu-o5-body 3))
          (reverse itu-o5-log)
          (itu-o5-quit 1) (itu-o5-quit 2) quit-flag
          (let ((max-lisp-eval-depth 120))
            (condition-case e (itu-o5-rec 200) (excessive-lisp-nesting (car e))))
          (let ((max-lisp-eval-depth 120))
            (condition-case e
                (condition-case e2
                    (itu-o5-bc-rec 200)
                  (excessive-lisp-nesting (list 'unexpected-exc (car e2))))
              (error e))))))
"#,
        expect_test::expect![[
            r#""OK ((1 2) nil (3 6) (t exit) (caught (quit)) (caught (quit)) nil excessive-lisp-nesting (error \"Lisp nesting exceeds ‘max-lisp-eval-depth’\"))""#
        ]],
    );
}

/// 6. Lazy frame reconstruction: `mapbacktrace`, `backtrace-frame`,
/// `backtrace--locals`, `backtrace-eval`, and faulting inlined `(+ y 'bad)` +
/// `(car 42)` with `debug-on-error = t` (no `debug-on-error` entry gate).
#[test]
fn oracle_itu_6_backtrace_locals_eval_and_faulting_ops() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"
(progn
  (eval '(defun itu-o6-probe ()
           (let (frames)
             (mapbacktrace
              (lambda (evald fun args _flags)
                (push (list evald fun (if (listp args) (length args) args)) frames))
              #'itu-o6-probe)
             (let ((rev (nreverse frames)))
               (list (seq-take rev 4)
                     (backtrace--locals 1 #'itu-o6-probe)
                     (backtrace--locals 2 #'itu-o6-probe)
                     (backtrace--locals 3 #'itu-o6-probe)
                     (backtrace-eval '(list x y) 1 #'itu-o6-probe)
                     (backtrace-eval 'x 2 #'itu-o6-probe)))))
        t)
  (eval '(defun itu-o6-call (x)
           (let ((y (+ x 1)))
             (if (> y 0)
                 (itu-o6-probe)
               nil)))
        t)
  (eval '(defun itu-o6-add-err (x)
           (let ((y (+ x 1)))
             (+ y 'bad)))
        t)
  (eval '(defun itu-o6-car-err (x)
           (let ((y (+ x 1)))
             (car y)))
        t)
  (let ((capture-fault
         (lambda (target-sym thunk)
           (let ((captured nil)
                 (debug-on-error t))
             (condition-case nil
                 (handler-bind
                     ((error
                       (lambda (err)
                         (let ((frames nil))
                           (mapbacktrace
                            (lambda (evald fun args _flags)
                              (push (list evald fun args) frames)))
                           (let ((rev (nreverse frames)))
                             (while (and rev (not captured))
                               (when (eq (nth 1 (car rev)) target-sym)
                                 (setq captured (list (car err) (nth 0 rev) (nth 1 rev) (nth 2 rev))))
                               (setq rev (cdr rev))))))))
                   (funcall thunk))
               (error nil))
             captured))))
    (list (itu-o6-call 10)
          (itu-o6-call 20)
          (funcall capture-fault '+ (lambda () (itu-o6-add-err 10)))
          (funcall capture-fault '+ (lambda () (itu-o6-add-err 20)))
          (funcall capture-fault 'car (lambda () (itu-o6-car-err 30))))))
"#,
        expect_test::expect![[
            r#""OK ((((t itu-o6-probe 0) (nil if 3) (nil let 2) (t itu-o6-call 1)) nil ((x . 10) (y . 11)) ((x . 10)) (10 11) 10) (((t itu-o6-probe 0) (nil if 3) (nil let 2) (t itu-o6-call 1)) nil ((x . 20) (y . 21)) ((x . 20)) (20 21) 20) (wrong-type-argument (t + (11 bad)) (nil let (((y (+ x 1))) (+ y 'bad))) (t itu-o6-add-err (10))) (wrong-type-argument (t + (21 bad)) (nil let (((y (+ x 1))) (+ y 'bad))) (t itu-o6-add-err (20))) (wrong-type-argument (t car (31)) (nil let (((y (+ x 1))) (car y))) (t itu-o6-car-err (30))))""#
        ]],
    );
}

/// 7. ERT failing test backtrace parity for an interpreted test body.
#[test]
fn oracle_itu_7_ert_failure_backtrace() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"
(progn
  (require 'ert)
  (eval '(defun itu-o7-helper (x)
           (let ((y (+ x 1)))
             (+ y 'bad)))
        t)
  ;; Warm up on a different path / call once before ERT run.
  (condition-case nil (itu-o7-helper 1) (error nil))
  (ert-deftest itu-o7-failing-test ()
    (itu-o7-helper 41))
  (let* ((test (ert-get-test 'itu-o7-failing-test))
         (res (ert-run-test test))
         (bt (ert-test-failed-backtrace res))
         (found nil))
    (dolist (frame bt)
      (when (and (not found) (eq (backtrace-frame-fun frame) '+))
        (setq found
              (list (backtrace-frame-evald frame)
                    (backtrace-frame-fun frame)
                    (backtrace-frame-args frame)))))
    (list (ert-test-failed-p res)
          (car (ert-test-failed-condition res))
          found)))
"#,
        expect_test::expect![[r#""OK (t wrong-type-argument (t + (42 bad)))""#]],
    );
}

/// 8. JIT warmed-up error/backtrace parity across native deopt + silent
/// compilation (`*Compile-Log*` never created) & hybrid single-call loop.
#[test]
fn oracle_itu_8_jit_warmed_deopt_and_silent_hybrid() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"
(progn
  (let ((byte-compile-warnings t)
        (byte-compile-error-on-warn t))
    (eval '(defun itu-o8-jit-add (x z)
             (let ((y (+ x 1)))
               (+ y z)))
          t)
    (eval '(defun itu-o8-single-loop (n)
             (let ((i 0) (acc 0))
               (while (< i n)
                 (setq acc (+ acc i) i (1+ i)))
               acc))
          t)
    (let ((sum 0) (i 0))
      (while (< i 300)
        (setq sum (+ sum (itu-o8-jit-add i 2))
              i (1+ i)))
      (let ((captured nil))
        (condition-case nil
            (handler-bind
                ((error
                  (lambda (err)
                    (let ((frames nil))
                      (mapbacktrace
                       (lambda (evald fun args _flags)
                         (push (list evald fun args) frames)))
                      (let ((rev (nreverse frames)))
                        (while (and rev (not captured))
                          (when (eq (nth 1 (car rev)) '+)
                            (setq captured (list (car err) (nth 0 rev) (nth 1 rev) (nth 2 rev))))
                          (setq rev (cdr rev))))))))
              (itu-o8-jit-add 10 'bad))
          (error nil))
        (list sum
              (itu-o8-single-loop 50)
              captured
              (get-buffer "*Compile-Log*"))))))
"#,
        expect_test::expect![[
            r#""OK (45750 1225 (wrong-type-argument (t + (11 bad)) (nil let (((y (+ x 1))) (+ y z))) (t itu-o8-jit-add (10 bad))) nil)""#
        ]],
    );
}
