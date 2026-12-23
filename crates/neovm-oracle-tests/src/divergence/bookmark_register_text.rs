//! Divergence tests: bookmark, register, kmacro edge cases.

use crate::common::assert_oracle_parity;

#[test]
fn divergence_bookmark_functions() {
    let expect = expect_test::expect![[r#""OK (t t t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'bookmark-set)
  (fboundp 'bookmark-jump)
  (fboundp 'bookmark-bmenu-list)
  (featurep 'bookmark))"#,
        expect,
    );
}

#[test]
fn divergence_bookmark_save() {
    let expect = expect_test::expect![[r#""ERR (void-variable bookmark-default-file)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'bookmark-save)
  (fboundp 'bookmark-load)
  (boundp 'bookmark-default-file)
  (stringp bookmark-default-file)) "#,
        expect,
    );
}

#[test]
fn divergence_register_functions() {
    let expect = expect_test::expect![[r#""OK (t t t t nil t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'point-to-register)
  (fboundp 'jump-to-register)
  (fboundp 'insert-register)
  (fboundp 'view-register)
  (fboundp 'register-alist-defaults)
  (boundp 'register-alist)
  (listp register-alist)) "#,
        expect,
    );
}

#[test]
fn divergence_register_types() {
    let expect = expect_test::expect![[r#""OK (t t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'register-describe-oneline)
  (fboundp 'get-register)
  (fboundp 'set-register)) "#,
        expect,
    );
}

#[test]
fn divergence_abbrev_functions() {
    let expect = expect_test::expect![[r#""OK (t nil t t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'define-abbrev)
  (fboundp 'abbrev-expand)
  (fboundp 'write-abbrev-file)
  (fboundp 'read-abbrev-file)
  (featurep 'abbrev)) "#,
        expect,
    );
}

#[test]
fn divergence_abbrev_tables() {
    let expect = expect_test::expect![[r#""OK (t t t t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'make-abbrev-table)
  (fboundp 'clear-abbrev-table)
  (fboundp 'define-abbrev-table)
  (boundp 'global-abbrev-table)
  (listp global-abbrev-table)) "#,
        expect,
    );
}

#[test]
fn divergence_auto_fill() {
    let expect = expect_test::expect![[r#""OK (t t t t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'auto-fill-mode)
  (boundp 'auto-fill-function)
  (boundp 'normal-auto-fill-function)
  (boundp 'fill-prefix)
  (stringp fill-prefix)) "#,
        expect,
    );
}

#[test]
fn divergence_paragraph_functions() {
    let expect = expect_test::expect![[r#""OK (t t t t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'forward-paragraph)
  (fboundp 'backward-paragraph)
  (fboundp 'mark-paragraph)
  (boundp 'paragraph-start)
  (boundp 'paragraph-separate)) "#,
        expect,
    );
}

#[test]
fn divergence_page_functions() {
    let expect = expect_test::expect![[r#""OK (t t t t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'forward-page)
  (fboundp 'backward-page)
  (fboundp 'count-lines-page)
  (boundp 'page-delimiter)
  (stringp page-delimiter)) "#,
        expect,
    );
}

#[test]
fn divergence_sentence_functions() {
    let expect = expect_test::expect![[r#""OK (t t t t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'forward-sentence)
  (fboundp 'backward-sentence)
  (boundp 'sentence-end)
  (boundp 'sentence-end-double-space)
  (booleanp sentence-end-double-space)) "#,
        expect,
    );
}
