//! Oracle parity tests for `when`.

use proptest::prelude::*;

use crate::common::{ORACLE_PROP_CASES, assert_ok_eq, eval_oracle_and_neovm};

#[test]
fn oracle_prop_when_basics() {
    let expect = expect_test::expect![[r#""OK 7""#]];
    let (oracle_t, neovm_t) = crate::common::eval_oracle_and_neovm_expect("(when t 7)", expect);
    assert_ok_eq("7", &oracle_t, &neovm_t);

    let expect = expect_test::expect![[r#""OK nil""#]];
    let (oracle_nil, neovm_nil) =
        crate::common::eval_oracle_and_neovm_expect("(when nil 7)", expect);
    assert_ok_eq("nil", &oracle_nil, &neovm_nil);
}

proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(ORACLE_PROP_CASES))]

    #[test]
    fn oracle_prop_when_branching(
        cond in any::<bool>(),
        a in -100_000i64..100_000i64,
    ) {
        let cond_form = if cond { "t" } else { "nil" };
        let form = format!("(when {} {})", cond_form, a);
        let expected = if cond { a.to_string() } else { "nil".to_string() };
        let (oracle, neovm) = eval_oracle_and_neovm(&form);
        assert_ok_eq(expected.as_str(), &oracle, &neovm);
    }
}
