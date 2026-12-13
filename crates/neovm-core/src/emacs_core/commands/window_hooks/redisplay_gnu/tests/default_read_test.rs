use super::*;
use neovm_value::intern::intern;

#[test]
fn void_default_signals_after_callback_and_records_on_unwind() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let frame =
        crate::emacs_core::window_cmds::ensure_selected_frame_id_in_state(frames, &mut buffers);
    let selected_window = eval
        .frame_manager()
        .get(frame)
        .expect("live frame")
        .selected_window;
    let stamp = eval
        .frame_manager()
        .get(frame)
        .expect("live frame")
        .change_stamp;
    for name in [
        "window-buffer-change-functions",
        "window-size-change-functions",
        "window-selection-change-functions",
        "window-state-change-functions",
        "window-configuration-change-hook",
        "window-state-change-hook",
        "inhibit-redisplay",
    ] {
        eval.obarray_mut().set_symbol_value(name, Value::NIL);
    }
    eval.obarray_mut()
        .set_symbol_value("d5-default-hook-calls", Value::fixnum(0));
    let callback = eval
        .eval_str("(lambda (_frame) (setq d5-default-hook-calls (1+ d5-default-hook-calls)))")
        .expect("callback lambda");
    eval.obarray_mut().set_symbol_value(
        "window-buffer-change-functions",
        Value::cons(callback, Value::NIL),
    );
    // GNU forbids unbinding the forwarded built-in window hooks (data.c:
    // 1799-1808). Use an ordinary Lisp variable to exercise the same generic
    // default reader without manufacturing an invalid built-in value cell.
    let void_hook = "d5-void-default-hook";
    eval.eval_str("(makunbound 'd5-void-default-hook)")
        .expect("makunbound the ordinary fixture variable");
    assert!(
        neovm_eval::emacs_core::data::test_support::default_value_by_id(
            &eval,
            crate::emacs_core::intern::intern(void_hook),
        )
        .is_none(),
        "the ordinary fixture variable must have a void default"
    );
    eval.gnu_redisplay_hooks_mut()
        .frame_window_change
        .insert(frame);
    let bindings = eval.specpdl().len();

    // Probe the shared reader/walker and closure-scoped change-pass seam,
    // rather than claiming a forwarded window hook can be made void. GNU
    // window.c:4031-4040 reads defaults outside safe_calln and requests
    // recording before the callback; 4116-4120 installs the unwind record and
    // binding.
    let flow = with_change_pass(&mut eval, |pass| {
        global(
            pass.eval,
            &mut pass.record,
            frame,
            "window-buffer-change-functions",
        )?;
        global(pass.eval, &mut pass.record, frame, void_hook)
    })
    .expect_err("a later void default must escape safe function handling");
    let signal = flow.as_signal().expect("default-value signal");
    assert_eq!(
        signal.symbol,
        crate::emacs_core::intern::intern("void-variable")
    );
    assert_eq!(signal.data, vec![Value::from_sym_id(intern(void_hook))]);
    assert_eq!(
        eval.obarray().symbol_value_copied("d5-default-hook-calls"),
        Some(Value::fixnum(1))
    );
    assert_eq!(
        eval.frame_manager()
            .get(frame)
            .expect("live frame")
            .change_stamp,
        stamp.next()
    );
    assert_eq!(
        eval.frame_manager()
            .get(frame)
            .expect("live frame")
            .old_selected_window,
        Some(selected_window)
    );
    assert_eq!(eval.gnu_redisplay_hooks().old_selected_frame, Some(frame));
    assert_eq!(
        eval.gnu_redisplay_hooks().old_selected_window,
        Some(selected_window)
    );
    assert!(
        eval.gnu_redisplay_hooks()
            .dimensions
            .contains_key(&selected_window)
    );
    assert!(
        !eval
            .gnu_redisplay_hooks()
            .frame_window_change
            .contains(&frame)
    );
    assert_eq!(eval.specpdl().len(), bindings);
    assert_eq!(
        eval.obarray().symbol_value_copied("inhibit-redisplay"),
        Some(Value::NIL)
    );
    assert_eq!(crate::emacs_core::eval::specpdl_guard_drop_leak_count(), 0);
}

/// Regression (Census G4 #2): a Rust panic inside `ChangePass` must NOT invoke
/// variable watchers on `inhibit-redisplay` in `Drop` — `Drop` records once
/// and retires `specpdl` storage-only.
#[test]
fn change_pass_panic_does_not_run_watcher_in_drop() {
    use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};

    fn panic_hook(_eval: &mut crate::emacs_core::eval::Context, _args: Vec<Value>) -> EvalResult {
        panic!("simulated window-change hook panic");
    }

    let mut eval = crate::test_utils::new_context();
    eval.setup_thread_locals();
    let buffer = eval.edit.buffers.create_buffer("*cp-panic*");
    let frame = eval
        .frame_manager_mut()
        .create_frame("cp-panic", 800, 600, buffer);
    assert!(eval.frame_manager_mut().select_frame(frame));
    eval.register_subr(SubrSpec::new(
        "cp-panic-hook",
        NativeFn::ContextVec(panic_hook),
        SubrArity::new(0, Some(1)),
    ));
    eval.eval_str(
        "(progn
           (setq cp-panic-unlet-calls 0)
           (add-variable-watcher
            'inhibit-redisplay
            (lambda (_sym _newval op _where)
              (if (eq op 'unlet)
                  (setq cp-panic-unlet-calls (1+ cp-panic-unlet-calls)))))
           (setq window-buffer-change-functions (list 'cp-panic-hook))
           t)",
    )
    .expect("setup");
    eval.gnu_redisplay_hooks_mut()
        .frame_window_change
        .insert(frame);
    let depth = eval.specpdl().len();
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = run(&mut eval);
    }));
    assert!(caught.is_err());
    assert_eq!(eval.specpdl().len(), depth);
    assert_eq!(
        eval.obarray().symbol_value_copied("inhibit-redisplay"),
        Some(Value::NIL)
    );
    assert_eq!(
        eval.obarray().symbol_value_copied("cp-panic-unlet-calls"),
        Some(Value::fixnum(0)),
        "ChangePass Drop must not invoke watchers during Rust panic unwinding"
    );
    assert_eq!(crate::emacs_core::eval::specpdl_guard_drop_leak_count(), 0);
}

/// Closure-scoped contract (GNU `src/window.c:4116-4120, 4326`,
/// `src/eval.c:1423-1460, 3940-3964`): `with_change_pass` runs
/// `unwind-protect` + variable watcher on `Err(throw)` and `Err(signal)`,
/// preserves the original flow unless cleanup signals, and records at most
/// once even if an `'unlet` watcher panics during `finish`.
#[test]
fn change_pass_runs_unwind_protect_and_watcher_on_throw_signal_and_cleanup_precedence() {
    use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};

    let mut eval = crate::test_utils::new_context();
    eval.setup_thread_locals();
    let buffer = eval.edit.buffers.create_buffer("*cp-scope*");
    let frame = eval
        .frame_manager_mut()
        .create_frame("cp-scope", 800, 600, buffer);
    assert!(eval.frame_manager_mut().select_frame(frame));
    eval.eval_str(
        "(progn
           (defvar cp-scope-var 'outer)
           (setq cp-scope-log nil)
           (setq cp-cleanup-signal nil)
           (fset 'cp-scope-cleanup
                 (lambda ()
                   (setq cp-scope-log (cons 'unwind-protect cp-scope-log))
                   (if cp-cleanup-signal
                       (signal 'error '(\"cp-cleanup-wins\")))))
           (add-variable-watcher
            'cp-scope-var
            (lambda (_sym _newval op _where)
              (if (eq op 'unlet)
                  (setq cp-scope-log (cons 'watcher-unlet cp-scope-log)))))
           (add-variable-watcher
            'inhibit-redisplay
            (lambda (_sym _newval op _where)
              (if (eq op 'unlet)
                  (setq cp-scope-log (cons 'inhibit-redisplay-unlet cp-scope-log)))))
           t)",
    )
    .expect("setup");
    let sym = crate::emacs_core::intern::intern("cp-scope-var");
    let depth = eval.specpdl().len();

    // Err(throw)
    let err_throw = with_change_pass(&mut eval, |pass| {
        pass.record.mark_frames();
        pass.eval.try_specbind(sym, Value::symbol("inner"))?;
        let forms = Value::list(vec![Value::list(vec![Value::symbol("cp-scope-cleanup")])]);
        pass.eval
            .push_specpdl_with(|| crate::emacs_core::eval::SpecBinding::UnwindProtect {
                forms,
                lexenv: Value::NIL,
                eval_depth: None,
            });
        Err(crate::emacs_core::error::Flow::throw(
            Value::symbol("cp-tag"),
            Value::fixnum(21),
        ))
    })
    .expect_err("throw must propagate");
    let thrown = err_throw.as_throw().expect("expected throw");
    assert_eq!(thrown.tag, Value::symbol("cp-tag"));
    assert_eq!(thrown.value, Value::fixnum(21));
    assert_eq!(
        eval.eval_str("(nreverse cp-scope-log)").expect("log"),
        Value::list(vec![
            Value::symbol("unwind-protect"),
            Value::symbol("watcher-unlet"),
            Value::symbol("inhibit-redisplay-unlet"),
        ])
    );
    assert_eq!(eval.specpdl().len(), depth);

    // Err(signal)
    eval.eval_str("(setq cp-scope-log nil)").expect("reset");
    let err_sig = with_change_pass(&mut eval, |pass| {
        pass.eval.try_specbind(sym, Value::symbol("inner"))?;
        let forms = Value::list(vec![Value::list(vec![Value::symbol("cp-scope-cleanup")])]);
        pass.eval
            .push_specpdl_with(|| crate::emacs_core::eval::SpecBinding::UnwindProtect {
                forms,
                lexenv: Value::NIL,
                eval_depth: None,
            });
        Err(neovm_value::error::signal(
            neovm_value::error::LispCondition::Error,
            vec![Value::string("cp-body-sig")],
        ))
    })
    .expect_err("signal must propagate");
    assert_eq!(
        err_sig.as_signal().expect("signal").data,
        vec![Value::string("cp-body-sig")]
    );
    assert_eq!(
        eval.eval_str("(nreverse cp-scope-log)").expect("log"),
        Value::list(vec![
            Value::symbol("unwind-protect"),
            Value::symbol("watcher-unlet"),
            Value::symbol("inhibit-redisplay-unlet"),
        ])
    );
    assert_eq!(eval.specpdl().len(), depth);

    // Cleanup signal supersedes Err(throw) and Err(signal)
    eval.eval_str("(setq cp-cleanup-signal t)").expect("arm");
    for body_flow in [
        crate::emacs_core::error::Flow::throw(Value::symbol("cp-tag"), Value::fixnum(22)),
        neovm_value::error::signal(
            neovm_value::error::LispCondition::Error,
            vec![Value::string("cp-body-sig")],
        ),
    ] {
        let mut slot = Some(body_flow);
        eval.eval_str("(setq cp-scope-log nil)").expect("reset");
        let winning = with_change_pass(&mut eval, |pass| {
            pass.eval.try_specbind(sym, Value::symbol("inner"))?;
            let forms = Value::list(vec![Value::list(vec![Value::symbol("cp-scope-cleanup")])]);
            pass.eval
                .push_specpdl_with(|| crate::emacs_core::eval::SpecBinding::UnwindProtect {
                    forms,
                    lexenv: Value::NIL,
                    eval_depth: None,
                });
            Err(slot.take().expect("flow"))
        })
        .expect_err("cleanup signal must propagate");
        assert_eq!(
            winning.as_signal().expect("cleanup wins").data,
            vec![Value::string("cp-cleanup-wins")]
        );
        assert_eq!(eval.specpdl().len(), depth);
    }

    // Panicking watcher during finish must NOT double-run finish_record
    // (`change_stamp` advances strictly once).
    fn panic_on_unlet(
        _eval: &mut crate::emacs_core::eval::Context,
        args: Vec<Value>,
    ) -> EvalResult {
        if args.get(2) == Some(&Value::symbol("unlet")) {
            panic!("cp-finish-watcher-panic");
        }
        Ok(Value::NIL)
    }
    eval.register_subr(SubrSpec::new(
        "cp-finish-panic-watcher",
        NativeFn::ContextVec(panic_on_unlet),
        SubrArity::new(4, Some(4)),
    ));
    eval.eval_str(
        "(progn
           (setq cp-cleanup-signal nil)
           (add-variable-watcher 'inhibit-redisplay 'cp-finish-panic-watcher))",
    )
    .expect("add panic watcher");
    let stamp_before = eval
        .frame_manager()
        .get(frame)
        .expect("live frame")
        .change_stamp;
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = with_change_pass(&mut eval, |pass| {
            pass.record.mark_frames();
            Ok(Value::NIL)
        });
    }));
    assert!(caught.is_err());
    assert_eq!(
        eval.frame_manager()
            .get(frame)
            .expect("live frame")
            .change_stamp,
        stamp_before.next(),
        "finish_record must run at most once even when a cleanup watcher panics"
    );
    assert_eq!(eval.specpdl().len(), depth);
    assert_eq!(crate::emacs_core::eval::specpdl_guard_drop_leak_count(), 0);
}

/// End-to-end RED-FIRST regression (Census G4 #4): `redisplay_with_force_flow`
/// must propagate a cleanup signal from a specpdl binding pushed inside the
/// frontend callback instead of swallowing it in `RedisplayTransaction::drop`.
#[test]
fn change_pass_end_to_end_redisplay_propagates_cleanup_signal_instead_of_swallowing() {
    let mut eval = crate::test_utils::new_context();
    eval.setup_thread_locals();
    let buffer = eval.edit.buffers.create_buffer("*rt-e2e*");
    let frame = eval
        .frame_manager_mut()
        .create_frame("rt-e2e", 800, 600, buffer);
    assert!(eval.frame_manager_mut().select_frame(frame));
    eval.eval_str(
        "(progn
           (setq redisplay-skip-initial-frame nil)
           (defvar rt-e2e-var 'outer)
           (add-variable-watcher
            'rt-e2e-var
            (lambda (_sym _newval op _where)
              (if (eq op 'unlet)
                  (signal 'error '(\"rt-e2e-cleanup-boom\")))))
           t)",
    )
    .expect("setup");
    let sym = crate::emacs_core::intern::intern("rt-e2e-var");
    eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
        eval.try_specbind(sym, Value::symbol("inner"))
            .expect("bind inside redisplay callback");
    }));
    let depth = eval.specpdl().len();
    let flow = eval
        .redisplay_with_force_flow(true)
        .expect_err("cleanup watcher signal must propagate out of redisplay_with_force_flow");
    let sig = flow.as_signal().expect("expected signal");
    assert_eq!(sig.symbol, crate::emacs_core::intern::intern("error"));
    assert_eq!(sig.data, vec![Value::string("rt-e2e-cleanup-boom")]);
    assert_eq!(eval.specpdl().len(), depth);
    assert_eq!(crate::emacs_core::eval::specpdl_guard_drop_leak_count(), 0);
}

/// End-to-end RED-FIRST regression (Census G4 #3): a Rust panic inside the
/// echo-area preparer during `redisplay_with_force_flow` must NOT invoke
/// variable watchers on `inhibit-read-only` in `MiniDisplaySource::drop`.
#[test]
fn change_pass_end_to_end_mini_display_panic_does_not_run_watcher_in_drop() {
    let mut eval = crate::test_utils::new_context();
    eval.setup_thread_locals();
    let buffer = eval.edit.buffers.create_buffer("*mds-e2e*");
    let _echo_buf = eval.edit.buffers.create_buffer(" *Echo Area 0*");
    let frame = eval
        .frame_manager_mut()
        .create_frame("mds-e2e", 800, 600, buffer);
    assert!(eval.frame_manager_mut().select_frame(frame));
    eval.edit.buffers.set_current(buffer);
    eval.eval_str(
        "(progn
           (setq redisplay-skip-initial-frame nil)
           (setq mds-e2e-panic-unlet-calls 0)
           (add-variable-watcher
            'inhibit-read-only
            (lambda (_sym _newval op _where)
              (if (eq op 'unlet)
                  (setq mds-e2e-panic-unlet-calls (1+ mds-e2e-panic-unlet-calls)))))
           t)",
    )
    .expect("setup");
    eval.set_current_message(Some(neovm_value::heap_types::LispString::from_utf8(
        "hello",
    )));
    eval.redisplay_prepare_fn = Some(Box::new(|_eval, _req| {
        panic!("simulated e2e mini-display prepare panic");
    }));
    let depth = eval.specpdl().len();
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = eval.redisplay_with_force_flow(true);
    }));
    assert!(caught.is_err());
    assert_eq!(eval.specpdl().len(), depth);
    assert_eq!(eval.edit.buffers.current_buffer_id(), Some(buffer));
    assert_eq!(
        eval.obarray()
            .symbol_value_copied("mds-e2e-panic-unlet-calls"),
        Some(Value::fixnum(0)),
        "MiniDisplaySource Drop must not invoke watchers during Rust panic unwinding"
    );
    assert_eq!(crate::emacs_core::eval::specpdl_guard_drop_leak_count(), 0);
}
