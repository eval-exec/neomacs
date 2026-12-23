//! Oracle parity tests for `let*`.

use proptest::prelude::*;

use crate::common::{ORACLE_PROP_CASES, assert_ok_eq, eval_oracle_and_neovm};

#[test]
fn oracle_prop_let_star_sequential_binding() {
    let expect = expect_test::expect![[r#""OK 3""#]];
    let (oracle, neovm) =
        crate::common::eval_oracle_and_neovm_expect("(let* ((x 1) (y (+ x 2))) y)", expect);
    assert_ok_eq("3", &oracle, &neovm);
}

proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(ORACLE_PROP_CASES))]

    #[test]
    fn oracle_prop_let_star_depends_on_prior_binding(
        a in -50_000i64..50_000i64,
        b in -50_000i64..50_000i64,
    ) {
        let form = format!("(let* ((x {}) (y (+ x {}))) y)", a, b);
        let expected = (a + b).to_string();
        let (oracle, neovm) = eval_oracle_and_neovm(&form);
        assert_ok_eq(expected.as_str(), &oracle, &neovm);
    }
}
