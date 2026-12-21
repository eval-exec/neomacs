use super::*;

fn key_description(vec: Vec<Value>) -> String {
    builtin_key_description(
        &vec![Value::vector(vec)],
        neovm_value::tagged::SymbolMode::Bare,
    )
    .expect("key-description should succeed")
    .as_lisp_string()
    .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
    .expect("key-description returns a string")
}

// GNU `Fkey_description` folds a lone ESC (meta_prefix_char, 27) into the meta
// modifier of the FOLLOWING ordinary event.
#[test]
fn key_description_folds_esc_into_meta() {
    crate::test_utils::init_test_tracing();
    // [27 97] -> M-a
    assert_eq!(
        key_description(vec![Value::fixnum(27), Value::fixnum(97)]),
        "M-a"
    );
    // [27 1] (ESC C-a) -> C-M-a
    assert_eq!(
        key_description(vec![Value::fixnum(27), Value::fixnum(1)]),
        "C-M-a"
    );
    // [27 32] (ESC SPC) -> M-SPC
    assert_eq!(
        key_description(vec![Value::fixnum(27), Value::fixnum(32)]),
        "M-SPC"
    );
}

// Boundary cases must keep the ESC literal.
#[test]
fn key_description_esc_boundary_cases() {
    crate::test_utils::init_test_tracing();
    // [27 27] -> ESC ESC (second ESC cannot absorb meta)
    assert_eq!(
        key_description(vec![Value::fixnum(27), Value::fixnum(27)]),
        "ESC ESC"
    );
    // [27 27 97] -> ESC M-a (first ESC stays pending, folds into a)
    assert_eq!(
        key_description(vec![
            Value::fixnum(27),
            Value::fixnum(27),
            Value::fixnum(97)
        ]),
        "ESC M-a"
    );
    // [27 M-a] -> ESC M-a (already-meta next key cannot absorb another meta)
    let m_a = neovm_value::keyboard_pure::KEY_CHAR_META | 97;
    assert_eq!(
        key_description(vec![Value::fixnum(27), Value::fixnum(m_a)]),
        "ESC M-a"
    );
    // [27 <f5>] -> ESC <f5> (non-fixnum next key cannot absorb meta)
    assert_eq!(
        key_description(vec![Value::fixnum(27), Value::symbol("f5")]),
        "ESC <f5>"
    );
    // [27] alone -> ESC
    assert_eq!(key_description(vec![Value::fixnum(27)]), "ESC");
}

// #590: define-key stores the definition object; it must not publish the
// canonical symbols reachable only from DEF. The canary id exists in the
// name registry but is not an obarray member, so only a definition walk
// could make it one.
#[test]
fn define_key_does_not_publish_a_definition_symbol() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let keymap = eval.eval_str("(make-sparse-keymap)").expect("fresh keymap");
    let canary = neovm_value::intern::intern("neovm--def-canary");
    let definition = Value::cons(Value::from_sym_id(canary), Value::NIL);
    builtin_define_key(
        &mut eval,
        &[keymap, Value::vector(vec![Value::fixnum(1)]), definition],
    )
    .expect("define-key");
    assert!(
        !eval.obarray_view().is_global_member(canary),
        "a symbol reachable only from DEF must stay a non-member"
    );
}

#[test]
fn key_description_preserves_gnu_multibyte_shapes() {
    crate::test_utils::init_test_tracing();
    use neovm_value::tagged::SymbolMode::Bare;
    let is_multibyte = |value: Value| {
        value
            .as_lisp_string()
            .map(|ls| ls.is_multibyte())
            .expect("description is a string")
    };
    // GNU Fsingle_key_description: integer events are always multibyte;
    // ASCII symbol events built with build_string are unibyte; string events
    // copy the input string's flag.
    assert_eq!(
        is_multibyte(
            builtin_single_key_description(&vec![Value::fixnum('a' as i64)], Bare).unwrap()
        ),
        true
    );
    assert_eq!(
        is_multibyte(builtin_single_key_description(&vec![Value::symbol("tab")], Bare).unwrap()),
        false
    );
    let raw = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
        65, 200,
    ]));
    assert_eq!(
        is_multibyte(builtin_single_key_description(&vec![raw], Bare).unwrap()),
        false
    );
    // GNU Fkey_description: empty key sequence is empty_unibyte_string;
    // joining unibyte components stays unibyte; integer components promote
    // the Fconcat result to multibyte.
    assert_eq!(
        is_multibyte(builtin_key_description(&vec![Value::NIL], Bare).unwrap()),
        false
    );
    assert_eq!(
        is_multibyte(
            builtin_key_description(&vec![Value::vector(vec![Value::symbol("tab")])], Bare)
                .unwrap()
        ),
        false
    );
    assert_eq!(
        is_multibyte(
            builtin_key_description(&vec![Value::vector(vec![Value::fixnum('a' as i64)])], Bare)
                .unwrap()
        ),
        true
    );
}

#[test]
fn text_char_description_preserves_gnu_shapes() {
    crate::test_utils::init_test_tracing();
    let desc = |code: i64| {
        builtin_text_char_description(&[Value::fixnum(code)])
            .expect("text-char-description")
            .as_lisp_string()
            .map(|s| (s.as_bytes().to_vec(), s.is_multibyte()))
            .expect("string result")
    };
    assert_eq!(desc('a' as i64), (b"a".to_vec(), false));
    assert_eq!(desc(0), (b"^@".to_vec(), false));
    assert_eq!(desc(28), (b"^\\".to_vec(), false));
    assert_eq!(desc(0x4E00), ("\u{4e00}".as_bytes().to_vec(), true));
    let raw = desc(0x3FFF80);
    assert!(raw.1, "raw byte character is multibyte");
    assert_eq!(
        raw.0,
        neovm_value::emacs_char::EmacsChar::from_code(0x3FFF80)
            .unwrap()
            .to_emacs_bytes()
    );
    assert!(builtin_text_char_description(&[Value::fixnum(-1)]).is_err());
}
