//! GNU Emacs 31.1 parity for `gnutls-ciphers`.
//!
//! Source contract (`src/gnutls.c`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! `Fgnutls_ciphers` walks `gnutls_cipher_list` and returns one alist
//! entry per non-null cipher (`gnutls.c:2358-2370`). The attested
//! linux-gtk3 oracle reports 41 ciphers.
//!
//! Neomacs `CIPHER_ALGORITHMS` contains only `AES-256-CBC`
//! (`crates/neovm-core/src/emacs_core/commands/gnutls_entries/mod.rs:326-332`),
//! and `builtin_gnutls_ciphers` returns that table
//! (`gnutls_entries/mod.rs:34-41`).

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_gnutls_ciphers_lists_library_algorithms() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(list (length (gnutls-ciphers))
      (and (assq 'AES-256-CBC (gnutls-ciphers)) t)
      (and (assq 'AES-128-GCM (gnutls-ciphers)) t))"#;

    // GNU Emacs 31.1 lists the host GnuTLS cipher set, including AES-128-GCM.
    // Neomacs yields (1 t nil).
    let expect = expect_test::expect![[r#""OK (41 t t)""#]];
    assert_oracle_parity_expect(form, expect);
}
