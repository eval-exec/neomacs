//! A trivial regexp is a literal search, including in a unibyte buffer.
//!
//! GNU `search_buffer` (`src/search.c:1533-1537`) sends a regexp with no
//! special characters through `search_buffer_non_re` when
//! `search-spaces-regexp` is nil. `trivial_regexp_p` is
//! `src/search.c:1108-1135`. For a multibyte pattern and a unibyte buffer,
//! `search_buffer_non_re` converts the pattern with `copy_text`
//! (`src/search.c:1336-1343`), so U+00E9 becomes byte `0xE9`.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_unibyte_buffer_trivial_regexp_matches_latin1_byte() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(with-temp-buffer
  (set-buffer-multibyte nil)
  (insert (unibyte-string #xe9 ?q ?n))
  (goto-char (point-min))
  (list (let ((case-fold-search nil))
          (goto-char (point-min))
          (re-search-forward "é" nil t))
        (let ((case-fold-search t))
          (goto-char (point-min))
          (re-search-forward "éq" nil t))
        (let ((case-fold-search nil))
          (goto-char (point-min))
          (re-search-forward "éq\\n" nil t))
        (progn
          (goto-char (point-min))
          (search-forward "é" nil t))
        (let ((case-fold-search nil))
          (goto-char (point-min))
          (looking-at "é"))))"#;

    let expect = expect_test::expect![[r#""OK (2 3 4 2 nil)""#]];
    assert_oracle_parity_expect(form, expect);
}
