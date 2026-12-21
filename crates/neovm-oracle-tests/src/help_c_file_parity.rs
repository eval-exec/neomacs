//! GNU Emacs 31.1 parity for `internal-doc-file-name` and `help-C-file-name`.
//!
//! Source contract (mirror `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! - `loadup.el:476` calls `(Snarf-documentation "DOC")`.
//! - After the DOC file opens, `Fsnarf_documentation` sets
//!   `internal-doc-file-name` to that filename (`src/doc.c:554-566`).
//! - `help-C-file-name` reads `etc/DOC` through that variable
//!   (`lisp/help-fns.el:359-373`) and returns the defining C file.
//!
//! Neomacs leaves `internal-doc-file-name` nil
//! (`crates/neovm-eval/src/emacs_core/runtime/eval/construct.rs:2240`),
//! so `help-C-file-name` signals `(wrong-type-argument stringp nil)`.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_help_c_file_name_reads_doc_file() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(list
  internal-doc-file-name
  (condition-case err
      (help-C-file-name 'car 'subr)
    (error err)))"#;

    // GNU Emacs 31.1: ("DOC" "src/data.c").
    // Neomacs yields (nil (wrong-type-argument stringp nil)).
    let expect = expect_test::expect![[r#""OK (\"DOC\" \"src/data.c\")""#]];
    assert_oracle_parity_expect(form, expect);
}
