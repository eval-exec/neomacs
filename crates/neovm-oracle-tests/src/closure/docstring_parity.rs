//! A byte-code object's docstring slot is one string object.
//!
//! GNU `Fmake_byte_code` (`src/alloc.c:3569-3571`) stores the docstring
//! argument in the closure vector. `aref` returns that same object on
//! every read, `make-closure` (`src/alloc.c:3598-3604`) copies the
//! prototype slots so the instance shares the prototype's docstring, and
//! `equal` compares the live docstring contents.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_bytecode_docstring_slot_is_eq_stable() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(let* ((doc (copy-sequence "Doc."))
       (proto (make-byte-code 0 "\300\207" [V0] 1 doc))
       (c (make-closure proto 1))
       (d1 (copy-sequence "Doc."))
       (d2 (copy-sequence "Xoc."))
       (f1 (make-byte-code 0 "\300\207" [1] 1 d1))
       (f2 (make-byte-code 0 "\300\207" [1] 1 d2)))
  (aset d1 0 ?X)
  (list (eq (aref proto 4) doc)
        (eq (aref proto 4) (aref proto 4))
        (eq (aref c 4) (aref proto 4))
        (aref c 4)
        (equal f1 f2)))"#;

    let expect = expect_test::expect![[r#""OK (t t t \"Doc.\" t)""#]];
    assert_oracle_parity_expect(form, expect);
}
