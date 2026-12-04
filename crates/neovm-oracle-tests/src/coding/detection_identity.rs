//! Detection reports exact registered EOL subsidiaries and hooks retain attrs.
//!
//! GNU Emacs a360712c9d coding.c:8966-8990 rewrites only vector EOL fields,
//! selecting the stored subsidiary rather than deriving a spelling.
//! The UTF-16 hook row preserves conversion hooks through an exact alias.

use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn coding_priority_alias_detection_uses_stored_eol_subsidiary() {
    let form = r#"(progn
  (define-coding-system-alias 'my-u8 'utf-8)
  (set-coding-system-priority 'my-u8)
  (detect-coding-string (unibyte-string 195 169 13 10) t))"#;
    assert_oracle_parity_expect(form, expect![[r#""OK utf-8-dos""#]]);
}

#[test]
fn coding_priority_suffix_looking_definition_uses_vector_eol() {
    let form = r#"(progn
  (define-coding-system 'pb-detect-dos "d"
    :coding-type 'utf-8 :mnemonic ?U :charset-list '(unicode) :bom nil)
  (set-coding-system-priority 'pb-detect-dos)
  (detect-coding-string (unibyte-string 195 169 13 10) t))"#;
    assert_oracle_parity_expect(form, expect![[r#""OK pb-detect-dos-dos""#]]);
}

#[test]
fn coding_custom_utf16_alias_preserves_endian_with_conversion_hooks() {
    let form = r#"(progn
  (defun pb-hook-utf16-post (n)
    (goto-char (point-max)) (insert "!") (1+ n))
  (defun pb-hook-utf16-pre (_a b)
    (goto-char b) (insert "?") nil)
  (define-coding-system 'pb-hook-utf16 "d"
    :coding-type 'utf-16 :mnemonic ?U :charset-list '(unicode)
    :endian 'little :bom nil :eol-type 'unix
    :post-read-conversion 'pb-hook-utf16-post
    :pre-write-conversion 'pb-hook-utf16-pre)
  (define-coding-system-alias 'pb-hook-utf16-alias 'pb-hook-utf16)
  (let* ((decoded (decode-coding-string (unibyte-string 233 0) 'pb-hook-utf16-alias))
         (decode-used last-coding-system-used)
         (encoded (encode-coding-string (string 233) 'pb-hook-utf16-alias)))
    (list (list (string-to-list decoded) decode-used)
          (list (string-to-list encoded) last-coding-system-used))))"#;
    assert_oracle_parity_expect(
        form,
        expect![[r#""OK (((233 33) pb-hook-utf16-alias) ((233 0 63 0) pb-hook-utf16-alias))""#]],
    );
}
