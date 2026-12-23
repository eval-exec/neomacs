//! Divergence tests: gcl, calendar, calc, org stubs, and mode-line.

use crate::common::assert_oracle_parity;

#[test]
fn divergence_cal_functions() {
    let expect = expect_test::expect![[r#""OK (t t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'calendar)
  (fboundp 'holiday-list)
  (featurep 'calendar))"#,
        expect,
    );
}

#[test]
fn divergence_calc_functions() {
    let expect = expect_test::expect![[r#""OK (t nil t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'calc)
  (featurep 'calc)
  (fboundp 'calc-eval))"#,
        expect,
    );
}

#[test]
fn divergence_org_functions() {
    let expect = expect_test::expect![[r#""OK (t t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'org-mode)
  (fboundp 'org-agenda)
  (featurep 'org))"#,
        expect,
    );
}

#[test]
fn divergence_mode_line_vars() {
    let expect = expect_test::expect![[r#""OK (t nil t t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (stringp mode-name)
  (stringp mode-line-format)
  (consp mode-line-format)
  (boundp 'mode-line-process)
  (boundp 'minor-mode-alist))"#,
        expect,
    );
}

#[test]
fn divergence_mode_line_modification() {
    let expect = expect_test::expect![[r#""OK (\"TestMode\" \"*scratch*\" nil nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(progn
  (setq mode-name "TestMode")
  (list mode-name
        (buffer-name)
        (buffer-file-name)
        (buffer-modified-p)))"#,
        expect,
    );
}

#[test]
fn divergence_header_line() {
    let expect = expect_test::expect![[r#""OK (t t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (boundp 'header-line-format)
  (boundp 'mode-line-in-non-selected-windows)
  (booleanp mode-line-in-non-selected-windows))"#,
        expect,
    );
}

#[test]
fn divergence_echo_area() {
    let expect = expect_test::expect![[r#""OK (t t t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'message)
  (fboundp 'format-message)
  (fboundp 'minibuffer-message)
  (stringp (message "test %d" 42)))"#,
        expect,
    );
}

#[test]
fn divergence_cursor_type() {
    let expect = expect_test::expect![[r#""OK (t t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (boundp 'cursor-type)
  (boundp 'blink-cursor-mode)
  (fboundp 'blink-cursor-mode))"#,
        expect,
    );
}

#[test]
fn divergence_buffer_display_vars() {
    let expect = expect_test::expect![[r#""OK (t t t t t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (boundp 'truncate-lines)
  (booleanp truncate-lines)
  (boundp 'word-wrap)
  (booleanp word-wrap)
  (boundp 'tab-width)
  (integerp tab-width))"#,
        expect,
    );
}

#[test]
fn divergence_buffer_display_tables() {
    let expect = expect_test::expect![[r#""ERR (void-function standard-display-table)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'standard-display-table)
  (boundp 'buffer-display-table)
  (char-table-p (standard-display-table))
  (or (null buffer-display-table)
      (char-table-p buffer-display-table)))"#,
        expect,
    );
}
