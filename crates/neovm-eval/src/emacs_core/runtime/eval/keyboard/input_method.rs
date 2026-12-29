//! Ownership of the outer key reader while Lisp runs an input method.

use super::{KBoard, KeyEchoContinuation, KeyEchoState, SuspendedKeyReaderState};
use crate::emacs_core::eval::Context;
use neovm_value::{error::EvalResult, value::Value};

/// Published keyboard state that GNU saves around `input-method-function`.
///
/// Unlike a nested key-reader scope, GNU's input-method block
/// (`src/keyboard.c:3268-3315`) explicitly treats the command-key publication
/// and echo ownership as dynamically bound state: it clears
/// `this_command_keys` and echoing before calling the Lisp function, then
/// restores the saved keys, echo string and prompt afterward, calling
/// `echo_now` when immediate echo was active. The in-progress key-sequence
/// accumulator is still reader-local and is suspended separately through
/// `SuspendedKeyReaderState`.
#[must_use = "restore the input method snapshot after the function returns"]
struct InputMethodKeyboardSnapshot {
    command_keys: Vec<Value>,
    raw_command_keys: Vec<Value>,
    echo: KeyEchoState,
    echo_continuation: KeyEchoContinuation,
}

impl InputMethodKeyboardSnapshot {
    fn take(keyboard: &mut KBoard) -> Self {
        Self {
            command_keys: std::mem::take(&mut keyboard.command_keys),
            raw_command_keys: std::mem::take(&mut keyboard.raw_command_keys),
            echo: std::mem::take(&mut keyboard.key_echo_state),
            echo_continuation: std::mem::take(&mut keyboard.key_echo_continuation),
        }
    }

    fn trace_roots_with(&self, visit: &mut dyn FnMut(Value)) {
        for event in self.command_keys.iter().chain(&self.raw_command_keys) {
            visit(*event);
        }
        neovm_value::gc_trace::GcTrace::trace_roots_with(&self.echo, visit);
    }

    fn restore(self, keyboard: &mut KBoard) {
        keyboard.command_keys = self.command_keys;
        keyboard.raw_command_keys = self.raw_command_keys;
        keyboard.key_echo_state = self.echo;
        keyboard.key_echo_continuation = self.echo_continuation;
    }
}

impl Context {
    #[doc(hidden)]
    pub fn apply_input_method_with_saved_reader(
        &mut self,
        function: Value,
        event: Value,
    ) -> EvalResult {
        let roots = self.save_vm_roots();
        let reader = SuspendedKeyReaderState::take(&mut self.command_loop.keyboard.kboard);
        let snapshot = InputMethodKeyboardSnapshot::take(&mut self.command_loop.keyboard.kboard);
        reader.trace_roots_with(&mut |value| self.push_vm_frame_root(value));
        snapshot.trace_roots_with(&mut |value| self.push_vm_frame_root(value));
        self.command_loop.keyboard.kboard.in_input_method_function = true;
        let result = self.apply(function, vec![event]);
        // Restore on signals and throws too; no early `?` may leave a nested
        // read's key sequence installed in its caller.
        self.command_loop.keyboard.kboard.in_input_method_function = false;
        reader.restore(&mut self.command_loop.keyboard.kboard);
        snapshot.restore(&mut self.command_loop.keyboard.kboard);
        self.restore_vm_roots(roots);
        result
    }
}
