//! GNU Emacs 31.1 parity for `(locale-info 'paper)`.
//!
//! Source contract (`src/fns.c:3960-3972`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! `paper` returns `(WIDTH HEIGHT)` in millimeters from
//! `nl_langinfo (_NL_PAPER_WIDTH)` and `_NL_PAPER_HEIGHT` when glibc provides
//! them, and `nil` otherwise.

use crate::common::{
    assert_oracle_parity, assert_oracle_parity_expect,
    return_if_neovm_enable_oracle_proptest_not_set,
};

#[test]
fn oracle_locale_info_paper_follows_c_locale() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Live parity against GNU Emacs 31.1 in the same locale environment:
    if crate::common::oracle_mode_runs_live_gnu() {
        assert_oracle_parity("(locale-info 'paper)");
    }

    // Portable structural check (independent of whether the host locale uses
    // US Letter (216 279) or ISO A4 (210 297)):
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let form = r#"(let ((paper (locale-info 'paper)))
  (list (consp paper)
        (= (length paper) 2)
        (and (integerp (nth 0 paper)) (> (nth 0 paper) 0))
        (and (integerp (nth 1 paper)) (> (nth 1 paper) 0))))"#;
        let expect = expect_test::expect![[r#""OK (t t t t)""#]];
        assert_oracle_parity_expect(form, expect);
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        let expect = expect_test::expect![[r#""OK nil""#]];
        assert_oracle_parity_expect("(locale-info 'paper)", expect);
    }
}
