//! Batch behaviour of the Services primitives (`src/nsfns.m:2331-2380`) and
//! `ns-define-service` (`lisp/term/ns-win.el:223`).
//! `macos_services_oracle` in `neomacs-gui-tests` covers real windows.

use super::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn functions_have_gnu_arities() {
    assert_oracle_parity_expect(
        r#"(mapcar (lambda (f) (list f (func-arity f)))
                   '(ns-list-services ns-perform-service ns-define-service))"#,
        expect![[
            r#""OK ((ns-list-services (0 . 0)) (ns-perform-service (2 . 2)) (ns-define-service (1 . 1)))""#
        ]],
    );
}

#[test]
fn performing_a_service_checks_its_name_and_then_the_window_system() {
    assert_oracle_parity_expect(
        r#"(list (ns-list-services)
                 (condition-case e (ns-perform-service 1 2) (error e))
                 (condition-case e (ns-perform-service "x" 2) (error e)))"#,
        expect![[
            r#""OK (nil (wrong-type-argument stringp 1) (error \"Window system is not in use or not initialized\"))""#
        ]],
    );
}

#[test]
fn a_defined_service_replaces_the_region_with_its_result() {
    assert_oracle_parity_expect(
        r#"(progn
             (require 'cl-macs)
             (cl-letf (((symbol-function 'ns-perform-service)
                      (lambda (service text) (concat service ":" (upcase (or text "none")))))
                     (transient-mark-mode t))
             (let ((command (ns-define-service '("My App" "Do It"))))
               (with-temp-buffer
                 (insert "one two")
                 (set-mark 1) (goto-char 4) (setq mark-active t)
                 (call-interactively command)
                 (list command (buffer-string) (funcall command "abc"))))))"#,
        expect![[
            r#""OK (ns-service-My-App-Do-It \"My App/Do It:ONE two\" \"My App/Do It:ABC\")""#
        ]],
    );
}
