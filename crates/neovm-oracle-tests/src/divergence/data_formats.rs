//! Divergence tests: json, xml, csv parsing deep.

use crate::common::assert_oracle_parity;

#[test]
fn divergence_json_parse() {
    let expect = expect_test::expect![[r#""OK (t t t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'json-parse-string)
  (fboundp 'json-parse-buffer)
  (fboundp 'json-serialize)
  (featurep 'json)) "#,
        expect,
    );
}

#[test]
fn divergence_json_roundtrip() {
    let expect = expect_test::expect![[r#""OK (t t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(let* ((obj '((foo . 1) (bar . 2) (baz . [3 4 5])))
        (json-str (json-serialize obj)))
  (list (stringp json-str)
        (plistp (json-parse-string json-str :object-type 'plist))
        (listp (json-parse-string json-str :object-type 'alist)))) "#,
        expect,
    );
}

#[test]
fn divergence_json_types() {
    let expect = expect_test::expect![[r#""ERR (void-variable json-object-type)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'json-insert)
  (fboundp 'json-read)
  (fboundp 'json-read-from-string)
  (boundp 'json-object-type)
  (member json-object-type '(hash-table alist plist))) "#,
        expect,
    );
}

#[test]
fn divergence_xml_parse() {
    let expect = expect_test::expect![[r#""OK (t nil t t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'xml-parse-region)
  (fboundp 'xml-parse-string)
  (fboundp 'libxml-parse-xml-region)
  (fboundp 'libxml-parse-html-region)
  (featurep 'xml)) "#,
        expect,
    );
}

#[test]
fn divergence_dom_functions() {
    let expect = expect_test::expect![[r#""OK (nil nil nil nil nil nil nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'dom-tag)
  (fboundp 'dom-attributes)
  (fboundp 'dom-children)
  (fboundp 'dom-parent)
  (fboundp 'dom-remove-node)
  (fboundp 'dom-append-child)
  (featurep 'dom)) "#,
        expect,
    );
}

#[test]
fn divergence_csv() {
    let expect = expect_test::expect![[r#""OK (nil nil nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'csv-parse-buffer)
  (fboundp 'csv-parse-string)
  (featurep 'csv)) "#,
        expect,
    );
}

#[test]
fn divergence_tsv() {
    let expect = expect_test::expect![[r#""OK (nil t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'tsv-mode)
  (fboundp 'align)
  (featurep 'align)) "#,
        expect,
    );
}

#[test]
fn divergence_yaml() {
    let expect = expect_test::expect![[r#""OK (nil nil nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'yaml-parse-string)
  (fboundp 'yaml-parse-file)
  (featurep 'yaml)) "#,
        expect,
    );
}

#[test]
fn divergence_toml() {
    let expect = expect_test::expect![[r#""OK (nil nil nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'toml-parse-string)
  (fboundp 'toml-parse-file)
  (featurep 'toml)) "#,
        expect,
    );
}

#[test]
fn divergence_rpc() {
    let expect = expect_test::expect![[r#""OK (nil nil nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'jsonrpc-request)
  (fboundp 'jsonrpc-notify)
  (featurep 'jsonrpc)) "#,
        expect,
    );
}
