//! GNU fileio.c:4431/5080 suppresses character conversion in an unibyte
//! destination via raw_text_coding_system, while retaining coding selection
//! and EOL conversion. This differs from decode-coding-string's destination
//! contract. The fixture is shared with the direct attested baseline probe.

use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

const FIXTURE: &str = include_str!("fixtures/unibyte_read.el");

fn check(group: &str, expected: expect_test::Expect) {
    let form = format!("(progn {FIXTURE} (neomacs-unibyte-file-read-{group}))");
    assert_oracle_parity_expect(&form, expected);
}

#[test]
fn unibyte_file_read_automatic_eol_preserves_source_bytes() {
    check(
        "automatic",
        expect![[
            r#""OK ((lf 3 nil (97 98 10) raw-text-unix raw-text-unix 1 nil nil) (crlf 4 nil (97 195 169 10) raw-text-dos raw-text-dos 1 nil nil) (cr 3 nil (97 255 10) raw-text-mac raw-text-mac 1 nil nil) (no-eol 3 nil (97 255 98) raw-text raw-text-unix 1 nil nil) (nonempty 2 nil (80 255 10) raw-text-dos raw-text-dos 2 nil nil))""#
        ]],
    );
}

#[test]
fn unibyte_file_read_explicit_coding_preserves_raw_identity_and_eol() {
    check(
        "explicit",
        expect![[
            r#""OK ((utf8-dos 4 nil (195 169 255 10) raw-text-dos raw-text-dos 1 nil nil) (utf8-alias 4 nil (195 169 255 10) raw-text-dos raw-text-dos 1 nil nil) (raw-alias 4 nil (195 169 255 10) neomacs-unibyte-raw-dos raw-text-dos 1 nil nil) (no-conversion 5 nil (195 169 255 13 10) no-conversion no-conversion 1 nil nil) (binary 5 nil (195 169 255 13 10) binary no-conversion 1 nil nil) (utf16-raw 5 nil (254 255 0 97 10) raw-text-dos raw-text-dos 1 nil nil) (inhibit-eol 5 nil (195 169 255 13 10) raw-text-dos raw-text-dos 1 nil nil))""#
        ]],
    );
}

#[test]
fn unibyte_file_read_selection_and_conversion_hooks() {
    check(
        "selection",
        expect![[
            r#""OK ((auto-empty 3 nil (195 169 10) raw-text-dos raw-text-dos 1 nil ((auto 4 nil (195 169 13 10)))) (auto-nonempty 3 nil (80 195 169 10) raw-text-dos raw-text-dos 2 nil ((auto 4 nil (195 169 13 10)))) (explicit-bypasses-auto 4 nil (195 169 13 10) raw-text-unix raw-text-unix 1 nil nil) (utf8-hook-suppressed 3 nil (195 169 10) raw-text-dos raw-text-dos 1 nil nil) (raw-hook-retained 3 nil (195 169 10) neomacs-unibyte-hook-raw neomacs-unibyte-hook-raw 1 nil ((post-read 3 nil))))""#
        ]],
    );
}

#[test]
fn unibyte_file_read_visit_and_replace() {
    check(
        "visit-replace",
        expect![[
            r#""OK ((visit 2 nil (255 10) raw-text-dos raw-text-dos 1 t nil) (replace 2 nil (255 10) raw-text-dos raw-text-dos 3 nil nil) (visit-replace 2 nil (255 10) raw-text-dos raw-text-dos 3 t nil) (replace-identical 0 nil (255 10) raw-text-dos raw-text-dos 3 nil nil))""#
        ]],
    );
}
