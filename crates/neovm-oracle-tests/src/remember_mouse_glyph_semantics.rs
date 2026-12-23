//! Oracle parity tests for GNU `remember-mouse-glyph` argument semantics.
//!
//! GNU implements this in `src/xdisp.c`: it decodes a live window-system frame
//! and checks X/Y are fixnums before returning glyph extents.

use crate::common::assert_oracle_parity;

#[test]
fn oracle_remember_mouse_glyph_validates_frame_and_coordinates() {
    let form = r#"
(list
 (condition-case err
     (remember-mouse-glyph "not-a-frame" nil nil)
   (error (cons (car err) (cdr err))))
 (condition-case err
     (remember-mouse-glyph (selected-frame) nil nil)
   (error (cons (car err) (cdr err))))
 (condition-case err
     (remember-mouse-glyph (selected-frame) 0 nil)
   (error (cons (car err) (cdr err)))))
"#;

    let expect = expect_test::expect![[
        r#""OK ((wrong-type-argument frame-live-p \"not-a-frame\") (error \"Window system frame should be used\") (error \"Window system frame should be used\"))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
