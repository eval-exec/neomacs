//! GNU Emacs 31.1 parity for `skip-syntax-forward` and `skip-syntax-backward` marker limits.
//!
//! Source contract (`src/syntax.c:2119-2122`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! a non-nil LIM is accepted by `CHECK_FIXNUM_COERCE_MARKER`, so a marker
//! is a valid limit. A non-integer, non-marker limit signals
//! `integer-or-marker-p`.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_skip_syntax_forward_accepts_marker_limit() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(list
  (with-temp-buffer
    (insert "abc def")
    (goto-char 1)
    (let ((m (copy-marker 4)))
      (list (skip-syntax-forward "w" m) (point))))
  (with-temp-buffer
    (insert "abc def")
    (goto-char (point-max))
    (let ((m (copy-marker 6)))
      (list (skip-syntax-backward "w" m) (point))))
  (with-temp-buffer
    (insert "abc")
    (goto-char 1)
    (list (skip-syntax-forward "w" (ash 1 100)) (point)))
  (with-temp-buffer
    (insert "abc")
    (goto-char 1)
    (condition-case e (skip-syntax-forward "w" (make-marker)) (error e)))
  (condition-case e (skip-syntax-forward "w" t) (error e))
  (condition-case e (skip-syntax-backward "w" t) (error e)))"#;

    let expect = expect_test::expect![[
        r#""OK ((3 4) (-2 6) (3 4) (error \"Marker does not point anywhere\") (wrong-type-argument integer-or-marker-p t) (wrong-type-argument integer-or-marker-p t))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
