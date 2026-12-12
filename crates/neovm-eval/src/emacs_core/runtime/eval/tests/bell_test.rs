//! `Fdiscard_input` and `bitch_at_user` keyboard semantics.

use crate::emacs_core::eval::Context;
use crate::emacs_core::eval::keyboard::{InputEvent, KeyEvent};
use neovm_value::value::Value;

#[test]
fn discard_input_drops_queued_command_input_and_keeps_internal_events() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.assign(
        "unread-command-events",
        Value::list(vec![Value::symbol("f10")]),
    );
    ctx.command_loop
        .keyboard
        .pending_input_events
        .push_back(InputEvent::KeyPress {
            key: KeyEvent::char('a'),
            emacs_frame_id: 0,
        });
    ctx.command_loop
        .keyboard
        .pending_input_events
        .push_back(InputEvent::LayoutInvalidated);

    ctx.discard_input().expect("discard-input");

    assert!(
        ctx.visible_variable_value_or_nil("unread-command-events")
            .is_nil(),
        "unread-command-events must be cleared (keyboard.c:12417)"
    );
    let queue = &ctx.command_loop.keyboard.pending_input_events;
    assert_eq!(
        queue.len(),
        1,
        "only the internal frontend observation survives"
    );
    assert!(
        matches!(queue.front(), Some(InputEvent::LayoutInvalidated)),
        "a queued key must not survive Fdiscard_input"
    );
}

#[test]
fn bitch_at_user_in_a_keyboard_macro_signals_the_gnu_user_error() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.noninteractive = false;
    ctx.command_loop.keyboard.kboard.executing_kbd_macro = Some(Vec::new());

    let flow = ctx
        .bitch_at_user()
        .expect_err("a bell inside a keyboard macro must signal");
    let signal = flow.as_signal().expect("bitch_at_user must signal");
    assert_eq!(signal.symbol_name(), "user-error");
    assert_eq!(
        signal.data.first().and_then(|value| value.as_utf8_str()),
        Some("Keyboard macro terminated by a command ringing the bell")
    );
}
