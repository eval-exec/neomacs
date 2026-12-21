//! GNU Emacs 31.1 parity for tree-sitter grammar load errors.
//!
//! Source contract (`src/treesit.c:825-837`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! a failed `dynlib_open` records `dynlib_error ()`, which names the library
//! and the loader diagnostic.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_treesit_missing_grammar_names_the_library() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // The library path depends on `user-emacs-directory`, so the form checks
    // that the first diagnostic names the grammar library rather than pinning
    // an absolute path.
    let form = r#"(condition-case e
    (treesit-parser-create 'r4-no-such-lang)
  (treesit-load-language-error
   (list (nth 0 e)
         (nth 1 e)
         (and (stringp (nth 2 e))
              (not (null (string-match-p
                          "libtree-sitter-r4-no-such-lang"
                          (nth 2 e))))))))"#;

    let expect = expect_test::expect![[r#""OK (treesit-load-language-error not-found t)""#]];
    assert_oracle_parity_expect(form, expect);
}
