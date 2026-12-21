//! GNU Emacs 31.1 parity for tree-sitter symbol type errors.
//!
//! Source contract (`src/treesit.c:2362` and `src/lisp.h:391-393`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! `CHECK_SYMBOL` signals `(wrong-type-argument symbolp VALUE)` with two
//! data elements. `treesit-language-available-p` uses the same check
//! (`src/treesit.c:908`), and `treesit-node-check` checks `treesit-node-p`
//! before the property symbol.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_treesit_symbol_errors_omit_function_name() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(list
  (condition-case e (treesit-parser-create "json") (error e))
  (condition-case e (treesit-parser-create 'json nil nil "tag") (error e))
  (condition-case e (treesit-language-available-p "json") (error e))
  (condition-case e (treesit-node-check 1 "named") (error e))
  (condition-case e (treesit-node-check nil "named") (error e)))"#;

    let expect = expect_test::expect![[
        r#""OK ((wrong-type-argument symbolp \"json\") (wrong-type-argument symbolp \"tag\") (wrong-type-argument symbolp \"json\") (wrong-type-argument treesit-node-p 1) nil)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
