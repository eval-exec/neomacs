//! GNU Emacs 31.1 parity for `gnutls-available-p`.
//!
//! Source contract (`src/gnutls.c`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! with GnuTLS 3, the capability list includes `gnutls`, `ciphers`,
//! `macs`, `digests`, and, when the library supports them, `AEAD-ciphers`
//! plus each named extension (`gnutls.c:2949-2998`).
//!
//! Neomacs returns a fixed five-symbol list
//! (`crates/neovm-system/src/emacs_core/system/tls/mod.rs:24-26`,
//! `crates/neovm-core/src/emacs_core/commands/gnutls_entries/mod.rs:24-31`)
//! and omits `AEAD-ciphers`.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_gnutls_available_p_includes_aead_ciphers() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(list (and (memq 'gnutls (gnutls-available-p)) t)
      (and (memq 'AEAD-ciphers (gnutls-available-p)) t))"#;

    // The attested linux-gtk3 oracle is built with GNUTLS and reports AEAD.
    // Neomacs yields (t nil).
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_expect(form, expect);
}
