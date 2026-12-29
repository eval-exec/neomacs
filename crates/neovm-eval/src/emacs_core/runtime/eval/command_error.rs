//! GNU's unhandled-error reporter (`cmd_error_internal` /
//! `command-error-default-function`) as evaluator methods.
//!
//! A report starts from a signal, but rendering it needs the printer and
//! delivering it needs the evaluator (the Lisp `command-error-function`,
//! shutdown hooks, and the minibuffer-quit exception). These methods
//! therefore live with the evaluator; the bottom `error` module keeps only
//! the typed payloads.

use super::bell::MacroOnBell;
use neovm_value::emacs_char::to_utf8_lossy;
use neovm_value::error::{EvalResult, Flow, SignalData, expect_args};
use neovm_value::heap_types::LispString;
use neovm_value::intern::{SymId, intern};
use neovm_value::value::Value;

/// Non-copyable, lifetime-scoped capability token proving that the caller is
/// executing inside [`super::Context::with_specbound_inhibit_quit`], which
/// already holds an active `specbind (Qinhibit_quit, Qt)` and unconditionally
/// unwinds it on every exit path. Because it is neither `Copy` nor `Clone` and
/// is handed out only by shared reference (`&InhibitQuitBoundToken`), the
/// borrow checker statically prevents it from outliving the active binding.
#[derive(Debug)]
pub struct InhibitQuitBoundToken(());

/// How `quit-flag` and `inhibit-quit` are managed across
/// [`super::Context::report_command_error`].
#[derive(Clone, Copy, Debug)]
pub enum CommandErrorQuitPolicy<'a> {
    /// GNU `cmd_error` (`src/keyboard.c:1005-1018`): top-level command-loop
    /// recovery clears `quit-flag` and writes `Vinhibit_quit = Qt` while
    /// reporting, then resets both `quit-flag` and `Vinhibit_quit` to `nil`
    /// on normal return from `command-error-function`. If
    /// `command-error-function` itself signals, throws, or shuts down, control
    /// unwinds past the reset (matching GNU Emacs 31.1).
    ResetTopLevel,
    /// GNU `read_process_output_error_handler` / `exec_sentinel_error_handler`
    /// (`src/process.c:6206-6214, 6537, 7785-7797, 7826, 7860`): caller already
    /// holds the single `specbind (Qinhibit_quit, Qt)` via
    /// [`super::Context::with_specbound_inhibit_quit`], so reporting clears
    /// owned `quit-flag`, writes `Vinhibit_quit = Qt` without a second
    /// `specbind` (preserving single-cycle watcher parity), re-asserts
    /// `Vinhibit_quit = Qt` on normal return, and lets the enclosing scope
    /// unwind `inhibit-quit` once on every exit path.
    WithinSpecbind(&'a InhibitQuitBoundToken),
    /// Self-contained specbind wrapper for callers not already inside
    /// [`super::Context::with_specbound_inhibit_quit`]: enters a specbound
    /// `inhibit-quit = t` scope, runs [`Self::WithinSpecbind`], and restores
    /// the prior `inhibit-quit` binding on every exit path (normal return,
    /// signal, or throw).
    RestoreBinding,
}

/// GNU's `cmd_error_internal` / `command-error-default-function` (keyboard.c:
/// 1030-1101): report an error that no Lisp handler caught, under a context
/// string naming where it happened.
///
/// This is the shared reporter. Its callers are the command loop and the
/// process filter/sentinel boundaries, which GNU routes through the very same
/// function so that "error in process filter: ..." reads like every other
/// unhandled-error report and obeys the same batch fatality.
impl super::Context {
    /// The `(SYMBOL . DATA)` value GNU hands to `command-error-function`.
    #[doc(hidden)]
    pub fn signal_error_data_value(&self, sig: &SignalData) -> Value {
        let payload = match (&sig.raw_data, sig.data.is_empty()) {
            (Some(raw), _) => *raw,
            (None, true) => Value::NIL,
            (None, false) => Value::list(sig.data.clone()),
        };
        Value::cons(Value::from_sym_id(sig.symbol), payload)
    }

    /// Run `body` with `inhibit-quit` specbound to `t`, unconditionally
    /// unwinding that single binding on every exit path and handing `body` a
    /// scoped `&InhibitQuitBoundToken` reference proving the binding is active.
    #[doc(hidden)]
    pub fn with_specbound_inhibit_quit(
        &mut self,
        body: impl FnOnce(&mut Self, &InhibitQuitBoundToken) -> Result<(), Flow>,
    ) -> Result<(), Flow> {
        let specpdl_count = self.specpdl().len();
        let sym = self.inhibit_quit_symbol;
        self.try_specbind_or_unwind_to(specpdl_count, sym, Value::T)?;
        let token = InhibitQuitBoundToken(());
        let result = body(self, &token).map(|()| Value::NIL);
        self.unbind_to_with_result(specpdl_count, result)
            .map(|_| ())
    }

    /// GNU `cmd_error_internal`: hand DATA and CONTEXT to
    /// `command-error-function`, which reports it under `policy`.
    ///
    /// Returns `Flow::Shutdown` when the report is fatal, which is how a batch
    /// session dies on an unhandled error; the caller must propagate it rather
    /// than resume the work the error escaped from.
    #[doc(hidden)]
    pub fn report_command_error(
        &mut self,
        data: Value,
        context: &str,
        policy: CommandErrorQuitPolicy<'_>,
    ) -> Result<(), Flow> {
        // Root `data` across any `inhibit-quit` variable watchers (in
        // `RestoreBinding`) and across `Value::string(context)` allocation in
        // `dispatch_command_error_handler`.
        let gc_roots = self.save_specpdl_roots();
        self.push_specpdl_root(data);
        let outcome = match policy {
            CommandErrorQuitPolicy::ResetTopLevel => {
                // GNU `cmd_error_internal` (`src/keyboard.c:1032-1044`) clears
                // `Vquit_flag` and writes `Vinhibit_quit = Qt` directly (never
                // touching `lexenv` and never creating a buffer-local binding
                // under `make-variable-buffer-local`).
                // Owner-scoped write: consumes ONLY this owner's presses, never
                // a `ParallelActive` peer's press (#18052 r5 Finding B).
                self.overwrite_owned_quit_flag(Value::NIL);
                self.set_inhibit_quit_value(Value::T);
                // GNU `cmd_error` (`src/keyboard.c:1010-1015`): if
                // `command-error-function` itself signals, throws, or shuts
                // down, control unwinds past the reset below.
                match self.dispatch_command_error_handler(data, context) {
                    Ok(()) => {
                        self.overwrite_owned_quit_flag(Value::NIL);
                        self.set_inhibit_quit_value(Value::NIL);
                        Ok(())
                    }
                    Err(flow) => Err(flow),
                }
            }
            CommandErrorQuitPolicy::WithinSpecbind(_token) => {
                // Caller already holds `specbind (Qinhibit_quit, Qt)` (proven
                // by `_token`). Clear owned `quit-flag` AFTER the specbind is
                // in place, assert `Vinhibit_quit = Qt`, dispatch, and
                // re-assert `Vinhibit_quit = Qt` on normal return (matching GNU
                // `src/process.c:6208-6209, 7791-7792`) before the enclosing
                // `with_specbound_inhibit_quit` unwinds the single binding.
                self.overwrite_owned_quit_flag(Value::NIL);
                self.set_inhibit_quit_value(Value::T);
                match self.dispatch_command_error_handler(data, context) {
                    Ok(()) => {
                        self.set_inhibit_quit_value(Value::T);
                        Ok(())
                    }
                    Err(flow) => Err(flow),
                }
            }
            CommandErrorQuitPolicy::RestoreBinding => {
                self.with_specbound_inhibit_quit(|ctx, token| {
                    ctx.report_command_error(
                        data,
                        context,
                        CommandErrorQuitPolicy::WithinSpecbind(token),
                    )
                })
            }
        };
        self.restore_specpdl_roots(gc_roots);
        outcome
    }

    fn dispatch_command_error_handler(&mut self, data: Value, context: &str) -> Result<(), Flow> {
        // GNU `cmd_error_internal` dereferences `Vcommand_error_function`
        // (`src/keyboard.c:1041-1042`), which the swap-in keeps equal to the
        // current buffer's binding; `lisp/simple.el` localises it. Ledger 196.
        let handler = self
            .variables()
            .value_in_buffer_by_name(self.edit.buffers.current_buffer(), "command-error-function")
            .unwrap_or(Value::NIL);
        let context_value = Value::string(context);
        // GNU: "The immediate context is not interesting for Quits, since they
        // are asynchronous."
        let caller = if self.error_data_has_condition(data, intern("quit")) {
            Value::NIL
        } else {
            self.signaling_function
        };
        // GNU's variable defaults to the C function itself, so its handler is
        // always callable. Ours is preset to help.el's wrapper at bootstrap,
        // which only becomes callable once help.el is loaded -- before that
        // (and in a bare evaluator) the default report IS the behavior the
        // variable names, so call it directly rather than signalling
        // void-function while reporting an error.
        if handler.is_truthy() && self.function_value_is_callable(&handler) {
            self.apply(handler, vec![data, context_value, caller])?;
        } else {
            self.command_error_default_report(data, context_value, caller)?;
        }
        self.signaling_function = Value::NIL;
        Ok(())
    }

    /// Whether CONDITION is one of the `error-conditions` of the error DATA.
    fn error_data_has_condition(&self, data: Value, condition: SymId) -> bool {
        let symbol_mode = self.symbol_mode();
        data.is_cons()
            && data
                .cons_car()
                .as_symbol_id(symbol_mode)
                .is_some_and(|symbol| {
                    neovm_value::errors::signal_matches_hierarchical_sym(
                        &self.obarray,
                        symbol,
                        condition,
                        symbol_mode,
                    )
                })
    }

    /// GNU `command-error-default-function` (keyboard.c:1049-1101). Batch and
    /// pre-display sessions write the diagnostic to stderr and exit -1 (status
    /// 255); a live session messages it and carries on.
    #[doc(hidden)]
    pub fn command_error_default_report(
        &mut self,
        data: Value,
        context: Value,
        caller: Value,
    ) -> Result<(), Flow> {
        let context = self
            .lisp_string(context)
            .cloned()
            .unwrap_or_else(|| LispString::from_unibyte(Vec::new()));
        // GNU guards this branch with `!is_minibuffer_quit` (keyboard.c:1064):
        // aborting a minibuffer reports like any other quit but must never take
        // the session down, not even before the first frame is displayed.
        let is_minibuffer_quit = self.error_data_has_condition(data, intern("minibuffer-quit"));
        if !is_minibuffer_quit && self.noninteractive() {
            self.log_signaling_function(caller);
            let rendered = self.error_data_message(data);
            eprintln!(
                "{}{}",
                to_utf8_lossy(context.as_bytes()),
                to_utf8_lossy(rendered.as_bytes())
            );
            // GNU calls Fkill_emacs (-1) here, which runs kill-emacs-hook and
            // exits with status 255. Same path as the kill-emacs builtin: the
            // guarded shutdown boundary owns status 255 before its hooks and
            // records the exit code before the flow unwinds.
            return self
                .shutdown_with_hooks(super::ShutdownRequest {
                    exit_code: -1,
                    restart: false,
                })
                .map(|_| ());
        }
        self.clear_echo_area_message()?;
        self.message_log_maybe_newline()?;
        // GNU keyboard.c:1086-1099. Quitting a minibuffer only beeps; any
        // other error also discards what the user typed ahead and ends the
        // definition of a keyboard macro.
        if is_minibuffer_quit {
            self.ding(MacroOnBell::Continue)?;
        } else {
            self.discard_input();
            self.ding(MacroOnBell::Terminate)?;
        }
        self.print_error_message_to_echo_area(data, &context, caller)
    }

    /// GNU `print_error_message` (`src/print.c:1069-1170`) with the stream `t`.
    fn print_error_message_to_echo_area(
        &mut self,
        data: Value,
        context: &LispString,
        caller: Value,
    ) -> Result<(), Flow> {
        self.print_to_echo_area(context);
        self.log_signaling_function(caller);
        // The text of a user-error keeps its properties, such as the faces of
        // key hints, so `message3` shows it.
        if let Some(text) = self.user_error_text(data) {
            // `message3` must not end the line after the caller's name.
            self.set_message_log_need_newline(false);
            return self.message3(text);
        }
        let rendered = self.error_data_message(data);
        self.print_to_echo_area(&rendered);
        Ok(())
    }

    /// What GNU's printer does with TEXT when `standard-output` is `t`.
    fn print_to_echo_area(&mut self, text: &LispString) {
        if !text.as_bytes().is_empty() {
            self.append_to_log_fragment(text);
            self.append_echo_area_print_lisp_string(text);
        }
    }

    /// "If we know from where the error was signaled, show it in *Messages*"
    /// (GNU `src/print.c:1078-1090`).
    fn log_signaling_function(&mut self, caller: Value) {
        if caller.is_nil() {
            return;
        }
        if let Some(name) = caller.as_symbol_lisp_string(self.symbol_mode()) {
            let text = name.concat(&LispString::from_unibyte(b": ".to_vec()));
            self.append_to_log_fragment(&text);
        }
    }

    /// The text of a `user-error` whose data is one string.
    fn user_error_text(&self, data: Value) -> Option<Value> {
        if !data.is_cons()
            || !data
                .cons_car()
                .is_symbol_named("user-error", self.symbol_mode())
        {
            return None;
        }
        let tail = data.cons_cdr();
        (tail.is_cons() && tail.cons_cdr().is_nil() && tail.cons_car().is_string())
            .then(|| tail.cons_car())
    }

    /// GNU `print_error_message`'s message half: `error-message-string` of the
    /// `(SYMBOL . DATA)` pair.
    #[doc(hidden)]
    pub fn error_data_message(&mut self, data: Value) -> LispString {
        crate::emacs_core::print::builtin_error_message_string(self, &[data])
            .ok()
            .and_then(|text| self.lisp_string(text).cloned())
            .unwrap_or_else(|| LispString::from_utf8("peculiar error"))
    }
}

/// `(command-error-default-function DATA CONTEXT CALLER)` -> nil
///
/// GNU keyboard.c:1049-1101. Batch and pre-display sessions print the
/// diagnostic to stderr and exit with status 255; a live session messages it.
/// help.el's `help-command-error-confusable-suggestions` delegates here, so
/// this is what every unhandled command/filter/sentinel error is reported by.
#[doc(hidden)]
pub fn builtin_command_error_default_function(
    eval: &mut super::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("command-error-default-function", &args, 3)?;
    eval.command_error_default_report(args[0], args[1], args[2])?;
    Ok(Value::NIL)
}

#[cfg(test)]
mod command_error_quit_policy_tests {
    use super::CommandErrorQuitPolicy;
    use crate::emacs_core::eval::Context;
    use neovm_value::value::Value;

    #[test]
    fn reset_top_level_inhibits_during_handler_and_matches_gnu_on_return_and_unwind() {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        ctx.set_variable("noninteractive", Value::NIL);
        ctx.eval_str(
            "(progn
               (setq observed-inhibit-quit nil)
               (setq observed-quit-flag 'unset)
               (setq inhibit-quit t)
               (setq quit-flag t)
               (setq command-error-function
                     (lambda (_data _ctx _caller)
                       (setq observed-inhibit-quit inhibit-quit)
                       (setq observed-quit-flag quit-flag))))",
        )
        .expect("install observer handler");
        assert!(ctx.is_inhibit_quit_live());
        assert!(ctx.quit_requested.load_global_quit_flags().inhibit_quit);

        let data = Value::cons(
            Value::symbol("user-error"),
            Value::list(vec![Value::string("boom")]),
        );
        ctx.report_command_error(data, "", CommandErrorQuitPolicy::ResetTopLevel)
            .expect("normal report");

        assert_eq!(
            ctx.eval_str("observed-inhibit-quit").unwrap(),
            Value::T,
            "inhibit-quit must be t while command-error-function executes"
        );
        assert_eq!(
            ctx.eval_str("observed-quit-flag").unwrap(),
            Value::NIL,
            "quit-flag must be cleared before command-error-function executes"
        );
        assert_eq!(
            ctx.eval_str("inhibit-quit").unwrap(),
            Value::NIL,
            "inhibit-quit must be reset to nil after top-level command error (even when t beforehand)"
        );
        assert_eq!(
            ctx.eval_str("(default-value 'inhibit-quit)").unwrap(),
            Value::NIL,
            "(default-value 'inhibit-quit) must be nil after top-level command error"
        );
        assert!(
            !ctx.is_inhibit_quit_live(),
            "cached Context::is_inhibit_quit_live must be false after ResetTopLevel"
        );
        assert!(
            !ctx.quit_requested.load_global_quit_flags().inhibit_quit,
            "global_quit_flags.inhibit_quit must be false after ResetTopLevel"
        );
        assert_eq!(
            ctx.eval_str("quit-flag").unwrap(),
            Value::NIL,
            "quit-flag must be nil after top-level command error"
        );

        // GNU `cmd_error` (`src/keyboard.c:1010-1015`): if `command-error-function`
        // itself signals or throws, control unwinds past `Vinhibit_quit = Qnil`,
        // leaving `inhibit-quit` at `t` until an outer recovery handler runs.
        ctx.eval_str(
            "(setq command-error-function
                   (lambda (_data _ctx _caller) (signal 'error '(\"handler failed\"))))",
        )
        .expect("install failing handler");
        assert!(
            ctx.report_command_error(data, "", CommandErrorQuitPolicy::ResetTopLevel)
                .is_err(),
            "handler signal propagates"
        );
        assert_eq!(
            ctx.eval_str("inhibit-quit").unwrap(),
            Value::T,
            "GNU parity: signaling command-error-function unwinds past ResetTopLevel's post-reset"
        );
        assert!(ctx.is_inhibit_quit_live());

        // Reset via normal report, then test throw from handler.
        ctx.eval_str(
            "(setq command-error-function
                   (lambda (_data _ctx _caller) (throw 'escape 'escaped)))",
        )
        .expect("install throwing handler");
        ctx.set_inhibit_quit_value(Value::NIL);
        assert!(
            ctx.report_command_error(data, "", CommandErrorQuitPolicy::ResetTopLevel)
                .is_err(),
            "handler throw propagates"
        );
        assert_eq!(
            ctx.eval_str("inhibit-quit").unwrap(),
            Value::T,
            "GNU parity: throwing command-error-function unwinds past ResetTopLevel's post-reset"
        );
    }

    #[test]
    fn reset_top_level_ignores_lexenv_and_does_not_create_buffer_local_under_make_variable_buffer_local()
     {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        ctx.set_variable("noninteractive", Value::NIL);

        // Part 1: Under `(make-variable-buffer-local 'inhibit-quit)` and a buffer switch
        // inside `command-error-function`, GNU's direct `Vinhibit_quit = Qt/Qnil` write
        // must NOT create buffer-local bindings in either buffer.
        ctx.eval_str(
            r#"(progn
                 (make-variable-buffer-local 'inhibit-quit)
                 (setq b1 (get-buffer-create " *1271-b1*"))
                 (setq b2 (get-buffer-create " *1271-b2*"))
                 (set-buffer b1)
                 (setq observed-during nil)
                 (setq command-error-function
                       (lambda (_data _ctx _caller)
                         (setq observed-during (list inhibit-quit (local-variable-p 'inhibit-quit b1)))
                         (set-buffer b2))))"#,
        )
        .expect("setup buffer-local inhibit-quit");

        let data = Value::cons(
            Value::symbol("user-error"),
            Value::list(vec![Value::string("bufswitch")]),
        );
        ctx.report_command_error(data, "", CommandErrorQuitPolicy::ResetTopLevel)
            .expect("report across buffer switch");

        let check = ctx
            .eval_str(
                "(list observed-during
                       inhibit-quit
                       (default-value 'inhibit-quit)
                       (local-variable-p 'inhibit-quit b1)
                       (local-variable-p 'inhibit-quit b2))",
            )
            .expect("inspect buffer-local state");
        assert_eq!(
            crate::emacs_core::print::print_value(&check),
            "((t nil) nil nil nil nil)",
            "C-slot Vinhibit_quit write must not create spurious buffer-locals across buffer switches"
        );

        // Part 2: Lexical `inhibit-quit` in `ctx.lexenv` must NOT hijack `report_command_error`.
        ctx.eval_str(
            "(setq command-error-function (lambda (_data _ctx _caller) (setq observed-dyn inhibit-quit)))",
        )
        .expect("install dyn observer");
        let saved_lexenv = ctx.lexenv;
        let lex_cell = Value::cons(Value::symbol("inhibit-quit"), Value::symbol("lex-val"));
        ctx.lexenv = Value::cons(lex_cell, Value::NIL);
        ctx.report_command_error(data, "", CommandErrorQuitPolicy::ResetTopLevel)
            .expect("report under lexenv");
        ctx.lexenv = saved_lexenv;
        assert_eq!(
            lex_cell.cons_cdr(),
            Value::symbol("lex-val"),
            "lexical binding for inhibit-quit must remain untouched"
        );
        assert_eq!(ctx.eval_str("observed-dyn").unwrap(), Value::T);
        assert_eq!(ctx.eval_str("inhibit-quit").unwrap(), Value::NIL);
    }

    #[test]
    fn restore_binding_and_within_specbind_restore_on_return_signal_throw_with_single_watcher_cycle()
     {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        ctx.set_variable("noninteractive", Value::NIL);
        ctx.eval_str(
            "(progn
               (setq observed-inhibit-quit nil)
               (setq command-error-function
                     (lambda (_data _ctx _caller)
                       (setq observed-inhibit-quit inhibit-quit))))",
        )
        .expect("install observer handler");

        let data = Value::cons(
            Value::symbol("error"),
            Value::list(vec![Value::string("filter")]),
        );
        // Case 1: top-level inhibit-quit is nil -> t during report -> restored to nil.
        ctx.report_command_error(
            data,
            "error in process filter: ",
            CommandErrorQuitPolicy::RestoreBinding,
        )
        .expect("filter error report");
        assert_eq!(ctx.eval_str("observed-inhibit-quit").unwrap(), Value::T);
        assert_eq!(ctx.eval_str("inhibit-quit").unwrap(), Value::NIL);
        assert!(!ctx.is_inhibit_quit_live());

        // Case 2: enclosing dynamic binding inhibit-quit=t -> preserved as t.
        let depth = ctx.specpdl().len();
        let sym = ctx.inhibit_quit_symbol;
        ctx.try_specbind_or_unwind_to(depth, sym, Value::T).unwrap();
        ctx.report_command_error(
            data,
            "error in process sentinel: ",
            CommandErrorQuitPolicy::RestoreBinding,
        )
        .expect("sentinel error report under inhibit-quit=t");
        assert_eq!(ctx.eval_str("inhibit-quit").unwrap(), Value::T);
        let _ = ctx.unbind_to_with_result(depth, Ok(Value::NIL));
        assert_eq!(ctx.eval_str("inhibit-quit").unwrap(), Value::NIL);

        // Case 3: RestoreBinding still unwinds inhibit-quit when command-error-function signals or throws.
        ctx.eval_str(
            "(setq command-error-function
                   (lambda (_data _ctx _caller) (signal 'error '(\"handler failed\"))))",
        )
        .expect("install signaling handler");
        assert!(
            ctx.report_command_error(
                data,
                "error in process filter: ",
                CommandErrorQuitPolicy::RestoreBinding,
            )
            .is_err()
        );
        assert_eq!(
            ctx.eval_str("inhibit-quit").unwrap(),
            Value::NIL,
            "RestoreBinding must restore inhibit-quit to nil after handler signal"
        );

        ctx.eval_str(
            "(setq command-error-function
                   (lambda (_data _ctx _caller) (throw 'escape 'done)))",
        )
        .expect("install throwing handler");
        assert!(
            ctx.report_command_error(
                data,
                "error in process filter: ",
                CommandErrorQuitPolicy::RestoreBinding,
            )
            .is_err()
        );
        assert_eq!(
            ctx.eval_str("inhibit-quit").unwrap(),
            Value::NIL,
            "RestoreBinding must restore inhibit-quit to nil after handler throw"
        );

        // Case 4: `with_specbound_inhibit_quit` + `WithinSpecbind` fires only ONE let/unlet watcher cycle.
        ctx.eval_str(
            "(progn
               (setq watcher-ops nil)
               (setq command-error-function (lambda (_data _ctx _caller) nil))
               (add-variable-watcher
                'inhibit-quit
                (lambda (_sym _newval op _where)
                  (setq watcher-ops (cons op watcher-ops)))))",
        )
        .expect("install inhibit-quit watcher");
        ctx.with_specbound_inhibit_quit(|ctx, token| {
            ctx.report_command_error(
                data,
                "error in process filter: ",
                CommandErrorQuitPolicy::WithinSpecbind(token),
            )
        })
        .expect("WithinSpecbind report");
        let let_unlet_counts = ctx
            .eval_str(
                "(let ((lets 0) (unlets 0) (tail watcher-ops))
                   (while tail
                     (if (eq (car tail) 'let) (setq lets (+ lets 1)))
                     (if (eq (car tail) 'unlet) (setq unlets (+ unlets 1)))
                     (setq tail (cdr tail)))
                   (list lets unlets))",
            )
            .expect("count let/unlet watcher ops");
        assert_eq!(
            crate::emacs_core::print::print_value(&let_unlet_counts),
            "(1 1)",
            "WithinSpecbind must reuse the enclosing specbind with a single let/unlet cycle"
        );
        assert_eq!(ctx.eval_str("inhibit-quit").unwrap(), Value::NIL);
    }
}
