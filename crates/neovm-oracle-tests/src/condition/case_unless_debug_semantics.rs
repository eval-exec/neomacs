//! Oracle parity tests for GNU `condition-case-unless-debug` macro semantics.
//!
//! GNU defines this macro in `lisp/subr.el`: it rewrites every non-`:success`
//! handler condition to include `debug`, while leaving `:success` clauses
//! structurally unchanged.

use crate::common::assert_oracle_parity;

#[test]
fn oracle_condition_case_unless_debug_macroexpansion() {
    let form = r#"
(macroexpand
 '(condition-case-unless-debug err
      (error "x")
    (file-error :file)
    ((arith-error error) :num)
    (:success value (list :ok value))))
"#;

    let expect = expect_test::expect![[
        r#""OK (condition-case err (error \"x\") ((debug file-error) :file) ((debug arith-error error) :num) (:success value (list :ok value)))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_condition_case_unless_debug_runtime_handler_binding() {
    let form = r#"
(list
 (condition-case-unless-debug err
     (signal 'file-error '("open" "missing"))
   (file-error (list (car err) (cdr err))))
 (condition-case-unless-debug err
     (signal 'arith-error '(bad-number))
   ((arith-error error) (list (car err) (cdr err))))
 (condition-case-unless-debug err
     (+ 1 2)
   (error :error)
   (:success value (list :success value))))
"#;

    let expect = expect_test::expect![[r#""ERR (void-variable value)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_condition_case_unless_debug_respects_debug_on_error() {
    let form = r#"
(list
 (let ((debug-on-error nil)
       (debugger (lambda (&rest args)
                   (list :unexpected-debugger args))))
   (condition-case-unless-debug err
       (error "normal")
     (error (list :caught (car err) (cdr err)))))
 (let ((debug-on-error t)
       (debugger (lambda (&rest args)
                   (throw 'neomacs-debugger
                          (list :debugger args)))))
   (catch 'neomacs-debugger
     (condition-case-unless-debug err
         (error "debug")
       (error (list :caught err)))))
 (let ((debug-on-error t)
       (debugger-called nil)
       (debugger (lambda (&rest args)
                   (setq debugger-called args))))
   (list (with-demoted-errors "demoted: %S"
           (error "demoted"))
         debugger-called)))
"#;

    let expect = expect_test::expect![[
        r#""OK ((:caught error (\"normal\")) (:debugger (error (error \"debug\"))) (nil nil))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
