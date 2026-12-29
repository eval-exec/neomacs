//! GNU Emacs 31.1 parity for runtime divergences, round 37.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `json_parse_number` (`src/json.c:1336-1341`) reads the byte after
/// `e` with `json_input_get` (`src/json.c:941-945`).  At end of input
/// that call signals `json-end-of-file` (`src/json.c:935-936`).
#[test]
fn oracle_json_parse_string_trailing_e_signals_end_of_file() {
    let form = r#"(condition-case err
    (json-parse-string "1e")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (json-end-of-file 1 nil 2)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `json_parse_number` (`src/json.c:1343-1346`) consumes a `-` after
/// `e`, then `json_input_get` (`src/json.c:941-945`) for the exponent
/// digit.  End of input signals `json-end-of-file` (`src/json.c:935-936`).
#[test]
fn oracle_json_parse_string_trailing_e_minus_signals_end_of_file() {
    let form = r#"(condition-case err
    (json-parse-string "1e-")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (json-end-of-file 1 nil 3)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `print_object` (`src/print.c:2103-2106`) prints a compiled
/// Tree-sitter query as `#<treesit-compiled-query>`.
#[test]
fn oracle_treesit_query_compile_prints_compiled_query() {
    let form = r#"(prin1-to-string (treesit-query-compile 'json "x"))"#;
    let expect = expect_test::expect![[r##""OK \"#<treesit-compiled-query>\"""##]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fzlib_decompress_region` (`src/decompress.c:318-321`) reports
/// zero unused bytes when ALLOW-PARTIAL is non-nil and a two-byte gzip
/// magic prefix consumes the whole region without reaching
/// `Z_STREAM_END`.
#[test]
fn oracle_zlib_decompress_region_two_byte_gzip_partial_returns_zero() {
    let form = r#"(with-temp-buffer
  (set-buffer-multibyte nil)
  (insert (unibyte-string 31 139))
  (list (zlib-decompress-region (point-min) (point-max) t)
        (equal (buffer-string) "")))"#;
    let expect = expect_test::expect![[r#""OK (0 t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The same ALLOW-PARTIAL unused-byte rule applies to a two-byte zlib
/// header prefix.
#[test]
fn oracle_zlib_decompress_region_two_byte_zlib_partial_returns_zero() {
    let form = r#"(with-temp-buffer
  (set-buffer-multibyte nil)
  (insert (unibyte-string 120 156))
  (list (zlib-decompress-region (point-min) (point-max) t)
        (equal (buffer-string) "")))"#;
    let expect = expect_test::expect![[r#""OK (0 t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_macs` (`src/gnutls.c:2697-2734`) walks
/// `gnutls_mac_list`.  On this attested GnuTLS the alist has 20
/// entries.
#[test]
fn oracle_gnutls_macs_length_is_20() {
    let form = r#"(length (gnutls-macs))"#;
    let expect = expect_test::expect![[r#""OK 20""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_digests` (`src/gnutls.c:2736-2764`) walks
/// `gnutls_digest_list`.  On this attested GnuTLS the alist has 9
/// entries.
#[test]
fn oracle_gnutls_digests_length_is_9() {
    let form = r#"(length (gnutls-digests))"#;
    let expect = expect_test::expect![[r#""OK 9""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_macs` (`src/gnutls.c:2718-2719`) stores the GnuTLS MAC
/// enum as `:mac-algorithm-id`.  On the attested linux-gtk3 oracle,
/// `SHA1` reports id 3.
#[test]
fn oracle_gnutls_sha1_mac_algorithm_id_is_three() {
    let form = r#"(plist-get (cdr (assq 'SHA1 (gnutls-macs))) :mac-algorithm-id)"#;
    let expect = expect_test::expect![[r#""OK 3""#]];
    assert_oracle_parity_expect(form, expect);
}
