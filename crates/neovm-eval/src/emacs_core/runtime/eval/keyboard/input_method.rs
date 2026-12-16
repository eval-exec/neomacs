//! Ownership of the outer key reader while Lisp runs an input method.

use super::SuspendedKeyReaderState;
use crate::emacs_core::eval::Context;
use neovm_value::{error::EvalResult, value::Value};

impl Context {
    #[doc(hidden)]
    pub fn apply_input_method_with_saved_reader(
        &mut self,
        function: Value,
        event: Value,
    ) -> EvalResult {
        let roots = self.save_vm_roots();
        let reader = SuspendedKeyReaderState::take(&mut self.command_loop.keyboard.kboard);
        reader.trace_roots_with(&mut |value| self.push_vm_frame_root(value));
        self.command_loop.keyboard.kboard.in_input_method_function = true;
        let result = self.apply(function, vec![event]);
        // Restore on signals and throws too; no early `?` may leave a nested
        // read's key sequence installed in its caller.
        self.command_loop.keyboard.kboard.in_input_method_function = false;
        reader.restore(&mut self.command_loop.keyboard.kboard);
        self.restore_vm_roots(roots);
        result
    }
}
