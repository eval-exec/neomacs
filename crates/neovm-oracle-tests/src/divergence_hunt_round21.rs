//! GNU Emacs 31.1 parity for Round 21 functional behavioral divergences.
//!
//! Round 21 records valid-input Elisp operations whose return values or
//! signaled errors still diverge from the attested linux-gtk3 oracle at
//! mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.  The
//! checked-in expectations are GNU's printed results from that oracle.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `kill-buffer` repairs a shown buffer through `other-buffer-safely`
/// (`src/buffer.c:2095`, `1820-1827`).  When the replacement `*scratch*`
/// is killed by its own major mode, GNU later signals
/// `"Selecting deleted buffer"` and leaves the window on that dead buffer.
#[test]
fn oracle_kill_buffer_window_repair_signals_selecting_deleted_buffer() {
    let form = r#"(let ((b (get-buffer-create "r8-target")) (h (get-buffer-create " r8-hidden")))
  (set-window-buffer nil b)
  (dolist (x (buffer-list))
    (unless (or (eq x b) (eq (aref (buffer-name x) 0) ?\s))
      (let ((message-log-max nil)) (kill-buffer x))))
  (fset 'get-scratch-buffer-create #'ignore)
  (fset 'replace-buffer-in-windows #'ignore)
  (setq initial-major-mode
        (lambda () (get-buffer-create "r8-survivor") (kill-buffer (current-buffer))))
  (with-current-buffer h
    (let ((r (condition-case e (kill-buffer b) (error e))))
      (list r (buffer-live-p b) (buffer-live-p (window-buffer))
            (buffer-name (window-buffer))))))"#;
    let expect = expect_test::expect![[
        r#""OK ((error \"Selecting deleted buffer\") t nil nil)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `kill-buffer` makes the dying buffer not current with
/// `Fset_buffer` (`src/buffer.c:2046-2051`).  When Lisp makes that dying
/// buffer current again, GNU retires it and leaves the dead buffer current.
#[test]
fn oracle_kill_buffer_leaves_reselected_dying_buffer_current() {
    let form = r#"(let ((b (get-buffer-create "r2-target")) (h (get-buffer-create " r2-hidden"))
      (keep (get-buffer-create " r2-keep")))
  (set-window-buffer nil b)
  (dolist (x (buffer-list))
    (unless (or (eq x b) (eq (aref (buffer-name x) 0) ?\s))
      (let ((message-log-max nil)) (kill-buffer x))))
  (fset 'replace-buffer-in-windows #'ignore)
  (fset 'get-scratch-buffer-create (lambda () (set-buffer b) h))
  (set-buffer keep)
  (with-current-buffer h
    (let ((r (kill-buffer b)))
      (list r (buffer-live-p b) (eq (window-buffer) h)
            (buffer-live-p (current-buffer))
            (buffer-name (current-buffer))))))"#;
    let expect = expect_test::expect![[r#""OK (t nil t nil nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `set-window-configuration` replaces a restored window whose buffer
/// was killed with `other-buffer-safely` (`src/window.c:7964-7971`).  When
/// that call signals, GNU leaves the restored window without a live buffer.
#[test]
fn oracle_set_window_configuration_signals_without_substituting_a_live_buffer() {
    let form = r#"(progn
  (setq wk-keep (get-buffer-create "wk-keep"))
  (setq wk-gone (get-buffer-create "wk-gone"))
  (set-window-buffer (selected-window) wk-keep)
  (set-buffer wk-keep)
  (let ((tail (buffer-list)))
    (while tail
      (let ((buffer (car tail)))
        (if (or (eq buffer wk-keep) (eq buffer wk-gone)
                (eq (aref (buffer-name buffer) 0) ?\s))
            nil
          (kill-buffer buffer)))
      (setq tail (cdr tail))))
  (setq wk-w2 (split-window))
  (set-window-buffer wk-w2 wk-gone)
  (setq wk-cfg (current-window-configuration))
  (delete-window wk-w2)
  (kill-buffer wk-gone)
  (fset 'get-scratch-buffer-create (lambda () nil))
  (setq initial-major-mode (lambda () (signal 'error '("mode-boom"))))
  (list (condition-case e (set-window-configuration wk-cfg) (error e))
        (length (window-list))
        (mapcar (lambda (w) (buffer-live-p (window-buffer w))) (window-list))
        (and (window-live-p wk-w2) (buffer-name (window-buffer wk-w2)))
        (and (window-live-p wk-w2) (buffer-live-p (window-buffer wk-w2)))))"#;
    let expect = expect_test::expect![[r#""OK ((error \"mode-boom\") 1 (t) nil nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `kill-buffer` kills a base buffer's indirect buffers before the
/// base itself (`src/buffer.c:2002-2024`).  An indirect buffer created
/// later, while window repair runs, stays live with a dead base.
#[test]
fn oracle_kill_buffer_leaves_an_indirect_buffer_made_during_window_repair() {
    let form = r#"(progn
  (setq kw-base (get-buffer-create "kw-base"))
  (setq kw-hidden (get-buffer-create " kw-hidden"))
  (setq kw-made nil)
  (set-window-buffer (selected-window) kw-base)
  (let ((tail (buffer-list)))
    (while tail
      (let ((buffer (car tail)))
        (if (or (eq buffer kw-base) (eq (aref (buffer-name buffer) 0) ?\s))
            nil
          (kill-buffer buffer)))
      (setq tail (cdr tail))))
  (fset 'get-scratch-buffer-create
        (lambda ()
          (if kw-made
              nil
            (setq kw-made (make-indirect-buffer kw-base "kw-made"))
            (set-window-buffer (selected-window) kw-made))
          kw-hidden))
  (set-buffer kw-hidden)
  (list (condition-case e (kill-buffer kw-base) (error e))
        (buffer-live-p kw-base) (buffer-live-p kw-made)
        (buffer-live-p (window-buffer (selected-window)))
        (buffer-name (window-buffer (selected-window)))
        (buffer-live-p (current-buffer))
        (and (buffer-live-p kw-made) (not (buffer-live-p (buffer-base-buffer kw-made))))))"#;
    let expect = expect_test::expect![[r#""OK (t nil t t \" kw-hidden\" t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `minibuffer-next-completion` moves in the completions window and,
/// when `minibuffer-completion-auto-choose` is non-nil, inserts the
/// selected candidate (`lisp/minibuffer.el:5301-5316`).  A second move
/// therefore selects the next candidate.
#[test]
fn oracle_minibuffer_next_completion_auto_choose_advances_to_the_second_candidate() {
    let form = r#"(progn
  (defmacro r21-mini (collection &rest body)
    `(catch 'result
       (minibuffer-with-setup-hook
           (lambda ()
             (let ((executing-kbd-macro nil))
               (throw 'result (progn ,@body))))
         (let ((executing-kbd-macro t))
           (completing-read "Prompt: " ,collection)))))
  (let ((minibuffer-completion-auto-choose t))
    (r21-mini '("aaa" "bbb" "ccc")
      (execute-kbd-macro (kbd "M-<down> M-<down>"))
      (minibuffer-contents))))"#;
    let expect = expect_test::expect![[r#""OK \"bbb\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `open-dribble-file` reports a missing path with
/// `report_file_error ("Opening dribble", file)` (`src/keyboard.c:12399-12400`).
#[test]
fn oracle_open_dribble_file_reports_a_missing_path() {
    let form = r#"(condition-case e (open-dribble-file "/no/such/r21/dribble") (error e))"#;
    let expect = expect_test::expect![[
        r#""OK (file-missing \"Opening dribble\" \"No such file or directory\" \"/no/such/r21/dribble\")""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `redirect-debugging-output` reports a missing path with
/// `report_file_error ("Cannot open debugging output stream", file)`
/// (`src/print.c:974-979`).
#[test]
fn oracle_redirect_debugging_output_reports_a_missing_path() {
    let form = r#"(condition-case e (redirect-debugging-output "/no/such/r21/debug") (error e))"#;
    let expect = expect_test::expect![[
        r#""OK (file-missing \"Cannot open debugging output stream\" \"No such file or directory\" \"/no/such/r21/debug\")""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
