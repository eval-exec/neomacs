//! GNU Emacs 31.1 parity for runtime divergences, round 28.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `parse_region` (`src/xml.c:224-227`) calls `xmlReadMemory`.  When
/// that parse fails, `doc` is null and the function returns nil
/// (`src/xml.c:237-266`).  The text `not xml` is not a well-formed XML
/// document.
#[test]
fn oracle_libxml_parse_xml_plain_text_returns_nil() {
    let form = r#"(with-temp-buffer
  (insert "not xml")
  (libxml-parse-xml-region (point-min) (point-max)))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `libxml-parse-html-region` (`src/xml.c:217-221`) calls
/// `htmlReadMemory` with `HTML_PARSE_RECOVER`.  Plain text is recovered
/// as a paragraph inside `html`/`body`.
#[test]
fn oracle_libxml_parse_html_plain_text_wraps_paragraph() {
    let form = r#"(with-temp-buffer
  (insert "not xml")
  (libxml-parse-html-region (point-min) (point-max)))"#;
    let expect = expect_test::expect![[r#""OK (html nil (body nil (p nil \"not xml\")))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `xmlReadMemory` (`src/xml.c:224-227`) rejects a document with two
/// root elements.  `parse_region` then returns nil (`src/xml.c:237-266`).
#[test]
fn oracle_libxml_parse_xml_two_roots_returns_nil() {
    let form = r#"(with-temp-buffer
  (insert "<a/><b/>")
  (libxml-parse-xml-region (point-min) (point-max)))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `make_dom` (`src/xml.c:127`) interns the libxml2 element name.
/// HTML recovery lowercases `<BR>` to `br`.
#[test]
fn oracle_libxml_parse_html_br_tag_is_lowercase() {
    let form = r#"(with-temp-buffer
  (insert "<BR>")
  (libxml-parse-html-region (point-min) (point-max)))"#;
    let expect = expect_test::expect![[r#""OK (html nil (body nil (br nil)))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `make_dom` (`src/xml.c:158-161`) keeps an `XML_TEXT_NODE` whose
/// content is a single space.  `XML_PARSE_NOBLANKS` (`src/xml.c:226-227`)
/// drops only ignorable whitespace between elements, so `<a> </a>` keeps
/// the space child.
#[test]
fn oracle_libxml_parse_xml_keeps_space_text_child() {
    let form = r#"(with-temp-buffer
  (insert "<a> </a>")
  (libxml-parse-xml-region (point-min) (point-max)))"#;
    let expect = expect_test::expect![[r#""OK (a nil \" \")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `xmlReadMemory` (`src/xml.c:224-227`) rejects trailing character
/// data after the root element.  `parse_region` then returns nil
/// (`src/xml.c:237-266`).
#[test]
fn oracle_libxml_parse_xml_trailing_text_returns_nil() {
    let form = r#"(with-temp-buffer
  (insert "<a></a>trailing")
  (libxml-parse-xml-region (point-min) (point-max)))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `xmlReadMemory` (`src/xml.c:224-227`) requires quoted attribute
/// values.  An unquoted `b=1` makes the parse fail, and `parse_region`
/// returns nil (`src/xml.c:237-266`).
#[test]
fn oracle_libxml_parse_xml_unquoted_attribute_returns_nil() {
    let form = r#"(with-temp-buffer
  (insert "<a b=1/>")
  (libxml-parse-xml-region (point-min) (point-max)))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `parse_region` (`src/xml.c:254-258`) returns the root element
/// when there is no element root.  A comment-only document has no root,
/// so the result is nil.
#[test]
fn oracle_libxml_parse_xml_comment_only_returns_nil() {
    let form = r#"(with-temp-buffer
  (insert "<!--c-->")
  (libxml-parse-xml-region (point-min) (point-max)))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}
