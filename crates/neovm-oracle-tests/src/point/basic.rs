//! Oracle parity tests for `point`.

use proptest::prelude::*;

use crate::common::{ORACLE_PROP_CASES, assert_err_kind, assert_ok_eq, eval_oracle_and_neovm};

#[test]
fn oracle_prop_point_basics() {
    let expect = expect_test::expect![[r#""OK 1""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect("(point)", expect);
    assert_ok_eq("1", &oracle, &neovm);
}

#[test]
fn oracle_prop_point_wrong_arity_error() {
    let expect = expect_test::expect![[r#""ERR (wrong-number-of-arguments point 1)""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect("(point nil)", expect);
    assert_err_kind(&oracle, &neovm, "wrong-number-of-arguments");
}

proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(ORACLE_PROP_CASES))]

    #[test]
    fn oracle_prop_point_after_goto_char(
        pos in 1usize..27usize,
    ) {
        let form = format!(
            "(progn (erase-buffer) (insert \"abcdefghijklmnopqrstuvwxyz\") (goto-char {}) (point))",
            pos
        );
        let expected = pos.to_string();
        let (oracle, neovm) = eval_oracle_and_neovm(&form);
        assert_ok_eq(expected.as_str(), &oracle, &neovm);
    }
}
