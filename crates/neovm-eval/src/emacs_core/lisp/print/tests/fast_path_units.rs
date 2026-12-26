//! Unit tests for printer fast paths: SIMD ASCII string formatting, bulk UTF-8
//! scanning, stack-buffer decimal/hex formatting, O(1) 2-element list matching,
//! zero-copy UTF-8 conversion, and propertized-string cycle-depth guards.

use super::super::string_format::{bytes_into_lossy_string, format_lisp_string_bytes_inner_emacs};
use super::super::*;

#[test]
fn string_format_ascii_fast_path_and_escapes() {
    let default = PrintOptions::default();
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(b"", true, &default),
        b"\"\""
    );
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(b"hello world 123", true, &default),
        b"\"hello world 123\""
    );
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(br#"a"b\c\"d"#, true, &default),
        br#""a\"b\\c\\\"d""#
    );
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(b"line1\nline2\x0cline3", true, &default),
        b"\"line1\nline2\x0cline3\""
    );

    let escape_nl = PrintOptions {
        print_escape_newlines: true,
        ..default
    };
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(b"line1\nline2\x0cline3", true, &escape_nl),
        br#""line1\nline2\fline3""#
    );

    let escape_ctrl = PrintOptions {
        print_escape_control_characters: true,
        ..default
    };
    // \x01 followed by octal digit '0' must pad to 3 octal digits (\0010);
    // followed by non-octal '8' stays compact (\18); \x7f is always 3 digits.
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(b"a\x010b\x018c\x7fd", true, &escape_ctrl),
        br#""a\0010b\18c\177d""#
    );
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(b"a\x010b\x018c\x7fd", false, &escape_ctrl),
        br#""a\0010b\18c\177d""#
    );
}

#[test]
fn string_format_multibyte_utf8_byte8_and_hex_disambiguation() {
    let default = PrintOptions::default();

    // Canonical 2-byte, 3-byte (CJK), and 4-byte (emoji) UTF-8 sequences copy verbatim.
    let utf8 = "café 日本語 🚀 \"quoted\" \\slash";
    let expected = format!("\"{}\"", utf8.replace('\\', "\\\\").replace('"', "\\\""));
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(utf8.as_bytes(), true, &default),
        expected.as_bytes()
    );

    // Raw byte8 0x80 (C0 80) and 0xFF (C1 BF) in multibyte strings use octal escapes.
    let mut raw_multibyte = Vec::new();
    raw_multibyte.extend_from_slice(b"x");
    raw_multibyte.extend_from_slice(&[0xC0, 0x80]); // byte8 0x80 -> \200
    raw_multibyte.extend_from_slice(b"0");
    raw_multibyte.extend_from_slice(&[0xC1, 0xBF]); // byte8 0xFF -> \377
    raw_multibyte.extend_from_slice(b"z");
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(&raw_multibyte, true, &default),
        br#""x\2000\377z""#
    );

    // print-escape-multibyte emits 4+ lowercase hex digits without heap alloc and
    // inserts `\ ` before a following ASCII hex digit (but not before non-hex).
    let escape_mb = PrintOptions {
        print_escape_multibyte: true,
        ..default
    };
    assert_eq!(
        format_lisp_string_bytes_inner_emacs("éaéza🚀0🚀g".as_bytes(), true, &escape_mb),
        br#""\x00e9\ a\x00e9za\x1f680\ 0\x1f680g""#
    );

    // Unibyte high bytes: octal when print_escape_nonascii, raw byte8 encoding otherwise.
    let escape_nonascii = PrintOptions {
        print_escape_nonascii: true,
        ..default
    };
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(&[b'a', 0x80, b'0', 0xFF], false, &escape_nonascii),
        br#""a\2000\377""#
    );
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(&[b'a', 0x80, 0xFF], false, &default),
        vec![b'"', b'a', 0xC0, 0x80, 0xC1, 0xBF, b'"']
    );
}

#[test]
fn bytes_into_lossy_string_zero_copy_and_fallback() {
    assert_eq!(
        bytes_into_lossy_string(b"hello UTF-8 \xF0\x9F\x9A\x80".to_vec()),
        "hello UTF-8 🚀"
    );
    assert_eq!(
        bytes_into_lossy_string(vec![b'a', 0xFF, b'b']),
        "a\u{FFFD}b"
    );
}

#[test]
fn push_decimal_extremes() {
    for value in [i64::MIN, i64::MIN + 1, -1000, -1, 0, 1, 42, i64::MAX] {
        let mut out = Vec::new();
        push_i64_decimal(&mut out, value);
        assert_eq!(String::from_utf8(out).unwrap(), value.to_string());
    }
    for value in [0usize, 1, 9, 10, 999_999, usize::MAX] {
        let mut out = Vec::new();
        push_usize_decimal(&mut out, value);
        assert_eq!(String::from_utf8(out).unwrap(), value.to_string());
    }
}

#[test]
fn two_element_proper_list_classification() {
    let _harness = crate::test_utils::unit_harness();
    let a = Value::symbol("quote");
    let b = Value::fixnum(42);
    let c = Value::symbol("extra");

    assert_eq!(two_element_proper_list(&Value::NIL), None);
    assert_eq!(two_element_proper_list(&b), None);
    assert_eq!(two_element_proper_list(&Value::list(vec![a])), None);
    assert_eq!(two_element_proper_list(&Value::cons(a, b)), None);
    assert_eq!(
        two_element_proper_list(&Value::list(vec![a, b])),
        Some((a, b))
    );
    assert_eq!(two_element_proper_list(&Value::list(vec![a, b, c])), None);

    // Circular 2-element list has a non-nil second cdr, so it must be rejected.
    let tail = Value::cons(b, Value::NIL);
    let head = Value::cons(a, tail);
    tail.set_cdr(head);
    assert_eq!(two_element_proper_list(&head), None);
}

#[test]
fn propertized_string_depth_guard_restores_on_unwind() {
    let mut state = PrintState {
        options: PrintOptions::default(),
        circle: None,
        context: PrinterContext::Standalone(StandalonePrintEnv::default()),
        failure: None,
        settings_source: PrintSettingsSource::Globals,
        callback_number_table: CallbackNumberTable::Captured,
        depth: 0,
        _mutator: std::marker::PhantomData,
        default_print_stack: Vec::new(),
        propertized_string_depth: 2,
        object_stack: Vec::new(),
        world_sink_flushed: None,
        world_sink_touched: false,
        world_active: None,
        external_label_promotions: None,
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut guard = PrintPropertizedStringGuard::enter(&mut state);
        assert_eq!(guard.state().propertized_string_depth, 3);
        panic!("propertized string unwind");
    }));
    assert!(result.is_err());
    assert_eq!(state.propertized_string_depth, 2);
}

#[test]
fn self_referential_propertized_string_still_detects_cycle() {
    let _harness = crate::test_utils::unit_harness();
    let s = Value::string("hi");
    let plist = Value::list(vec![Value::symbol("self"), s]);
    neovm_value::value::set_string_text_properties_for_value(
        s,
        vec![neovm_value::value::StringTextPropertyRun {
            start: 0,
            end: 2,
            plist,
        }],
    );
    // Without print-circle, the back-reference inside the string's own property
    // plist must still print as `#0` even with the leaf-string fast path.
    assert_eq!(print_value(&s), "#(\"hi\" 0 2 (self #0))");
}

#[test]
fn streaming_float_formatter_matches_gnu_special_and_formatted_cases() {
    let _harness = crate::test_utils::unit_harness();
    for (val, expected) in [
        (0.0_f64, "0.0"),
        (-0.0_f64, "-0.0"),
        (1.0_f64, "1.0"),
        (3.125_f64, "3.125"),
        (1e-5_f64, "1e-05"),
        (1e20_f64, "1e+20"),
        (f64::INFINITY, "1.0e+INF"),
        (f64::NEG_INFINITY, "-1.0e+INF"),
        (f64::from_bits(0x7ff8_0000_0000_0000), "0.0e+NaN"),
        (f64::from_bits(0xfff8_0000_0000_0000), "-0.0e+NaN"),
        (f64::MIN_POSITIVE / 2.0, "1.1125369292536007e-308"),
    ] {
        let mut out = Vec::new();
        write_float_with_output_format(val, None, &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), expected);
        assert_eq!(neovm_value::strings_core::format_float(val), expected);
    }

    for (fmt, val, expected) in [
        ("%.2f", 3.5_f64, "3.50"),
        ("%.0f", 3.0_f64, "3"),
        ("%.2e", 12.5_f64, "1.25e+01"),
        ("%.4g", 100.0_f64, "100.0"),
    ] {
        let fmt_val = Value::string(fmt);
        let mut out = Vec::new();
        write_float_with_output_format(val, Some(fmt_val), &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), expected);
    }
}

#[test]
fn simd_utf8_string_fast_path_preserves_multibyte_and_rejects_raw_byte8() {
    let default = PrintOptions::default();
    // Valid UTF-8 takes the SIMD memchr2 path; quotes and backslashes still escape.
    let utf8 = "αβγ 日本語 🚀 \"q\" \\s end";
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(utf8.as_bytes(), true, &default),
        "\"αβγ 日本語 🚀 \\\"q\\\" \\\\s end\"".as_bytes()
    );
    // Raw byte8 (C0 80) fails UTF-8 validation and falls back to octal escaping.
    let mut mixed = b"abc".to_vec();
    mixed.extend_from_slice(&[0xC0, 0x80]);
    mixed.extend_from_slice(b"def");
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(&mixed, true, &default),
        br#""abc\200def""#
    );
}

#[test]
fn string_format_extended_emacs_chars_and_noncanonical_boundaries() {
    let default = PrintOptions::default();
    let escape_mb = PrintOptions {
        print_escape_multibyte: true,
        ..default
    };

    // Surrogate-range Emacs char U+D800 (ED A0 80) -> canonical_non_byte8_utf8_len copy path.
    let surrogate = [0xED, 0xA0, 0x80];
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(&surrogate, true, &default),
        vec![b'"', 0xED, 0xA0, 0x80, b'"']
    );
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(&surrogate, true, &escape_mb),
        br#""\xd800""#
    );

    // 4-byte Emacs characters above Unicode: 0x110000 (F4 90 80 80) and 0x1FFFFF (F7 BF BF BF).
    let above_unicode = [0xF4, 0x90, 0x80, 0x80, 0xF7, 0xBF, 0xBF, 0xBF];
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(&above_unicode, true, &default),
        vec![b'"', 0xF4, 0x90, 0x80, 0x80, 0xF7, 0xBF, 0xBF, 0xBF, b'"']
    );
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(&above_unicode, true, &escape_mb),
        br#""\x110000\x1fffff""#
    );

    // 5-byte extended Emacs characters: 0x200000 (F8 88 80 80 80) and MAX_5_BYTE_CHAR 0x3FFF7F.
    let mut five_byte = Vec::new();
    let mut buf = [0u8; neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH];
    let n1 = neovm_value::emacs_char::char_string(0x20_0000, &mut buf);
    five_byte.extend_from_slice(&buf[..n1]);
    let n2 =
        neovm_value::emacs_char::char_string(neovm_value::emacs_char::MAX_5_BYTE_CHAR, &mut buf);
    five_byte.extend_from_slice(&buf[..n2]);
    let mut expected_five = vec![b'"'];
    expected_five.extend_from_slice(&five_byte);
    expected_five.push(b'"');
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(&five_byte, true, &default),
        expected_five
    );
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(&five_byte, true, &escape_mb),
        br#""\x200000\x3fff7f""#
    );

    // Overlong 3-byte sequences decoding to ASCII must still flow through
    // `write_multibyte_ascii_byte` so quotes, backslashes, newlines, control
    // characters, and hex-escape disambiguation escape identically to canonical ASCII.
    let escape_nl = PrintOptions {
        print_escape_newlines: true,
        ..default
    };
    let escape_ctrl = PrintOptions {
        print_escape_control_characters: true,
        ..default
    };
    // Overlong 3-byte U+0000 ([E0 80 80]): literal NUL without control escaping,
    // contextual octal \0000 before '0' with control escaping enabled.
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(&[0xE0, 0x80, 0x80], true, &default),
        vec![b'"', 0x00, b'"']
    );
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(&[0xE0, 0x80, 0x80, b'0'], true, &escape_ctrl),
        br#""\0000""#
    );
    // Overlong 3-byte '"' (0x22 = [E0 80 A2]) and '\' (0x5C = [E0 81 9C]).
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(&[0xE0, 0x80, 0xA2, 0xE0, 0x81, 0x9C], true, &default),
        br#""\"\\""#
    );
    // Overlong 3-byte '\n' (0x0A = [E0 80 8A]) and '\f' (0x0C = [E0 80 8C]).
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(
            &[0xE0, 0x80, 0x8A, 0xE0, 0x80, 0x8C],
            true,
            &escape_nl
        ),
        br#""\n\f""#
    );
    // Overlong 3-byte 'a' (0x61 = [E0 81 A1]) following a \xNNNN escape must
    // still insert `\ ` disambiguation.
    let mut hex_then_overlong_a = "é".as_bytes().to_vec();
    hex_then_overlong_a.extend_from_slice(&[0xE0, 0x81, 0xA1]);
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(&hex_then_overlong_a, true, &escape_mb),
        br#""\x00e9\ a""#
    );
    // Truncated [E2 82] and stray continuation [80] decode as raw byte8 octal escapes.
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(&[0xE2, 0x82, b'a'], true, &default),
        br#""\342\202a""#
    );
    assert_eq!(
        format_lisp_string_bytes_inner_emacs(&[0x80, b'0'], true, &escape_mb),
        br#""\2000""#
    );
}

#[test]
fn weak_key_hash_table_fast_leaf_key_stays_rooted_across_value_gc() {
    let form = r##"
(let ((ht (make-hash-table :test 'equal :weakness 'key)))
  (puthash (concat "ephemeral" "-key") (current-buffer) ht)
  (let ((print-unreadable-function
         (lambda (_obj _noescape)
           (garbage-collect)
           "CALLBACK")))
    (list (prin1-to-string ht) (hash-table-count ht))))
"##;
    assert_eq!(
        super::print_eval_one(form),
        "OK (\"#s(hash-table test equal weakness key data (\\\"ephemeral-key\\\" CALLBACK))\" 1)",
    );
}
