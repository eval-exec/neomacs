use crate::display_evaluation::DisplayEvaluationContextExt;
use crate::window::DisplayFrameManagerExt;
use neovm_eval::emacs_core::eval::Context;

#[test]
fn frame_display_context_selects_target_window_buffer_and_restores_caller() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.setup_thread_locals();
    let caller_buffer = eval.buffer_manager_mut().create_buffer("display-caller");
    let target_buffer = eval.buffer_manager_mut().create_buffer("display-target");
    let caller_frame =
        eval.frame_manager_mut()
            .create_frame("display-caller", 800, 600, caller_buffer);
    let target_frame =
        eval.frame_manager_mut()
            .create_frame("display-target", 800, 600, target_buffer);
    assert!(eval.frame_manager_mut().select_frame(caller_frame));
    assert!(
        eval.buffer_manager_mut()
            .switch_current_unrecorded(caller_buffer)
    );

    let observed = eval
        .with_frame_display_context(target_frame, |eval| {
            (
                eval.frame_manager().selected_frame().map(|frame| frame.id),
                eval.buffer_manager().current_buffer_id(),
            )
        })
        .expect("live target frame context");

    assert_eq!(observed, (Some(target_frame), Some(target_buffer)));
    assert_eq!(
        eval.frame_manager().selected_frame().map(|frame| frame.id),
        Some(caller_frame)
    );
    assert_eq!(
        eval.buffer_manager().current_buffer_id(),
        Some(caller_buffer)
    );
}

#[test]
fn frame_display_context_does_not_restore_a_deleted_caller_frame() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.setup_thread_locals();
    let caller_buffer = eval
        .buffer_manager_mut()
        .create_buffer("deleted-frame-caller");
    let target_buffer = eval
        .buffer_manager_mut()
        .create_buffer("deleted-frame-target");
    let caller_frame =
        eval.frame_manager_mut()
            .create_frame("deleted-frame-caller", 800, 600, caller_buffer);
    let target_frame =
        eval.frame_manager_mut()
            .create_frame("deleted-frame-target", 800, 600, target_buffer);
    assert!(eval.frame_manager_mut().select_frame(caller_frame));

    eval.with_frame_display_context(target_frame, |eval| {
        assert!(
            eval.frame_manager_mut()
                .delete_frame(caller_frame)
                .was_deleted()
        );
    })
    .expect("live target frame context");

    let selected = eval
        .frame_manager()
        .selected_frame()
        .expect("restoration must choose a live frame");
    assert_eq!(selected.id, target_frame);
}

#[test]
fn frame_display_context_does_not_restore_a_deleted_target_window() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.setup_thread_locals();
    let first_buffer = eval
        .buffer_manager_mut()
        .create_buffer("deleted-window-first");
    let second_buffer = eval
        .buffer_manager_mut()
        .create_buffer("deleted-window-second");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("deleted-window", 800, 600, first_buffer);
    let first_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    let second_window = eval
        .frame_manager_mut()
        .split_window(
            frame_id,
            first_window,
            crate::window::SplitDirection::Horizontal,
            second_buffer,
            None,
            crate::window::SplitPlacement::AfterTarget,
        )
        .expect("split target window");
    assert!(eval.frame_manager_mut().select_frame(frame_id));

    eval.with_frame_display_context(frame_id, |eval| {
        assert!(
            eval.frame_manager_mut()
                .delete_window(frame_id, first_window)
        );
    })
    .expect("live target frame context");

    let frame = eval.frame_manager().get(frame_id).expect("live frame");
    assert_eq!(frame.selected_window, second_window);
    assert!(frame.find_window(frame.selected_window).is_some());
}

/// A Rust panic inside the operation must still restore the caller's buffer
/// and window selection (P4.11): recovery is the guard's Drop, which owns
/// the saved context storage-only.
#[test]
fn frame_display_context_restores_frame_and_buffer_on_rust_panic() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.setup_thread_locals();
    let caller = eval
        .buffer_manager_mut()
        .create_buffer("frame-panic-caller");
    let target = eval
        .buffer_manager_mut()
        .create_buffer("frame-panic-target");
    let caller_frame = eval
        .frame_manager_mut()
        .create_frame("caller", 800, 600, caller);
    let target_frame = eval
        .frame_manager_mut()
        .create_frame("target", 800, 600, target);
    assert!(eval.frame_manager_mut().select_frame(caller_frame));
    assert!(eval.buffer_manager_mut().switch_current_unrecorded(caller));
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _: Option<()> = eval.with_frame_display_context(target_frame, |eval| {
            assert_eq!(eval.buffer_manager().current_buffer_id(), Some(target));
            panic!("frame display callback panic");
        });
    }));
    assert!(failed.is_err());
    assert_eq!(eval.buffer_manager().current_buffer_id(), Some(caller));
    assert_eq!(
        eval.frame_manager().selected_frame().map(|frame| frame.id),
        Some(caller_frame)
    );
}

/// `finish` unwinds what the operation pushed inside the frame context, like
/// GNU `unbind_to`; a watcher that panics during that cleanup falls through
/// to the guard's Drop, which retires the remaining suffix storage-only and
/// still restores the caller's frame and buffer (P4.11).
#[test]
fn frame_display_context_keeps_window_recovery_armed_during_cleanup_panic() {
    use neovm_eval::emacs_core::subr::{FixedMin4, SubrSpec};
    use neovm_value::error::EvalResult;
    use neovm_value::intern::intern;
    use neovm_value::value::Value;

    fn watcher(eval: &mut Context, args: &[Value]) -> EvalResult {
        if args.get(2) == Some(&Value::symbol("unlet")) {
            let frame = eval
                .obarray()
                .symbol_value_id_or_nil(intern("display-finish-panic-frame"))
                .as_frame_id()
                .expect("native fixture frame");
            assert!(
                eval.frame_manager_mut()
                    .select_frame(crate::window::FrameId(frame))
            );
            panic!("frame display cleanup watcher panic");
        }
        Ok(Value::NIL)
    }
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.setup_thread_locals();
    let caller = eval
        .buffer_manager_mut()
        .create_buffer("display-finish-caller");
    let target = eval
        .buffer_manager_mut()
        .create_buffer("display-finish-target");
    let caller_frame = eval
        .frame_manager_mut()
        .create_frame("caller", 800, 600, caller);
    let target_frame = eval
        .frame_manager_mut()
        .create_frame("target", 800, 600, target);
    let panic_frame = eval
        .frame_manager_mut()
        .create_frame("watcher", 800, 600, target);
    assert!(eval.frame_manager_mut().select_frame(caller_frame));
    assert!(eval.buffer_manager_mut().switch_current_unrecorded(caller));
    let symbol = intern("display-finish-panic-value");
    eval.obarray_mut()
        .set_symbol_value_id(symbol, Value::fixnum(10));
    eval.obarray_mut().set_symbol_value_id(
        intern("display-finish-panic-frame"),
        Value::make_frame(panic_frame.0),
    );
    eval.register_subr(SubrSpec::fixed4(
        "display-finish-panic-watcher",
        |ctx, a0, a1, a2, a3| watcher(ctx, &[a0, a1, a2, a3]),
        FixedMin4::Four,
    ));
    let depth = eval.specpdl().len();
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = eval.with_frame_display_context(target_frame, |eval| {
            eval.try_specbind(symbol, Value::fixnum(20)).expect("bind");
            neovm_eval::emacs_core::advice::builtin_add_variable_watcher(
                eval,
                vec![
                    Value::from_sym_id(symbol),
                    Value::symbol("display-finish-panic-watcher"),
                ],
            )
            .expect("watcher");
            Value::NIL
        });
    }));
    assert!(
        caught.is_err(),
        "normal finish must reach the native watcher"
    );
    assert_eq!(eval.buffer_manager().current_buffer_id(), Some(caller));
    assert_eq!(
        eval.frame_manager().selected_frame().map(|frame| frame.id),
        Some(caller_frame)
    );
    assert_eq!(eval.specpdl().len(), depth);
    assert_eq!(
        eval.obarray().symbol_value_id_or_nil(symbol),
        Value::fixnum(10)
    );
    assert_eq!(
        neovm_eval::emacs_core::eval::specpdl_guard_drop_leak_count(),
        0
    );
}

/// Regression (Census G3 risk 1): a cleanup watcher signal during
/// `FrameDisplayContextGuard::finish` must be published via
/// `defer_redisplay_hook_flow` instead of being swallowed by `unbind_to`.
#[test]
fn frame_display_context_defers_cleanup_signal_instead_of_swallowing() {
    use neovm_value::intern::intern;
    use neovm_value::value::Value;

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.setup_thread_locals();
    let caller = eval.buffer_manager_mut().create_buffer("fdc-sig-caller");
    let target = eval.buffer_manager_mut().create_buffer("fdc-sig-target");
    let caller_frame = eval
        .frame_manager_mut()
        .create_frame("caller", 800, 600, caller);
    let target_frame = eval
        .frame_manager_mut()
        .create_frame("target", 800, 600, target);
    assert!(eval.frame_manager_mut().select_frame(caller_frame));
    assert!(eval.buffer_manager_mut().switch_current_unrecorded(caller));
    eval.eval_str(
        "(progn
           (defvar fdc-sig-var 'outer)
           (add-variable-watcher
            'fdc-sig-var
            (lambda (_sym _newval op _where)
              (if (eq op 'unlet)
                  (signal 'error '(\"fdc-cleanup-boom\")))))
           t)",
    )
    .expect("setup watcher");
    let sym = intern("fdc-sig-var");
    let depth = eval.specpdl().len();

    let out = eval.with_frame_display_context(target_frame, |eval| {
        eval.try_specbind(sym, Value::symbol("inner"))
            .expect("bind inside frame display context");
        77usize
    });
    assert_eq!(out, Some(77));
    let deferred = eval
        .take_deferred_display_flow()
        .expect("cleanup watcher signal must be deferred instead of swallowed");
    let sig = deferred.as_signal().expect("expected signal");
    assert_eq!(sig.symbol, intern("error"));
    assert_eq!(sig.data, vec![Value::string("fdc-cleanup-boom")]);
    assert_eq!(eval.specpdl().len(), depth);
    assert_eq!(eval.buffer_manager().current_buffer_id(), Some(caller));
    assert_eq!(
        eval.frame_manager().selected_frame().map(|f| f.id),
        Some(caller_frame)
    );
    assert_eq!(
        neovm_eval::emacs_core::eval::specpdl_guard_drop_leak_count(),
        0
    );
}

/// Regression (Census G3 risk 1 + GNU `src/eval.c:1423-1460, 3940-3964`):
/// when an operation defers a flow via `defer_redisplay_hook_flow`, cleanup
/// forms and watchers still run; if cleanup succeeds the original deferred
/// flow survives, and if cleanup signals the cleanup signal supersedes it.
#[test]
fn frame_display_context_deferred_flow_runs_cleanups_and_cleanup_signal_supersedes() {
    use neovm_eval::emacs_core::eval::SpecBinding;
    use neovm_value::error::Flow;
    use neovm_value::intern::intern;
    use neovm_value::value::Value;

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.setup_thread_locals();
    let caller = eval.buffer_manager_mut().create_buffer("fdc-def-caller");
    let target = eval.buffer_manager_mut().create_buffer("fdc-def-target");
    let caller_frame = eval
        .frame_manager_mut()
        .create_frame("caller", 800, 600, caller);
    let target_frame = eval
        .frame_manager_mut()
        .create_frame("target", 800, 600, target);
    assert!(eval.frame_manager_mut().select_frame(caller_frame));
    assert!(eval.buffer_manager_mut().switch_current_unrecorded(caller));
    eval.eval_str(
        "(progn
           (defvar fdc-def-var 'outer)
           (setq fdc-def-log nil)
           (setq fdc-def-cleanup-signal nil)
           (fset 'fdc-def-cleanup
                 (lambda ()
                   (setq fdc-def-log (cons 'unwind-protect fdc-def-log))
                   (if fdc-def-cleanup-signal
                       (signal 'error '(\"fdc-cleanup-wins\")))))
           (add-variable-watcher
            'fdc-def-var
            (lambda (_sym _newval op _where)
              (if (eq op 'unlet)
                  (setq fdc-def-log (cons 'watcher-unlet fdc-def-log)))))
           t)",
    )
    .expect("setup");
    let sym = intern("fdc-def-var");
    let depth = eval.specpdl().len();

    // Cleanup succeeds -> original deferred flow preserved.
    let _ = eval.with_frame_display_context(target_frame, |eval| {
        eval.try_specbind(sym, Value::symbol("inner"))
            .expect("bind");
        let forms = Value::list(vec![Value::list(vec![Value::symbol("fdc-def-cleanup")])]);
        eval.push_specpdl_with(|| SpecBinding::UnwindProtect {
            forms,
            lexenv: Value::NIL,
            eval_depth: None,
        });
        eval.defer_redisplay_hook_flow(Flow::throw(Value::symbol("fdc-tag"), Value::fixnum(5)));
    });
    let preserved = eval
        .take_deferred_display_flow()
        .expect("original deferred flow must remain");
    let thrown = preserved.as_throw().expect("expected throw");
    assert_eq!(thrown.tag, Value::symbol("fdc-tag"));
    assert_eq!(thrown.value, Value::fixnum(5));
    assert_eq!(
        eval.eval_str("(nreverse fdc-def-log)").expect("log"),
        Value::list(vec![
            Value::symbol("unwind-protect"),
            Value::symbol("watcher-unlet")
        ])
    );

    // Cleanup signals -> cleanup signal supersedes deferred flow (GNU eval.c).
    eval.eval_str("(setq fdc-def-log nil fdc-def-cleanup-signal t)")
        .expect("arm");
    let _ = eval.with_frame_display_context(target_frame, |eval| {
        eval.try_specbind(sym, Value::symbol("inner"))
            .expect("bind");
        let forms = Value::list(vec![Value::list(vec![Value::symbol("fdc-def-cleanup")])]);
        eval.push_specpdl_with(|| SpecBinding::UnwindProtect {
            forms,
            lexenv: Value::NIL,
            eval_depth: None,
        });
        eval.defer_redisplay_hook_flow(Flow::throw(Value::symbol("fdc-tag"), Value::fixnum(6)));
    });
    let winning = eval
        .take_deferred_display_flow()
        .expect("cleanup signal must supersede deferred flow");
    assert_eq!(
        winning.as_signal().expect("cleanup signal").data,
        vec![Value::string("fdc-cleanup-wins")]
    );
    assert_eq!(eval.specpdl().len(), depth);
    assert_eq!(
        neovm_eval::emacs_core::eval::specpdl_guard_drop_leak_count(),
        0
    );
}

/// Closure-scoped contract (GNU `src/eval.c:1423-1460, 3940-3964`):
/// `with_frame_display_context_result` runs `unwind-protect` + variable
/// watcher on `Err(throw)` and `Err(signal)`, returning the original flow
/// unless cleanup signals.
#[test]
fn frame_display_context_result_runs_unwind_protect_and_watcher_on_throw_signal_and_precedence() {
    use neovm_eval::emacs_core::eval::SpecBinding;
    use neovm_value::error::{Flow, LispCondition, signal};
    use neovm_value::intern::intern;
    use neovm_value::value::Value;

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.setup_thread_locals();
    let caller = eval.buffer_manager_mut().create_buffer("fdc-res-caller");
    let target = eval.buffer_manager_mut().create_buffer("fdc-res-target");
    let caller_frame = eval
        .frame_manager_mut()
        .create_frame("caller", 800, 600, caller);
    let target_frame = eval
        .frame_manager_mut()
        .create_frame("target", 800, 600, target);
    assert!(eval.frame_manager_mut().select_frame(caller_frame));
    assert!(eval.buffer_manager_mut().switch_current_unrecorded(caller));
    eval.eval_str(
        "(progn
           (defvar fdc-res-var 'outer)
           (setq fdc-res-log nil)
           (setq fdc-res-cleanup-signal nil)
           (fset 'fdc-res-cleanup
                 (lambda ()
                   (setq fdc-res-log (cons 'unwind-protect fdc-res-log))
                   (if fdc-res-cleanup-signal
                       (signal 'error '(\"fdc-res-cleanup-wins\")))))
           (add-variable-watcher
            'fdc-res-var
            (lambda (_sym _newval op _where)
              (if (eq op 'unlet)
                  (setq fdc-res-log (cons 'watcher-unlet fdc-res-log)))))
           t)",
    )
    .expect("setup");
    let sym = intern("fdc-res-var");
    let depth = eval.specpdl().len();

    // Err(throw)
    let err_throw = eval
        .with_frame_display_context_result(target_frame, |eval| -> Result<(), Flow> {
            eval.try_specbind(sym, Value::symbol("inner"))?;
            let forms = Value::list(vec![Value::list(vec![Value::symbol("fdc-res-cleanup")])]);
            eval.push_specpdl_with(|| SpecBinding::UnwindProtect {
                forms,
                lexenv: Value::NIL,
                eval_depth: None,
            });
            Err(Flow::throw(Value::symbol("fdc-res-tag"), Value::fixnum(31)))
        })
        .expect_err("throw must propagate");
    let thrown = err_throw.as_throw().expect("expected throw");
    assert_eq!(thrown.tag, Value::symbol("fdc-res-tag"));
    assert_eq!(thrown.value, Value::fixnum(31));
    assert_eq!(
        eval.eval_str("(nreverse fdc-res-log)").expect("log"),
        Value::list(vec![
            Value::symbol("unwind-protect"),
            Value::symbol("watcher-unlet")
        ])
    );

    // Err(signal)
    eval.eval_str("(setq fdc-res-log nil)").expect("reset");
    let err_sig = eval
        .with_frame_display_context_result(target_frame, |eval| -> Result<(), Flow> {
            eval.try_specbind(sym, Value::symbol("inner"))?;
            let forms = Value::list(vec![Value::list(vec![Value::symbol("fdc-res-cleanup")])]);
            eval.push_specpdl_with(|| SpecBinding::UnwindProtect {
                forms,
                lexenv: Value::NIL,
                eval_depth: None,
            });
            Err(signal(
                LispCondition::Error,
                vec![Value::string("fdc-res-body-sig")],
            ))
        })
        .expect_err("signal must propagate");
    assert_eq!(
        err_sig.as_signal().expect("signal").data,
        vec![Value::string("fdc-res-body-sig")]
    );

    // Cleanup signal supersedes Err(throw) and Err(signal)
    eval.eval_str("(setq fdc-res-cleanup-signal t)")
        .expect("arm");
    for body_flow in [
        Flow::throw(Value::symbol("fdc-res-tag"), Value::fixnum(32)),
        signal(
            LispCondition::Error,
            vec![Value::string("fdc-res-body-sig")],
        ),
    ] {
        let mut slot = Some(body_flow);
        eval.eval_str("(setq fdc-res-log nil)").expect("reset");
        let winning = eval
            .with_frame_display_context_result(target_frame, |eval| -> Result<(), Flow> {
                eval.try_specbind(sym, Value::symbol("inner"))?;
                let forms = Value::list(vec![Value::list(vec![Value::symbol("fdc-res-cleanup")])]);
                eval.push_specpdl_with(|| SpecBinding::UnwindProtect {
                    forms,
                    lexenv: Value::NIL,
                    eval_depth: None,
                });
                Err(slot.take().expect("flow"))
            })
            .expect_err("cleanup signal must propagate");
        assert_eq!(
            winning.as_signal().expect("cleanup wins").data,
            vec![Value::string("fdc-res-cleanup-wins")]
        );
    }

    assert_eq!(eval.specpdl().len(), depth);
    assert_eq!(eval.buffer_manager().current_buffer_id(), Some(caller));
    assert_eq!(
        eval.frame_manager().selected_frame().map(|f| f.id),
        Some(caller_frame)
    );
    assert_eq!(
        neovm_eval::emacs_core::eval::specpdl_guard_drop_leak_count(),
        0
    );
}
