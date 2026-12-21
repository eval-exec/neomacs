//! GNU Emacs 31.1 parity for `treesit-languages-require-line-column-tracking`.
//!
//! Source contract (`src/treesit.c:5444-5453`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! the default value is `(haskell)`.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_treesit_line_column_tracking_defaults_to_haskell() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = "treesit-languages-require-line-column-tracking";

    let expect = expect_test::expect![[r#""OK (haskell)""#]];
    assert_oracle_parity_expect(form, expect);
}
