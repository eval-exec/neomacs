//! Preserve the public file-gap contract when carrying validated UTF-8 data.
//!
//! GNU Emacs 31.1 at a360712c9d272d950d8d8255ef74570f7e90b7d9:
//! `src/coding.c::detect_coding` (6503ff) selects encoding/EOL; its UTF-8
//! detector (1130ff) records the validated extent and character count.
//! `decode_coding_gap` (7930ff) gates its direct ASCII/UTF-8 path on the
//! destination and ASCII policy, no post-read conversion and no translation
//! table. `decode_coding_utf_8` (1240ff) retains BOM, DOS EOL and invalid-byte
//! handling; `decode_coding_gap` (8014ff) still runs post-read conversion.
//! `produce_charset`/`produce_annotation` (7247ff) explain why buffer text
//! properties are included, not just the resulting characters.
//!
//! The shared Lisp probe uses public APIs, raw-byte writes and .el names with
//! an explicit prefer-utf-8 filename rule. No GNU outputs are invented here:
//! verify/live invokes the attested oracle through the existing helper.
//! Snapshot mode only exercises Neo and is not GNU compatibility evidence.

const PROBES: &str = include_str!("fixtures/file_utf8_carry.el");

fn form(call: &str) -> String {
    format!("(progn\n{PROBES}\n{call})")
}

#[test]
fn oracle_file_utf8_carry_automatic_file_matrix() {
    crate::common::assert_oracle_parity_with_shared_tempdir(&form(
        "(neomacs-r16-automatic-file-matrix)",
    ));
}

#[test]
fn oracle_file_utf8_carry_flag_and_translation_fallback_matrix() {
    crate::common::assert_oracle_parity_with_shared_tempdir(&form(
        "(neomacs-r16-flags-and-translation-matrix)",
    ));
}

#[test]
fn oracle_file_utf8_carry_unibyte_destination_fallback_matrix() {
    crate::common::assert_oracle_parity_with_shared_tempdir(&form(
        "(neomacs-r16-unibyte-file-matrix)",
    ));
}

#[test]
fn oracle_file_utf8_carry_registered_post_read_hook() {
    crate::common::assert_oracle_parity_with_shared_tempdir(&form(
        "(neomacs-r16-post-read-file-matrix)",
    ));
}

#[test]
fn oracle_file_utf8_carry_full_file_open_fixture() {
    // Both processes receive these exact source bytes via the same Elisp form;
    // never compare the repository fixture with GNU's installed bytecomp.el.
    // This is 258,413 bytes on the R16 baseline. Quote only Lisp's string
    // delimiters so Unicode and multiline source remain unchanged.
    let fixture = include_str!("../../../../lisp/emacs-lisp/bytecomp.el");
    let mut literal = String::with_capacity(fixture.len() + 2);
    literal.push('"');
    for character in fixture.chars() {
        if matches!(character, '"' | '\\') {
            literal.push('\\');
        }
        literal.push(character);
    }
    literal.push('"');
    let call = format!(
        "(let ((raw (encode-coding-string {literal} 'utf-8-unix)))\n\
           (unless (= (length raw) {}) (error \"fixture byte length changed\"))\n\
           (neomacs-r16-full-fixture-case raw))",
        fixture.len(),
    );
    crate::common::assert_oracle_parity_with_shared_tempdir(&form(&call));
}
