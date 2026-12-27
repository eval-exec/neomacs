//! Selected-terminal keyboard forwarding and graphical connection lifetimes.

use neovm_value::forward::{KeyboardSlotInit, KeyboardVariable};

use neovm_value::display_vocab::{DisplayTerminalId, FrameId};
use neovm_value::error::{Flow, LispCondition};

use super::data::command_loop::{KboardInputLock, StackedKboard};
use super::{Context, NativeUnwindAction, Value, list_keymap_set_parent, make_sparse_list_keymap};

/// One terminal's keyboard: GNU `struct kboard *`.
///
/// Only [`Context::current_kboard`] (GNU `current_kboard`),
/// [`Context::frame_kboard`] (`FRAME_KBOARD`) and
/// [`Context::terminal_kboard`] (`terminal->kboard`) make one, so code that
/// reads or sets a keyboard variable through [`Context::kvar`] and
/// [`Context::kset`] names which keyboard it means.  Lisp reads and stores
/// go through the variable instead, and so through the selected frame's
/// keyboard (`kboard_for_bindings`, `src/data.c:1314-1330`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Kboard {
    terminal: DisplayTerminalId,
}

impl Kboard {
    fn of(terminal: u64) -> Self {
        Self {
            terminal: DisplayTerminalId::new(terminal),
        }
    }

    /// The terminal whose keyboard this is.
    pub fn terminal(self) -> DisplayTerminalId {
        self.terminal
    }
}

/// One GNU caller of `temporarily_switch_to_single_kboard`
/// (`src/keyboard.c:918-943`), which locks input to one keyboard for its
/// dynamic extent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SingleKboardScope {
    /// `Frecursive_edit` (`src/keyboard.c:829-830`): a recursive edit inside
    /// another command loop reads from the selected frame's keyboard.
    RecursiveEdit(FrameId),
    /// `read_minibuf` (`src/minibuf.c:715-716`): the minibuffer frame's
    /// keyboard.
    MinibufferRead(FrameId),
    /// `funcall-interactively` (`src/callint.c:247-248`): a command keeps
    /// reading from the keyboard that is current.
    InteractiveCall,
    /// `tty_menu_show` (`src/term.c:3964`): the menu frame's keyboard.
    TtyMenu(FrameId),
}

impl SingleKboardScope {
    /// The frame whose keyboard becomes current, GNU's `F` argument.
    fn frame(self) -> Option<FrameId> {
        match self {
            Self::RecursiveEdit(frame) | Self::MinibufferRead(frame) | Self::TtyMenu(frame) => {
                Some(frame)
            }
            Self::InteractiveCall => None,
        }
    }

    /// Whether non-nil `multiple-terminals-merge-keyboards` skips the lock.
    /// GNU's tty menu locks regardless: it cannot run with another terminal's
    /// input interleaved.
    fn yields_to_merged_keyboards(self) -> bool {
        match self {
            Self::RecursiveEdit(_) | Self::MinibufferRead(_) | Self::InteractiveCall => true,
            Self::TtyMenu(_) => false,
        }
    }
}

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

    /// Make every `DEFVAR_KBOARD` variable answer for the selected frame's
    /// keyboard, GNU `kboard_for_bindings` (`src/data.c:1314-1330`), after
    /// the selected frame or its terminal changed.  Ordinary Lisp frame
    /// selection already performs this step; reselecting the same frame
    /// intentionally does not.
    ///
    /// The current keyboard is not changed: GNU's `select-frame` leaves
    /// `current_kboard` alone (see [`Context::set_current_kboard`]).
    pub fn sync_keyboard_terminal_owner(&mut self) {
        let terminal_id = self
            .frames
            .selected_frame()
            .map(|frame| frame.terminal_id())
            .unwrap_or(crate::emacs_core::eval::protocol::tty_host::TERMINAL_ID);
        let window_system = self
            .frames
            .selected_frame()
            .and_then(|frame| frame.effective_window_system())
            .unwrap_or(Value::NIL);
        for &variable in KeyboardVariable::VARIANTS {
            if let Some(forwarder) = self.keyboard_forwarder(variable) {
                forwarder.select_keyboard_with(terminal_id, || {
                    self.initial_keyboard_value(variable.init(), window_system)
                });
            }
        }
        self.fill_current_kboard_translation_maps();
    }

    /// Give the current keyboard's input board the translation maps its
    /// slots hold when the board has none yet (GNU `init_kboard`,
    /// `src/keyboard.c:13130-13132`, stores them in the keyboard itself).
    fn fill_current_kboard_translation_maps(&mut self) {
        let kb = self.current_kboard();
        if self.command_loop.keyboard.input_decode_map().is_nil()
            && let Some(map) = self.kvar(kb, KeyboardVariable::InputDecodeMap)
        {
            self.command_loop.keyboard.set_input_decode_map(map);
        }
        if self.command_loop.keyboard.local_function_key_map().is_nil()
            && let Some(map) = self.kvar(kb, KeyboardVariable::LocalFunctionKeyMap)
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
            .delete_terminal_kboard(TERMINAL_ID, TERMINAL_ID);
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

    /// GNU `current_kboard`: the keyboard input is read from, which C code
    /// names when it reads or sets a keyboard variable.  It need not be the
    /// selected frame's (`kboard_for_bindings`, `src/data.c:1314-1330`, which
    /// Lisp reads and stores use).
    pub fn current_kboard(&self) -> Kboard {
        Kboard::of(self.command_loop.keyboard.active_terminal_id())
    }

    /// GNU `FRAME_KBOARD (f)`: the keyboard of the frame's terminal.
    pub fn frame_kboard(&self, frame: neovm_value::display_vocab::FrameId) -> Option<Kboard> {
        self.frames
            .get(frame)
            .map(|frame| Kboard::of(frame.terminal_id()))
    }

    /// GNU `terminal->kboard`.
    pub fn terminal_kboard(&self, terminal: u64) -> Kboard {
        Kboard::of(terminal)
    }

    /// GNU `KVAR (kb, ...)`.  A keyboard with no slot yet gets its
    /// `init_kboard` value.
    pub fn kvar(&self, kb: Kboard, variable: KeyboardVariable) -> Option<Value> {
        let forwarder = self.keyboard_forwarder(variable)?;
        Some(forwarder.value_for_keyboard_with(kb.terminal.get(), || {
            let window_system = self
                .frames
                .frame_list()
                .into_iter()
                .filter_map(|frame| self.frames.get(frame))
                .find(|frame| frame.terminal_id() == kb.terminal.get())
                .and_then(|frame| frame.effective_window_system())
                .unwrap_or(Value::NIL);
            self.initial_keyboard_value(variable.init(), window_system)
        }))
    }

    /// GNU `kset_*` (`KVAR (kb, ...) = value`): no variable watcher runs,
    /// and no other keyboard's slot changes.
    pub fn kset(&self, kb: Kboard, variable: KeyboardVariable, value: Value) {
        if let Some(forwarder) = self.keyboard_forwarder(variable) {
            forwarder.store_for_keyboard(kb.terminal.get(), value);
        }
    }

    /// Claim one-shot X11 `vendor-specific-keysyms` initialization for `kb`.
    ///
    /// Returns `true` on the first call for this keyboard lifetime (matching
    /// GNU `x_term_init`'s fresh `allocate_kboard` path, `src/xterm.c:30882-30907`)
    /// and `false` when reusing an already-initialized keyboard.
    pub fn claim_kboard_system_key_alist_init(&mut self, kb: Kboard) -> bool {
        self.command_loop
            .keyboard
            .claim_system_key_alist_init(kb.terminal.get())
    }

    /// Make `kb` current (GNU `current_kboard = kb`) without changing the
    /// selected-frame binding owner (`kboard_for_bindings`).  GNU does this
    /// only when input arrives from `kb`'s terminal (`read_char`), when a
    /// recursive edit or minibuffer read starts on its frame
    /// (`temporarily_switch_to_single_kboard`), when `init_tty` leaves the
    /// initial keyboard, and when the current keyboard is deleted.
    pub fn set_current_kboard(&mut self, kb: Kboard) {
        self.command_loop
            .keyboard
            .select_terminal(kb.terminal.get());
        self.fill_current_kboard_translation_maps();
    }

    /// GNU `temporarily_switch_to_single_kboard` (`src/keyboard.c:918-943`):
    /// lock input to one keyboard until the innermost enclosing specpdl scope
    /// unwinds.  Unlocked, the scope's frame's keyboard becomes current.
    /// Locked already, only the current keyboard can be locked again; a frame
    /// on another terminal signals "Terminal N is locked".
    pub fn lock_input_to_single_kboard(&mut self, scope: SingleKboardScope) -> Result<(), Flow> {
        if scope.yields_to_merged_keyboards() && self.multiple_terminals_merge_keyboards() {
            return Ok(());
        }
        let frame_kboard = scope.frame().and_then(|frame| self.frame_kboard(frame));
        let was = self.command_loop.keyboard.input_lock();
        match was {
            KboardInputLock::SingleKboard => {
                if let Some(kb) = frame_kboard
                    && kb != self.current_kboard()
                {
                    return Err(neovm_value::error::signal(
                        LispCondition::Error,
                        vec![Value::string(format!(
                            "Terminal {} is locked, cannot read from it",
                            kb.terminal
                        ))],
                    ));
                }
                self.command_loop.keyboard.push_kboard_record();
            }
            KboardInputLock::AnyKboard => {
                if let Some(kb) = frame_kboard {
                    self.set_current_kboard(kb);
                }
            }
        }
        self.command_loop
            .keyboard
            .set_input_lock(KboardInputLock::SingleKboard);
        self.record_native_unwind(NativeUnwindAction::RestoreKboardConfiguration { was });
        self.publish_keyboard_quit_owner();
        Ok(())
    }

    /// GNU `restore_kboard_configuration` (`src/keyboard.c:946-958`).
    pub(crate) fn restore_kboard_configuration(&mut self, was: KboardInputLock) {
        self.command_loop.keyboard.set_input_lock(was);
        match was {
            KboardInputLock::SingleKboard => self.pop_kboard(),
            KboardInputLock::AnyKboard => {}
        }
        self.publish_keyboard_quit_owner();
    }

    /// GNU `pop_kboard` (`src/keyboard.c:883-905`): the remembered keyboard
    /// becomes current again, or, if its terminal was deleted, the selected
    /// frame's, unlocked.
    fn pop_kboard(&mut self) {
        match self.command_loop.keyboard.pop_kboard_record() {
            Some(StackedKboard::Live(terminal)) => {
                self.set_current_kboard(self.terminal_kboard(terminal));
            }
            Some(StackedKboard::Deleted) => {
                if let Some(kb) = self.selected_frame_kboard() {
                    self.set_current_kboard(kb);
                }
                self.command_loop
                    .keyboard
                    .set_input_lock(KboardInputLock::AnyKboard);
            }
            None => debug_assert!(false, "pop_kboard without a matching push"),
        }
    }

    /// GNU `not_single_kboard_state` (`src/keyboard.c:852-856`): unlock
    /// input when `kb`, the locked keyboard, lost its last frame.
    pub fn not_single_kboard_state(&mut self, kb: Kboard) {
        if kb == self.current_kboard() {
            self.command_loop
                .keyboard
                .set_input_lock(KboardInputLock::AnyKboard);
            self.publish_keyboard_quit_owner();
        }
    }

    /// Tell the input producers whose typed quit character interrupts the
    /// running command, GNU's store-time check (`src/keyboard.c:3786-3811`):
    /// in the single-kboard state only the current keyboard's.  Called on
    /// every change of the input lock or of the keyboard it is locked to;
    /// the frame manager keeps the frames' terminals current itself.
    fn publish_keyboard_quit_owner(&self) {
        use neovm_value::quit::KeyboardQuitOwner;

        let owner = match self.command_loop.keyboard.input_lock() {
            KboardInputLock::AnyKboard => KeyboardQuitOwner::AnyKeyboard,
            KboardInputLock::SingleKboard => {
                KeyboardQuitOwner::Keyboard(self.current_kboard().terminal)
            }
        };
        self.quit_requested
            .publish_keyboard_quit_owner(owner, self.frames.frame_terminals());
    }

    /// Whether input from `kb` may be read now: always in the any-kboard
    /// state, only the current keyboard's in the single-kboard state.
    pub fn input_lock_admits(&self, kb: Kboard) -> bool {
        match self.command_loop.keyboard.input_lock() {
            KboardInputLock::AnyKboard => true,
            KboardInputLock::SingleKboard => kb == self.current_kboard(),
        }
    }

    /// GNU `multiple_terminals_merge_keyboards` (`src/keyboard.c:14472`).
    fn multiple_terminals_merge_keyboards(&self) -> bool {
        static SYMBOL: std::sync::OnceLock<neovm_value::intern::SymId> = std::sync::OnceLock::new();
        let symbol = *SYMBOL
            .get_or_init(|| neovm_value::intern::intern("multiple-terminals-merge-keyboards"));
        self.builtin_var_value(symbol)
            .is_some_and(|value| value.is_truthy())
    }

    fn selected_frame_kboard(&self) -> Option<Kboard> {
        self.frames
            .selected_frame()
            .map(|frame| Kboard::of(frame.terminal_id()))
    }

    /// GNU `delete_kboard` (`src/keyboard.c:13164-13190`): every keyboard
    /// variable's slot and the input board end with the terminal.  When `kb`
    /// was current, the selected frame's keyboard becomes current.  Call
    /// after the selected frame has left `kb`'s terminal.
    pub fn delete_kboard(&mut self, kb: Kboard) {
        for &variable in KeyboardVariable::VARIANTS {
            if let Some(forwarder) = self.keyboard_forwarder(variable) {
                forwarder.forget_keyboard(kb.terminal.get());
            }
        }
        let successor = self
            .frames
            .selected_frame()
            .map(|frame| frame.terminal_id())
            .unwrap_or(crate::emacs_core::eval::protocol::tty_host::TERMINAL_ID);
        self.command_loop
            .keyboard
            .delete_terminal_kboard(kb.terminal.get(), successor);
        self.publish_keyboard_quit_owner();
    }
}
