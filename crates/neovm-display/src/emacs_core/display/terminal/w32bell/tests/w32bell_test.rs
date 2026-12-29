use super::*;
use neovm_value::error::FlowRef;

/// One test, because the sound belongs to the process.
#[test]
fn set_message_beep_picks_the_sound_and_returns_its_argument() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(message_beep(), MessageBeep::Tone);
    for (symbol, beep) in [
        ("asterisk", MessageBeep::Asterisk),
        ("exclamation", MessageBeep::Exclamation),
        ("hand", MessageBeep::Hand),
        ("question", MessageBeep::Question),
        ("ok", MessageBeep::Ok),
        ("silent", MessageBeep::Silent),
        // Any other symbol is the tone, not an error.
        ("tone", MessageBeep::Tone),
        ("OK", MessageBeep::Tone),
    ] {
        let sound = Value::symbol(symbol);
        let result = builtin_set_message_beep(&mut eval, &[sound]).expect(symbol);
        assert_eq!(result, sound, "{symbol}");
        assert_eq!(message_beep(), beep, "{symbol}");
    }

    let uninterned = eval
        .eval_str(r#"(make-symbol "ok")"#)
        .expect("uninterned symbol");
    builtin_set_message_beep(&mut eval, &[uninterned]).expect("uninterned");
    assert_eq!(message_beep(), MessageBeep::Tone, "an uninterned `ok'");

    builtin_set_message_beep(&mut eval, &[Value::symbol("hand")]).expect("hand");
    let error = builtin_set_message_beep(&mut eval, &[Value::fixnum(1)]).expect_err("not a symbol");
    let FlowRef::Signal(signal) = error.kind() else {
        panic!("expected a signal, got {error:?}");
    };
    assert_eq!(signal.symbol_name(), "wrong-type-argument");
    assert_eq!(
        message_beep(),
        MessageBeep::Hand,
        "an error changes nothing"
    );

    let result = builtin_set_message_beep(&mut eval, &[Value::NIL]).expect("nil");
    assert!(result.is_nil());
    assert_eq!(message_beep(), MessageBeep::Tone);
}
