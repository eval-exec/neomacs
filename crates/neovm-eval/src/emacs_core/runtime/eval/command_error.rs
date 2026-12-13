//! GNU's unhandled-error reporter (`cmd_error_internal` /
//! `command-error-default-function`) as evaluator methods.
//!
//! A report starts from a signal, but rendering it needs the printer and
//! delivering it needs the evaluator (the Lisp `command-error-function`,
//! shutdown hooks, and the minibuffer-quit exception). These methods
//! therefore live with the evaluator; the bottom `error` module keeps only
//! the typed payloads.

use neovm_value::error::{EvalResult, Flow, SignalData, expect_args};
use neovm_value::intern::intern;
use neovm_value::value::Value;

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

    /// GNU `cmd_error_internal`: hand DATA and CONTEXT to
    /// `command-error-function`, which reports it.
    ///
    /// Returns `Flow::Shutdown` when the report is fatal, which is how a batch
    /// session dies on an unhandled error; the caller must propagate it rather
    /// than resume the work the error escaped from.
    #[doc(hidden)]
    pub fn report_command_error(&mut self, data: Value, context: &str) -> Result<(), Flow> {
        // GNU clears quit-flag and sets inhibit-quit around the report, so a
        // pending C-g cannot interrupt the reporting of an earlier error.
        // Owner-scoped write: consumes ONLY this owner's presses, never a
        // `ParallelActive` peer's press (#18052 r5 Finding B).
        self.overwrite_owned_quit_flag(Value::NIL);
        self.assign("inhibit-quit", Value::T);

        // GNU `cmd_error_internal` dereferences `Vcommand_error_function`
        // (`src/keyboard.c:1041-1042`), which the swap-in keeps equal to the
        // current buffer's binding; `lisp/simple.el` localises it. Ledger 196.
        let handler = self
            .variables()
            .value_in_buffer_by_name(self.edit.buffers.current_buffer(), "command-error-function")
            .unwrap_or(Value::NIL);
        let context_value = Value::string(context);
        // GNU's variable defaults to the C function itself, so its handler is
        // always callable. Ours is preset to help.el's wrapper at bootstrap,
        // which only becomes callable once help.el is loaded -- before that
        // (and in a bare evaluator) the default report IS the behavior the
        // variable names, so call it directly rather than signalling
        // void-function while reporting an error.
        if handler.is_truthy() && self.function_value_is_callable(&handler) {
            self.apply(handler, vec![data, context_value, Value::NIL])
                .map(|_| ())
        } else {
            self.command_error_default_report(data, context_value)
        }
    }

    /// GNU `command-error-default-function` (keyboard.c:1049-1101). Batch and
    /// pre-display sessions write the diagnostic to stderr and exit -1 (status
    /// 255); a live session messages it and carries on.
    #[doc(hidden)]
    pub fn command_error_default_report(
        &mut self,
        data: Value,
        context: Value,
    ) -> Result<(), Flow> {
        let symbol_mode = self.symbol_mode();
        let context_text = context.as_utf8_str().unwrap_or_default().to_string();
        // GNU guards this branch with `!is_minibuffer_quit` (keyboard.c:1064):
        // aborting a minibuffer reports like any other quit but must never take
        // the session down, not even before the first frame is displayed.
        let is_minibuffer_quit = data.is_cons()
            && data
                .cons_car()
                .as_symbol_id(symbol_mode)
                .is_some_and(|symbol| {
                    neovm_value::errors::signal_matches_hierarchical_sym(
                        &self.obarray,
                        symbol,
                        intern("minibuffer-quit"),
                        self.symbol_mode(),
                    )
                });
        if !is_minibuffer_quit && self.noninteractive() {
            let rendered = self.error_data_message(data);
            eprint!("{context_text}");
            let _ = rendered.write_stderr();
            eprintln!();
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
        // GNU `Fcommand_error_default_function` (keyboard.c:1093-1103):
        // clear the echo area without running `echo-area-clear-hook`, close
        // any `*Messages*` fragment, then either ding for a minibuffer quit
        // or discard queued input and ring the bell.  A key already waiting
        // when the command signalled must never run after the report.
        let _ = self.clear_echo_area_message_with_hook(false)?;
        self.message_log_maybe_newline();
        if is_minibuffer_quit {
            self.ding(Value::T)?;
        } else {
            self.discard_input()?;
            self.bitch_at_user()?;
        }
        let rendered = self.error_data_message(data);
        let text = format!("{context_text}{}", rendered.as_lisp_text());
        // keyboard.c:1100 writes this text through `print_error_message`.
        // `message` would treat it as a format string, so `(error "100% done")`
        // signals "Not enough arguments for format string" and logs nothing.
        crate::emacs_core::builtins::misc_pure::builtin_message(
            self,
            &[Value::string("%s"), Value::string(text)],
        )?;
        Ok(())
    }

    /// GNU `print_error_message`'s message half: `error-message-string` of the
    /// `(SYMBOL . DATA)` pair.
    #[doc(hidden)]
    pub fn error_data_message(&mut self, data: Value) -> crate::emacs_core::print::LispPrinted {
        let text = match crate::emacs_core::print::builtin_error_message_string(self, vec![data]) {
            Ok(text) => text
                .as_utf8_str()
                .map(|s| s.to_string())
                .unwrap_or_else(|| "peculiar error".to_string()),
            Err(_) => "peculiar error".to_string(),
        };
        crate::emacs_core::print::LispPrinted::from_printer(text)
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
    args: Vec<Value>,
) -> EvalResult {
    expect_args("command-error-default-function", &args, 3)?;
    eval.command_error_default_report(args[0], args[1])?;
    Ok(Value::NIL)
}
