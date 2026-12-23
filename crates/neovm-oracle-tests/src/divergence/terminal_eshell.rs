//! Divergence tests: comint, shell-mode, term, eshell stubs.

use crate::common::assert_oracle_parity;

#[test]
fn divergence_comint_functions() {
    let expect = expect_test::expect![[r#""OK (t nil nil nil nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'comint-run)
  (fboundp 'comint-send-input)
  (fboundp 'comint-send-string)
  (fboundp 'comint-interrupt-subjob)
  (featurep 'comint))"#,
        expect,
    );
}

#[test]
fn divergence_shell_mode() {
    let expect = expect_test::expect![[r#""OK (t t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'shell)
  (fboundp 'shell-command)
  (featurep 'shell))"#,
        expect,
    );
}

#[test]
fn divergence_term_mode() {
    let expect = expect_test::expect![[r#""OK (t t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'term)
  (fboundp 'ansi-term)
  (featurep 'term))"#,
        expect,
    );
}

#[test]
fn divergence_eshell_functions() {
    let expect = expect_test::expect![[r#""OK (t nil nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'eshell)
  (featurep 'eshell)
  (featurep 'esh-mode))"#,
        expect,
    );
}

#[test]
fn divergence_ansi_color() {
    let expect = expect_test::expect![[r#""OK (nil nil nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'ansi-color-apply)
  (fboundp 'ansi-color-filter-apply)
  (featurep 'ansi-color))"#,
        expect,
    );
}

#[test]
fn divergence_exec_path_from_shell() {
    let expect = expect_test::expect![[r#""OK (nil nil nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'exec-path-from-shell-getenv)
  (fboundp 'exec-path-from-shell-copy-env)
  (featurep 'exec-path-from-shell))"#,
        expect,
    );
}

#[test]
fn divergence_tramp_connection() {
    let expect = expect_test::expect![[r#""OK (nil nil nil nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'tramp-connect-with-su)
  (fboundp 'tramp-connect-with-sudo)
  (fboundp 'tramp-connect-with-ssh)
  (featurep 'tramp))"#,
        expect,
    );
}

#[test]
fn divergence_subr_misc() {
    let expect = expect_test::expect![[r#""OK (t t t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'posn-at-point)
  (fboundp 'posn-at-x-y)
  (fboundp 'window-absolute-pixel-edges)
  (fboundp 'frame-edge-positions))"#,
        expect,
    );
}

#[test]
fn divergence_display_pixel_width() {
    let expect = expect_test::expect![[r#""OK (t t t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'display-pixel-width)
  (fboundp 'display-pixel-height)
  (fboundp 'display-mm-width)
  (fboundp 'display-mm-height))"#,
        expect,
    );
}

#[test]
fn divergence_frame_pixel_size() {
    let expect = expect_test::expect![[r#""OK (t t t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'frame-pixel-width)
  (fboundp 'frame-pixel-height)
  (fboundp 'frame-char-width)
  (fboundp 'frame-char-height))"#,
        expect,
    );
}
