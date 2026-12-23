//! Per-defined-color *color-values* matrix (all tty defined colors).
//!
//! One focused #[test] per color in (defined-colors): query color-values.
//! tty color RGB tables may differ between Neomacs and GNU.

use crate::common::assert_oracle_parity;

#[test]
fn div_color_val_black() {
    let expect = expect_test::expect![[r#""ERR (void-variable black)""#]];
    crate::common::assert_oracle_parity_expect("(color-values black)", expect);
}

#[test]
fn div_color_val_blue() {
    let expect = expect_test::expect![[r#""ERR (void-variable blue)""#]];
    crate::common::assert_oracle_parity_expect("(color-values blue)", expect);
}

#[test]
fn div_color_val_cyan() {
    let expect = expect_test::expect![[r#""ERR (void-variable cyan)""#]];
    crate::common::assert_oracle_parity_expect("(color-values cyan)", expect);
}

#[test]
fn div_color_val_green() {
    let expect = expect_test::expect![[r#""ERR (void-variable green)""#]];
    crate::common::assert_oracle_parity_expect("(color-values green)", expect);
}

#[test]
fn div_color_val_magenta() {
    let expect = expect_test::expect![[r#""ERR (void-variable magenta)""#]];
    crate::common::assert_oracle_parity_expect("(color-values magenta)", expect);
}

#[test]
fn div_color_val_red() {
    let expect = expect_test::expect![[r#""ERR (void-variable red)""#]];
    crate::common::assert_oracle_parity_expect("(color-values red)", expect);
}

#[test]
fn div_color_val_white() {
    let expect = expect_test::expect![[r#""ERR (void-variable white)""#]];
    crate::common::assert_oracle_parity_expect("(color-values white)", expect);
}

#[test]
fn div_color_val_yellow() {
    let expect = expect_test::expect![[r#""ERR (void-variable yellow)""#]];
    crate::common::assert_oracle_parity_expect("(color-values yellow)", expect);
}
