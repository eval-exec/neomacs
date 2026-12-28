//! GNU Emacs 31.1 parity for valid-input divergences.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fgnutls_available_p` (`src/gnutls.c:2949-3004`) appends every
/// GnuTLS extension name from `gnutls_ext_get_name`, including
/// `Key Share`.
#[test]
fn oracle_gnutls_available_p_includes_key_share() {
    let form = r#"(and (memq 'Key\ Share (gnutls-available-p)) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_macs` (`src/gnutls.c:2697-2734`) walks
/// `gnutls_mac_list`.  The attested linux-gtk3 oracle includes `MD5`.
#[test]
fn oracle_gnutls_macs_includes_md5() {
    let form = r#"(and (assq 'MD5 (gnutls-macs)) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_digests` (`src/gnutls.c:2736`) walks
/// `gnutls_digest_list`.  The attested linux-gtk3 oracle includes `MD5`.
#[test]
fn oracle_gnutls_digests_includes_md5() {
    let form = r#"(and (assq 'MD5 (gnutls-digests)) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_ciphers` (`src/gnutls.c:2358-2376`) walks
/// `gnutls_cipher_list`.  The attested linux-gtk3 oracle includes
/// `CAMELLIA-128-CBC`.
#[test]
fn oracle_gnutls_ciphers_includes_camellia_128_cbc() {
    let form = r#"(and (assq 'CAMELLIA-128-CBC (gnutls-ciphers)) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdbus_message_internal` (`src/dbusbind.c:1318-1319`) is
/// `MANY` with a minimum of 4 arguments.
#[test]
fn oracle_dbus_message_internal_arity_is_four_to_many() {
    let form = r#"(subr-arity (symbol-function 'dbus-message-internal))"#;
    let expect = expect_test::expect![[r#""OK (4 . many)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdebugger_trap` (`src/eval.c:3133`) is an interactive
/// primitive whose interactive spec is the empty string.
#[test]
fn oracle_debugger_trap_is_interactive() {
    let form = r#"(interactive-form 'debugger-trap)"#;
    let expect = expect_test::expect![[r#""OK (interactive \"\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Freplace_region_contents` (`src/editfns.c:1928-1932`) is an
/// interactive primitive that reads a source buffer.
#[test]
fn oracle_replace_region_contents_is_interactive() {
    let form = r#"(interactive-form 'replace-region-contents)"#;
    let expect = expect_test::expect![[
        r#""OK (interactive (list (if (use-region-p) (region-beginning) (point-min)) (if (use-region-p) (region-end) (point-max)) (get-buffer (read-buffer-to-switch \"Source buffer: \"))))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_digests` (`src/gnutls.c:2753-2754`) stores the GnuTLS
/// digest enum as `:digest-algorithm-id`.  On the attested linux-gtk3
/// oracle, `SHA256` reports id 6.
#[test]
fn oracle_gnutls_sha256_digest_algorithm_id_is_six() {
    let form = r#"(plist-get (cdr (assq 'SHA256 (gnutls-digests))) :digest-algorithm-id)"#;
    let expect = expect_test::expect![[r#""OK 6""#]];
    assert_oracle_parity_expect(form, expect);
}
