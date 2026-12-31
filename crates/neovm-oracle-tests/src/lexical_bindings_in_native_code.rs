//! Oracle parity tests for variables that native code reads.
//!
//! GNU's C code reads the C variable behind a `DEFVAR`, so a lexical binding
//! of the same name does not reach it. A lambda argument is lexical even when
//! the variable is special (`funcall_lambda`, src/eval.c), so it is the usual
//! way to get such a binding.

use crate::common::assert_oracle_parity_expect;

/// Each of ROWS is `(VARIABLE VALUE BODY)`. Return what BODY gives with
/// VARIABLE as a lambda argument, and what it gives with a dynamic binding.
fn with_each_kind_of_binding(rows: &str) -> String {
    format!(
        r#"
(mapcar
 (lambda (row)
   (let ((variable (nth 0 row)) (value (nth 1 row)) (body (nth 2 row)))
     (cons variable
           (mapcar (lambda (form)
                     (condition-case err (eval form t) (error err)))
                   (list `(funcall (lambda (,variable) (ignore ,variable) ,body) ,value)
                         `(let ((,variable ,value)) ,body))))))
 '({rows}))"#
    )
}

#[test]
fn oracle_text_functions_do_not_see_lexical_bindings() {
    let form = with_each_kind_of_binding(
        r#"(text-quoting-style 'grave (list (format-message "`a'") (text-quoting-style)))
           (text-quoting-style 'straight (error "`a'"))
           (case-symbols-as-words t
            (with-temp-buffer (modify-syntax-entry ?_ "_") (upcase-initials "foo_bar")))
           (standard-display-table
            (let ((table (make-display-table))) (aset table ?a (vector ?b ?b ?b)) table)
            (list (char-width ?a) (string-width "aa")))
           (region-extract-function (lambda (&rest _) '((1 . 2)))
            (with-temp-buffer (insert "ab") (ignore-errors (upcase-region 1 3 t)) (buffer-string)))
           (overwrite-mode 'overwrite-mode-textual
            (with-temp-buffer
              (insert "abc")
              (goto-char 1)
              (let ((last-command-event ?z)) (self-insert-command 1))
              (buffer-string)))
           (completion-ignore-case t
            (list (try-completion "A" '("ab")) (test-completion "AB" '("ab"))))
           (case-fold-search nil (string-match "A" "a"))
           (print-length 1 (prin1-to-string '(1 2)))"#,
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK ((text-quoting-style (\"‘a’\" curve) (\"`a'\" grave)) (text-quoting-style (error \"‘a’\") (error \"'a'\")) (case-symbols-as-words \"Foo_Bar\" \"Foo_bar\") (standard-display-table (1 2) (3 6)) (region-extract-function \"ab\" \"Ab\") (overwrite-mode \"zabc\" \"zbc\") (completion-ignore-case (nil nil) (\"ab\" t)) (case-fold-search 0 nil) (print-length \"(1 2)\" \"(1 ...)\"))""#
        ]],
    );
}

#[test]
fn oracle_system_functions_do_not_see_lexical_bindings() {
    let form = with_each_kind_of_binding(
        r#"(user-full-name "Zed" (equal (user-full-name) "Zed"))
           (user-login-name "zed" (equal (user-login-name) "zed"))
           (user-real-login-name "zed" (equal (user-real-login-name) "zed"))
           (system-name "zed" (equal (system-name) "zed"))
           (invocation-name "zed" (equal (invocation-name) "zed"))
           (invocation-directory "/zed" (equal (invocation-directory) "/zed"))
           (process-environment '("LC_ROW=1") (getenv-internal "LC_ROW"))
           (process-environment '("LC_ROW=1")
            (with-temp-buffer
              (call-process "/bin/sh" nil t nil "-c" "echo \"<$LC_ROW>\"")
              (buffer-string)))
           (default-directory "/"
            (with-temp-buffer
              (call-process "/bin/sh" nil t nil "-c" "pwd")
              (equal (buffer-string) "/\n")))
           (load-suffixes '(".row") (member ".row" (get-load-suffixes)))"#,
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK ((user-full-name nil t) (user-login-name nil t) (user-real-login-name nil t) (system-name nil t) (invocation-name nil t) (invocation-directory nil t) (process-environment nil \"1\") (process-environment \"<>\\n\" \"<1>\\n\") (default-directory nil t) (load-suffixes nil (\".row\" \".row.gz\")))""#
        ]],
    );
}
