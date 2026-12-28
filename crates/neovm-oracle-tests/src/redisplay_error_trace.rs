//! Oracle parity for `backtrace-on-redisplay-error` (emacs-31.1,
//! a360712c9d272d950d8d8255ef74570f7e90b7d9, src/xdisp.c `dsafe_calln`).
//!
//! The rows keep the first trace, from its `Error:` line to the redisplaying
//! primitive: the header carries the time, the frames below belong to the
//! test harness, and redisplay may retry the form.

use crate::common::assert_oracle_parity_expect;

/// A non-nil `backtrace-on-redisplay-error` writes the live backtrace of the
/// error to `*Redisplay-trace*` and queues a warning
/// (src/xdisp.c:3144-3164, lisp/emacs-lisp/debug-early.el).
#[test]
fn oracle_redisplay_error_is_traced() {
    let form = r#"(progn
  (defun rt-boom () (error "when boom"))
  (defun rt-show (form)
    (switch-to-buffer "trace")
    (erase-buffer)
    (insert (propertize "hello" 'display (cons 'when (cons form "X"))))
    (setq delayed-warnings-list nil)
    (window-text-pixel-size)
    (list (when (get-buffer "*Redisplay-trace*")
            (with-current-buffer "*Redisplay-trace*"
              (goto-char (point-min))
              (re-search-forward "^Error: ")
              (let ((start (match-beginning 0)))
                (search-forward "window-text-pixel-size()")
                (buffer-substring start (point)))))
          (car delayed-warnings-list)))
  (setq backtrace-on-redisplay-error t)
  (rt-show '(rt-boom)))"#;
    let expect = expect_test::expect![[
        r##""OK (\"Error: error (\\\"when boom\\\")\\n  signal(error (\\\"when boom\\\"))\\n  error(\\\"when boom\\\")\\n  rt-boom()\\n  eval((rt-boom) t)\\n  window-text-pixel-size()\" (error \"Error in a redisplay Lisp hook.  See buffer *Redisplay-trace*\"))""##
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// With the variable nil the error is only logged.
#[test]
fn oracle_redisplay_error_is_not_traced_by_default() {
    let form = r#"(progn
  (defun rt-boom () (error "when boom"))
  (defun rt-show (form)
    (switch-to-buffer "trace")
    (erase-buffer)
    (insert (propertize "hello" 'display (cons 'when (cons form "X"))))
    (setq delayed-warnings-list nil)
    (window-text-pixel-size)
    (list (when (get-buffer "*Redisplay-trace*")
            (with-current-buffer "*Redisplay-trace*"
              (goto-char (point-min))
              (re-search-forward "^Error: ")
              (let ((start (match-beginning 0)))
                (search-forward "window-text-pixel-size()")
                (buffer-substring start (point)))))
          (car delayed-warnings-list)))
  (rt-show '(rt-boom)))"#;
    let expect = expect_test::expect![[r##""OK (nil nil)""##]];
    assert_oracle_parity_expect(form, expect);
}

/// The tracing handler covers `error` only; a muted quit leaves no trace.
#[test]
fn oracle_redisplay_quit_is_not_traced() {
    let form = r#"(progn
  (defun rt-boom () (error "when boom"))
  (defun rt-show (form)
    (switch-to-buffer "trace")
    (erase-buffer)
    (insert (propertize "hello" 'display (cons 'when (cons form "X"))))
    (setq delayed-warnings-list nil)
    (window-text-pixel-size)
    (list (when (get-buffer "*Redisplay-trace*")
            (with-current-buffer "*Redisplay-trace*"
              (goto-char (point-min))
              (re-search-forward "^Error: ")
              (let ((start (match-beginning 0)))
                (search-forward "window-text-pixel-size()")
                (buffer-substring start (point)))))
          (car delayed-warnings-list)))
  (setq backtrace-on-redisplay-error t)
  (rt-show '(signal 'quit nil)))"#;
    let expect = expect_test::expect![[r##""OK (nil nil)""##]];
    assert_oracle_parity_expect(form, expect);
}

/// An error the form handles itself never reaches the tracing handler.
#[test]
fn oracle_redisplay_handled_error_is_not_traced() {
    let form = r#"(progn
  (defun rt-boom () (error "when boom"))
  (defun rt-show (form)
    (switch-to-buffer "trace")
    (erase-buffer)
    (insert (propertize "hello" 'display (cons 'when (cons form "X"))))
    (setq delayed-warnings-list nil)
    (window-text-pixel-size)
    (list (when (get-buffer "*Redisplay-trace*")
            (with-current-buffer "*Redisplay-trace*"
              (goto-char (point-min))
              (re-search-forward "^Error: ")
              (let ((start (match-beginning 0)))
                (search-forward "window-text-pixel-size()")
                (buffer-substring start (point)))))
          (car delayed-warnings-list)))
  (setq backtrace-on-redisplay-error t)
  (rt-show '(condition-case nil (rt-boom) (error nil))))"#;
    let expect = expect_test::expect![[r##""OK (nil nil)""##]];
    assert_oracle_parity_expect(form, expect);
}

/// `safe_funcall` has no tracing mode, unlike `dsafe_calln`
/// (src/eval.c:3229-3242).
#[test]
fn oracle_safe_call_error_is_not_traced() {
    let form = r#"(progn
  (defun rt-boom () (error "when boom"))
  (defun rt-show (form)
    (switch-to-buffer "trace")
    (erase-buffer)
    (insert (propertize "hello" 'display (cons 'when (cons form "X"))))
    (setq delayed-warnings-list nil)
    (window-text-pixel-size)
    (list (when (get-buffer "*Redisplay-trace*")
            (with-current-buffer "*Redisplay-trace*"
              (goto-char (point-min))
              (re-search-forward "^Error: ")
              (let ((start (match-beginning 0)))
                (search-forward "window-text-pixel-size()")
                (buffer-substring start (point)))))
          (car delayed-warnings-list)))
  (setq backtrace-on-redisplay-error t)
  (fset 'internal--syntax-propertize
        (lambda (&rest _)
          (setq syntax-propertize--done (point-max))
          (rt-boom)))
  (with-temp-buffer
    (insert "abc def")
    (setq-local parse-sexp-lookup-properties t)
    (setq syntax-propertize--done -1)
    (parse-partial-sexp 1 4))
  (get-buffer "*Redisplay-trace*"))"#;
    let expect = expect_test::expect![[r##""OK nil""##]];
    assert_oracle_parity_expect(form, expect);
}
