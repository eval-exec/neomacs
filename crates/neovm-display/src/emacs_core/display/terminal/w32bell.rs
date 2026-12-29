//! The sound of the Windows bell (GNU Emacs 31.1 `src/w32fns.c`).
//!
//! `set-message-beep` (`src/w32fns.c:7096-7124`) picks the sound that
//! `w32_sys_ring_bell` (`src/w32fns.c:10278-10291`) makes, on consoles and in
//! windows alike. The choice compiles on every target so that unit tests cover
//! it everywhere; `display_subrs` registers the primitive on Windows only.

use std::sync::{Mutex, PoisonError};

use neovm_eval::emacs_core::eval::Context;
use neovm_value::error::{EvalResult, LispCondition, expect_args, signal};
use neovm_value::tagged::SymbolMode;
use neovm_value::value::Value;
use strum::IntoEnumIterator;

/// What the bell of Windows sounds like.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, strum::EnumIter, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum MessageBeep {
    /// A plain tone, for `nil` and for every symbol that names no sound below.
    #[default]
    #[strum(serialize = "nil")]
    Tone,
    Asterisk,
    Exclamation,
    Hand,
    Question,
    Ok,
    Silent,
}

impl MessageBeep {
    /// The sound that the symbol SOUND asks for. GNU compares with `EQ`, so an
    /// uninterned symbol names no sound.
    fn from_symbol(sound: Value, mode: SymbolMode) -> Self {
        let sound = sound.as_symbol_id(mode);
        Self::iter()
            .find(|beep| Value::symbol(<&str>::from(beep)).as_symbol_id(mode) == sound)
            .unwrap_or_default()
    }
}

/// GNU's `sound_type` (`src/w32fns.c:333`), which the process has once.
static MESSAGE_BEEP: Mutex<MessageBeep> = Mutex::new(MessageBeep::Tone);

/// The sound that the bell makes now.
#[must_use]
pub fn message_beep() -> MessageBeep {
    *MESSAGE_BEEP.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `(set-message-beep SOUND)`, GNU `src/w32fns.c:7096-7124`.
#[doc(hidden)]
pub fn builtin_set_message_beep(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("set-message-beep", &args, 1)?;
    let sound = args[0];
    let mode = eval.symbol_mode();
    if !sound.is_symbol(mode) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), sound],
        ));
    }
    *MESSAGE_BEEP.lock().unwrap_or_else(PoisonError::into_inner) =
        MessageBeep::from_symbol(sound, mode);
    Ok(sound)
}

#[cfg(test)]
#[path = "w32bell/tests/w32bell_test.rs"]
mod tests;
