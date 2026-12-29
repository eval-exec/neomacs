//! GNU Emacs 31.1 parity for runtime divergences, round 36.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fcategory_docstring` (`src/category.c:126-135`) calls
/// `CHECK_CATEGORY`.  `CHECK_CATEGORY` (`src/category.h:64-65`) signals
/// `wrong-type-argument` with `categoryp` unless the value is in
/// `0x20..0x7E`.
#[test]
fn oracle_category_docstring_127_signals_categoryp() {
    let form = r#"(condition-case err
    (category-docstring ?\177)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument categoryp 127)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The same GNU category check rejects the integer `0`.
#[test]
fn oracle_category_docstring_zero_signals_categoryp() {
    let form = r#"(condition-case err
    (category-docstring 0)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument categoryp 0)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fmodify_category_entry` (`src/category.c:346`) also calls
/// `CHECK_CATEGORY`, so category `31` signals `categoryp`.
#[test]
fn oracle_modify_category_entry_category_31_signals_categoryp() {
    let form = r#"(condition-case err
    (modify-category-entry ?a 31)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument categoryp 31)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The same GNU category check rejects category `?\177`.
#[test]
fn oracle_modify_category_entry_category_127_signals_categoryp() {
    let form = r#"(condition-case err
    (modify-category-entry ?a ?\177)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument categoryp 127)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_ciphers` (`src/gnutls.c:2358-2399`) walks
/// `gnutls_cipher_list` and builds the alist with `Fcons`, so the first
/// element is the last library cipher.  On this attested GnuTLS that
/// cipher is `RC2-40`.
#[test]
fn oracle_gnutls_ciphers_car_is_rc2_40() {
    let form = r#"(car (gnutls-ciphers))"#;
    let expect = expect_test::expect![[
        r#""OK (RC2-40 :cipher-id 17 :type gnutls-symmetric-cipher :cipher-aead-capable nil :cipher-tagsize 0 :cipher-blocksize 8 :cipher-keysize 5 :cipher-ivsize 8)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// The same attested `gnutls_cipher_list` walk yields 41 cipher
/// descriptions after skipping `GNUTLS_CIPHER_NULL`
/// (`src/gnutls.c:2365-2373`).
#[test]
fn oracle_gnutls_ciphers_length_is_41() {
    let form = r#"(length (gnutls-ciphers))"#;
    let expect = expect_test::expect![[r#""OK 41""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_macs` (`src/gnutls.c:2697-2734`) likewise reverses
/// `gnutls_mac_list`.  On this attested GnuTLS the first MAC is
/// `OMAC-KUZNYECHIK`.
#[test]
fn oracle_gnutls_macs_car_is_omac_kuznyechik() {
    let form = r#"(car (gnutls-macs))"#;
    let expect = expect_test::expect![[
        r#""OK (OMAC-KUZNYECHIK :mac-algorithm-id 212 :type gnutls-mac-algorithm :mac-algorithm-length 16 :mac-algorithm-keysize 32 :mac-algorithm-noncesize 0)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_digests` (`src/gnutls.c:2736-2764`) reverses
/// `gnutls_digest_list`.  On this attested GnuTLS the first digest is
/// `STREEBOG-512`.
#[test]
fn oracle_gnutls_digests_car_is_streebog_512() {
    let form = r#"(car (gnutls-digests))"#;
    let expect = expect_test::expect![[
        r#""OK (STREEBOG-512 :digest-algorithm-id 17 :type gnutls-digest-algorithm :digest-algorithm-length 64)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
