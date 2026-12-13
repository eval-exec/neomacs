//! GNU parity for the change hooks around coding conversions that insert into a buffer.
use crate::common;
use common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn coding_string_into_buffer_runs_change_hooks() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        r#"(with-temp-buffer
             (let (log)
               (add-hook 'before-change-functions
                         (lambda (b e) (push (list 'before b e (buffer-size)) log)) nil t)
               (add-hook 'after-change-functions
                         (lambda (b e l) (push (list 'after b e l (buffer-size)) log)) nil t)
               (insert "<")
               (setq log nil)
               (decode-coding-string "h\303\251 " 'utf-8 nil (current-buffer))
               (let ((decode (reverse log)))
                 (setq log nil)
                 (encode-coding-string "ab" 'utf-8 nil (current-buffer))
                 (list decode (reverse log)))))"#,
        expect_test::expect![[
            r#""OK (((before 2 2 1) (after 2 5 0 4)) ((before 2 2 4) (after 2 4 0 6)))""#
        ]],
    );
}
