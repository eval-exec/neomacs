//! Oracle parity tests for `ns-appearance` and `ns-transparent-titlebar`
//! frame-parameter storage and round-trip semantics.

use crate::common::{assert_oracle_parity_expect, return_if_neovm_enable_oracle_proptest_not_set};

#[test]
fn oracle_prop_frame_ns_appearance_and_transparent_titlebar_parameters() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(let* ((f (selected-frame))
       (orig-app (frame-parameter f 'ns-appearance))
       (orig-trans (frame-parameter f 'ns-transparent-titlebar))
       (uninterned-dark (make-symbol "dark")))
  (unwind-protect
      (progn
        (modify-frame-parameters f '((ns-appearance . dark)
                                     (ns-transparent-titlebar . t)))
        (let ((r1 (list (frame-parameter f 'ns-appearance)
                        (frame-parameter f 'ns-transparent-titlebar))))
          (set-frame-parameter f 'ns-appearance 'light)
          (set-frame-parameter f 'ns-transparent-titlebar nil)
          (let ((r2 (list (frame-parameter f 'ns-appearance)
                          (frame-parameter f 'ns-transparent-titlebar))))
            (set-frame-parameter f 'ns-appearance uninterned-dark)
            (let ((r3 (list (eq (frame-parameter f 'ns-appearance) uninterned-dark)
                            (eq (frame-parameter f 'ns-appearance) 'dark))))
              (modify-frame-parameters f '((ns-appearance . nil)
                                           (ns-transparent-titlebar . nil)))
              (let ((r4 (list (frame-parameter f 'ns-appearance)
                              (frame-parameter f 'ns-transparent-titlebar))))
                (list r1 r2 r3 r4))))))
    (modify-frame-parameters f `((ns-appearance . ,orig-app)
                                 (ns-transparent-titlebar . ,orig-trans)))))"#;
    let expect = expect_test::expect![[r#""OK ((dark t) (light nil) (t nil) (nil nil))""#]];
    assert_oracle_parity_expect(form, expect);
}
