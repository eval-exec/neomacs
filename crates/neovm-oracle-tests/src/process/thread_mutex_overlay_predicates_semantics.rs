//! Oracle parity tests for type predicates: `processp`, `threadp`,
//! `mutexp`, `overlayp`.
//!
//! GNU implements these in `src/process.c`, `src/thread.c`,
//! `src/thread.c`, and `src/buffer.c` respectively.

use crate::common::{assert_ok_eq, eval_oracle_and_neovm};

#[test]
fn oracle_processp_nil() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect("(processp nil)", expect);
    assert_ok_eq("nil", &oracle, &neovm);
}

#[test]
fn oracle_processp_non_process() {
    let expect = expect_test::expect![[r#""OK (nil nil nil)""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect(
        r#"(list (processp 42) (processp "hello") (processp 'sym))"#,
        expect,
    );
    assert_ok_eq("(nil nil nil)", &oracle, &neovm);
}

#[test]
fn oracle_threadp_nil() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect("(threadp nil)", expect);
    assert_ok_eq("nil", &oracle, &neovm);
}

#[test]
fn oracle_threadp_non_thread() {
    let expect = expect_test::expect![[r#""OK (nil nil nil)""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect(
        r#"(list (threadp 42) (threadp "hello") (threadp 'sym))"#,
        expect,
    );
    assert_ok_eq("(nil nil nil)", &oracle, &neovm);
}

#[test]
fn oracle_mutexp_nil() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect("(mutexp nil)", expect);
    assert_ok_eq("nil", &oracle, &neovm);
}

#[test]
fn oracle_mutexp_non_mutex() {
    let expect = expect_test::expect![[r#""OK (nil nil nil)""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect(
        r#"(list (mutexp 42) (mutexp "hello") (mutexp 'sym))"#,
        expect,
    );
    assert_ok_eq("(nil nil nil)", &oracle, &neovm);
}

#[test]
fn oracle_overlayp_nil() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect("(overlayp nil)", expect);
    assert_ok_eq("nil", &oracle, &neovm);
}

#[test]
fn oracle_overlayp_non_overlay() {
    let expect = expect_test::expect![[r#""OK (nil nil nil)""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect(
        r#"(list (overlayp 42) (overlayp "hello") (overlayp 'sym))"#,
        expect,
    );
    assert_ok_eq("(nil nil nil)", &oracle, &neovm);
}
