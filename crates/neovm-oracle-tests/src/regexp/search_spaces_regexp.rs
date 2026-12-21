//! `search-spaces-regexp` substitutes for literal spaces in regexp search.
//!
//! Source contract (GNU Emacs 31.1, `src/search.c:116-125`,
//! `compile_pattern_1`): when `search-spaces-regexp` is a string, that regexp
//! is passed to `re_compile_pattern` as the whitespace substitution. A space
//! in the user pattern then matches that regexp.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_search_spaces_regexp_substitutes_spaces() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(list
  (let ((search-spaces-regexp " +"))
    (list
     (string-match "a b" "a   b")
     (with-temp-buffer
       (insert "a   b")
       (goto-char (point-min))
       (list (re-search-forward "a b" nil t) (point)))
     (with-temp-buffer
       (insert "a   b")
       (goto-char (point-min))
       (looking-at "a b"))
     (posix-string-match "a b" "a   b")
     (replace-regexp-in-string "a b" "X" "a   b")))
  (let ((search-spaces-regexp ""))
    (list (string-match "a b" "ab")
          (string-match "a b" "a b")))
  (let ((search-spaces-regexp t))
    (list (string-match "a b" "a b")
          (string-match "a b" "a   b"))))"#;

    let expect = expect_test::expect![[r#""OK ((0 (6 6) t 0 \"X\") (0 nil) (0 nil))""#]];
    assert_oracle_parity_expect(form, expect);
}
