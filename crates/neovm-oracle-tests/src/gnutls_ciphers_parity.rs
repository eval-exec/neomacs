//! GNU Emacs 31.1 parity for `gnutls-ciphers` and AEAD symmetric encryption.
//!
//! Source contract (`src/gnutls.c:2358-2488`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! `Fgnutls_ciphers` returns an alist of cipher plists with exact metadata
//! (`:cipher-id`, `:type`, `:cipher-aead-capable`, `:cipher-tagsize`,
//! `:cipher-blocksize`, `:cipher-keysize`, `:cipher-ivsize`), and
//! `gnutls-symmetric-encrypt`/`gnutls-symmetric-decrypt` support AEAD ciphers
//! with optional authenticated data.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_gnutls_ciphers_lists_library_algorithms_and_aead_round_trips() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(let* ((ciphers (gnutls-ciphers))
       (meta (mapcar (lambda (c) (assq c ciphers))
                     '(AES-128-CBC AES-192-CBC AES-256-CBC
                       AES-128-GCM AES-256-GCM CHACHA20-POLY1305)))
       (key16 "0123456789abcdef")
       (key32 "0123456789abcdef0123456789abcdef")
       (iv12 "123456789012")
       (aad "header-auth")
       (msg "hello aead!")
       (wiped-key (copy-sequence key16))
       (enc128 (gnutls-symmetric-encrypt 'AES-128-GCM wiped-key iv12 msg aad))
       (dec128 (gnutls-symmetric-decrypt 'AES-128-GCM (copy-sequence key16) (cadr enc128) (car enc128) aad))
       (enc256 (gnutls-symmetric-encrypt 'AES-256-GCM (copy-sequence key32) iv12 msg aad))
       (dec256 (gnutls-symmetric-decrypt 'AES-256-GCM (copy-sequence key32) (cadr enc256) (car enc256) aad))
       (enccha (gnutls-symmetric-encrypt 'CHACHA20-POLY1305 (copy-sequence key32) iv12 msg aad))
       (deccha (gnutls-symmetric-decrypt 'CHACHA20-POLY1305 (copy-sequence key32) (cadr enccha) (car enccha) aad))
       (cbc-ignores-aad (length (car (gnutls-symmetric-encrypt 'AES-128-CBC (copy-sequence key16) "0000000000000000" "0123456789abcdef" "ignored-aad"))))
       (bad-aad (condition-case _
                    (progn
                      (gnutls-symmetric-decrypt 'AES-128-GCM (copy-sequence key16) iv12 (car enc128) "wrong")
                      nil)
                  (error t))))
  (list meta
        (equal wiped-key (make-string 16 0))
        (equal (car dec128) msg)
        (equal (car dec256) msg)
        (equal (car deccha) msg)
        (= (length (car enc128)) (+ (length msg) 16))
        (= cbc-ignores-aad 16)
        bad-aad))"#;

    let expect = expect_test::expect![[
        r#""OK (((AES-128-CBC :cipher-id 4 :type gnutls-symmetric-cipher :cipher-aead-capable nil :cipher-tagsize 0 :cipher-blocksize 16 :cipher-keysize 16 :cipher-ivsize 16) (AES-192-CBC :cipher-id 9 :type gnutls-symmetric-cipher :cipher-aead-capable nil :cipher-tagsize 0 :cipher-blocksize 16 :cipher-keysize 24 :cipher-ivsize 16) (AES-256-CBC :cipher-id 5 :type gnutls-symmetric-cipher :cipher-aead-capable nil :cipher-tagsize 0 :cipher-blocksize 16 :cipher-keysize 32 :cipher-ivsize 16) (AES-128-GCM :cipher-id 10 :type gnutls-symmetric-cipher :cipher-aead-capable t :cipher-tagsize 16 :cipher-blocksize 16 :cipher-keysize 16 :cipher-ivsize 12) (AES-256-GCM :cipher-id 11 :type gnutls-symmetric-cipher :cipher-aead-capable t :cipher-tagsize 16 :cipher-blocksize 16 :cipher-keysize 32 :cipher-ivsize 12) (CHACHA20-POLY1305 :cipher-id 23 :type gnutls-symmetric-cipher :cipher-aead-capable t :cipher-tagsize 16 :cipher-blocksize 64 :cipher-keysize 32 :cipher-ivsize 12)) t t t t t t t)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
