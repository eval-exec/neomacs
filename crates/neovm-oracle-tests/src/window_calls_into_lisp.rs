//! Oracle parity for the Lisp functions GNU's window C code calls by name
//! (emacs-31.1, a360712c9d272d950d8d8255ef74570f7e90b7d9): each call goes
//! through the function cell, so advice and redefinitions take effect.

use crate::common::assert_oracle_parity_expect;

/// `set-window-buffer` calls `record-window-buffer` once when the window
/// changes buffers, and not for its current buffer (src/window.c:4464-4476).
#[test]
fn oracle_set_window_buffer_calls_record_window_buffer() {
    let form = r#"(let ((n 0))
  (advice-add 'record-window-buffer :before (lambda (&rest _) (setq n (1+ n))))
  (set-window-buffer nil (get-buffer-create "rb"))
  (set-window-buffer nil "rb")
  n)"#;
    let expect = expect_test::expect![[r#""OK 1""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The recorded window point keeps `window-point-insertion-type`
/// (lisp/window.el `record-window-buffer`, via `copy-marker`).
#[test]
fn oracle_record_window_buffer_keeps_the_point_insertion_type() {
    let form = r#"(with-current-buffer "*scratch*"
  (set-window-buffer nil (current-buffer))
  (setq-local window-point-insertion-type t)
  (set-window-buffer nil (get-buffer-create "rb"))
  (marker-insertion-type (nth 2 (car (window-prev-buffers)))))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `record-window-buffer` runs after a weak dedication is reset and before
/// `unshow_buffer` (src/window.c:4466-4478): it sees the old buffer, the
/// window's point and no dedication.
#[test]
fn oracle_record_window_buffer_sees_the_outgoing_window() {
    let form = r#"(let* ((w (selected-window)) (log nil)
       (a (get-buffer-create "sa")) (b (get-buffer-create "sb")))
  (set-window-buffer w a)
  (with-current-buffer a (insert "hello world") (goto-char 3))
  (set-window-point w 5)
  (set-window-dedicated-p w 'weak)
  (advice-add 'record-window-buffer :before
              (lambda (&optional win)
                (push (list (buffer-name (window-buffer win)) (window-dedicated-p win)
                            (window-point win) (with-current-buffer a (point)))
                      log)))
  (set-window-buffer w b)
  (list log (with-current-buffer a (point))))"#;
    let expect = expect_test::expect![[r#""OK (((\"sa\" nil 5 5)) 5)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// A redefined `record-window-buffer` replaces the history bookkeeping:
/// `set-window-buffer` itself records nothing.
#[test]
fn oracle_redefined_record_window_buffer_owns_the_history() {
    let form = r#"(let ((w (selected-window)) (log nil))
  (set-window-buffer w (get-buffer-create "ra"))
  (set-window-prev-buffers w nil)
  (fset 'record-window-buffer (lambda (&optional win) (push (buffer-name (window-buffer win)) log)))
  (set-window-buffer w (get-buffer-create "rbb"))
  (list log (window-prev-buffers w) (window-next-buffers w)))"#;
    let expect = expect_test::expect![[r#""OK ((\"ra\") nil nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `set-window-configuration` calls `record-window-buffer` for a live
/// window it gives another buffer (src/window.c:7754-7769).
#[test]
fn oracle_set_window_configuration_calls_record_window_buffer() {
    let form = r#"(let* ((w (selected-window)) (a (get-buffer-create "ca"))
       (b (get-buffer-create "cb")) cfg log)
  (set-window-buffer w a)
  (setq cfg (current-window-configuration))
  (set-window-buffer w b)
  (advice-add 'record-window-buffer :before
              (lambda (&optional win) (push (list (eq win w) (buffer-name (window-buffer win))) log)))
  (set-window-configuration cfg)
  (list log (buffer-name (window-buffer w))
        (mapcar (lambda (e) (buffer-name (car e))) (window-prev-buffers w))))"#;
    let expect = expect_test::expect![[r#""OK (((t \"cb\")) \"ca\" (\"cb\" \"*scratch*\"))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// A restored window whose dedicated buffer was killed is deleted through
/// `window-deletable-p` and `delete-window` (src/window.c:2679-2684,
/// 7988-7994, 8048-8054).
#[test]
fn oracle_set_window_configuration_deletes_a_killed_dedicated_window() {
    let form = r#"(let* ((b (get-buffer-create "dw")) (w2 (split-window)) cfg (n 0))
  (set-window-buffer w2 b)
  (set-window-dedicated-p w2 t)
  (setq cfg (current-window-configuration))
  (delete-window w2)
  (kill-buffer b)
  (advice-add 'window-deletable-p :before (lambda (&rest _) (setq n (1+ n))))
  (advice-add 'delete-window :before (lambda (&rest _) (setq n (+ n 10))))
  (set-window-configuration cfg)
  (list n (length (window-list))))"#;
    let expect = expect_test::expect![[r#""OK (11 1)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `delete` and nil values of `window-restore-killed-buffer-windows` on an
/// undedicated window whose buffer was killed.  GNU tests `FUNCTIONP` first
/// (src/window.c:7979-7994), and `delete` is fbound, so `delete` reports the
/// window to the list function `delete` (an error `safe_calln` mutes) instead
/// of deleting it.
#[test]
fn oracle_window_restore_killed_buffer_windows_delete_and_nil() {
    let form = r#"(let* ((b (get-buffer-create "dw3")) (w2 (split-window)) cfg)
  (set-window-buffer w2 b)
  (setq cfg (current-window-configuration))
  (delete-window w2)
  (kill-buffer b)
  (list (let ((window-restore-killed-buffer-windows 'delete))
          (set-window-configuration cfg) (length (window-list)))
        (let ((window-restore-killed-buffer-windows nil))
          (set-window-configuration cfg) (length (window-list)))))"#;
    let expect = expect_test::expect![[r#""OK (2 2)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `delete` keeps even a dedicated window that nil would delete: as a
/// function value it bypasses the deletion policy (src/window.c:7979-7994),
/// so `window-deletable-p` is never asked.
#[test]
fn oracle_window_restore_killed_buffer_windows_delete_keeps_a_dedicated_window() {
    let form = r#"(let* ((b (get-buffer-create "dw5")) (w2 (split-window)) cfg asked)
  (set-window-buffer w2 b)
  (set-window-dedicated-p w2 t)
  (setq cfg (current-window-configuration))
  (delete-window w2)
  (kill-buffer b)
  (advice-add 'window-deletable-p :before (lambda (&rest _) (setq asked t)))
  (let ((window-restore-killed-buffer-windows 'delete))
    (set-window-configuration cfg))
  (list (length (window-list)) asked (window-live-p w2) (window-dedicated-p w2)))"#;
    let expect = expect_test::expect![[r#""OK (2 nil t nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// A function value of `window-restore-killed-buffer-windows` gets the frame,
/// an entry per window that got another buffer, and `configuration`
/// (src/window.c:7979-7987, 8102-8104).
#[test]
fn oracle_window_restore_killed_buffer_windows_function_gets_substituted_windows() {
    let form = r#"(let* ((b (get-buffer-create "rk")) (c (get-buffer-create "rkc"))
       (w2 (split-window)) cfg log)
  (set-window-buffer w2 b)
  (with-current-buffer b (insert "abcdef"))
  (set-window-point w2 4)
  (setq cfg (current-window-configuration))
  (delete-window w2)
  (kill-buffer b)
  (let ((window-restore-killed-buffer-windows
         (lambda (f ws how)
           (push (list (eq f (selected-frame)) how
                       (mapcar (lambda (e) (list (windowp (car e)) (buffer-live-p (nth 1 e))
                                                 (nth 2 e) (nth 3 e) (nth 4 e) (nth 5 e)))
                               ws))
                 log))))
    (set-window-configuration cfg))
  (list log (length (window-list)) c))"#;
    let expect = expect_test::expect![[
        r#""OK (((t configuration ((t nil 1 4 nil nil)))) 2 #<buffer rkc>)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// A live window whose saved buffer was killed keeps its buffer and is
/// reported with a t entry (src/window.c:7939-7962).
#[test]
fn oracle_window_restore_killed_buffer_windows_function_gets_kept_windows() {
    let form = r#"(let* ((b (get-buffer-create "rkk")) (c (get-buffer-create "rkkc"))
       (w2 (split-window)) cfg log)
  (set-window-buffer w2 c)
  (set-window-buffer w2 b)
  (setq cfg (current-window-configuration))
  (kill-buffer b)
  (let ((window-restore-killed-buffer-windows
         (lambda (_f ws how)
           (push (list how (mapcar (lambda (e) (list (eq (car e) w2) (nth 4 e) (nth 5 e))) ws))
                 log))))
    (set-window-configuration cfg))
  (list log (buffer-name (window-buffer w2))))"#;
    let expect = expect_test::expect![[r#""OK (((configuration ((t nil t)))) \"rkkc\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `other-window-for-scrolling` pops up `other-window-scroll-buffer` through
/// `display-buffer` with NOT-THIS-WINDOW t (src/window.c:4486-4490, 7069-7075).
#[test]
fn oracle_other_window_for_scrolling_displays_the_scroll_buffer() {
    let form = r#"(progn
  (split-window)
  (let* ((log nil) (other-window-scroll-buffer (get-buffer-create "osb")))
    (advice-add 'display-buffer :before (lambda (&rest a) (push (cdr a) log)))
    (list (window-buffer (other-window-for-scrolling)) log)))"#;
    let expect = expect_test::expect![[r#""OK (#<buffer osb> ((t nil)))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// A window already showing `other-window-scroll-buffer` is used without
/// `display-buffer`.
#[test]
fn oracle_other_window_for_scrolling_uses_a_window_showing_the_buffer() {
    let form = r#"(let* ((w2 (split-window)) (log nil)
       (other-window-scroll-buffer (get-buffer-create "osb2")))
  (set-window-buffer w2 other-window-scroll-buffer)
  (advice-add 'display-buffer :before (lambda (&rest a) (push a log)))
  (list (eq (other-window-for-scrolling) w2) log))"#;
    let expect = expect_test::expect![[r#""OK (t nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `other-window-scroll-default` supplies the window; the result must be a
/// live window other than the selected one (src/window.c:7076-7095).
#[test]
fn oracle_other_window_for_scrolling_calls_the_scroll_default() {
    let form = r#"(let* ((w2 (split-window))
       (other-window-scroll-default (lambda () (selected-window))))
  (list (condition-case e (other-window-for-scrolling) (error e))
        (let ((other-window-scroll-default (lambda () w2)))
          (eq (other-window-for-scrolling) w2))
        (let ((other-window-scroll-default (lambda () 42)))
          (condition-case e (other-window-for-scrolling) (error e)))))"#;
    let expect = expect_test::expect![[
        r#""OK ((error \"There is no other window\") t (wrong-type-argument window-live-p 42))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// With one window, `display-buffer` pops up a new window for the scroll
/// buffer instead of failing.
#[test]
fn oracle_other_window_for_scrolling_pops_up_from_a_single_window() {
    let form = r#"(let ((other-window-scroll-buffer (get-buffer-create "osb4"))
      (display-buffer-overriding-action '(display-buffer-same-window)))
  (list (window-buffer (condition-case e (other-window-for-scrolling) (error (selected-window))))
        (length (window-list))))"#;
    let expect = expect_test::expect![[r#""OK (#<buffer osb4> 2)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// A killed `other-window-scroll-buffer` is ignored.
#[test]
fn oracle_other_window_for_scrolling_ignores_a_killed_scroll_buffer() {
    let form = r#"(let* ((w2 (split-window))
       (other-window-scroll-buffer (get-buffer-create "osb5")))
  (kill-buffer other-window-scroll-buffer)
  (eq (other-window-for-scrolling) w2))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `read-from-minibuffer` records the minibuffer window's buffer through
/// `record-window-buffer` (src/minibuf.c:692).
#[test]
fn oracle_read_from_minibuffer_calls_record_window_buffer() {
    let form = r#"(let (calls)
  (advice-add 'record-window-buffer :before
              (lambda (&rest a) (push (window-minibuffer-p (car a)) calls)))
  (global-set-key [f5] (lambda () (interactive) (read-from-minibuffer "x: ")))
  (execute-kbd-macro [f5 ?a return])
  calls)"#;
    let expect = expect_test::expect![[r#""OK (t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The entry's START and POINT are `marker-last-position` of the saved
/// markers, which followed the buffer's edits until it was killed
/// (src/window.c:7984-7985).
#[test]
fn oracle_window_restore_killed_buffer_windows_reports_the_markers_last_positions() {
    let form = r#"(let* ((b (get-buffer-create "rkm")) (w2 (split-window)) cfg log)
  (set-window-buffer w2 b)
  (with-current-buffer b (insert "abcdefgh"))
  (set-window-start w2 3)
  (set-window-point w2 6)
  (setq cfg (current-window-configuration))
  (with-current-buffer b (goto-char 1) (insert "XYZ"))
  (delete-window w2)
  (kill-buffer b)
  (let ((window-restore-killed-buffer-windows
         (lambda (_f ws _how)
           (setq log (mapcar (lambda (e) (list (nth 2 e) (nth 3 e))) ws)))))
    (set-window-configuration cfg))
  log)"#;
    let expect = expect_test::expect![[r#""OK ((6 9))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `record-window-buffer` runs before the saved tree is installed, so a
/// collection there must not free the markers the restore installs
/// (src/window.c:7754-7769).
#[test]
fn oracle_set_window_configuration_keeps_its_markers_across_a_collection_in_record_window_buffer() {
    let form = r#"(let* ((a (get-buffer-create "gca")) (b (get-buffer-create "gcb"))
       (w2 (split-window)) cfg)
  (with-current-buffer a (insert "0123456789"))
  (set-window-buffer w2 a)
  (set-window-point w2 5)
  (setq cfg (current-window-configuration))
  (set-window-buffer w2 b)
  (advice-add 'record-window-buffer :before (lambda (&rest _) (garbage-collect)))
  (set-window-configuration cfg)
  (with-current-buffer a (goto-char 1) (insert "XX"))
  (list (eq (window-buffer w2) a) (window-point w2) (window-start w2)))"#;
    let expect = expect_test::expect![[r#""OK (t 7 1)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The pre-loop tests each saved window when it reaches it: a
/// `record-window-buffer` call that gives a later window its saved buffer
/// back means that window is not recorded again (src/window.c:7756-7769).
#[test]
fn oracle_set_window_configuration_rechecks_each_window_before_recording_it() {
    let form = r#"(let* ((a (get-buffer-create "pa")) (b (get-buffer-create "pb"))
       (c (get-buffer-create "pc")) (w1 (selected-window)) (w2 (split-window)) cfg calls)
  (set-window-buffer w1 a)
  (set-window-buffer w2 b)
  (setq cfg (current-window-configuration))
  (set-window-buffer w1 c)
  (set-window-buffer w2 c)
  (advice-add 'record-window-buffer :before
              (lambda (w &rest _)
                (push (cond ((eq w w1) 'w1) ((eq w w2) 'w2) (t w)) calls)
                (when (eq w w1) (set-window-buffer w2 b))))
  (set-window-configuration cfg)
  (nreverse calls))"#;
    let expect = expect_test::expect![[r#""OK (w1 w2)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// Text that `record-window-buffer` inserts into a saved buffer moves the
/// saved markers, so the restored window shows the moved positions
/// (src/window.c:7754-7769, 7917-7926).
#[test]
fn oracle_set_window_configuration_follows_edits_made_by_record_window_buffer() {
    let form = r#"(let* ((a (get-buffer-create "ea")) (b (get-buffer-create "eb"))
       (w2 (split-window)) cfg)
  (with-current-buffer a (insert "0123456789"))
  (set-window-buffer w2 a)
  (set-window-start w2 3)
  (set-window-point w2 5)
  (setq cfg (current-window-configuration))
  (set-window-buffer w2 b)
  (advice-add 'record-window-buffer :before
              (lambda (&rest _) (with-current-buffer a (goto-char 1) (insert "XX"))))
  (set-window-configuration cfg)
  (list (window-start w2) (window-point w2)))"#;
    let expect = expect_test::expect![[r#""OK (5 7)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU copies a saved window's positions into the window with
/// `set_marker_restricted` after the pre-loop's `record-window-buffer` calls
/// (`src/window.c:7754-7769`, then the install at 7929-7931), so it clamps to
/// the narrowing that Lisp leaves, not the narrowing in force when the
/// restore began.
#[test]
fn oracle_set_window_configuration_clamps_to_the_narrowing_record_window_buffer_leaves() {
    let form = r#"(let* ((a (get-buffer-create "na")) (b (get-buffer-create "nb"))
       (w2 (split-window)) cfg widened)
  (with-current-buffer a (insert "0123456789"))
  (set-window-buffer w2 a)
  (set-window-start w2 3)
  (set-window-point w2 5)
  (setq cfg (current-window-configuration))
  (set-window-buffer w2 b)
  (with-current-buffer a (narrow-to-region 8 11))
  (let ((widen-a (lambda (&rest _) (with-current-buffer a (widen)))))
    (advice-add 'record-window-buffer :before widen-a)
    (set-window-configuration cfg)
    (advice-remove 'record-window-buffer widen-a))
  (setq widened (list (window-start w2) (window-point w2)))
  (set-window-buffer w2 b)
  (with-current-buffer a (narrow-to-region 8 11))
  (set-window-configuration cfg)
  (list widened (list (window-start w2) (window-point w2))))"#;
    let expect = expect_test::expect![[r#""OK ((3 5) (8 8))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The configuration being restored stays usable while the pre-loop's Lisp
/// runs, however many configurations that Lisp saves.  GNU's configuration is
/// an ordinary Lisp object, so nothing that Lisp does can discard the saved
/// windows the restore is about to install.
#[test]
fn oracle_set_window_configuration_survives_record_window_buffer_saving_many_configurations() {
    let form = r#"(let* ((a (get-buffer-create "ma")) (b (get-buffer-create "mb"))
       (w2 (split-window)) (saving t) cfg)
  (with-current-buffer a (insert "0123456789"))
  (set-window-buffer w2 a)
  (set-window-start w2 3)
  (setq cfg (current-window-configuration))
  (set-window-buffer w2 b)
  (advice-add 'record-window-buffer :before
              (lambda (&rest _)
                (when saving
                  (setq saving nil)
                  (dotimes (_ 4097) (current-window-configuration)))))
  (set-window-configuration cfg)
  (list (eq (window-buffer w2) a) (window-start w2)))"#;
    let expect = expect_test::expect![[r#""OK (t 3)""#]];
    assert_oracle_parity_expect(form, expect);
}
