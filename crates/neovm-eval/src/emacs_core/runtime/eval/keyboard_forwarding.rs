//! Selected-terminal keyboard forwarding and graphical connection lifetimes.

use neovm_value::forward::{KeyboardSlotInit, KeyboardVariable};

use super::{Context, Value, list_keymap_set_parent, make_sparse_list_keymap};

impl Context {
    /// Allocate a fresh per-terminal `local-function-key-map` inheriting from
    /// `function-key-map`, mirroring GNU `init_kboard`
    /// (`src/keyboard.c:13130-13132`).
    fn fresh_local_function_key_map(&self) -> Value {
        let local_map = make_sparse_list_keymap();
        let function_key_map = self
            .builtin_var_value_by_name("function-key-map")
            .unwrap_or(Value::NIL);
        if !function_key_map.is_nil() {
            list_keymap_set_parent(local_map, function_key_map, self.symbol_mode());
        }
        local_map
    }

    /// The value GNU `init_kboard` (`src/keyboard.c:13108-13134`) stores in
    /// a new keyboard's slot; `window_system` is the terminal's display type.
    fn initial_keyboard_value(&self, init: KeyboardSlotInit, window_system: Value) -> Value {
        match init {
            KeyboardSlotInit::Nil => Value::NIL,
            KeyboardSlotInit::TerminalWindowSystem => window_system,
            KeyboardSlotInit::SparseKeymap => make_sparse_list_keymap(),
            KeyboardSlotInit::SparseKeymapInheritingFunctionKeyMap => {
                self.fresh_local_function_key_map()
            }
        }
    }

    /// Synchronize keyboard-owned state after the display host assigns a
    /// terminal to the selected frame. Ordinary Lisp frame selection already
    /// performs this step; reselecting the same frame intentionally does not.
    ///
    /// Every `DEFVAR_KBOARD` variable then answers for the selected frame's
    /// keyboard, GNU `kboard_for_bindings` (`src/data.c:1314-1330`).
    pub fn sync_keyboard_terminal_owner(&mut self) {
        let terminal_id = self
            .frames
            .selected_frame()
            .map(|frame| frame.terminal_id)
            .unwrap_or(crate::emacs_core::eval::protocol::tty_host::TERMINAL_ID);
        let window_system = self
            .frames
            .selected_frame()
            .and_then(|frame| frame.effective_window_system())
            .unwrap_or(Value::NIL);
        let mut input_decode_map = None;
        let mut local_function_key_map = None;
        for &variable in KeyboardVariable::VARIANTS {
            let Some(forwarder) = self.keyboard_forwarder(variable) else {
                continue;
            };
            let value = forwarder.select_keyboard_with(terminal_id, || {
                self.initial_keyboard_value(variable.init(), window_system)
            });
            match variable {
                KeyboardVariable::InputDecodeMap => input_decode_map = Some(value),
                KeyboardVariable::LocalFunctionKeyMap => local_function_key_map = Some(value),
                KeyboardVariable::OverridingTerminalLocalMap
                | KeyboardVariable::LastCommand
                | KeyboardVariable::RealLastCommand
                | KeyboardVariable::KeyboardTranslateTable
                | KeyboardVariable::LastRepeatableCommand
                | KeyboardVariable::PrefixArg
                | KeyboardVariable::LastPrefixArg
                | KeyboardVariable::DefiningKbdMacro
                | KeyboardVariable::LastKbdMacro
                | KeyboardVariable::SystemKeyAlist
                | KeyboardVariable::WindowSystem
                | KeyboardVariable::DefaultMinibufferFrame => {}
            }
        }
        self.command_loop.keyboard.select_terminal(terminal_id);
        if let Some(map) = input_decode_map
            && self.command_loop.keyboard.input_decode_map().is_nil()
        {
            self.command_loop.keyboard.set_input_decode_map(map);
        }
        if let Some(map) = local_function_key_map
            && self.command_loop.keyboard.local_function_key_map().is_nil()
        {
            self.command_loop.keyboard.set_local_function_key_map(map);
        }
    }

    /// Switch the input-side `KBoard` to `terminal_id` without changing the
    /// selected-frame binding owner (`kboard_for_bindings`), lazily populating
    /// uninitialized terminal translation maps from that terminal's forwarder
    /// slots (GNU `init_kboard`, `src/keyboard.c:13130-13132`).
    pub(super) fn select_input_terminal_kboard(&mut self, terminal_id: u64) {
        self.command_loop.keyboard.select_terminal(terminal_id);
        if self.command_loop.keyboard.input_decode_map().is_nil()
            && let Some(map) =
                self.keyboard_value_for_terminal(KeyboardVariable::InputDecodeMap, terminal_id)
        {
            self.command_loop.keyboard.set_input_decode_map(map);
        }
        if self.command_loop.keyboard.local_function_key_map().is_nil()
            && let Some(map) =
                self.keyboard_value_for_terminal(KeyboardVariable::LocalFunctionKeyMap, terminal_id)
        {
            self.command_loop.keyboard.set_local_function_key_map(map);
        }
    }

    /// Establish a fresh graphical connection's keyboard before Lisp creates
    /// its first frame. GNU's backend allocates a new keyboard here
    /// (`allocate_kboard`, `src/xterm.c`), so every keyboard variable starts
    /// from `init_kboard`; a cached initial TTY keyboard is a different
    /// lifetime even at id zero.
    pub fn initialize_graphical_terminal(
        &mut self,
        identity: neomacs_display_protocol::GraphicalDisplayIdentity,
    ) {
        use crate::emacs_core::eval::protocol::tty_host::TERMINAL_ID;
        let window_system_symbol = identity
            .backend()
            .window_system_symbol()
            .unwrap_or_else(crate::emacs_core::eval::lifecycle::gui_window_system_symbol);
        crate::emacs_core::eval::lifecycle::configure_window_system_runtime(identity);
        let window_system = Value::symbol(window_system_symbol);
        let mut input_decode_map = Value::NIL;
        let mut local_function_key_map = Value::NIL;
        for &variable in KeyboardVariable::VARIANTS {
            let Some(forwarder) = self.keyboard_forwarder(variable) else {
                continue;
            };
            let value = self.initial_keyboard_value(variable.init(), window_system);
            forwarder.forget_keyboard(TERMINAL_ID);
            forwarder.select_keyboard(TERMINAL_ID, value);
            match variable {
                KeyboardVariable::InputDecodeMap => input_decode_map = value,
                KeyboardVariable::LocalFunctionKeyMap => local_function_key_map = value,
                KeyboardVariable::OverridingTerminalLocalMap
                | KeyboardVariable::LastCommand
                | KeyboardVariable::RealLastCommand
                | KeyboardVariable::KeyboardTranslateTable
                | KeyboardVariable::LastRepeatableCommand
                | KeyboardVariable::PrefixArg
                | KeyboardVariable::LastPrefixArg
                | KeyboardVariable::DefiningKbdMacro
                | KeyboardVariable::LastKbdMacro
                | KeyboardVariable::SystemKeyAlist
                | KeyboardVariable::WindowSystem
                | KeyboardVariable::DefaultMinibufferFrame => {}
            }
        }
        self.command_loop
            .keyboard
            .delete_terminal_kboard(TERMINAL_ID);
        self.command_loop.keyboard.select_terminal(TERMINAL_ID);
        self.command_loop
            .keyboard
            .set_terminal_translation_maps(input_decode_map, local_function_key_map);
    }

    /// The forwarder of one `DEFVAR_KBOARD` variable.
    #[doc(hidden)]
    pub fn keyboard_forwarder(
        &self,
        variable: KeyboardVariable,
    ) -> Option<&'static neovm_value::forward::LispKboardObjFwd> {
        self.obarray
            .forwarder(variable.symbol())?
            .as_kboard_obj_fwd()
    }

    /// GNU `KVAR (kb, ...)` for the keyboard of `terminal`, which need not be
    /// the selected frame's.  A keyboard with no slot yet gets its
    /// `init_kboard` value.
    pub fn keyboard_value_for_terminal(
        &self,
        variable: KeyboardVariable,
        terminal: u64,
    ) -> Option<Value> {
        let forwarder = self.keyboard_forwarder(variable)?;
        Some(forwarder.value_for_keyboard_with(terminal, || {
            let window_system = self
                .frames
                .frame_list()
                .into_iter()
                .filter_map(|frame| self.frames.get(frame))
                .find(|frame| frame.terminal_id == terminal)
                .and_then(|frame| frame.effective_window_system())
                .unwrap_or(Value::NIL);
            self.initial_keyboard_value(variable.init(), window_system)
        }))
    }

    /// GNU `kset_*` on the keyboard of `terminal` (`KVAR (kb, ...) = value`):
    /// no variable watcher runs, and the selected frame's keyboard is
    /// unchanged unless it is that one.
    pub fn set_keyboard_value_for_terminal(
        &self,
        variable: KeyboardVariable,
        terminal: u64,
        value: Value,
    ) {
        if let Some(forwarder) = self.keyboard_forwarder(variable) {
            forwarder.store_for_keyboard(terminal, value);
        }
    }

    /// GNU `delete_kboard`: every keyboard variable's slot ends with the
    /// terminal.
    #[doc(hidden)]
    pub fn forget_terminal_keyboards(&self, terminal: u64) {
        for &variable in KeyboardVariable::VARIANTS {
            if let Some(forwarder) = self.keyboard_forwarder(variable) {
                forwarder.forget_keyboard(terminal);
            }
        }
    }
}
