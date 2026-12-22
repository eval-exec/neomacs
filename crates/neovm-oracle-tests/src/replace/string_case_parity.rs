//! GNU Emacs 31.1 parity for string `replace-match` case transfer.
//!
//! Source contract (`src/search.c`, `src/buffer.h`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! with FIXEDCASE nil, `Freplace_match` classifies the matched text with
//! `uppercasep` / `lowercasep` (`search.c:2430-2508`). Those predicates
//! follow the case table: a character is uppercase when `downcase` changes
//! it (`buffer.h:1667-1676`). The replacement is then upcased or left
//! alone (`search.c:2608-2611`).

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_string_replace_match_follows_case_table_predicates() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(list
  (progn (string-match "İ" "İ") (replace-match "ab" nil nil "İ"))
  (progn (string-match "ǅ" "ǅ") (replace-match "ab" nil nil "ǅ"))
  (replace-regexp-in-string "İ" "ab" "İ")
  (with-temp-buffer
    (insert "İ")
    (goto-char 1)
    (re-search-forward "İ")
    (replace-match "ab")
    (buffer-string)))"#;

    let expect = expect_test::expect![[r#""OK (\"ab\" \"AB\" \"ab\" \"ab\")""#]];
    assert_oracle_parity_expect(form, expect);
}
