//! Oracle parity tests for `setq`.

use proptest::prelude::*;

use crate::common::{ORACLE_PROP_CASES, assert_err_kind, assert_ok_eq, eval_oracle_and_neovm};

#[test]
fn oracle_prop_setq_basic() {
    let expect = expect_test::expect![[r#""OK 2""#]];
    let (oracle, neovm) =
        crate::common::eval_oracle_and_neovm_expect("(let ((x 1)) (setq x 2) x)", expect);
    assert_ok_eq("2", &oracle, &neovm);
}

#[test]
fn oracle_prop_setq_odd_arity_error() {
    let expect = expect_test::expect![[r#""ERR (wrong-number-of-arguments setq 1)""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect("(setq x)", expect);
    assert_err_kind(&oracle, &neovm, "wrong-number-of-arguments");
}

proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(ORACLE_PROP_CASES))]

    #[test]
    fn oracle_prop_setq_updates_value(
        a in -100_000i64..100_000i64,
        b in -100_000i64..100_000i64,
    ) {
        let form = format!("(let ((x {})) (setq x {}) x)", a, b);
        let expected = b.to_string();
        let (oracle, neovm) = eval_oracle_and_neovm(&form);
        assert_ok_eq(expected.as_str(), &oracle, &neovm);
    }
}
