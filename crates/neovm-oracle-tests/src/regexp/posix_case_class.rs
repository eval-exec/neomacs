//! POSIX `[[:upper:]]` and `[[:lower:]]` follow the case table, not Unicode.
//!
//! GNU `regex-emacs.c:136-138` defines `ISUPPER` as `uppercasep` and
//! `ISLOWER` as `lowercasep`. `uppercasep` (`src/buffer.h:1666-1670`) is
//! true when `downcase` changes the character; `lowercasep`
//! (`src/buffer.h:1673-1677`) is true when the character is not uppercase
//! and `upcase` changes it.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_posix_upper_lower_follows_case_table() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(let ((case-fold-search nil))
  (list (string-match "[[:upper:]]" "ǅ")
        (string-match "[[:upper:]]" "ᾈ")
        (string-match "[[:upper:]]" "İ")
        (string-match "[[:lower:]]" "ı")))"#;

    let expect = expect_test::expect![[r#""OK (0 0 nil nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_posix_upper_lower_follows_custom_buffer_case_table() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r##"(let ((case-fold-search nil))
  (with-temp-buffer
    (let ((ct (copy-case-table (standard-case-table))))
      (set-case-syntax ?A "w" ct)
      (set-case-syntax-pair ?@ ?# ct)
      (set-case-table ct)
      (list (string-match "[[:upper:]]" "A")
            (string-match "[[:upper:]]" "@")
            (string-match "[[:lower:]]" "#")
            (progn (insert "A@") (goto-char 1) (re-search-forward "[[:upper:]]" nil t))
            (progn (goto-char 1) (looking-at "[[:upper:]]"))
            (progn (goto-char 2) (looking-at "[[:upper:]]"))))))"##;

    let expect = expect_test::expect![[r#""OK (nil 0 0 3 nil t)""#]];
    assert_oracle_parity_expect(form, expect);
}
