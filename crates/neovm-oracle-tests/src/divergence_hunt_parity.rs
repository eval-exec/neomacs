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

/// GNU `Fkill_buffer` (`src/buffer.c:2031`) always calls
/// `replace_buffer_in_windows`, which calls the Lisp function when it is
/// bound (`src/window.c:3722-3727`). `kill-buffer-quit-windows` does not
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

/// GNU `Fdelete_other_windows_internal` with an explicit ROOT
/// (`src/window.c:3595-3624`) calls `window--resize-root-window` for
/// both axes.
#[test]
fn oracle_delete_other_windows_internal_root_calls_resize_root_window() {
    let form = r#"(progn
  (split-window)
  (split-window nil nil t)
  (let ((n 0))
    (advice-add 'window--resize-root-window :before
                (lambda (&rest _) (setq n (1+ n))))
    (delete-other-windows-internal (window-parent (selected-window)))
    n))"#;
    let expect = expect_test::expect![[r#""OK 2""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fset_frame_size` (`src/frame.c:4639`) goes through
/// `adjust_frame_size`, which resizes the root window by calling
/// `window--resize-root-window` (`src/window.c:5097-5099`).
#[test]
fn oracle_set_frame_size_calls_resize_root_window() {
    let form = r#"(progn
  (split-window)
  (let ((n 0))
    (advice-add 'window--resize-root-window :before
                (lambda (&rest _) (setq n (1+ n))))
    (set-frame-size nil 100 40)
    n))"#;
    let expect = expect_test::expect![[r#""OK 2""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fother_window_for_scrolling` (`src/window.c:7094`) compares the
/// resolved window against the LIVE `selected_window` after calling
/// `other-window-scroll-default`, so a callback that selects and returns
/// another window signals "There is no other window".
#[test]
fn oracle_other_window_for_scrolling_checks_live_selected_window() {
    let form = r#"(let* ((w2 (split-window))
       (other-window-scroll-default
        (lambda ()
          (select-window w2)
          w2)))
  (condition-case e
      (other-window-for-scrolling)
    (error e)))"#;
    let expect = expect_test::expect![[r#""OK (error \"There is no other window\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fset_window_configuration` (`src/window.c:8049-8053`) deletes a
/// restored window whose dedicated buffer was killed, through
/// `window-deletable-p` (`src/window.c:2682-2683`).
#[test]
fn oracle_set_window_configuration_deletes_dead_dedicated_window() {
    let form = r#"(let* ((b (get-buffer-create "dw"))
       (w2 (split-window))
       cfg
       (n 0))
  (set-window-buffer w2 b)
  (set-window-dedicated-p w2 t)
  (setq cfg (current-window-configuration))
  (delete-window w2)
  (kill-buffer b)
  (advice-add 'window-deletable-p :before
              (lambda (&rest _) (setq n (1+ n))))
  (set-window-configuration cfg)
  (list n (length (window-list))))"#;
    let expect = expect_test::expect![[r#""OK (1 1)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `set_initial_minibuffer_mode` (`src/emacs.c:2635`,
/// `src/minibuf.c:2248-2251`, `1005-1021`) puts ` *Minibuf-0*` in
/// `minibuffer-inactive-mode` before the command loop.
#[test]
fn oracle_minibuf0_starts_in_minibuffer_inactive_mode() {
    let form = r#"(with-current-buffer " *Minibuf-0*" major-mode)"#;
    let expect = expect_test::expect![[r#""OK minibuffer-inactive-mode""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `read_char` (`src/keyboard.c:3389-3397`) calls `help-form-show`
/// when `help-form` is non-nil and the next event is `help-char`.
#[test]
fn oracle_read_char_calls_help_form_show() {
    let form = r#"(let (log)
  (fset 'help-form-show (lambda () (push 'shown log)))
  (let ((help-form t)
        (unread-command-events (list help-char ?a)))
    (list (read-char) log)))"#;
    let expect = expect_test::expect![[r#""OK (97 (shown))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fread_buffer` (`src/minibuf.c:1565-1571`) builds its prompt with
/// `format-prompt` and records history in `buffer-name-history`.
#[test]
fn oracle_read_buffer_calls_format_prompt_and_buffer_name_history() {
    let form = r#"(let (calls)
  (advice-add 'format-prompt :before
              (lambda (&rest a) (push a calls)))
  (setq buffer-name-history nil
        minibuffer-history nil)
  (global-set-key [f5]
                  (lambda () (interactive)
                    (read-buffer "B: " '("*scratch*" "x"))))
  (execute-kbd-macro [f5 return])
  (list calls buffer-name-history))"#;
    let expect = expect_test::expect![[r#""OK (((\"B\" \"*scratch*\")) (\"*scratch*\"))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `read_minibuf` (`src/minibuf.c:692`) calls `record-window-buffer`
/// on the minibuffer window before reading.
#[test]
fn oracle_read_from_minibuffer_calls_record_window_buffer() {
    let form = r#"(let (calls)
  (advice-add 'record-window-buffer :before
              (lambda (&rest a) (push a calls)))
  (global-set-key [f5]
                  (lambda () (interactive)
                    (read-from-minibuffer "x: ")))
  (execute-kbd-macro [f5 ?a return])
  (length calls))"#;
    let expect = expect_test::expect![[r#""OK 1""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `read_minibuf` (`src/minibuf.c:772-778`, `897-899`) inherits
/// `current-input-method` and calls `activate-input-method` when
/// INHERIT-INPUT-METHOD is non-nil.
#[test]
fn oracle_read_from_minibuffer_inherits_input_method() {
    let form = r#"(let (calls)
  (advice-add 'activate-input-method :override
              (lambda (im) (push im calls)))
  (global-set-key [f5]
                  (lambda () (interactive)
                    (with-temp-buffer
                      (setq current-input-method "probe-im")
                      (read-from-minibuffer "x: " nil nil nil nil nil t))))
  (execute-kbd-macro [f5 ?a return])
  calls)"#;
    let expect = expect_test::expect![[r#""OK (\"probe-im\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fread_from_minibuffer` (`src/minibuf.c:1370-1373`, `973-974`)
/// treats HIST `t` as the history variable `t` and still calls
/// `add-to-history`, passing the same string object it returns.
#[test]
fn oracle_read_from_minibuffer_hist_t_still_calls_add_to_history() {
    let form = r#"(let (calls r)
  (defvar probe-h nil)
  (advice-add 'add-to-history :before
              (lambda (&rest a) (push (car a) calls)))
  (global-set-key [f5]
                  (lambda () (interactive)
                    (read-from-minibuffer "x: " nil nil nil t)))
  (global-set-key [f6]
                  (lambda () (interactive)
                    (setq r (read-from-minibuffer "x: " nil nil nil 'probe-h))))
  (execute-kbd-macro [f5 ?a return f6 ?b return])
  (list calls (eq r (car probe-h))))"#;
    let expect = expect_test::expect![[r#""OK ((probe-h t) t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `read_minibuf` (`src/minibuf.c:822-823`) puts ` *Minibuf-0*` in
/// `minibuffer-inactive-mode` before each read, then the exit path
/// (`src/minibuf.c:1220`) does the same for the expired minibuffer.
#[test]
fn oracle_read_from_minibuffer_runs_minibuffer_inactive_mode() {
    let form = r#"(let (calls)
  (advice-add 'minibuffer-inactive-mode :before
              (lambda (&rest _)
                (push (list (minibuffer-depth) (buffer-name)) calls)))
  (global-set-key [f5]
                  (lambda () (interactive)
                    (read-from-minibuffer "x: ")))
  (execute-kbd-macro [f5 ?a return])
  (nreverse calls))"#;
    let expect = expect_test::expect![[r#""OK ((1 \" *Minibuf-0*\") (0 \" *Minibuf-1*\"))""#]];
    assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// Core Elisp / text / edit argument-validation & edge-case parity
// (PR #1581 Subsystem A + PR #1492 `charset-after` raw byte)
// ---------------------------------------------------------------------------

/// GNU `Fput_unicode_property_internal` (`src/chartab.c:1336-1337`)
/// checks CHAR-TABLE with `CHECK_CHAR_TABLE` before `CHECK_CHARACTER`.
#[test]
fn oracle_put_unicode_property_internal_nil_signals_char_table_p() {
    let form = r#"(condition-case err (put-unicode-property-internal nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument char-table-p nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fget_unicode_property_internal` (`src/chartab.c:1321-1322`)
/// checks CHAR-TABLE with `CHECK_CHAR_TABLE` before `CHECK_CHARACTER`.
#[test]
fn oracle_get_unicode_property_internal_nil_signals_char_table_p() {
    let form = r#"(condition-case err (get-unicode-property-internal nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument char-table-p nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fchar_table_extra_slot` (`src/chartab.c:552-553`) checks
/// CHAR-TABLE with `CHECK_CHAR_TABLE` before `CHECK_FIXNUM`.
#[test]
fn oracle_char_table_extra_slot_nil_signals_char_table_p() {
    let form = r#"(condition-case err (char-table-extra-slot nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument char-table-p nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fset_char_table_extra_slot` (`src/chartab.c:567-568`) checks
/// CHAR-TABLE with `CHECK_CHAR_TABLE` before `CHECK_FIXNUM`.
#[test]
fn oracle_set_char_table_extra_slot_nil_signals_char_table_p() {
    let form = r#"(condition-case err (set-char-table-extra-slot nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument char-table-p nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftranslate_region_internal` (`src/editfns.c:2519`) calls
/// `validate_region` before it inspects TABLE, so a nil START signals
/// `integer-or-marker-p`.
#[test]
fn oracle_translate_region_internal_nil_start_signals_integer_or_marker_p() {
    let form = r#"(condition-case err (translate-region-internal nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument integer-or-marker-p nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Funify_charset` (`src/charset.c:1349-1353`) rejects a charset
/// whose method is not OFFSET or whose code offset is below `#x110000`
/// before it inspects UNIFY-MAP. `ascii` therefore signals
/// `Can't unify charset: ascii`, and C `error` quoting curves the
/// apostrophe.
#[test]
fn oracle_unify_charset_ascii_unicode_signals_cant_unify() {
    let form = r#"(condition-case err (unify-charset 'ascii 'unicode) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Can’t unify charset: ascii\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Funify_charset` (`src/charset.c:1349-1353`) likewise rejects
/// `iso-8859-1` before it inspects a non-string, non-vector UNIFY-MAP.
#[test]
fn oracle_unify_charset_iso_8859_1_unicode_signals_cant_unify() {
    let form = r#"(condition-case err (unify-charset 'iso-8859-1 'unicode) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Can’t unify charset: iso-8859-1\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fencode_char` (`src/charset.c:1866-1867`) checks CHARSET with
/// `CHECK_CHARSET_GET_ID` before `CHECK_CHARACTER`. `nil` therefore
/// signals `charsetp`.
#[test]
fn oracle_encode_char_nil_signals_charsetp() {
    let form = r#"(condition-case err (encode-char nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument charsetp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `charset-after` (`src/charset.c:2071-2085`) returns the charset of
/// the character at POS. Inserting raw byte 173 into a multibyte buffer
/// yields an eight-bit character.
#[test]
fn oracle_charset_after_raw_byte_is_eight_bit() {
    let form = r#"(with-temp-buffer
  (insert (unibyte-string 173))
  (list (charset-after 1) (char-after 1)))"#;
    let expect = expect_test::expect![[r#""OK (eight-bit 4194221)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fccl_execute` (`src/ccl.c:2071-2072`) calls `setup_ccl_program`
/// before `CHECK_VECTOR` of REGISTERS. A non-vector, non-symbol
/// CCL-PROGRAM therefore signals `Invalid CCL program`.
#[test]
fn oracle_ccl_execute_string_signals_invalid_ccl_program() {
    let form = r#"(condition-case err (ccl-execute "a" "a") (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid CCL program\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fregister_ccl_program` (`src/ccl.c:2257-2301`) accepts NAME
/// with `CHECK_SYMBOL`. `nil` is a symbol, and a nil CCL-PROG just
/// reserves that name. The first unused `ccl-program-table` slot is 0.
#[test]
fn oracle_register_ccl_program_nil_returns_zero() {
    let form = r#"(condition-case err (register-ccl-program nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK 0""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Feval_region` (`src/lread.c:2451-2457`) reads through
/// `readevalloop`, which calls `Fnarrow_to_region` (`src/editfns.c:2971-2972`).
/// Position 0 is outside the buffer, so the signal data is `(1 0)`.
#[test]
fn oracle_eval_region_zero_signals_args_out_of_range_from_point_min() {
    let form = r#"(condition-case err (eval-region 0 0) (error err))"#;
    let expect = expect_test::expect![[r#""OK (args-out-of-range 1 0)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Flocate_file_internal` (`src/lread.c:1603`) searches through
/// `openp`. `openp` (`src/lread.c:1779`) checks STR with
/// `CHECK_STRING`, so a nil FILENAME signals `stringp`.
#[test]
fn oracle_locate_file_internal_nil_signals_stringp() {
    let form = r#"(condition-case err (locate-file-internal nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument stringp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fget_variable_watchers` (`src/data.c:1909-1911`) returns nil
/// unless SYMBOL is trapped for writing. A non-symbol is not trapped,
/// so the attested oracle returns nil.
#[test]
fn oracle_get_variable_watchers_string_returns_nil() {
    let form = r#"(condition-case err (get-variable-watchers "a") (error err))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fadd_variable_watcher` (`src/data.c:1873-1875`) resolves SYMBOL
/// and then calls `set_symbol_trapped_write`. `nil` is a constant, so
/// `set_symbol_trapped_write` (`src/data.c:1837-1838`) signals
/// `trapping-constant`.
#[test]
fn oracle_add_variable_watcher_nil_signals_trapping_constant() {
    let form = r#"(condition-case err (add-variable-watcher nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (trapping-constant nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fremove_variable_watcher` (`src/data.c:1892-1898`) resolves
/// SYMBOL and, when no watchers remain, calls
/// `set_symbol_trapped_write`. `nil` is a constant, so that helper
/// (`src/data.c:1837-1838`) signals `trapping-constant`.
#[test]
fn oracle_remove_variable_watcher_nil_signals_trapping_constant() {
    let form = r#"(condition-case err (remove-variable-watcher nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (trapping-constant nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdefalias` (`src/data.c:1015-1026`) calls `defalias`, which
/// uses `Ffset`. `Ffset` (`src/data.c:905-908`) signals
/// `setting-constant` only when SYMBOL is nil and DEFINITION is
/// non-nil. `(defalias nil nil)` therefore returns nil.
#[test]
fn oracle_defalias_nil_nil_returns_nil() {
    let form = r#"(condition-case err (defalias nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fsubr_type` (`src/data.c:1094`) checks SUBR with `CHECK_SUBR`
/// before it reports a native-compilation type.
#[test]
fn oracle_subr_type_nil_signals_subrp() {
    let form = r#"(condition-case err (subr-type nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument subrp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fsubr_native_lambda_list` (`src/data.c:1080`) checks SUBR with
/// `CHECK_SUBR` before it reports a native lambda list.
#[test]
fn oracle_subr_native_lambda_list_nil_signals_subrp() {
    let form = r#"(condition-case err (subr-native-lambda-list nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument subrp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `replace-buffer-contents` (`lisp/subr.el:4961-4972`) calls
/// `replace-region-contents`. `Freplace_region_contents`
/// (`src/editfns.c:2038-2039`) returns t when both accessible
/// portions are empty, before the same-buffer check at
/// `src/editfns.c:2049-2050`.
#[test]
fn oracle_replace_buffer_contents_empty_current_buffer_returns_t() {
    let form = r#"(condition-case err
    (with-temp-buffer (replace-buffer-contents (current-buffer)))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fcategory_docstring` (`src/category.c:132-133`) checks CATEGORY
/// with `CHECK_CATEGORY` before it inspects TABLE. `CHECK_CATEGORY`
/// (`src/category.h:64-65`) signals `categoryp`.
#[test]
fn oracle_category_docstring_nil_signals_categoryp() {
    let form = r#"(condition-case err (category-docstring nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument categoryp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fmodify_category_entry` (`src/category.c:332-339`) accepts a
/// character or a cons range. A nil CHARACTER is not a fixnum, so the
/// function signals `consp` before it inspects CATEGORY.
#[test]
fn oracle_modify_category_entry_nil_signals_consp() {
    let form = r#"(condition-case err (modify-category-entry nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument consp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fmodify_syntax_entry` (`src/syntax.c:1272-1278`) checks CHAR
/// with `CHECK_CHARACTER` before it inspects NEWENTRY.
#[test]
fn oracle_modify_syntax_entry_nil_signals_characterp() {
    let form = r#"(condition-case err (modify-syntax-entry nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument characterp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `add_text_properties_1` (`src/textprop.c:1192-1194`) validates
/// PROPERTIES first. `validate_plist` (`src/textprop.c:195-196`)
/// accepts nil, and a nil property list returns nil before START and
/// END are inspected.
#[test]
fn oracle_add_text_properties_nil_returns_nil() {
    let form = r#"(condition-case err (add-text-properties nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// Display / window / frame / color / font / tty parity (PR #1581 Subsystem B)
// ---------------------------------------------------------------------------

/// GNU `Fwindow_at` (`src/window.c:1759-1762`) decodes FRAME, then
/// checks X with `CHECK_INTEGER`. A nil X therefore signals `integerp`.
#[test]
fn oracle_window_at_nil_signals_integerp() {
    let form = r#"(condition-case err (window-at nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument integerp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fset_window_start` (`src/window.c:1962-1974`) stores POS with
/// `set_marker_restricted`. `set_marker_internal` (`src/marker.c:521-524`)
/// treats a nil POSITION as unchaining the marker, and returns POS; a
/// subsequent integer position re-attaches `w->start` so edits track it again,
/// and `current-window-configuration` / `set-window-configuration` preserves
/// a cleared `nil` start.
#[test]
fn oracle_set_window_start_nil_returns_nil() {
    let form = r#"(with-current-buffer "*scratch*"
  (insert "abcdef")
  (let* ((r1 (set-window-start nil nil))
         (s1 (window-start))
         (cfg (current-window-configuration))
         (r2 (set-window-start nil 3))
         (s2 (window-start)))
    (goto-char 1)
    (insert "XX")
    (let ((s3 (window-start)))
      (set-window-configuration cfg)
      (list r1 s1 r2 s2 s3 (window-start)))))"#;
    let expect = expect_test::expect![[r#""OK (nil nil 3 3 5 nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fset_mouse_position` (`src/frame.c:3424-3426`) checks FRAME
/// with `CHECK_LIVE_FRAME` before inspecting X and Y.
#[test]
fn oracle_set_mouse_position_nil_signals_frame_live_p() {
    let form = r#"(condition-case err (set-mouse-position nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument frame-live-p nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fset_mouse_pixel_position` (`src/frame.c:3469-3471`) checks FRAME
/// with `CHECK_LIVE_FRAME` before inspecting X and Y.
#[test]
fn oracle_set_mouse_pixel_position_nil_signals_frame_live_p() {
    let form = r#"(condition-case err (set-mouse-pixel-position nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument frame-live-p nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Flcms_cam02_ucs` (`src/lcms.c:512-513`) rejects a non-list COLOR1 via
/// `signal_error`, which splices proper lists including `nil`.
#[test]
fn oracle_lcms_cam02_ucs_nil_signals_invalid_color() {
    let form = r#"(condition-case err (lcms-cam02-ucs nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid color\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Flcms_xyz_to_jch` (`src/lcms.c:339-340`) signals via `signal_error`.
#[test]
fn oracle_lcms_xyz_to_jch_nil_signals_invalid_color() {
    let form = r#"(condition-case err (lcms-xyz->jch nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid color\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Flcms_jch_to_xyz` (`src/lcms.c:376-377`) signals via `signal_error`.
#[test]
fn oracle_lcms_jch_to_xyz_nil_signals_invalid_color() {
    let form = r#"(condition-case err (lcms-jch->xyz nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid color\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Flcms_jch_to_jab` (`src/lcms.c:416-417`) signals via `signal_error`.
#[test]
fn oracle_lcms_jch_to_jab_nil_signals_invalid_color() {
    let form = r#"(condition-case err (lcms-jch->jab nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid color\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Flcms_jab_to_jch` (`src/lcms.c:457-458`) signals via `signal_error`.
#[test]
fn oracle_lcms_jab_to_jch_nil_signals_invalid_color() {
    let form = r#"(condition-case err (lcms-jab->jch nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid color\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Flcms_cie_de2000` (`src/lcms.c:135-136`) signals via `signal_error`.
#[test]
fn oracle_lcms_cie_de2000_nil_signals_invalid_color() {
    let form = r#"(condition-case err (lcms-cie-de2000 nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid color\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fcolor_distance` (`src/xfaces.c:4807-4814`) signals via `signal_error`.
#[test]
fn oracle_color_distance_nil_signals_invalid_color() {
    let form = r#"(condition-case err (color-distance nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid color\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Finternal_lisp_face_empty_p` (`src/xfaces.c:4563-4564`) resolves FACE
/// via `lface_from_face_name` -> `signal_error ("Invalid face", face)`.
#[test]
fn oracle_internal_lisp_face_empty_p_nil_signals_invalid_face() {
    let form = r#"(condition-case err (internal-lisp-face-empty-p nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid face\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ffont_shape_gstring` (`src/font.c:4625-4626`) rejects a non-gstring
/// via `signal_error ("Invalid glyph-string: ", gstring)`.
#[test]
fn oracle_font_shape_gstring_nil_signals_invalid_glyph_string() {
    let form = r#"(condition-case err (font-shape-gstring nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid glyph-string: \")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ffontset_font` (`src/fontset.c:2033-2035`) calls `check_fontset_name`
/// before `CHECK_CHARACTER`. On a non-GUI frame, `nil` signals
/// `Can't use fontsets in non-GUI frames` with curved quoting.
#[test]
fn oracle_fontset_font_nil_signals_non_gui_frames() {
    let form = r#"(condition-case err (fontset-font nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Can’t use fontsets in non-GUI frames\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fcomposition_get_gstring` (`src/composite.c:1942-1946`) decodes a
/// non-font-object FONT-OBJECT with `decode_live_terminal`, signaling
/// `terminal-live-p` for a window before reading FROM/TO/STRING.
#[test]
fn oracle_composition_get_gstring_window_signals_terminal_live_p() {
    let form = r#"(condition-case err
    (composition-get-gstring 1 2 (selected-window) nil)
  (error err))"#;
    let expect = expect_test::expect![[
        r#""OK (wrong-type-argument terminal-live-p #<window 1 on *scratch*>)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fxw_color_defined_p` (`src/xfns.c:5587-5589`) calls
/// `decode_window_system_frame` before `CHECK_STRING`.
#[test]
fn oracle_xw_color_defined_p_nil_signals_window_system_frame() {
    let form = r#"(condition-case err (xw-color-defined-p nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fxw_color_values` (`src/xfns.c:5603-5605`) calls
/// `decode_window_system_frame` before `CHECK_STRING`.
#[test]
fn oracle_xw_color_values_nil_signals_window_system_frame() {
    let form = r#"(condition-case err (xw-color-values nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fxw_display_color_p` (`src/xfns.c:5617`) calls `check_x_display_info`.
#[cfg(target_os = "linux")]
#[test]
fn oracle_xw_display_color_p_nil_signals_x_windows_not_in_use() {
    let form = r#"(condition-case err (xw-display-color-p nil) (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"X windows are not in use or not initialized\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Finternal_handle_focus_in` (`src/keyboard.c:7895-7898`) signals
/// `Invalid focus-in event` unless EVENT is a `(focus-in FRAME ...)` list.
#[test]
fn oracle_internal_handle_focus_in_nil_signals_invalid_event() {
    let form = r#"(condition-case err (internal-handle-focus-in nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid focus-in event\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftty__output_buffer_size` (`src/term.c:2634-2637`) decodes TTY with
/// `decode_tty_terminal` and signals `Not a tty terminal` in batch mode.
#[test]
fn oracle_tty_output_buffer_size_nil_signals_not_a_tty_terminal() {
    let form = r#"(condition-case err (tty--output-buffer-size nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Not a tty terminal\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftty__set_output_buffer_size` (`src/term.c:2616-2617`) rejects a
/// non-fixnum or negative SIZE with `Invalid output buffer size`.
#[test]
fn oracle_tty_set_output_buffer_size_nil_signals_invalid_size() {
    let form = r#"(condition-case err (tty--set-output-buffer-size nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid output buffer size\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fset_quit_char` (`src/keyboard.c:12923-12927`) returns nil when
/// there is no controlling tty, before inspecting QUIT.
#[test]
fn oracle_set_quit_char_nil_returns_nil_without_controlling_tty() {
    let form = r#"(condition-case err (set-quit-char nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// Process / D-Bus / GnuTLS / Tree-sitter / batch frame-parameters parity
// (PR #1581 Subsystem C + PR #1492/#1515 shared batch/process/D-Bus fixes)
// ---------------------------------------------------------------------------

/// GNU `Finternal_default_signal_process` (`src/process.c:7356-7397`) resolves
/// PROCESS via `get_process` before checking SIGCODE. With nil PROCESS,
/// `*scratch*` has no process, so that error fires before `sigcode` is checked.
#[test]
fn oracle_internal_default_signal_process_nil_reports_scratch_has_no_process() {
    let form = r#"(condition-case err (internal-default-signal-process nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Buffer *scratch* has no process\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `signal-process` delegates through `signal-process-functions` to
/// `internal-default-signal-process`, resolving PROCESS before SIGCODE.
#[test]
fn oracle_signal_process_nil_reports_scratch_has_no_process() {
    let form = r#"(condition-case err (signal-process nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Buffer *scratch* has no process\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU Linux `procfs_system_process_attributes` (`src/sysdep.c:3588-3788`)
/// prepends each attribute in order, yielding `args` first and `euid` last.
#[cfg(target_os = "linux")]
#[test]
fn oracle_process_attributes_key_order() {
    let form = r#"(mapcar #'car (process-attributes (emacs-pid)))"#;
    let expect = expect_test::expect![[
        r#""OK (args pmem rss vsize thcount nice pri pcpu etime start ctime cstime cutime time stime utime cmajflt cminflt majflt minflt tpgid ttname sess pgrp ppid state comm group egid user euid)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fframe_parameters` (`src/frame.c:4097-4169`) on a batch/TTY frame
/// reports `unsplittable` and omits `icon-name` and `title` unless set via
/// `modify-frame-parameters`.
#[test]
fn oracle_frame_parameters_sorted_keys() {
    let form = r#"(sort (mapcar #'car (frame-parameters)) #'string<)"#;
    let expect = expect_test::expect![[
        r#""OK (background-color background-mode buffer-list buried-buffer-list cursor-color display-type font foreground-color height menu-bar-lines minibuffer modeline name no-accept-focus tab-bar-lines unsplittable visibility width)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fframe_parameters` (`src/frame.c:4165`) stores `no-accept-focus` last
/// via `store_in_alist`, placing it at the front of a fresh batch frame's alist.
#[test]
fn oracle_frame_parameters_first_key_is_no_accept_focus() {
    let form = r#"(car (mapcar #'car (frame-parameters)))"#;
    let expect = expect_test::expect![[r#""OK no-accept-focus""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fframe_parameters` (`src/frame.c:4097-4169`) preserves the full ordered
/// key sequence of `f->param_alist` on a fresh batch frame AND after
/// `modify-frame-parameters` adds new keys, updates existing keys in place, or
/// promotes built-in parameters (`title`, `width`) into `param_alist`.
#[test]
fn oracle_frame_parameters_full_key_order_fresh_and_after_modify() {
    let form = r#"(let* ((f (selected-frame))
       (fresh (mapcar #'car (frame-parameters f)))
       (_ (modify-frame-parameters f '((foo . 1) (bar . 2) (foo . 3))))
       (after-user (mapcar #'car (frame-parameters f)))
       (_ (modify-frame-parameters f '((title . "hi") (width . 90) (baz . 4))))
       (after-mixed (mapcar #'car (frame-parameters f))))
  (list fresh after-user after-mixed))"#;
    let expect = expect_test::expect![[
        r#""OK ((no-accept-focus visibility tab-bar-lines menu-bar-lines buried-buffer-list buffer-list unsplittable modeline width height name font background-color foreground-color cursor-color background-mode display-type minibuffer) (no-accept-focus visibility tab-bar-lines menu-bar-lines buried-buffer-list buffer-list unsplittable modeline width height name font background-color foreground-color bar foo cursor-color background-mode display-type minibuffer) (no-accept-focus visibility tab-bar-lines menu-bar-lines buried-buffer-list buffer-list unsplittable modeline height name font background-color foreground-color title width baz bar foo cursor-color background-mode display-type minibuffer))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// On a batch/TTY frame, `title` is absent from `frame-parameters` initially,
/// present after `modify-frame-parameters` sets it, and retained as `(title)`
/// when set back to nil (GNU `store_frame_param`).
#[test]
fn oracle_frame_parameters_title_appears_after_modify() {
    let form = r#"(let ((f (selected-frame)))
  (list (assq 'title (frame-parameters f))
        (assq 'icon-name (frame-parameters f))
        (progn (modify-frame-parameters f '((title . "probe")))
               (assq 'title (frame-parameters f)))
        (progn (modify-frame-parameters f '((title . nil)))
               (assq 'title (frame-parameters f)))))"#;
    let expect = expect_test::expect![[r#""OK (nil nil (title . \"probe\") (title))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `XD_DBUS_VALIDATE_BUS_ADDRESS` (`src/dbusbind.c:307-311`) accepts nil
/// as a symbol and signals `(dbus-error "Wrong bus name" nil)`.
#[cfg(target_os = "linux")]
#[test]
fn oracle_dbus_init_bus_nil_signals_wrong_bus_name() {
    let form = r#"(condition-case err (dbus--init-bus nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (dbus-error \"Wrong bus name\" nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdbus_get_unique_name` validates BUS with `XD_DBUS_VALIDATE_BUS_ADDRESS`
/// and includes the bus argument in both `Wrong bus name` and
/// `No connection to bus` errors (`src/dbusbind.c:311, 315, 1035`).
#[cfg(target_os = "linux")]
#[test]
fn oracle_dbus_get_unique_name_nil_signals_wrong_bus_name() {
    let form = r#"(list (condition-case err (dbus-get-unique-name nil) (error err))
      (condition-case err (dbus-get-unique-name :session) (error err)))"#;
    let expect = expect_test::expect![[
        r#""OK ((dbus-error \"Wrong bus name\" nil) (dbus-error \"No connection to bus\" :session))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdbus_message_internal` (`src/dbusbind.c:1373-1376`) checks
/// MESSAGE-TYPE with `CHECK_FIXNAT` (signaling `wholenump` on non-fixnum or
/// negative integers) and includes the invalid integer in `Invalid message type`.
#[cfg(target_os = "linux")]
#[test]
fn oracle_dbus_message_internal_nil_signals_wholenump() {
    let form = r#"(list (condition-case err (dbus-message-internal nil nil nil nil nil) (error err))
      (condition-case err (dbus-message-internal -1 :session "a" nil) (error err))
      (condition-case err (dbus-message-internal 99 :session "a" nil) (error err)))"#;
    let expect = expect_test::expect![[
        r#""OK ((wrong-type-argument wholenump nil) (wrong-type-argument wholenump -1) (dbus-error \"Invalid message type\" 99))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdbus__fd_close` (`src/dbusbind.c:1693`) checks FD with `CHECK_FIXNUM`.
#[cfg(target_os = "linux")]
#[test]
fn oracle_dbus_fd_close_nil_signals_fixnump() {
    let form = r#"(condition-case err (dbus--fd-close nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument fixnump nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_hash_digest` (`src/gnutls.c:2879-2882`) validates INPUT's
/// buffer/string/cons shape before resolving DIGEST-METHOD.
#[test]
fn oracle_gnutls_hash_digest_nil_signals_consp() {
    let form = r#"(condition-case err (gnutls-hash-digest nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument consp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_hash_mac` (`src/gnutls.c:2784-2792`) validates INPUT, then
/// KEY, before resolving HASH-METHOD.
#[test]
fn oracle_gnutls_hash_mac_nil_signals_consp() {
    let form = r#"(list (condition-case err (gnutls-hash-mac nil nil nil) (error err))
      (condition-case err (gnutls-hash-mac nil 1 2) (error err))
      (condition-case err (gnutls-hash-mac nil 1 "ok") (error err)))"#;
    let expect = expect_test::expect![[
        r#""OK ((wrong-type-argument consp nil) (wrong-type-argument consp 2) (wrong-type-argument consp 1))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls_symmetric` (`src/gnutls.c:2497-2510`) validates KEY, then
/// INPUT, then IV before resolving CIPHER.
#[test]
fn oracle_gnutls_symmetric_encrypt_nil_signals_consp() {
    let form = r#"(list (condition-case err (gnutls-symmetric-encrypt nil nil nil nil) (error err))
      (condition-case err (gnutls-symmetric-encrypt nil 1 2 3) (error err))
      (condition-case err (gnutls-symmetric-encrypt nil "k" 2 3) (error err))
      (condition-case err (gnutls-symmetric-encrypt nil "k" 2 "in") (error err)))"#;
    let expect = expect_test::expect![[
        r#""OK ((wrong-type-argument consp nil) (wrong-type-argument consp 1) (wrong-type-argument consp 3) (wrong-type-argument consp 2))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_symmetric_decrypt` shares `gnutls_symmetric`'s KEY -> INPUT ->
/// IV `CHECK_CONS` validation order before resolving CIPHER.
#[test]
fn oracle_gnutls_symmetric_decrypt_nil_signals_consp() {
    let form = r#"(condition-case err (gnutls-symmetric-decrypt nil nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument consp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftreesit_parse_string` (`src/treesit.c:2867-2868`) runs
/// `CHECK_SYMBOL (language)` (accepting nil) and then `CHECK_STRING (string)`.
#[test]
fn oracle_treesit_parse_string_nil_signals_stringp() {
    let form = r#"(list (condition-case err (treesit-parse-string nil nil) (error err))
      (condition-case err (treesit-parse-string nil 123) (error err)))"#;
    let expect = expect_test::expect![[
        r#""OK ((wrong-type-argument stringp nil) (wrong-type-argument symbolp 123))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// Startup defaults, char-tables, syntax tables, load-path, and error messages
// (PRs #1492, #1500, #1515 genuine core runtime fixes)
// ---------------------------------------------------------------------------

/// GNU `syms_of_character` (`src/character.c:1128-1136`) creates
/// `printable-chars` with subtype nil, default nil, and printable ranges
/// `32..=126` and `160..=MAX_5_BYTE_CHAR` set to t.
#[test]
fn oracle_printable_chars_subtype_and_control_characters() {
    let form = r#"(list (char-table-subtype printable-chars)
      (aref printable-chars 0)
      (aref printable-chars 9)
      (aref printable-chars 10)
      (aref printable-chars 65)
      (aref printable-chars 127)
      (aref printable-chars 160))"#;
    let expect = expect_test::expect![[r#""OK (nil nil nil nil t nil t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `syms_of_character` (`src/character.c:1115`) creates
/// `char-width-table` with subtype nil.
#[test]
fn oracle_char_width_table_subtype_is_nil() {
    let form = r#"(char-table-subtype char-width-table)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/minibuffer.el:3986` defines `minibuffer-local-filename-syntax` as
/// a distinct child of `standard-syntax-table` with `/` as punctuation.
#[test]
fn oracle_minibuffer_local_filename_syntax_table() {
    let form = r#"(list (eq minibuffer-local-filename-syntax (standard-syntax-table))
      (eq (char-table-parent minibuffer-local-filename-syntax)
          (standard-syntax-table))
      (with-syntax-table minibuffer-local-filename-syntax
        (mapcar #'char-syntax '(?/ ?: ?\\ ?. ?a ?-))))"#;
    let expect = expect_test::expect![[r#""OK (nil t (46 46 46 95 119 95))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/window.el:9983` defines `fit-frame-to-buffer-margins` as
/// `(nil nil nil nil)`, and `lisp/help.el:1964` defines
/// `temp-buffer-max-height` and `temp-buffer-max-width` as functions.
#[test]
fn oracle_window_and_help_defcustom_defaults() {
    let form = r#"(list fit-frame-to-buffer-margins
      (functionp temp-buffer-max-height)
      (functionp temp-buffer-max-width))"#;
    let expect = expect_test::expect![[r#""OK ((nil nil nil nil) t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/files.el:1198` and `lisp/vc/vc-hooks.el:102` keep single
/// backslashes inside `[\/]` in `locate-dominating-stop-dir-regexp` and
/// `vc-ignore-dir-regexp`.
#[test]
fn oracle_locate_dominating_and_vc_ignore_dir_regexp_defaults() {
    let form = r#"(list locate-dominating-stop-dir-regexp vc-ignore-dir-regexp)"#;
    let expect = expect_test::expect![[
        r#""OK (\"\\\\`\\\\(?:[\\\\/][\\\\/][^\\\\/]+[\\\\/]\\\\|/\\\\(?:net\\\\|afs\\\\|\\\\.\\\\.\\\\.\\\\)/\\\\)\\\\'\" \"\\\\`\\\\(?:[\\\\/][\\\\/][^\\\\/]+[\\\\/]\\\\|/\\\\(?:net\\\\|afs\\\\|\\\\.\\\\.\\\\.\\\\)/\\\\)\\\\'\")""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `syms_of_keyboard` (`src/keyboard.c:14359-14360`) initializes
/// `selection-inhibit-update-commands` to
/// `(handle-switch-frame handle-select-window)`.
#[test]
fn oracle_selection_inhibit_update_commands_default() {
    let form = r#"selection-inhibit-update-commands"#;
    let expect = expect_test::expect![[r#""OK (handle-switch-frame handle-select-window)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU C binds `coding-system-history` (`src/coding.c:11766-11767`),
/// `yes-or-no-p-history` (`src/fns.c:6798`), and `custom-variable-history`
/// (`src/minibuf.c:2500-2501`) to nil at startup.
#[test]
fn oracle_history_variables_are_bound_at_startup() {
    let form = r#"(list (boundp 'coding-system-history)
      (boundp 'yes-or-no-p-history)
      (boundp 'custom-variable-history))"#;
    let expect = expect_test::expect![[r#""OK (t t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `init_buffer_once` (`src/buffer.c:4816-4818`) leaves the global
/// `default-value` of `mode-name` and `default-directory` nil while live
/// buffers have their own local values.
#[test]
fn oracle_mode_name_and_default_directory_default_values_are_nil() {
    let form = r#"(list (default-value 'mode-name)
      (default-value 'default-directory)
      (stringp default-directory)
      (with-temp-buffer (list mode-name (stringp default-directory))))"#;
    let expect = expect_test::expect![[r#""OK (nil nil t (\"Fundamental\" t))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fframe_parameter` (`src/frame.c:4150`) reports `modeline` as t on a
/// normal batch/TTY frame, matching `(assq 'modeline (frame-parameters))`,
/// while an uninterned `(make-symbol "modeline")` resolves its stored value.
#[test]
fn oracle_batch_frame_parameter_modeline_is_t() {
    let form = r#"(let ((uninterned (make-symbol "modeline")))
  (modify-frame-parameters nil (list (cons uninterned 'custom)))
  (list (frame-parameter nil 'modeline)
        (frame-parameter nil uninterned)))"#;
    let expect = expect_test::expect![[r#""OK (t custom)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `init_tty` (`src/term.c:4401-4402`) signals `"Unknown terminal type"`
/// when `make-terminal-frame` is given a `tty` without `tty-type`.
#[test]
fn oracle_make_terminal_frame_without_tty_type_signals_unknown_terminal_type() {
    let form = r#"(condition-case err
      (make-terminal-frame '((tty . "/dev/null")))
    (error (list (car err) (cadr err))))"#;
    let expect = expect_test::expect![[r#""OK (error \"Unknown terminal type\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `play-sound` (`lisp/subr.el:4679`) signals
/// `"This Emacs binary lacks sound support"` when sound support is not linked.
#[test]
fn oracle_play_sound_reports_gnu_missing_sound_message() {
    let form = r#"(condition-case err
    (play-sound '(sound :file "/tmp/no-such-sound.wav"))
  (error (list (car err) (cadr err))))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"This Emacs binary lacks sound support\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `init_lread` + `lisp/subdirs.el` adds each `lisp/` subdirectory to
/// `load-path` once, with unique directory names.
#[test]
fn oracle_load_path_directory_names_are_unique() {
    let form = r#"(let ((names (mapcar (lambda (p)
                         (file-name-nondirectory (directory-file-name p)))
                       load-path)))
  (equal names (delete-dups (copy-sequence names))))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU builds the pdump under `LC_ALL=C`, so `leim-list-header` (evaluated via
/// `format-message` during `loadup`) preserves ASCII grave/apostrophe quotes.
#[test]
fn oracle_leim_list_header_keeps_ascii_quotes() {
    let form = r#"(substring leim-list-header
             (string-match "See the function" leim-list-header)
             (+ 40 (string-match "See the function" leim-list-header)))"#;
    let expect = expect_test::expect![[r#""OK \"See the function `register-input-method'\"""#]];
    assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// Batch 5: Error hierarchy, core types, obarray, threading print, watchers,
// interactive/subr metadata, docstrings & symbol properties (from PR #1528)
// ---------------------------------------------------------------------------

/// GNU `syms_of_data` (`src/data.c:4127-4193`), `syms_of_search`
/// (`src/search.c:3444-3446`), and `syms_of_xfns` (`src/xfns.c:10322-10325`)
/// define standard error conditions and raw ASCII `error-message` strings.
#[test]
fn oracle_standard_error_conditions_and_messages_match_gnu() {
    let form = r#"(list (get 'user-error 'error-message)
      (get 'type-mismatch 'error-message)
      (get 'void-variable 'error-message)
      (get 'void-function 'error-message)
      (get 'overflow-error 'error-conditions)
      (get 'underflow-error 'error-conditions)
      (get 'singularity-error 'error-conditions)
      (get 'excessive-variable-binding 'error-conditions)
      (get 'user-search-failed 'error-conditions)
      (get 'undefined-color 'error-conditions)
      (condition-case err (signal 'underflow-error nil) (range-error 'range) (error err))
      (condition-case err (signal 'user-search-failed '(foo)) (error err))
      (condition-case err (signal 'singularity-error nil) (error err))
      (condition-case err (signal 'undefined-color '("nope")) (error err))
      (error-message-string '(user-search-failed "foo"))
      (error-message-string '(singularity-error))
      (error-message-string '(undefined-color "nope")))"#;
    let expect = expect_test::expect![[
        r#""OK (\"\" \"Types do not match\" \"Symbol's value as variable is void\" \"Symbol's function definition is void\" (overflow-error range-error arith-error error) (underflow-error range-error arith-error error) (singularity-error domain-error arith-error error) (excessive-variable-binding recursion-error error) (user-search-failed user-error search-failed error) (undefined-color error) range (user-search-failed foo) (singularity-error) (undefined-color \"nope\") \"Search failed: \\\"foo\\\"\" \"Arithmetic singularity error\" \"Undefined color: \\\"nope\\\"\")""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fcl_type_of` (`src/data.c:243-246`) distinguishes special forms from
/// callable primitive functions.
#[test]
fn oracle_cl_type_of_distinguishes_special_form_and_primitive_function() {
    let form = r#"(list (cl-type-of (symbol-function 'if))
      (cl-type-of (symbol-function 'car)))"#;
    let expect = expect_test::expect![[r#""OK (special-form primitive-function)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Vobarray` is a true `PVEC_OBARRAY`, not a vector, and `obarrayp` /
/// completion primitives reject empty vectors `[]` and `[nil]` with `obarrayp`.
#[test]
fn oracle_standard_obarray_type_and_empty_vector_rejection() {
    let form = r##"(list (type-of obarray)
      (cl-type-of obarray)
      (obarrayp obarray)
      (arrayp obarray)
      (sequencep obarray)
      (and (string-prefix-p "#<obarray n=" (prin1-to-string obarray)) t)
      (condition-case err (length obarray)
        (wrong-type-argument (list (nth 0 err) (nth 1 err))))
      (condition-case err (aref obarray 0)
        (wrong-type-argument (list (nth 0 err) (nth 1 err))))
      (condition-case err (elt obarray 0)
        (wrong-type-argument (list (nth 0 err) (nth 1 err))))
      (obarrayp [])
      (obarrayp [nil])
      (obarrayp [0])
      (condition-case err (try-completion "x" []) (error err))
      (condition-case err (all-completions "" []) (error err))
      (condition-case err (test-completion "x" []) (error err))
      (let ((obarray (obarray-make)))
        (intern "only-custom")
        (list (try-completion "only-c" obarray)
              (all-completions "only-c" obarray)
              (test-completion "only-custom" obarray))))"##;
    let expect = expect_test::expect![[
        r#""OK (obarray obarray t nil nil t (wrong-type-argument sequencep) (wrong-type-argument arrayp) (wrong-type-argument sequencep) nil nil nil (wrong-type-argument obarrayp []) (wrong-type-argument obarrayp []) (wrong-type-argument obarrayp []) (\"only-custom\" (\"only-custom\") t))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `print_vectorlike_unreadable` (`src/print.c:1969-2006`) prints named
/// thread/mutex/condvar handles with their Lisp string name and unnamed ones
/// with their `0x...` address.
#[test]
fn oracle_threading_handles_print_name_or_hex_address() {
    let form = r##"(list (prin1-to-string (make-thread (lambda () nil) "oracle-thread"))
      (prin1-to-string (make-mutex "oracle-mutex"))
      (prin1-to-string (make-condition-variable (make-mutex) "oracle-cv"))
      (prin1-to-string (make-mutex (unibyte-string 255)))
      (string-to-list (prin1-to-string (make-mutex (string #x110000))))
      (and (string-match-p "\\`#<thread 0x" (prin1-to-string (current-thread))) t)
      (and (string-match-p "\\`#<mutex 0x" (prin1-to-string (make-mutex))) t)
      (and (string-match-p "\\`#<condvar 0x" (prin1-to-string (make-condition-variable (make-mutex)))) t))"##;
    let expect = expect_test::expect![[
        r##""OK (\"#<thread oracle-thread>\" \"#<mutex oracle-mutex>\" \"#<condvar oracle-cv>\" \"#<mutex \\\\377>\" (35 60 109 117 116 101 120 32 1114112 62) t t t)""##
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdbus_message_internal` (`src/dbusbind.c:1318-1319`) has arity `(4 . many)`,
/// `Fdebugger_trap` (`src/eval.c:3133`) has `(interactive "")`, and
/// `Freplace_region_contents` (`src/editfns.c:1928-1932`) has its interactive form.
#[test]
fn oracle_subr_arity_and_interactive_forms_match_gnu() {
    let form = r#"(list (if (fboundp 'dbus-message-internal)
          (subr-arity (symbol-function 'dbus-message-internal))
        '(4 . many))
      (interactive-form 'debugger-trap)
      (interactive-form 'replace-region-contents))"#;
    let expect = expect_test::expect![[
        r#""OK ((4 . many) (interactive \"\") (interactive (list (if (use-region-p) (region-beginning) (point-min)) (if (use-region-p) (region-end) (point-max)) (get-buffer (read-buffer-to-switch \"Source buffer: \")))))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fadd_variable_watcher` / `Fremove_variable_watcher` (`src/data.c:1878-1901`)
/// store active watchers on the symbol's `watchers` property.
#[test]
fn oracle_add_and_remove_variable_watcher_updates_watchers_property() {
    let form = r#"(progn
  (defvar hunt-w 0)
  (add-variable-watcher 'hunt-w #'ignore)
  (let ((after-add (get 'hunt-w 'watchers)))
    (remove-variable-watcher 'hunt-w #'ignore)
    (defvar hunt-w-bad 0)
    (setplist 'hunt-w-bad 5)
    (let ((bad-err (condition-case err
                       (add-variable-watcher 'hunt-w-bad #'ignore)
                     (error err))))
      (list after-add
            (get 'hunt-w 'watchers)
            bad-err
            (get-variable-watchers 'hunt-w-bad)))))"#;
    let expect =
        expect_test::expect![[r#""OK ((ignore) nil (wrong-type-argument plistp 5) nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Finnermost_minibuffer_p` (`src/minibuf.c:424-436`) and
/// `Fminibuffer_innermost_command_loop_p` (`src/minibuf.c:438-451`) return nil
/// for non-buffer arguments, and `Fuser_full_name` (`src/editfns.c:1245`)
/// signals `"Invalid UID specification"` for non-nil/non-number/non-string args.
#[test]
fn oracle_innermost_minibuffer_p_and_user_full_name_arg_validation() {
    let form = r#"(list (innermost-minibuffer-p t)
      (minibuffer-innermost-command-loop-p t)
      (condition-case err (user-full-name t) (error err)))"#;
    let expect = expect_test::expect![[r#""OK (nil nil (error \"Invalid UID specification\"))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `cus-start.el` records `(24000000)` for `undo-outer-limit`, a directory
/// list for `charset-map-path`, and `modifier-value` bitmasks on modifier symbols.
#[test]
fn oracle_startup_standard_values_and_modifier_values() {
    let form = r#"(list undo-outer-limit
      (get 'undo-outer-limit 'standard-value)
      (consp (car (get 'charset-map-path 'standard-value)))
      (get 'alt 'modifier-value)
      (get 'super 'modifier-value)
      (get 'hyper 'modifier-value)
      (get 'ctrl 'modifier-value)
      (get 'meta 'modifier-value))"#;
    let expect = expect_test::expect![[
        r#""OK (nil (24000000) t 4194304 8388608 16777216 67108864 134217728)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU 31.1 raw docstrings have no leaked Rust attributes and preserve literal
/// Unicode curved quotes in `text-quoting-style`.
#[test]
fn oracle_raw_docstrings_match_gnu_31_1() {
    let form = r##"(list (and (string-match-p "absolute name of file" (documentation 'buffer-file-name t)) t)
      (and (string-match-p "mode-line-active" (documentation 'format-mode-line t)) t)
      (and (string-match-p "return the end position" (documentation 'match-end t)) t)
      (and (string-match-p "already killed" (documentation 'window-prev-buffers t)) t)
      (and (memq #x2018 (string-to-list (documentation-property 'text-quoting-style 'variable-documentation t))) t)
      (null (string-match-p "#\\[doc(hidden)\\]" (documentation 'ngettext t)))
      (null (string-match-p "#\\[doc(hidden)\\]" (documentation 'save-restriction t))))"##;
    let expect = expect_test::expect![[r#""OK (t t t t t t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// PR #1528 Batch 6: syntax / parse-partial-sexp / keymap / where-is /
// case-table / event-properties / category-table parity
// ---------------------------------------------------------------------------

/// GNU `Fupcase` / `casify_object` / `Fchar_equal` (`src/casefiddle.c`,
/// `src/editfns.c:4440`) consult `(standard-case-table)` directly so in-place
/// mutations via `set-case-syntax` take effect immediately for characters,
/// strings, and case-folded comparisons.
#[test]
fn oracle_standard_case_table_in_place_mutation_affects_upcase_and_char_equal() {
    let form = r#"(let ((orig (copy-case-table (standard-case-table))))
  (unwind-protect
      (progn
        (set-case-syntax ?a "w" (standard-case-table))
        (let ((after-lower (list (upcase ?a)
                                 (upcase "abc")
                                 (char-equal ?a ?A))))
          (set-case-syntax ?A "w" (standard-case-table))
          (append after-lower
                  (list (downcase ?A)
                        (downcase "ABC")
                        (char-equal ?a ?A)
                        (char-equal ?b ?B)))))
    (set-standard-case-table orig)))"#;
    let expect = expect_test::expect![[r#""OK (97 \"aBC\" t 65 \"Abc\" nil t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Faccessible_keymaps` (`src/keymap.c:1948-2100`) traverses prefix
/// keymaps breadth-first, so shorter key sequences (`[8 98]`, `[f1 98]`,
/// `[help 98]`) precede longer `[menu-bar ...]` paths in `where-is-internal`.
#[test]
fn oracle_where_is_internal_breadth_first_prefix_order() {
    let form = r#"(list (where-is-internal 'describe-bindings)
      (where-is-internal 'describe-key)
      (where-is-internal 'describe-function (current-global-map))
      (where-is-internal 'describe-coding-system (current-global-map))
      (let ((p (make-sparse-keymap))
            (m (make-sparse-keymap)))
        (define-key p "k" 'review-cmd)
        (set-keymap-parent m p)
        (define-key m "k" 'other-cmd)
        (define-key m "x" p)
        (where-is-internal 'review-cmd (list m))))"#;
    let expect = expect_test::expect![[
        r#""OK (([8 98] [f1 98] [help 98] [menu-bar help-menu describe list-keybindings]) ([8 107] [f1 107] [help 107] [menu-bar help-menu describe describe-key-1]) ([8 102] [f1 102] [help 102] [menu-bar help-menu describe describe-function]) ([8 67] [f1 67] [help 67] [menu-bar help-menu describe describe-coding-system] [menu-bar options mule describe-coding-system]) ([120 107]))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `scan_lists` (`src/syntax.c:2649-2675,2723-2724,2895-2896`) applies
/// `syntax_multibyte` when `sexpflag && multibyte_syntax_as_symbol`,
/// classifying non-ASCII chars as `Ssymbol` while preserving raw `p` prefix
/// skipping in both directions.
#[test]
fn oracle_scan_sexps_honors_multibyte_syntax_as_symbol() {
    let form = r#"(list (with-temp-buffer
        (setq-local multibyte-syntax-as-symbol t)
        (insert "。")
        (scan-sexps 1 1))
      (with-temp-buffer
        (setq-local multibyte-syntax-as-symbol t)
        (insert "。")
        (scan-sexps 2 -1))
      (with-temp-buffer
        (emacs-lisp-mode)
        (insert "。")
        (scan-sexps 1 1))
      (with-temp-buffer
        (setq-local multibyte-syntax-as-symbol t)
        (insert "中。")
        (scan-sexps 1 1))
      (with-temp-buffer
        (set-syntax-table (copy-syntax-table))
        (modify-syntax-entry ?。 ". p")
        (setq-local multibyte-syntax-as-symbol t)
        (insert "。 a")
        (list (scan-sexps 1 1) (scan-sexps 2 -1))))"#;
    let expect = expect_test::expect![[r#""OK (2 1 2 3 (4 nil))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `internalize_parse_state` (`src/syntax.c:3498-3559`) and
/// `scan_sexps_forward` (`src/syntax.c:3225-3236`) walk `OLDSTATE` and
/// `levelstarts` with `Fcar`/`Fcdr`, signaling `(wrong-type-argument listp X)`
/// for non-lists and dotted tails.
#[test]
fn oracle_parse_partial_sexp_oldstate_list_validation() {
    let form = r#"(mapcar
  (lambda (oldstate)
    (condition-case err
        (with-temp-buffer
          (insert "(a)")
          (parse-partial-sexp 1 4 nil nil oldstate))
      (error err)))
  '(0 t "x" []
    (0 . 1)
    (0 nil . 1)
    (0 nil nil . foo)
    (0 nil nil nil nil nil nil nil . 1)
    (0 nil nil nil nil nil nil nil nil foo)
    (0 nil nil nil nil nil nil nil nil (1 . 2))))"#;
    let expect = expect_test::expect![[
        r#""OK ((wrong-type-argument listp 0) (wrong-type-argument listp t) (wrong-type-argument listp \"x\") (wrong-type-argument listp []) (wrong-type-argument listp 1) (wrong-type-argument listp 1) (wrong-type-argument listp foo) (wrong-type-argument listp 1) (wrong-type-argument listp foo) (wrong-type-argument listp 2))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `internalize_parse_state` (`src/syntax.c:3521-3558`) and
/// `scan_sexps_forward` (`src/syntax.c:3256-3325`): non-char truthy `instring`
/// is generic fence, `incomment` `0` is outside / negative is flat (`t`),
/// truthy `quoted` enters `startquoted:` -> `symstarted:` without setting
/// `curlevel->last`, and `comstyle` is preserved independently of `incomment`.
#[test]
fn oracle_parse_partial_sexp_oldstate_semantics() {
    let form = r#"(list (with-temp-buffer
        (insert "(a)")
        (parse-partial-sexp 1 4 nil nil '(0 nil nil "x")))
      (with-temp-buffer
        (insert "(a)")
        (parse-partial-sexp 1 4 nil nil '(0 nil nil foo)))
      (with-temp-buffer
        (insert "(a)")
        (parse-partial-sexp 1 4 nil nil '(0 nil nil nil nil foo)))
      (with-temp-buffer
        (insert "(a)")
        (parse-partial-sexp 1 4 nil nil '(0 nil nil nil nil t)))
      (with-temp-buffer
        (parse-partial-sexp 1 1 nil nil '(0 nil nil nil nil t)))
      (with-temp-buffer
        (insert "(a)")
        (parse-partial-sexp 1 4 nil nil '(0 nil nil nil 0)))
      (with-temp-buffer
        (insert "(a)")
        (parse-partial-sexp 1 4 nil nil '(0 nil nil nil -1)))
      (with-temp-buffer
        (insert "(a)")
        (parse-partial-sexp 1 4 nil nil '(0 nil nil nil nil nil nil "b")))
      (with-temp-buffer
        (insert "(a)")
        (parse-partial-sexp 1 4 nil nil '(0 nil nil nil nil nil nil 1)))
      (with-temp-buffer
        (insert "(a)")
        (parse-partial-sexp 1 4 nil nil '(0 nil nil nil nil nil nil 2))))"#;
    let expect = expect_test::expect![[
        r#""OK ((0 nil nil t nil nil 0 nil -1 nil nil) (0 nil nil t nil nil 0 nil -1 nil nil) (-1 nil nil nil nil nil -1 nil nil nil nil) (-1 nil nil nil nil nil -1 nil nil nil nil) (0 nil nil nil nil t 0 nil nil nil nil) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil nil nil t nil 0 nil -1 nil nil) (0 nil 1 nil nil nil 0 syntax-table nil nil nil) (0 nil 1 nil nil nil 0 1 nil nil nil) (0 nil 1 nil nil nil 0 2 nil nil nil))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdefine_key` (`src/keymap.c:1143`) returns `nil` when `KEY` has zero
/// length (`""` or `[]`).
#[test]
fn oracle_define_key_empty_sequence_returns_nil() {
    let form = r#"(list (define-key (make-sparse-keymap) "" 'x)
      (define-key (make-sparse-keymap) [] 'x))"#;
    let expect = expect_test::expect![[r#""OK (nil nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `syms_of_keyboard` leaves `event-kind` nil on function-key symbols such
/// as `backspace` and `f1`, and `reorder_modifiers` / `apply_modifiers`
/// populates `modifier-cache` on event base symbols including `nil` and
/// `backspace`.
#[test]
fn oracle_event_symbol_kind_and_modifier_cache() {
    let form = r#"(let ((m (make-sparse-keymap))
      (ev (event-convert-list '(control M-review-event))))
  (define-key m [M-C-review-ev2] 'ignore)
  (list (get 'backspace 'event-kind)
        (get 'f1 'event-kind)
        (and (get 'backspace 'modifier-cache) t)
        (get nil 'modifier-cache)
        ev
        (get 'M-review-event 'modifier-cache)
        (get 'review-event 'modifier-cache)
        (get ev 'event-symbol-elements)
        (event-basic-type (event-convert-list '(control fresh-review-ev)))
        (get 'review-ev2 'modifier-cache)))"#;
    let expect = expect_test::expect![[
        r#""OK (nil nil t ((0)) C-M-review-event ((67108864 . C-M-review-event)) nil nil nil ((201326592 . C-M-review-ev2)))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Faccessible_keymaps` / `accessible_keymaps_1` (`src/keymap.c:1983-2006`)
/// folds `[ESC key]` prefix maps into metized single-event prefixes of the same
/// length and inserts them immediately after the current map so `where-is-internal`
/// visits `M-a k` before sibling two-key prefix maps such as `x k`.
#[test]
fn oracle_where_is_internal_meta_prefix_queue_order() {
    let form = r#"(list
  (where-is-internal
   'cmd
   '((keymap
      (27 keymap (97 keymap (107 . cmd)))
      (120 keymap (107 . cmd))))
   'non-ascii)
  (where-is-internal
   'cmd
   '((keymap
      (27 keymap (97 keymap (107 . cmd)) (98 keymap (107 . cmd)))
      (120 keymap (107 . cmd))))
   nil)
  (let ((meta-prefix-char 24))
    (where-is-internal
     'cmd
     '((keymap (27 keymap (97 keymap (107 . cmd)))))
     nil))
  (let ((meta-prefix-char 24))
    (where-is-internal
     'cmd
     '((keymap
        (24 keymap (97 keymap (107 . cmd)))
        (120 keymap (107 . cmd))))
     'non-ascii))
  (let ((meta-prefix-char nil))
    (where-is-internal
     'cmd
     '((keymap (27 keymap (97 keymap (107 . cmd)))))
     nil))
  (let ((s (make-symbol "review-event")))
    (event-convert-list (list s))
    (get s 'modifier-cache)))"#;
    let expect = expect_test::expect![[
        r#""OK ([134217825 107] ([134217826 107] [134217825 107] [120 107]) ([27 97 107]) [134217825 107] ([27 97 107]) ((0 . review-event)))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fmake_category_table` (`src/category.c:254-259`) leaves the `ascii`
/// cache slot `nil`, and `init_category_once` (`src/category.c:428-432`) leaves
/// `standard-category-table` top-level content slots `nil` so split ASCII
/// sub-char-tables preserve `nil` entries for unmodified control chars.
#[test]
fn oracle_category_table_printed_layout_matches_gnu() {
    let form = r#"(list (and (string-match-p "category-table nil" (prin1-to-string (make-category-table))) t)
      (and (string-match-p "\\[3 0 nil" (prin1-to-string (standard-category-table))) t))"#;
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// JSON, LibXML, Zlib, SQLite parity (PR #1528 Batch 7)
// ---------------------------------------------------------------------------

/// GNU `json_parse_string` (`src/json.c`) returns multibyte Lisp strings for
/// all parsed strings and hash-table object keys (even ASCII or empty), and
/// `json_parse_number` (`src/json.c:1268-1370`) reads required digits via
/// `json_input_get` so EOF signals `json-end-of-file` and a non-digit signals
/// `json-parse-error` after advancing past the offending byte.
#[test]
fn oracle_json_parse_multibyte_and_number_errors() {
    let form = r#"(list
  (multibyte-string-p (json-parse-string "\"abc\""))
  (multibyte-string-p (json-parse-string "\"\""))
  (let ((ht (json-parse-string "{\"k\":\"v\"}"))
        (keys nil))
    (maphash (lambda (k _v) (push (multibyte-string-p k) keys)) ht)
    (list keys (multibyte-string-p (gethash "k" ht))))
  (with-temp-buffer
    (insert "\"abc\"")
    (goto-char (point-min))
    (multibyte-string-p (json-parse-buffer)))
  (mapcar (lambda (s)
            (condition-case err (json-parse-string s) (error err)))
          '("-" "-a" "01" "1." "1.a" "1.e1" "1e" "1e+" "1e-" "1E" "1E-" "-1e" "1.0e" "1ea" "1e+a"))
  (with-temp-buffer
    (insert "1.")
    (goto-char (point-min))
    (condition-case err (json-parse-buffer) (error err))))"#;
    let expect = expect_test::expect![[
        r#""OK (t t ((t) t) t ((json-end-of-file 1 nil 1) (json-parse-error 1 nil 2) (json-trailing-content 1 nil 2) (json-end-of-file 1 nil 2) (json-parse-error 1 nil 3) (json-parse-error 1 nil 3) (json-end-of-file 1 nil 2) (json-end-of-file 1 nil 3) (json-end-of-file 1 nil 3) (json-end-of-file 1 nil 2) (json-end-of-file 1 nil 3) (json-end-of-file 1 nil 3) (json-end-of-file 1 nil 4) (json-parse-error 1 nil 3) (json-parse-error 1 nil 4)) (json-end-of-file 1 nil 2))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `libxml-parse-xml-region` (`src/xml.c`) requires a well-formed single-
/// root XML document (rejecting plain text, multiple roots, trailing text,
/// comment-only documents, and unquoted attributes) and keeps blank-only text
/// children when they are the sole content of an element (`XML_PARSE_NOBLANKS`).
/// `libxml-parse-html-region` lowercases HTML element and attribute names.
///
/// An empty CDATA section right before another one is left out: whether it is a
/// child of its own depends on the version of libxml2 that GNU was built with.
#[test]
fn oracle_libxml_parse_xml_wellformedness_blanks_and_html_case() {
    let form = r#"(let ((parse-xml (lambda (s)
                   (with-temp-buffer
                     (insert s)
                     (libxml-parse-xml-region (point-min) (point-max)))))
      (parse-html (lambda (s)
                    (with-temp-buffer
                      (insert s)
                      (libxml-parse-html-region (point-min) (point-max))))))
  (list
   (funcall parse-xml "")
   (funcall parse-xml "not xml")
   (funcall parse-xml "<a/><b/>")
   (funcall parse-xml "<a></a>trailing")
   (funcall parse-xml "<a b=1/>")
   (funcall parse-xml "<!--c-->")
   (funcall parse-xml "<a> </a>")
   (funcall parse-xml "<a>\n</a>")
   (funcall parse-xml "<a> <b></b> </a>")
   (funcall parse-xml "<a><!--c--> </a>")
   (funcall parse-xml "<a> <b> </b> </a>")
   (funcall parse-xml "<a> <?p?> </a>")
   (funcall parse-xml "<a> <![CDATA[]]> </a>")
   (funcall parse-xml "<p>Hello <b>x</b> <i>y</i></p>")
   (funcall parse-xml "<a>x<!--c--> </a>")
   (funcall parse-xml "<p><b>x</b> <i>y</i> tail</p>")
   (funcall parse-xml "<a><![CDATA[x]]> <b/></a>")
   (funcall parse-xml "<a xml:space=\"default\"><b/>x<c/> <d/></a>")
   (funcall parse-xml "<a xml:space=\"preserve\"> <b/> </a>")
   (funcall parse-xml "<a xml:space=\"preserve\"><b xml:space=\"default\"> <c/> </b></a>")
   (funcall parse-html "<BR>")
   (funcall parse-html "<DIV CLASS=\"X\"><BR></DIV>")
   (funcall parse-html "<p id=first ID=second>")
   (funcall parse-html "<p ID=first id=second>")
   (funcall parse-html "<p class=a CLASS=b>")))"#;
    let expect = expect_test::expect![[
        r#""OK (nil nil nil nil nil nil (a nil \" \") (a nil \"\\n\") (a nil (b nil)) (a nil (comment nil \"c\")) (a nil (b nil \" \")) (a nil nil) (a nil \"\") (p nil \"Hello \" (b nil \"x\") \" \" (i nil \"y\")) (a nil \"x\" (comment nil \"c\") \" \") (p nil (b nil \"x\") (i nil \"y\") \" tail\") (a nil \"x\" (b nil)) (a ((space . \"default\")) (b nil) \"x\" (c nil) (d nil)) (a ((space . \"preserve\")) \" \" (b nil) \" \") (a ((space . \"preserve\")) (b ((space . \"default\")) (c nil))) (html nil (body nil (br nil))) (html nil (body nil (div ((class . \"X\")) (br nil)))) (html nil (body nil (p ((id . \"first\"))))) (html nil (body nil (p ((id . \"first\"))))) (html nil (body nil (p ((class . \"a\"))))))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fzlib_decompress_region` (`src/decompress.c:277-335`) uses a single-
/// member `inflateInit2(&stream, MAX_WBITS + 32)` pass: trailing bytes
/// (including concatenated gzip members) are ignored after the first
/// `Z_STREAM_END`, and with `ALLOW-PARTIAL` the region is always replaced with
/// whatever output was produced while returning remaining `stream.avail_in`.
#[test]
fn oracle_zlib_decompress_region_single_member_and_partial() {
    let form = r#"(let* (;; gzip("hello")
       (gz-hello (unibyte-string
                  #x1f #x8b #x08 #x00 #x00 #x00 #x00 #x00 #x00 #x03
                  #xcb #x48 #xcd #xc9 #xc9 #x07 #x00 #x86 #xa6 #x10
                  #x36 #x05 #x00 #x00 #x00))
       ;; gzip("aa")
       (gz-aa (unibyte-string
               #x1f #x8b #x08 #x00 #x00 #x00 #x00 #x00 #x02 #xff
               #x4b #x4c #x04 #x00 #xd7 #x19 #x8a #x07 #x02 #x00 #x00 #x00))
       ;; gzip("bb")
       (gz-bb (unibyte-string
               #x1f #x8b #x08 #x00 #x00 #x00 #x00 #x00 #x02 #xff
               #x4b #x4a #x02 #x00 #xae #x1b #xae #xb5 #x02 #x00 #x00 #x00))
       ;; zlib("hello")
       (zl-hello (unibyte-string
                  #x78 #x9c #xcb #x48 #xcd #xc9 #xc9 #x07 #x00 #x06 #x2c #x02 #x15))
       (gz-hello-bad-crc (let ((copy (copy-sequence gz-hello)))
                           (aset copy 17 #x00)
                           copy))
       (gz-hello-bad-isize (let ((copy (copy-sequence gz-hello)))
                             (aset copy 21 #x99)
                             copy))
       (run (lambda (bytes partial)
              (with-temp-buffer
                (set-buffer-multibyte nil)
                (insert bytes)
                (let ((ret (zlib-decompress-region (point-min) (point-max) partial)))
                  (list ret (buffer-string)))))))
  (list
   (funcall run "" nil)
   (funcall run "" t)
   (funcall run "x" t)
   (funcall run "ab" t)
   (funcall run "xxxx" t)
   (funcall run (concat gz-hello "TRAIL") nil)
   (funcall run (concat gz-hello gz-hello) nil)
   (funcall run (concat gz-aa gz-bb) nil)
   (funcall run (substring gz-hello 0 1) t)
   (funcall run (substring gz-hello 0 2) t)
   (funcall run (substring gz-hello 0 3) t)
   (funcall run (substring gz-hello 0 4) t)
   (funcall run (substring gz-hello 0 10) t)
   (funcall run (substring gz-hello 0 (- (length gz-hello) 2)) t)
   (funcall run gz-hello-bad-crc t)
   (funcall run (concat gz-hello-bad-crc "TRAIL") t)
   (funcall run (substring gz-hello-bad-crc 0 21) t)
   (funcall run gz-hello-bad-isize t)
   (funcall run (concat gz-hello-bad-isize "TRAIL") t)
   (funcall run (substring zl-hello 0 1) t)
   (funcall run (substring zl-hello 0 2) t)
   (funcall run (substring zl-hello 0 3) t)
   (funcall run (unibyte-string #x1f #x8b #x09 #x00 #x00 #x00 #x00 #x00 #x00 #x00) t)
   (funcall run (unibyte-string #x1f #x8b #x08 #xe0 #x00 #x00 #x00 #x00 #x00 #x00) t)))"#;
    let expect = expect_test::expect![[
        r#""OK ((nil \"\") (0 \"\") (0 \"\") (0 \"\") (2 \"\") (t \"hello\") (t \"hello\") (t \"aa\") (0 \"\") (0 \"\") (0 \"\") (0 \"\") (0 \"\") (0 \"hello\") (4 \"hello\") (9 \"hello\") (0 \"hello\") (0 \"hello\") (5 \"hello\") (0 \"\") (0 \"\") (0 \"\") (6 \"\") (6 \"\"))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `print_object` (`src/print.c:2110-2124`) prints SQLite databases as
/// `#<sqlite db=%p name=%s>` and statements as
/// `#<sqlite db=%p stmt=%p name=%s>`, with in-memory databases named
/// `:memory:<N>`, file databases named by expanded path, and `db` cleared to
/// NULL (`(nil)` on glibc / `0x0` elsewhere) on `sqlite-close` and
/// `sqlite-finalize`.
#[test]
fn oracle_sqlite_printed_representation_and_lifecycle() {
    let form = r#"(let* ((d1 (sqlite-open))
       (d2 (sqlite-open nil))
       (s1 (sqlite-select d1 "select 1" nil 'set))
       (p-d1 (prin1-to-string d1))
       (p-d2 (prin1-to-string d2))
       (p-s1 (prin1-to-string s1))
       (_ (sqlite-finalize s1))
       (p-s1-fin (prin1-to-string s1))
       (_ (sqlite-close d1))
       (p-d1-cls (prin1-to-string d1))
       (_ (sqlite-close d2))
       (tmp (make-temp-file "neomacs-sqlite-print-"))
       (d3 (sqlite-open tmp))
       (p-d3 (prin1-to-string d3)))
  (unwind-protect
      (let* ((re-db "^#<sqlite db=\\(0x[0-9a-f]+\\) name=:memory:\\([0-9]+\\)>$")
             (re-stmt "^#<sqlite db=\\(0x[0-9a-f]+\\) stmt=\\(0x[0-9a-f]+\\) name=:memory:\\([0-9]+\\)>$")
             (re-stmt-fin "^#<sqlite db=\\((nil)\\|0x0\\) stmt=\\(0x[0-9a-f]+\\) name=:memory:\\([0-9]+\\)>$")
             (re-db-cls "^#<sqlite db=\\((nil)\\|0x0\\) name=:memory:\\([0-9]+\\)>$")
             (d1-ok (string-match re-db p-d1))
             (d1-ptr (and d1-ok (match-string 1 p-d1)))
             (d1-num (and d1-ok (string-to-number (match-string 2 p-d1))))
             (d2-ok (string-match re-db p-d2))
             (d2-num (and d2-ok (string-to-number (match-string 2 p-d2))))
             (s1-ok (string-match re-stmt p-s1))
             (s1-db-ptr (and s1-ok (match-string 1 p-s1)))
             (s1-stmt-ptr (and s1-ok (match-string 2 p-s1)))
             (s1-num (and s1-ok (string-to-number (match-string 3 p-s1))))
             (s1-fin-ok (string-match re-stmt-fin p-s1-fin))
             (s1-fin-stmt-ptr (and s1-fin-ok (match-string 2 p-s1-fin)))
             (d1-cls-ok (string-match re-db-cls p-d1-cls))
             (d3-ok (string-match (concat "^#<sqlite db=0x[0-9a-f]+ name=" (regexp-quote (expand-file-name tmp)) ">$") p-d3)))
        (list
         (and d1-ok t)
         (and d2-ok (= d2-num (1+ d1-num)))
         (and s1-ok (equal s1-db-ptr d1-ptr) (= s1-num d1-num))
         (and s1-fin-ok (equal s1-fin-stmt-ptr s1-stmt-ptr))
         (and d1-cls-ok t)
         (and d3-ok t)))
    (when d3 (sqlite-close d3))
    (ignore-errors (delete-file tmp))))"#;
    let expect = expect_test::expect![[r#""OK (t t t t t t)""#]];
    assert_oracle_parity_expect(form, expect);
}
