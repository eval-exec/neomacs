//! GNU Emacs 31.1 parity for `garbage-collect-heapsize`.
//!
//! Source contract (`src/alloc.c:6018-6063`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! `Fgarbage_collect_heapsize` returns a 9-row list of `(NAME SIZE USED [FREE])`
//! entries matching `garbage-collect`.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_garbage_collect_heapsize_returns_object_counts() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Normalize per-type struct sizes and runtime GC counters so the test is
    // portable across host architectures and startup GC timing while asserting
    // exact row names, arities, positive object sizes, non-negative USED/FREE
    // counts, and live post-GC counts.
    let form = r#"(let ((before (garbage-collect-heapsize))
      (_ (garbage-collect))
      (after (garbage-collect-heapsize)))
  (list
   (mapcar (lambda (row)
             (list (nth 0 row)
                   (length row)
                   (and (integerp (nth 1 row)) (> (nth 1 row) 0))
                   (not (memq nil (mapcar #'wholenump (nthcdr 2 row))))))
           before)
   (mapcar (lambda (name)
             (let ((row (assq name after)))
               (and (consp row)
                    (integerp (nth 2 row))
                    (> (nth 2 row) 0))))
           '(conses symbols strings buffers))))"#;

    let expect = expect_test::expect![[
        r#""OK (((conses 4 t t) (symbols 4 t t) (strings 4 t t) (string-bytes 3 t t) (vectors 3 t t) (vector-slots 4 t t) (floats 4 t t) (intervals 4 t t) (buffers 3 t t)) (t t t t))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
