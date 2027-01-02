//! GNU Emacs 31.1 parity for Round 5 runtime behavioral divergences.
//!
//! Each case calls a function on concrete inputs.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `x-get-page-setup` returns an alist that includes `orientation`
/// (`src/xfns.c:9974-10001`).
#[test]
fn oracle_x_get_page_setup_returns_orientation() {
    let form = r#"(and (listp (x-get-page-setup))
         (assq 'orientation (x-get-page-setup))
         t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `x-print-frames-dialog` calls `decode-window-system-frame`, and a
/// batch frame signals `"Window system frame should be used"`
/// (`src/xfns.c:10020`, `src/frame.c:133-141`).
#[test]
fn oracle_x_print_frames_dialog_requires_window_system_frame() {
    let form = r#"(condition-case err
         (x-print-frames-dialog (selected-frame))
       (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-hash-mac` accepts a MAC name from `gnutls-macs` and returns
/// the unibyte MAC (`src/gnutls.c:2766-2781`).
#[test]
fn oracle_gnutls_hash_mac_md5_of_abc() {
    let form = r#"(condition-case err
         (mapconcat (lambda (byte) (format "%02x" byte))
                    (gnutls-hash-mac 'MD5 "key" "abc")
                    "")
       (error err))"#;
    let expect = expect_test::expect![[r#""OK \"d2fe98063f876b03193afb49b4979591\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-hash-mac` computes `STREEBOG-256` when the library provides
/// that MAC (`src/gnutls.c:2766-2781`).
#[test]
fn oracle_gnutls_hash_mac_streebog_256_of_abc() {
    let form = r#"(condition-case err
         (mapconcat (lambda (byte) (format "%02x" byte))
                    (gnutls-hash-mac 'STREEBOG-256 "key" "abc")
                    "")
       (error err))"#;
    let expect = expect_test::expect![[
        r#""OK \"a40a61fbcb28ae5c7d744e361461245e83c7fc86e853c87f7ff40efd9d18b72a\"""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-hash-digest` computes `STREEBOG-256` of the input bytes
/// (`src/gnutls.c:2865-2876`).
#[test]
fn oracle_gnutls_hash_digest_streebog_256_of_abc() {
    let form = r#"(condition-case err
         (mapconcat (lambda (byte) (format "%02x" byte))
                    (gnutls-hash-digest 'STREEBOG-256 "abc")
                    "")
       (error err))"#;
    let expect = expect_test::expect![[
        r#""OK \"4e2919cf137ed41ec4fb6270c61826cc4fffb660341e0af3688cd0626d23b481\"""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-symmetric-encrypt` looks up the cipher and then checks the
/// IV length (`src/gnutls.c:2645`, `src/gnutls.c:2569`).
/// `CAMELLIA-256-GCM` requires a 12-byte IV.
#[test]
fn oracle_gnutls_symmetric_encrypt_camellia_256_gcm_rejects_short_iv() {
    let form = r#"(condition-case err
         (gnutls-symmetric-encrypt 'CAMELLIA-256-GCM
                                   (make-string 32 ?k)
                                   (make-string 16 ?a)
                                   (make-string 16 ?b))
       (error err))"#;
    let expect = expect_test::expect![[
        r#""OK (error \"GnuTLS cipher CAMELLIA-256-GCM/encrypt IV length 16 is not equal to the required 12\")""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `sqlite-version` returns `sqlite3_libversion` (`src/sqlite.c:846-853`).
#[test]
fn oracle_sqlite_version_matches_linked_library() {
    let form = r#"(sqlite-version)"#;
    let expect = expect_test::expect![[r#""OK \"3.45.1\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `sqlite-execute` runs the SQL on an open database and returns the
/// selected rows (`src/sqlite.c:493-516`).
#[test]
fn oracle_sqlite_execute_reports_default_foreign_keys() {
    let form = r#"(let ((db (sqlite-open)))
         (unwind-protect
             (sqlite-execute db "select sqlite_compileoption_used('DEFAULT_FOREIGN_KEYS')")
           (sqlite-close db)))"#;
    let expect = expect_test::expect![[r#""OK ((0))""#]];
    assert_oracle_parity_expect(form, expect);
}
