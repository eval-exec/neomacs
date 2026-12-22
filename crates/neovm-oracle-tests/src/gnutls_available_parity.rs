//! GNU Emacs 31.1 parity for `gnutls-available-p`.
//!
//! Source contract (`src/gnutls.c:2949-2998`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! with GnuTLS 3 and AEAD support, the capability list includes `gnutls`,
//! `gnutls3`, `ciphers`, `AEAD-ciphers`, `macs`, and `digests`.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_gnutls_available_p_includes_aead_ciphers() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(let ((caps (gnutls-available-p)))
  (mapcar (lambda (cap) (and (memq cap caps) t))
          '(gnutls gnutls3 ciphers AEAD-ciphers macs digests)))"#;

    let expect = expect_test::expect![[r#""OK (t t t t t t)""#]];
    assert_oracle_parity_expect(form, expect);
}
