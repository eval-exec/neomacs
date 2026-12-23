//! Divergence tests: subr argument introspection, backtrace, profiling stubs.

use crate::common::assert_oracle_parity;

#[test]
fn divergence_subr_arity() {
    let expect = expect_test::expect![[r#""OK ((1 . 1) (0 . many) (1 . many) (0 . many))""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (subr-arity (symbol-function 'car))
  (subr-arity (symbol-function 'list))
  (subr-arity (symbol-function 'format))
  (subr-arity (symbol-function '+)))"#,
        expect,
    );
}

#[test]
fn divergence_subr_type() {
    let expect = expect_test::expect![[r#""OK (t t nil nil \"car\")""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (subrp (symbol-function 'car))
  (subrp (symbol-function 'list))
  (subrp (lambda (x) x))
  (byte-code-function-p (symbol-function 'car))
  (subr-name (symbol-function 'car)))"#,
        expect,
    );
}

#[test]
fn divergence_interactive_spec() {
    let expect = expect_test::expect![[r#""OK (t nil (interactive \"^p\") nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (commandp 'forward-char)
  (commandp 'car)
  (interactive-form 'forward-char)
  (interactive-form 'car))"#,
        expect,
    );
}

#[test]
fn divergence_function_documentation() {
    let expect = expect_test::expect![[r#""ERR (void-function not-a-real-function-xyz)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (documentation 'car)
  (documentation 'list)
  (documentation 'not-a-real-function-xyz))"#,
        expect,
    );
}

#[test]
fn divergence_backtrace_on_error() {
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(let ((backtrace-on-error-interactive t))
  (list backtrace-on-error-interactive
        (booleanp backtrace-on-error-interactive)))"#,
        expect,
    );
}

#[test]
fn divergence_profiler_supported() {
    let expect = expect_test::expect![[r#""OK (nil t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list (featurep 'profiler)
              (functionp 'profiler-start))"#,
        expect,
    );
}

#[test]
fn divergence_core_emacs_version() {
    let expect = expect_test::expect![[r#""OK (t t t t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (stringp emacs-version)
  (stringp (emacs-version))
  (>= emacs-major-version 28)
  (integerp emacs-major-version)
  (integerp emacs-minor-version))"#,
        expect,
    );
}

#[test]
fn divergence_system_info() {
    let expect = expect_test::expect![[r#""OK (nil t t t t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (stringp system-type)
  (stringp system-name)
  (stringp user-login-name)
  (stringp user-full-name)
  (stringp user-emacs-directory)
  (file-name-absolute-p user-emacs-directory))"#,
        expect,
    );
}

#[test]
fn divergence_caret_identity() {
    let expect = expect_test::expect![[r#""OK (t t t t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(let ((x (list 1 2 3)))
  (list (eq x x)
        (eq (car x) (car x))
        (eql 1.0 1.0)
        (equal '(1 2 3) '(1 2 3))
        (eq '(1 2 3) '(1 2 3))))"#,
        expect,
    );
}

#[test]
fn divergence_noreorder() {
    let expect = expect_test::expect![[r#""OK (t t nil t t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (number-or-marker-p 42)
  (number-or-marker-p (point-marker))
  (number-or-marker-p "string")
  (booleanp t)
  (booleanp nil)
  (booleanp 0))"#,
        expect,
    );
}
