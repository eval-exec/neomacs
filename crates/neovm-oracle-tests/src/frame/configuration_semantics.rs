//! Oracle parity tests for GNU `subr.el` `frame-configuration-p`.

use crate::common::assert_oracle_parity;

#[test]
fn oracle_prop_frame_configuration_p_shape_contract() {
    // GNU subr.el intentionally treats any cons whose car is
    // `frame-configuration` as a frame configuration, including dotted pairs.
    let form = r#"(mapcar #'frame-configuration-p
        (list nil
              t
              'frame-configuration
              '(frame-configuration)
              '(frame-configuration . payload)
              '(x frame-configuration)
              [frame-configuration]))"#;
    let expect = expect_test::expect![[r#""OK (nil nil nil t t nil nil)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
