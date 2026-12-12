//! GNU's bell primitives (`ring_bell`, `bitch_at_user`, `ding`) as
//! evaluator methods.
//!
//! They are Lisp-visible behavior the error reporter needs
//! (`Fcommand_error_default_function`, keyboard.c:1093-1103), so they live
//! with the evaluator. The selected terminal's `ring_bell_hook` is a display
//! host effect Neomacs does not expose yet; without a `ring-bell-function`
//! the interactive bell is therefore silent, exactly as the pre-existing
//! `auto_save_error` path documents. Batch ringing writes BEL through
//! `putchar`, which the evaluator owns.

use neovm_value::error::Flow;
use neovm_value::intern::intern;
use neovm_value::value::Value;

impl super::Context {
    /// GNU `ring_bell` (src/terminal.c:56-79), the direct call both
    /// `auto_save_error` (src/fileio.c:6239) and `ding` make.
    ///
    /// A non-nil `ring-bell-function` is called with no arguments while the
    /// variable is set to nil: GNU assigns the C variable WITHOUT specbind, so
    /// a failing function leaves it nil and cannot loop through itself; the
    /// original value is restored only when the call returns normally, and an
    /// error from the function propagates to the caller. With no function,
    /// GNU calls the selected terminal's `ring_bell_hook`.
    #[doc(hidden)]
    pub fn ring_bell(&mut self) -> Result<(), Flow> {
        let symbol = intern("ring-bell-function");
        // GNU reads and writes the C variable Vring_bell_function, which
        // carries the CURRENT binding of the special variable: a dynamic
        // `let` writes it through specbind, and a buffer-local value is
        // swapped in for the current buffer.
        let function = self
            .visible_runtime_variable_value_by_id(symbol)
            .ok()
            .flatten()
            .unwrap_or(Value::NIL);
        if function.is_nil() {
            return Ok(());
        }
        let roots = self.save_specpdl_roots();
        self.push_specpdl_root(function);
        let mut result = self.set_internal_after_watchers(
            symbol,
            Value::NIL,
            neovm_value::symbol::SetInternalBind::Set,
        );
        if result.is_ok() {
            result = self.funcall_general(function, Vec::new()).map(|_| ());
        }
        if result.is_ok() {
            // Restore only on a normal return, so an error from the function
            // leaves the binding nil and propagates.
            result = self.set_internal_after_watchers(
                symbol,
                function,
                neovm_value::symbol::SetInternalBind::Set,
            );
        }
        self.restore_specpdl_roots(roots);
        result
    }

    /// GNU `bitch_at_user` (src/dispnew.c:6875-6887): the audible/visible
    /// signal for an aborted command.
    #[doc(hidden)]
    pub fn bitch_at_user(&mut self) -> Result<(), Flow> {
        if self.noninteractive() {
            return self.write_bell_byte();
        }
        // GNU `!INTERACTIVE`: stop executing a keyboard macro.
        if self.command_loop.keyboard.kboard.is_executing_kbd_macro() {
            return Err(neovm_value::error::signal(
                "user-error",
                vec![Value::string(
                    "Keyboard macro terminated by a command ringing the bell",
                )],
            ));
        }
        self.ring_bell()
    }

    /// GNU `Fding` (src/dispnew.c:6858-6873).
    ///
    /// With ARG non-nil, ring the bell (BEL in batch); with ARG nil, behave
    /// like `bitch_at_user`, including its keyboard-macro `user-error`.
    #[doc(hidden)]
    pub fn ding(&mut self, arg: Value) -> Result<(), Flow> {
        if arg.is_truthy() {
            if self.noninteractive() {
                return self.write_bell_byte();
            }
            return self.ring_bell();
        }
        self.bitch_at_user()
    }

    /// GNU `putchar (07)` (src/dispnew.c:6863, 6878, 6883).
    fn write_bell_byte(&mut self) -> Result<(), Flow> {
        use std::io::Write as _;
        let mut stdout = std::io::stdout();
        // GNU ignores the putchar result; there is nowhere better to report a
        // failed diagnostic write.
        let _ = stdout.write_all(b"\x07");
        let _ = stdout.flush();
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests/bell_test.rs"]
mod tests;
