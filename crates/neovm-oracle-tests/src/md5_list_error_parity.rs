//! GNU Emacs 31.1 parity for `md5` and `secure-hash` invalid-object error data.
//!
//! Source contract (`src/fns.c:6272-6274`, `src/eval.c:2105-2110`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! an invalid OBJECT is passed to `signal_error`. When that object is a proper
//! list, `signal_error` splices it as the error-data tail instead of wrapping
//! it; improper lists and atoms remain single elements.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_md5_list_object_splices_error_data() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(list
  (condition-case e (md5 '(a b)) (error e))
  (condition-case e (secure-hash 'sha256 '(a b)) (error e))
  (condition-case e (md5 '(a . b)) (error e))
  (condition-case e (md5 nil) (error e)))"#;

    let expect = expect_test::expect![[
        r#""OK ((error \"Invalid object argument\" a b) (error \"Invalid object argument\" a b) (error \"Invalid object argument\" (a . b)) (error \"Invalid object argument\" \"nil\"))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
