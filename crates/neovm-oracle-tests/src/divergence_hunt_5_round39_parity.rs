//! GNU Emacs 31.1 parity for runtime divergences, round 39.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `json_parse_number` (`src/json.c:1343-1346`) consumes a `-` after
/// `E`, then `json_input_get` (`src/json.c:941-945`) for the exponent
/// digit.  End of input signals `json-end-of-file` (`src/json.c:935-936`).
#[test]
fn oracle_json_parse_string_trailing_E_minus_signals_end_of_file() {
    let form = r#"(condition-case err
    (json-parse-string "1E-")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (json-end-of-file 1 nil 3)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `json_parse_number` (`src/json.c:1336-1341`) reads the byte after
/// `e` in `"-1e"` with `json_input_get`.  End of input signals
/// `json-end-of-file`.
#[test]
fn oracle_json_parse_string_negative_trailing_e_signals_end_of_file() {
    let form = r#"(condition-case err
    (json-parse-string "-1e")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (json-end-of-file 1 nil 3)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The same exponent end-of-file rule applies to `"1.0e"`.
#[test]
fn oracle_json_parse_string_fraction_trailing_e_signals_end_of_file() {
    let form = r#"(condition-case err
    (json-parse-string "1.0e")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (json-end-of-file 1 nil 4)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_macs` (`src/gnutls.c:2697-2734`) builds the alist with
/// `Fcons`, so the names appear in reverse `gnutls_mac_list` order.
#[test]
fn oracle_gnutls_macs_names_follow_library_order() {
    let form = r#"(mapcar (lambda (c) (car c)) (gnutls-macs))"#;
    let expect = expect_test::expect![[
        r#""OK (OMAC-KUZNYECHIK OMAC-MAGMA GOST28147-TC26Z-IMIT AES-GMAC-256 AES-GMAC-192 AES-GMAC-128 AES-CMAC-256 AES-CMAC-128 STREEBOG-512 STREEBOG-256 GOSTR341194 MD5 AEAD UMAC-128 UMAC-96 SHA224 SHA512 SHA384 SHA256 SHA1)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_available_p` (`src/gnutls.c:2997-3004`) prepends GnuTLS
/// extension names.  On this attested GnuTLS the first capability is
/// `Key Share`.
#[test]
fn oracle_gnutls_available_p_car_is_key_share() {
    let form = r#"(car (gnutls-available-p))"#;
    let expect = expect_test::expect![[r#""OK Key\\ Share""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_available_p` (`src/gnutls.c:2982-2986`) prepends
/// `ClientHello Padding` after `gnutls3`, so `memq` of `gnutls3`
/// includes that name.
#[test]
fn oracle_gnutls_available_p_gnutls3_tail_includes_clienthello_padding() {
    let form = r#"(memq 'gnutls3 (gnutls-available-p))"#;
    let expect = expect_test::expect![[r#""OK (gnutls3 ClientHello\\ Padding gnutls)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_error_string` (`src/gnutls.c:1047-1073`) returns
/// `emacs_gnutls_strerror` for an integer code.  Code `-50` is
/// `"The request is invalid."`.
#[test]
fn oracle_gnutls_error_string_minus_50_is_invalid_request() {
    let form = r#"(gnutls-error-string -50)"#;
    let expect = expect_test::expect![[r#""OK \"The request is invalid.\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fzlib_decompress_region` (`src/decompress.c:318-321`) reports
/// zero unused bytes when ALLOW-PARTIAL is non-nil and a one-byte gzip
/// prefix consumes the whole region without reaching `Z_STREAM_END`.
#[test]
fn oracle_zlib_decompress_region_one_byte_gzip_partial_returns_zero() {
    let form = r#"(with-temp-buffer
  (set-buffer-multibyte nil)
  (insert (unibyte-string 31))
  (list (zlib-decompress-region (point-min) (point-max) t)
        (equal (buffer-string) "")))"#;
    let expect = expect_test::expect![[r#""OK (0 t)""#]];
    assert_oracle_parity_expect(form, expect);
}
