//! Oracle parity tests for font primitives on a frame without font drivers.
//!
//! GNU registers font drivers only on window-system frames.  `list-fonts`,
//! `find-font` and `font-family-list` walk `f->font_driver_list` and find
//! nothing on the batch initial frame.  `font-info` decodes its frame with
//! `decode_window_system_frame`, and `x-list-fonts` first requires an open
//! display (`check_window_system (NULL)`), all in `src/font.c`,
//! `src/frame.c` and `src/xfaces.c`.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_font_primitives_on_a_frame_without_font_drivers() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(list
 (font-family-list)
 (list-fonts (font-spec :family "Monospace"))
 (find-font (font-spec :family "Monospace"))
 (condition-case err (font-info "Monospace") (error err))
 (condition-case err (find-font 1 42) (error err))
 (condition-case err (x-list-fonts "*") (error err)))
"#;

    let expect = expect_test::expect![[
        r#""OK (nil nil nil (error \"Window system frame should be used\") (wrong-type-argument frame-live-p 42) (error \"Window system is not in use or not initialized\"))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
