//! GNU Emacs 31.1 parity for `scan-sexps`, `scan-lists`, and `parse-partial-sexp` argument types.
//!
//! Source contract (`src/syntax.c:3065-3086`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! `CHECK_FIXNUM` signals `(wrong-type-argument fixnump VALUE)`.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_scan_sexps_rejects_non_fixnums_with_fixnump() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(with-temp-buffer
  (insert "(a)")
  (list
    (condition-case e (scan-sexps t 1) (error e))
    (condition-case e (scan-sexps 1 t) (error e))
    (condition-case e (scan-sexps 1.0 1) (error e))
    (condition-case e (scan-lists t 1 0) (error e))
    (condition-case e (scan-lists 1 t 0) (error e))
    (condition-case e (scan-lists 1 1 t) (error e))
    (condition-case e (parse-partial-sexp 1 3 t) (error e))))"#;

    let expect = expect_test::expect![[
        r#""OK ((wrong-type-argument fixnump t) (wrong-type-argument fixnump t) (wrong-type-argument fixnump 1.0) (wrong-type-argument fixnump t) (wrong-type-argument fixnump t) (wrong-type-argument fixnump t) (wrong-type-argument fixnump t))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
