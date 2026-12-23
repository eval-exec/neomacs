//! Oracle parity tests for `throw`.

use proptest::prelude::*;

use crate::common::{ORACLE_PROP_CASES, assert_err_kind, assert_ok_eq, eval_oracle_and_neovm};

#[test]
fn oracle_prop_throw_to_matching_catch() {
    let expect = expect_test::expect![[r#""OK 99""#]];
    let (oracle, neovm) =
        crate::common::eval_oracle_and_neovm_expect("(catch 'tag (throw 'tag 99))", expect);
    assert_ok_eq("99", &oracle, &neovm);
}

#[test]
fn oracle_prop_throw_without_catch_errors() {
    let expect = expect_test::expect![[r#""ERR (no-catch tag 1)""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect("(throw 'tag 1)", expect);
    assert_err_kind(&oracle, &neovm, "no-catch");
}

proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(ORACLE_PROP_CASES))]

    #[test]
    fn oracle_prop_throw_returns_caught_value(
        a in -100_000i64..100_000i64,
    ) {
        let form = format!("(catch 'tag (throw 'tag {}))", a);
        let expected = a.to_string();
        let (oracle, neovm) = eval_oracle_and_neovm(&form);
        assert_ok_eq(expected.as_str(), &oracle, &neovm);
    }
}
