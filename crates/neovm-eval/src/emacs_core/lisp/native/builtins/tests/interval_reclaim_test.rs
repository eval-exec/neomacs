//! Text-property interval nodes leave the `garbage-collect` intervals row
//! when the buffer text that held them is deleted, not only when the buffer
//! dies (eval-exec/neomacs#956).
use crate::emacs_core::{Context, format_eval_result};

#[test]
fn erase_and_reinsert_keeps_the_interval_count_flat() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let got = format_eval_result(&ev.eval_str(
        "(let ((iv (lambda () (nth 2 (assq 'intervals (garbage-collect)))))
               (i 0)
               base)
           (set-buffer (get-buffer-create \" *intervals*\"))
           (insert (propertize \"abc\" 'face 'bold))
           (setq base (funcall iv))
           (while (< i 10000)
             (erase-buffer)
             (insert (propertize \"abc\" 'face 'bold))
             (setq i (1+ i)))
           (- (funcall iv) base))",
    ));
    let delta: i64 = got
        .strip_prefix("OK ")
        .and_then(|delta| delta.parse().ok())
        .unwrap_or_else(|| panic!("unexpected result {got}"));
    assert!(delta <= 1, "intervals row grew by {delta}");
}
