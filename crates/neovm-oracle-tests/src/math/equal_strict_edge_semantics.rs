//! Oracle parity for % modulo + = equality edges.
//! GNU src/data.c, src/fns.c.

use crate::common::{assert_ok_eq, eval_oracle_and_neovm};

#[test]
fn oracle_modulo_positive() {
    let expect = expect_test::expect![[r#""OK 1""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect("(% 10 3)", expect);
    assert_ok_eq("1", &o, &n);
}

#[test]
fn oracle_modulo_zero() {
    let expect = expect_test::expect![[r#""OK 0""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect("(% 5 5)", expect);
    assert_ok_eq("0", &o, &n);
}

#[test]
fn oracle_numeric_equal_different_types() {
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect("(= 1 1.0)", expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_numeric_equal_multiple() {
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect("(= 1 1 1)", expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_numeric_equal_different() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect("(= 1 2)", expect);
    assert_ok_eq("nil", &o, &n);
}

#[test]
fn oracle_abs_negative() {
    let expect = expect_test::expect![[r#""OK 42""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect("(abs -42)", expect);
    assert_ok_eq("42", &o, &n);
}

#[test]
fn oracle_max_of_three() {
    let expect = expect_test::expect![[r#""OK 7""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect("(max 3 7 2)", expect);
    assert_ok_eq("7", &o, &n);
}

#[test]
fn oracle_min_of_three() {
    let expect = expect_test::expect![[r#""OK 2""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect("(min 3 7 2)", expect);
    assert_ok_eq("2", &o, &n);
}
