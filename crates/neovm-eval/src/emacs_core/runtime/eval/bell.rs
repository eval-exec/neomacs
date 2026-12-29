//! The bell: GNU `Fding`, `bitch_at_user` (src/dispnew.c) and `ring_bell`
//! (src/terminal.c).

use super::*;
use neomacs_display_protocol::bell::BellStyle;
use neovm_value::intern::WellKnown;

/// What ringing the bell does to a keyboard macro that is executing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MacroOnBell {
    /// GNU `bitch_at_user`: the macro ends with a `user-error`.
    Terminate,
    /// `ding` with a non-nil argument.
    Continue,
}

fn ring_bell_function_sym() -> SymId {
    static SYMBOL: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
    *SYMBOL.get_or_init(|| neovm_value::intern::intern("ring-bell-function"))
}

impl Context {
    /// GNU `Fding` and `bitch_at_user`: beep, or terminate the keyboard macro
    /// that is executing.
    pub fn ding(&mut self, on_macro: MacroOnBell) -> Result<(), Flow> {
        if self.noninteractive() {
            use std::io::Write;
            let mut stdout = std::io::stdout();
            let _ = stdout.write_all(b"\x07");
            let _ = stdout.flush();
            return Ok(());
        }
        if on_macro == MacroOnBell::Terminate
            && self
                .eval_symbol_by_id(WellKnown::ExecutingKbdMacro.id())
                .is_ok_and(|executing| executing.is_truthy())
        {
            return Err(signal(
                LispCondition::UserError,
                vec![Value::string(
                    "Keyboard macro terminated by a command ringing the bell",
                )],
            ));
        }
        self.ring_bell()
    }

    /// GNU `ring_bell`.
    ///
    /// `ring-bell-function` is nil while it runs. GNU assigns the C variable
    /// without `specbind`, so a function that fails leaves it nil and is not
    /// called again. With no function the selected frame's terminal rings.
    pub fn ring_bell(&mut self) -> Result<(), Flow> {
        let symbol = ring_bell_function_sym();
        let function = self
            .visible_runtime_variable_value_by_id(symbol)?
            .unwrap_or(Value::NIL);
        if function.is_nil() {
            let visible = self.visible_variable_value_or_nil("visible-bell");
            let style = if visible.is_truthy() {
                BellStyle::Visible
            } else {
                BellStyle::Audible
            };
            super::lifecycle::ring_terminal_bell(self, style);
            return Ok(());
        }
        let roots = self.save_specpdl_roots();
        self.push_specpdl_root(function);
        let result = self.call_ring_bell_function(symbol, function);
        self.restore_specpdl_roots(roots);
        result
    }

    fn call_ring_bell_function(&mut self, symbol: SymId, function: Value) -> Result<(), Flow> {
        use neovm_value::symbol::SetInternalBind;
        self.set_internal_after_watchers(symbol, Value::NIL, SetInternalBind::Set)?;
        self.funcall_general(function, Vec::new())?;
        self.set_internal_after_watchers(symbol, function, SetInternalBind::Set)?;
        Ok(())
    }
}
