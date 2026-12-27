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

/// GNU `auto_save_error` (`src/fileio.c:6243`) calls `display-warning`
/// even when that function is unbound.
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

/// GNU `command_loop_1` (`src/keyboard.c:1512-1532`) skips
/// `undo-auto--add-boundary` when `pre-command-hook` leaves
/// `this-command` nil, and calls `undefined` instead.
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

/// GNU `Frename_file` on EXDEV (`src/fileio.c:2826-2846`) moves a
/// directory by calling `copy-directory` and then `delete-directory`.
#[test]
fn oracle_rename_file_cross_device_directory_calls_copy_and_delete() {
    let form = r#"(let* ((temporary-file-directory "/tmp")
       (src (make-temp-file "rfsrc" t))
       (dst (format "/dev/shm/rfdst-%d" (emacs-pid)))
       calls)
  (if (equal (file-attribute-device-number (file-attributes src))
             (file-attribute-device-number (file-attributes "/dev/shm")))
      'inconclusive-same-filesystem
    (advice-add 'copy-directory :before
                (lambda (&rest _) (push 'copy calls)))
    (advice-add 'delete-directory :before
                (lambda (&rest _) (push 'del calls)))
    (rename-file src dst)
    (prog1 (nreverse calls)
      (delete-directory dst t))))"#;
    let expect = expect_test::expect![[r#""OK (copy del)""#]];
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
