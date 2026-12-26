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
        context: PrinterContext::Standalone(None),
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
