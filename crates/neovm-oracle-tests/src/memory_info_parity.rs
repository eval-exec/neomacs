//! GNU Emacs 31.1 parity for `memory-info`.
//!
//! Source contract (`src/alloc.c`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! `Fmemory_info` returns `(TOTAL-RAM FREE-RAM TOTAL-SWAP FREE-SWAP)` in
//! Kbytes (`alloc.c:7118-7136`). On this Linux host the attested oracle
//! reports total RAM 16387308 and no swap.
//!
//! Neomacs `builtin_memory_info` returns the first four
//! `memory-use-counts` slots
//! (`crates/neovm-eval/src/emacs_core/lisp/native/builtins/symbols.rs:5614-5622`),
//! which are object counts rather than system memory in Kbytes.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_memory_info_reports_system_ram_in_kbytes() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(let ((info (memory-info)))
  (list (= (nth 0 info) 16387308)
        (= (nth 2 info) 0)
        (= (nth 3 info) 0)
        (and (integerp (nth 1 info))
             (>= (nth 1 info) 0)
             (<= (nth 1 info) (nth 0 info)))))"#;

    // GNU Emacs 31.1 matches this host's MemTotal and reports zero swap.
    // Neomacs yields (nil nil nil t).
    let expect = expect_test::expect![[r#""OK (t t t t)""#]];
    assert_oracle_parity_expect(form, expect);
}
