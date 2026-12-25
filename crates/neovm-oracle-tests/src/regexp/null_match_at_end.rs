//! GNU parity of the end of the text in a forward search.
//!
//! Source contract (GNU Emacs 31.1, `src/regex-emacs.c`): `re_search_2`
//! fails a forward search at the end of the text without matching when the
//! pattern cannot match the empty string (`:3574-3577`), and
//! `analyze_first_null` decides that (`:3242-3247`).  A backreference reached
//! before any character continues the walk -- its group matched the empty
//! string on that path -- so `\(\)\1` and `\(a*\)\1` can match the empty
//! string, at the end of the text too.

use crate::common::assert_oracle_parity_expect;

#[test]
fn oracle_null_matches_at_the_end_of_the_text_follow_gnu() {
    let form = r#"(list (string-match "\\(\\)\\1" "")
      (string-match "\\(a*\\)\\1" "")
      (string-match "\\(\\)\\1" "abc" 3)
      (string-match "\\(a*\\)\\1b" "xxb")
      (string-match "\\(?:\\(x\\)\\|\\(\\)\\)\\2" "")
      (with-temp-buffer
        (insert "abc")
        (re-search-forward "\\(\\)\\1" nil t))
      (string-match "x\\(?:y\\|z\\)" "abc")
      (string-match "x\\(?:y\\|z\\)" "abc" 3)
      (string-match "$" "abc")
      (with-temp-buffer
        (insert "abxz")
        (re-search-backward "x\\(?:y\\|z\\)" nil t)))"#;
    let expect = expect_test::expect![[r#""OK (0 0 3 2 0 4 nil nil 3 3)""#]];
    assert_oracle_parity_expect(form, expect);
}
