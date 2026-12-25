//! GNU Emacs 31.1 parity for `internal-doc-file-name`, `build-files`, and
//! `help-C-file-name`.
//!
//! Source contract (mirror `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! - `loadup.el:476` calls `(Snarf-documentation "DOC")`.
//! - `Fsnarf_documentation` populates `build-files` and sets
//!   `internal-doc-file-name` to `"DOC"` (`src/doc.c:543-566`).
//! - `help-C-file-name` reads `etc/DOC` through `internal-doc-file-name`
//!   (`lisp/help-fns.el:359-393`) and returns the defining C file.

use std::cfg_select;

use crate::common::assert_oracle_parity_expect;

#[test]
fn oracle_help_c_file_name_reads_doc_file() {
    let form = r#"(list
  internal-doc-file-name
  (and (consp build-files) (stringp (car build-files)))
  (condition-case err
      (help-C-file-name 'car 'subr)
    (error err)))"#;

    let expect = expect_test::expect![[r#""OK (\"DOC\" t \"src/data.c\")""#]];
    assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_help_c_file_name_respects_host_build_files() {
    let form = r#"(list
  (null (member "dosfns.o" build-files))
  (help-C-file-name 'file-system-info 'subr)
  (help-C-file-name 'x-create-frame 'subr))"#;

    let expect = cfg_select! {
        target_os = "macos" => expect_test::expect![[r#""OK (t \"src/fileio.c\" \"src/nsfns.m\")""#]],
        windows => expect_test::expect![[r#""OK (t \"src/w32fns.c\" \"src/w32fns.c\")""#]],
        _ => expect_test::expect![[r#""OK (t \"src/fileio.c\" \"src/xfns.c\")""#]],
    };
    assert_oracle_parity_expect(form, expect);
}
