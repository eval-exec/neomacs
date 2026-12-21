//! GNU Emacs 31.1 parity for `gap-size` on dumped startup buffers.
//!
//! Source contract (`src/buffer.c`, `src/pdumper.c`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! a new buffer starts with a 20-byte gap (`buffer.c:607`). The portable
//! dumper copies `own_text.gap_size` (`pdumper.c:2807`), so an empty
//! `*scratch*` and ` *Minibuf-0*` still report that gap.
//!
//! Neomacs restores dumped text with `GapBuffer::from_dump`
//! (`crates/neovm-edit/src/buffer/gap_buffer.rs:1342-1351`), which sets
//! `gap_start` equal to `gap_end`. The dump image stores only the text
//! bytes (`crates/neovm-eval/src/emacs_core/runtime/pdump/types.rs:579-582`),
//! so those empty startup buffers report a gap of 0.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_gap_size_keeps_minimum_gap_on_startup_buffers() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(mapcar (lambda (name)
  (with-current-buffer name
    (list name (gap-size) (buffer-size))))
 '(" *Minibuf-0*" "*scratch*"))"#;

    // GNU Emacs 31.1 keeps the initial 20-byte gap on both empty buffers.
    // Neomacs yields ((" *Minibuf-0*" 0 0) ("*scratch*" 0 0)).
    let expect = expect_test::expect![[r#""OK ((\" *Minibuf-0*\" 20 0) (\"*scratch*\" 20 0))""#]];
    assert_oracle_parity_expect(form, expect);
}
