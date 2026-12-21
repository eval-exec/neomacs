//! GNU Emacs 31.1 parity for `(locale-info 'paper)`.
//!
//! Source contract (`src/fns.c:3960-3969`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! `paper` returns `(WIDTH HEIGHT)` in millimeters from
//! `nl_langinfo (_NL_PAPER_WIDTH)` and `_NL_PAPER_HEIGHT`.
//!
//! Neomacs hardcodes A4
//! (`crates/neovm-eval/src/emacs_core/lisp/native/misc/mod.rs:629-630`)
//! and ignores the current locale.  On this host the attested oracle
//! reports the locale paper size `(216 279)`.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_locale_info_paper_follows_c_locale() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = "(locale-info 'paper)";

    // GNU Emacs 31.1 on this locale: (216 279).  Neomacs yields (210 297).
    let expect = expect_test::expect![[r#""OK (216 279)""#]];
    assert_oracle_parity_expect(form, expect);
}
