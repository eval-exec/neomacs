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

/// GNU `Frename_buffer` (`src/buffer.c:1723-1725`) calls
/// `rename-auto-save-file` when the buffer has no visited file and an
/// auto-save name.
#[test]
fn oracle_rename_buffer_calls_rename_auto_save_file() {
    let form = r#"(let (calls)
  (with-temp-buffer
    (setq buffer-auto-save-file-name "/tmp/probe-ras#")
    (advice-add 'rename-auto-save-file :override
                (lambda () (push 'ras calls)))
    (rename-buffer "probe-ras-2"))
  calls)"#;
    let expect = expect_test::expect![[r#""OK (ras)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Frename_buffer` (`src/buffer.c:1729`) calls
/// `uniquify--rename-buffer-advice` with the requested name and UNIQUE.
#[test]
fn oracle_rename_buffer_calls_uniquify_advice() {
    let form = r#"(let (calls)
  (advice-add 'uniquify--rename-buffer-advice :before
              (lambda (&rest a) (push a calls)))
  (with-temp-buffer
    (rename-buffer "probe-u"))
  calls)"#;
    let expect = expect_test::expect![[r#""OK ((\"probe-u\" nil))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fother_buffer` (`src/buffer.c:1796-1799`) recreates `*scratch*`
/// through `get-scratch-buffer-create`, which puts the buffer in
/// `lisp-interaction-mode`.
#[test]
fn oracle_other_buffer_recreates_scratch_in_lisp_interaction_mode() {
    let form = r#"(let ((keep (get-buffer-create "probe")))
  (dolist (b (buffer-list))
    (unless (or (eq b keep) (string-prefix-p " " (buffer-name b)))
      (ignore-errors (kill-buffer b))))
  (set-buffer keep)
  (other-buffer keep)
  (list (buffer-live-p (get-buffer "*scratch*"))
        (and (get-buffer "*scratch*")
             (buffer-local-value 'major-mode (get-buffer "*scratch*")))))"#;
    let expect = expect_test::expect![[r#""OK (t lisp-interaction-mode)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `message_dolog` (`src/xdisp.c:12343-12347`) puts a newly
/// created messages buffer in `messages-buffer-mode`.
#[test]
fn oracle_messages_buffer_starts_in_messages_buffer_mode() {
    let form = r#"(let ((messages-buffer-name "*probe-log*"))
  (message "x")
  (with-current-buffer "*probe-log*" major-mode))"#;
    let expect = expect_test::expect![[r#""OK messages-buffer-mode""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Finsert_file_contents` with REPLACE (`src/fileio.c:4215-4217`)
/// records window points through `get_window_points_and_markers`, which
/// calls `get-buffer-window-list` (`src/fileio.c:3984-3986`).
#[test]
fn oracle_insert_file_contents_replace_lists_buffer_windows() {
    let form = r#"(let ((f (make-temp-file "ifc" nil nil "abc\n"))
      (n 0))
  (unwind-protect
      (progn
        (advice-add 'get-buffer-window-list :before
                    (lambda (&rest _) (setq n (1+ n))))
        (with-temp-buffer
          (insert-file-contents f nil nil nil t))
        n)
    (ignore-errors (delete-file f))))"#;
    let expect = expect_test::expect![[r#""OK 1""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Frename_file` on EXDEV (`src/fileio.c:2826-2846`) moves a
/// directory by calling `copy-directory` and then `delete-directory`.
#[cfg(target_os = "linux")]
#[test]
fn oracle_rename_file_cross_device_directory_calls_copy_and_delete() {
    use std::os::unix::fs::MetadataExt;

    let (Ok(tmp_meta), Ok(shm_meta)) = (std::fs::metadata("/tmp"), std::fs::metadata("/dev/shm"))
    else {
        return;
    };
    if tmp_meta.dev() == shm_meta.dev() {
        return;
    }

    let form = r#"(let* ((src (let ((temporary-file-directory "/tmp"))
                  (make-temp-file "rfsrc-" t)))
       (dst-parent (let ((temporary-file-directory "/dev/shm"))
                     (make-temp-file "rfdst-parent-" t)))
       (dst (expand-file-name "dst" dst-parent))
       calls)
  (unwind-protect
      (progn
        (advice-add 'copy-directory :before
                    (lambda (&rest _) (push 'copy calls)))
        (advice-add 'delete-directory :before
                    (lambda (&rest _) (push 'del calls)))
        (rename-file src dst)
        (nreverse calls))
    (ignore-errors (when (file-exists-p src) (delete-directory src t)))
    (ignore-errors (when (file-exists-p dst-parent) (delete-directory dst-parent t)))))"#;
    let expect = expect_test::expect![[r#""OK (copy del)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `auto_save_error` (`src/fileio.c:6243`) calls `display-warning`
/// unconditionally and lets `void-function` propagate out of `do-auto-save`.
#[test]
fn oracle_do_auto_save_signals_when_display_warning_is_unbound() {
    let form = r#"(with-temp-buffer
  (insert "x")
  (setq buffer-auto-save-file-name "/nonexistent-neovm-dir/as")
  (fmakunbound 'display-warning)
  (list (condition-case e (progn (do-auto-save t) 'done) (error e))
        (recent-auto-save-p)))"#;
    let expect = expect_test::expect![[r#""OK ((void-function display-warning) nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `make_lock_file_name` (`src/filelock.c:558`) calls the
/// `make-lock-file-name` cell and signals when it is unbound.
#[test]
fn oracle_lock_file_signals_when_make_lock_file_name_is_unbound() {
    let form = r#"(let ((create-lockfiles t)
      (f (make-temp-file "lk")))
  (unwind-protect
      (progn
        (fmakunbound 'make-lock-file-name)
        (condition-case e (lock-file f) (error (car e))))
    (ignore-errors (delete-file f))))"#;
    let expect = expect_test::expect![[r#""OK void-function""#]];
    assert_oracle_parity_expect(form, expect);
}
