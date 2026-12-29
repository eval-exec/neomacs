use super::*;

// --- describe_int_key ---

#[test]
fn describe_int_key_plain_char() {
    crate::test_utils::init_test_tracing();
    assert_eq!(describe_int_key(65), b"A");
    assert_eq!(describe_int_key(120), b"x");
    assert_eq!(describe_int_key(48), b"0");
}

#[test]
fn describe_int_key_with_control() {
    crate::test_utils::init_test_tracing();
    // C-a: control bit + 'a' (97)
    let code = KEY_CHAR_CTRL | 97;
    let desc = describe_int_key(code);
    assert_eq!(desc, b"C-a");
}

#[test]
fn describe_int_key_with_meta() {
    crate::test_utils::init_test_tracing();
    // M-x: meta bit + 'x' (120)
    let code = KEY_CHAR_META | 120;
    let desc = describe_int_key(code);
    assert_eq!(desc, b"M-x");
}

#[test]
fn describe_int_key_with_combined_modifiers() {
    crate::test_utils::init_test_tracing();
    // C-M-S-x: control + meta + shift + 'x' (120)
    let code = KEY_CHAR_CTRL | KEY_CHAR_META | KEY_CHAR_SHIFT | 120;
    let desc = describe_int_key(code);
    assert_eq!(desc, b"C-M-S-x");
}

#[test]
fn describe_int_key_named_chars() {
    crate::test_utils::init_test_tracing();
    assert_eq!(describe_int_key(9), b"TAB");
    assert_eq!(describe_int_key(13), b"RET");
    assert_eq!(describe_int_key(27), b"ESC");
    assert_eq!(describe_int_key(32), b"SPC");
    assert_eq!(describe_int_key(127), b"DEL");
}

#[test]
fn describe_int_key_control_named() {
    crate::test_utils::init_test_tracing();
    // C-TAB
    let code = KEY_CHAR_CTRL | 9;
    assert_eq!(describe_int_key(code), b"C-TAB");
    // C-RET
    let code = KEY_CHAR_CTRL | 13;
    assert_eq!(describe_int_key(code), b"C-RET");
}

#[test]
fn describe_int_key_meta_tab_uses_control_notation() {
    crate::test_utils::init_test_tracing();
    // M-TAB → C-M-i (Emacs renders M-TAB through control notation)
    let code = KEY_CHAR_META | 9;
    let desc = describe_int_key(code);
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
    let keys = key_sequence_values(&val).unwrap();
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
    let keys = key_sequence_values(&val).unwrap();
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
    let keys = key_sequence_values(&val).unwrap();
    assert_eq!(keys, vec![Value::fixnum(1), Value::fixnum(2)]);
}

#[test]
fn key_sequence_values_nil() {
    crate::test_utils::init_test_tracing();
    let keys = key_sequence_values(&Value::NIL).unwrap();
    assert!(keys.is_empty());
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
    assert_eq!(event, Ok(Value::fixnum(KEY_CHAR_META | 1)));
}

#[test]
fn convert_lucid_event_list_modifier_aliases_match_gnu() {
    crate::test_utils::init_test_tracing();
    let event = convert_lucid_event_list(
        &[Value::symbol("C"), Value::symbol("M"), Value::symbol("a")],
        crate::tagged::value::SymbolMode::Bare,
    );
    assert_eq!(event, Ok(Value::fixnum(KEY_CHAR_META | 1)));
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
        Ok(Value::symbol("down-mouse-1"))
    );
    assert_eq!(
        convert_lucid_event_list(
            &[Value::symbol("click"), Value::symbol("mouse-1")],
            crate::tagged::value::SymbolMode::Bare
        ),
        Ok(Value::symbol("mouse-1"))
    );
    assert_eq!(
        convert_lucid_event_list(
            &[Value::symbol("double"), Value::symbol("mouse-1")],
            crate::tagged::value::SymbolMode::Bare
        ),
        Ok(Value::symbol("double-mouse-1"))
    );
}

#[test]
fn event_descriptions_have_one_base() {
    let bare = SymbolMode::Bare;
    let symbol = Value::symbol;
    // GNU `Fevent_convert_list`: a modifier name after the base still counts,
    // nil gives way to a later base, and the last element is always a base.
    for (items, converted) in [
        (
            vec![symbol("x1"), symbol("control"), symbol("y1")],
            Err(EventDescriptionError::TwoBases),
        ),
        (vec![Value::NIL, symbol("f1")], Ok(symbol("f1"))),
        (vec![symbol("control")], Ok(symbol("control"))),
        (vec![], Ok(Value::NIL)),
        (
            vec![symbol("control"), symbol("A")],
            Ok(Value::fixnum(KEY_CHAR_SHIFT | 1)),
        ),
        (
            vec![symbol("control"), Value::fixnum('?' as i64)],
            Ok(Value::fixnum(KEY_CHAR_CTRL | '?' as i64)),
        ),
    ] {
        assert_eq!(
            convert_lucid_event_list(&items, bare),
            converted,
            "{items:?}"
        );
    }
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
        Err(EventDescriptionError::TwoBases)
    );
    assert_eq!(
        convert_lucid_event_list(&[control, base], SymbolMode::Positioned),
        Ok(Value::fixnum(1))
    );
    let sequence = Value::vector(vec![Value::list(vec![control, base])]);
    // The list stays an element of the sequence; the description converts it.
    let keys = key_sequence_values(&sequence).unwrap();
    assert_eq!(
        describe_key_sequence(&keys, SymbolMode::Positioned)
            .unwrap()
            .bytes(),
        b"C-a"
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

#[test]
fn key_description_typed_composition_matches_fconcat() {
    crate::test_utils::init_test_tracing();
    use crate::keyboard_pure::KeyDescription;

    let empty = KeyDescription::join_with_unibyte_separator(Vec::new(), b" ");
    assert!(matches!(empty, KeyDescription::Unibyte(ref b) if b.is_empty()));

    let unibyte = KeyDescription::Unibyte(vec![b'<', b't', b'a', b'b', b'>'])
        .concat(KeyDescription::Unibyte(b" ".to_vec()))
        .concat(KeyDescription::Unibyte(b"<f1>".to_vec()));
    assert!(!unibyte.is_multibyte());
    assert_eq!(unibyte.bytes(), b"<tab> <f1>");

    let promoted = KeyDescription::Unibyte(vec![65, 200])
        .concat(KeyDescription::Multibyte(vec![0xE4, 0xB8, 0x80]));
    assert!(promoted.is_multibyte());
    assert_eq!(
        promoted.bytes(),
        [
            neovm_value::emacs_char::str_to_multibyte(&[65, 200]),
            vec![0xE4, 0xB8, 0x80],
        ]
        .concat()
    );
}

#[test]
fn describe_key_sequence_folds_meta_prefix_and_joins_components() {
    crate::test_utils::init_test_tracing();
    use crate::keyboard_pure::{KeyDescription, describe_key_sequence};
    use crate::tagged::value::SymbolMode;

    let meta_a =
        describe_key_sequence(&[Value::fixnum(27), Value::fixnum(97)], SymbolMode::Bare).unwrap();
    assert!(meta_a.is_multibyte());
    assert_eq!(meta_a.bytes(), b"M-a");

    let lone_esc = describe_key_sequence(&[Value::fixnum(27)], SymbolMode::Bare).unwrap();
    assert_eq!(lone_esc.bytes(), b"ESC");

    let doubled_esc = describe_key_sequence(
        &[Value::fixnum(27), Value::fixnum(27), Value::fixnum(97)],
        SymbolMode::Bare,
    )
    .unwrap();
    assert_eq!(doubled_esc.bytes(), b"ESC M-a");

    let empty = describe_key_sequence(&[], SymbolMode::Bare).unwrap();
    assert!(matches!(empty, KeyDescription::Unibyte(ref b) if b.is_empty()));

    let symbols = describe_key_sequence(
        &[Value::symbol("tab"), Value::symbol("f1")],
        SymbolMode::Bare,
    )
    .unwrap();
    assert!(!symbols.is_multibyte());
    assert_eq!(symbols.bytes(), b"<tab> <f1>");

    let mixed = describe_key_sequence(
        &[Value::symbol("tab"), Value::fixnum('a' as i64)],
        SymbolMode::Bare,
    )
    .unwrap();
    assert!(mixed.is_multibyte());
    assert_eq!(mixed.bytes(), b"<tab> a");
}

#[test]
fn describe_text_char_returns_typed_gnu_representation() {
    crate::test_utils::init_test_tracing();
    use crate::keyboard_pure::KeyDescription;
    use crate::keyboard_pure::describe_text_char;

    let ascii = describe_text_char(Value::fixnum('a' as i64)).unwrap();
    assert!(matches!(ascii, KeyDescription::Unibyte(_)));
    assert_eq!(ascii.bytes(), b"a");

    let control = describe_text_char(Value::fixnum(0)).unwrap();
    assert!(matches!(control, KeyDescription::Unibyte(_)));
    assert_eq!(control.bytes(), b"^@");

    let unicode = describe_text_char(Value::fixnum(0x4E00)).unwrap();
    assert!(matches!(unicode, KeyDescription::Multibyte(_)));
    assert_eq!(unicode.bytes(), "\u{4e00}".as_bytes());

    let raw = describe_text_char(Value::fixnum(0x3FFF80)).unwrap();
    assert!(matches!(raw, KeyDescription::Multibyte(_)));
    assert_eq!(
        raw.bytes(),
        neovm_value::emacs_char::EmacsChar::from_code(0x3FFF80)
            .unwrap()
            .to_emacs_bytes()
    );

    assert!(describe_text_char(Value::string("a")).is_err());
    assert!(describe_text_char(Value::fixnum(-1)).is_err());
}
