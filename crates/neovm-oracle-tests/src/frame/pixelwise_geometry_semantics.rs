//! Oracle parity for pixelwise frame geometry helpers used by child-frame UIs.
//! GNU src/frame.c: `set-frame-size-and-position-pixelwise`.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_set_frame_size_and_position_pixelwise_resizes_and_records_position_params() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (123 46 (0 . 0) 17 19)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(let ((f (selected-frame)))
  (set-frame-size-and-position-pixelwise f 123 45 17 19)
  (list (frame-pixel-width f)
        (frame-pixel-height f)
        (frame-position f)
        (frame-parameter f 'left)
        (frame-parameter f 'top)))"#,
        expect,
    );
}

#[test]
fn oracle_frame_position_left_requires_eq_minus_and_plus() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // GNU `src/frame.c:1655, 1669, 1673, 5320, 5328, 5343, 5351`: frame
    // position operators `-` and `+` are compared via `EQ`, never by name, so
    // uninterned `(make-symbol "-")` / `(make-symbol "+")` are not parsed into
    // numeric far-edge / absolute coordinates.
    let expect = expect_test::expect![[r#""OK ((nil (0 . 0)) (nil (0 . 0)) (nil (0 . 0)))""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(let ((f (selected-frame)))
  (list
    (progn (modify-frame-parameters f (list (cons 'left (make-symbol "-"))))
           (list (integerp (frame-parameter f 'left)) (frame-position f)))
    (progn (modify-frame-parameters f (list (cons 'left (list (make-symbol "+") 10))))
           (list (integerp (frame-parameter f 'left)) (frame-position f)))
    (progn (modify-frame-parameters f (list (cons 'left (list (make-symbol "-") 10))))
           (list (integerp (frame-parameter f 'left)) (frame-position f)))))"#,
        expect,
    );
}
