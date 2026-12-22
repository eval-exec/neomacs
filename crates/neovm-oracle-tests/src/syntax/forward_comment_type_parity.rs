//! GNU Emacs 31.1 parity for `forward-comment` argument types.
//!
//! Source contract (`src/syntax.c:2455`, `src/lisp.h:390-393`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! `CHECK_FIXNUM` signals `(wrong-type-argument fixnump COUNT)`.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_forward_comment_rejects_non_fixnum_with_fixnump() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(list
  (condition-case e (forward-comment t) (error e))
  (condition-case e (forward-comment 1.5) (error e))
  (condition-case e (forward-comment "1") (error e))
  (condition-case e (forward-comment (ash 1 100)) (error (car e))))"#;

    let expect = expect_test::expect![[
        r#""OK ((wrong-type-argument fixnump t) (wrong-type-argument fixnump 1.5) (wrong-type-argument fixnump \"1\") wrong-type-argument)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
