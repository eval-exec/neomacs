//! Byte-code execution reads the live constants vector.
//!
//! GNU `Fmake_byte_code` stores the constants vector argument itself
//! (`src/alloc.c:3569-3571`). The interpreter loads that vector on entry
//! (`src/bytecode.c:504`) and indexes it, so a later `aset` is visible to
//! the next `funcall`. `Fmake_closure` copies the prototype's constant
//! vector (`src/alloc.c:3587-3604`) and execution still reads that copy.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_bytecode_constants_aset_is_seen_by_funcall() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(let* ((v (vector 42))
       (f (make-byte-code 0 (unibyte-string 192 135) v 1))
       (proto (make-byte-code 257 "\211\300\\\207" [V0] 3))
       (c (make-closure proto 3))
       (before (funcall c 1))
       (cv (aref c 2)))
  (aset v 0 43)
  (aset cv 0 99)
  ;; Mutating a prototype's constants vector is also seen by subsequent
  ;; `make-closure` clones and `equal`.
  (let* ((proto2 (make-byte-code 257 "\211\300\301\\\207" [V0 10] 3))
         (p2v (aref proto2 2)))
    (aset p2v 1 20)
    (let ((c2 (make-closure proto2 5)))
      (list (funcall f) (funcall c 1) before (eq v (aref f 2))
            (aref (aref c2 2) 1)))))"#;

    let expect = expect_test::expect![[r#""OK (43 100 4 t 20)""#]];
    assert_oracle_parity_expect(form, expect);
}
