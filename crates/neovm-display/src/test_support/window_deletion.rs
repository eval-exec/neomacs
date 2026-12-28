//! Window deletion for tests that run without `window.el`.
//!
//! `delete-window-internal` only deletes a window when the sizes staged for the
//! others fill the frame. `delete-window` in `lisp/window.el` stages them, and
//! this does the same for a context that has not loaded it.

use neovm_edit::emacs_core::display_metrics::WindowId;
use neovm_eval::emacs_core::eval::Context;
use neovm_value::error::EvalResult;
use neovm_value::value::Value;

/// Defines `test-delete-window`: give a window's space to its previous
/// sibling, or to its next one, and delete it.
const DEFINE_TEST_DELETE_WINDOW: &str = "(progn
  (fset 'test-stage-current-sizes
        (lambda (window horizontal)
          (set-window-new-pixel window (if horizontal (window-pixel-width window)
                                         (window-pixel-height window)))
          (let ((child (or (window-top-child window) (window-left-child window))))
            (while child
              (test-stage-current-sizes child horizontal)
              (setq child (window-next-sibling child))))))
  (fset 'test-delete-window
        (lambda (window)
          (let ((horizontal (if (window-left-child (window-parent window)) t))
                (sibling (or (window-prev-sibling window)
                             (window-next-sibling window))))
            (test-stage-current-sizes (frame-root-window window) horizontal)
            (set-window-new-pixel sibling (+ (window-new-pixel sibling)
                                             (window-new-pixel window)))
            (delete-window-internal window)))))";

/// Make `test-delete-window` available to forms EVAL runs later.
pub fn define_test_delete_window(eval: &mut Context) {
    eval.eval_str(DEFINE_TEST_DELETE_WINDOW)
        .expect("define test-delete-window");
}

/// FORM with `test-delete-window` defined around it.
pub fn with_test_delete_window(form: &str) -> String {
    format!("(progn {DEFINE_TEST_DELETE_WINDOW} {form})")
}

/// Delete WINDOW, giving its space to a sibling.
pub fn delete_window_with_staged_sizes(eval: &mut Context, window: WindowId) -> EvalResult {
    define_test_delete_window(eval);
    eval.apply(
        Value::symbol("test-delete-window"),
        vec![Value::make_window(window.0)],
    )
}
