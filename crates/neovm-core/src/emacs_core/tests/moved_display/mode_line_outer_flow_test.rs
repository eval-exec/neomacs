//! GNU's outer redisplay handler catches the `error` family, not all signals.

//! Re-homed from display::xdisp::tests (TEST-SUPPORT-DESIGN 1a, boot facade).
use crate::window::DisplayFrameManagerExt;
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::eval::save_scratch_gc_roots;
use neovm_value::value::Value;

#[test]
fn mode_line_outer_binding_signals_preserve_non_error_conditions_and_scopes() {
    if std::env::var_os("NEOVM_MODE_LINE_FLOW").is_none() {
        unsafe { std::env::set_var("NEOVM_MODE_LINE_FLOW", "1") };
    }
    crate::test_utils::init_test_tracing();
    let mut observed = Vec::new();
    for operation in ["let", "unlet"] {
        for condition in ["quit", "fx2-derived-quit", "fx2-non-error", "error"] {
            let mut eval = crate::test_utils::new_context();
            eval.set_variable("noninteractive", Value::NIL);
            eval.set_variable("inhibit-quit", Value::NIL);
            let bid = eval
                .edit
                .buffers
                .current_buffer_id()
                .expect("current buffer");
            eval.frame_manager_mut()
                .create_frame("fx2-outer-signal", 80, 24, bid);
            eval.eval_str(
                "(put 'fx2-derived-quit 'error-conditions '(fx2-derived-quit quit))
                 (put 'fx2-non-error 'error-conditions '(fx2-non-error))
                 (setq pre-redisplay-function nil)
                 (setq fx2-outer-format '(\"before\" (:eval \"body\") \"after\"))",
            )
            .expect("condition hierarchy and format");
            // Settle the new frame's initial GNU window-change hooks before
            // installing the `inhibit-quit` watcher, so the watcher observes
            // the outer mode-line binding inside `redisplay_fn`.
            eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(|eval| {
                eval.accept_all_frames_for_test();
            }));
            eval.redisplay_with_force(true)
                .expect("settle initial frame window-change hooks");
            eval.invalidate_redisplay();
            eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(|eval| {
                eval.set_variable("fx2-outer-callback-hit", Value::T);
                let frame = eval
                    .frame_manager()
                    .selected_frame()
                    .expect("selected frame");
                let window = Value::make_window(frame.selected_window.0);
                let format = eval
                    .obarray_view()
                    .symbol_value_copied("fx2-outer-format")
                    .unwrap();
                crate::emacs_core::xdisp::format_mode_line_for_display_with_sources(
                    eval,
                    format,
                    window,
                    Value::NIL,
                    80,
                );
            }));
            let roots = save_scratch_gc_roots();
            let specpdl = eval.specpdl().len();
            let selected = eval
                .frame_manager()
                .selected_frame()
                .unwrap()
                .selected_window;
            let expression = format!(
                "(let ((watcher (lambda (symbol new-value operation where)
                                 (if (eq operation '{operation})
                                     (progn
                                       (setq fx2-outer-watched operation)
                                       (signal '{condition} nil))))))
                   (unwind-protect
                       (progn
                         (add-variable-watcher 'inhibit-quit watcher)
                         (condition-case err (redisplay t) (t (car err))))
                     (remove-variable-watcher 'inhibit-quit watcher)))"
            );
            let result = eval
                .eval_str(&expression)
                .expect("outer handler receives signal");
            assert!(eval.eval_str("fx2-outer-callback-hit").unwrap().is_t());
            assert_eq!(
                eval.eval_str("fx2-outer-watched")
                    .unwrap()
                    .as_bare_symbol_name(),
                Some(operation)
            );
            observed.push((
                operation,
                condition,
                result.as_bare_symbol_name().unwrap().to_owned(),
            ));
            assert_eq!(eval.specpdl().len(), specpdl, "{operation} {condition}");
            assert_eq!(save_scratch_gc_roots(), roots, "{operation} {condition}");
            assert_eq!(eval.edit.buffers.current_buffer_id(), Some(bid));
            assert_eq!(
                eval.frame_manager()
                    .selected_frame()
                    .unwrap()
                    .selected_window,
                selected
            );
            assert!(eval.redisplay_fn.is_some(), "redisplay callback restored");
            assert!(
                !eval.has_mode_line_display_flow(),
                "outer handler drained original Flow"
            );
            // GNU's unlet watcher runs before storing the restored value;
            // a signal there leaves the inhibition at t even after popping.
            let inhibition = eval.eval_str("inhibit-quit").unwrap();
            assert_eq!(inhibition.is_t(), operation == "unlet");
        }
    }
    for (operation, condition, observed) in observed {
        // GNU xdisp.c's outer `list_of_error` catches only error ancestry;
        // the inner Qt handler is absent during binding and unbinding.
        let expected = if condition == "error" { "t" } else { condition };
        assert_eq!(
            observed, expected,
            "{operation} watcher signaling {condition}"
        );
    }
}
