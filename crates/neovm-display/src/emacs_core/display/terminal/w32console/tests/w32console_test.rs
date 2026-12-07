use super::*;
use neovm_value::error::FlowKind;

#[test]
fn w32_console_state_matches_gnu_defaults_and_console_initialization() {
    let mut state = W32ConsoleState::new();
    // GNU src/w32console.c:81 defaults w32_use_virtual_terminal = 1 and
    // static char_attr_normal/fg_normal/bg_normal = 0 before console init.
    assert_eq!(
        state.virtual_terminal_mode(),
        W32VirtualTerminalMode::Enabled
    );
    assert_eq!(
        state.screen_color(W32ScreenColorScope::LegacyConsole),
        (0, 0)
    );
    assert_eq!(
        state.screen_color(W32ScreenColorScope::VirtualTerminal),
        (0, 0)
    );
    assert_eq!(state.active_legacy_char_attr(), None);

    // GNU src/w32console.c:1082-1084 initializes from info.wAttributes (e.g.
    // 0x0017 = lightgray fg 7 on blue bg 1).
    state.configure_from_console(W32VirtualTerminalMode::Enabled, 0x0017);
    assert_eq!(
        state.virtual_terminal_mode(),
        W32VirtualTerminalMode::Enabled
    );
    assert_eq!(
        state.screen_color(W32ScreenColorScope::LegacyConsole),
        (7, 1)
    );
    assert_eq!(
        state.screen_color(W32ScreenColorScope::VirtualTerminal),
        (7, 1)
    );
    assert_eq!(state.active_legacy_char_attr(), Some(0x0017));

    // VTP update leaves legacy char_attr_normal untouched (w32console.c:1158-1166).
    state.set_screen_color(
        0x00be_bebe,
        0x0000_0000,
        W32ScreenColorScope::VirtualTerminal,
    );
    assert_eq!(
        state.screen_color(W32ScreenColorScope::VirtualTerminal),
        (0x00be_bebe, 0)
    );
    assert_eq!(
        state.screen_color(W32ScreenColorScope::LegacyConsole),
        (7, 1)
    );
    assert_eq!(state.active_legacy_char_attr(), Some(0x0017));

    // Legacy update leaves VTP fg_normal/bg_normal untouched.
    state.set_screen_color(14, 4, W32ScreenColorScope::LegacyConsole);
    assert_eq!(
        state.screen_color(W32ScreenColorScope::LegacyConsole),
        (14, 4)
    );
    assert_eq!(state.active_legacy_char_attr(), Some(0x004e));
    assert_eq!(
        state.screen_color(W32ScreenColorScope::VirtualTerminal),
        (0x00be_bebe, 0)
    );

    // Disabled VTP mode reflects accurately.
    state.configure_from_console(W32VirtualTerminalMode::Disabled, 0x0007);
    assert_eq!(
        state.virtual_terminal_mode(),
        W32VirtualTerminalMode::Disabled
    );
    assert_eq!(
        state.screen_color(W32ScreenColorScope::LegacyConsole),
        (7, 0)
    );
    assert_eq!(
        state.screen_color(W32ScreenColorScope::VirtualTerminal),
        (7, 0)
    );
}

#[test]
fn w32_console_builtins_round_trip_and_validate_arguments() {
    // Serialize global-state builtin assertions with a local lock so other
    // tests cannot interleave if more global tests are added later.
    let mut eval = crate::test_utils::unit_context();
    reset_w32_console_state_for_test();

    // Default before console initialization.
    assert_eq!(
        builtin_w32_use_virtual_terminal_p(&mut eval, vec![]).expect("vtp default"),
        Value::T
    );
    assert_eq!(
        builtin_get_screen_color(&mut eval, vec![]).expect("legacy default"),
        Value::list(vec![Value::fixnum(0), Value::fixnum(0)])
    );
    assert_eq!(
        builtin_get_screen_color(&mut eval, vec![Value::T]).expect("vtp default"),
        Value::list(vec![Value::fixnum(0), Value::fixnum(0)])
    );

    // Console init + w32console.el 24-bit bootstrap sequence.
    configure_w32_console_state(W32VirtualTerminalMode::Enabled, 0x0007);
    assert_eq!(
        builtin_get_screen_color(&mut eval, vec![Value::T]).expect("seeded vtp"),
        Value::list(vec![Value::fixnum(7), Value::fixnum(0)])
    );
    assert_eq!(
        builtin_set_screen_color(
            &mut eval,
            vec![Value::fixnum(12_499_646), Value::fixnum(0), Value::T],
        )
        .expect("set vtp color"),
        Value::T
    );
    assert_eq!(
        builtin_get_screen_color(&mut eval, vec![Value::T]).expect("updated vtp"),
        Value::list(vec![Value::fixnum(12_499_646), Value::fixnum(0)])
    );
    // Legacy register stays at initial (7 0).
    assert_eq!(
        builtin_get_screen_color(&mut eval, vec![Value::NIL]).expect("legacy preserved"),
        Value::list(vec![Value::fixnum(7), Value::fixnum(0)])
    );

    // Legacy update via 2-arg call (vtp omitted -> nil).
    assert_eq!(
        builtin_set_screen_color(&mut eval, vec![Value::fixnum(15), Value::fixnum(1)])
            .expect("set legacy color"),
        Value::T
    );
    assert_eq!(
        builtin_get_screen_color(&mut eval, vec![]).expect("updated legacy"),
        Value::list(vec![Value::fixnum(15), Value::fixnum(1)])
    );
    assert_eq!(w32_console_legacy_char_attr(), Some(0x001f));

    // Negative or non-integer arguments signal (wrong-type-argument wholenump ...).
    let neg_err = builtin_set_screen_color(&mut eval, vec![Value::fixnum(-1), Value::fixnum(0)])
        .expect_err("negative fg must signal");
    match neg_err.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data[0], Value::symbol("wholenump"));
        }
        other => panic!("expected Signal, got {other:?}"),
    }

    let type_err =
        builtin_set_screen_color(&mut eval, vec![Value::fixnum(0), Value::string("black")])
            .expect_err("string bg must signal");
    match type_err.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data[0], Value::symbol("wholenump"));
        }
        other => panic!("expected Signal, got {other:?}"),
    }

    // Arity errors match GNU DEFUN min/max.
    assert!(builtin_w32_use_virtual_terminal_p(&mut eval, vec![Value::NIL]).is_err());
    assert!(builtin_get_screen_color(&mut eval, vec![Value::NIL, Value::NIL]).is_err());
    assert!(builtin_set_screen_color(&mut eval, vec![Value::fixnum(0)]).is_err());
    assert!(
        builtin_set_screen_color(
            &mut eval,
            vec![Value::fixnum(0), Value::fixnum(0), Value::T, Value::T]
        )
        .is_err()
    );

    reset_w32_console_state_for_test();
}
