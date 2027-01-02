//! GNU Emacs 31.1 parity for Round 6 runtime behavioral divergences.
//!
//! Round 6 first probed buffer/marker/overlay/text-property/undo and
//! syntax/regex/search forms; those matched GNU on the tested baselines.
//! The cases below call GnuTLS or SQLite functions on concrete inputs.
//! The checked-in expectations are GNU's printed results from the attested
//! linux-gtk3 oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `gnutls-macs` records the library MAC identifier
/// (`src/gnutls.c:2706-2728`).  For `SHA1` that identifier is 3.
#[test]
fn oracle_gnutls_macs_sha1_algorithm_id() {
    let form = r#"(plist-get (cdr (assq 'SHA1 (gnutls-macs))) :mac-algorithm-id)"#;
    let expect = expect_test::expect![[r#""OK 3""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-digests` records the library digest identifier
/// (`src/gnutls.c:2746-2758`).  For `SHA1` that identifier is 3.
#[test]
fn oracle_gnutls_digests_sha1_algorithm_id() {
    let form = r#"(plist-get (cdr (assq 'SHA1 (gnutls-digests))) :digest-algorithm-id)"#;
    let expect = expect_test::expect![[r#""OK 3""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-hash-digest` computes `GOSTR341194` of the input bytes
/// (`src/gnutls.c:2865-2896`).
#[test]
fn oracle_gnutls_hash_digest_gostr341194_of_abc() {
    let form = r#"(condition-case err
         (mapconcat (lambda (byte) (format "%02x" byte))
                    (gnutls-hash-digest 'GOSTR341194 "abc")
                    "")
       (error err))"#;
    let expect = expect_test::expect![[
        r#""OK \"b285056dbf18d7392d7677369524dd14747459ed8143997e163b2986f92fd42c\"""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-hash-mac` computes `AES-CMAC-128` when the library provides
/// that MAC (`src/gnutls.c:2766-2781`).
#[test]
fn oracle_gnutls_hash_mac_aes_cmac_128_of_abc() {
    let form = r#"(condition-case err
         (mapconcat (lambda (byte) (format "%02x" byte))
                    (gnutls-hash-mac 'AES-CMAC-128 (make-string 16 ?k) "abc")
                    "")
       (error err))"#;
    let expect = expect_test::expect![[r#""OK \"0aa5c349b8acb2d448ae3691f1e0f492\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-symmetric-encrypt` looks up the cipher and then checks the
/// IV length (`src/gnutls.c:2645`, `src/gnutls.c:2567-2572`).
/// `CAMELLIA-128-GCM` requires a 12-byte IV.
#[test]
fn oracle_gnutls_symmetric_encrypt_camellia_128_gcm_rejects_short_iv() {
    let form = r#"(condition-case err
         (gnutls-symmetric-encrypt 'CAMELLIA-128-GCM
                                   (make-string 16 ?k)
                                   (make-string 16 ?a)
                                   (make-string 16 ?b))
       (error err))"#;
    let expect = expect_test::expect![[
        r#""OK (error \"GnuTLS cipher CAMELLIA-128-GCM/encrypt IV length 16 is not equal to the required 12\")""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-available-p` adds every GnuTLS extension name with id
/// below 100 (`src/gnutls.c:2996-3006`), including `Server Name Indication`.
#[test]
fn oracle_gnutls_available_p_includes_server_name_indication() {
    let form = r#"(and (memq 'Server\ Name\ Indication (gnutls-available-p)) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `sqlite-execute` runs the SQL on an open database and returns the
/// selected rows (`src/sqlite.c:493-550`).
#[test]
fn oracle_sqlite_execute_reports_default_pragma_foreign_keys() {
    let form = r#"(let ((db (sqlite-open)))
         (unwind-protect
             (sqlite-execute db "pragma foreign_keys")
           (sqlite-close db)))"#;
    let expect = expect_test::expect![[r#""OK ((0))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `sqlite-execute` reports whether the linked SQLite library was
/// built with `ENABLE_STAT4` (`src/sqlite.c:493-550`).
#[test]
fn oracle_sqlite_execute_reports_enable_stat4() {
    let form = r#"(let ((db (sqlite-open)))
         (unwind-protect
             (sqlite-execute db "select sqlite_compileoption_used('ENABLE_STAT4')")
           (sqlite-close db)))"#;
    let expect = expect_test::expect![[r#""OK ((0))""#]];
    assert_oracle_parity_expect(form, expect);
}
