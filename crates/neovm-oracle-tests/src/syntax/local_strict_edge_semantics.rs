//! Oracle parity for char-syntax + buffer-local operations.
//! GNU src/syntax.c, src/data.c.

use crate::common::{assert_ok_eq, eval_oracle_and_neovm};

#[test]
fn oracle_char_syntax_word() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(r#"(char-syntax ?a)"#, expect);
    assert_ok_eq("119", &o, &n);
}

#[test]
fn oracle_char_syntax_whitespace() {
    let expect = expect_test::expect![[r#""OK 32""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(r#"(char-syntax ?\s)"#, expect);
    assert_ok_eq("32", &o, &n);
}

#[test]
fn oracle_syntax_table_returns_current() {
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) =
        crate::common::eval_oracle_and_neovm_expect(r#"(syntax-table-p (syntax-table))"#, expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_make_local_variable() {
    let expect = expect_test::expect![[r#""OK 42""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(
        r#"(progn (set (make-local-variable 'neovm--test-mlv) 42) neovm--test-mlv)"#,
        expect,
    );
    assert_ok_eq("42", &o, &n);
}

#[test]
fn oracle_kill_local_variable() {
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(
        r#"(progn (set (make-local-variable 'neovm--test-klv) 77) (kill-local-variable 'neovm--test-klv) (not (boundp 'neovm--test-klv)))"#,
        expect,
    );
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_set_syntax_table_roundtrip() {
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(
        r#"(progn (let ((orig (syntax-table))) (unwind-protect (syntax-table-p (set-syntax-table orig)) (set-syntax-table orig))))"#,
        expect,
    );
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_syntax_class_to_char() {
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(
        r#"(characterp (syntax-class-to-char 2))"#,
        expect,
    );
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_modify_syntax_entry_alters_syntax() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(
        r#"(progn (modify-syntax-entry ?z "w") (char-syntax ?z))"#,
        expect,
    );
    assert_ok_eq("119", &o, &n);
}
