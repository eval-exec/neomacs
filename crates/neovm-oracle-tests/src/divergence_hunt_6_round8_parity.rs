//! GNU Emacs 31.1 parity for valid-input divergences.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Ffont_shape_gstring` (`src/font.c:4625-4626`) rejects a
/// non-gstring GSTRING.  `signal_error` (`src/eval.c:2107-2110`) treats
/// nil as a proper list, so the attested oracle printed
/// `(error "Invalid glyph-string: ")`.
#[test]
fn oracle_font_shape_gstring_nil_signals_invalid_glyph_string() {
    let form = r#"(condition-case err (font-shape-gstring nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid glyph-string: \")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftreesit_parse_string` (`src/treesit.c:2867-2868`) checks
/// LANGUAGE with `CHECK_SYMBOL` and then STRING with `CHECK_STRING`.
/// `nil` is a symbol, so a nil STRING signals `stringp`.
#[test]
fn oracle_treesit_parse_string_nil_signals_stringp() {
    let form = r#"(condition-case err (treesit-parse-string nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument stringp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Flocate_file_internal` (`src/lread.c:1603`) searches through
/// `openp`.  `openp` (`src/lread.c:1779`) checks STR with
/// `CHECK_STRING`, so a nil FILENAME signals `stringp`.
#[test]
fn oracle_locate_file_internal_nil_signals_stringp() {
    let form = r#"(condition-case err (locate-file-internal nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument stringp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls_symmetric` (`src/gnutls.c:2497-2500`) wraps a buffer or
/// string KEY as a list and then `CHECK_CONS`.  `nil` therefore signals
/// `consp` before the cipher is resolved.
#[test]
fn oracle_gnutls_symmetric_encrypt_nil_signals_consp() {
    let form = r#"(condition-case err (gnutls-symmetric-encrypt nil nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument consp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_symmetric_decrypt` (`src/gnutls.c:2694`) uses the same
/// `gnutls_symmetric` KEY check, so a nil KEY signals `consp`.
#[test]
fn oracle_gnutls_symmetric_decrypt_nil_signals_consp() {
    let form = r#"(condition-case err (gnutls-symmetric-decrypt nil nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument consp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Finternal_lisp_face_empty_p` (`src/xfaces.c:4563-4564`) resolves
/// FACE through `lface_from_face_name`.  An unknown face signals
/// `Invalid face` (`src/xfaces.c:2070-2071`).  `signal_error` treats nil
/// as a proper list, so the attested oracle printed `(error "Invalid face")`.
#[test]
fn oracle_internal_lisp_face_empty_p_nil_signals_invalid_face() {
    let form = r#"(condition-case err (internal-lisp-face-empty-p nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid face\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fcolor_distance` (`src/xfaces.c:4807-4814`) rejects a COLOR1
/// that is neither an RGB list nor a defined color string.
/// `signal_error` (`src/eval.c:2107-2110`) treats nil as a proper list,
/// so the attested oracle printed `(error "Invalid color")`.
#[test]
fn oracle_color_distance_nil_signals_invalid_color() {
    let form = r#"(condition-case err (color-distance nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid color\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftty__output_buffer_size` (`src/term.c:2634-2637`) decodes TTY
/// with `decode_tty_terminal`.  On this attested batch `-Q` run the
/// selected frame is not a tty terminal, so the function signals
/// `Not a tty terminal`.
#[test]
fn oracle_tty_output_buffer_size_nil_signals_not_a_tty_terminal() {
    let form = r#"(condition-case err (tty--output-buffer-size nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Not a tty terminal\")""#]];
    assert_oracle_parity_expect(form, expect);
}
