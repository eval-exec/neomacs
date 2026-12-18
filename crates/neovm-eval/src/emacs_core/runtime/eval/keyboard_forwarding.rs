//! Selected-terminal keyboard forwarding and graphical connection lifetimes.

use super::{
    Context, Value, input_decode_map_symbol, intern, list_keymap_set_parent,
    local_function_key_map_symbol, make_sparse_list_keymap,
};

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

    /// Synchronize keyboard-owned state after the display host assigns a
    /// terminal to the selected frame. Ordinary Lisp frame selection already
    /// performs this step; reselecting the same frame intentionally does not.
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
        if let Some(forwarder) = self.window_system_keyboard_forwarder() {
            forwarder.select_keyboard(terminal_id, window_system);
        }
        let input_decode_map = self
            .input_decode_map_keyboard_forwarder()
            .map(|forwarder| forwarder.select_keyboard_with(terminal_id, make_sparse_list_keymap));
        let local_function_key_map =
            self.local_function_key_map_keyboard_forwarder()
                .map(|forwarder| {
                    forwarder
                        .select_keyboard_with(terminal_id, || self.fresh_local_function_key_map())
                });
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
            && let Some(forwarder) = self.input_decode_map_keyboard_forwarder()
        {
            let map = forwarder.value_for_keyboard_with(terminal_id, make_sparse_list_keymap);
            self.command_loop.keyboard.set_input_decode_map(map);
        }
        if self.command_loop.keyboard.local_function_key_map().is_nil()
            && let Some(forwarder) = self.local_function_key_map_keyboard_forwarder()
        {
            let map = forwarder
                .value_for_keyboard_with(terminal_id, || self.fresh_local_function_key_map());
            self.command_loop.keyboard.set_local_function_key_map(map);
        }
    }

    /// Establish a fresh graphical connection's keyboard before Lisp creates
    /// its first frame. GNU's backend init_kboard sets Vwindow_system,
    /// Vinput_decode_map, and Vlocal_function_key_map here; a cached initial
    /// TTY keyboard is a different lifetime even at id zero.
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
        if let Some(forwarder) = self.window_system_keyboard_forwarder() {
            forwarder.forget_keyboard(TERMINAL_ID);
            forwarder.select_keyboard(TERMINAL_ID, Value::symbol(window_system_symbol));
        }
        let fresh_input_decode_map = make_sparse_list_keymap();
        let fresh_local_function_key_map = self.fresh_local_function_key_map();
        if let Some(forwarder) = self.input_decode_map_keyboard_forwarder() {
            forwarder.forget_keyboard(TERMINAL_ID);
            forwarder.select_keyboard(TERMINAL_ID, fresh_input_decode_map);
        }
        if let Some(forwarder) = self.local_function_key_map_keyboard_forwarder() {
            forwarder.forget_keyboard(TERMINAL_ID);
            forwarder.select_keyboard(TERMINAL_ID, fresh_local_function_key_map);
        }
        self.command_loop
            .keyboard
            .delete_terminal_kboard(TERMINAL_ID);
        self.command_loop.keyboard.select_terminal(TERMINAL_ID);
        self.command_loop
            .keyboard
            .set_terminal_translation_maps(fresh_input_decode_map, fresh_local_function_key_map);
    }

    #[doc(hidden)]
    pub fn window_system_keyboard_forwarder(
        &self,
    ) -> Option<&'static neovm_value::forward::LispKboardObjFwd> {
        self.obarray
            .forwarder(intern("window-system"))?
            .as_kboard_obj_fwd()
    }

    #[doc(hidden)]
    pub fn input_decode_map_keyboard_forwarder(
        &self,
    ) -> Option<&'static neovm_value::forward::LispKboardObjFwd> {
        self.obarray
            .forwarder(input_decode_map_symbol())?
            .as_kboard_obj_fwd()
    }

    #[doc(hidden)]
    pub fn local_function_key_map_keyboard_forwarder(
        &self,
    ) -> Option<&'static neovm_value::forward::LispKboardObjFwd> {
        self.obarray
            .forwarder(local_function_key_map_symbol())?
            .as_kboard_obj_fwd()
    }

    #[doc(hidden)]
    pub fn forget_terminal_keyboards(&self, terminal: u64) {
        if let Some(forwarder) = self.window_system_keyboard_forwarder() {
            forwarder.forget_keyboard(terminal);
        }
        if let Some(forwarder) = self.input_decode_map_keyboard_forwarder() {
            forwarder.forget_keyboard(terminal);
        }
        if let Some(forwarder) = self.local_function_key_map_keyboard_forwarder() {
            forwarder.forget_keyboard(terminal);
        }
    }
}
