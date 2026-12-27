//! GNU Emacs 31.1 parity for valid-input divergences (PR #1485).
//!
//! Each case is a deterministic `--batch -Q` form. The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fmap_keymap` (`src/keymap.c:639-641`) calls `map-keymap-sorted`
/// when SORT-FIRST is non-nil.
#[test]
fn oracle_map_keymap_sort_first_calls_map_keymap_sorted() {
    let form = r#"(let ((m (make-sparse-keymap))
      log)
  (define-key m "b" 'b)
  (define-key m "a" 'a)
  (fset 'map-keymap-sorted (lambda (&rest _) (push 'sorted log)))
  (map-keymap #'ignore m t)
  log)"#;
    let expect = expect_test::expect![[r#""OK (sorted)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdefvaralias` (`src/eval.c:688-700`) warns through
/// `display-warning` when aliasing overwrites a bound value.
#[test]
fn oracle_defvaralias_warns_when_overwriting_bound_value() {
    let form = r#"(let (log)
  (fset 'display-warning (lambda (&rest a) (push a log)))
  (defvar dw-a 1)
  (defvar dw-b 2)
  (defvaralias 'dw-a 'dw-b)
  log)"#;
    let expect = expect_test::expect![[
        r#""OK (((defvaralias losing-value dw-a) \"Overwriting value of ‘dw-a’ by aliasing to ‘dw-b’\"))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fself_insert_command` (`src/cmds.c:287-288`) calls
/// `undo-auto-amalgamate` when N is less than 2, including N = 0, and
/// still runs `post-self-insert-hook`.
#[test]
fn oracle_self_insert_command_zero_amalgamates_and_runs_hook() {
    let form = r#"(with-temp-buffer
  (let (log)
    (fset 'undo-auto-amalgamate (lambda () (push 'amalg log)))
    (let ((post-self-insert-hook (list (lambda () (push 'post log)))))
      (self-insert-command 0 ?a))
    (nreverse log)))"#;
    let expect = expect_test::expect![[r#""OK (amalg post)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `back_comment` lossage (`src/syntax.c:919-931`) asks
/// `find_defun_start`, which calls `syntax-ppss` when
/// `comment-use-syntax-ppss` is non-nil (`src/syntax.c:600-603`).
#[test]
fn oracle_forward_comment_backward_calls_syntax_ppss() {
    let form = r#"(with-temp-buffer
  (emacs-lisp-mode)
  (insert "a ; b \" c\n")
  (let (log
        (orig (symbol-function 'syntax-ppss)))
    (fset 'syntax-ppss
          (lambda (&rest a)
            (push a log)
            (apply orig a)))
    (goto-char (point-max))
    (forward-comment -1)
    (length log)))"#;
    let expect = expect_test::expect![[r#""OK 1""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdocumentation` (`src/doc.c:378-379`) calls
/// `substitute-command-keys` even when the docstring is nil.
#[test]
fn oracle_documentation_nil_still_substitutes_command_keys() {
    let form = r#"(progn
  (defun my-nodoc () nil)
  (let (log)
    (fset 'substitute-command-keys
          (lambda (s &rest _)
            (push (list 'called s) log)
            s))
    (documentation 'my-nodoc)
    log))"#;
    let expect = expect_test::expect![[r#""OK ((called nil))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Finteractive_form` (`src/data.c:1210-1213`) calls
/// `oclosure-interactive-form` for an OClosure and lets its errors
/// propagate.
#[test]
fn oracle_interactive_form_propagates_oclosure_interactive_form_error() {
    let form = r#"(progn
  (fset 'oclosure-interactive-form (lambda (_f) (error "boom")))
  (condition-case e
      (interactive-form (make-byte-code nil "\300\207" [1] 1 'tag))
    (error (list 'err e))))"#;
    let expect = expect_test::expect![[r#""OK (err (error \"boom\"))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `run_undoable_change` (`src/insdel.c:2106`) calls
/// `undo-auto--undoable-change` with no `fboundp` guard.
#[test]
fn oracle_insert_signals_when_undoable_change_is_unbound() {
    let form = r#"(with-temp-buffer
  (buffer-enable-undo)
  (let ((orig (symbol-function 'undo-auto--undoable-change)))
    (fmakunbound 'undo-auto--undoable-change)
    (prog1 (condition-case e (progn (insert "x") 'ok) (error e))
      (fset 'undo-auto--undoable-change orig))))"#;
    let expect = expect_test::expect![[r#""OK (void-function undo-auto--undoable-change)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdescribe_buffer_bindings` (`src/keymap.c:2900-3002`) describes
/// `overriding-terminal-local-map` and still describes the major-mode
/// map afterwards.
#[test]
fn oracle_describe_buffer_bindings_keeps_major_mode_under_terminal_map() {
    let form = r#"(with-temp-buffer
  (use-local-map (make-sparse-keymap))
  (let (log)
    (fset 'help--describe-map-tree
          (lambda (_m _p _s _pre title &rest _) (push title log)))
    (let ((overriding-terminal-local-map (make-sparse-keymap)))
      (describe-buffer-bindings (current-buffer)))
    (list (length log)
          (and (seq-find (lambda (s) (string-search "Major Mode Bindings" s))
                         log)
               t))))"#;
    let expect = expect_test::expect![[r#""OK (6 t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `parse_sexp_propertize` (`src/syntax.c:487-494`) uses
/// `safe_calln`, so a Lisp error from `internal--syntax-propertize`
/// becomes "did not move syntax-propertize--done".
#[test]
fn oracle_scan_lists_mutes_syntax_propertize_error() {
    let form = r#"(with-temp-buffer
  (insert "(a b)")
  (setq-local parse-sexp-lookup-properties t)
  (setq-local syntax-propertize-function #'ignore)
  (fset 'internal--syntax-propertize (lambda (_p) (error "boom")))
  (goto-char 1)
  (condition-case e (scan-lists 1 1 0) (error e)))"#;
    let expect = expect_test::expect![[
        r#""OK (error \"internal--syntax-propertize did not move syntax-propertize--done\")""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fself_insert_command` (`src/cmds.c:297-299`, `489-494`) clears
/// `undo-auto--this-command-amalgamating` when `internal-auto-fill`
/// returns non-nil.
#[test]
fn oracle_self_insert_auto_fill_clears_amalgamating() {
    let form = r#"(with-temp-buffer
  (setq-local auto-fill-function #'ignore)
  (fset 'internal-auto-fill (lambda () t))
  (self-insert-command 1 ?\s)
  undo-auto--this-command-amalgamating)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdocumentation` (`src/doc.c:359`) calls `function-documentation`
/// and signals when that function is unbound.
#[test]
fn oracle_documentation_signals_when_function_documentation_is_unbound() {
    let form = r#"(progn
  (fmakunbound 'function-documentation)
  (condition-case e (documentation 'car t) (error (car e))))"#;
    let expect = expect_test::expect![[r#""OK void-function""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `command_loop_1` (`src/keyboard.c:1512-1534`) calls `undefined`
/// without calling `undo-auto--add-boundary` when `pre-command-hook`
/// clears `this-command` to nil.
#[test]
fn oracle_nil_this_command_skips_undo_boundary() {
    let form = r#"(let (log)
  (fset 'undo-auto--add-boundary (lambda () (push 'boundary log)))
  (fset 'undefined (lambda () (interactive) (push 'undefined log)))
  (let ((pre-command-hook (list (lambda () (setq this-command nil)))))
    (execute-kbd-macro "a"))
  (nreverse log))"#;
    let expect = expect_test::expect![[r#""OK (undefined)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `command_loop_1` (`src/keyboard.c:1608-1611`) calls
/// `deactivate-mark` and lets its errors propagate.
#[test]
fn oracle_deactivate_mark_error_propagates_from_command_loop() {
    let form = r#"(progn
  (fset 'deactivate-mark (lambda (&rest _) (error "boom")))
  (global-set-key [f5]
                  (lambda () (interactive)
                    (set-mark (point))
                    (setq deactivate-mark t)))
  (condition-case e
      (progn (execute-kbd-macro [f5]) 'survived)
    (error e)))"#;
    let expect = expect_test::expect![[r#""OK (error \"boom\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `command_loop_1` (`src/keyboard.c:1530-1532`) calls
/// `undo-auto--add-boundary` with no error guard, so its errors
/// propagate.
#[test]
fn oracle_undo_auto_add_boundary_error_propagates_from_command_loop() {
    let form = r#"(progn
  (fset 'undo-auto--add-boundary (lambda () (error "boom")))
  (condition-case e
      (progn (execute-kbd-macro "a") (list 'survived (buffer-string)))
    (error e)))"#;
    let expect = expect_test::expect![[r#""OK (error \"boom\")""#]];
    assert_oracle_parity_expect(form, expect);
}
