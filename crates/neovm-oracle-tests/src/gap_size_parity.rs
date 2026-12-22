//! GNU Emacs 31.1 parity for `gap-size` on dumped startup buffers.
//!
//! Source contract (`src/buffer.c:607`, `src/pdumper.c:2803-2807`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! a new buffer starts with a 20-byte gap (`GAP_BYTES_MIN = 20`) and the
//! portable dumper preserves `own_text.gpt` and `own_text.gap_size`.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_gap_size_keeps_minimum_gap_on_startup_buffers() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(mapcar (lambda (name)
  (with-current-buffer name
    (list name (gap-size) (buffer-size))))
 '(" *Minibuf-0*" "*scratch*"))"#;

    let expect = expect_test::expect![[r#""OK ((\" *Minibuf-0*\" 20 0) (\"*scratch*\" 20 0))""#]];
    assert_oracle_parity_expect(form, expect);
}
