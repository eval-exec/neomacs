//! `kill-buffer` re-reads the buffers it retires after each Lisp call.
//!
//! The windows' replacement comes from `other_buffer_safely`, whose
//! `get-scratch-buffer-create` step is Lisp.  That Lisp can make an indirect
//! buffer of the target and show it.  The kill retires that buffer too, so
//! its window must be repaired first.  GNU itself leaves such a buffer live
//! with a dead base, so this is a Neomacs invariant test, not an oracle row.

#[test]
fn kill_buffer_repairs_a_window_showing_an_indirect_buffer_made_during_the_kill() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = eval.eval_str(
        r#"(progn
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
  (list (kill-buffer kw-base)
        (buffer-live-p kw-base) (buffer-live-p kw-made)
        (buffer-live-p (window-buffer (selected-window)))
        (eq (window-buffer (selected-window)) kw-hidden)
        (buffer-live-p (current-buffer))))"#,
    );
    assert_eq!(
        crate::emacs_core::format_eval_result(&result),
        "OK (t nil nil t t t)"
    );
}

/// A window-repair signal leaves the target live and off every buffer list.
/// Selecting a window that still shows it must not put it back on the
/// frame's list.  GNU's `record_buffer` assumes the buffer is on
/// `Vbuffer_alist` (src/buffer.c:2212-2221) and crashes here, so this is a
/// Neomacs invariant test, not an oracle row.
#[test]
fn select_window_keeps_a_buffer_delisted_by_a_failed_kill_off_the_frame_list() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = eval.eval_str(
        r#"(progn
  (setq sd-old (get-buffer-create "*scratch*"))
  (set-window-buffer (selected-window) sd-old)
  (let ((tail (buffer-list)))
    (while tail
      (let ((buffer (car tail)))
        (if (or (eq buffer sd-old) (eq (aref (buffer-name buffer) 0) ?\s))
            nil
          (kill-buffer buffer)))
      (setq tail (cdr tail))))
  (setq sd-w2 (let* ((old (selected-window))
                     (size (/ (window-pixel-height old) 2)))
                (set-window-new-pixel old (- (window-pixel-height old) size))
                (split-window-internal old size nil nil)))
  (set-window-buffer sd-w2 (get-buffer-create " sd-other"))
  (fset 'get-scratch-buffer-create (lambda () nil))
  (fset 'replace-buffer-in-windows (lambda (&rest _) nil))
  (setq initial-major-mode (lambda () (signal 'error '("mode-boom"))))
  (set-buffer (get-buffer-create " sd-temp"))
  (setq sd-err (condition-case e (kill-buffer sd-old) (error e)))
  (select-window sd-w2)
  (select-window (next-window sd-w2))
  (list sd-err (buffer-live-p sd-old) (eq (window-buffer) sd-old)
        (memq sd-old (buffer-list))
        (memq sd-old (frame-parameter nil 'buffer-list))
        (memq sd-old (buffer-list (selected-frame)))))"#,
    );
    assert_eq!(
        crate::emacs_core::format_eval_result(&result),
        "OK ((error \"mode-boom\") t t nil nil nil)"
    );
}
