use super::*;

#[test]
fn lisp_fwd_type_codes_match_gnu_lisp_fwd_type() {
    let cases = [
        (LispFwdType::Int, 0),
        (LispFwdType::Bool, 1),
        (LispFwdType::Obj, 2),
        (LispFwdType::BufferObj, 3),
        (LispFwdType::KboardObj, 4),
    ];

    for (ty, code) in cases {
        assert_eq!(ty.gnu_code(), code);
        assert_eq!(LispFwdType::from_gnu_code(code), Some(ty));
    }
    assert_eq!(LispFwdType::from_gnu_code(5), None);
}

#[test]
fn selected_keyboard_parked_heap_values_survive_gc_and_clone_independently() {
    let mut eval = crate::test_utils::new_context();
    let id = crate::emacs_core::intern::intern("window-system");
    let keyboard = eval
        .obarray()
        .forwarder(id)
        .unwrap()
        .as_kboard_obj_fwd()
        .unwrap();
    keyboard.select_keyboard(1, Value::NIL);
    keyboard.set(Value::string("parked keyboard heap value"));
    keyboard.select_keyboard(0, Value::symbol("neo"));
    eval.eval_str("(garbage-collect)").unwrap();

    let copy = keyboard
        .header()
        .clone_stateful()
        .unwrap()
        .as_kboard_obj_fwd()
        .unwrap();
    keyboard.select_keyboard(1, Value::NIL);
    assert_eq!(
        keyboard.get().as_runtime_string_owned().as_deref(),
        Some("parked keyboard heap value")
    );
    keyboard.set(Value::string("changed original"));
    copy.select_keyboard(1, Value::NIL);
    assert_eq!(
        copy.get().as_runtime_string_owned().as_deref(),
        Some("parked keyboard heap value")
    );
}

#[test]
fn selected_keyboard_deleted_owner_cannot_restore_a_reused_terminal_number() {
    let keyboard = alloc_kboard_objfwd(Value::NIL);
    keyboard.select_keyboard(0, Value::symbol("neo"));
    let deleted = keyboard.binding_owner().unwrap();
    keyboard.select_keyboard(1, Value::NIL);
    keyboard.forget_keyboard(0);
    keyboard.select_keyboard(0, Value::symbol("neo"));
    assert_ne!(keyboard.binding_owner(), Some(deleted));
    assert_eq!(
        keyboard.exchange_for_owner(deleted, Value::symbol("w32")),
        None
    );
    assert_eq!(keyboard.get(), Value::symbol("neo"));
}

/// GNU `kset_*` on a keyboard other than the selected frame's
/// (`KVAR (kb, ...)`): the store reaches only that keyboard, opening its slot
/// when it has none, and never the active word of another one.
#[test]
fn keyboard_store_reaches_only_the_named_keyboard() {
    let keyboard = alloc_kboard_objfwd(Value::NIL);
    keyboard.select_keyboard(0, Value::symbol("zero"));
    keyboard.store_for_keyboard(1, Value::symbol("one"));
    assert_eq!(keyboard.get(), Value::symbol("zero"));
    assert_eq!(
        keyboard.binding_owner().map(|owner| owner.terminal()),
        Some(0)
    );
    keyboard.store_for_keyboard(0, Value::symbol("zero-again"));
    assert_eq!(keyboard.get(), Value::symbol("zero-again"));
    assert_eq!(
        keyboard.value_for_keyboard_with(1, || Value::symbol("unused")),
        Value::symbol("one")
    );
    keyboard.store_for_keyboard(1, Value::symbol("one-again"));
    assert_eq!(
        keyboard.select_keyboard_with(1, || Value::symbol("unused")),
        Value::symbol("one-again")
    );
    assert_eq!(
        keyboard.select_keyboard_with(0, || Value::symbol("unused")),
        Value::symbol("zero-again")
    );
}

/// Every `DEFVAR_KBOARD` variable is forwarded to per-keyboard slots, and
/// each answers for the selected frame's keyboard once that changes.
#[test]
fn every_keyboard_variable_has_per_keyboard_slots() {
    use neovm_value::forward::KeyboardVariable;
    let eval = crate::test_utils::new_context();
    for &variable in KeyboardVariable::VARIANTS {
        let keyboard = eval
            .obarray()
            .forwarder(variable.symbol())
            .and_then(|fwd| fwd.as_kboard_obj_fwd())
            .unwrap_or_else(|| panic!("{} is keyboard-forwarded", variable.name()));
        let before = keyboard.get();
        keyboard.select_keyboard(9, Value::symbol("other-keyboard"));
        assert_eq!(keyboard.get(), Value::symbol("other-keyboard"));
        keyboard.select_keyboard(0, Value::NIL);
        keyboard.forget_keyboard(9);
        if variable.init().claims_installed_value() {
            assert_eq!(keyboard.get(), before, "{}", variable.name());
        }
    }
}
