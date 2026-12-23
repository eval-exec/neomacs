//! The `DEFVAR_KBOARD` variables: the Lisp-visible slots of GNU's
//! `struct kboard` (`src/keyboard.h`).
//!
//! Every terminal has its own keyboard, and each of these variables has one
//! value per keyboard: `kboard_for_bindings` (`src/data.c:1314-1330`) reads,
//! sets and let-binds the selected frame's keyboard's slot.  A new keyboard
//! starts every slot from `init_kboard` (`src/keyboard.c:13108-13134`).

use strum::{EnumCount, IntoStaticStr, VariantArray};

/// The terminal whose keyboard is GNU's `initial_kboard`: the one that owns
/// every keyboard variable's value before a second terminal exists.
pub const INITIAL_KEYBOARD_TERMINAL: u64 = 0;

/// One GNU `DEFVAR_KBOARD` variable.
///
/// A variable missing here would keep one value for whichever keyboard
/// first owned it.  `defvar_object`'s GNU table test checks that its
/// keyboard-forwarded names are exactly these.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, EnumCount, IntoStaticStr, VariantArray)]
#[strum(serialize_all = "kebab-case")]
pub enum KeyboardVariable {
    /// `keyboard.c:14109`.
    OverridingTerminalLocalMap,
    /// `keyboard.c:13786`.
    LastCommand,
    /// `keyboard.c:13803`.
    RealLastCommand,
    /// `keyboard.c:13961`.
    KeyboardTranslateTable,
    /// `keyboard.c:13807`.
    LastRepeatableCommand,
    /// `callint.c:863`.
    PrefixArg,
    /// `callint.c:874`.
    LastPrefixArg,
    /// `macros.c:427`.
    DefiningKbdMacro,
    /// `macros.c:442`.
    LastKbdMacro,
    /// `keyboard.c:14151`.
    SystemKeyAlist,
    /// `dispnew.c:7523`.
    WindowSystem,
    /// `keyboard.c:14189`.
    InputDecodeMap,
    /// `keyboard.c:14160`.
    LocalFunctionKeyMap,
    /// `frame.c:7556`.
    DefaultMinibufferFrame,
}

/// What `init_kboard` (`src/keyboard.c:13108-13134`) stores in a slot of a
/// newly allocated keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyboardSlotInit {
    /// `kset_* (kb, Qnil)`.
    Nil,
    /// `kset_window_system (kb, type)`: the terminal's display type.
    TerminalWindowSystem,
    /// `kset_input_decode_map (kb, Fmake_sparse_keymap (Qnil))`.
    SparseKeymap,
    /// `Fmake_sparse_keymap (Qnil)` whose parent is `function-key-map`.
    SparseKeymapInheritingFunctionKeyMap,
}

impl KeyboardSlotInit {
    /// Whether the value a variable holds when its forwarder is installed is
    /// the initial terminal's value, as GNU's `initial_kboard` holds every
    /// value Lisp set before a second terminal existed.  The window system is
    /// a property of the terminal, so it is computed when the keyboard is
    /// first selected instead.
    pub const fn claims_installed_value(self) -> bool {
        match self {
            Self::Nil | Self::SparseKeymap | Self::SparseKeymapInheritingFunctionKeyMap => true,
            Self::TerminalWindowSystem => false,
        }
    }
}

impl KeyboardVariable {
    /// Every keyboard variable.
    pub const VARIANTS: &'static [Self] = <Self as VariantArray>::VARIANTS;

    /// The number of keyboard variables.
    pub const COUNT: usize = <Self as EnumCount>::COUNT;

    /// The variable's Lisp name.
    pub fn name(self) -> &'static str {
        self.into()
    }

    /// The variable's symbol, interned once per variable.
    pub fn symbol(self) -> crate::intern::SymId {
        use std::sync::OnceLock;
        static SYMBOLS: [OnceLock<crate::intern::SymId>; KeyboardVariable::COUNT] =
            [const { OnceLock::new() }; KeyboardVariable::COUNT];
        *SYMBOLS[self as usize].get_or_init(|| crate::intern::intern(self.name()))
    }

    /// The variable named by `symbol`, if it is one.
    pub fn of_symbol(symbol: crate::intern::SymId) -> Option<Self> {
        Self::VARIANTS
            .iter()
            .copied()
            .find(|variable| variable.symbol() == symbol)
    }

    /// The slot's value in a new keyboard.
    pub const fn init(self) -> KeyboardSlotInit {
        match self {
            Self::OverridingTerminalLocalMap
            | Self::LastCommand
            | Self::RealLastCommand
            | Self::KeyboardTranslateTable
            | Self::LastRepeatableCommand
            | Self::PrefixArg
            | Self::LastPrefixArg
            | Self::DefiningKbdMacro
            | Self::LastKbdMacro
            | Self::SystemKeyAlist
            | Self::DefaultMinibufferFrame => KeyboardSlotInit::Nil,
            Self::WindowSystem => KeyboardSlotInit::TerminalWindowSystem,
            Self::InputDecodeMap => KeyboardSlotInit::SparseKeymap,
            Self::LocalFunctionKeyMap => KeyboardSlotInit::SparseKeymapInheritingFunctionKeyMap,
        }
    }
}
