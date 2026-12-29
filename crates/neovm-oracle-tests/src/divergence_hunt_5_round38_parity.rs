//! GNU Emacs 31.1 parity for runtime divergences, round 38.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `json_parse_number` (`src/json.c:1336-1341`) reads the byte after
/// `E` with `json_input_get` (`src/json.c:941-945`).  At end of input
/// that call signals `json-end-of-file` (`src/json.c:935-936`).
#[test]
fn oracle_json_parse_string_trailing_E_signals_end_of_file() {
    let form = r#"(condition-case err
    (json-parse-string "1E")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (json-end-of-file 1 nil 2)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_digests` (`src/gnutls.c:2753-2754`) stores the GnuTLS
/// digest enum as `:digest-algorithm-id`.  On the attested linux-gtk3
/// oracle, `SHA1` reports id 3.
#[test]
fn oracle_gnutls_sha1_digest_algorithm_id_is_three() {
    let form = r#"(plist-get (cdr (assq 'SHA1 (gnutls-digests))) :digest-algorithm-id)"#;
    let expect = expect_test::expect![[r#""OK 3""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_macs` (`src/gnutls.c:2718-2719`) stores the GnuTLS MAC
/// enum as `:mac-algorithm-id`.  On the attested linux-gtk3 oracle,
/// `SHA256` reports id 6.
#[test]
fn oracle_gnutls_sha256_mac_algorithm_id_is_six() {
    let form = r#"(plist-get (cdr (assq 'SHA256 (gnutls-macs))) :mac-algorithm-id)"#;
    let expect = expect_test::expect![[r#""OK 6""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_digests` (`src/gnutls.c:2753-2754`) stores the GnuTLS
/// digest enum as `:digest-algorithm-id`.  On the attested linux-gtk3
/// oracle, `SHA512` reports id 8.
#[test]
fn oracle_gnutls_sha512_digest_algorithm_id_is_eight() {
    let form = r#"(plist-get (cdr (assq 'SHA512 (gnutls-digests))) :digest-algorithm-id)"#;
    let expect = expect_test::expect![[r#""OK 8""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_macs` (`src/gnutls.c:2697-2734`) walks
/// `gnutls_mac_list`.  The attested linux-gtk3 GnuTLS lists `MD5` with
/// MAC id 2.
#[test]
fn oracle_gnutls_macs_md5_plist() {
    let form = r#"(assq 'MD5 (gnutls-macs))"#;
    let expect = expect_test::expect![[
        r#""OK (MD5 :mac-algorithm-id 2 :type gnutls-mac-algorithm :mac-algorithm-length 16 :mac-algorithm-keysize 16 :mac-algorithm-noncesize 0)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_digests` (`src/gnutls.c:2736-2764`) walks
/// `gnutls_digest_list`.  The attested linux-gtk3 GnuTLS lists `MD5`
/// with digest id 2.
#[test]
fn oracle_gnutls_digests_md5_plist() {
    let form = r#"(assq 'MD5 (gnutls-digests))"#;
    let expect = expect_test::expect![[
        r#""OK (MD5 :digest-algorithm-id 2 :type gnutls-digest-algorithm :digest-algorithm-length 16)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_available_p` (`src/gnutls.c:2949-3004`) returns the
/// capability and extension names.  On this attested GnuTLS that list
/// has 29 entries.
#[test]
fn oracle_gnutls_available_p_length_is_29() {
    let form = r#"(length (gnutls-available-p))"#;
    let expect = expect_test::expect![[r#""OK 29""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_digests` (`src/gnutls.c:2736-2764`) builds the alist
/// with `Fcons`, so the names appear in reverse `gnutls_digest_list`
/// order.
#[test]
fn oracle_gnutls_digests_names_follow_library_order() {
    let form = r#"(mapcar (lambda (c) (car c)) (gnutls-digests))"#;
    let expect = expect_test::expect![[
        r#""OK (STREEBOG-512 STREEBOG-256 GOSTR341194 MD5 SHA224 SHA512 SHA384 SHA256 SHA1)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
