use super::*;

// --- describe_int_key ---

#[test]
fn describe_int_key_plain_char() {
    crate::test_utils::init_test_tracing();
    assert_eq!(describe_int_key(65).unwrap(), b"A");
    assert_eq!(describe_int_key(120).unwrap(), b"x");
    assert_eq!(describe_int_key(48).unwrap(), b"0");
}

#[test]
fn describe_int_key_with_control() {
    crate::test_utils::init_test_tracing();
    // C-a: control bit + 'a' (97)
    let code = KEY_CHAR_CTRL | 97;
    let desc = describe_int_key(code).unwrap();
    assert_eq!(desc, b"C-a");
}

#[test]
fn describe_int_key_with_meta() {
    crate::test_utils::init_test_tracing();
    // M-x: meta bit + 'x' (120)
    let code = KEY_CHAR_META | 120;
    let desc = describe_int_key(code).unwrap();
    assert_eq!(desc, b"M-x");
}

#[test]
fn describe_int_key_with_combined_modifiers() {
    crate::test_utils::init_test_tracing();
    // C-M-S-x: control + meta + shift + 'x' (120)
    let code = KEY_CHAR_CTRL | KEY_CHAR_META | KEY_CHAR_SHIFT | 120;
    let desc = describe_int_key(code).unwrap();
    assert_eq!(desc, b"C-M-S-x");
}

#[test]
fn describe_int_key_named_chars() {
    crate::test_utils::init_test_tracing();
    assert_eq!(describe_int_key(9).unwrap(), b"TAB");
    assert_eq!(describe_int_key(13).unwrap(), b"RET");
    assert_eq!(describe_int_key(27).unwrap(), b"ESC");
    assert_eq!(describe_int_key(32).unwrap(), b"SPC");
    assert_eq!(describe_int_key(127).unwrap(), b"DEL");
}

#[test]
fn describe_int_key_control_named() {
    crate::test_utils::init_test_tracing();
    // C-TAB
    let code = KEY_CHAR_CTRL | 9;
    assert_eq!(describe_int_key(code).unwrap(), b"C-TAB");
    // C-RET
    let code = KEY_CHAR_CTRL | 13;
    assert_eq!(describe_int_key(code).unwrap(), b"C-RET");
}

#[test]
fn describe_int_key_meta_tab_uses_control_notation() {
    crate::test_utils::init_test_tracing();
    // M-TAB → C-M-i (Emacs renders M-TAB through control notation)
    let code = KEY_CHAR_META | 9;
    let desc = describe_int_key(code).unwrap();
    assert_eq!(desc, b"C-M-i");
}

// --- describe_single_key_value ---

#[test]
fn describe_single_key_value_symbol() {
    crate::test_utils::init_test_tracing();
    let val = Value::symbol("left");
    assert_eq!(
        describe_single_key_value(&val, false, crate::tagged::value::SymbolMode::Bare).unwrap(),
        b"<left>"
    );
    assert_eq!(
        describe_single_key_value(&val, true, crate::tagged::value::SymbolMode::Bare).unwrap(),
        b"left"
    );
}

#[test]
fn describe_single_key_value_string() {
    crate::test_utils::init_test_tracing();
    let val = Value::string("a");
    assert_eq!(
        describe_single_key_value(&val, false, crate::tagged::value::SymbolMode::Bare).unwrap(),
        b"a"
    );
}

// --- key_sequence_values ---

#[test]
fn key_sequence_values_string() {
    crate::test_utils::init_test_tracing();
    let val = Value::string("abc");
    let keys = key_sequence_values(&val, crate::tagged::value::SymbolMode::Bare).unwrap();
    assert_eq!(keys.len(), 3);
    assert_eq!(keys[0], Value::fixnum('a' as i64));
    assert_eq!(keys[1], Value::fixnum('b' as i64));
    assert_eq!(keys[2], Value::fixnum('c' as i64));
}

#[test]
fn key_sequence_values_unibyte_meta_bytes() {
    crate::test_utils::init_test_tracing();
    let val = Value::heap_string(crate::heap_types::LispString::from_unibyte(vec![
        0x80, 0x9b, 0xf8, 0xff,
    ]));
    let keys = key_sequence_values(&val, crate::tagged::value::SymbolMode::Bare).unwrap();
    assert_eq!(
        keys,
        vec![
            Value::fixnum(KEY_CHAR_META),
            Value::fixnum(KEY_CHAR_META | 27),
            Value::fixnum(KEY_CHAR_META | i64::from(b'x')),
            Value::fixnum(KEY_CHAR_META | 127),
        ]
    );
}

#[test]
fn key_sequence_values_vector() {
    crate::test_utils::init_test_tracing();
    let val = Value::vector(vec![Value::fixnum(1), Value::fixnum(2)]);
    let keys = key_sequence_values(&val, crate::tagged::value::SymbolMode::Bare).unwrap();
    assert_eq!(keys, vec![Value::fixnum(1), Value::fixnum(2)]);
}

#[test]
fn key_sequence_values_nil() {
    crate::test_utils::init_test_tracing();
    let keys = key_sequence_values(&Value::NIL, crate::tagged::value::SymbolMode::Bare).unwrap();
    assert!(keys.is_empty());
}

// --- resolve_control_code ---

#[test]
fn resolve_control_code_letters() {
    crate::test_utils::init_test_tracing();
    // a (97) → 1, z (122) → 26
    assert_eq!(resolve_control_code(97), Some(1));
    assert_eq!(resolve_control_code(122), Some(26));
    // A (65) → 1, Z (90) → 26
    assert_eq!(resolve_control_code(65), Some(1));
    assert_eq!(resolve_control_code(90), Some(26));
    // SPC → 0, ? → 127, @ → 0
    assert_eq!(resolve_control_code(32), Some(0));
    assert_eq!(resolve_control_code(63), Some(127));
    assert_eq!(resolve_control_code(64), Some(0));
}

#[test]
fn resolve_control_code_none() {
    crate::test_utils::init_test_tracing();
    assert_eq!(resolve_control_code(0), None);
    assert_eq!(resolve_control_code(200), None);
}

// --- event_modifier_bit ---

#[test]
fn event_modifier_bit_all() {
    crate::test_utils::init_test_tracing();
    assert_eq!(event_modifier_bit("C"), Some(KEY_CHAR_CTRL));
    assert_eq!(event_modifier_bit("ctrl"), Some(KEY_CHAR_CTRL));
    assert_eq!(event_modifier_bit("control"), Some(KEY_CHAR_CTRL));
    assert_eq!(event_modifier_bit("M"), Some(KEY_CHAR_META));
    assert_eq!(event_modifier_bit("meta"), Some(KEY_CHAR_META));
    assert_eq!(event_modifier_bit("shift"), Some(KEY_CHAR_SHIFT));
    assert_eq!(event_modifier_bit("super"), Some(KEY_CHAR_SUPER));
    assert_eq!(event_modifier_bit("hyper"), Some(KEY_CHAR_HYPER));
    assert_eq!(event_modifier_bit("alt"), Some(KEY_CHAR_ALT));
    assert_eq!(event_modifier_bit("unknown"), None);
}

// --- convert_lucid_event_list ---

#[test]
fn convert_lucid_event_list_single_char_symbol_base_matches_gnu() {
    crate::test_utils::init_test_tracing();
    let event = convert_lucid_event_list(
        &[
            Value::symbol("control"),
            Value::symbol("meta"),
            Value::symbol("a"),
        ],
        crate::tagged::value::SymbolMode::Bare,
    );
    assert_eq!(event, Some(Value::fixnum(KEY_CHAR_META | 1)));
}

#[test]
fn convert_lucid_event_list_modifier_aliases_match_gnu() {
    crate::test_utils::init_test_tracing();
    let event = convert_lucid_event_list(
        &[Value::symbol("C"), Value::symbol("M"), Value::symbol("a")],
        crate::tagged::value::SymbolMode::Bare,
    );
    assert_eq!(event, Some(Value::fixnum(KEY_CHAR_META | 1)));
}

#[test]
fn convert_lucid_event_list_mouse_modifiers_match_gnu() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        convert_lucid_event_list(
            &[
                Value::symbol("down"),
                Value::symbol("click"),
                Value::symbol("mouse-1"),
            ],
            crate::tagged::value::SymbolMode::Bare
        ),
        Some(Value::symbol("down-mouse-1"))
    );
    assert_eq!(
        convert_lucid_event_list(
            &[Value::symbol("click"), Value::symbol("mouse-1")],
            crate::tagged::value::SymbolMode::Bare
        ),
        Some(Value::symbol("mouse-1"))
    );
    assert_eq!(
        convert_lucid_event_list(
            &[Value::symbol("double"), Value::symbol("mouse-1")],
            crate::tagged::value::SymbolMode::Bare
        ),
        Some(Value::symbol("double-mouse-1"))
    );
}

// --- event_modifier_prefix ---

#[test]
fn event_modifier_prefix_combined() {
    crate::test_utils::init_test_tracing();
    let bits = KEY_CHAR_CTRL | KEY_CHAR_META;
    assert_eq!(event_modifier_prefix(bits), "C-M-");
}

#[test]
fn positioned_keyboard_events_and_lucid_modifiers_follow_symbol_policy() {
    // GNU keymap.c:2341 and keyboard.c:7850,7862,7882 use SYMBOLP.
    let mut ctx = crate::test_utils::new_context();
    // SAFETY: the test owns this heap and no collection is running; tagged_heap_mut is the RB2-1 test accessor.
    let left = unsafe { ctx.tagged_heap_mut() }
        .alloc_symbol_with_pos(Value::symbol("left"), Value::fixnum(4));
    // SAFETY: the test owns this heap and no collection is running; tagged_heap_mut is the RB2-1 test accessor.
    let control = unsafe { ctx.tagged_heap_mut() }
        .alloc_symbol_with_pos(Value::symbol("control"), Value::fixnum(5));
    // SAFETY: the test owns this heap and no collection is running; tagged_heap_mut is the RB2-1 test accessor.
    let base = unsafe { ctx.tagged_heap_mut() }
        .alloc_symbol_with_pos(Value::symbol("a"), Value::fixnum(6));
    assert!(describe_single_key_value(&left, false, SymbolMode::Bare).is_err());
    assert_eq!(
        describe_single_key_value(&left, false, SymbolMode::Positioned).unwrap(),
        b"<left>"
    );
    assert_eq!(
        convert_lucid_event_list(&[control, base], SymbolMode::Bare),
        None
    );
    assert_eq!(
        convert_lucid_event_list(&[control, base], SymbolMode::Positioned),
        Some(Value::fixnum(1))
    );
    let sequence = Value::vector(vec![Value::list(vec![control, base])]);
    assert_eq!(
        key_sequence_values(&sequence, SymbolMode::Positioned).unwrap(),
        vec![Value::fixnum(1)]
    );
}

#[test]
fn describe_single_key_text_preserves_gnu_multibyte_rules() {
    crate::test_utils::init_test_tracing();
    use crate::keyboard_pure::describe_single_key_text;
    use crate::tagged::value::SymbolMode;

    let fixnum =
        describe_single_key_text(&Value::fixnum('a' as i64), false, SymbolMode::Bare).unwrap();
    assert_eq!(fixnum.bytes(), b"a");
    assert!(
        fixnum.is_multibyte(),
        "integer character events are always multibyte"
    );

    let symbol = describe_single_key_text(&Value::symbol("tab"), false, SymbolMode::Bare).unwrap();
    assert_eq!(symbol.bytes(), b"<tab>");
    assert!(!symbol.is_multibyte(), "ASCII symbol events are unibyte");

    let plain = describe_single_key_text(&Value::symbol("tab"), true, SymbolMode::Bare).unwrap();
    assert_eq!(plain.bytes(), b"tab");

    let unibyte = Value::heap_string(crate::heap_types::LispString::from_unibyte(vec![65, 200]));
    let desc = describe_single_key_text(&unibyte, false, SymbolMode::Bare).unwrap();
    assert_eq!(desc.bytes(), &[65, 200]);
    assert!(
        !desc.is_multibyte(),
        "string events copy the input multibyte flag"
    );

    let multibyte = Value::heap_string(crate::heap_types::LispString::from_emacs_bytes(vec![
        0x41, 0xE2, 0x80, 0x99,
    ]));
    let desc = describe_single_key_text(&multibyte, false, SymbolMode::Bare).unwrap();
    assert!(desc.is_multibyte());
}
