//! Oracle parity for the values a string interactive spec shows to later
//! prompts.
//!
//! GNU `Fcall_interactively` keeps a `visargs' slot per argument and formats
//! each prompt with `Fformat_message (i - 1, visargs + 1)`, so a `%S' in a
//! later prompt sees what earlier letters stored there (src/callint.c:458-761).
//! Each letter fills its slot with a specific conversion of what it read:
//! `char-to-string' for `c', `key-description' for `k'/`K'/`U',
//! `number-to-string' for a minibuffer `n'/`N', the minibuffer text for
//! `v'/`x'/`X'/`z'/`Z', and the string read for `a'/`C'/`S'.  Every other
//! slot stays nil unless the argument is itself a string (callint.c:760).
//! No letter prints its argument.

use crate::common::assert_oracle_parity_expect;

/// The letters that read no minibuffer text.  The `n' reader goes through
/// the `read-number' function cell (callint.c:645), which records each
/// formatted prompt.  Strings come back as character lists so that the
/// `k' argument's control character prints as a number.
#[test]
fn oracle_interactive_visible_args_follow_each_control_letter() {
    let form = r#"
(with-temp-buffer
  (insert "hello world")
  (goto-char 3)
  (set-mark 7)
  (let ((prompts nil)
        (old (symbol-function 'read-number))
        (unread-command-events (list ?a ?\C-a ?\C-b))
        (current-prefix-arg '(4)))
    (unwind-protect
        (progn
          (fset 'read-number (lambda (prompt &rest _) (push prompt prompts) 42))
          (list
           (call-interactively
            (lambda (&rest args)
              (interactive "P\np\nN\nd\nm\nr\ni\nc\nk\nK\nU\nn\nnLast %S|%S|%S|%S|%S|%S|%S|%S|%S|%S|%S|%S|%S: ")
              (mapcar (lambda (a)
                        (cond ((markerp a) (marker-position a))
                              ((stringp a) (string-to-list a))
                              (t a)))
                      args)))
           (nreverse prompts)))
      (fset 'read-number old))))
"#;
    let expect = expect_test::expect![[
        r#""OK (((4) 4 4 3 7 3 7 nil 97 (1) [2] nil 42 42) (\"\" \"Last nil|nil|nil|nil|nil|nil|nil|nil|\\\"a\\\"|\\\"C-a\\\"|\\\"C-b\\\"|nil|\\\"42\\\": \"))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// A large, heavily shared argument is not printed.  A `P' prefix argument
/// and an `e' event leave their slots nil, so a prompt after them reads
/// `nil nil' however big the objects are.  The cons DAG is 2^20 leaves wide
/// when printed without sharing, and it is neither circular nor deeper than
/// the printer's depth limit.
#[test]
fn oracle_interactive_visible_args_never_print_large_arguments() {
    let form = r#"
(let ((tree 'leaf)
      (prompts nil)
      (old (symbol-function 'read-number)))
  (dotimes (_ 20) (setq tree (cons tree tree)))
  (unwind-protect
      (progn
        (fset 'read-number (lambda (prompt &rest _) (push prompt prompts) 7))
        (let ((current-prefix-arg tree))
          (list
           (call-interactively
            (lambda (raw event n)
              (interactive "P\ne\nnAfter %S %S: ")
              (list (eq raw tree) (eq (cadr event) tree) n))
            nil (vector (list 'mouse-1 tree)))
           (mapcar (lambda (p) (if (< (length p) 200) p (list 'long (length p))))
                   prompts))))
    (fset 'read-number old)))
"#;
    let expect = expect_test::expect![[r#""OK ((t t 7) (\"After nil nil: \"))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The minibuffer letters show the text that was typed, which is GNU's
/// `last_minibuf_string' (src/minibuf.c:944), and not a printed value:
/// `x' shows `(1   2)' with its spacing, and `X' shows `(+ 1 2)' rather
/// than 3.  `S' shows the string it read, not the interned symbol's name:
/// the symbol already exists with a `face'd name, and the prompt that
/// formats the plain read string carries no `face'.  A keyboard macro
/// drives the reads, because in batch only a macro reaches `read_minibuf''s
/// minibuffer instead of standard input.
#[test]
fn oracle_interactive_visible_args_show_minibuffer_text() {
    let form = r#"
(let ((prompts nil)
      (seen nil)
      (old (symbol-function 'read-number))
      (old-binding (keymap-lookup global-map "C-c z")))
  (intern (propertize "neovm--visargs-wo" 'face 'bold))
  (fset 'neovm--visargs-command
        (lambda (expr value text sym n)
          (interactive "xExpr: \nXEval: \nsText: \nSSym: \nnLast %S|%S|%S|%s: ")
          (setq seen (list expr value text sym n))))
  (keymap-set global-map "C-c z" 'neovm--visargs-command)
  (unwind-protect
      (progn
        (fset 'read-number (lambda (prompt &rest _) (push prompt prompts) 5))
        (execute-kbd-macro
         (vconcat (kbd "C-c z") "(1   2)\r" "(+ 1 2)\r" "hi\r" "neovm--visargs-wo\r"))
        (list seen
              (mapcar (lambda (p) (list (substring-no-properties p)
                                        (next-single-property-change 0 'face p)))
                      (nreverse prompts))))
    (fset 'read-number old)
    (keymap-set global-map "C-c z" old-binding)
    (fmakunbound 'neovm--visargs-command)))
"#;
    let expect = expect_test::expect![[
        r#""OK (((1 2) 3 \"hi\" neovm--visargs-wo 5) ((\"Last \\\"(1   2)\\\"|\\\"(+ 1 2)\\\"|\\\"hi\\\"|neovm--visargs-wo: \" nil)))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
