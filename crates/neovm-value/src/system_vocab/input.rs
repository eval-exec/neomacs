//! Input-path vocabulary shared by the evaluator and the keyboard engines
//! (stage-4 W1/E3: moved from `neovm-core`'s `keyboard` module).
//!
//! These are the option/record types that travel between the Lisp reader,
//! the command loop, the `input-pending-p` query and keyboard-macro scope
//! bookkeeping.  They bind [`Value`] or plain std data only: no evaluator
//! authority, no display, no host state.  Core keeps every historical
//! `crate::keyboard` path as a re-export.

use std::time::{Duration, Instant};

use crate::value::Value;

/// Whether a TTY read returns the bytes supplied by the terminal or characters
/// decoded through `keyboard-coding-system`.
///
/// GNU represents this distinction with the magic `prev_event == t` sentinel
/// passed to `read_char`.  Making it an enum keeps raw Lisp `read-event` reads
/// distinct from command/key-sequence reads at compile time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TtyInputDecoding {
    RawBytes,
    KeyboardCodingSystem,
}

/// Whether a read passes a printable character to `input-method-function`.
///
/// GNU does so only when `read_char`'s PREV_EVENT is nil
/// (src/keyboard.c:3255-3260). `read_filtered_event`, behind `read-char`,
/// `read-event` and `read-char-exclusive`, passes t unless its caller inherits
/// the input method (src/keyboard.c:10630); the read after a help character
/// passes nil (src/keyboard.c:3402, 3417).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadCharInputMethod {
    Skip,
    Apply,
}

/// How long a read waits for input: GNU `read_char`'s END_TIME
/// (src/keyboard.c:2513), which is a point in time and not a duration, so the
/// same limit holds when the read starts over, for example because the input
/// method took the key and gave no event back.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReadLimit {
    /// END_TIME is NULL.
    Unlimited,
    Until(Instant),
}

impl ReadLimit {
    /// The limit of a read that starts now; None means no limit.
    pub fn from_now(timeout: Option<Duration>) -> Self {
        timeout.map_or(Self::Unlimited, |timeout| {
            Self::Until(Instant::now() + timeout)
        })
    }

    /// The time left, zero once the limit passed; None means no limit.
    pub fn remaining(self) -> Option<Duration> {
        match self {
            Self::Unlimited => None,
            Self::Until(end) => Some(end.saturating_duration_since(Instant::now())),
        }
    }
}

/// GNU `read_key_sequence`'s `fix_current_buffer` distinction: the command
/// loop follows the selected window, while Lisp key readers retain the caller's
/// current buffer even when another buffer is displayed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeySequenceBufferSelection {
    CurrentBuffer,
    SelectedWindow,
}

/// What a key-sequence read does with the keys that Lisp can ask for: the
/// command keys (`this-command-keys`) and the raw keys
/// (`this-single-command-raw-keys`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeySequenceRecording {
    /// Both start over with this sequence: GNU `read_key_sequence_vs` with a
    /// nil CONTINUE-ECHO (keyboard.c:11919-11932).  `read-key` relies on it:
    /// its idle timer throws as soon as `(this-command-keys-vector)` is
    /// non-empty.
    StartOver,
    /// The sequence adds to the command keys, and the raw keys start over:
    /// GNU `command_loop_1`, which emptied the command keys when the last
    /// command ended, and a non-nil CONTINUE-ECHO.
    ContinueCommand,
    /// The sequence adds to both, because it is read in the middle of
    /// another one: GNU `read_menu_command`, for menus on a terminal.
    WithinSequence,
    /// The sequence is recorded nowhere: it carries what a window system's
    /// own menu reported, which GNU does not read as keys.
    Unrecorded,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReadKeySequenceOptions {
    pub buffer_selection: KeySequenceBufferSelection,
    pub prompt: Value,
    pub dont_downcase_last: bool,
    pub can_return_switch_frame: bool,
    pub recording: KeySequenceRecording,
}

impl ReadKeySequenceOptions {
    pub fn for_command_loop() -> Self {
        Self {
            buffer_selection: KeySequenceBufferSelection::SelectedWindow,
            can_return_switch_frame: true,
            recording: KeySequenceRecording::ContinueCommand,
            ..Self::default()
        }
    }

    /// The options of `read-key-sequence` and `read-key-sequence-vector`.
    pub fn new(
        prompt: Value,
        continue_echo: bool,
        dont_downcase_last: bool,
        can_return_switch_frame: bool,
    ) -> Self {
        Self {
            buffer_selection: KeySequenceBufferSelection::CurrentBuffer,
            prompt,
            dont_downcase_last,
            can_return_switch_frame,
            recording: if continue_echo {
                KeySequenceRecording::ContinueCommand
            } else {
                KeySequenceRecording::StartOver
            },
        }
    }
}

impl Default for ReadKeySequenceOptions {
    fn default() -> Self {
        Self {
            buffer_selection: KeySequenceBufferSelection::CurrentBuffer,
            prompt: Value::NIL,
            dont_downcase_last: false,
            can_return_switch_frame: false,
            recording: KeySequenceRecording::StartOver,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ExecutingKbdMacroRuntimeSnapshot {
    pub events: Option<Vec<Value>>,
    pub index: usize,
}

/// GNU's two filtering modes for an `input-pending-p` command-input query.
///
/// The Lisp variable does not toggle filtering off. Non-nil uses the full
/// `while-no-input-ignore-events` set; nil still filters focus events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputPendingFilter {
    ConfiguredIgnoreList,
    FocusEventsOnly,
}

impl InputPendingFilter {
    pub const fn from_filter_events_variable(enabled: bool) -> Self {
        if enabled {
            Self::ConfiguredIgnoreList
        } else {
            Self::FocusEventsOnly
        }
    }

    pub fn ignores(self, symbol: &str, ignored_while_no_input: &impl Fn(&str) -> bool) -> bool {
        match self {
            Self::ConfiguredIgnoreList => ignored_while_no_input(symbol),
            Self::FocusEventsOnly => matches!(symbol, "focus-in" | "focus-out"),
        }
    }
}

/// GNU `read_char` distinguishes forced fresh input, ordinary rereads, and
/// events already recorded by Quail (keyboard.c, unread-command-events).
#[derive(Clone, Copy, Debug)]
pub enum UnreadCommandEvent {
    Fresh(Value),
    Reread(Value),
    AlreadyRecorded(Value),
}

impl UnreadCommandEvent {
    pub fn decode(value: Value) -> Self {
        if value.is_cons() {
            let tag = value.cons_car();
            if tag.is_t() {
                return Self::Fresh(value.cons_cdr());
            }
            if tag == Value::symbol("no-record") {
                return Self::AlreadyRecorded(value.cons_cdr());
            }
        }
        Self::Reread(value)
    }

    pub fn event(self) -> Value {
        match self {
            Self::Fresh(event) | Self::Reread(event) | Self::AlreadyRecorded(event) => event,
        }
    }
}
