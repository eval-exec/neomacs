//! Overlay modification-hooks receive FETCH_START/FETCH_END.
//!
//! GNU `signal_before_change` calls `report_overlay_modification` with the
//! marker positions after `before-change-functions` (insdel.c:2357-2361).
//! A before-hook that inserts two characters at the start moves a deletion
//! of positions 2..5 to 4..7. Attested on the pinned oracle.
use crate::common;
use common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn overlay_modification_hooks_see_positions_after_before_change() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        r#"(with-temp-buffer
             (insert "abcdefghij")
             (let ((ov (make-overlay 2 5))
                   (log nil))
               (overlay-put ov 'modification-hooks
                            (list (lambda (o after beg end &rest len)
                                    (setq log (cons (list after beg end (point)) log)))))
               (add-hook 'before-change-functions
                         (lambda (b e) (goto-char 1) (insert "XY")) nil t)
               (delete-region 2 5)
               (reverse log)))"#,
        expect_test::expect![[r#""OK ((nil 4 7 3) (t 4 4 3))""#]],
    );
}
