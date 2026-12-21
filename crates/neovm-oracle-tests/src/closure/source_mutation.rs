//! Self-modifying interpreted code: GNU Emacs 31.1 frozen/live load order.
//!
//! Reference: a360712c9d272d950d8d8255ef74570f7e90b7d9, src/eval.c
//! Fand/For 344-384; Fif/Fcond 386-431; Fprogn/Fprog1/Fsetq 433-505;
//! FletX/Flet/Fwhile 1076-1220; Fcatch 1351-1364;
//! Funwind_protect/internal_lisp_condition_case 1484-1686;
//! eval_sub 2634-2691 and apply_lambda 3315-3333.
//! Every pointer loaded before child evaluation stays frozen; reads after
//! that evaluation must observe mutations. ITU is off in every test arm.
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;
const MODES: &[&[(&str, &str)]] = &[
    &[("NEOVM_ITU", "off"), ("NEOVM_JIT", "off")],
    &[("NEOVM_ITU", "off"), ("NEOVM_JIT", "on")],
];

fn check_named(form: &str, _target: &str, expected: expect_test::Expect) {
    crate::common::assert_oracle_parity_under_envs_expect(form, MODES, expected);
}

#[test]
fn oracle_source_mutation_running_next_body() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (let ((form (nth 1 (aref (symbol-function 'source-mutation-target) 1)))) (setcar (cdr form) 9))) 'last))

  (fset 'source-mutation-target (eval '(lambda () (source-mutation-edit) (list 1 2)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (list (source-mutation-target) (source-mutation-target)))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK ((9 2) (9 2))""###]],
    );
}

#[test]
fn oracle_source_mutation_running_next_argument() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (let ((form (car (aref (symbol-function 'source-mutation-target) 1)))) (setcar (cddr form) 7))) 'last))

  (fset 'source-mutation-target (eval '(lambda () (list (source-mutation-edit) 1 2)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (list (source-mutation-target) (source-mutation-target)))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK ((7 7 2) (7 7 2))""###]],
    );
}

#[test]
fn oracle_source_mutation_running_while_interior() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (let ((form (car (aref (symbol-function 'source-mutation-target) 1)))) (setcar (nthcdr 2 (nth 2 form)) '(setq r (cons 'new r))))) 'last))

  (fset 'source-mutation-target (eval '(lambda () (let ((i 0) (r nil)) (while (< i 3) (if (= i 0) (source-mutation-edit)) (setq r (cons 'old r)) (setq i (1+ i))) r)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK (old new old new old)""###]],
    );
}

#[test]
fn oracle_source_mutation_frozen_append_after_current() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (nconc (aref (symbol-function 'source-mutation-target) 1) (list '(setq source-mutation-log (cons 'appended source-mutation-log)))) 'last) 'last))

  (fset 'source-mutation-target (eval '(lambda () (source-mutation-edit)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (list (source-mutation-target) source-mutation-log (progn (setq source-mutation-active nil) (source-mutation-target)) source-mutation-log))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK (last nil (appended) (appended))""###]],
    );
}

#[test]
fn oracle_source_mutation_frozen_while_test() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (let ((form (car (aref (symbol-function 'source-mutation-target) 1)))) (setcar (cdr (nth 2 form)) '(< i 10)))) 'last))

  (fset 'source-mutation-target (eval '(lambda () (let ((i 0)) (while (< i 3) (if (= i 0) (source-mutation-edit)) (setq i (1+ i))) i)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (list (source-mutation-target) (source-mutation-target)))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK (3 10)""###]],
    );
}

#[test]
fn oracle_source_mutation_frozen_while_body_head() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (let ((form (car (aref (symbol-function 'source-mutation-target) 1)))) (setcdr (cdr (nth 2 form)) (list '(setq i (+ i 100)))))) 'last))

  (fset 'source-mutation-target (eval '(lambda () (let ((i 0)) (while (< i 3) (if (= i 0) (source-mutation-edit)) (setq i (1+ i))) i)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (list (source-mutation-target) (source-mutation-target)))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK (3 100)""###]],
    );
}

#[test]
fn oracle_source_mutation_frozen_splice_after_current() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (let ((body (aref (symbol-function 'source-mutation-target) 1))) (setcdr body (cons '(setq source-mutation-log (cons 'spliced source-mutation-log)) (cdr body)))) 1) 'last))

  (fset 'source-mutation-target (eval '(lambda () (source-mutation-edit) 'end) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (list (source-mutation-target) source-mutation-log))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK (end nil)""###]],
    );
}

#[test]
fn oracle_source_mutation_live_handler_body() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (let ((form (car (aref (symbol-function 'source-mutation-target) 1)))) (setcar (cdr (nth 3 form)) ''new-handler-body)) (error "x")) 'last))

  (fset 'source-mutation-target (eval '(lambda () (condition-case nil (source-mutation-edit) (error 'old-handler-body))) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK new-handler-body""###]],
    );
}

#[test]
fn oracle_source_mutation_frozen_handler_clause() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (let ((form (car (aref (symbol-function 'source-mutation-target) 1)))) (setcdr (cddr form) (list (list 'error ''new-clause)))) (error "x")) 'last))

  (fset 'source-mutation-target (eval '(lambda () (condition-case nil (source-mutation-edit) (error 'old-clause))) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK old-clause""###]],
    );
}

#[test]
fn oracle_source_mutation_frozen_cleanup_head() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (let ((form (car (aref (symbol-function 'source-mutation-target) 1)))) (setcdr (cdr form) (list '(setq source-mutation-log 'new-cleanup))))) 'last))

  (fset 'source-mutation-target (eval '(lambda () (unwind-protect (source-mutation-edit) (setq source-mutation-log 'old-cleanup))) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (progn (source-mutation-target) source-mutation-log))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK old-cleanup""###]],
    );
}

#[test]
fn oracle_source_mutation_watcher_next_body() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (let ((form (nth 1 (aref (symbol-function 'source-mutation-target) 1)))) (setcar (cdr form) 42))) 'last))
  (defvar source-mutation-watched 0) (add-variable-watcher 'source-mutation-watched (lambda (&rest ignored) (source-mutation-edit)))
  (fset 'source-mutation-target (eval '(lambda () (setq source-mutation-watched 1) (list 1 2)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK (42 2)""###]],
    );
}

#[test]
fn oracle_source_mutation_callee_frozen_before_argument_zero() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (fset 'source-mutation-callee (symbol-function 'source-mutation-new-callee)) 1) 'last))
  (defun source-mutation-callee (x) (list 'old x)) (defun source-mutation-new-callee (x) (list 'new x))
  (fset 'source-mutation-target (eval '(lambda () (source-mutation-callee (source-mutation-edit))) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (list (source-mutation-target) (source-mutation-target)))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK ((old 1) (new 1))""###]],
    );
}

#[test]
fn oracle_source_mutation_callee_void_before_argument_zero() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (fset 'source-mutation-missing #'identity) 5) 'last))
  (fmakunbound 'source-mutation-missing)
  (fset 'source-mutation-target (eval '(lambda () (condition-case e (source-mutation-missing (source-mutation-edit)) (error (list 'err (car e))))) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (list (source-mutation-target) (fboundp 'source-mutation-missing)))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK ((err void-function) nil)""###]],
    );
}

#[test]
fn oracle_source_mutation_running_special_declaration() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (eval '(defvar source-mutation-late 1) nil)) 'last))
  (set 'source-mutation-late 1)
  (fset 'source-mutation-target (eval '(lambda () (source-mutation-edit) (let ((source-mutation-late 99)) (symbol-value 'source-mutation-late))) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (list (source-mutation-target) (symbol-value 'source-mutation-late)))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK (99 1)""###]],
    );
}

#[test]
fn oracle_source_mutation_and_frozen_next() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcdr (cdr (car (aref (symbol-function 'source-mutation-target) 1))) (list ''new)) t) 'last))

  (fset 'source-mutation-target (eval '(lambda () (and (source-mutation-edit) 'old)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK old""###]],
    );
}

#[test]
fn oracle_source_mutation_and_live_next() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcar (cddr (car (aref (symbol-function 'source-mutation-target) 1))) ''new) t) 'last))

  (fset 'source-mutation-target (eval '(lambda () (and (source-mutation-edit) 'old)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK new""###]],
    );
}

#[test]
fn oracle_source_mutation_or_frozen_next() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcdr (cdr (car (aref (symbol-function 'source-mutation-target) 1))) (list ''new)) nil) 'last))

  (fset 'source-mutation-target (eval '(lambda () (or (source-mutation-edit) 'old)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK old""###]],
    );
}

#[test]
fn oracle_source_mutation_or_live_next() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcar (cddr (car (aref (symbol-function 'source-mutation-target) 1))) ''new) nil) 'last))

  (fset 'source-mutation-target (eval '(lambda () (or (source-mutation-edit) 'old)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK new""###]],
    );
}

#[test]
fn oracle_source_mutation_prog1_live_first() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcdr (cdr (car (aref (symbol-function 'source-mutation-target) 1))) (list '(setq source-mutation-log 'new))) 7) 'last))

  (fset 'source-mutation-target (eval '(lambda () (prog1 (source-mutation-edit) (setq source-mutation-log 'old))) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (list (source-mutation-target) source-mutation-log))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK (7 new)""###]],
    );
}

#[test]
fn oracle_source_mutation_prog1_frozen_body() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcdr (cddr (car (aref (symbol-function 'source-mutation-target) 1))) (list '(setq source-mutation-log 'new))) 1) 'last))

  (fset 'source-mutation-target (eval '(lambda () (prog1 7 (source-mutation-edit) (setq source-mutation-log 'old))) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (list (source-mutation-target) source-mutation-log))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK (7 old)""###]],
    );
}

#[test]
fn oracle_source_mutation_if_live_then() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcar (cddr (car (aref (symbol-function 'source-mutation-target) 1))) ''new) t) 'last))

  (fset 'source-mutation-target (eval '(lambda () (if (source-mutation-edit) 'old 'else)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK new""###]],
    );
}

#[test]
fn oracle_source_mutation_if_live_else() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcdr (cddr (car (aref (symbol-function 'source-mutation-target) 1))) (list ''new)) nil) 'last))

  (fset 'source-mutation-target (eval '(lambda () (if (source-mutation-edit) 'then 'old)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK new""###]],
    );
}

#[test]
fn oracle_source_mutation_cond_frozen_clause() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcar (cdr (car (aref (symbol-function 'source-mutation-target) 1))) (list t ''new)) t) 'last))

  (fset 'source-mutation-target (eval '(lambda () (cond ((source-mutation-edit) 'old))) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK old""###]],
    );
}

#[test]
fn oracle_source_mutation_cond_live_body() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcdr (cadr (car (aref (symbol-function 'source-mutation-target) 1))) (list ''new)) t) 'last))

  (fset 'source-mutation-target (eval '(lambda () (cond ((source-mutation-edit) 'old))) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK new""###]],
    );
}

#[test]
fn oracle_source_mutation_cond_live_next() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcdr (cdr (car (aref (symbol-function 'source-mutation-target) 1))) (list (list t ''new))) nil) 'last))

  (fset 'source-mutation-target (eval '(lambda () (cond ((source-mutation-edit) 'never) (t 'old))) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK new""###]],
    );
}

#[test]
fn oracle_source_mutation_setq_frozen_tail() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcdr (cddr (car (aref (symbol-function 'source-mutation-target) 1))) (list 'source-mutation-other ''new)) t) 'last))
  (defvar source-mutation-other nil)
  (fset 'source-mutation-target (eval '(lambda () (setq source-mutation-log (source-mutation-edit) source-mutation-other 'old) source-mutation-other) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK old""###]],
    );
}

#[test]
fn oracle_source_mutation_let_frozen_nvars() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (nconc (cadr (car (aref (symbol-function 'source-mutation-target) 1))) (list '(source-mutation-extra 2))) 7) 'last))

  (fset 'source-mutation-target (eval '(lambda () (let ((x (source-mutation-edit))) (list x (boundp 'source-mutation-extra)))) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK (7 nil)""###]],
    );
}

#[test]
fn oracle_source_mutation_let_live_binder() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcar (car (cadr (car (aref (symbol-function 'source-mutation-target) 1)))) 'source-mutation-renamed) 7) 'last))
  (set 'source-mutation-renamed 0)
  (fset 'source-mutation-target (eval '(lambda () (let ((x (source-mutation-edit))) (list (boundp 'x) source-mutation-renamed))) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK (nil 7)""###]],
    );
}

#[test]
fn oracle_source_mutation_let_live_body() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcdr (cdr (car (aref (symbol-function 'source-mutation-target) 1))) (list ''new)) 7) 'last))

  (fset 'source-mutation-target (eval '(lambda () (let ((x (source-mutation-edit))) 'old)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK new""###]],
    );
}

#[test]
fn oracle_source_mutation_let_star_frozen_binder() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcar (car (cadr (car (aref (symbol-function 'source-mutation-target) 1)))) 'source-mutation-renamed) 7) 'last))

  (fset 'source-mutation-target (eval '(lambda () (let* ((x (source-mutation-edit))) (list x (boundp 'source-mutation-renamed)))) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK (7 nil)""###]],
    );
}

#[test]
fn oracle_source_mutation_let_star_live_next() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcar (cadr (cadr (car (aref (symbol-function 'source-mutation-target) 1)))) 'source-mutation-renamed) 7) 'last))
  (set 'source-mutation-renamed 0)
  (fset 'source-mutation-target (eval '(lambda () (let* ((x (source-mutation-edit)) (y 2)) (list x source-mutation-renamed))) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK (7 2)""###]],
    );
}

#[test]
fn oracle_source_mutation_let_star_live_body() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcdr (cdr (car (aref (symbol-function 'source-mutation-target) 1))) (list ''new)) 7) 'last))

  (fset 'source-mutation-target (eval '(lambda () (let* ((x (source-mutation-edit))) 'old)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK new""###]],
    );
}

#[test]
fn oracle_source_mutation_catch_live_body() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcdr (cdr (car (aref (symbol-function 'source-mutation-target) 1))) (list ''new)) 'tag) 'last))

  (fset 'source-mutation-target (eval '(lambda () (catch (source-mutation-edit) 'old)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK new""###]],
    );
}

#[test]
fn oracle_source_mutation_catch_throw_landing() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcar (cdr (nth 1 (aref (symbol-function 'source-mutation-target) 1))) 9) (throw 'tag 7)) 'last))

  (fset 'source-mutation-target (eval '(lambda () (catch 'tag (source-mutation-edit)) (list 1 2)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK (9 2)""###]],
    );
}

#[test]
fn oracle_source_mutation_cleanup_live_interior() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcar (cddr (car (aref (symbol-function 'source-mutation-target) 1))) '(setq source-mutation-log 'new)) 7) 'last))

  (fset 'source-mutation-target (eval '(lambda () (unwind-protect (source-mutation-edit) (setq source-mutation-log 'old))) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (progn (source-mutation-target) source-mutation-log))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK new""###]],
    );
}

#[test]
fn oracle_source_mutation_cleanup_mutates_outer() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcar (cdr (nth 1 (aref (symbol-function 'source-mutation-target) 1))) 9)) 'last))

  (fset 'source-mutation-target (eval '(lambda () (unwind-protect 0 (source-mutation-edit)) (list 1 2)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK (9 2)""###]],
    );
}

#[test]
fn oracle_source_mutation_many_call_frozen_count() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (nconc (car (aref (symbol-function 'source-mutation-target) 1)) (list 5)) 7) 'last))

  (fset 'source-mutation-target (eval '(lambda () (list (source-mutation-edit) 1)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK (7 1)""###]],
    );
}

#[test]
fn oracle_source_mutation_many_call_frozen_next() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcdr (cdr (car (aref (symbol-function 'source-mutation-target) 1))) (list 9)) 7) 'last))

  (fset 'source-mutation-target (eval '(lambda () (list (source-mutation-edit) 1)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK (7 1)""###]],
    );
}

#[test]
fn oracle_source_mutation_fixed_call_live_next() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-active nil)
  (defvar source-mutation-log nil)
  (defun source-mutation-edit () (if source-mutation-active (progn (setcdr (cdr (car (aref (symbol-function 'source-mutation-target) 1))) (list 9)) 7) 'last))

  (fset 'source-mutation-target (eval '(lambda () (cons (source-mutation-edit) 1)) t))
  (let ((i 0)) (while (< i 20) (source-mutation-target) (setq i (1+ i))))
  (setq source-mutation-active t source-mutation-log nil)
  (source-mutation-target))"###,
        "source-mutation-target",
        expect_test::expect![[r###""OK (7 . 9)""###]],
    );
}

#[test]
fn oracle_source_mutation_let_splice_current() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-a 0)
  (defvar source-mutation-bindings nil)
  (set 'source-mutation-b 20)
  (set 'source-mutation-c 30)
  (setq source-mutation-bindings (list '(source-mutation-a 1) '(source-mutation-b 2)))
  (defun source-mutation-watch (_sym _val op _where)
    (when (eq op 'let) (setcdr source-mutation-bindings (list '(source-mutation-c 99)))))
  (add-variable-watcher 'source-mutation-a #'source-mutation-watch)
  (unwind-protect
      (funcall (eval (list 'lambda nil
                     (cons 'let (cons source-mutation-bindings
                         '((list source-mutation-a source-mutation-b source-mutation-c))))) t))
    (remove-variable-watcher 'source-mutation-a #'source-mutation-watch)))"###,
        "source-mutation-bind-target",
        expect_test::expect![[r###""OK (1 2 30)""###]],
    );
}

#[test]
fn oracle_source_mutation_let_mutate_next() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-a 0)
  (defvar source-mutation-bindings nil)
  (set 'source-mutation-b 20)
  (set 'source-mutation-c 30)
  (setq source-mutation-bindings (list '(source-mutation-a 1) '(source-mutation-b 2)))
  (defun source-mutation-watch (_sym _val op _where)
    (when (eq op 'let) (setcar (cadr source-mutation-bindings) 'source-mutation-c)))
  (add-variable-watcher 'source-mutation-a #'source-mutation-watch)
  (unwind-protect
      (funcall (eval (list 'lambda nil
                     (cons 'let (cons source-mutation-bindings
                         '((list source-mutation-a source-mutation-b source-mutation-c))))) t))
    (remove-variable-watcher 'source-mutation-a #'source-mutation-watch)))"###,
        "source-mutation-bind-target",
        expect_test::expect![[r###""OK (1 20 2)""###]],
    );
}

#[test]
fn oracle_source_mutation_let_star_splice_current() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-a 0)
  (defvar source-mutation-bindings nil)
  (set 'source-mutation-b 20)
  (set 'source-mutation-c 30)
  (setq source-mutation-bindings (list '(source-mutation-a 1) '(source-mutation-b 2)))
  (defun source-mutation-watch (_sym _val op _where)
    (when (eq op 'let) (setcdr source-mutation-bindings (list '(source-mutation-c 99)))))
  (add-variable-watcher 'source-mutation-a #'source-mutation-watch)
  (unwind-protect
      (funcall (eval (list 'lambda nil
                     (cons 'let* (cons source-mutation-bindings
                         '((list source-mutation-a source-mutation-b source-mutation-c))))) t))
    (remove-variable-watcher 'source-mutation-a #'source-mutation-watch)))"###,
        "source-mutation-bind-target",
        expect_test::expect![[r###""OK (1 20 99)""###]],
    );
}

#[test]
fn oracle_source_mutation_let_star_mutate_next() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-mutation-a 0)
  (defvar source-mutation-bindings nil)
  (set 'source-mutation-b 20)
  (set 'source-mutation-c 30)
  (setq source-mutation-bindings (list '(source-mutation-a 1) '(source-mutation-b 2)))
  (defun source-mutation-watch (_sym _val op _where)
    (when (eq op 'let) (setcar (cadr source-mutation-bindings) 'source-mutation-c)))
  (add-variable-watcher 'source-mutation-a #'source-mutation-watch)
  (unwind-protect
      (funcall (eval (list 'lambda nil
                     (cons 'let* (cons source-mutation-bindings
                         '((list source-mutation-a source-mutation-b source-mutation-c))))) t))
    (remove-variable-watcher 'source-mutation-a #'source-mutation-watch)))"###,
        "source-mutation-bind-target",
        expect_test::expect![[r###""OK (1 20 2)""###]],
    );
}

#[test]
fn oracle_source_mutation_many_shortened_future_tail() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-arg-active nil)
  (defvar source-arg-log nil)
  (defun source-arg-edit () (if source-arg-active (progn (setcdr (cddr (car (aref (symbol-function 'source-arg-target) 1))) nil) 7) 'last))

  (fset 'source-arg-target (eval '(lambda () (list (source-arg-edit) 1 2)) t))
  (let ((i 0)) (while (< i 20) (source-arg-target) (setq i (1+ i))))
  (setq source-arg-active t source-arg-log nil)
  (source-arg-target))"###,
        "source-arg-target",
        expect_test::expect![[r###""OK (7 1)""###]],
    );
}

#[test]
fn oracle_source_mutation_lambda_shortened_tail_nil_padding() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-arg-active nil)
  (defvar source-arg-log nil)
  (defun source-arg-edit () (if source-arg-active (progn (setcdr (cddr (car (aref (symbol-function 'source-arg-target) 1))) nil) 7) 'last))
  (defun source-arg-callee (a b c) (list a b c))
  (fset 'source-arg-target (eval '(lambda () (source-arg-callee (source-arg-edit) 1 2)) t))
  (let ((i 0)) (while (< i 20) (source-arg-target) (setq i (1+ i))))
  (setq source-arg-active t source-arg-log nil)
  (source-arg-target))"###,
        "source-arg-target",
        expect_test::expect![[r###""OK (7 1 nil)""###]],
    );
}

#[test]
fn oracle_source_mutation_fixed_optional_slot_appended_during_argument() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-arg-active nil)
  (defvar source-arg-log nil)
  (defun source-arg-edit () (if source-arg-active (progn (nconc (car (aref (symbol-function 'source-arg-target) 1)) (list 3)) "abcdef") "abcdef"))

  (fset 'source-arg-target (eval '(lambda () (substring (source-arg-edit) 1)) t))
  (let ((i 0)) (while (< i 20) (source-arg-target) (setq i (1+ i))))
  (setq source-arg-active t source-arg-log nil)
  (source-arg-target))"###,
        "source-arg-target",
        expect_test::expect![[r###""OK \"bc\"""###]],
    );
}

#[test]
fn oracle_source_mutation_fixed_wrong_arity_before_argument_effects() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-arg-active nil)
  (defvar source-arg-log nil)
  (defun source-arg-edit () (if source-arg-active (progn (setq source-arg-log t) 1) 'last))

  (fset 'source-arg-target (eval '(lambda () (condition-case err (cons (source-arg-edit)) (wrong-number-of-arguments (car err)))) t))
  (let ((i 0)) (while (< i 20) (source-arg-target) (setq i (1+ i))))
  (setq source-arg-active t source-arg-log nil)
  (list (source-arg-target) source-arg-log))"###,
        "source-arg-target",
        expect_test::expect![[r###""OK (wrong-number-of-arguments nil)""###]],
    );
}

#[test]
fn oracle_source_mutation_and_frozen_tail_survives_gc() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-gc-active nil)
  (defun source-gc-edit () (if source-gc-active (progn (setcdr (cdr (car (aref (symbol-function 'source-gc-target) 1))) (list ''new)) (garbage-collect) t) 'last))

  (fset 'source-gc-target (eval '(lambda () (and (source-gc-edit) 'old)) t))
  (source-gc-target)
  (setq source-gc-active t)
  (source-gc-target))"###,
        "source-gc-target",
        expect_test::expect![[r###""OK old""###]],
    );
}

#[test]
fn oracle_source_mutation_or_frozen_tail_survives_gc() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-gc-active nil)
  (defun source-gc-edit () (if source-gc-active (progn (setcdr (cdr (car (aref (symbol-function 'source-gc-target) 1))) (list ''new)) (garbage-collect) nil) 'last))

  (fset 'source-gc-target (eval '(lambda () (or (source-gc-edit) 'old)) t))
  (source-gc-target)
  (setq source-gc-active t)
  (source-gc-target))"###,
        "source-gc-target",
        expect_test::expect![[r###""OK old""###]],
    );
}

#[test]
fn oracle_source_mutation_cond_frozen_clause_survives_gc() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-gc-active nil)
  (defun source-gc-edit () (if source-gc-active (progn (setcar (cdr (car (aref (symbol-function 'source-gc-target) 1))) (list t ''new)) (garbage-collect) t) 'last))

  (fset 'source-gc-target (eval '(lambda () (cond ((source-gc-edit) 'old))) t))
  (source-gc-target)
  (setq source-gc-active t)
  (source-gc-target))"###,
        "source-gc-target",
        expect_test::expect![[r###""OK old""###]],
    );
}

#[test]
fn oracle_source_mutation_many_frozen_next_survives_gc() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-gc-active nil)
  (defun source-gc-edit () (if source-gc-active (progn (setcdr (cdr (car (aref (symbol-function 'source-gc-target) 1))) (list 9)) (garbage-collect) 7) 'last))

  (fset 'source-gc-target (eval '(lambda () (list (source-gc-edit) 1)) t))
  (source-gc-target)
  (setq source-gc-active t)
  (source-gc-target))"###,
        "source-gc-target",
        expect_test::expect![[r###""OK (7 1)""###]],
    );
}

#[test]
fn oracle_source_mutation_fixed_current_args_survive_gc() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-gc-active nil)
  (defun source-gc-edit () (if source-gc-active (progn (setcdr (car (aref (symbol-function 'source-gc-target) 1)) (list 7 9)) (garbage-collect) 7) 'last))

  (fset 'source-gc-target (eval '(lambda () (cons (source-gc-edit) 1)) t))
  (source-gc-target)
  (setq source-gc-active t)
  (source-gc-target))"###,
        "source-gc-target",
        expect_test::expect![[r###""OK (7 . 1)""###]],
    );
}

#[test]
fn oracle_source_mutation_let_staged_environment_survives_watcher_gc() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-gc-active nil)
  (defun source-gc-edit () (if source-gc-active (progn nil) 'last))
  (defvar source-gc-special 0) (add-variable-watcher 'source-gc-special (lambda (&rest ignored) (when source-gc-active (garbage-collect))))
  (fset 'source-gc-target (eval '(lambda () (let ((x (list 1 2)) (source-gc-special 1)) x)) t))
  (source-gc-target)
  (setq source-gc-active t)
  (source-gc-target))"###,
        "source-gc-target",
        expect_test::expect![[r###""OK (1 2)""###]],
    );
}

#[test]
fn oracle_source_mutation_unlet_watcher_mutates_next_form() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar source-gc-active nil)
  (defun source-gc-edit () (if source-gc-active (progn (setcar (cdr (nth 1 (aref (symbol-function 'source-gc-target) 1))) 9)) 'last))
  (defvar source-gc-special 0) (add-variable-watcher 'source-gc-special (lambda (_sym _val op _where) (when (eq op 'unlet) (source-gc-edit))))
  (fset 'source-gc-target (eval '(lambda () (let ((source-gc-special 1)) 'done) (list 1 2)) t))
  (source-gc-target)
  (setq source-gc-active t)
  (source-gc-target))"###,
        "source-gc-target",
        expect_test::expect![[r###""OK (9 2)""###]],
    );
}

#[test]
fn oracle_source_mutation_fixed_subr_backtrace_original_argument_count() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (eval '(defun source-bt-command ()
           (interactive)
           (let ((seen nil))
             (mapbacktrace
              (lambda (evaluated function args flags)
                (when (eq function 'call-interactively)
                  (setq seen (list evaluated (length args))))))
             seen)) t)
  (call-interactively 'source-bt-command))"###,
        "source-bt-command",
        expect_test::expect![[r###""OK (t 1)""###]],
    );
}

// The worker is still evaluating the parent's operand when the inner call
// parks on the mutex. Collect while it is parked, then inspect both frames
// from the worker after resumption. GNU's Fmapbacktrace (eval.c:4050) exposes
// the parent's raw form and the inner call's evaluated argument.
#[test]
fn oracle_source_mutation_backtrace_frames_survive_park_and_resume() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defun tw-frame-parent (value) value)
  (defun tw-frame-park-call (lock token)
    (mutex-lock lock)
    (unwind-protect
        (let (parent parked)
          (mapbacktrace
           (lambda (evaluated function args _flags)
             (cond
              ((eq function 'tw-frame-parent)
               (setq parent (cons evaluated args)))
              ((eq function 'tw-frame-park-call)
               (setq parked (list evaluated (nth 1 args)))))))
          (list parent parked))
      (mutex-unlock lock)))
  (let ((lock (make-mutex "treewalk-backtrace")) worker blocked)
    (mutex-lock lock)
    (unwind-protect
        (progn
          (setq worker
                (make-thread
                 (lambda () (tw-frame-parent (tw-frame-park-call lock 'rooted)))
                 "treewalk-backtrace"))
          (let ((attempts 0))
            (while (and (< attempts 512)
                        (not (setq blocked (eq (thread--blocker worker) lock))))
              (setq attempts (1+ attempts))
              (thread-yield)))
          (when blocked (garbage-collect)))
      (mutex-unlock lock))
    (cons blocked (thread-join worker))))"###,
        "tw-frame-park-call",
        expect_test::expect![[
            r###""OK (t (nil (tw-frame-park-call lock 'rooted)) (t rooted))""###
        ]],
    );
}

#[test]
fn oracle_source_mutation_debugger_can_replace_a_cached_source_head() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r#"(let* ((source '(tw-frame-cache-target 41))
        (armed (list 'progn '(setq debug-on-next-call t) source))
        (one-more (symbol-function '1+))
        entry)
   (fset 'tw-frame-cache-target (symbol-function 'identity))
   (let ((before (eval source t))
         (debugger
          (lambda (&rest call)
            (cond
             ((eq (car call) t)
              (setq entry (backtrace-frame 0 'tw-frame-cache-target))
              (fset 'tw-frame-cache-target one-more))
             ((eq (car call) 'exit) (cadr call))))))
     (unwind-protect
         (let ((rebound (eval armed t))
               (after (eval source t)))
           (setcar source 'list)
           (list before rebound after (eval source t) entry))
       (setq debug-on-next-call nil))))"#,
        "tw-frame-cache-target",
        expect_test::expect![[r#""OK (41 42 42 (41) (nil tw-frame-cache-target 41))""#]],
    );
}

#[test]
fn oracle_source_mutation_fixed_zero_subr_backtrace_is_evaluated() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r#"(let ((seen 'missing))
  (let ((post-gc-hook
         (list (lambda ()
                 (mapbacktrace
                  (lambda (evaluated function args _flags)
                    (when (eq function 'garbage-collect)
                      (setq seen (list evaluated args)))))))))
    (eval '(garbage-collect) t))
  seen)"#,
        "garbage-collect",
        expect_test::expect![[r#""OK (t nil)""#]],
    );
}

#[test]
fn oracle_source_mutation_fixed_optional_padding_keeps_native_defaults() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(list (car (read-from-string "(1 2)")) (car (read-from-string "x" 0 1)))"###,
        "read-from-string",
        expect_test::expect![[r###""OK ((1 2) x)""###]],
    );
}

// Pinned GNU eval.c:1965-1975 runs signal-hook-function before handler search;
// eval.c:2664-2691 and 3323-3330 retain the policy's CURRENT/frozen-NEXT cursor.
// eval/mod.rs:5975-6170 computes symbol lookup/errors without delivery; the
// signal dispatcher can run arbitrary Lisp/GC. These hooks detach the carrier
// during that delivery. The unrelated weak keys check that setup and retained
// call arguments do not keep arbitrary keys alive: 64 unowned keys must be
// swept down to at most two. GNU marks the C stack conservatively
// (alloc.c mark_memory), so a stale frame word may keep the last key or two
// it allocated; a single unowned key made that control GNU-build dependent.
#[test]
fn oracle_source_mutation_atom_carrier_many() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
;;; -*- lexical-binding: t; -*-
;; The weak key is a source CONS CELL, never the unbound symbol itself.
;; Setup returns nil; no lexical/global variable ever keeps the key separately.
(setq gc-cons-threshold most-positive-fixnum gc-cons-percentage 1000)
(fset 'itu-carrier-target (eval '(lambda (a b c) (list a b c)) t))
(if (byte-code-function-p (symbol-function 'itu-carrier-target))
    (error "Carrier target must remain interpreted"))
(fset 'itu-carrier-setup
  (eval '(lambda ()
    (setq itu-carrier-table (make-hash-table :test 'eq :weakness 'key))
    (setq itu-carrier-dead-table (make-hash-table :test 'eq :weakness 'key))
    (setq itu-carrier-code (list 'list 0 'itu-carrier-unbound 22))
    (puthash (cdddr itu-carrier-code) t itu-carrier-table)
    (dotimes (_ 64) (puthash (list 'unowned-key) t itu-carrier-dead-table))
    (makunbound 'itu-carrier-unbound)
    nil) t))
(fset 'itu-carrier-signal-hook
  (eval '(lambda (error-symbol data)
    (when (eq error-symbol 'void-variable)
      ;; Disable recursive signal hooks; the outer condition-case still handles.
      (setq signal-hook-function nil)
      (setq itu-carrier-hook-count (1+ itu-carrier-hook-count))
      (setcdr (cddr itu-carrier-code) nil)
      (garbage-collect)
      (setq itu-carrier-observed (hash-table-count itu-carrier-table))
      (setq itu-carrier-dead-observed
            (let ((dead (hash-table-count itu-carrier-dead-table)))
              (if (<= dead 2) 'swept dead))))) t))
(itu-carrier-setup)
;; End setup argument/root retention before the active source call.
(identity nil)
(setq itu-carrier-hook-count 0 itu-carrier-observed 'not-called
      itu-carrier-dead-observed 'not-called)
(setq signal-hook-function 'itu-carrier-signal-hook)
  (condition-case err
      (eval itu-carrier-code t)
    (error (list itu-carrier-observed itu-carrier-dead-observed
                 itu-carrier-hook-count err)))
)"###,
        "list",
        expect_test::expect![[r###""OK (1 swept 1 (void-variable itu-carrier-unbound))""###]],
    );
}

#[test]
fn oracle_source_mutation_atom_carrier_fixed() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
;;; -*- lexical-binding: t; -*-
;; The weak key is a source CONS CELL, never the unbound symbol itself.
;; Setup returns nil; no lexical/global variable ever keeps the key separately.
(setq gc-cons-threshold most-positive-fixnum gc-cons-percentage 1000)
(fset 'itu-carrier-target (eval '(lambda (a b c) (list a b c)) t))
(if (byte-code-function-p (symbol-function 'itu-carrier-target))
    (error "Carrier target must remain interpreted"))
(fset 'itu-carrier-setup
  (eval '(lambda ()
    (setq itu-carrier-table (make-hash-table :test 'eq :weakness 'key))
    (setq itu-carrier-dead-table (make-hash-table :test 'eq :weakness 'key))
    (setq itu-carrier-code (list 'cons 0 'itu-carrier-unbound))
    (puthash (cddr itu-carrier-code) t itu-carrier-table)
    (dotimes (_ 64) (puthash (list 'unowned-key) t itu-carrier-dead-table))
    (makunbound 'itu-carrier-unbound)
    nil) t))
(fset 'itu-carrier-signal-hook
  (eval '(lambda (error-symbol data)
    (when (eq error-symbol 'void-variable)
      ;; Disable recursive signal hooks; the outer condition-case still handles.
      (setq signal-hook-function nil)
      (setq itu-carrier-hook-count (1+ itu-carrier-hook-count))
      (setcdr (cdr itu-carrier-code) nil)
      (garbage-collect)
      (setq itu-carrier-observed (hash-table-count itu-carrier-table))
      (setq itu-carrier-dead-observed
            (let ((dead (hash-table-count itu-carrier-dead-table)))
              (if (<= dead 2) 'swept dead))))) t))
(itu-carrier-setup)
;; End setup argument/root retention before the active source call.
(identity nil)
(setq itu-carrier-hook-count 0 itu-carrier-observed 'not-called
      itu-carrier-dead-observed 'not-called)
(setq signal-hook-function 'itu-carrier-signal-hook)
  (condition-case err
      (eval itu-carrier-code t)
    (error (list itu-carrier-observed itu-carrier-dead-observed
                 itu-carrier-hook-count err)))
)"###,
        "cons",
        expect_test::expect![[r###""OK (1 swept 1 (void-variable itu-carrier-unbound))""###]],
    );
}

#[test]
fn oracle_source_mutation_atom_carrier_lambda() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
;;; -*- lexical-binding: t; -*-
;; The weak key is a source CONS CELL, never the unbound symbol itself.
;; Setup returns nil; no lexical/global variable ever keeps the key separately.
(setq gc-cons-threshold most-positive-fixnum gc-cons-percentage 1000)
(fset 'itu-carrier-target (eval '(lambda (a b c) (list a b c)) t))
(if (byte-code-function-p (symbol-function 'itu-carrier-target))
    (error "Carrier target must remain interpreted"))
(fset 'itu-carrier-setup
  (eval '(lambda ()
    (setq itu-carrier-table (make-hash-table :test 'eq :weakness 'key))
    (setq itu-carrier-dead-table (make-hash-table :test 'eq :weakness 'key))
    (setq itu-carrier-code (list 'itu-carrier-target 0 'itu-carrier-unbound 22))
    (puthash (cdddr itu-carrier-code) t itu-carrier-table)
    (dotimes (_ 64) (puthash (list 'unowned-key) t itu-carrier-dead-table))
    (makunbound 'itu-carrier-unbound)
    nil) t))
(fset 'itu-carrier-signal-hook
  (eval '(lambda (error-symbol data)
    (when (eq error-symbol 'void-variable)
      ;; Disable recursive signal hooks; the outer condition-case still handles.
      (setq signal-hook-function nil)
      (setq itu-carrier-hook-count (1+ itu-carrier-hook-count))
      (setcdr (cddr itu-carrier-code) nil)
      (garbage-collect)
      (setq itu-carrier-observed (hash-table-count itu-carrier-table))
      (setq itu-carrier-dead-observed
            (let ((dead (hash-table-count itu-carrier-dead-table)))
              (if (<= dead 2) 'swept dead))))) t))
(itu-carrier-setup)
;; End setup argument/root retention before the active source call.
(identity nil)
(setq itu-carrier-hook-count 0 itu-carrier-observed 'not-called
      itu-carrier-dead-observed 'not-called)
(setq signal-hook-function 'itu-carrier-signal-hook)
  (condition-case err
      (eval itu-carrier-code t)
    (error (list itu-carrier-observed itu-carrier-dead-observed
                 itu-carrier-hook-count err)))
)"###,
        "itu-carrier-target",
        expect_test::expect![[r###""OK (1 swept 1 (void-variable itu-carrier-unbound))""###]],
    );
}

#[test]
fn oracle_source_mutation_atom_lookup_controls() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(eval '(progn
;;; -*- lexical-binding: t; -*-
(setq gc-cons-threshold most-positive-fixnum gc-cons-percentage 1000)
(defvar itu-control-special 23)
(defvaralias 'itu-control-alias 'itu-control-special)
 (list
  (let ((itu-control-lexical 11)) (identity itu-control-lexical))
  (let ((itu-control-special 29)) (identity itu-control-special))
  (identity itu-control-alias)
  (with-temp-buffer
    (set (make-local-variable 'itu-control-local) 31)
    (identity itu-control-local))
  (let ((inhibit-changing-match-data t)) (identity inhibit-changing-match-data))
  (list (identity nil) (identity t) (identity 0)))
) t)"###,
        "identity",
        expect_test::expect![[r###""OK (11 29 23 31 t (nil t 0))""###]],
    );
}

// Preservation control: attested GNU and pre-optimization Neomacs agree.
// GNU eval.c2616-2618 explicitly protects original_args with UNEVALLED frame;
// eval.c2685-2692 evaluates fixed maxargs1, reads final cdr, then promotes;
// eval.c1965-1975 runs the signal hook before handling, fns.c49-55 identity1->1.
// The unowned weak keys follow the atom-carrier rows above: 64 keys swept to
// at most two, since GNU's conservative stack marking can keep a single key.
#[test]
fn oracle_source_mutation_fixed_one_argument_frame_preserves_source() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(list
(progn
;;; -*- lexical-binding: t; -*-
;; The weak key is the original argument-list head CONS, not its symbol.
;; Hook detaches it from global CODE; the active UNEVALLED frame still roots it.
;; Setup returns nil; no lexical/global variable ever keeps the key separately.
(setq gc-cons-threshold most-positive-fixnum gc-cons-percentage 1000)
(fset 'itu-one-carrier-setup
  (eval '(lambda ()
    (setq itu-one-carrier-table (make-hash-table :test 'eq :weakness 'key))
    (setq itu-one-carrier-dead-table (make-hash-table :test 'eq :weakness 'key))
    (setq itu-one-carrier-code (list 'identity 'itu-one-carrier-unbound))
    (puthash (cdr itu-one-carrier-code) t itu-one-carrier-table)
    (dotimes (_ 64) (puthash (list 'unowned-key) t itu-one-carrier-dead-table))
    (makunbound 'itu-one-carrier-unbound)
    nil) t))
(fset 'itu-one-carrier-signal-hook
  (eval '(lambda (error-symbol data)
    (when (eq error-symbol 'void-variable)
      ;; Disable recursive signal hooks; the outer condition-case still handles.
      (setq signal-hook-function nil)
      (setq itu-one-carrier-hook-count (1+ itu-one-carrier-hook-count))
      (setcdr itu-one-carrier-code nil)
      (garbage-collect)
      (setq itu-one-carrier-observed (hash-table-count itu-one-carrier-table))
      (setq itu-one-carrier-dead-observed
            (let ((dead (hash-table-count itu-one-carrier-dead-table)))
              (if (<= dead 2) 'swept dead))))) t))
(itu-one-carrier-setup)
;; End setup argument/root retention before the active source call.
(identity nil)
(setq itu-one-carrier-hook-count 0 itu-one-carrier-observed 'not-called
      itu-one-carrier-dead-observed 'not-called)
(setq signal-hook-function 'itu-one-carrier-signal-hook)
  (condition-case err
      (eval itu-one-carrier-code t)
    (error (list itu-one-carrier-observed itu-one-carrier-dead-observed
                 itu-one-carrier-hook-count err)))
)
(progn
  (setq itu-one-success-code
        (list 'identity
              '(progn
                 (setcdr (cdr itu-one-success-code) 'unused-tail)
                 17)))
  (eval itu-one-success-code t))
)"###,
        "identity",
        expect_test::expect![[
            r###""OK ((1 swept 1 (void-variable itu-one-carrier-unbound)) 17)""###
        ]],
    );
}

// GNU FletX reads the diagnostic head after binding callbacks.
#[test]
fn oracle_source_mutation_let_star_live_original_error_datum() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (setq itu-error-form
        (list 'let*
              (cons '(itu-error-x
                      (progn (setcar (cdr itu-error-form) 'replacement) 1))
                    'bad-tail)
              'itu-error-x))
  (condition-case err (eval itu-error-form t) (error err)))"###,
        "let*",
        expect_test::expect![[r###""OK (wrong-type-argument listp replacement)""###]],
    );
}

#[test]
fn oracle_source_mutation_let_star_improper_error_datum_controls() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(list
  (condition-case err
      (eval '(let* ((itu-error-x 1) . bad-tail) itu-error-x) t)
    (error err))
  (condition-case err
      (eval '(let* bad-tail 'unused) t)
    (error err)))"###,
        "let*",
        expect_test::expect![[
            r###""OK ((wrong-type-argument listp ((itu-error-x 1) . bad-tail)) (wrong-type-argument listp bad-tail))""###
        ]],
    );
}

#[test]
fn oracle_source_mutation_let_star_live_error_datum_survives_unlet_gc() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (defvar itu-error-dynamic 0)
  (setq itu-error-unlet-gc-ran nil)
  (defun itu-let-star-gc-edit ()
    (setcar (cdr itu-error-form)
            (list 'replacement (list 'fresh-datum 17)))
    (garbage-collect)
    1)
  (defun itu-let-star-live-datum-watcher (_symbol _newvalue operation _where)
    (when (and (eq operation 'unlet) itu-error-form)
      ;; The error has captured the datum before unwind. Detach its sole
      ;; source-head edge, then collect while the signal payload is in flight.
      (setcar (cdr itu-error-form) nil)
      (setq itu-error-form nil itu-error-unlet-gc-ran t)
      (garbage-collect)))
  (add-variable-watcher 'itu-error-dynamic 'itu-let-star-live-datum-watcher)
  (unwind-protect
      (progn
        (setq itu-error-form
              (list 'let*
                    (cons '(itu-error-dynamic (itu-let-star-gc-edit)) 'bad-tail)
                    'itu-error-dynamic))
        (let ((observed (condition-case err (eval itu-error-form t) (error err))))
          (list observed itu-error-unlet-gc-ran itu-error-form)))
    (remove-variable-watcher 'itu-error-dynamic 'itu-let-star-live-datum-watcher)))"###,
        "let*",
        expect_test::expect![[
            r###""OK ((wrong-type-argument listp (replacement (fresh-datum 17))) t nil)""###
        ]],
    );
}

// GNU FletX reads the diagnostic head after binding callbacks.
#[test]
fn oracle_source_mutation_let_star_live_error_datum_value_kinds() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(list
(progn
  (setq eo-count 0)

  (setq eo-code (copy-tree '(let* ((eo-x (progn (setcar (cdr eo-code) 'replacement) 1)) . bad-tail) eo-x)))
  (condition-case eo-error (eval eo-code t) (error eo-error)))
(progn
  (setq eo-count 0)

  (setq eo-code (copy-tree '(let* ((eo-x (progn (setcar (cdr eo-code) '(live replacement)) 1)) . bad-tail) eo-x)))
  (condition-case eo-error (eval eo-code t) (error eo-error)))
(progn
  (setq eo-count 0)

  (setq eo-code (copy-tree '(let* ((eo-x (progn (setcar (cdr eo-code) nil) 1)) . bad-tail) eo-x)))
  (condition-case eo-error (eval eo-code t) (error eo-error)))
(progn
  (setq eo-count 0)

  (setq eo-code (copy-tree '(let* ((eo-x (progn (setcar (cdr eo-code) '(live . replacement)) 1)) . bad-tail) eo-x)))
  (condition-case eo-error (eval eo-code t) (error eo-error)))
(progn
  (setq eo-count 0)

  (setq eo-code (copy-tree '(let* ((eo-x (progn (setcdr (car (cdr eo-code)) 'bad-tail) (setcar (cdr eo-code) 'replacement) 1))) eo-x)))
  (condition-case eo-error (eval eo-code t) (error eo-error)))
)"###,
        "let*",
        expect_test::expect![[
            r###""OK ((wrong-type-argument listp replacement) (wrong-type-argument listp (live replacement)) (wrong-type-argument listp nil) (wrong-type-argument listp (live . replacement)) (wrong-type-argument listp replacement))""###
        ]],
    );
}

#[test]
fn oracle_source_mutation_let_star_watcher_error_datum_before_unlet_gc() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check_named(
        r###"(progn
  (setq gc-cons-threshold most-positive-fixnum gc-cons-percentage 1000
        eo-watch-log nil)
  (defvar eo-watch-special 0)
  (add-variable-watcher 'eo-watch-special
    (eval '(lambda (sym val op where)
      (cond
       ((eq op 'let)
        (push op eo-watch-log)
        (setcar (cdr eo-watch-code) (list 'from-let (list 17 29)))
        nil)
       ((eq op 'unlet)
        (push op eo-watch-log)
        (setcar (cdr eo-watch-code) 'after-unlet)
        (garbage-collect)
        nil))) t))
  (setq eo-watch-code (copy-tree '(let* ((eo-watch-special 1) . bad-tail) 'body)))
  (list
   (condition-case eo-watch-error (eval eo-watch-code t) (error eo-watch-error))
   (car (cdr eo-watch-code))
   (reverse eo-watch-log)))"###,
        "let*",
        expect_test::expect![[
            r###""OK ((wrong-type-argument listp (from-let (17 29))) after-unlet (let unlet))""###
        ]],
    );
}
