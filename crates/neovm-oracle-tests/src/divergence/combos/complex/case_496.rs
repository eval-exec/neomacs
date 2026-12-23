/// Batch 496: completing-read-multiple, read-regexp, read-char-by-name deep.
use crate::common::assert_oracle_parity;

#[test]
fn div_cx496_completing_read_multiple() {
    crate::common::assert_oracle_parity(
        r##"(condition-case e
    (completing-read-multiple "colors: " '("red" "green" "blue"))
  (error (car e)))
"##,
    );
}

#[test]
fn div_cx496_read_regexp_default() {
    crate::common::assert_oracle_parity(
        r##"(condition-case e
    (read-regexp "regexp: " "default-regexp")
  (error (car e)))
"##,
    );
}

#[test]
fn div_cx496_read_shell_command() {
    crate::common::assert_oracle_parity(
        r##"(condition-case e
    (read-shell-command "command: ")
  (error (car e)))
"##,
    );
}

#[test]
fn div_cx496_read_expression() {
    crate::common::assert_oracle_parity(
        r##"(condition-case e
    (read--expression "expr: ")
  (error (car e)))
"##,
    );
}

#[test]
fn div_cx496_read_buffer_switch() {
    let expect = expect_test::expect![[r#""OK t""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(fboundp 'read-buffer-to-switch)
"##,
        expect,
    );
}

#[test]
fn div_cx496_read_number_custom() {
    crate::common::assert_oracle_parity(
        r##"(condition-case e
    (read-number "number: " 42)
  (error (car e)))
"##,
    );
}

#[test]
fn div_cx496_read_float() {
    let expect = expect_test::expect![[r#""OK void-function""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case e
    (read-float "float: " 3.14)
  (error (car e)))
"##,
        expect,
    );
}

#[test]
fn div_cx496_read_color() {
    let expect = expect_test::expect![[r#""OK wrong-number-of-arguments""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case e
    (read-color "color: " "red")
  (error (car e)))
"##,
        expect,
    );
}

#[test]
fn div_cx496_read_file_name_default() {
    crate::common::assert_oracle_parity(
        r##"(condition-case e
    (read-file-name "file: " "/tmp" nil t "default")
  (error (car e)))
"##,
    );
}

#[test]
fn div_cx496_read_directory_name() {
    crate::common::assert_oracle_parity(
        r##"(condition-case e
    (read-directory-name "dir: " "/tmp" nil t)
  (error (car e)))
"##,
    );
}

#[test]
fn div_cx496_read_yes_no() {
    crate::common::assert_oracle_parity(
        r##"(condition-case e
    (y-or-n-p "test? ")
  (error (car e)))
"##,
    );
}

#[test]
fn div_cx496_read_char_choice() {
    crate::common::assert_oracle_parity(
        r##"(condition-case e
    (read-char-choice "char: " '(?a ?b ?c))
  (error (car e)))
"##,
    );
}

#[test]
fn div_cx496_read_char_by_name() {
    crate::common::assert_oracle_parity(
        r##"(condition-case e
    (read-char-by-name "char name: ")
  (error (car e)))
"##,
    );
}

#[test]
fn div_cx496_read_minibuffer_internal() {
    crate::common::assert_oracle_parity(
        r##"(condition-case e
    (read-from-minibuffer "enter: ")
  (error (car e)))
"##,
    );
}

#[test]
fn div_cx496_read_expression_deep() {
    crate::common::assert_oracle_parity(
        r##"(condition-case e
    (read-from-minibuffer "minibuf: " "default" nil nil nil nil)
  (error (car e)))
"##,
    );
}
