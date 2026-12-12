//! `*Messages*` keeps at most an integer `message-log-max` lines.
//!
//! GNU Emacs 31.1, xdisp.c:12454-12459 (`message_dolog`): when
//! `message-log-max` is a non-negative fixnum, the log is trimmed to that
//! many newline-terminated lines after each completed message; `t` and other
//! non-fixnum values never trim, and 0 empties the log.
use crate::common;

#[test]
fn integer_message_log_max_trims_the_messages_log() {
    common::assert_oracle_parity_expect(
        r#"(progn
  (with-current-buffer (get-buffer-create "*Messages*")
    (let ((inhibit-read-only t)) (erase-buffer)))
  (let ((message-log-max 3)) (dotimes (i 6) (message "m%d" i)))
  (let ((trimmed (with-current-buffer "*Messages*" (buffer-string)))
        (untrimmed nil)
        (zero nil))
    (with-current-buffer "*Messages*"
      (let ((inhibit-read-only t)) (erase-buffer)))
    (let ((message-log-max t)) (dotimes (i 6) (message "t%d" i)))
    (setq untrimmed (with-current-buffer "*Messages*" (buffer-string)))
    (with-current-buffer "*Messages*"
      (let ((inhibit-read-only t)) (erase-buffer)))
    (let ((message-log-max 0)) (message "z"))
    (setq zero (with-current-buffer "*Messages*" (buffer-string)))
    (list trimmed untrimmed zero)))"#,
        expect_test::expect![[
            r#""OK (\"m3\\nm4\\nm5\\n\" \"t0\\nt1\\nt2\\nt3\\nt4\\nt5\\n\" \"\")""#
        ]],
    );
}
