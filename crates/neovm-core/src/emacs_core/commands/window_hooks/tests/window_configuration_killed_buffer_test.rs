//! `set-window-configuration` gives a restored window whose saved buffer was
//! killed a live buffer from `other_buffer_safely`.  When that call signals,
//! the saved tree is installed already.  GNU signals out of the middle of its
//! restore loop and leaves such a window with no buffer
//! (src/window.c:7971); Neomacs shows a live buffer there first, so this is a
//! Neomacs invariant test, not an oracle row.

#[test]
fn set_window_configuration_leaves_no_window_on_a_dead_buffer_when_the_substitute_signals() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    neovm_display::test_support::window_deletion::define_test_delete_window(&mut eval);
    let result = eval.eval_str(
        r#"(progn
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
  (setq wk-w2 (let* ((old (selected-window))
                     (size (/ (window-pixel-height old) 2)))
                (set-window-new-pixel old (- (window-pixel-height old) size))
                (split-window-internal old size nil nil)))
  (set-window-buffer wk-w2 wk-gone)
  (setq wk-cfg (current-window-configuration))
  (test-delete-window wk-w2)
  (kill-buffer wk-gone)
  (fset 'get-scratch-buffer-create (lambda () nil))
  (setq initial-major-mode (lambda () (signal 'error '("mode-boom"))))
  (list (condition-case e (set-window-configuration wk-cfg) (error e))
        (length (window-list))
        (mapcar (lambda (w) (buffer-live-p (window-buffer w))) (window-list))
        (buffer-name (window-buffer wk-w2))))"#,
    );
    assert_eq!(
        crate::emacs_core::format_eval_result(&result),
        r#"OK ((error "mode-boom") 2 (t t) "*scratch*")"#
    );
}
