//! GNU Emacs 31.1 parity for `garbage-collect-heapsize`.
//!
//! Source contract (`src/alloc.c`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! `Fgarbage_collect_heapsize` returns a list of `(NAME SIZE USED FREE)`
//! entries (`alloc.c:6018-6041`).
//!
//! Neomacs `builtin_garbage_collect_heapsize` returns the fixnum 0
//! (`crates/neovm-eval/src/emacs_core/lisp/native/builtins/stubs.rs:2315-2317`).

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_garbage_collect_heapsize_returns_object_counts() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(garbage-collect-heapsize)"#;

    // GNU Emacs 31.1, called before an explicit collection in batch -Q,
    // reports the object-size table with zero live counts.
    // Neomacs yields 0.
    let expect = expect_test::expect![[
        r#""OK ((conses 16 0 0) (symbols 48 0 0) (strings 32 0 0) (string-bytes 1 0) (vectors 16 0) (vector-slots 8 0 0) (floats 8 0 0) (intervals 56 0 0) (buffers 1064 0))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
