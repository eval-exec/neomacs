//! Oracle parity for the Lisp functions `call-interactively` calls through
//! their function cells.
//!
//! GNU `Fcall_interactively` reaches these by name, with `calln (Qname, ...)`
//! (src/callint.c): `read-file-name` (233), `handle-shift-selection` (414),
//! `add-to-history` (336, 783), `read-number` (645), `use-region-p` (663),
//! `read-minibuffer` (704) and `eval-minibuffer` (709).  All of them are Lisp
//! in GNU 31, so rebinding or advising them changes what an interactive call
//! does, and their own Lisp (keymaps, history variables, `eval`'s binding
//! mode) is the behavior.

use crate::common::assert_oracle_parity_expect;

/// Every by-name call is observable: each rebound function records its
/// prompt and supplies the argument.  `^` runs before any argument is read,
/// and the record flag reaches `add-to-history` last.
#[test]
fn oracle_call_interactively_calls_its_lisp_functions_by_name() {
    let form = r#"
(let* ((hits nil)
       (names '(read-minibuffer eval-minibuffer read-number read-file-name
                use-region-p handle-shift-selection add-to-history))
       (saved (mapcar (lambda (f) (cons f (symbol-function f))) names)))
  (unwind-protect
      (progn
        (fset 'read-minibuffer
              (lambda (prompt &rest _) (push (list 'read-minibuffer prompt) hits) 'x-value))
        (fset 'eval-minibuffer
              (lambda (prompt &rest _) (push (list 'eval-minibuffer prompt) hits) 'X-value))
        (fset 'read-number
              (lambda (prompt &rest _) (push (list 'read-number prompt) hits) 7))
        (fset 'read-file-name
              (lambda (prompt &rest _) (push (list 'read-file-name prompt) hits) "/tmp/f"))
        (fset 'use-region-p (lambda () (push '(use-region-p) hits) nil))
        (fset 'handle-shift-selection (lambda () (push '(handle-shift-selection) hits) nil))
        (fset 'add-to-history (lambda (var &rest _) (push (list 'add-to-history var) hits)))
        (with-temp-buffer
          (list
           (call-interactively
            (lambda (&rest args) (interactive "^xX: \nXY: \nnN: \nfF: \nR") args)
            t)
           (reverse hits))))
    (dolist (s saved) (fset (car s) (cdr s)))))
"#;
    let expect = expect_test::expect![[
        r#""OK ((x-value X-value 7 \"/tmp/f\" nil nil) ((handle-shift-selection) (read-minibuffer \"X: \") (eval-minibuffer \"Y: \") (read-number \"N: \") (read-file-name \"F: \") (use-region-p) (add-to-history command-history)))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// `x` is `read-minibuffer` and `X` is `eval-minibuffer` (lisp/simple.el:
/// 1984-2001), read through the real minibuffer by a keyboard macro.  `x`
/// reads with READ=t, so trailing input signals `invalid-read-syntax`, and it
/// records `minibuffer-history`.  `X` uses `read--expression`, so it records
/// `read-expression-history`, and `eval` with dynamic binding, so the `let`
/// makes `y` bound.
#[test]
fn oracle_interactive_x_and_capital_x_use_their_lisp_readers() {
    let form = r#"
(let* ((seen nil)
       (old (keymap-lookup global-map "C-c z"))
       (probe (lambda (command keys)
                (fset 'neovm--cell-probe command)
                (setq minibuffer-history nil read-expression-history nil seen nil)
                (list (condition-case err
                          (progn (execute-kbd-macro (vconcat (kbd "C-c z") keys)) seen)
                        (error err))
                      (car minibuffer-history)
                      (car read-expression-history)))))
  (keymap-set global-map "C-c z" 'neovm--cell-probe)
  (unwind-protect
      (list
       (funcall probe (lambda (a) (interactive "x") (setq seen a)) "1 2\r")
       (funcall probe (lambda (a) (interactive "x") (setq seen a)) "(a b)\r")
       (funcall probe (lambda (a) (interactive "X") (setq seen a)) "(+ 1 2)\r")
       (funcall probe (lambda (a) (interactive "X") (setq seen a))
                "(let ((y 2)) (boundp 'y))\r"))
    (keymap-set global-map "C-c z" old)
    (fmakunbound 'neovm--cell-probe)))
"#;
    let expect = expect_test::expect![[
        r#""OK (((invalid-read-syntax \"Trailing garbage following expression\") \"1 2\" nil) ((a b) \"(a b)\" nil) (3 nil \"(+ 1 2)\") (t nil \"(let ((y 2)) (boundp 'y))\"))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU calls `add-to-history` unconditionally when it records a command,
/// for string specs and list specs alike, so an unbound one signals
/// `void-function`.  A call without the record flag records nothing.
#[test]
fn oracle_call_interactively_records_history_through_add_to_history() {
    let form = r#"
(let ((old (symbol-function 'add-to-history)))
  (unwind-protect
      (progn
        (fmakunbound 'add-to-history)
        (list (condition-case err
                  (call-interactively (lambda (n) (interactive "p") n) t)
                (error err))
              (condition-case err
                  (call-interactively (lambda (n) (interactive (list 5)) n) t)
                (error err))
              (call-interactively (lambda (n) (interactive "p") n))))
    (fset 'add-to-history old)))
"#;
    let expect = expect_test::expect![[
        r#""OK ((void-function add-to-history) (void-function add-to-history) 1)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
