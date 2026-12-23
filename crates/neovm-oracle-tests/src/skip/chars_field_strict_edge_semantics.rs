//! Oracle parity for skip-chars + field operations.
//! GNU src/editfns.c, src/cmds.c, src/textprop.c.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;
use crate::common::{assert_ok_eq, eval_oracle_and_neovm};

#[test]
fn oracle_skip_chars_forward_moves() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK 4""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(
        r#"(progn (switch-to-buffer (get-buffer-create "*sc*")) (erase-buffer) (insert "abc123xyz") (goto-char 1) (skip-chars-forward "a-z") (point))"#,
        expect,
    );
    assert_ok_eq("4", &o, &n);
}

#[test]
fn oracle_skip_chars_backward_moves() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK 7""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(
        r#"(progn (switch-to-buffer (get-buffer-create "*scb*")) (erase-buffer) (insert "abc123xyz") (goto-char 10) (skip-chars-backward "a-z") (point))"#,
        expect,
    );
    assert_ok_eq("7", &o, &n);
}

#[test]
fn oracle_skip_chars_forward_returns_distance() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK 3""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(
        r#"(progn (switch-to-buffer (get-buffer-create "*scd*")) (erase-buffer) (insert "123abc") (goto-char 1) (skip-chars-forward "0-9"))"#,
        expect,
    );
    assert_ok_eq("3", &o, &n);
}

#[test]
fn oracle_field_beginning_moves_to_start() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK 7""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(
        r#"(progn (switch-to-buffer (get-buffer-create "*fb*")) (erase-buffer) (insert "hello world") (goto-char 7) (field-beginning) (point))"#,
        expect,
    );
    assert_ok_eq("7", &o, &n);
}

#[test]
fn oracle_field_end_moves_to_end() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK 7""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(
        r#"(progn (switch-to-buffer (get-buffer-create "*fe*")) (erase-buffer) (insert "hello world") (goto-char 7) (field-end) (point))"#,
        expect,
    );
    assert_ok_eq("7", &o, &n);
}

#[test]
fn oracle_field_string_returns_content() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(
        r#"(progn (switch-to-buffer (get-buffer-create "*fs*")) (erase-buffer) (insert "hello world") (goto-char 7) (stringp (field-string)))"#,
        expect,
    );
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_delete_field_removes() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK \"\"""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(
        r#"(progn (switch-to-buffer (get-buffer-create "*df*")) (erase-buffer) (insert "hello world") (goto-char 7) (delete-field) (buffer-string))"#,
        expect,
    );
    assert_ok_eq("\"\"", &o, &n);
}

#[test]
fn oracle_constrain_to_field_returns_value() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(
        r#"(progn (switch-to-buffer (get-buffer-create "*ctf*")) (erase-buffer) (insert "hello world") (integerp (constrain-to-field 5 12)))"#,
        expect,
    );
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_fold_motion_invisible_runs_and_skip_chars_ascii_multibyte() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"
(list
  ;; 1. vertical-motion forward/backward across alternating face intervals
  ;; inside a single invisible run AND across adjacent distinct invisible runs.
  (with-temp-buffer
    (setq-local truncate-lines t)
    (setq-local buffer-invisibility-spec '(inv-a inv-b))
    (insert "* Head 1\n")
    (let ((b1 (1- (point))))
      (dotimes (i 6)
        (let ((s (point)))
          (insert (format "line-%d\n" i))
          (put-text-property s (point) 'face (if (zerop (% i 2)) 'bold 'italic))))
      (put-text-property b1 (- (point) 15) 'invisible 'inv-a)
      (put-text-property (- (point) 15) (1- (point)) 'invisible 'inv-b))
    (insert "* Head 2\n")
    (let ((h2 (save-excursion (forward-line -1) (point))))
      (goto-char (point-min))
      (let* ((m1 (vertical-motion 1))
             (p1 (point))
             (m2 (vertical-motion -1))
             (p2 (point))
             (m3 (progn (goto-char 5) (vertical-motion 1)))
             (p3 (point))
             (m4 (progn (goto-char h2) (vertical-motion -1)))
             (p4 (point)))
        (list (= p1 h2) m1 (= p2 1) m2 (= p3 h2) m3 (= p4 1) m4))))
  ;; 2. invisible-p validates out-of-range POS even when buffer-invisibility-spec is nil.
  (with-temp-buffer
    (insert "abc")
    (let ((buffer-invisibility-spec nil))
      (list
        (condition-case e (invisible-p 999) (error (car e)))
        (condition-case e (invisible-p 0) (error (car e)))
        (invisible-p 1)
        (invisible-p 'foo))))
  ;; 3. skip-chars-forward/backward fast paths (UntilAsciiByte, AsciiTable, General)
  ;; over multibyte UTF-8 text and edge patterns.
  (with-temp-buffer
    (insert "αβγ-hello 世界\nxyz")
    (goto-char (point-min))
    (let* ((d1 (skip-chars-forward "^\n"))
           (p1 (point))
           (d2 (skip-chars-backward "^\n"))
           (p2 (point))
           (d3 (progn (goto-char (point-min)) (skip-chars-forward "^a-z")))
           (p3 (point))
           (d4 (skip-chars-forward "a-z"))
           (p4 (point))
           (d5 (progn (goto-char (point-min)) (skip-chars-forward "[:alpha:]")))
           (p5 (point))
           (d6 (progn (goto-char 13) (skip-chars-backward "^a-z")))
           (p6 (point))
           (d7 (skip-chars-backward "a-z"))
           (p7 (point))
           (d8 (progn (goto-char (point-min)) (skip-chars-forward "^\n" 6)))
           (p8 (point))
           (err (condition-case e (skip-chars-forward "[:bogus:]") (error (car e)))))
      (list d1 p1 d2 p2 d3 p3 d4 p4 d5 p5 d6 p6 d7 p7 d8 p8 err)))
  ;; 4. Invisible newline immediately preceding a visible line merges visual rows
  ;; on backward vertical-motion (GNU back_to_previous_visible_line_start).
  (with-temp-buffer
    (setq-local truncate-lines t)
    (insert "* Head 1\nline-0\nline-1\n* Head 2\n* Head 3\n")
    (put-text-property 9 24 'invisible t)
    (goto-char (point-max))
    (forward-line -1)
    (let ((m (vertical-motion -1)))
      (list m (point)))))
"#;
    let expect = expect_test::expect![[
        r#""OK ((t 1 t -1 t 1 t -1) (args-out-of-range args-out-of-range nil nil) (12 13 -12 1 4 5 5 10 3 4 -3 10 -5 5 5 6 error) (-1 1))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
