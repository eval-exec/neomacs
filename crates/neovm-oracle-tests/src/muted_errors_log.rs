//! Oracle parity for the lines GNU logs when a protected Lisp call signals
//! (emacs-31.1, a360712c9d272d950d8d8255ef74570f7e90b7d9): `safe_funcall`
//! (src/eval.c) and `dsafe__call` (src/xdisp.c) mute the error, and their
//! handlers record it in `*Messages*`.
//!
//! The rows drop the ` [N times]` suffix: how often redisplay retries a
//! failing callback is not part of this contract.

use crate::common::assert_oracle_parity_expect;

/// `safe_eval_handler` logs the function with its arguments and the error
/// (src/eval.c:3221-3227).
#[test]
fn oracle_safe_call_logs_the_call_and_the_error() {
    let form = r#"(progn
  (defun mu-log (thunk)
    (with-current-buffer (messages-buffer)
      (let ((inhibit-read-only t)) (erase-buffer)))
    (let ((value (condition-case err (funcall thunk)
                   ((error quit) (list 'escaped err)))))
      (list value
            (with-current-buffer (messages-buffer)
              (replace-regexp-in-string " \\[[0-9]+ times\\]" "" (buffer-string))))))
  (defun mu-parse (symbol data)
    (with-temp-buffer
      (insert "abc def")
      (setq-local parse-sexp-lookup-properties t)
      (fset 'internal--syntax-propertize
            (lambda (&rest _)
              (setq syntax-propertize--done (point-max))
              (signal symbol data)))
      (setq syntax-propertize--done -1)
      (parse-partial-sexp 1 4)
      (point)))
  (mu-log (lambda () (mu-parse 'error '("boom" 1.5 [x])))))"#;
    let expect = expect_test::expect![[
        r##""OK (4 \"Error muted by safe_call: (internal--syntax-propertize 2) signaled (error \\\"boom\\\" 1.5 [x])\\n\")""##
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// The logged error is the condition object itself, so a dotted value stays
/// dotted (src/eval.c:3224).
#[test]
fn oracle_safe_call_logs_a_dotted_error_value() {
    let form = r#"(progn
  (defun mu-log (thunk)
    (with-current-buffer (messages-buffer)
      (let ((inhibit-read-only t)) (erase-buffer)))
    (let ((value (condition-case err (funcall thunk)
                   ((error quit) (list 'escaped err)))))
      (list value
            (with-current-buffer (messages-buffer)
              (replace-regexp-in-string " \\[[0-9]+ times\\]" "" (buffer-string))))))
  (defun mu-parse (symbol data)
    (with-temp-buffer
      (insert "abc def")
      (setq-local parse-sexp-lookup-properties t)
      (fset 'internal--syntax-propertize
            (lambda (&rest _)
              (setq syntax-propertize--done (point-max))
              (signal symbol data)))
      (setq syntax-propertize--done -1)
      (parse-partial-sexp 1 4)
      (point)))
  (define-error 'mu-err "Mu")
  (mu-log (lambda () (mu-parse 'mu-err 'dotted))))"#;
    let expect = expect_test::expect![[
        r##""OK (4 \"Error muted by safe_call: (internal--syntax-propertize 2) signaled (mu-err . dotted)\\n\")""##
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// The handler catches `t`, so it mutes and logs a quit
/// (src/eval.c:3239-3240).
#[test]
fn oracle_safe_call_logs_a_muted_quit() {
    let form = r#"(progn
  (defun mu-log (thunk)
    (with-current-buffer (messages-buffer)
      (let ((inhibit-read-only t)) (erase-buffer)))
    (let ((value (condition-case err (funcall thunk)
                   ((error quit) (list 'escaped err)))))
      (list value
            (with-current-buffer (messages-buffer)
              (replace-regexp-in-string " \\[[0-9]+ times\\]" "" (buffer-string))))))
  (defun mu-parse (symbol data)
    (with-temp-buffer
      (insert "abc def")
      (setq-local parse-sexp-lookup-properties t)
      (fset 'internal--syntax-propertize
            (lambda (&rest _)
              (setq syntax-propertize--done (point-max))
              (signal symbol data)))
      (setq syntax-propertize--done -1)
      (parse-partial-sexp 1 4)
      (point)))
  (mu-log (lambda () (mu-parse 'quit nil))))"#;
    let expect = expect_test::expect![[
        r##""OK (4 \"Error muted by safe_call: (internal--syntax-propertize 2) signaled (quit)\\n\")""##
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// Only the template goes through `format-message` quoting; the printed values
/// keep their quotes and raw bytes (src/xdisp.c:12265-12287).
#[test]
fn oracle_safe_call_keeps_quotes_and_raw_bytes_of_the_error() {
    let form = r#"(progn
  (defun mu-log (thunk)
    (with-current-buffer (messages-buffer)
      (let ((inhibit-read-only t)) (erase-buffer)))
    (let ((value (condition-case err (funcall thunk)
                   ((error quit) (list 'escaped err)))))
      (list value
            (with-current-buffer (messages-buffer)
              (replace-regexp-in-string " \\[[0-9]+ times\\]" "" (buffer-string))))))
  (defun mu-parse (symbol data)
    (with-temp-buffer
      (insert "abc def")
      (setq-local parse-sexp-lookup-properties t)
      (fset 'internal--syntax-propertize
            (lambda (&rest _)
              (setq syntax-propertize--done (point-max))
              (signal symbol data)))
      (setq syntax-propertize--done -1)
      (parse-partial-sexp 1 4)
      (point)))
  (mu-log (lambda () (mu-parse 'error (list "a `b' \"c\"" "\u00e9" (string-to-unibyte "\351"))))))"#;
    let expect = expect_test::expect![[
        r##""OK (4 \"Error muted by safe_call: (internal--syntax-propertize 2) signaled (error \\\"a `b' \\\\\\\"c\\\\\\\"\\\" \\\"é\\\" \\\"\\\\351\\\")\\n\")""##
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// The values print under the dynamic printer variables in effect.
#[test]
fn oracle_safe_call_log_obeys_print_length() {
    let form = r#"(progn
  (defun mu-log (thunk)
    (with-current-buffer (messages-buffer)
      (let ((inhibit-read-only t)) (erase-buffer)))
    (let ((value (condition-case err (funcall thunk)
                   ((error quit) (list 'escaped err)))))
      (list value
            (with-current-buffer (messages-buffer)
              (replace-regexp-in-string " \\[[0-9]+ times\\]" "" (buffer-string))))))
  (defun mu-parse (symbol data)
    (with-temp-buffer
      (insert "abc def")
      (setq-local parse-sexp-lookup-properties t)
      (fset 'internal--syntax-propertize
            (lambda (&rest _)
              (setq syntax-propertize--done (point-max))
              (signal symbol data)))
      (setq syntax-propertize--done -1)
      (parse-partial-sexp 1 4)
      (point)))
  (mu-log (lambda () (let ((print-length 1)) (mu-parse 'error '("boom" 1 2))))))"#;
    let expect = expect_test::expect![[
        r##""OK (4 \"Error muted by safe_call: (internal--syntax-propertize ...) signaled (error ...)\\n\")""##
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// A nil `message-log-max` suppresses the line (src/xdisp.c:12325).
#[test]
fn oracle_safe_call_log_obeys_message_log_max() {
    let form = r#"(progn
  (defun mu-log (thunk)
    (with-current-buffer (messages-buffer)
      (let ((inhibit-read-only t)) (erase-buffer)))
    (let ((value (condition-case err (funcall thunk)
                   ((error quit) (list 'escaped err)))))
      (list value
            (with-current-buffer (messages-buffer)
              (replace-regexp-in-string " \\[[0-9]+ times\\]" "" (buffer-string))))))
  (defun mu-parse (symbol data)
    (with-temp-buffer
      (insert "abc def")
      (setq-local parse-sexp-lookup-properties t)
      (fset 'internal--syntax-propertize
            (lambda (&rest _)
              (setq syntax-propertize--done (point-max))
              (signal symbol data)))
      (setq syntax-propertize--done -1)
      (parse-partial-sexp 1 4)
      (point)))
  (mu-log (lambda () (let ((message-log-max nil)) (mu-parse 'error '("boom"))))))"#;
    let expect = expect_test::expect![[r##""OK (4 \"\")""##]];
    assert_oracle_parity_expect(form, expect);
}

/// The handler runs before `unbind_to`, so Lisp called by the logging sees
/// `inhibit-redisplay` bound (src/eval.c:3233-3241).
#[test]
fn oracle_safe_call_logs_before_its_bindings_are_undone() {
    let form = r#"(progn
  (defun mu-log (thunk)
    (with-current-buffer (messages-buffer)
      (let ((inhibit-read-only t)) (erase-buffer)))
    (let ((value (condition-case err (funcall thunk)
                   ((error quit) (list 'escaped err)))))
      (list value
            (with-current-buffer (messages-buffer)
              (replace-regexp-in-string " \\[[0-9]+ times\\]" "" (buffer-string))))))
  (defun mu-parse (symbol data)
    (with-temp-buffer
      (insert "abc def")
      (setq-local parse-sexp-lookup-properties t)
      (fset 'internal--syntax-propertize
            (lambda (&rest _)
              (setq syntax-propertize--done (point-max))
              (signal symbol data)))
      (setq syntax-propertize--done -1)
      (parse-partial-sexp 1 4)
      (point)))
  (let ((seen nil))
    (kill-buffer (messages-buffer))
    (fset 'messages-buffer-mode (lambda () (push inhibit-redisplay seen)))
    (list (mu-parse 'error '("boom")) seen inhibit-redisplay)))"#;
    let expect = expect_test::expect![[r##""OK (4 (t) nil)""##]];
    assert_oracle_parity_expect(form, expect);
}

/// The condition handler is gone when the logging runs, so its own error
/// escapes, with the bindings undone (src/eval.c:1787-1788).
#[test]
fn oracle_an_error_from_the_logging_escapes_safe_call() {
    let form = r#"(progn
  (defun mu-log (thunk)
    (with-current-buffer (messages-buffer)
      (let ((inhibit-read-only t)) (erase-buffer)))
    (let ((value (condition-case err (funcall thunk)
                   ((error quit) (list 'escaped err)))))
      (list value
            (with-current-buffer (messages-buffer)
              (replace-regexp-in-string " \\[[0-9]+ times\\]" "" (buffer-string))))))
  (defun mu-parse (symbol data)
    (with-temp-buffer
      (insert "abc def")
      (setq-local parse-sexp-lookup-properties t)
      (fset 'internal--syntax-propertize
            (lambda (&rest _)
              (setq syntax-propertize--done (point-max))
              (signal symbol data)))
      (setq syntax-propertize--done -1)
      (parse-partial-sexp 1 4)
      (point)))
  (kill-buffer (messages-buffer))
  (fset 'messages-buffer-mode (lambda () (error "mode boom")))
  (list (condition-case err (mu-parse 'error '("boom")) (error (list 'escaped err)))
        inhibit-redisplay))"#;
    let expect = expect_test::expect![[r##""OK ((escaped (error \"mode boom\")) nil)""##]];
    assert_oracle_parity_expect(form, expect);
}

/// `dsafe_eval_handler` logs with its own prefix (src/xdisp.c:3098-3104).
#[test]
fn oracle_redisplay_logs_a_failing_fontification_function() {
    let form = r#"(progn
  (defun mu-log (thunk)
    (with-current-buffer (messages-buffer)
      (let ((inhibit-read-only t)) (erase-buffer)))
    (let ((value (condition-case err (funcall thunk)
                   ((error quit) (list 'escaped err)))))
      (list value
            (with-current-buffer (messages-buffer)
              (replace-regexp-in-string " \\[[0-9]+ times\\]" "" (buffer-string))))))
  (defun mu-fontify (position) (error "font %S" position))
  (switch-to-buffer "fontify")
  (insert "hello")
  (setq-local fontification-functions '(mu-fontify))
  (mu-log (lambda () (window-text-pixel-size))))"#;
    let expect = expect_test::expect![[
        r##""OK ((5 . 1) \"Error during redisplay: (mu-fontify 1) signaled (error \\\"font 1\\\")\\n\")""##
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// A `(when FORM . SPEC)` condition is evaluated by `eval` with lexical
/// argument t, and that call is what the log shows (src/xdisp.c:3169-3173).
#[test]
fn oracle_redisplay_logs_a_failing_display_condition() {
    let form = r#"(progn
  (defun mu-log (thunk)
    (with-current-buffer (messages-buffer)
      (let ((inhibit-read-only t)) (erase-buffer)))
    (let ((value (condition-case err (funcall thunk)
                   ((error quit) (list 'escaped err)))))
      (list value
            (with-current-buffer (messages-buffer)
              (replace-regexp-in-string " \\[[0-9]+ times\\]" "" (buffer-string))))))
  (switch-to-buffer "when")
  (insert (propertize "hello" 'display '(when (error "when boom") . "X")))
  (mu-log (lambda () (window-text-pixel-size))))"#;
    let expect = expect_test::expect![[
        r##""OK ((5 . 1) \"Error during redisplay: (eval (error \\\"when boom\\\") t) signaled (error \\\"when boom\\\")\\n\")""##
    ]];
    assert_oracle_parity_expect(form, expect);
}
