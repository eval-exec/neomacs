//! Oracle parity tests for coding-system primitives.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

use crate::common::{assert_err_kind, assert_ok_eq, eval_oracle_and_neovm};

#[test]
fn oracle_prop_coding_system_basics() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = "(list (coding-system-p 'utf-8-unix) (coding-system-p 'utf-8) (coding-system-base 'utf-8-unix) (coding-system-eol-type 'utf-8-unix) (check-coding-system 'utf-8-unix))";
    let expect = expect_test::expect![[r#""OK (t t utf-8 0 utf-8-unix)""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("(t t utf-8 0 utf-8-unix)", &oracle, &neovm);
}

#[test]
fn oracle_prop_check_coding_system_wrong_type_error() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""ERR (wrong-type-argument symbolp 1)""#]];
    let (oracle, neovm) =
        crate::common::eval_oracle_and_neovm_expect("(check-coding-system 1)", expect);
    assert_err_kind(&oracle, &neovm, "wrong-type-argument");
}

#[test]
fn oracle_prop_coding_system_unknown_symbol_error() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""ERR (coding-system-error neovm-no-such-coding)""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect(
        "(coding-system-base 'neovm-no-such-coding)",
        expect,
    );
    assert_err_kind(&oracle, &neovm, "coding-system-error");
}

#[test]
fn oracle_prop_big5_invalid_bytes_and_charset_maps() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // GNU decode_coding_big5 rejects trailing bytes in 0x7F..=0xA0 and emits
    // one eight-bit raw byte at a time; decode_coding_charset (Big5-HKSCS)
    // decodes those codes through its own charset map; invalid bytes round-trip.
    let form = r#"(let* ((bad (unibyte-string #x41 #x80 #x81 #xFE #xFF #x42))
        (b (decode-coding-string bad 'big5-unix))
        (t1 (decode-coding-string (unibyte-string #xA1 #x7F) 'big5-unix))
        (h1 (decode-coding-string (unibyte-string #xA1 #x7F) 'big5-hkscs-unix))
        (plain87 (decode-coding-string (unibyte-string #x87 #x40) 'big5-unix))
        (hfe80 (decode-coding-string (unibyte-string #xFE #x80) 'big5-hkscs-unix)))
  (list
   (append b nil)
   (mapcar #'char-charset (append b nil))
   (append (encode-coding-string b 'big5-unix) nil)
   (append t1 nil)
   (mapcar #'char-charset (append t1 nil))
   (append h1 nil)
   (mapcar #'char-charset (append h1 nil))
   (append plain87 nil)
   (append hfe80 nil)
   (mapcar #'char-charset (append hfe80 nil))
   (append (encode-coding-string hfe80 'big5-hkscs-unix) nil)))"#;
    let expect = expect_test::expect![[
        r#""OK ((65 4194176 4194177 4194302 4194303 66) (ascii eight-bit eight-bit eight-bit eight-bit ascii) (65 128 129 254 255 66) (4194209 127) (eight-bit ascii) (2605655) (big5-hkscs) (4194183 64) (2623419) (big5-hkscs) (254 128))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
