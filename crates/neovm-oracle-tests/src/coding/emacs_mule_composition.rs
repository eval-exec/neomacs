//! Mule composition decoding uses GNU's annotated character work buffer.
//! Pinned GNU a360712c9d27: coding.c:2148-2240,2302-2543,7209-7250.

use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn relative_header_decodes_text_and_composition_metadata() {
    let form = r#"(let* ((source (concat (unibyte-string #x80 #xf2 #xa4 #xa2) "ab---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (length text) (string-to-list text)
        (get-text-property 0 'composition text)
        (next-single-property-change 0 'composition text (length text))))"#;
    assert_oracle_parity_expect(form, expect![[r#""OK (5 (97 98 45 45 45) ((2)) 2)""#]]);
}
