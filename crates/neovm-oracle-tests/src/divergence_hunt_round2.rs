//! GNU Emacs 31.1 parity for Round 2 runtime behavioral divergences.
//!
//! Display-frontend and window-system menu cases were removed after the
//! Round 6 audit.  Remaining cases call a GnuTLS function on concrete
//! inputs.  The checked-in expectations are GNU's printed results from
//! the attested linux-gtk3 oracle at mirror commit
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `gnutls-ciphers` walks `gnutls_cipher_list` and interns each
/// library cipher name (`src/gnutls.c:2358-2376`).
#[test]
fn oracle_gnutls_ciphers_includes_camellia_256_gcm() {
    let form = r#"(and (assq 'CAMELLIA-256-GCM (gnutls-ciphers)) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-digests` walks `gnutls_digest_list` and interns each
/// library digest name (`src/gnutls.c:2736-2751`).
#[test]
fn oracle_gnutls_digests_includes_md5() {
    let form = r#"(and (assq 'MD5 (gnutls-digests)) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-digests` includes every digest returned by
/// `gnutls_digest_list` (`src/gnutls.c:2745-2751`).
#[test]
fn oracle_gnutls_digests_includes_streebog_512() {
    let form = r#"(and (assq 'STREEBOG-512 (gnutls-digests)) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-hash-digest` accepts a digest name from `gnutls-digests`
/// and returns the unibyte digest (`src/gnutls.c:2865-2893`).
#[test]
fn oracle_gnutls_hash_digest_md5_of_abc() {
    let form = r#"(condition-case err
    (let ((digest (gnutls-hash-digest 'MD5 "abc")))
      (mapconcat (lambda (byte) (format "%02x" byte)) digest ""))
  (error (car err)))"#;
    let expect = expect_test::expect![[r#""OK \"900150983cd24fb0d6963f7d28e17f72\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-available-p` adds every GnuTLS extension name with id
/// below 100 (`src/gnutls.c:2996-3006`).
#[test]
fn oracle_gnutls_available_p_includes_alpn() {
    let form = r#"(and (memq 'ALPN (gnutls-available-p)) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-available-p` records GnuTLS extension names, including
/// `Session Ticket` (`src/gnutls.c:2996-3006`).
#[test]
fn oracle_gnutls_available_p_includes_session_ticket() {
    let form = r#"(and (memq 'Session\ Ticket (gnutls-available-p)) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
