//! Native safe calls use GNU's catch-all condition handler, not a dynamic
//! `inhibit-debugger` binding (eval.c:3230-3241).

use super::*;

fn safe_call_context() -> Context {
    crate::test_utils::init_test_tracing();
    let mut ctx = crate::test_utils::new_context();
    ctx.eval_str(
        r#"(defvar gd-b-safe-events nil)
           (defvar gd-b-safe-hooks nil)
           (defvar gd-b-safe-debug nil)
           (setq signal-hook-function
                 (lambda (symbol data)
                   (setq gd-b-safe-hooks
                         (cons (list symbol data inhibit-redisplay inhibit-debugger)
                               gd-b-safe-hooks)))
                 debugger (lambda (&rest args)
                            (setq gd-b-safe-debug (cons args gd-b-safe-debug))))"#,
    )
    .expect("safe-call observers");
    ctx
}

#[test]
fn gd_b_safe_call_barrier_stops_outer_handlers_after_inner_handlers() {
    let mut ctx = safe_call_context();
    let outer = ctx
        .eval_str("(lambda (_) (setq gd-b-safe-events (cons 'outer gd-b-safe-events)))")
        .unwrap();
    ctx.push_condition_frame(ConditionFrame::HandlerBind {
        conditions: Value::symbol("error"),
        handler: outer,
        mute_span: 0,
    });
    let callback = ctx
        .eval_str(
            r#"(lambda ()
                 (handler-bind-1
                  (lambda () (signal 'error '("safe failure")))
                  '(error)
                  (lambda (_)
                    (setq gd-b-safe-events
                          (cons (list 'inner inhibit-redisplay inhibit-debugger)
                                gd-b-safe-events)))))"#,
        )
        .unwrap();
    let spec_depth = ctx.specpdl().len();
    assert_eq!(ctx.safe_funcall(callback, vec![]).unwrap(), Value::NIL);
    assert_eq!(ctx.specpdl().len(), spec_depth);
    assert_eq!(ctx.condition_stack_for_test().len(), 1);
    assert_eq!(
        format_eval_result(&ctx.eval_str("(list gd-b-safe-events gd-b-safe-hooks gd-b-safe-debug inhibit-redisplay inhibit-debugger)")),
        "OK (((inner t nil)) ((error (\"safe failure\") t nil)) nil nil nil)"
    );
}

#[test]
fn gd_b_safe_call_debug_on_signal_overrides_the_qt_barrier() {
    for (debug_on_signal, inhibit_debugger, expected) in [
        (false, false, "OK nil"),
        (true, false, "OK ((error (error \"safe failure\")))"),
        (false, true, "OK nil"),
        (true, true, "OK nil"),
    ] {
        let mut ctx = safe_call_context();
        ctx.assign("debug-on-error", Value::T);
        ctx.assign("debug-on-signal", Value::bool(debug_on_signal));
        ctx.assign("inhibit-debugger", Value::bool(inhibit_debugger));
        let callback = ctx
            .eval_str("(lambda () (signal 'error '(\"safe failure\")))")
            .unwrap();
        assert_eq!(ctx.safe_funcall(callback, vec![]).unwrap(), Value::NIL);
        assert_eq!(
            format_eval_result(&ctx.eval_str("gd-b-safe-debug")),
            expected
        );
        assert_eq!(
            ctx.eval_str("inhibit-debugger").unwrap(),
            Value::bool(inhibit_debugger)
        );
        assert!(ctx.condition_stack_for_test().is_empty());
        assert!(ctx.specpdl().is_empty());
    }
}

#[test]
fn gd_b_safe_call_qt_handler_catches_quit_and_non_error_conditions() {
    for callback_source in [
        "(lambda () (signal 'quit nil))",
        "(lambda () (signal 'gd-b-safe-condition '(payload)))",
    ] {
        let mut ctx = crate::test_utils::new_context();
        ctx.eval_str("(put 'gd-b-safe-condition 'error-conditions '(gd-b-safe-condition))")
            .unwrap();
        let callback = ctx.eval_str(callback_source).unwrap();
        assert_eq!(ctx.safe_funcall(callback, vec![]).unwrap(), Value::NIL);
        assert!(ctx.condition_stack_for_test().is_empty());
        assert!(ctx.specpdl().is_empty());
    }
}

#[test]
fn gd_b_safe_call_preserves_values_and_nonlocal_throws() {
    fn call_safe(ctx: &mut Context, args: &[Value]) -> EvalResult {
        ctx.safe_funcall(args[0], vec![])
    }
    let mut ctx = crate::test_utils::new_context();
    ctx.register_subr(SubrSpec::fixed1(
        "gd-b-safe-call",
        |ctx, a0| call_safe(ctx, &[a0]),
        FixedMin1::One,
    ));
    assert_eq!(
        format_eval_result(&ctx.eval_str(
            "(list (gd-b-safe-call (lambda () 42)) (catch 'gd-b-safe-escape (gd-b-safe-call (lambda () (throw 'gd-b-safe-escape 'escaped))) 'swallowed))"
        )),
        "OK (42 escaped)"
    );
    assert!(ctx.condition_stack_for_test().is_empty());
    assert!(ctx.specpdl().is_empty());
}

#[test]
fn gd_b_safe_call_its_own_binding_is_outside_the_qt_handler() {
    for operation in ["let", "unlet"] {
        let mut ctx = crate::test_utils::new_context();
        let callback = ctx.eval_str("(lambda () 42)").unwrap();
        ctx.eval_str(&format!(
            r#"(add-variable-watcher
                 'inhibit-redisplay
                 (lambda (_symbol _value operation _where)
                   (if (eq operation '{operation})
                     (signal 'error '("safe binding")))))"#,
        ))
        .unwrap();
        let flow = ctx
            .safe_funcall(callback, vec![])
            .expect_err("binding signal must escape");
        assert_eq!(
            crate::emacs_core::print::format_flow_with_eval(&ctx, &flow),
            "(error (\"safe binding\"))"
        );
        assert!(ctx.condition_stack_for_test().is_empty());
        assert!(ctx.specpdl().is_empty());
    }
}

#[test]
fn safe_funcall_does_not_abort_when_redisplay_counter_advances() {
    let mut ctx = crate::test_utils::new_context();
    ctx.assign("redisplay-skip-initial-frame", Value::NIL);
    let callback = ctx
        .eval_str("(lambda () (let ((inhibit-redisplay nil)) (redisplay t)) 'kept)")
        .unwrap();
    let result = ctx
        .safe_funcall(callback, vec![])
        .expect("GNU safe_funcall (eval.c:3229-3242) must not throw top-level on nested redisplay");
    assert_eq!(result, Value::symbol("kept"));
    assert!(ctx.condition_stack_for_test().is_empty());
    assert!(ctx.specpdl().is_empty());
}

#[test]
fn dsafe_call_aborts_to_top_level_unconditionally_when_redisplay_counter_advances() {
    let mut ctx = crate::test_utils::new_context();
    ctx.assign("redisplay-skip-initial-frame", Value::NIL);
    // Called OUTSIDE any outer redisplay pass: GNU `dsafe__call`
    // (`src/xdisp.c:3127-3136`) captures `redisplay_counter` unconditionally
    // and throws `top-level` with `nil` when it changes.
    let callback = ctx
        .eval_str("(lambda () (let ((inhibit-redisplay nil)) (redisplay t)) 'kept)")
        .unwrap();
    let flow = ctx
        .dsafe_call(true, callback, vec![])
        .expect_err("GNU dsafe__call must throw top-level when redisplay_counter changes");
    match flow.kind() {
        neovm_value::error::FlowRef::Throw(thrown) => {
            assert_eq!(thrown.tag, Value::symbol("top-level"));
            assert!(thrown.value.is_nil());
        }
        other => panic!("expected top-level throw, got {other:?}"),
    }
    assert!(ctx.condition_stack_for_test().is_empty());
    assert!(ctx.specpdl().is_empty());
}

#[test]
fn display_when_aborts_to_top_level_when_form_triggers_nested_redisplay_then_signals() {
    use neovm_display::emacs_core::display_when::DisplayWhenContextExt;
    let mut eval = crate::test_utils::new_context();
    eval.assign("redisplay-skip-initial-frame", Value::NIL);
    let buffer = Value::make_buffer(eval.edit.buffers.current_buffer_id().expect("buffer"));
    let form = eval
        .eval_str("'(progn (let ((inhibit-redisplay nil)) (redisplay t)) (error \"boom\"))")
        .expect("read");
    let flow = eval
        .display_when_form_holds(form, buffer, 1, 1)
        .expect_err("GNU dsafe_eval catches signal to nil then throws top-level on counter change");
    match flow.kind() {
        neovm_value::error::FlowRef::Throw(thrown) => {
            assert_eq!(thrown.tag, Value::symbol("top-level"));
            assert!(thrown.value.is_nil());
        }
        other => panic!("expected top-level throw, got {other:?}"),
    }
    assert!(eval.eval_str("(boundp 'object)").expect("eval").is_nil());
}

#[test]
fn clear_echo_message_entry_points_propagate_throw_and_preserve_message_buf_print() {
    fn clear_current(ctx: &mut Context, _args: &[Value]) -> EvalResult {
        ctx.clear_current_message()?;
        Ok(Value::NIL)
    }
    fn clear_key_echo(ctx: &mut Context, _args: &[Value]) -> EvalResult {
        ctx.clear_key_echo_message()?;
        Ok(Value::NIL)
    }
    fn clear_for_kbd(ctx: &mut Context, _args: &[Value]) -> EvalResult {
        ctx.clear_current_message_for_keyboard_input()?;
        Ok(Value::NIL)
    }

    let mut ctx = crate::test_utils::new_context();
    ctx.register_subr(SubrSpec::fixed0("gd-b-test-clear-current", |ctx| {
        clear_current(ctx, &[])
    }));
    ctx.register_subr(SubrSpec::fixed0("gd-b-test-clear-key-echo", |ctx| {
        clear_key_echo(ctx, &[])
    }));
    ctx.register_subr(SubrSpec::fixed0("gd-b-test-clear-for-kbd", |ctx| {
        clear_for_kbd(ctx, &[])
    }));
    ctx.eval_str("(setq clear-message-function (lambda () (throw 'clear-escape 'escaped)))")
        .expect("install throwing clear-message-function");

    for entry in [
        "gd-b-test-clear-current",
        "gd-b-test-clear-key-echo",
        "gd-b-test-clear-for-kbd",
    ] {
        ctx.set_current_message(Some(neovm_value::heap_types::LispString::from_utf8(
            "keep-me",
        )));
        ctx.set_message_buf_print(true);
        let caught = ctx
            .eval_str(&format!("(catch 'clear-escape ({entry}) 'swallowed)"))
            .expect("catch throw");
        assert_eq!(
            caught,
            Value::symbol("escaped"),
            "{entry} must propagate non-local throw from clear-message-function"
        );
        assert!(
            ctx.message_buf_print(),
            "{entry} must not clear message_buf_print when clear-message-function throws (GNU xdisp.c:13661)"
        );
        assert_eq!(
            ctx.current_message_text().as_deref(),
            Some("keep-me"),
            "{entry} must leave current message untouched when clear-message-function throws"
        );
        assert!(ctx.condition_stack_for_test().is_empty());
        assert!(ctx.specpdl().is_empty());
    }

    // On normal completion, GNU `clear_message` (`src/xdisp.c:13661`) clears
    // `message_buf_print` unconditionally — both under `dont-clear-message`
    // and under `inhibit-message`.
    ctx.eval_str("(setq clear-message-function (lambda () 'dont-clear-message))")
        .expect("install dont-clear-message");
    ctx.set_message_buf_print(true);
    ctx.clear_current_message()
        .expect("dont-clear-message returns normally");
    assert!(!ctx.message_buf_print());

    ctx.eval_str("(setq inhibit-message t clear-message-function nil)")
        .expect("set inhibit-message");
    ctx.set_message_buf_print(true);
    ctx.clear_current_message()
        .expect("inhibit-message returns normally");
    assert!(!ctx.message_buf_print());
}

#[test]
fn clear_message_binds_inhibit_quit_outside_inhibit_eval_during_redisplay() {
    let mut ctx = crate::test_utils::new_context();
    ctx.eval_str(
        r#"(defvar gd-b-clear-iq-log nil)
           (defvar gd-b-clear-called nil)
           (add-variable-watcher
            'inhibit-quit
            (lambda (_sym val op _where)
              (setq gd-b-clear-iq-log (cons (list op val) gd-b-clear-iq-log))))
           (setq inhibit-message nil
                 inhibit-eval-during-redisplay t
                 clear-message-function (lambda () (setq gd-b-clear-called t)))"#,
    )
    .expect("setup inhibit-quit watcher");
    ctx.set_message_buf_print(true);
    ctx.clear_current_message().expect("clear message");
    assert_eq!(
        format_eval_result(&ctx.eval_str("(list gd-b-clear-called (nreverse gd-b-clear-iq-log))")),
        "OK (nil ((let t) (set nil) (unlet nil)))",
        "GNU clear_message (xdisp.c:13646-13651) binds inhibit-quit outside dsafe__call before inhibit-eval-during-redisplay short-circuits; forwarded inhibit-quit unbind emits GNU's (set nil) then (unlet nil)"
    );
    assert!(!ctx.message_buf_print());
    assert!(ctx.specpdl().is_empty());
    drop(ctx);

    // A signal raised while binding `inhibit-quit` escapes `clear_current_message`
    // directly (outside `dsafe_call`'s Qt barrier) and leaves `message_buf_print` set.
    let mut ctx = crate::test_utils::new_context();
    ctx.eval_str(
        r#"(add-variable-watcher
            'inhibit-quit
            (lambda (_sym _val op _where)
              (if (eq op 'let)
                  (signal 'error '("inhibit-quit-bind-boom")))))
           (setq inhibit-message nil
                 clear-message-function (lambda () nil))"#,
    )
    .expect("setup throwing inhibit-quit watcher");
    ctx.set_message_buf_print(true);
    let flow = ctx
        .clear_current_message()
        .expect_err("signal from outer inhibit-quit specbind must escape clear_message");
    assert_eq!(
        crate::emacs_core::print::format_flow_with_eval(&ctx, &flow),
        "(error (\"inhibit-quit-bind-boom\"))"
    );
    assert!(ctx.message_buf_print());
    assert!(ctx.specpdl().is_empty());
}

#[test]
fn take_deferred_display_flow_drains_both_slots_unconditionally() {
    let mut ctx = crate::test_utils::new_context();
    ctx.defer_mode_line_display_flow(Flow::throw(Value::symbol("ml-tag"), Value::fixnum(1)));
    ctx.defer_redisplay_hook_flow(Flow::throw(Value::symbol("layout-tag"), Value::fixnum(2)));

    let taken = ctx
        .take_deferred_display_flow()
        .expect("should return mode-line flow when both slots are populated");
    match taken.kind() {
        neovm_value::error::FlowRef::Throw(thrown) => {
            assert_eq!(thrown.tag, Value::symbol("ml-tag"));
            assert_eq!(thrown.value, Value::fixnum(1));
        }
        other => panic!("expected ml-tag throw, got {other:?}"),
    }
    assert!(
        !ctx.has_mode_line_display_flow(),
        "mode-line slot must be drained"
    );
    assert!(
        !ctx.redisplay_hook_flow_pending(),
        "layout slot must also be drained even when mode-line slot was populated"
    );
    assert!(ctx.take_deferred_display_flow().is_none());

    // When only the layout slot is populated, it is returned and cleared.
    ctx.defer_redisplay_hook_flow(Flow::throw(Value::symbol("layout-only"), Value::fixnum(3)));
    let taken = ctx
        .take_deferred_display_flow()
        .expect("should return layout flow");
    match taken.kind() {
        neovm_value::error::FlowRef::Throw(thrown) => {
            assert_eq!(thrown.tag, Value::symbol("layout-only"));
            assert_eq!(thrown.value, Value::fixnum(3));
        }
        other => panic!("expected layout-only throw, got {other:?}"),
    }
    assert!(!ctx.redisplay_hook_flow_pending());
}

/// The log lists the call after the callee has unwound, so the arguments must
/// stay rooted across a collection the callee ran.
#[test]
fn a_muted_call_keeps_its_arguments_alive_for_the_log() {
    fn argument(ctx: &mut Context) -> Value {
        ctx.eval_str(r#"(list (concat "fresh" "-arg") 7)"#)
            .expect("fresh argument")
    }
    let mut ctx = crate::test_utils::new_context();
    ctx.eval_str(
        r#"(setq messages-buffer-name "mute-log")
           (fset 'gd-b-collecting
                 (lambda (arg)
                   (setq arg nil)
                   (garbage-collect)
                   (make-list 1000 "filler")
                   (signal 'error (list "after gc"))))"#,
    )
    .expect("collecting callee");
    let callee = Value::symbol("gd-b-collecting");
    let depth = ctx.specpdl().len();

    let arg = argument(&mut ctx);
    assert_eq!(ctx.safe_funcall(callee, vec![arg]).unwrap(), Value::NIL);
    let arg = argument(&mut ctx);
    assert_eq!(ctx.dsafe_call(true, callee, vec![arg]).unwrap(), Value::NIL);

    assert_eq!(ctx.specpdl().len(), depth);
    let log = ctx
        .eval_str(r#"(save-current-buffer (set-buffer "mute-log") (buffer-string))"#)
        .expect("log");
    assert_eq!(
        log.as_utf8_str(),
        Some(
            "Error muted by safe_call: (gd-b-collecting (\"fresh-arg\" 7)) signaled (error \"after gc\")\n\
             Error during redisplay: (gd-b-collecting (\"fresh-arg\" 7)) signaled (error \"after gc\")\n"
        )
    );
}
