//! Batch behaviour of the font panel (`src/nsfns.m:1688`).

use super::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn selecting_a_font_needs_a_window_system_frame() {
    assert_oracle_parity_expect(
        r#"(list (func-arity 'x-select-font)
                 (condition-case e (x-select-font) (error e))
                 (condition-case e (x-select-font 5) (error e))
                 (condition-case e (menu-set-font) (error e)))"#,
        expect![[
            r#""OK ((0 . 2) (error \"Window system frame should be used\") (wrong-type-argument frame-live-p 5) (error \"Window system frame should be used\"))""#
        ]],
    );
}
