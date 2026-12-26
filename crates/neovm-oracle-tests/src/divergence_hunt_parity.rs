//! GNU Emacs 31.1 parity for valid-input divergences.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `set_initial_minibuffer_mode` (`src/emacs.c:2635`,
/// `src/minibuf.c:2248-2251`, `1005-1021`) puts ` *Minibuf-0*` in
/// `minibuffer-inactive-mode` before the command loop.
#[test]
fn oracle_minibuf0_starts_in_minibuffer_inactive_mode() {
    let form = r#"(with-current-buffer " *Minibuf-0*" major-mode)"#;
    let expect = expect_test::expect![[r#""OK minibuffer-inactive-mode""#]];
    assert_oracle_parity_expect(form, expect);
}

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

/// GNU `Fother_window_for_scrolling` (`src/window.c:7071-7076`) uses
/// `other-window-scroll-buffer`, displaying that buffer when needed.
#[test]
fn oracle_other_window_for_scrolling_honors_scroll_buffer() {
    let form = r#"(progn
  (split-window)
  (let* ((log nil)
         (other-window-scroll-buffer (get-buffer-create "osb")))
    (advice-add 'display-buffer :before
                (lambda (&rest a) (push (cdr a) log)))
    (list (buffer-name (window-buffer (other-window-for-scrolling)))
          log)))"#;
    let expect = expect_test::expect![[r#""OK (\"osb\" ((t nil)))""#]];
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

/// GNU `Finsert_file_contents` with REPLACE (`src/fileio.c:4215-4217`)
/// records window points through `get_window_points_and_markers`, which
/// calls `get-buffer-window-list` (`src/fileio.c:3984-3986`).
#[test]
fn oracle_insert_file_contents_replace_lists_buffer_windows() {
    let form = r#"(let ((f (make-temp-file "ifc" nil nil "abc\n"))
      (n 0))
  (advice-add 'get-buffer-window-list :before
              (lambda (&rest _) (setq n (1+ n))))
  (with-temp-buffer
    (insert-file-contents f nil nil nil t))
  n)"#;
    let expect = expect_test::expect![[r#""OK 1""#]];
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

/// GNU `set_window_buffer` (`src/window.c:4475`) calls
/// `record-window-buffer` after switching the window's buffer.
#[test]
fn oracle_set_window_buffer_calls_record_window_buffer() {
    let form = r#"(let ((n 0))
  (advice-add 'record-window-buffer :before
              (lambda (&rest _) (setq n (1+ n))))
  (set-window-buffer nil (get-buffer-create "rb"))
  n)"#;
    let expect = expect_test::expect![[r#""OK 1""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fkill_buffer` (`src/buffer.c:2031`) always calls
/// `replace_buffer_in_windows`, which calls the Lisp function when it is
/// bound (`src/window.c:3722-3727`).  `kill-buffer-quit-windows` does not
/// skip that call.
#[test]
fn oracle_kill_buffer_quit_windows_still_replaces_buffer_in_windows() {
    let form = r#"(let ((kill-buffer-quit-windows t)
      (n 0))
  (advice-add 'replace-buffer-in-windows :before
              (lambda (&rest _) (setq n (1+ n))))
  (kill-buffer (get-buffer-create "kq"))
  n)"#;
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

/// GNU `character_name_to_code` (`src/lread.c:2584-2587`) calls the
/// current `char-from-name` cell for a `\N{NAME}` that is not `U+XXXX`.
#[test]
fn oracle_read_character_name_calls_char_from_name() {
    let form = r#"(let (log)
  (fset 'char-from-name
        (lambda (&rest a)
          (push a log)
          ?Z))
  (list (read "?\\N{NOT A REAL NAME}") log))"#;
    let expect = expect_test::expect![[r#""OK (90 ((\"NOT A REAL NAME\" t)))""#]];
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

/// GNU `make_lock_file_name` (`src/filelock.c:558`) calls the
/// `make-lock-file-name` cell and signals when it is unbound.
#[test]
fn oracle_lock_file_signals_when_make_lock_file_name_is_unbound() {
    let form = r#"(let ((create-lockfiles t)
      (f (make-temp-file "lk")))
  (fmakunbound 'make-lock-file-name)
  (condition-case e (lock-file f) (error (car e))))"#;
    let expect = expect_test::expect![[r#""OK void-function""#]];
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

/// GNU `Fdelete_other_windows_internal` (`src/window.c:3672-3673`)
/// calls `window--pixel-to-total` for both axes after replacing the
/// root.
#[test]
fn oracle_delete_other_windows_internal_calls_pixel_to_total() {
    let form = r#"(progn
  (split-window)
  (let ((n 0))
    (advice-add 'window--pixel-to-total :before
                (lambda (&rest _) (setq n (1+ n))))
    (delete-other-windows-internal)
    n))"#;
    let expect = expect_test::expect![[r#""OK 2""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `record-window-buffer` (`lisp/window.el:4631-4633`) copies the
/// window-point marker with `window-point-insertion-type`.
#[test]
fn oracle_record_window_buffer_preserves_point_insertion_type() {
    let form = r#"(with-current-buffer "*scratch*"
  (set-window-buffer nil (current-buffer))
  (setq-local window-point-insertion-type t)
  (set-window-buffer nil (get-buffer-create "rb"))
  (marker-insertion-type (nth 2 (car (window-prev-buffers)))))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
