//! Oracle parity for the Lisp functions GNU's buffer C code calls by name
//! (emacs-31.1, a360712c9d272d950d8d8255ef74570f7e90b7d9): each call goes
//! through the function cell, so advice and redefinitions take effect.

use crate::common::assert_oracle_parity_expect;

/// `rename-buffer` calls `rename-auto-save-file` when the buffer visits no
/// file but has an auto-save name (src/buffer.c:1723-1725).
#[test]
fn oracle_rename_buffer_calls_rename_auto_save_file() {
    let form = r#"(let (calls)
  (advice-add 'rename-auto-save-file :override (lambda () (push (buffer-name) calls)))
  (with-temp-buffer (setq buffer-auto-save-file-name "/tmp/probe-ras#") (rename-buffer "probe-ras-2"))
  (with-temp-buffer (setq buffer-auto-save-file-name "/tmp/probe-ras#" buffer-file-name "/tmp/probe-ras-f")
    (rename-buffer "probe-ras-3"))
  (with-temp-buffer (rename-buffer "probe-ras-4"))
  calls)"#;
    let expect = expect_test::expect![[r#""OK (\"probe-ras-2\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `rename-buffer` always calls `uniquify--rename-buffer-advice`, with the
/// name as requested and UNIQUE (src/buffer.c:1729).
#[test]
fn oracle_rename_buffer_calls_uniquify_with_the_requested_name() {
    let form = r#"(let (calls)
  (advice-add 'uniquify--rename-buffer-advice :before
              (lambda (&rest a) (push (cons (buffer-name) a) calls)))
  (get-buffer-create "probe-u")
  (with-temp-buffer (rename-buffer "probe-u" t))
  (with-temp-buffer (rename-buffer "probe-v"))
  (nreverse calls))"#;
    let expect = expect_test::expect![[
        r#""OK ((\"probe-u<2>\" \"probe-u\" t) (\"probe-v\" \"probe-v\" nil))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// `rename-buffer` returns the name of the buffer current after
/// `uniquify--rename-buffer-advice` returns (`BVAR (current_buffer, name)`,
/// src/buffer.c:1731-1732), which need not be the renamed one.
#[test]
fn oracle_rename_buffer_returns_the_current_buffer_name_after_uniquify() {
    let form = r#"(let ((other (get-buffer-create "rn-other")))
  (fset 'uniquify--rename-buffer-advice (lambda (&rest _) (set-buffer other)))
  (with-current-buffer (get-buffer-create "rn-1")
    (list (rename-buffer "rn-2") (buffer-name (current-buffer)))))"#;
    let expect = expect_test::expect![[r#""OK (\"rn-other\" \"rn-other\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// With no other buffer, `other-buffer` returns `(get-scratch-buffer-create)`
/// (src/buffer.c:1799), which gives a new `*scratch*` its initial mode.
#[test]
fn oracle_other_buffer_calls_get_scratch_buffer_create() {
    let form = r#"(let (calls)
  (advice-add 'get-scratch-buffer-create :around (lambda (f) (push 'g calls) (funcall f)))
  (set-buffer (get-buffer-create "probe"))
  (kill-buffer "*scratch*")
  (let ((message-log-max nil)) (kill-buffer "*Messages*"))
  (let ((other (other-buffer (current-buffer))))
    (list calls (buffer-name other) (with-current-buffer other major-mode))))"#;
    let expect = expect_test::expect![[r#""OK ((g) \"*scratch*\" lisp-interaction-mode)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `other-buffer` calls it with `safe_calln`, so an error yields nil and
/// no `*scratch*` is made.
#[test]
fn oracle_other_buffer_returns_nil_when_get_scratch_buffer_create_fails() {
    let form = r#"(progn
  (advice-add 'get-scratch-buffer-create :override (lambda () (error "no scratch")))
  (set-buffer (get-buffer-create "probe"))
  (kill-buffer "*scratch*")
  (let ((message-log-max nil)) (kill-buffer "*Messages*"))
  (list (other-buffer (current-buffer)) (get-buffer "*scratch*")))"#;
    let expect = expect_test::expect![[r#""OK (nil nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// A log buffer `message` creates gets `messages-buffer-mode`, called once,
/// with that buffer current (src/xdisp.c:12341-12347).
#[test]
fn oracle_message_log_buffer_calls_messages_buffer_mode() {
    let form = r#"(let ((messages-buffer-name "*probe-log*") seen)
  (advice-add 'messages-buffer-mode :before (lambda () (push (buffer-name) seen)))
  (message "x") (message "y")
  (list seen (with-current-buffer "*probe-log*" major-mode)))"#;
    let expect = expect_test::expect![[r#""OK ((\"*probe-log*\") messages-buffer-mode)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `(message nil)` logs nothing when no printer fragment is pending:
/// `log_message` reaches `message_dolog` only through
/// `message_log_maybe_newline` (src/xdisp.c:12292-12296, 12549), so it
/// neither creates the log buffer nor calls `messages-buffer-mode`.
#[test]
fn oracle_message_nil_creates_no_log_buffer() {
    let form = r#"(let ((messages-buffer-name "*probe-nil-log*") (n 0))
  (advice-add 'messages-buffer-mode :before (lambda () (setq n (1+ n))))
  (message nil)
  (message "")
  (list n (get-buffer "*probe-nil-log*")))"#;
    let expect = expect_test::expect![[r#""OK (0 nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `kill-buffer` calls `replace-buffer-in-windows` whatever
/// `kill-buffer-quit-windows` says (src/buffer.c:2032, src/window.c:3724-3727).
#[test]
fn oracle_kill_buffer_calls_replace_buffer_in_windows() {
    let form = r#"(let ((n 0))
  (advice-add 'replace-buffer-in-windows :before (lambda (&rest _) (setq n (1+ n))))
  (list (let ((kill-buffer-quit-windows t)) (kill-buffer (get-buffer-create "kq")) n)
        (let ((kill-buffer-quit-windows nil)) (kill-buffer (get-buffer-create "kq2")) n)))"#;
    let expect = expect_test::expect![[r#""OK (1 2)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `kill-buffer` repairs the windows that still show the buffer before it
/// retires it (`replace_buffer_in_windows_safely`, src/buffer.c:2095, ahead of
/// 2147-2150).  When `other_buffer_safely` signals there, from
/// `set-buffer-major-mode` on a new `*scratch*` (src/buffer.c:1820-1826), the
/// buffer is still live and still shown.
#[test]
fn oracle_kill_buffer_keeps_the_buffer_live_when_window_repair_signals() {
    let form = r#"(let ((b (get-buffer-create "kb-target")))
  (set-window-buffer nil b)
  (dolist (x (buffer-list))
    (unless (or (eq x b) (eq (aref (buffer-name x) 0) ?\s)) (kill-buffer x)))
  (fset 'get-scratch-buffer-create #'ignore)
  (fset 'replace-buffer-in-windows #'ignore)
  (setq initial-major-mode (lambda () (error "mode-boom")))
  (let ((err (with-temp-buffer (condition-case e (kill-buffer b) (error e)))))
    (list err (buffer-live-p b) (eq (window-buffer) b) (buffer-name b)
          (buffer-live-p (get-buffer "*scratch*")))))"#;
    let expect = expect_test::expect![[r#""OK ((error \"mode-boom\") t t \"kb-target\" t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `set-window-configuration` gives a window whose buffer was killed
/// `other_buffer_safely (Fcurrent_buffer ())` (src/window.c:7971), which
/// always returns a live buffer: when `get-scratch-buffer-create` fails it
/// makes `*scratch*` itself, with `set-buffer-major-mode`
/// (src/buffer.c:1820-1826).
#[test]
fn oracle_window_configuration_replaces_a_killed_buffer_safely() {
    let form = r#"(let* ((b (get-buffer-create "dwc")) (w2 (split-window)) cfg)
  (set-window-buffer w2 b)
  (setq cfg (current-window-configuration))
  (delete-window w2)
  (set-buffer (get-buffer-create "probe"))
  (kill-buffer b)
  (kill-buffer "*scratch*")
  (let ((message-log-max nil)) (kill-buffer "*Messages*"))
  (advice-add 'get-scratch-buffer-create :override (lambda () (error "no scratch")))
  (set-window-configuration cfg)
  (list (mapcar (lambda (w) (buffer-name (window-buffer w))) (window-list))
        (with-current-buffer "*scratch*" major-mode)))"#;
    let expect =
        expect_test::expect![[r#""OK ((\"probe\" \"*scratch*\") lisp-interaction-mode)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `kill-buffer` takes the buffer off `Vbuffer_alist` (src/buffer.c:2093)
/// before `replace_buffer_in_windows_safely` (2095).  Killing a shown
/// `*scratch*` with no other buffer to offer therefore calls
/// `get-scratch-buffer-create` once, and it makes a fresh `*scratch*`: the
/// dying one is no longer found by name.
#[test]
fn oracle_kill_buffer_calls_get_scratch_buffer_create_once_for_a_shown_scratch() {
    let form = r#"(let ((old (get-buffer-create "*scratch*")) (n 0))
  (set-window-buffer nil old)
  (dolist (x (buffer-list))
    (unless (or (eq x old) (eq (aref (buffer-name x) 0) ?\s))
      (let ((message-log-max nil)) (kill-buffer x))))
  (fset 'replace-buffer-in-windows #'ignore)
  (advice-add 'get-scratch-buffer-create :around
              (lambda (f) (setq n (1+ n)) (funcall f)))
  (let ((r (with-temp-buffer (kill-buffer old))))
    (list r n (buffer-live-p old) (buffer-name (window-buffer))
          (eq (window-buffer) (get-buffer "*scratch*"))
          (buffer-live-p (window-buffer)))))"#;
    let expect = expect_test::expect![[r#""OK (t 1 nil \"*scratch*\" t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// When the last window repair signals, the buffer `kill-buffer` delisted
/// stays live and shown but is off the buffer list: `buffer-list` omits it and
/// `get-buffer` finds the `*scratch*` the repair made instead
/// (src/buffer.c:2093-2095, 1820-1826).
#[test]
fn oracle_kill_buffer_leaves_a_live_unlisted_buffer_when_window_repair_signals() {
    let form = r#"(let ((old (get-buffer-create "*scratch*")))
  (set-window-buffer nil old)
  (dolist (x (buffer-list))
    (unless (or (eq x old) (eq (aref (buffer-name x) 0) ?\s))
      (let ((message-log-max nil)) (kill-buffer x))))
  (fset 'get-scratch-buffer-create #'ignore)
  (fset 'replace-buffer-in-windows #'ignore)
  (setq initial-major-mode (lambda () (error "mode-boom")))
  (let ((err (with-temp-buffer (condition-case e (kill-buffer old) (error e)))))
    (list err (buffer-live-p old) (buffer-name old) (eq (window-buffer) old)
          (memq old (buffer-list)) (eq (get-buffer "*scratch*") old)
          (buffer-live-p (get-buffer "*scratch*")))))"#;
    let expect =
        expect_test::expect![[r#""OK ((error \"mode-boom\") t \"*scratch*\" t nil nil t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// A `get-scratch-buffer-create` that makes the target current again and
/// returns a hidden buffer: the window gets that buffer and the target dies.
/// GNU then leaves the killed target current; Neomacs keeps a live current
/// buffer, so the row checks only the kill and the window, and restores a
/// live buffer before it returns (the harness needs one after the form).
#[test]
fn oracle_kill_buffer_survives_a_scratch_function_that_reselects_the_target() {
    let form = r#"(let ((b (get-buffer-create "r2-target")) (h (get-buffer-create " r2-hidden"))
      (keep (get-buffer-create " r2-keep")))
  (set-window-buffer nil b)
  (dolist (x (buffer-list))
    (unless (or (eq x b) (eq (aref (buffer-name x) 0) ?\s))
      (let ((message-log-max nil)) (kill-buffer x))))
  (fset 'replace-buffer-in-windows #'ignore)
  (fset 'get-scratch-buffer-create (lambda () (set-buffer b) h))
  (set-buffer keep)
  (list (with-current-buffer h
          (let ((r (kill-buffer b)))
            (list r (buffer-live-p b) (eq (window-buffer) h))))
        (eq (current-buffer) keep)))"#;
    let expect = expect_test::expect![[r#""OK ((t nil t) t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `set-window-configuration` repairs a window whose buffer died with
/// `other_buffer_safely (Fcurrent_buffer ())` (src/window.c:7971).  When the
/// current buffer is `*scratch*` and nothing else qualifies, the existing
/// `*scratch*` that `get-scratch-buffer-create` returns is used as is, even
/// though it is the buffer to avoid (src/buffer.c:1820-1827): its major mode
/// is not reset.
#[test]
fn oracle_window_configuration_keeps_the_current_scratch_buffers_mode() {
    let form = r#"(let* ((s (get-buffer-create "*scratch*")) (b (get-buffer-create "r5-b")) cfg)
  (set-window-buffer nil s)
  (with-current-buffer s (fundamental-mode))
  (dolist (x (buffer-list))
    (unless (or (eq x s) (eq x b) (eq (aref (buffer-name x) 0) ?\s))
      (let ((message-log-max nil)) (kill-buffer x))))
  (set-window-buffer (split-window) b)
  (setq cfg (current-window-configuration))
  (delete-other-windows)
  (kill-buffer b)
  (set-buffer s)
  (set-window-configuration cfg)
  (list (with-current-buffer s major-mode)
        (mapcar (lambda (w) (buffer-name (window-buffer w))) (window-list))))"#;
    let expect = expect_test::expect![[r#""OK (fundamental-mode (\"*scratch*\" \"*scratch*\"))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `kill-buffer` drops the buffer from the frames' buffer lists
/// (`frames_discard_buffer`, src/buffer.c:2083) before it delists it (2093)
/// and repairs the windows (2095).  When that repair signals, the frame's
/// `buffer-list` no longer has the live buffer either.
#[test]
fn oracle_kill_buffer_drops_the_buffer_from_frame_lists_before_window_repair() {
    let form = r#"(let ((old (get-buffer-create "*scratch*")))
  (switch-to-buffer old)
  (dolist (x (buffer-list))
    (unless (or (eq x old) (eq (aref (buffer-name x) 0) ?\s))
      (let ((message-log-max nil)) (kill-buffer x))))
  (fset 'get-scratch-buffer-create #'ignore)
  (fset 'replace-buffer-in-windows #'ignore)
  (setq initial-major-mode (lambda () (error "mode-boom")))
  (let ((before (and (memq old (frame-parameter nil 'buffer-list)) t))
        (err (with-temp-buffer (condition-case e (kill-buffer old) (error e)))))
    (list before err (buffer-live-p old)
          (memq old (frame-parameter nil 'buffer-list))
          (memq old (buffer-list (selected-frame))))))"#;
    let expect = expect_test::expect![[r#""OK (t (error \"mode-boom\") t nil nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// Killing a base buffer while its indirect child is current: GNU kills the
/// child first and selects `other-buffer` for it (src/buffer.c:2006-2024,
/// 2046-2051), and the kill ends in a live current buffer, the `*scratch*`
/// that one `get-scratch-buffer-create` call made.
#[test]
fn oracle_kill_buffer_replaces_a_current_indirect_child_before_retirement() {
    let form = r#"(let* ((b (get-buffer-create "r7-base")) (c (make-indirect-buffer b "r7-child"))
              (h (get-buffer-create " r7-hidden")) (n 0))
  (set-window-buffer nil h)
  (dolist (x (buffer-list))
    (unless (or (eq x b) (eq x c) (eq (aref (buffer-name x) 0) ?\s))
      (let ((message-log-max nil)) (kill-buffer x))))
  (advice-add 'get-scratch-buffer-create :around
              (lambda (f) (setq n (1+ n)) (funcall f)))
  (with-current-buffer c
    (let ((r (kill-buffer b)))
      (list r (buffer-live-p b) (buffer-live-p c) n
            (buffer-name (current-buffer)) (buffer-live-p (current-buffer))))))"#;
    let expect = expect_test::expect![[r#""OK (t nil nil 1 \"*scratch*\" t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The window repair's `*scratch*` is killed by its own major mode
/// (src/buffer.c:1824-1825).  GNU's kill then signals with the target still
/// live; it also leaves the window on the dead `*scratch*`, which Neomacs does
/// not do, so the row checks the signal and the target.
#[test]
fn oracle_kill_buffer_signals_when_the_window_repair_buffer_dies() {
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
    (let ((r (condition-case e (kill-buffer b) (error (car e)))))
      (list r (buffer-live-p b)))))"#;
    let expect = expect_test::expect![[r#""OK (error t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// Killing a base buffer while its undisplayed indirect child is current:
/// the child's replacement (src/buffer.c:2046-2051) is the only Lisp call
/// needed.  No window shows a dying buffer, so `replace_buffer_in_windows_safely`
/// (2095) looks for no other buffer, and `get-scratch-buffer-create` runs
/// once.
#[test]
fn oracle_kill_buffer_calls_get_scratch_buffer_create_once_for_a_current_child() {
    let form = r#"(let* ((b (get-buffer-create "r9-base")) (c (make-indirect-buffer b "r9-child"))
              (h (get-buffer-create " r9-hidden")) (n 0))
  (set-window-buffer nil h)
  (dolist (x (buffer-list))
    (unless (or (eq x b) (eq x c) (eq (aref (buffer-name x) 0) ?\s))
      (let ((message-log-max nil)) (kill-buffer x))))
  (fset 'replace-buffer-in-windows #'ignore)
  (fset 'get-scratch-buffer-create (lambda () (setq n (1+ n)) (and (= n 1) h)))
  (setq initial-major-mode (lambda () (error "mode-boom")))
  (with-current-buffer c
    (let ((r (condition-case e (kill-buffer b) (error e))))
      (list r n (buffer-live-p b) (buffer-live-p c) (eq (current-buffer) h)))))"#;
    let expect = expect_test::expect![[r#""OK (t 1 nil nil t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `kill-buffer` makes the buffer not current with
/// `Fset_buffer (Fother_buffer (buffer, Qnil, Qnil))` (src/buffer.c:2046-2051).
/// When `get-scratch-buffer-create` signals, `other-buffer` returns nil
/// (`safe_calln`, 1799), and `set-buffer` signals on it (2428-2430, `Fget_buffer`'s
/// `CHECK_STRING`, 488): the kill fails and the buffer stays live and current.
#[test]
fn oracle_kill_buffer_signals_when_other_buffer_yields_nil() {
    let form = r#"(let ((b (get-buffer-create "r10-target")))
  (set-window-buffer nil (get-buffer-create " r10-hidden"))
  (set-buffer b)
  (dolist (x (buffer-list))
    (unless (or (eq x b) (eq (aref (buffer-name x) 0) ?\s))
      (let ((message-log-max nil)) (kill-buffer x))))
  (fset 'get-scratch-buffer-create (lambda () (error "no-scratch")))
  (let ((r (condition-case e (kill-buffer b) (error e))))
    (list r (buffer-live-p b) (eq (current-buffer) b))))"#;
    let expect = expect_test::expect![[r#""OK ((wrong-type-argument stringp nil) t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `kill-buffer` kills a base buffer's indirect buffers first, each by its own
/// `Fkill_buffer` (src/buffer.c:2002-2025).  The child's own kill selects
/// `(other-buffer child)`, the base; the base's kill then gets nil from
/// `other-buffer` and `set-buffer` signals (2046-2051, 2428-2430).
#[test]
fn oracle_kill_buffer_kills_a_current_indirect_child_by_its_own_kill() {
    let form = r#"(let* ((b (get-buffer-create "g1-base")) (c (make-indirect-buffer b "g1-child")))
  (set-window-buffer nil (get-buffer-create " g1-hidden"))
  (dolist (x (buffer-list))
    (unless (or (eq x b) (eq x c) (eq (aref (buffer-name x) 0) ?\s))
      (let ((message-log-max nil)) (kill-buffer x))))
  (fset 'get-scratch-buffer-create #'ignore)
  (fset 'replace-buffer-in-windows #'ignore)
  (set-buffer c)
  (let ((r (condition-case e (kill-buffer b) (error e))))
    (list r (buffer-live-p b) (buffer-live-p c) (buffer-name (current-buffer)))))"#;
    let expect =
        expect_test::expect![[r#""OK ((wrong-type-argument stringp nil) t nil \"g1-base\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// Each indirect buffer's own kill runs its `kill-buffer-hook`
/// (src/buffer.c:2002-2025, 1985-1986).
#[test]
fn oracle_kill_buffer_runs_an_indirect_childs_kill_buffer_hook() {
    let form = r#"(let* ((b (get-buffer-create "g2-base")) (c (make-indirect-buffer b "g2-child")) (log nil))
  (with-current-buffer c
    (add-hook 'kill-buffer-hook (lambda () (push (buffer-name) log)) nil t))
  (with-current-buffer b
    (add-hook 'kill-buffer-hook (lambda () (push (buffer-name) log)) nil t))
  (list (kill-buffer b) (nreverse log) (buffer-live-p c)))"#;
    let expect = expect_test::expect![[r#""OK (t (\"g2-base\" \"g2-child\") nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// An indirect buffer that refuses to die stops its base's kill with
/// "Unable to kill buffer whose indirect buffer `%s' cannot be killed"
/// (src/buffer.c:2017).
#[test]
fn oracle_kill_buffer_stops_when_an_indirect_child_refuses() {
    let form = r#"(let* ((b (get-buffer-create "g3-base")) (c (make-indirect-buffer b "g3-child")))
  (with-current-buffer c
    (add-hook 'kill-buffer-query-functions (lambda () nil) nil t))
  (list (condition-case e (kill-buffer b) (error e)) (buffer-live-p b) (buffer-live-p c)))"#;
    let expect = expect_test::expect![[
        r#""OK ((error \"Unable to kill buffer whose indirect buffer ‘g3-child’ cannot be killed\") t t)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// The indirect buffer's own kill calls `replace-buffer-in-windows` for it
/// before the base's call (src/buffer.c:2002-2025, 2031).
#[test]
fn oracle_kill_buffer_replaces_an_indirect_child_in_windows_by_its_own_kill() {
    let form = r#"(let* ((b (get-buffer-create "g4-base")) (c (make-indirect-buffer b "g4-child")) (n nil))
  (set-window-buffer nil c)
  (advice-add 'replace-buffer-in-windows :before (lambda (buf) (push (buffer-name buf) n)))
  (list (kill-buffer b) (nreverse n) (buffer-live-p (window-buffer))))"#;
    let expect = expect_test::expect![[r#""OK (t (\"g4-child\" \"g4-base\") t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `kill-buffer` meets a base buffer's indirect buffers in buffer-list order
/// (`FOR_EACH_LIVE_BUFFER`, src/buffer.c:2010-2020), so a refusing child
/// ahead of another in the list stops the kill before the other dies.
#[test]
fn oracle_kill_buffer_kills_indirect_children_in_buffer_list_order() {
    let form = r#"(let* ((b (get-buffer-create "o-base")) (a (make-indirect-buffer b "o-a"))
       (c (make-indirect-buffer b "o-c")))
  (with-current-buffer c
    (add-hook 'kill-buffer-query-functions (lambda () nil) nil t))
  (bury-buffer a)
  (list (condition-case e (kill-buffer b) (error e))
        (buffer-live-p b) (buffer-live-p a) (buffer-live-p c)))"#;
    let expect = expect_test::expect![[
        r#""OK ((error \"Unable to kill buffer whose indirect buffer ‘o-c’ cannot be killed\") t t t)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// An indirect buffer of an indirect buffer gets the root base
/// (src/buffer.c:851-855), so killing the root kills both.
#[test]
fn oracle_kill_buffer_kills_an_indirect_buffer_of_an_indirect_buffer() {
    let form = r#"(let* ((b (get-buffer-create "ii-base")) (c (make-indirect-buffer b "ii-c"))
       (d (make-indirect-buffer c "ii-d")))
  (list (eq (buffer-base-buffer d) b) (kill-buffer b) (buffer-live-p c) (buffer-live-p d)))"#;
    let expect = expect_test::expect![[r#""OK (t t nil nil)""#]];
    assert_oracle_parity_expect(form, expect);
}
