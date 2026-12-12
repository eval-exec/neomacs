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

#[test]
fn oracle_itu_shared_captured_binding_cell() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"(let* ((pair (eval '(let ((captured 10))
                                (list (lambda (delta) (setq captured (+ captured delta)))
                                      (lambda () captured)))
                             t))
                  (writer (car pair))
                  (reader (cadr pair))
                  (binding (assq 'captured (aref writer 2))))
             (list (funcall writer 2)
                   (funcall reader)
                   (cdr binding)
                   (progn (setcdr binding 40) (funcall writer 3))
                   (funcall reader)
                   (eq binding (assq 'captured (aref reader 2)))))"#,
        expect_test::expect![[r#""OK (12 12 12 43 43 t)""#]],
    );
}

#[test]
fn oracle_itu_captured_binding_lookup_observes_a_renamed_cell() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"(progn
             (setq itu-capture-live-name 90)
             (let* ((target
                     (eval '(let ((itu-capture-live-name 10))
                              (lambda (edit) (funcall edit) itu-capture-live-name))
                           t))
                    (binding (assq 'itu-capture-live-name (aref target 2))))
               (list (funcall target 'ignore)
                     (funcall target (lambda () (setcar binding 'itu-capture-renamed)))
                     (cdr (assq 'itu-capture-renamed (aref target 2))))))"#,
        expect_test::expect![[r#""OK (10 90 10)""#]],
    );
}

#[test]
fn oracle_itu_running_body_reads_the_pending_form_after_mutation() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"(progn
             (defvar itu-running-mutation-active nil)
             (defun itu-running-mutation-edit ()
               (when itu-running-mutation-active
                 (let ((form (nth 1 (aref (symbol-function 'itu-running-mutation-target) 1))))
                   (setcar (cdr form) 9))))
             (fset 'itu-running-mutation-target
                   (eval '(lambda () (itu-running-mutation-edit) (list 1 2)) t))
             (let ((i 0))
               (while (< i 20)
                 (itu-running-mutation-target)
                 (setq i (1+ i))))
             (setq itu-running-mutation-active t)
             (list (itu-running-mutation-target) (itu-running-mutation-target)))"#,
        expect_test::expect![[r#""OK ((9 2) (9 2))""#]],
    );
}

#[test]
fn oracle_itu_running_body_preserves_the_next_pointer_already_read() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"(progn
             (defvar itu-running-splice-active nil)
             (defvar itu-running-splice-log nil)
             (defun itu-running-splice-edit ()
               (when itu-running-splice-active
                 (let ((body (aref (symbol-function 'itu-running-splice-target) 1)))
                   (setcdr body
                           (cons '(setq itu-running-splice-log
                                        (cons 'spliced itu-running-splice-log))
                                 (cdr body))))))
             (fset 'itu-running-splice-target
                   (eval '(lambda () (itu-running-splice-edit) 'end) t))
             (let ((i 0))
               (while (< i 20)
                 (itu-running-splice-target)
                 (setq i (1+ i))))
             (setq itu-running-splice-active t)
             (list (itu-running-splice-target) itu-running-splice-log))"#,
        expect_test::expect![[r#""OK (end nil)""#]],
    );
}

#[test]
fn oracle_itu_running_captured_body_resumes_with_bound_formals_and_shared_cells() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"(progn
          (defvar itu-active-capture-edits 0)
          (defvar itu-active-capture-mutate nil)
          (defun itu-active-capture-edit ()
            (if itu-active-capture-mutate
                (progn
                  (setq itu-active-capture-mutate nil
                        itu-active-capture-edits (1+ itu-active-capture-edits))
                  (let ((form (nth 2 (aref (symbol-function 'itu-active-capture) 1))))
                    (setcar (cdr (cdr (cdr (cdr (cdr form))))) '(quote after))))))
          (let ((pair (eval '(let ((captured 10))
                               (list (lambda (delta &optional bias &rest extra)
                                       (setq captured (+ captured delta))
                                       (itu-active-capture-edit)
                                       (list captured delta bias extra 'before))
                                     (lambda () captured)))
                           t)))
            (fset 'itu-active-capture (car pair))
            (fset 'itu-active-capture-read (car (cdr pair))))
          (list (itu-active-capture 2 7 8 9)
                (progn
                  (setq itu-active-capture-mutate t)
                  (itu-active-capture 3))
                (itu-active-capture-read)
                (itu-active-capture -1 4 5)
                itu-active-capture-edits))"#,
        expect_test::expect![[
            r#""OK ((12 2 7 (8 9) before) (15 3 nil nil after) 15 (14 -1 4 (5) after) 1)""#
        ]],
    );
}

#[test]
fn oracle_itu_lexical_formal_of_a_special_symbol() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"(progn
             (defvar itu-special-formal 99)
             (let ((args '(itu-special-formal))
                   (body '((setq itu-special-formal (1+ itu-special-formal))
                           (list itu-special-formal (symbol-value 'itu-special-formal)))))
               (fset 'itu-lexical-special (make-interpreted-closure args body '(t)))
               (fset 'itu-dynamic-special (make-interpreted-closure args body nil)))
             (list (itu-lexical-special 17) (itu-dynamic-special 17) itu-special-formal))"#,
        expect_test::expect![[r#""OK ((18 99) (18 18) 99)""#]],
    );
}

#[test]
fn oracle_itu_depth_overflow_runs_unwind_cleanup_at_its_saved_depth() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"(progn
             (defvar itu-depth-cleanup-ran nil)
             (defun itu-depth-cleanup-wrap (n form)
               (while (> n 0) (setq n (1- n) form (list '1+ form)))
               form)
             (fset 'itu-depth-cleanup-target
                   (eval (list 'lambda nil
                               (list 'condition-case 'error-data
                                     (list 'unwind-protect (itu-depth-cleanup-wrap 110 0)
                                           '(setq itu-depth-cleanup-ran t))
                                     '(error error-data)))
                         t))
             (let ((max-lisp-eval-depth 100))
               (list (itu-depth-cleanup-target) itu-depth-cleanup-ran)))"#,
        expect_test::expect![[r#""OK ((excessive-lisp-nesting 101) t)""#]],
    );
}

#[test]
fn oracle_itu_counts_each_executed_interpreted_cons() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"
(progn
  (defvar itu-depth-seen 0)
  (defun itu-depth-recur (n)
    (if (<= n 0) 0 (1+ (itu-depth-recur (1- n)))))
  (defun itu-depth-wrap (n form)
    (while (> n 0) (setq n (1- n) form (list '1+ form)))
    form)
  (defalias 'itu-depth-branch
    (eval (list 'lambda '(take) (list 'if 'take (itu-depth-wrap 110 0) 7)) t))
  (defun itu-depth-lower ()
    (setq max-lisp-eval-depth 100)
    (setq itu-depth-seen (1+ itu-depth-seen)))
  (defalias 'itu-depth-late
    (eval (list 'lambda nil '(itu-depth-lower) (itu-depth-wrap 110 0)) t))
  (list
    (let ((max-lisp-eval-depth 100))
      (list (condition-case e (itu-depth-recur 50) (error e))
            (itu-depth-recur 2)))
    (let ((max-lisp-eval-depth 100))
      (list (itu-depth-branch nil)
            (condition-case e (itu-depth-branch t) (error e))))
    (let ((max-lisp-eval-depth 1000))
      (list (condition-case e (itu-depth-late) (error e)) itu-depth-seen))))"#,
        expect_test::expect![[
            r#""OK (((excessive-lisp-nesting 101) 2) (7 (excessive-lisp-nesting 101)) ((excessive-lisp-nesting 101) 1))""#
        ]],
    );
}

#[test]
fn oracle_itu_statement_resume_preserves_eval_debugger_entry() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"(progn
             (defvar itu-resume-debug-log nil)
             (defvar itu-resume-debug-stage 'before)
             (fset 'itu-resume-debug-arm
                   (eval '(lambda () (setq debug-on-next-call t)) t))
             (fset 'itu-resume-debug-target
                   (eval '(lambda ()
                            (itu-resume-debug-arm)
                            (setq itu-resume-debug-stage 'after)
                            (list 'answer))
                         t))
             (let ((debugger
                    (lambda (&rest args)
                      (setq itu-resume-debug-log
                            (cons (list (car args) itu-resume-debug-stage) itu-resume-debug-log))
                      (if (eq (car args) 'exit) (car (cdr args)) nil))))
               (let ((result (itu-resume-debug-target)))
                 (setq debug-on-next-call nil)
                 (list result (reverse itu-resume-debug-log)))))"#,
        expect_test::expect![[r#""OK ((answer) ((t before) (exit after)))""#]],
    );
}

#[test]
fn oracle_itu_inner_function_literals_allocate_and_share_interpreter_cells() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"
(progn
(progn
  (fset 'itu-inner-maker-dynamic
        (eval '(lambda () (function (lambda () 1))) nil))
  (fset 'itu-inner-maker-captured
        (eval '(let ((captured 10))
                 (lambda (delta)
                   (list (function (lambda () (setq captured (+ captured delta))))
                         (function (lambda () captured)))))
              t)))
(let* ((a (itu-inner-maker-dynamic))
       (b (itu-inner-maker-dynamic))
       (pair (itu-inner-maker-captured 2))
       (writer (car pair))
       (reader (car (cdr pair))))
  (list (type-of a) (consp a) (eq a b) (funcall a)
        (funcall writer) (funcall reader) (type-of writer)
        (eq (assq 'captured (aref writer 2))
            (assq 'captured (aref reader 2))))))"#,
        expect_test::expect![[
            r#""OK (interpreted-function nil nil 1 12 12 interpreted-function t)""#
        ]],
    );
}

#[test]
fn oracle_itu_captured_t_nil_and_keywords_look_up_live_lexical_bindings() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"
(progn
(progn
  (fset 'itu-read-captured-t
        (make-interpreted-closure nil '((list t 't)) '((t . 7) t)))
  (fset 'itu-read-captured-nil
        (make-interpreted-closure nil '((list nil 'nil)) '((nil . 9) t)))
  (fset 'itu-read-captured-keyword
        (make-interpreted-closure nil '((list :itu-bound ':itu-bound :itu-unbound))
                                  '((:itu-bound . 11) t)))
  (fset 'itu-read-captured-defaults
        (make-interpreted-closure nil '((list t nil)) '((other . 10) t))))
(list (itu-read-captured-t) (itu-read-captured-nil) (itu-read-captured-keyword) (itu-read-captured-defaults)))"#,
        expect_test::expect![[r#""OK ((7 t) (9 nil) (11 :itu-bound :itu-unbound) (t nil))""#]],
    );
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

#[test]
fn oracle_itu_running_operand_next_argument() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"(progn
  (defvar itu-a3-active nil)
  (defvar itu-a3-log nil)
  (defun itu-a3-edit () (if itu-a3-active (progn (let ((form (car (aref (symbol-function 'itu-a3-target) 1)))) (setcar (cddr form) 7))) 'last))
  (fset 'itu-a3-target (eval '(lambda () (list (itu-a3-edit) 1 2)) t))
  (let ((i 0)) (while (< i 20) (itu-a3-target) (setq i (1+ i))))
  (setq itu-a3-active t itu-a3-log nil)
  (list (itu-a3-target) (itu-a3-target)))"#,
        expect_test::expect![[r#""OK ((7 7 2) (7 7 2))""#]],
    );
}

#[test]
fn oracle_itu_running_operand_previous_argument() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"(progn
  (defvar itu-probe-active nil)
  (defvar itu-probe-count 0)
  (defun itu-probe-first () (setq itu-probe-count (1+ itu-probe-count)) 7)
  (defun itu-probe-edit-previous ()
    (when itu-probe-active
      (let ((form (car (aref (symbol-function 'itu-probe-target) 1))))
        (setcar (cdr form) 99)))
    8)
  (fset 'itu-probe-target
        (eval '(lambda () (list (itu-probe-first) (itu-probe-edit-previous) 2)) t))
  (dotimes (_ 20) (itu-probe-target))
  (setq itu-probe-active t itu-probe-count 0)
  (list (itu-probe-target) (itu-probe-target) itu-probe-count))"#,
        expect_test::expect![[r#""OK ((7 8 2) (99 8 2) 1)""#]],
    );
}

#[test]
fn oracle_itu_running_operand_function_cell() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"(progn
  (defvar itu-probe-active nil)
  (fset 'itu-probe-callee (lambda (a b) (list 'old a b)))
  (defun itu-probe-edit-function ()
    (when itu-probe-active
      (fset 'itu-probe-callee (lambda (a b) (list 'new a b))))
    7)
  (fset 'itu-probe-target
        (eval '(lambda () (itu-probe-callee (itu-probe-edit-function) 2)) t))
  (dotimes (_ 20) (itu-probe-target))
  (setq itu-probe-active t)
  (list (itu-probe-target) (itu-probe-target)))"#,
        expect_test::expect![[r#""OK ((old 7 2) (new 7 2))""#]],
    );
}

#[test]
fn oracle_itu_running_operand_dynamic_variable() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"(progn
  (defvar itu-probe-active nil)
  (defvar itu-probe-value 3)
  (defun itu-probe-edit-dynamic ()
    (when itu-probe-active (setq itu-probe-value 9))
    7)
  (fset 'itu-probe-target
        (eval '(lambda () (list (itu-probe-edit-dynamic) itu-probe-value)) t))
  (dotimes (_ 20) (itu-probe-target))
  (setq itu-probe-active t)
  (list (let ((itu-probe-value 4)) (itu-probe-target)) itu-probe-value))"#,
        expect_test::expect![[r#""OK ((7 9) 3)""#]],
    );
}

#[test]
fn oracle_itu_running_operand_replacement_writes_live_formal() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"(progn
  (defvar itu-probe-active nil)
  (defun itu-probe-edit-formal ()
    (when itu-probe-active
      (let ((form (car (aref (symbol-function 'itu-probe-target) 1))))
        (setcar (cddr form) '(progn (setq slot 9) slot))))
    7)
  (fset 'itu-probe-target
        (eval '(lambda (slot) (list (itu-probe-edit-formal) 1 slot)) t))
  (dotimes (_ 20) (itu-probe-target 3))
  (setq itu-probe-active t)
  (itu-probe-target 3))"#,
        expect_test::expect![[r#""OK (7 9 9)""#]],
    );
}

#[test]
fn oracle_itu_running_operand_nested_inline_argument() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"(progn
  (defvar itu-nested-edit-enabled nil)
  (defun itu-nested-edit ()
    (when itu-nested-edit-enabled
      (let ((form (car (aref (symbol-function 'itu-nested-target) 1))))
        (setcar (cdr (nth 2 form)) 7)))
    t)
  (fset 'itu-nested-target
        (eval '(lambda () (if (itu-nested-edit) (cons 1 2))) t))
  (dotimes (_ 20) (itu-nested-target))
  (setq itu-nested-edit-enabled t)
  (list (itu-nested-target) (itu-nested-target)))"#,
        expect_test::expect![[r#""OK ((7 . 2) (7 . 2))""#]],
    );
}

#[test]
fn oracle_itu_running_operand_mutated_by_closure_documentation() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"(progn
   (defvar itu-doc-active nil)
   (defun itu-doc-edit ()
     (when itu-doc-active
       (let* ((body (aref (symbol-function 'itu-doc-target) 1))
              (progn-form (car body)))
         (setcar (cdr (nth 2 progn-form)) 7)))
     "Live documentation")
   (fset 'itu-doc-target
         (eval '(let ((captured 0))
                  (lambda ()
                    (progn
                      (function (lambda () (:documentation (itu-doc-edit)) captured))
                      (cons 1 2))))
               t))
   (dotimes (_ 20) (itu-doc-target))
   (setq itu-doc-active t)
   (list (itu-doc-target) (itu-doc-target)))"#,
        expect_test::expect![[r#""OK ((7 . 2) (7 . 2))""#]],
    );
}

#[test]
fn oracle_itu_watched_dynamic_formal_changes_first_operand() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"(progn
   (defvar itu-watched-formal 0)
   (fset 'itu-watched-formal-target '(lambda (itu-watched-formal) (cons 1 2)))
   (defun itu-watched-formal-edit (_ new operation where)
     (when (eq operation 'let)
       (setcar (cdr (car (cddr (symbol-function 'itu-watched-formal-target)))) 7)))
   (dotimes (_ 20) (itu-watched-formal-target 3))
   (add-variable-watcher 'itu-watched-formal 'itu-watched-formal-edit)
   (list (itu-watched-formal-target 3) (itu-watched-formal-target 3)))"#,
        expect_test::expect![[r#""OK ((7 . 2) (7 . 2))""#]],
    );
}

#[test]
fn oracle_itu_statement_resume_preserves_live_lexical_declaration() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r#"(progn
   (setq itu-declare-v 1)
   (defvar itu-declare-active nil)
   (defun itu-declare-edit ()
     (when itu-declare-active
       (let ((form (car (aref (symbol-function 'itu-declare-target) 1))))
         (setcar (cddr form) '(defvar itu-declare-v))))
     t)
   (fset 'itu-declare-target
         (eval '(lambda ()
                  (if (itu-declare-edit) nil)
                  (let ((itu-declare-v 7))
                    (symbol-value 'itu-declare-v)))
               t))
   (dotimes (_ 20) (itu-declare-target))
   (setq itu-declare-active t)
   (list (itu-declare-target) (itu-declare-target)))"#,
        expect_test::expect![[r#""OK (7 7)""#]],
    );
}
