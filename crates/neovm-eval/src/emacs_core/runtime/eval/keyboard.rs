//! Keyboard input and command loop.
//!
//! Implements the Emacs command loop:
//! - Key event representation
//! - Key sequence reading
//! - Command dispatch (keymap lookup → funcall)
//! - Interactive command argument parsing
//! - Minibuffer input
//! - Recursive edit support
//! - Pre/post-command hooks
//! - Prefix argument handling

use crate::emacs_core::eval::data::image_map::{ImagePixel, ImageSpecRoot, PosnImage};
use crate::emacs_core::eval::input_hooks::CommandInputWaitOutcome;
use crate::emacs_core::eval::keymap_lookup::KeymapMarker;
use neovm_value::error::LispCondition;
use neovm_value::intern::{WellKnown, intern, resolve_sym};
use neovm_value::tagged::value::SymbolMode;

use neovm_value::keyboard_pure::KEY_CHAR_META;
// decode_storage_char_codes import removed — now using emacs_char directly
use neovm_value::heap_types::LispString;
use neovm_value::value::{Value, ValueKind, VecLikeType};
use std::time::{Duration, Instant};

mod diagnostic_knobs;
mod display_service;
mod input_method;
mod key_echo;
mod keysym;
mod unread;

pub use keysym::{native_key_android, native_key_macos, native_key_windows};

pub(crate) use neovm_value::system_vocab::input::{
    ExecutingKbdMacroRuntimeSnapshot, KeySequenceBufferSelection, KeySequenceRecording,
    ReadCharInputMethod, ReadKeySequenceOptions, ReadLimit, TtyInputDecoding,
};
pub(crate) use unread::UnreadCommandEvent;

#[cfg(any(test, feature = "test-support"))]
static SWALLOW_EVENTS_FAST_PATH_HITS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// GNU fatal signals that `terminate_due_to_signal` passes to
/// `Fkill_emacs(make_fixnum(sig))` (`emacs.c:441-462`). The exit code is
/// the signal number. SIGHUP is 1, SIGINT is 2, SIGTERM is 15.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) enum FatalSignal {
    Hangup = 1,
    #[cfg_attr(not(any(test, feature = "test-support")), allow(dead_code))]
    Interrupt = 2,
    #[cfg_attr(not(any(test, feature = "test-support")), allow(dead_code))]
    Terminate = 15,
}

/// Builds a [`ShutdownRequest`] whose code is the signal number and whose
/// restart flag is false. A method on the value-crate struct would be a new
/// plain-pub identity, and that ledger is already at its ceiling.
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) trait FatalSignalShutdown {
    fn fatal_signal(signal: FatalSignal) -> Self;
}

// Command-loop and keyboard state lives in the evaluator data module
// (stage-4 W2/E6b); these re-exports keep the historical keyboard paths.
pub(crate) use crate::emacs_core::eval::data::command_loop::{
    AUTO_SAVE_TIMEOUT, COMMAND_EXECUTE, CommandKeys, ECHO_KEYSTROKES, ECHO_KEYSTROKES_HELP,
    EXECUTING_KBD_MACRO, HELP_CHAR, HELP_EVENT_LIST, INPUT_METHOD_FUNCTION,
    INTERNAL_TIMER_START_IDLE, KEY_TRANSLATION_MAP, KeyEchoContinuation, KeyEchoState,
    KeyEventOrigin, KeyboardRuntime, LAST_INPUT_EVENT, LAST_NONMENU_EVENT, NonmacroInputEvent,
    PREFIX_HELP_COMMAND, PresentedMouseObservation, ProvenancedKey, SPECIAL_EVENT_MAP,
    SuspendedKeyReaderState, THIS_COMMAND_KEYS_SHIFT_TRANSLATED, TRANSLATE_UPPER_CASE_KEY_BINDINGS,
    UNDEFINED_SYMBOL, UNREAD_INPUT_METHOD_EVENTS, UNREAD_POST_INPUT_METHOD_EVENTS,
    help_event_echo_suffix, num_nonmacro_input_events_symbol,
};
pub use crate::emacs_core::eval::data::command_loop::{
    CommandLoop, KBoard, PrefixArg, PresentedMouseArea, PresentedMouseTarget,
};
use crate::emacs_core::eval::data::mouse_clicks::{
    ButtonGesture, ClickCount, ClickFuzz, ClickPoint, ClickSource, CoalescedScroll,
    CoalescedScrollStep, DoubleClickTime, NsTouchpadEmission, PixelScrollCoalescePolicy,
    ReleasedButton, WheelDirection, event_timestamp,
};
use neomacs_display_protocol::WheelTravel;
use neomacs_display_protocol::frame_time::EventTime;

#[derive(Clone, Debug, PartialEq)]
pub enum FrontendWebValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<FrontendWebValue>),
    Object(std::collections::BTreeMap<String, FrontendWebValue>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrontendWebProcessFailure {
    Crashed,
    ExceededMemoryLimit,
    Terminated,
    Unresponsive,
    LaunchFailed,
    Other(i32),
}

/// The load phases GNU reports through `load-changed` (src/xwidget.c:2427-2447).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrontendLoadPhase {
    Started,
    Redirected,
    Committed,
    Finished,
}

impl FrontendLoadPhase {
    /// The string GNU stores as the event's fourth element.
    pub const fn gnu_name(self) -> &'static str {
        match self {
            Self::Started => "load-started",
            Self::Redirected => "load-redirected",
            Self::Committed => "load-committed",
            Self::Finished => "load-finished",
        }
    }
}

/// One entry in a WebView's back-forward navigation history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrontendWebHistoryItem {
    pub title: String,
    pub uri: String,
}

/// Snapshot of a WebView's back-forward navigation history in GNU relative
/// order (`back[0]` is `-1`, `current` is `0`, `forward[0]` is `+1`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrontendWebHistorySnapshot {
    pub back: Vec<FrontendWebHistoryItem>,
    pub current: Option<FrontendWebHistoryItem>,
    pub forward: Vec<FrontendWebHistoryItem>,
}

impl FrontendWebHistorySnapshot {
    #[must_use]
    pub fn contains_relative(&self, rel_pos: std::num::NonZeroI32) -> bool {
        let raw = rel_pos.get();
        if raw < 0 {
            let index = raw.unsigned_abs().saturating_sub(1) as usize;
            index < self.back.len()
        } else {
            let index = (raw as usize).saturating_sub(1);
            index < self.forward.len()
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum FrontendWebViewEvent {
    Ready {
        id: neomacs_display_protocol::WebViewId,
        generation: u64,
    },
    Failed {
        id: neomacs_display_protocol::WebViewId,
        generation: u64,
        error: String,
    },
    /// Non-fatal single-frame import failure diagnostic; the view stays live
    /// and pending script callbacks remain intact.
    FrameDropped {
        id: neomacs_display_protocol::WebViewId,
        generation: u64,
        error: String,
    },
    Closed {
        id: neomacs_display_protocol::WebViewId,
        generation: u64,
    },
    TitleChanged {
        id: neomacs_display_protocol::WebViewId,
        generation: u64,
        title: String,
    },
    UriChanged {
        id: neomacs_display_protocol::WebViewId,
        generation: u64,
        uri: String,
    },
    LoadProgressChanged {
        id: neomacs_display_protocol::WebViewId,
        generation: u64,
        progress: f64,
    },
    /// One GNU `load-changed` phase; the evaluator turns it into the
    /// `(xwidget-event load-changed XWIDGET STRING)` input event
    /// `lisp/xwidget.el` handles.
    LoadChanged {
        id: neomacs_display_protocol::WebViewId,
        generation: u64,
        phase: FrontendLoadPhase,
    },
    LoadFinished {
        id: neomacs_display_protocol::WebViewId,
        generation: u64,
        navigation: Option<u64>,
    },
    /// A response the browser cannot display; the evaluator turns it into
    /// `(xwidget-event download-callback XWIDGET URL MIME-TYPE FILE-NAME)`.
    DownloadRequested {
        id: neomacs_display_protocol::WebViewId,
        generation: u64,
        uri: String,
        mime_type: String,
        file_name: String,
    },
    ScriptFinished {
        view: neomacs_display_protocol::WebViewId,
        generation: u64,
        request: u64,
        result: Result<FrontendWebValue, String>,
    },
    ProcessFailed {
        id: neomacs_display_protocol::WebViewId,
        generation: u64,
        failure: FrontendWebProcessFailure,
    },
    FocusChanged {
        id: neomacs_display_protocol::WebViewId,
        generation: u64,
        focused: bool,
    },
    HistoryChanged {
        id: neomacs_display_protocol::WebViewId,
        generation: u64,
        history: FrontendWebHistorySnapshot,
    },
}

// ---------------------------------------------------------------------------
// Key events
// ---------------------------------------------------------------------------

/// Modifier flags for key events.
///
/// GNU distinguishes `alt_modifier' from `meta_modifier` (src/event.h), and
/// the NS modifier policy cooks Option to either of them
/// (`parse_solitary_modifier', src/keyboard.c:7917), so this struct carries
/// both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Modifiers {
    pub ctrl: bool,
    pub meta: bool,
    pub shift: bool,
    pub super_: bool,
    pub hyper: bool,
    pub alt: bool,
}

impl Modifiers {
    pub fn none() -> Self {
        Self::default()
    }

    pub fn ctrl() -> Self {
        Self {
            ctrl: true,
            ..Self::default()
        }
    }

    pub fn meta() -> Self {
        Self {
            meta: true,
            ..Self::default()
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn ctrl_meta() -> Self {
        Self {
            ctrl: true,
            meta: true,
            ..Self::default()
        }
    }

    /// Convert to Emacs modifier bitmask.
    pub fn to_bits(&self) -> u32 {
        use neovm_value::keyboard_pure::{
            KEY_CHAR_ALT, KEY_CHAR_CTRL, KEY_CHAR_HYPER, KEY_CHAR_META, KEY_CHAR_SHIFT,
            KEY_CHAR_SUPER,
        };
        let mut bits = 0u32;
        if self.ctrl {
            bits |= KEY_CHAR_CTRL as u32;
        }
        if self.meta {
            bits |= KEY_CHAR_META as u32;
        }
        if self.shift {
            bits |= KEY_CHAR_SHIFT as u32;
        }
        if self.super_ {
            bits |= KEY_CHAR_SUPER as u32;
        }
        if self.hyper {
            bits |= KEY_CHAR_HYPER as u32;
        }
        if self.alt {
            bits |= KEY_CHAR_ALT as u32;
        }
        bits
    }

    /// Parse from Emacs modifier bitmask.
    pub fn from_bits(bits: u32) -> Self {
        use neovm_value::keyboard_pure::{
            KEY_CHAR_ALT, KEY_CHAR_CTRL, KEY_CHAR_HYPER, KEY_CHAR_META, KEY_CHAR_SHIFT,
            KEY_CHAR_SUPER,
        };
        Self {
            ctrl: bits & KEY_CHAR_CTRL as u32 != 0,
            meta: bits & KEY_CHAR_META as u32 != 0,
            shift: bits & KEY_CHAR_SHIFT as u32 != 0,
            super_: bits & KEY_CHAR_SUPER as u32 != 0,
            hyper: bits & KEY_CHAR_HYPER as u32 != 0,
            alt: bits & KEY_CHAR_ALT as u32 != 0,
        }
    }

    /// Append Emacs modifier prefixes in GNU's canonical order
    /// (`apply_modifiers_uncached`, `src/keyboard.c:7495-7500`): `A-C-H-M-S-s-`.
    pub fn push_prefix(&self, out: &mut String) {
        neovm_value::keyboard_pure::push_event_modifier_prefix(self.to_bits() as i64, out);
    }

    /// Format as Emacs modifier prefix (e.g., "C-M-").
    ///
    /// The order is GNU's canonical modifier order (`event_modifier_prefix`,
    /// mirroring keymap.c:1478): A- C- H- M- S- s-.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn prefix_string(&self) -> String {
        let mut s = String::new();
        self.push_prefix(&mut s);
        s
    }

    pub fn is_empty(&self) -> bool {
        !self.ctrl && !self.meta && !self.shift && !self.super_ && !self.hyper && !self.alt
    }
}

/// GNU `event-kind` symbol property set by `modify_event_symbol` /
/// `apply_modifiers` (`src/keyboard.c:7818`, `7675-7682`) on synthesized
/// pointer and gesture event heads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
enum EventHeadKind {
    MouseClick,
    Pinch,
    SwitchFrame,
}

impl EventHeadKind {
    fn symbol(self) -> Value {
        Value::from_sym_id(intern(self.into()))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SpecialInputServiceActivity {
    #[default]
    None,
    Any,
    Resize,
}

impl SpecialInputServiceActivity {
    #[doc(hidden)]
    pub fn record(self, activity: Self) -> Self {
        match (self, activity) {
            (Self::Resize, _) | (_, Self::Resize) => Self::Resize,
            (Self::Any, _) | (_, Self::Any) => Self::Any,
            (Self::None, Self::None) => Self::None,
        }
    }

    #[doc(hidden)]
    pub fn any(self) -> bool {
        matches!(self, Self::Any | Self::Resize)
    }

    #[doc(hidden)]
    pub fn resize(self) -> bool {
        matches!(self, Self::Resize)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct SpecialInputServiceOutcome {
    redisplay_needed: bool,
    activity: SpecialInputServiceActivity,
}

impl SpecialInputServiceOutcome {
    #[doc(hidden)]
    pub fn any_activity() -> Self {
        Self {
            redisplay_needed: false,
            activity: SpecialInputServiceActivity::Any,
        }
    }

    #[doc(hidden)]
    pub fn any_activity_with_redisplay() -> Self {
        Self {
            redisplay_needed: true,
            activity: SpecialInputServiceActivity::Any,
        }
    }

    #[doc(hidden)]
    pub fn resize_with_redisplay() -> Self {
        Self {
            redisplay_needed: true,
            activity: SpecialInputServiceActivity::Resize,
        }
    }

    /// A host callback can mutate displayed Lisp state even when no native
    /// window dimensions changed. Carry its display debt through the wait.
    #[doc(hidden)]
    pub fn after_callback(self) -> Self {
        Self {
            redisplay_needed: true,
            ..self
        }
    }

    #[doc(hidden)]
    pub fn merge(self, other: Self) -> Self {
        Self {
            redisplay_needed: self.redisplay_needed || other.redisplay_needed,
            activity: self.activity.record(other.activity),
        }
    }

    #[doc(hidden)]
    pub fn from_internal_effects(effects: super::frontend_events::InternalEventEffects) -> Self {
        Self {
            redisplay_needed: effects.redisplay_needed,
            activity: SpecialInputServiceActivity::None,
        }
    }

    #[doc(hidden)]
    pub fn has_any_activity(self) -> bool {
        self.activity.any()
    }

    #[doc(hidden)]
    pub fn has_resize_activity(self) -> bool {
        self.activity.resize()
    }

    #[doc(hidden)]
    pub fn redisplay_needed(self) -> bool {
        self.redisplay_needed
    }
}

/// A single key event (keystroke).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct KeyEvent {
    /// The base key (character or named key).
    pub key: Key,
    /// Active modifiers.
    pub modifiers: Modifiers,
}

/// The base key of a keystroke.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// A character key (e.g., 'a', '1', space).
    Char(char),
    /// A named function key.
    Named(NamedKey),
    /// A function key carried by name, for fixed-table keys no [`NamedKey`]
    /// variant enumerates (Undo, Redo, Menu, Henkan, ISO keys, synthetic
    /// platform-native key bands, and non-keysym synthetic events like
    /// `ns-power-off`). Never consults `system-key-alist`.
    Function(String),
    /// A keysym routed through GNU's `system-key-alist` tier
    /// (`src/keyboard.c:6402-6412`, `modify_event_symbol` `7742-7807`): the
    /// 3270 block (`0xfd00..0xfe00`), `0xff00..=0xffff` keys absent from
    /// `lispy_function_keys` (e.g. `Scroll_Lock`), and all vendor keysyms
    /// (bit 28, e.g. `XF86*`, `DRemove`, `hpReset`, `SunProps`).
    ///
    /// Carries the raw X11 keysym so the evaluator can consult the active
    /// keyboard's `system-key-alist` on `keysym & 0x00ff_ffff` first, falling
    /// back to `fallback_name` (the libX11 `XKeysymToString` name, or
    /// `key-<keysym>` when unnamed).
    SystemKeysym {
        keysym: u32,
        fallback_name: std::borrow::Cow<'static, str>,
    },
}

impl Key {
    /// Function-key symbol name without consulting `system-key-alist`, for
    /// tests and transport inspection.
    #[cfg(any(test, feature = "test-support"))]
    pub fn function_name(&self) -> Option<&str> {
        match self {
            Self::Function(name) => Some(name.as_str()),
            Self::SystemKeysym { fallback_name, .. } => Some(fallback_name.as_ref()),
            Self::Char(_) | Self::Named(_) => None,
        }
    }
}

/// Named (non-character) keys.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum NamedKey {
    Return,
    Tab,
    Escape,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Left,
    Right,
    Up,
    Down,
    F(u8), // F1-F24
}

impl KeyEvent {
    pub fn char(c: char) -> Self {
        Self {
            key: Key::Char(c),
            modifiers: Modifiers::none(),
        }
    }

    pub fn char_with_mods(c: char, mods: Modifiers) -> Self {
        Self {
            key: Key::Char(c),
            modifiers: mods,
        }
    }

    pub fn named(key: NamedKey) -> Self {
        Self {
            key: Key::Named(key),
            modifiers: Modifiers::none(),
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn named_with_mods(key: NamedKey, mods: Modifiers) -> Self {
        Self {
            key: Key::Named(key),
            modifiers: mods,
        }
    }

    /// Convert this host key event into the Lisp-visible Emacs event
    /// representation used by the command loop and keymap lookup, consulting
    /// `system_key_alist` for [`Key::SystemKeysym`] keys the way GNU
    /// `modify_event_symbol` (`src/keyboard.c:7749-7807`) does.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn to_emacs_event_value_with_system_key_alist(
        &self,
        system_key_alist: Value,
    ) -> Value {
        if let Key::SystemKeysym {
            keysym,
            ref fallback_name,
        } = self.key
        {
            let mapped = lookup_system_key_alist(system_key_alist, keysym)
                .unwrap_or_else(|| intern(fallback_name.as_ref()));
            let event = crate::emacs_core::eval::keymap_lookup::KeyEvent::Function {
                name: mapped,
                ctrl: self.modifiers.ctrl,
                meta: self.modifiers.meta,
                shift: self.modifiers.shift,
                super_: self.modifiers.super_,
                hyper: self.modifiers.hyper,
                alt: self.modifiers.alt,
            };
            return crate::emacs_core::eval::keymap_lookup::key_event_to_emacs_event(&event);
        }
        self.to_emacs_event_value()
    }

    /// Convert this host key event into the Lisp-visible Emacs event
    /// representation used by the command loop and keymap lookup.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn to_emacs_event_value(&self) -> Value {
        let event = crate::emacs_core::eval::keymap_lookup::KeyEvent::from(self.clone());
        crate::emacs_core::eval::keymap_lookup::key_event_to_emacs_event(&event)
    }

    /// True if this event matches GNU Emacs's active `quit_char`
    /// (`src/keyboard.c:3776-3787`).
    pub fn is_quit_char(&self, quit_char: i64) -> bool {
        let m = self.modifiers;
        if m.meta || m.alt || m.super_ || m.hyper || m.shift {
            return false;
        }
        let Key::Char(ch) = self.key else {
            return false;
        };
        let code = ch as u32;
        if m.ctrl {
            match code {
                0x61..=0x7A => i64::from(code - 0x60) == quit_char,
                0x41..=0x5A => i64::from(code - 0x40) == quit_char,
                0x40 => quit_char == 0,
                0x5B..=0x5F => i64::from(code - 0x40) == quit_char,
                0x3F => quit_char == 127,
                0x00..=0x1F => i64::from(code) == quit_char,
                _ => false,
            }
        } else {
            i64::from(code) == quit_char
        }
    }

    /// True if this event is GNU Emacs's default `quit-char`: `C-g` (`7`).
    pub(crate) fn is_default_quit_char(&self) -> bool {
        self.is_quit_char(7)
    }

    /// Format as Emacs key description (e.g., "C-x", "M-f", "RET").
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn to_description(&self) -> String {
        let emacs_event = self.to_emacs_event_value();
        // A Rust-side label (logs, messages): decode here rather than making
        // the shared builder lossy for the Lisp-facing callers.
        neovm_value::keyboard_pure::describe_single_key_value(&emacs_event, false, SymbolMode::Bare)
            .map(|bytes| neovm_value::emacs_char::to_utf8_lossy(&bytes))
            .unwrap_or_else(|_| format!("{:?}", emacs_event))
    }

    /// Parse an Emacs key description (e.g., "C-x", "M-f").
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn from_description(desc: &str) -> Option<Self> {
        let encoded = super::kbd::parse_kbd_string(desc).ok()?;
        let events = super::kbd::key_events_from_designator(&encoded).ok()?;
        let [event] = events.as_slice() else {
            return None;
        };
        Self::from_emacs_key_event(event.clone())
    }

    #[doc(hidden)]
    pub fn from_emacs_key_event(
        event: crate::emacs_core::eval::keymap_lookup::KeyEvent,
    ) -> Option<Self> {
        match event {
            crate::emacs_core::eval::keymap_lookup::KeyEvent::Char {
                code,
                ctrl,
                meta,
                shift,
                super_,
                hyper,
                alt,
            } => {
                if alt {
                    return None;
                }
                // GNU's `kbd` parser collapses `C-x` into raw control
                // codepoint U+0018 with `ctrl=false` (mirroring elisp
                // `?\C-x => 24`). Reverse that here so terminal-level
                // KeyEvents still carry a `ctrl` modifier for ASCII
                // letters — otherwise `(C-x).key` reads as char 0x18
                // and rendering / matching breaks.
                let (code, ctrl) = if !ctrl
                    && (code as u32) < 0x20
                    && code != '\r'
                    && code != '\t'
                    && code != '\u{1b}'
                    && code != '\u{7f}'
                {
                    let lowered = ((code as u8) | 0x60) as char;
                    if lowered.is_ascii_alphabetic() {
                        (lowered, true)
                    } else {
                        (code, false)
                    }
                } else {
                    (code, ctrl)
                };
                let key = match code {
                    '\r' => Key::Named(NamedKey::Return),
                    '\t' => Key::Named(NamedKey::Tab),
                    '\u{1b}' => Key::Named(NamedKey::Escape),
                    '\u{7f}' => Key::Named(NamedKey::Backspace),
                    other => Key::Char(other),
                };
                Some(KeyEvent {
                    key,
                    modifiers: Modifiers {
                        ctrl,
                        meta,
                        shift,
                        super_,
                        hyper,
                        alt,
                    },
                })
            }
            crate::emacs_core::eval::keymap_lookup::KeyEvent::Function {
                name,
                ctrl,
                meta,
                shift,
                super_,
                hyper,
                alt,
            } => {
                if alt {
                    return None;
                }
                let key = match resolve_sym(name) {
                    "return" => Key::Named(NamedKey::Return),
                    "tab" => Key::Named(NamedKey::Tab),
                    "escape" => Key::Named(NamedKey::Escape),
                    "backspace" => Key::Named(NamedKey::Backspace),
                    "delete" => Key::Named(NamedKey::Delete),
                    "insert" => Key::Named(NamedKey::Insert),
                    "home" => Key::Named(NamedKey::Home),
                    "end" => Key::Named(NamedKey::End),
                    "prior" => Key::Named(NamedKey::PageUp),
                    "next" => Key::Named(NamedKey::PageDown),
                    "left" => Key::Named(NamedKey::Left),
                    "right" => Key::Named(NamedKey::Right),
                    "up" => Key::Named(NamedKey::Up),
                    "down" => Key::Named(NamedKey::Down),
                    other if other.starts_with('f') => {
                        let num = other.strip_prefix('f')?.parse::<u8>().ok()?;
                        Key::Named(NamedKey::F(num))
                    }
                    _ => return None,
                };
                Some(KeyEvent {
                    key,
                    modifiers: Modifiers {
                        ctrl,
                        meta,
                        shift,
                        super_,
                        hyper,
                        alt,
                    },
                })
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Key sequence
// ---------------------------------------------------------------------------

/// A sequence of key events forming a complete key binding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeySequence {
    pub events: Vec<KeyEvent>,
}

impl KeySequence {
    pub fn new() -> Self {
        Self { events: Vec::new() }
    }

    pub fn single(event: KeyEvent) -> Self {
        Self {
            events: vec![event],
        }
    }

    pub fn push(&mut self, event: KeyEvent) {
        self.events.push(event);
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Format as Emacs key sequence description.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn to_description(&self) -> String {
        self.events
            .iter()
            .map(|e| e.to_description())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Parse an Emacs key sequence description (e.g., "C-x C-f").
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn from_description(desc: &str) -> Option<Self> {
        let encoded = super::kbd::parse_kbd_string(desc).ok()?;
        let emacs_events = super::kbd::key_events_from_designator(&encoded).ok()?;
        let events = emacs_events
            .into_iter()
            .map(KeyEvent::from_emacs_key_event)
            .collect::<Option<Vec<_>>>()?;
        Some(Self { events })
    }
}

impl Default for KeySequence {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug)]
struct ReadCharEvent {
    event: Value,
    origin: ReadCharOrigin,
    allow_input_method: bool,
    command_key_recording: CommandKeyRecording,
    input_history: InputHistoryRecording,
}

#[derive(Clone, Copy, Debug)]
enum ReadCharOrigin {
    Ordinary,
    NativeNonKey,
}

#[derive(Clone, Copy, Debug)]
enum InputHistoryRecording {
    BeforeInputMethod,
    AfterInputMethod,
    AlreadyRecorded,
}

/// GNU `read_char` changes the idle epoch only when it has no end time.
/// A timed read inside an idle callback belongs to the existing idle episode.
#[derive(Clone, Copy, Debug)]
enum ReadCharWaitMode {
    Unbounded,
    Timed { deadline: std::time::Instant },
}

impl ReadCharWaitMode {
    #[doc(hidden)]
    pub fn from_timeout(timeout: Option<std::time::Duration>) -> Self {
        match timeout {
            None => Self::Unbounded,
            Some(timeout) => Self::Timed {
                deadline: std::time::Instant::now() + timeout,
            },
        }
    }

    #[doc(hidden)]
    pub fn deadline(self) -> Option<std::time::Instant> {
        match self {
            Self::Unbounded => None,
            Self::Timed { deadline } => Some(deadline),
        }
    }

    #[doc(hidden)]
    pub fn idle_policy(self) -> IdleTransitionPolicy {
        match self {
            Self::Unbounded => IdleTransitionPolicy::Manage,
            Self::Timed { .. } => IdleTransitionPolicy::Preserve,
        }
    }
}

/// Whether input servicing owns the current idle episode. Timed Lisp reads
/// leave it unchanged, including while servicing events in the unified wait.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum IdleTransitionPolicy {
    Manage,
    Preserve,
}

/// A frontend maintenance deadline resumes the same logical input read.
/// Timer and input service still run, but a quiet resume owes no new Lisp
/// preliminary redisplay (GNU keyboard.c:2693-2721).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum ReadCharRedisplayPhase {
    Preliminary,
    IdleMaintenance,
}

/// What one host input event produced for `read_char`.
#[derive(Clone, Copy, Debug)]
enum ReadCharInputOutcome {
    /// A Lisp-visible event.
    Event(Value),
    /// The evaluator consumed the event itself (frontend bookkeeping, a
    /// focus or resize notice).  The read loop redisplays before it waits
    /// again, as GNU's `read_char` does when it loops back to its top.
    Consumed,
    /// Motion inside the glyph last reported.  GNU `x_note_mouse_movement`
    /// returns false for it and queues nothing (xterm.c), so the wait in
    /// `wait_reading_process_output` never returns to `read_char` and does
    /// not redisplay (process.c, the `detect_input_pending_run_timers`
    /// check).  It does not count as a reason to redisplay.
    SuppressedMotion,
}

impl ReadCharInputOutcome {
    fn into_event(self) -> Option<Value> {
        match self {
            Self::Event(value) => Some(value),
            Self::Consumed | Self::SuppressedMotion => None,
        }
    }
}

/// Why `read_char`'s loop is back at its top.  Only a pass whose sole
/// cause is host input may waive the preliminary redisplay for suppressed
/// motion; every other pass keeps the redisplay it owes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadCharPassCause {
    Other,
    HostInput,
}

impl IdleTransitionPolicy {
    #[doc(hidden)]
    pub fn start_idle(self, eval: &mut crate::emacs_core::Context) {
        if matches!(self, Self::Manage) {
            eval.timer_start_idle();
        }
    }

    #[doc(hidden)]
    pub fn stop_idle(self, eval: &mut crate::emacs_core::Context) {
        if matches!(self, Self::Manage) {
            eval.timer_stop_idle();
        }
    }

    #[doc(hidden)]
    pub fn resume_idle(self, eval: &mut crate::emacs_core::Context) {
        if matches!(self, Self::Manage) {
            eval.timer_resume_idle();
        }
    }
}

/// Typed outcome of reading a key sequence, mirroring GNU `read_key_sequence`
/// (`src/keyboard.c:10960-11934`) without boolean side-channels or empty-vec
/// sentinels.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum KeySequenceReadOutcome {
    /// A key sequence completed (bound or undefined).
    Sequence {
        keys: Vec<Value>,
        binding: ReadCommandBinding,
    },
    /// The active keyboard macro iteration ended with no requeued events
    /// pending (GNU `read_key_sequence` returning 0 at `at_end_of_macro_p`).
    KeyboardMacroIterationEnd,
    /// Input reached EOF before completing a sequence (GNU returning 0).
    InputEnd,
    /// The user dismissed a mouse popup menu (GNU `read_char` returning `Qt`
    /// and `read_key_sequence` returning -1, `src/keyboard.c:11297-11302`).
    MenuRejected,
}

/// What GNU `read_char` returns from the place where a mouse menu may supply
/// the next key (src/keyboard.c:2909-2931).
#[derive(Clone, Copy, Debug)]
enum MouseMenuPrompt {
    /// The last event was no mouse event, or an event waits to be read again:
    /// read the next event as usual.
    NotApplicable,
    /// `menu-prompting` is nil. GNU does not read on; the read returns nil as
    /// the next key, so the sequence is undefined.
    MenusOff,
    /// The user dismissed the menu (GNU `Qt`), so there is no key sequence.
    Rejected,
    /// The event of the chosen item.
    Selected(Value),
}

/// Whether GNU `read_char` records an event as a command key:
/// `!reread || this_command_key_count == 0` (src/keyboard.c:3363-3380).
#[derive(Clone, Copy, Debug)]
enum CommandKeyRecording {
    Append,
    /// The event is read again, and it was recorded the first time.
    AppendIfEmpty,
}

impl ReadCharEvent {
    #[doc(hidden)]
    pub fn fresh_input_method_candidate(event: Value) -> Self {
        Self {
            event,
            origin: ReadCharOrigin::Ordinary,
            allow_input_method: true,
            command_key_recording: CommandKeyRecording::Append,
            input_history: InputHistoryRecording::BeforeInputMethod,
        }
    }

    #[doc(hidden)]
    pub fn reread_input_method_candidate(event: Value) -> Self {
        Self {
            event,
            origin: ReadCharOrigin::Ordinary,
            allow_input_method: true,
            command_key_recording: CommandKeyRecording::AppendIfEmpty,
            input_history: InputHistoryRecording::AfterInputMethod,
        }
    }

    #[doc(hidden)]
    pub fn post_input_method(event: Value) -> Self {
        Self {
            event,
            origin: ReadCharOrigin::Ordinary,
            allow_input_method: false,
            command_key_recording: CommandKeyRecording::AppendIfEmpty,
            input_history: InputHistoryRecording::AlreadyRecorded,
        }
    }

    #[doc(hidden)]
    pub fn unread_command(unread: UnreadCommandEvent, arrival: UnreadEventArrival) -> Self {
        match (arrival, unread) {
            (UnreadEventArrival::BeforeInputWait, unread) => Self::reread_command(unread),
            (
                UnreadEventArrival::DuringInputWait,
                UnreadCommandEvent::Fresh(event) | UnreadCommandEvent::Reread(event),
            ) => Self::fresh_input_method_candidate(event),
            (UnreadEventArrival::DuringInputWait, UnreadCommandEvent::AlreadyRecorded(event)) => {
                Self {
                    input_history: InputHistoryRecording::AlreadyRecorded,
                    ..Self::fresh_input_method_candidate(event)
                }
            }
        }
    }

    fn reread_command(unread: UnreadCommandEvent) -> Self {
        match unread {
            UnreadCommandEvent::Fresh(event) => Self {
                // The t wrapper changes command-key bookkeeping, but still
                // jumps past GNU's physical-input recording block.
                input_history: InputHistoryRecording::AfterInputMethod,
                ..Self::fresh_input_method_candidate(event)
            },
            UnreadCommandEvent::Reread(event) => Self::reread_input_method_candidate(event),
            UnreadCommandEvent::AlreadyRecorded(event) => Self {
                input_history: InputHistoryRecording::AlreadyRecorded,
                ..Self::reread_input_method_candidate(event)
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum InputMethodEvent {
    NotApplied,
    Consumed,
    Translated(Value),
}

/// The two command values GNU `read_key_sequence` publishes at its `done`
/// label: the binding the keymaps produced and the command `command_loop_1`
/// executes after one level of `command-remapping`.
///
/// GNU applies the remapping inside `read_key_sequence`, before `unbind_to`,
/// so it uses the keymaps of the buffer that was current while reading
/// (keyboard.c:11860-11868).  `command_loop_1` then reuses that answer
/// (keyboard.c:1464-1495) instead of asking again; asking again would remap a
/// remapped command and would record the wrong `this-original-command`.
/// Keeping the two values in one private-field type makes the relationship
/// explicit at every caller.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)]
pub struct ReadCommandBinding {
    /// GNU `read_key_sequence_cmd`, recorded as `this-original-command`.
    original: Value,
    /// GNU `read_key_sequence_remapped` when non-nil, else `original`.
    executed: Value,
}

impl ReadCommandBinding {
    /// The keymaps bound COMMAND without remapping it.
    #[doc(hidden)]
    pub fn unremapped(command: Value) -> Self {
        Self {
            original: command,
            executed: command,
        }
    }

    /// COMMAND is remapped to TARGET; a nil TARGET means no remapping.
    #[doc(hidden)]
    pub fn remapped(command: Value, target: Value) -> Self {
        Self {
            original: command,
            executed: if target.is_nil() { command } else { target },
        }
    }

    /// Pair the keymaps' answer with the answer of the one remapping lookup
    /// `resolve_active_key_binding` already performed.
    #[doc(hidden)]
    pub fn from_resolution(
        resolution: crate::emacs_core::eval::keymap_lookup::ActiveKeyBindingResolution,
    ) -> Self {
        // `lookup` is what the keymaps bound; `binding` is its one-level
        // remap, or the printable-character self-insert fallback when the
        // keymaps bound nothing at all.
        if resolution.lookup.is_nil() || resolution.lookup.is_fixnum() {
            Self::unremapped(resolution.binding)
        } else {
            Self::remapped(resolution.lookup, resolution.binding)
        }
    }

    #[doc(hidden)]
    pub fn original(self) -> Value {
        self.original
    }

    #[doc(hidden)]
    pub fn executed(self) -> Value {
        self.executed
    }
}

/// A command-loop key read either resolves one complete command or reaches a
/// typed input boundary.  Keeping the boundary distinct from an ordinary
/// `(empty, nil)` tuple prevents callers from accidentally dispatching macro
/// exhaustion as an undefined key sequence.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)]
pub enum CommandKeySequenceRead {
    Command {
        keys: Vec<Value>,
        binding: ReadCommandBinding,
    },
    End(CommandKeySequenceEnd),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum CommandKeySequenceEnd {
    /// GNU `read_key_sequence` returned zero after `at_end_of_macro_p`.
    KeyboardMacroIteration,
    /// The evaluator has no command-input source left to read.
    Input,
    /// GNU `read_key_sequence` returned -1: `read_char` showed a mouse popup
    /// menu and the user rejected it (keyboard.c:11297-11302).  Not an
    /// input-source boundary -- `command_loop_1` "just loops around and reads
    /// another command" (keyboard.c:1436-1441).
    MenuRejected,
}

#[derive(Clone, Debug, PartialEq)]
struct KeySequenceSuffixTranslation {
    start: usize,
    replacement: Vec<Value>,
}

#[derive(Clone, Debug, PartialEq)]
struct CurrentKeySequenceTranslation {
    translated_keys: Vec<ProvenancedKey>,
    has_pending_translation_prefix: bool,
    application: KeySequenceTranslationApplication,
}

/// The key that goes before a mouse event to say where the mouse was.
#[derive(Clone, Copy, Debug, PartialEq)]
enum MouseAreaKey {
    /// A click in any area.
    Click(Value),
    /// Another event of the menu bar, tool bar or tab bar.
    Bar(Value),
}

/// Whether reading a key sequence moved to the buffer clicked on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClickedBuffer {
    Entered,
    Unchanged,
}

/// How a `read-key-sequence` transition updates `last-nonmenu-event`
/// (GNU `src/keyboard.c:11054, 11668-11673`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LastNonmenuEventUpdate {
    /// A new event entered the sequence: record it when its provenance is
    /// non-menu, keeping the preceding mouse click intact for menu selections.
    OnEventEntry,
    /// A translation map, fallback, or drop rewrote the sequence: replay
    /// `last-nonmenu-event` from the last non-menu key in the sequence, or
    /// clear to `nil` when empty.
    AfterRewrite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeySequenceTranslationApplication {
    NotApplied,
    Applied,
}

#[derive(Clone, Copy, Debug)]
enum CommandBindingResolution {
    Current(crate::emacs_core::eval::keymap_lookup::ActiveKeyBindingResolution),
    Stale,
}

impl CommandBindingResolution {
    #[doc(hidden)]
    pub fn invalidate(&mut self) {
        *self = Self::Stale;
    }

    #[doc(hidden)]
    pub fn invalidate_if_applied(&mut self, application: KeySequenceTranslationApplication) {
        if application == KeySequenceTranslationApplication::Applied {
            self.invalidate();
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct KeySequenceShiftTranslation {
    index: usize,
    original_key: ProvenancedKey,
}

#[derive(Clone, Debug)]
enum UndefinedMouseSequenceFallback {
    Rewrite {
        keys: Vec<ProvenancedKey>,
        resolved: crate::emacs_core::eval::keymap_lookup::ActiveKeyBindingResolution,
    },
    Drop {
        retained_keys: Vec<ProvenancedKey>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MouseEventFallbackStep {
    Rewrite,
    Drop,
}

// ---------------------------------------------------------------------------
// Keysym conversion (X11/winit keysyms → neovm-core KeyEvent)
// ---------------------------------------------------------------------------

// X11 keysym constants used by the render thread (winit) and TTY frontend.
pub const XK_RETURN: u32 = 0xFF0D;
pub const XK_TAB: u32 = 0xFF09;
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) const XK_BACKSPACE: u32 = 0xFF08;
pub(crate) const XK_DELETE: u32 = 0xFFFF;
pub const XK_ESCAPE: u32 = 0xFF1B;
pub const XK_LEFT: u32 = 0xFF51;
pub const XK_UP: u32 = 0xFF52;
pub const XK_RIGHT: u32 = 0xFF53;
pub const XK_DOWN: u32 = 0xFF54;
pub(crate) const XK_HOME: u32 = 0xFF50;
pub(crate) const XK_END: u32 = 0xFF57;
pub(crate) const XK_PAGE_UP: u32 = 0xFF55;
pub(crate) const XK_PAGE_DOWN: u32 = 0xFF56;
pub(crate) const XK_INSERT: u32 = 0xFF63;
pub const XK_F1: u32 = 0xFFBE;

// Render thread modifier bitmask constants.
//
// These are the wire values of `neomacs_display_protocol`'s
// `TransportModifierBit` masks (`modifier_policy.rs`); `Alt` and `Hyper`
// were appended when the NS modifier policy (issue #442) taught the
// transport to carry the full GNU modifier set, which distinguishes
// `alt_modifier' from `meta_modifier'.
pub const RENDER_SHIFT_MASK: u32 = 1 << 0;
pub const RENDER_CTRL_MASK: u32 = 1 << 1;
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) const RENDER_META_MASK: u32 = 1 << 2;
pub(crate) const RENDER_SUPER_MASK: u32 = 1 << 3;
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) const RENDER_ALT_MASK: u32 = 1 << 4;
pub(crate) const RENDER_HYPER_MASK: u32 = 1 << 5;

/// Meaning of a character-shaped frontend event before it enters Emacs's
/// command loop.
///
/// A produced text character has already consumed Shift (for example,
/// `Shift+a` produced `A`).  A command chord still needs GNU's
/// `make_lispy_event` case/modifier cooking.  Control chords are distinct
/// because `make_ctrl_char` must retain Shift for letters: `C-S-f` and `C-f`
/// are different Emacs events even though both have control code 6.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrontendCharacterInput {
    Text {
        produced: char,
        shift_pressed: bool,
    },
    NonControlChord {
        produced: char,
        modifiers: NonControlChordModifiers,
    },
    ControlChord {
        produced: char,
        modifiers: ControlChordModifiers,
    },
}

/// Modifier state whose construction proves that Control is not active but
/// another command modifier is.  Keeping this separate from a control chord
/// makes Shift cooking exhaustive at compile time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NonControlChordModifiers(Modifiers);

/// Modifier state whose construction proves that Control is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ControlChordModifiers(Modifiers);

impl FrontendCharacterInput {
    #[doc(hidden)]
    pub fn classify(produced: char, modifiers: Modifiers) -> Self {
        if modifiers.ctrl {
            Self::ControlChord {
                produced,
                modifiers: ControlChordModifiers(modifiers),
            }
        } else if modifiers.meta
            || modifiers.super_
            || modifiers.hyper
            // GNU cooks `parse_solitary_modifier("alt")' to a distinct
            // `alt_modifier' bit (`src/keyboard.c:7941`), which is as much a
            // command modifier as meta: the NS modifier policy can map
            // Option to `alt' (issue #442), and that chord must reach the
            // command loop as `A-x', never as text.
            || modifiers.alt
        {
            Self::NonControlChord {
                produced,
                modifiers: NonControlChordModifiers(modifiers),
            }
        } else {
            Self::Text {
                produced,
                shift_pressed: modifiers.shift,
            }
        }
    }

    #[doc(hidden)]
    pub fn into_key_event(self) -> KeyEvent {
        match self {
            Self::Text {
                produced,
                shift_pressed,
            } => KeyEvent::char_with_mods(
                produced,
                Modifiers {
                    // GNU distinguishes S-SPC even though ordinary shifted
                    // text consumes Shift into the produced character.
                    shift: shift_pressed && produced == ' ',
                    ..Modifiers::none()
                },
            ),
            Self::NonControlChord {
                produced,
                modifiers: NonControlChordModifiers(mut modifiers),
            } => {
                let produced = normalize_command_character_case(produced, modifiers.shift);
                // For non-control chords the character's case/punctuation
                // carries Shift.  Space is GNU's explicit exception.
                modifiers.shift = modifiers.shift && produced == ' ';
                KeyEvent::char_with_mods(produced, modifiers)
            }
            Self::ControlChord {
                produced,
                modifiers: ControlChordModifiers(mut modifiers),
            } => {
                let mut produced = normalize_command_character_case(produced, modifiers.shift);
                // GNU make_ctrl_char converts an uppercase ASCII letter to
                // the same control code as its lowercase form and records
                // the lost case information in CHAR_SHIFT.
                let shifted_control_letter = produced.is_ascii_uppercase();
                if shifted_control_letter {
                    produced = produced.to_ascii_lowercase();
                }
                modifiers.shift = modifiers.shift && (shifted_control_letter || produced == ' ');
                KeyEvent::char_with_mods(produced, modifiers)
            }
        }
    }
}

/// Apply GNU's Caps-Lock-safe command-chord case rule from
/// `src/keyboard.c:make_lispy_event`.
fn normalize_command_character_case(character: char, shift_pressed: bool) -> char {
    if character.is_ascii_uppercase() && !shift_pressed {
        character.to_ascii_lowercase()
    } else if character.is_ascii_lowercase() && shift_pressed {
        character.to_ascii_uppercase()
    } else {
        character
    }
}

/// Convert frontend render/TTY modifier bits into the core modifier model.
pub fn render_modifiers_to_modifiers(bits: u32) -> Modifiers {
    Modifiers {
        ctrl: bits & RENDER_CTRL_MASK != 0,
        meta: bits & RENDER_META_MASK != 0,
        shift: bits & RENDER_SHIFT_MASK != 0,
        super_: bits & RENDER_SUPER_MASK != 0,
        hyper: bits & RENDER_HYPER_MASK != 0,
        alt: bits & RENDER_ALT_MASK != 0,
    }
}

/// Toolkit input identity. Text and keysyms overlap numerically, so their
/// provenance must survive transport (U+FF0D is text; XK_Return is a key).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrontendKey {
    /// A Unicode scalar supplied as text by the toolkit or input method.
    Character(char),
    /// A key identity in the X11/native keysym domain, not a code point.
    Keysym(u32),
}

/// Cook frontend input without interpreting text as a keysym.
/// Key releases are ignored; frame identity and command modifiers are retained.
pub fn render_key_transport_to_input_event(
    key: FrontendKey,
    modifiers: u32,
    pressed: bool,
    emacs_frame_id: u64,
) -> Option<InputEvent> {
    if !pressed {
        return None;
    }

    let key_event = match key {
        FrontendKey::Character(character) => {
            FrontendCharacterInput::classify(character, render_modifiers_to_modifiers(modifiers))
                .into_key_event()
        }
        FrontendKey::Keysym(keysym) => keysym_to_key_event(keysym, modifiers)?,
    };
    Some(InputEvent::key_press_in_frame(key_event, emacs_frame_id))
}

/// Convert a raw keysym and modifier bitmask (from the render thread) into
/// a neovm-core `KeyEvent`.
///
/// Returns `None` for keysyms that should be ignored (modifier-only keys,
/// unknown keysyms, etc.).
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn keysym_to_key_event(keysym: u32, modifiers: u32) -> Option<KeyEvent> {
    let mut mods = render_modifiers_to_modifiers(modifiers);

    let key = match keysym {
        // Raw TTY ESC is GNU's `meta-prefix-char` character, not the named
        // GUI Escape function key.
        0x1B => Key::Char('\u{1b}'),
        // Raw TTY DEL is an ASCII key event in GNU's tty_read_avail_input.
        // Backends that know they saw a physical Backspace key send XK_BACKSPACE.
        0x7F => Key::Char('\u{7f}'),
        // Control characters (Ctrl + letter): winit gives us the control
        // character (0x01-0x1A) as the keysym when Ctrl is held.  Convert
        // back to the corresponding letter and force the ctrl modifier.
        0x01..=0x1A => {
            let ch = (keysym + 0x60) as u8 as char; // 0x18 → 'x'
            mods.ctrl = true;
            Key::Char(ch)
        }
        // Printable ASCII
        0x20..=0x7E => Key::Char(keysym as u8 as char),
        // Raw TTY bytes that are control characters (and thus excluded by
        // the `!ch.is_control()` guard in the catch-all below).  Emitted as
        // Key::Char so they produce the same fixnum events GNU creates in
        // tty_read_avail_input (buf.code = cbuf[i]).
        0x00 => Key::Char('\0'),
        0x1C..=0x1F | 0x80..=0xFF => Key::Char(char::from_u32(keysym).unwrap()),
        // Named keys
        XK_RETURN => Key::Named(NamedKey::Return),
        XK_TAB => Key::Named(NamedKey::Tab),
        XK_BACKSPACE => Key::Named(NamedKey::Backspace),
        XK_DELETE => Key::Named(NamedKey::Delete),
        XK_ESCAPE => Key::Named(NamedKey::Escape),
        XK_LEFT => Key::Named(NamedKey::Left),
        XK_RIGHT => Key::Named(NamedKey::Right),
        XK_UP => Key::Named(NamedKey::Up),
        XK_DOWN => Key::Named(NamedKey::Down),
        XK_HOME => Key::Named(NamedKey::Home),
        XK_END => Key::Named(NamedKey::End),
        XK_PAGE_UP => Key::Named(NamedKey::PageUp),
        XK_PAGE_DOWN => Key::Named(NamedKey::PageDown),
        XK_INSERT => Key::Named(NamedKey::Insert),
        // Modifier keys are state, reported through `ModifiersChanged`.
        k if keysym::is_modifier_key(k) => return None,
        // Function keys.  XK_F1 is 0xffbe and the block is contiguous through
        // XK_F35, so the number is arithmetic rather than a table — which is
        // why F13-F35 are ordinary keys here and not "unsupported".
        k if keysym::is_function_key(k) => {
            Key::Named(NamedKey::F((k - keysym::FUNCTION_KEY_BASE + 1) as u8))
        }
        // X's Unicode keysym block: 0x01000000 + a code point.
        k if (0x0100_0000..=0x0110_ffff).contains(&k) => {
            Key::Char(char::from_u32(k & 0x00ff_ffff).expect("unicode keysym block"))
        }
        // `XK_VoidSymbol` is "no key at all".
        k if k == 0x00ff_ffff => return None,
        // From the special block up, every keysym is a named function key:
        // the cursor, misc, keypad and F blocks, the XF86/vendor space, and
        // the reserved bands for native keys with no keysym.  GNU names each
        // of them (keyboard.c `modify_event_symbol`) and, when even the
        // toolkit's table has no entry, names it after its number — so
        // nothing is dropped merely for being unlisted.
        k if keysym::is_named_keysym(k) => match keysym::resolve_function_key(k) {
            keysym::FunctionKeyResolution::Fixed(name) => Key::Function(name.into_owned()),
            keysym::FunctionKeyResolution::SystemKeysym {
                keysym,
                fallback_name,
            } => Key::SystemKeysym {
                keysym,
                fallback_name,
            },
        },
        // Below the special block, the keysym ranges are character ranges.
        k if char::from_u32(k).is_some_and(|ch| !ch.is_control()) => {
            Key::Char(char::from_u32(k).expect("printed scalar"))
        }
        // What is left is a scalar the arms above did not claim: the
        // remaining non-keys, ignored as GNU ignores them.
        _ => return None,
    };

    Some(match key {
        Key::Char(character) => FrontendCharacterInput::classify(character, mods).into_key_event(),
        Key::Named(named) => KeyEvent::named_with_mods(named, mods),
        Key::Function(name) => KeyEvent {
            key: Key::Function(name),
            modifiers: mods,
        },
        Key::SystemKeysym {
            keysym,
            fallback_name,
        } => KeyEvent {
            key: Key::SystemKeysym {
                keysym,
                fallback_name,
            },
            modifiers: mods,
        },
    })
}

/// Look up `keysym & 0x00ff_ffff` in GNU's `system-key-alist` (`src/keyboard.c:7750`,
/// `7776-7777`: `Fcdr_safe (Fassq (symbol_int, Vsystem_key_alist))`).
///
/// Traverses the full finite alist and exits cleanly on circular lists via
/// Floyd's tortoise-and-hare cycle detection (mirroring GNU `FOR_EACH_TAIL_SAFE`).
fn lookup_system_key_alist(alist: Value, keysym: u32) -> Option<neovm_value::intern::SymId> {
    let target_bits = Value::fixnum(keysym::system_key_alist_code(keysym)).bits();
    let mut hare = alist;
    let mut tortoise = alist;
    let mut advance_tortoise = false;
    while hare.is_cons() {
        let entry = hare.cons_car();
        if entry.is_cons() && entry.cons_car().bits() == target_bits {
            let mapped = entry.cons_cdr();
            if !mapped.is_nil() {
                return mapped.as_bare_symbol_id();
            }
            return None;
        }
        hare = hare.cons_cdr();
        if advance_tortoise && tortoise.is_cons() {
            tortoise = tortoise.cons_cdr();
            if hare.bits() == tortoise.bits() {
                return None;
            }
        }
        advance_tortoise = !advance_tortoise;
    }
    None
}

// ---------------------------------------------------------------------------
// Input event types
// ---------------------------------------------------------------------------

/// Where a typed key, mouse button or wheel arrived: the frame or terminal
/// whose keyboard it belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyboardInputSource {
    /// A tty, through its input target.
    Tty(TtyInputTarget),
    /// A frontend frame id; zero means the selected frame.
    Frame(u64),
}

/// Whether input refused by the keyboard lock shows the "Frame is locked"
/// message: GNU shows it for characters and `mouse-click` events, which are
/// mouse buttons and wheels, only (`src/keyboard.c:2365-2381`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LockedOutNotice {
    Announce,
    Silent,
}

/// Proof that the current keyboard's `defining-kbd-macro` slot is non-nil,
/// GNU's `!NILP (KVAR (current_kboard, defining_kbd_macro))`.  Only
/// [`crate::emacs_core::eval::Context::kbd_macro_recording`] makes one, so
/// an event reaches a macro buffer only while Lisp's view of the slot says
/// a macro is being defined.
#[derive(Debug)]
pub struct KbdMacroRecording {
    _checked: (),
}

/// Typed input the keyboard lock can refuse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LockableInput {
    pub(crate) source: KeyboardInputSource,
    pub(crate) notice: LockedOutNotice,
}

/// Stable owner used to route bytes from a text terminal.
///
/// The primary frontend historically used frame id zero to mean "whichever
/// frame is selected now".  Additional terminals instead identify the
/// terminal itself: their displayed top frame can change after the input
/// thread is created, so baking the opening frame id into that thread is
/// incorrect.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TtyInputTarget {
    SelectedFrame,
    Frame(neovm_value::display_vocab::FrameId),
    Terminal(u64),
}

impl TtyInputTarget {
    #[doc(hidden)]
    pub fn from_frontend_frame_id(emacs_frame_id: u64) -> Self {
        if emacs_frame_id == 0 {
            Self::SelectedFrame
        } else {
            Self::Frame(neovm_value::display_vocab::FrameId(emacs_frame_id))
        }
    }
}

/// Native non-key event identities supported by the frontend.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NativeNonKeyKind {
    PowerOff,
    ShowPrefs,
    ToggleToolbar,
    OpenFile(String),
}

impl NativeNonKeyKind {
    pub(crate) fn to_emacs_event_value(&self) -> Value {
        match self {
            Self::PowerOff => Value::symbol(WellKnown::NsPowerOff.id()),
            Self::ShowPrefs => Value::symbol("ns-show-prefs"),
            Self::ToggleToolbar => Value::symbol("ns-toggle-toolbar"),
            Self::OpenFile(_) => Value::symbol("ns-open-file"),
        }
    }
}

/// Input events from the display layer.
#[derive(Clone, Debug)]
pub enum InputEvent {
    Tracked {
        receipt: neomacs_display_protocol::input_progress::InputDelivery,
        event: Box<InputEvent>,
    },
    /// Native diagnostic observation; unwrapped by the ordered command reader.
    Observed {
        token: neomacs_display_protocol::input_latency::InputToken,
        event: Box<InputEvent>,
    },
    /// Input already routed once while a preceding `switch-frame` event was
    /// unread. Replaying it must not enqueue the same frame switch again.
    FrameSwitchDeferred(Box<InputEvent>),
    /// Uninterpreted bytes from a Unix TTY.
    ///
    /// The evaluator expands this transport batch into ordered
    /// [`Self::TtyByte`] events.  The active read policy then either preserves
    /// each byte or decodes it through the selected keyboard coding system.
    RawTtyBytes {
        bytes: Vec<u8>,
        target: TtyInputTarget,
    },
    /// One still-undecoded byte produced by expanding a
    /// [`Self::RawTtyBytes`] transport batch.
    ///
    /// Keeping bytes queued in this form lets each read decide whether to
    /// preserve or decode them, like GNU's terminal event queue.
    TtyByte { byte: u8, target: TtyInputTarget },
    /// One character produced by decoding one or more [`Self::TtyByte`]
    /// events through `keyboard-coding-system`.
    /// This evaluator-internal event keeps decoded characters in the same
    /// ordered frontend queue as every other input fact.
    TtyCharacter {
        character: neovm_value::emacs_char::EmacsChar,
        target: TtyInputTarget,
    },
    /// Keyboard key press.
    KeyPress { key: KeyEvent, emacs_frame_id: u64 },
    /// A native non-key event represented in Lisp by a function-key symbol.
    ///
    /// GNU NS_NONKEY_EVENT preserves `last-nonmenu-event` like native menu
    /// selection (keyboard.c:4501-4505). Keep that provenance distinct from
    /// a physical key that happens to produce the same symbol.
    NativeNonKey {
        kind: NativeNonKeyKind,
        emacs_frame_id: u64,
    },
    /// Mouse button press.
    MousePress {
        button: MouseButton,
        x: f32,
        y: f32,
        modifiers: Modifiers,
        target_frame_id: u64,
        time: EventTime,
    },
    /// Mouse button release.
    MouseRelease {
        button: MouseButton,
        x: f32,
        y: f32,
        modifiers: Modifiers,
        target_frame_id: u64,
        time: EventTime,
    },
    /// The user used a scroll bar (GNU `SCROLL_BAR_CLICK_EVENT`).
    ScrollBar {
        event: neomacs_display_protocol::ScrollBarEvent,
        modifiers: Modifiers,
        target_frame_id: u64,
        time: EventTime,
    },
    /// Mouse movement.
    MouseMove {
        x: f32,
        y: f32,
        modifiers: Modifiers,
        target_frame_id: u64,
        time: EventTime,
    },
    /// Semantic pointer observation resolved against the displayed presentation.
    PresentedRegion {
        presentation: u64,
        hit: Option<neomacs_display_protocol::PresentedHit>,
        x: f32,
        y: f32,
        target_frame_id: u64,
    },
    /// Mouse scroll.
    MouseScroll {
        delta_x: f32,
        delta_y: f32,
        /// The distance before rounding to whole lines (NS only).
        travel: Option<WheelTravel>,
        x: f32,
        y: f32,
        modifiers: Modifiers,
        target_frame_id: u64,
        time: EventTime,
    },
    /// Precise wheel input. Like GNU's WHEEL_EVENT, this becomes a Lisp wheel
    /// command with a pixel-delta pair for `pixel-scroll-precision`.
    PixelScroll {
        delta_x: f32,
        delta_y: f32,
        x: f32,
        y: f32,
        modifiers: Modifiers,
        target_frame_id: u64,
        time: EventTime,
    },
    /// Trackpad / touchscreen pinch gesture (GNU `PINCH_EVENT`).
    Pinch {
        dx: f64,
        dy: f64,
        scale: f64,
        angle: f64,
        x: f32,
        y: f32,
        modifiers: Modifiers,
        target_frame_id: u64,
        time: EventTime,
    },
    /// End of a touch / trackpad scroll gesture (GNU `TOUCH_END_EVENT`).
    TouchEnd {
        x: f32,
        y: f32,
        target_frame_id: u64,
        time: EventTime,
    },
    /// A display dependency changed and evaluator layout must be republished.
    LayoutInvalidated,
    /// Renderer image-cache lifecycle changed for a stable image identity.
    ImageStateChanged {
        event: neomacs_display_protocol::image::ImageStateEvent,
    },
    /// Popup menu selection.  The display layer reports the selected
    /// zero-based item index; -1 means the menu was cancelled.
    MenuSelection {
        index: i32,
        token: Option<neomacs_display_protocol::menu::MenuToken>,
    },
    /// File(s) dropped onto a GUI frame (GNU `DRAG_N_DROP_EVENT`).
    FileDrop {
        paths: Vec<String>,
        x: f32,
        y: f32,
        target_frame_id: u64,
        time: EventTime,
    },
    /// Text dropped onto a GUI frame (GNU `DRAG_N_DROP_EVENT`).
    TextDrop {
        text: String,
        x: f32,
        y: f32,
        target_frame_id: u64,
        time: EventTime,
    },
    /// Tool-bar item click.  The display layer reports the zero-based
    /// index in the current rendered tool-bar item vector.
    ToolBarClick { index: i32, emacs_frame_id: u64 },
    /// Pointer observation resolved against the immutable displayed presentation.
    PresentedPointer {
        presentation: u64,
        interaction: u32,
        pressed: bool,
        button: u8,
        x: f32,
        y: f32,
        emacs_frame_id: u64,
        time: EventTime,
    },
    /// Renderer installed this presentation as its drawing and hit-test source.
    PresentationActivated {
        presentation: u64,
        emacs_frame_id: u64,
    },
    /// Renderer rejected or superseded this presentation before activation.
    PresentationDiscarded {
        presentation: u64,
        emacs_frame_id: u64,
    },
    /// Renderer no longer displays or generates hits for this presentation.
    PresentationRetired { presentation: u64 },
    /// Menu-bar item click.  `key` is the exact rendered top-level menu key;
    /// x/y and anchor fields are geometry for legacy Lisp and native popup
    /// placement.
    MenuBarClick {
        request_id: Option<neomacs_display_protocol::menu::MenuBarRequestId>,
        index: i32,
        key: String,
        menu_x: f32,
        menu_y: f32,
        anchor_x: f32,
        anchor_y: f32,
        anchor_width: f32,
        anchor_height: f32,
        emacs_frame_id: u64,
        time: EventTime,
    },
    /// Selection of an item from macOS's native global `NSMenu` bar.
    ///
    /// Carries the snapshot `generation` and `item_id` (`[NSMenuItem tag]`),
    /// resolved on Main against [`NativeMenuBarDispatchTable`] into the GNU
    /// `MENU_BAR_EVENT` sequence `[(menu-bar) <pane> <subprefix...> <item>]`.
    NativeMenuBarSelection {
        generation: neomacs_display_protocol::menu::MenuBarGeneration,
        frame_id: neovm_value::display_vocab::FrameId,
        pane_key: String,
        item_id: u32,
    },
    /// One trailing key event expanded from a validated
    /// [`Self::NativeMenuBarSelection`] (mirrors GNU `MENU_BAR_EVENT` after
    /// the leading `(menu-bar)` prefix, `src/keyboard.c:7228-7235`).
    NativeMenuBarEvent {
        key: NativeMenuBarEventKey,
        emacs_frame_id: u64,
    },
    /// Lazy refresh requested by AppKit's `-[NSMenuDelegate menuNeedsUpdate:]`.
    ///
    /// Classified as `ServiceDuringWait` so even synchronous GUI resize waits
    /// (`x-wait-for-event-timeout`) service it on Main without stalling AppKit.
    NativeMenuBarRefreshRequest {
        generation: neomacs_display_protocol::menu::MenuBarGeneration,
        frame_id: neovm_value::display_vocab::FrameId,
        pane_key: Option<String>,
        reply_tx: crossbeam_channel::Sender<neomacs_display_protocol::menu::NativeMenuBarSnapshot>,
    },
    /// Another client or the compositor took SELECTION away from this process.
    SelectionLost {
        selection: neomacs_display_protocol::SelectionName,
        generation: neomacs_display_protocol::SelectionGeneration,
    },
    /// The native selection owner needs the live Lisp value for SELECTION
    /// converted now to answer an external request (marker/overlay values).
    SelectionRefreshRequest {
        selection: neomacs_display_protocol::SelectionName,
        generation: neomacs_display_protocol::SelectionGeneration,
        reply: crossbeam_channel::Sender<
            Option<std::sync::Arc<neomacs_display_protocol::SelectionOfferData>>,
        >,
    },
    /// The AppKit side applied a plan that removed the items of `generation`
    /// from `[NSApp mainMenu]` (a recompute, or a cleared bar). The evaluator
    /// may then forget the table those items were built from (GH #983 N2).
    NativeMenuBarItemsDiscarded {
        generation: neomacs_display_protocol::menu::MenuBarGeneration,
    },
    /// Selection of an item from a macOS window's native external `NSToolbar`.
    ///
    /// Carries the per-frame snapshot `(generation, frame_id, item_id)` stamped
    /// onto the AppKit `NeomacsToolBarItem` subclass and verified on Main
    /// against [`NativeToolBarDispatchTable`] before emitting the GNU
    /// `TOOL_BAR_EVENT` form `(KEY (FRAME tool-bar))` (`src/keyboard.c:7241-7249`).
    NativeToolBarSelection {
        generation: u64,
        frame_id: u64,
        item_id: u32,
        modifiers: u32,
    },
    /// Window resize.
    Resize {
        width: u32,
        height: u32,
        scale_factor: f64,
        emacs_frame_id: u64,
    },
    /// A terminal reply to one resize request, after its actual allocation.
    ResizeRequestCompleted {
        request_id: neovm_value::display_vocab::GuiResizeRequestId,
        emacs_frame_id: u64,
    },
    /// Native outer window position changed (GNU `MOVE_FRAME_EVENT` /
    /// `ConfigureNotify` / `windowDidMove:`).
    WindowMoved {
        x: i32,
        y: i32,
        emacs_frame_id: u64,
        notify: neovm_value::display_vocab::WindowMoveNotify,
    },
    /// Native WM fullscreen / maximized state changed (GNU `x_net_wm_state` /
    /// `windowDidResize:`).
    WindowFullscreenChanged {
        fullscreen: neovm_value::display_vocab::FrameFullscreen,
        emacs_frame_id: u64,
    },
    /// Native OS iconification state changed (GNU `ICONIFY_EVENT` /
    /// `DEICONIFY_EVENT`).
    WindowIconifyChanged {
        transition: neovm_value::display_vocab::WindowIconifyTransition,
        emacs_frame_id: u64,
    },
    /// Native OS window-manager decoration insets changed (e.g. macOS 32 px
    /// overlay title bar on decorated frames vs 0 on undecorated/fullscreen).
    WindowFrameInsetsChanged {
        insets: neovm_value::display_vocab::NativeFrameInsets,
        emacs_frame_id: u64,
    },
    /// Window focus change.
    Focus { focused: bool, emacs_frame_id: u64 },
    /// Monitor configuration changed.
    MonitorsChanged {
        monitors: Vec<crate::emacs_core::builtins::NeomacsMonitorInfo>,
    },
    /// Native desktop preferences, distinct from installed-font catalog changes.
    SystemFontsChanged {
        fonts: crate::emacs_core::eval::protocol::SystemFonts,
        display: neomacs_display_protocol::GraphicalDisplayIdentity,
    },
    /// A Wayland connection has published new font-opening/rendering options.
    SystemFontRenderingChanged {
        display: neomacs_display_protocol::GraphicalDisplayIdentity,
    },
    /// Window-selection change.
    SelectWindow {
        window_id: neovm_edit::emacs_core::display_metrics::WindowId,
    },
    /// Window-manager close request.
    WindowClose { emacs_frame_id: u64 },
    /// GNU `PREEDIT_TEXT_EVENT` (`src/keyboard.c:4306, 7297-7298`,
    /// `src/gtkutil.c:6412-6447`): native input-method preedit update.
    ///
    /// `read_char` builds `(preedit-text TEXT-OR-NIL)` (putting `'cursor t` on
    /// the preedit caret character when `cursor_range` is supplied) and runs
    /// its `special-event-map` binding (`x-preedit-text` in
    /// `lisp/term/neo-win.el`), which installs a window-local `before-string`
    /// overlay laid out inline at point so following text reflows.
    ImePreedit {
        text: Option<String>,
        cursor_range: Option<(usize, usize)>,
        emacs_frame_id: u64,
    },
    /// A TTY connection was lost, rather than a window being closed.
    /// GNU keyboard.c:8129 deletes the whole terminal with `noelisp`;
    /// graphical display loss has a different backend-specific ordering.
    TtyHangup { terminal_id: u64 },
    /// The native graphical display connection closed (render loop exited,
    /// e.g. Wayland/X11 compositor disconnect).
    ///
    /// Mirrors GNU `x_connection_closed` (`src/xterm.c:26745`): retires only
    /// live graphical (`WindowSystem`) terminals and their frames via
    /// `noelisp` without dispatching `handle-delete-frame` onto another
    /// terminal's frame and without clobbering an active `kill-emacs` exit
    /// status.
    DisplayDisconnected,
    /// GNU `THREAD_EVENT`: `thread-signal` targeted the main thread
    /// (`src/thread.c:1007-1013`).  The reader rebuilds
    /// `(thread-event SENDER ERROR-SYMBOL DATA)` and runs its
    /// `special-event-map` binding (`src/keyboard.c`, THREAD_EVENT;
    /// `lisp/thread.el:thread-handle-event`).  The fields carry the exact
    /// Lisp objects GNU stores in `event.arg` (`list3`), so the event keeps
    /// the sender's identity; they travel as [`SharedRoot`]s because a Green
    /// worker produces the event and the main mutator consumes it, and every
    /// input event must stay `Send`.
    ThreadEvent {
        sender: neovm_value::tagged::transport::SharedRoot,
        error_symbol: neovm_value::tagged::transport::SharedRoot,
        data: neovm_value::tagged::transport::SharedRoot,
    },
    /// The display rebuilt its GPU state after a device loss. Renderer-side
    /// media objects are gone: the display host must re-resolve them and a
    /// full redisplay must be forced.
    DisplayReset,
    /// Backend-neutral browser state delivered by the frontend service.
    WebView(FrontendWebViewEvent),
    /// A shader surface failed to build on the render thread after naga
    /// pre-validation accepted it. Runs `neomacs-surface-error-functions`
    /// with the surface id and the renderer's error string.
    SurfaceCreateFailed { id: u32, error: String },
    /// A full-frame shader failed to build on the render thread after
    /// evaluator-side validation accepted it.
    FrameShaderFailed { error: String },
    /// A native video playback session entered a terminal failure state on the
    /// render thread. Runs `neomacs-video-error-functions` with the session id
    /// and error string, or shows an echo-area message when unbound.
    VideoFailed {
        id: neomacs_display_protocol::VideoId,
        error: String,
    },
    /// A compositor-owned neo-term failed to create after reserving its ID.
    TerminalCreateFailed {
        id: crate::emacs_core::eval::protocol::TerminalId,
        error: String,
    },
    /// A compositor-owned neo-term child process exited.
    TerminalExited {
        id: crate::emacs_core::eval::protocol::TerminalId,
    },
    /// A compositor-owned neo-term published a new title.
    TerminalTitleChanged {
        id: crate::emacs_core::eval::protocol::TerminalId,
        title: String,
    },
}

/// One GC-free key event along a native macOS menu-bar command path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeMenuBarEventKey {
    Symbol(neovm_value::intern::SymId),
    Fixnum(i64),
}

impl NativeMenuBarEventKey {
    pub fn from_value(value: Value, symbol_mode: SymbolMode) -> Option<Self> {
        if let Some(sym_id) = value.as_symbol_id(symbol_mode) {
            Some(Self::Symbol(sym_id))
        } else {
            value.as_fixnum().map(Self::Fixnum)
        }
    }

    pub fn to_value(self) -> Value {
        match self {
            Self::Symbol(sym_id) => Value::from_sym_id(sym_id),
            Self::Fixnum(n) => Value::fixnum(n),
        }
    }
}

/// Signature of the last shallow native menu-bar update published to AppKit.
///
/// Mirrors GNU `update_menu_bar`'s rebuild boundary (`src/xdisp.c:14423-14467`):
/// `rebuild_generation` captures `windows_or_buffers_changed || update_mode_lines`
/// and `buffer_modified` captures `window_buffer_changed (w)`. Any change
/// crosses the boundary and marks all NSMenu slots stale, even when top-level
/// heading titles happen to stay the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NativeMenuBarBoundary {
    frame_id: neovm_value::display_vocab::FrameId,
    enabled: bool,
    rebuild_generation: super::MenuBarRebuildGeneration,
    buffer_modified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NativeMenuBarShallowSignature {
    boundary: NativeMenuBarBoundary,
    headings: Vec<(String, String)>,
}

/// The dispatch entries of one published menu-bar snapshot.
///
/// Shallow and disabled snapshots carry none: a recompute empties the
/// submenus of `[NSApp mainMenu]`, so there is nothing on display to click.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeMenuBarDispatch {
    pub generation: neomacs_display_protocol::menu::MenuBarGeneration,
    pub frame_id: neovm_value::display_vocab::FrameId,
    /// When set, only this pane's items resolve (a single-pane deep fill).
    pub pane_key: Option<String>,
    entries: std::collections::BTreeMap<u32, Vec<NativeMenuBarEventKey>>,
}

impl Default for NativeMenuBarDispatch {
    fn default() -> Self {
        Self {
            generation: neomacs_display_protocol::menu::MenuBarGeneration::ZERO,
            // No frame has been stamped yet.
            frame_id: neovm_value::display_vocab::FrameId(0),
            pane_key: None,
            entries: std::collections::BTreeMap::new(),
        }
    }
}

impl NativeMenuBarDispatch {
    fn new(
        generation: neomacs_display_protocol::menu::MenuBarGeneration,
        frame_id: neovm_value::display_vocab::FrameId,
        pane_key: Option<String>,
        entries: std::collections::BTreeMap<u32, Vec<NativeMenuBarEventKey>>,
    ) -> Self {
        Self {
            generation,
            frame_id,
            pane_key,
            entries,
        }
    }

    /// The event keys of `item_id`, when an item built from this table was
    /// clicked: the stamp names this table's generation, frame and pane.
    fn lookup(
        &self,
        generation: neomacs_display_protocol::menu::MenuBarGeneration,
        frame_id: neovm_value::display_vocab::FrameId,
        pane_key: &str,
        item_id: u32,
    ) -> Option<&[NativeMenuBarEventKey]> {
        if generation.is_zero() || self.generation != generation || self.frame_id != frame_id {
            return None;
        }
        if let Some(expected_pane) = self.pane_key.as_deref()
            && expected_pane != pane_key
        {
            return None;
        }
        self.entries.get(&item_id).map(Vec::as_slice)
    }

    /// Trace every `SymId` stored in this table so uninterned symbol keys
    /// bound in menu-bar keymaps stay rooted across GC cycles.
    fn trace_roots_with(&self, visit: &mut dyn FnMut(Value)) {
        for keys in self.entries.values() {
            for key in keys {
                if let NativeMenuBarEventKey::Symbol(sym_id) = *key {
                    visit(Value::from_sym_id(sym_id));
                }
            }
        }
    }
}

/// Generation-stamped lookup mapping `[NSMenuItem tag]` leaf IDs to their GNU
/// `[menu-bar <pane> ... <item>]` event keys on the Main thread.
///
/// Two tables live here. `current` belongs to the newest snapshot. The
/// displayed table (GH #983 N2) belongs to the last deep snapshot published:
/// its items are the ones AppKit shows, and a click carries their generation.
/// A recompute replaces `current` while those items stay on display (an open
/// menu keeps its contents until it closes), so the displayed table is kept
/// until the AppKit side reports that it discarded the items, until the frame
/// is deleted, or until a newer deep snapshot replaces it. GNU needs none of
/// this: a click is resolved against the frame's saved menu vector, by the
/// address of the clicked item's entry (`-[EmacsView menuDown:]`,
/// `src/nsterm.m:9201-9214`; `find_and_call_menu_selection`,
/// `src/menu.c:884`), and that vector cannot change under an open menu,
/// because AppKit tracking is modal inside Emacs's own event loop.
#[derive(Debug, Default)]
pub struct NativeMenuBarDispatchTable {
    /// The evaluator's one source of generations: this table is the producer
    /// that stamps every published menu-bar snapshot.
    generations: neomacs_display_protocol::menu::MenuBarGenerations,
    current: NativeMenuBarDispatch,
    displayed: Option<NativeMenuBarDispatch>,
    last_shallow: Option<NativeMenuBarShallowSignature>,
}

impl NativeMenuBarDispatchTable {
    pub fn next_generation(&mut self) -> neomacs_display_protocol::menu::MenuBarGeneration {
        self.generations.mint()
    }

    pub fn current_generation(&self) -> neomacs_display_protocol::menu::MenuBarGeneration {
        self.current.generation
    }

    pub fn current_frame_id(&self) -> neovm_value::display_vocab::FrameId {
        self.current.frame_id
    }

    /// The generation whose items may still be on display.
    pub fn displayed_generation(
        &self,
    ) -> Option<neomacs_display_protocol::menu::MenuBarGeneration> {
        self.displayed.as_ref().map(|table| table.generation)
    }

    pub fn shallow_boundary_changed(
        &self,
        frame_id: neovm_value::display_vocab::FrameId,
        enabled: bool,
        rebuild_generation: super::MenuBarRebuildGeneration,
        buffer_modified: bool,
    ) -> bool {
        let next = NativeMenuBarBoundary {
            frame_id,
            enabled,
            rebuild_generation,
            buffer_modified,
        };
        self.last_shallow.as_ref().map(|sig| sig.boundary) != Some(next)
    }

    pub fn shallow_headings_for_frame(
        &self,
        frame_id: neovm_value::display_vocab::FrameId,
    ) -> Option<Vec<(String, String)>> {
        self.last_shallow
            .as_ref()
            .filter(|sig| sig.boundary.frame_id == frame_id && sig.boundary.enabled)
            .map(|sig| sig.headings.clone())
    }

    pub fn record_shallow_if_changed(
        &mut self,
        frame_id: neovm_value::display_vocab::FrameId,
        enabled: bool,
        rebuild_generation: super::MenuBarRebuildGeneration,
        buffer_modified: bool,
        headings: &[(String, String)],
    ) -> bool {
        let next = NativeMenuBarShallowSignature {
            boundary: NativeMenuBarBoundary {
                frame_id,
                enabled,
                rebuild_generation,
                buffer_modified,
            },
            headings: headings.to_vec(),
        };
        if self.last_shallow.as_ref() == Some(&next) {
            return false;
        }
        self.last_shallow = Some(next);
        true
    }

    pub fn set_shallow_signature(
        &mut self,
        frame_id: neovm_value::display_vocab::FrameId,
        enabled: bool,
        rebuild_generation: super::MenuBarRebuildGeneration,
        buffer_modified: bool,
        headings: Vec<(String, String)>,
    ) {
        self.last_shallow = Some(NativeMenuBarShallowSignature {
            boundary: NativeMenuBarBoundary {
                frame_id,
                enabled,
                rebuild_generation,
                buffer_modified,
            },
            headings,
        });
    }

    /// A shallow or disabled snapshot became the newest one. It carries no
    /// entries, and it leaves the displayed table alone: whether the items
    /// built from that table are still on display is the AppKit side's to say.
    pub fn update(
        &mut self,
        generation: neomacs_display_protocol::menu::MenuBarGeneration,
        frame_id: neovm_value::display_vocab::FrameId,
        pane_key: Option<String>,
        entries: std::collections::BTreeMap<u32, Vec<NativeMenuBarEventKey>>,
    ) {
        self.current = NativeMenuBarDispatch::new(generation, frame_id, pane_key, entries);
    }

    /// A deep snapshot became the newest one, and its items are the next ones
    /// AppKit displays: the table is both current and displayed. A newer deep
    /// snapshot replaces the displayed table, so exactly one is kept.
    pub fn publish_deep(
        &mut self,
        generation: neomacs_display_protocol::menu::MenuBarGeneration,
        frame_id: neovm_value::display_vocab::FrameId,
        entries: std::collections::BTreeMap<u32, Vec<NativeMenuBarEventKey>>,
    ) {
        let dispatch = NativeMenuBarDispatch::new(generation, frame_id, None, entries);
        self.current = dispatch.clone();
        self.displayed = Some(dispatch);
    }

    /// The AppKit side discarded the items of `generation`. Whether that
    /// releases the displayed table is decided by the generation: a discard
    /// that arrives after a newer deep snapshot was published refers to a
    /// table that is no longer the displayed one, and changes nothing.
    pub fn release_displayed(
        &mut self,
        generation: neomacs_display_protocol::menu::MenuBarGeneration,
    ) -> bool {
        if self.displayed_generation() == Some(generation) {
            self.displayed = None;
            true
        } else {
            false
        }
    }

    /// The frame was deleted. The AppKit side may never report a discard for
    /// a window that is gone, so the tables held for that frame are dropped
    /// here. Neither can match again (a lookup needs the frame), and dropping
    /// them releases their symbols as GC roots.
    pub fn drop_displayed_for_frame(&mut self, frame_id: neovm_value::display_vocab::FrameId) {
        if self
            .displayed
            .as_ref()
            .is_some_and(|table| table.frame_id == frame_id)
        {
            self.displayed = None;
        }
        if self.current.frame_id == frame_id {
            self.current = NativeMenuBarDispatch::default();
        }
    }

    pub fn lookup(
        &self,
        generation: neomacs_display_protocol::menu::MenuBarGeneration,
        frame_id: neovm_value::display_vocab::FrameId,
        pane_key: &str,
        item_id: u32,
    ) -> Option<&[NativeMenuBarEventKey]> {
        self.current
            .lookup(generation, frame_id, pane_key, item_id)
            .or_else(|| {
                self.displayed
                    .as_ref()?
                    .lookup(generation, frame_id, pane_key, item_id)
            })
    }

    /// Trace every `SymId` stored in the current and the displayed table, so
    /// uninterned symbol keys bound in menu-bar keymaps stay rooted across GC
    /// cycles.
    pub fn trace_roots_with(&self, visit: &mut dyn FnMut(Value)) {
        self.current.trace_roots_with(visit);
        if let Some(displayed) = &self.displayed {
            displayed.trace_roots_with(visit);
        }
    }
}

/// Callback invoked on the Main evaluator thread to service an AppKit
/// `menuNeedsUpdate:` refresh request and produce a fresh deep snapshot.
/// `Err` carries a throw out of `activate-menubar-hook` or
/// `menu-bar-update-hook`. An erroring hook function does not reach here: the
/// safe-run seam reports it and runs the remaining functions (GNU
/// `safe_run_hooks`, `keyboard.c:1943-1978`).
pub type NativeMenuBarRefreshFn =
    fn(
        &mut super::Context,
        neovm_value::display_vocab::FrameId,
        Option<&str>,
    )
        -> Result<neomacs_display_protocol::menu::NativeMenuBarSnapshot, neovm_value::error::Flow>;

/// Signature of a single native toolbar button used to skip redundant AppKit
/// rebuilds when a frame's toolbar has not changed across redisplays.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NativeToolBarItemSignature {
    pub key: String,
    pub event_key: NativeMenuBarEventKey,
    pub label: String,
    pub help: String,
    pub image: Option<neomacs_display_protocol::ui_types::ToolBarImageSource>,
    pub enabled: bool,
    pub selected: bool,
    pub item_type: neomacs_display_protocol::ui_types::ToolBarItemType,
}

#[derive(Clone, Debug, Default)]
struct NativeToolBarFrameDispatch {
    generation: u64,
    visible: bool,
    signature: Vec<NativeToolBarItemSignature>,
    entries: std::collections::BTreeMap<u32, NativeMenuBarEventKey>,
}

/// Generation-stamped per-frame dispatch table for macOS native `NSToolbar`
/// items, owned by World `GlobalState` (zero bytes added to `Context`).
///
/// Every top-level macOS GUI frame has its own `NSWindow` and `NSToolbar`, so
/// entries are stored per `frame_id` while `next_generation` is monotonic
/// across the whole World (preventing stale-generation clicks across frames or
/// across frame rebuilds).
#[derive(Clone, Debug, Default)]
pub struct NativeToolBarDispatchTable {
    next_generation: u64,
    frames: std::collections::BTreeMap<u64, NativeToolBarFrameDispatch>,
}

impl NativeToolBarDispatchTable {
    pub fn next_generation(&mut self) -> u64 {
        self.next_generation = self.next_generation.saturating_add(1);
        self.next_generation
    }

    pub fn current_generation(&self, frame_id: u64) -> Option<u64> {
        self.frames.get(&frame_id).map(|entry| entry.generation)
    }

    /// Record `visible` and `items` for `frame_id` if they changed since the
    /// last published snapshot for that frame. Returns `Some(snapshot)` when a
    /// new snapshot must be pushed to AppKit, or `None` when unchanged.
    ///
    /// When `visible` and the ordered list of item keys are unchanged (e.g., an
    /// `:enable`, `:selected`, `:help`, or `:label` update in place), the
    /// frame's `generation` is preserved so in-flight clicks on unchanged
    /// enabled items are not falsely dropped as stale (`src/nsmenu.m:1305-1340`).
    /// Only enabled actionable items are stored in the dispatch table so a
    /// disabled item click can never execute a Lisp command even if AppKit or a
    /// test harness attempts to trigger it.
    pub fn publish_if_changed(
        &mut self,
        frame_id: u64,
        visible: bool,
        inhibit_implied_resize: bool,
        items: &[NativeToolBarItemSignature],
    ) -> Option<neomacs_display_protocol::tool_bar::NativeToolBarSnapshot> {
        let effective_items: &[NativeToolBarItemSignature] = if visible { items } else { &[] };
        let existing_same_layout = self.frames.get(&frame_id).and_then(|existing| {
            if existing.visible == visible && existing.signature.as_slice() == effective_items {
                return Some(Ok(existing.generation));
            }
            if existing.visible == visible
                && existing.signature.len() == effective_items.len()
                && existing
                    .signature
                    .iter()
                    .zip(effective_items.iter())
                    .all(|(a, b)| a.key == b.key)
            {
                return Some(Err(existing.generation));
            }
            None
        });
        if matches!(existing_same_layout, Some(Ok(_))) {
            return None;
        }
        let generation = match existing_same_layout {
            Some(Err(existing_gen)) => existing_gen,
            _ => self.next_generation(),
        };
        let mut entries = std::collections::BTreeMap::new();
        let mut snapshot_items = Vec::with_capacity(effective_items.len());
        for (idx, item) in effective_items.iter().enumerate() {
            let item_id = (idx as u32).saturating_add(1);
            if item.enabled {
                entries.insert(item_id, item.event_key);
            }
            snapshot_items.push(neomacs_display_protocol::tool_bar::NativeToolBarItem {
                item_id,
                key: item.key.clone(),
                label: item.label.clone(),
                help: item.help.clone(),
                image: item.image.clone(),
                enabled: item.enabled,
                selected: item.selected,
                item_type: item.item_type,
            });
        }
        self.frames.insert(
            frame_id,
            NativeToolBarFrameDispatch {
                generation,
                visible,
                signature: effective_items.to_vec(),
                entries,
            },
        );
        Some(neomacs_display_protocol::tool_bar::NativeToolBarSnapshot {
            generation,
            frame_id,
            visible,
            inhibit_implied_resize,
            items: snapshot_items,
        })
    }

    pub fn remove_frame(&mut self, frame_id: u64) {
        self.frames.remove(&frame_id);
    }

    pub fn lookup(
        &self,
        generation: u64,
        frame_id: u64,
        item_id: u32,
    ) -> Option<NativeMenuBarEventKey> {
        if generation == 0 || item_id == 0 {
            return None;
        }
        let frame = self.frames.get(&frame_id)?;
        if frame.generation != generation {
            return None;
        }
        frame.entries.get(&item_id).copied()
    }

    /// Trace every `SymId` stored across per-frame toolbar dispatch tables so
    /// uninterned symbol keys stay rooted across GC cycles.
    pub fn trace_roots_with(&self, visit: &mut dyn FnMut(Value)) {
        for frame in self.frames.values() {
            for key in frame.entries.values() {
                if let NativeMenuBarEventKey::Symbol(sym_id) = *key {
                    visit(Value::from_sym_id(sym_id));
                }
            }
        }
    }
}

/// Apply render modifier bits to a `TOOL_BAR_EVENT` key (`src/keyboard.c:7247`):
/// symbol keys receive `A-C-H-M-S-s-` modifier prefixes, while non-symbol keys
/// (such as integer/character events) pass through unmodified.
pub fn apply_tool_bar_event_key_modifiers(
    event_key: NativeMenuBarEventKey,
    modifiers_bits: u32,
) -> Value {
    match event_key {
        NativeMenuBarEventKey::Symbol(sym_id) => {
            if modifiers_bits == 0 {
                Value::from_sym_id(sym_id)
            } else {
                let sym_name = apply_tool_bar_event_modifiers(
                    neovm_value::intern::resolve_sym(sym_id),
                    modifiers_bits,
                );
                Value::symbol(neovm_value::intern::intern(&sym_name))
            }
        }
        NativeMenuBarEventKey::Fixnum(n) => Value::fixnum(n),
    }
}

/// Apply render modifier bits to a `TOOL_BAR_EVENT` symbol name in GNU's exact
/// `apply_modifiers_uncached` prefix order (`src/keyboard.c:7247, 7495-7500`).
pub fn apply_tool_bar_event_modifiers(key_name: &str, modifiers_bits: u32) -> String {
    if modifiers_bits == 0 {
        return key_name.to_owned();
    }
    let mods = render_modifiers_to_modifiers(modifiers_bits);
    let mut out = String::with_capacity(key_name.len() + 12);
    mods.push_prefix(&mut out);
    out.push_str(key_name);
    out
}

impl InputEvent {
    fn read_char_origin(&self) -> ReadCharOrigin {
        match self {
            Self::NativeNonKey { .. }
            | Self::NativeMenuBarSelection { .. }
            | Self::NativeMenuBarEvent { .. }
            | Self::NativeToolBarSelection { .. } => ReadCharOrigin::NativeNonKey,
            Self::Tracked { event, .. }
            | Self::Observed { event, .. }
            | Self::FrameSwitchDeferred(event) => event.read_char_origin(),
            Self::RawTtyBytes { .. }
            | Self::TtyByte { .. }
            | Self::TtyCharacter { .. }
            | Self::KeyPress { .. }
            | Self::MousePress { .. }
            | Self::MouseRelease { .. }
            | Self::ScrollBar { .. }
            | Self::MouseMove { .. }
            | Self::PresentedRegion { .. }
            | Self::MouseScroll { .. }
            | Self::PixelScroll { .. }
            | Self::Pinch { .. }
            | Self::TouchEnd { .. }
            | Self::LayoutInvalidated
            | Self::ImageStateChanged { .. }
            | Self::MenuSelection { .. }
            | Self::FileDrop { .. }
            | Self::TextDrop { .. }
            | Self::ToolBarClick { .. }
            | Self::PresentedPointer { .. }
            | Self::PresentationActivated { .. }
            | Self::PresentationDiscarded { .. }
            | Self::PresentationRetired { .. }
            | Self::MenuBarClick { .. }
            | Self::NativeMenuBarRefreshRequest { .. }
            | Self::SelectionLost { .. }
            | Self::SelectionRefreshRequest { .. }
            | Self::NativeMenuBarItemsDiscarded { .. }
            | Self::Resize { .. }
            | Self::ResizeRequestCompleted { .. }
            | Self::WindowMoved { .. }
            | Self::WindowFullscreenChanged { .. }
            | Self::WindowIconifyChanged { .. }
            | Self::WindowFrameInsetsChanged { .. }
            | Self::Focus { .. }
            | Self::MonitorsChanged { .. }
            | Self::SystemFontsChanged { .. }
            | Self::SystemFontRenderingChanged { .. }
            | Self::SelectWindow { .. }
            | Self::WindowClose { .. }
            | Self::ImePreedit { .. }
            | Self::TtyHangup { .. }
            | Self::DisplayDisconnected
            | Self::ThreadEvent { .. }
            | Self::DisplayReset
            | Self::WebView(_)
            | Self::SurfaceCreateFailed { .. }
            | Self::FrameShaderFailed { .. }
            | Self::VideoFailed { .. }
            | Self::TerminalCreateFailed { .. }
            | Self::TerminalExited { .. }
            | Self::TerminalTitleChanged { .. } => ReadCharOrigin::Ordinary,
        }
    }

    pub fn raw_tty_bytes(bytes: Vec<u8>, emacs_frame_id: u64) -> Self {
        Self::RawTtyBytes {
            bytes,
            target: TtyInputTarget::from_frontend_frame_id(emacs_frame_id),
        }
    }

    pub fn raw_tty_bytes_for_terminal(bytes: Vec<u8>, terminal_id: u64) -> Self {
        Self::RawTtyBytes {
            bytes,
            target: TtyInputTarget::Terminal(terminal_id),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn key_press(key: KeyEvent) -> Self {
        Self::KeyPress {
            key,
            emacs_frame_id: 0,
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn key_press_in_frame(key: KeyEvent, emacs_frame_id: u64) -> Self {
        Self::KeyPress {
            key,
            emacs_frame_id,
        }
    }

    /// The typed input this event is, for the keyboard input lock: where it
    /// was typed and whether a refused copy announces the lock.  Keys, mouse
    /// buttons and wheels belong to the keyboard of the frame or terminal
    /// they arrived on (GNU `event_to_kboard`); frame and display
    /// bookkeeping events belong to none and are never refused.
    pub(crate) fn lockable_input(&self) -> Option<LockableInput> {
        let (source, notice) = match self {
            Self::Tracked { event, .. }
            | Self::Observed { event, .. }
            | Self::FrameSwitchDeferred(event) => return event.lockable_input(),
            Self::RawTtyBytes { target, .. }
            | Self::TtyByte { target, .. }
            | Self::TtyCharacter { target, .. } => {
                (KeyboardInputSource::Tty(*target), LockedOutNotice::Announce)
            }
            Self::KeyPress {
                key,
                emacs_frame_id,
            } => (
                KeyboardInputSource::Frame(*emacs_frame_id),
                if key.to_emacs_event_value().is_fixnum() {
                    LockedOutNotice::Announce
                } else {
                    LockedOutNotice::Silent
                },
            ),
            // Buttons and wheels are both `mouse-click` events
            // (`make_lispy_event`, `src/keyboard.c:6736`, 6836).
            Self::MousePress {
                target_frame_id, ..
            }
            | Self::MouseRelease {
                target_frame_id, ..
            }
            | Self::ScrollBar {
                target_frame_id, ..
            }
            | Self::MouseScroll {
                target_frame_id, ..
            }
            | Self::PixelScroll {
                target_frame_id, ..
            } => (
                KeyboardInputSource::Frame(*target_frame_id),
                LockedOutNotice::Announce,
            ),
            Self::NativeNonKey { emacs_frame_id, .. } => (
                KeyboardInputSource::Frame(*emacs_frame_id),
                LockedOutNotice::Silent,
            ),
            Self::Pinch {
                target_frame_id, ..
            }
            | Self::TouchEnd {
                target_frame_id, ..
            } => (
                KeyboardInputSource::Frame(*target_frame_id),
                LockedOutNotice::Silent,
            ),
            Self::MouseMove { .. }
            | Self::PresentedRegion { .. }
            | Self::LayoutInvalidated
            | Self::ImageStateChanged { .. }
            | Self::MenuSelection { .. }
            | Self::FileDrop { .. }
            | Self::TextDrop { .. }
            | Self::ToolBarClick { .. }
            | Self::PresentedPointer { .. }
            | Self::PresentationActivated { .. }
            | Self::PresentationDiscarded { .. }
            | Self::PresentationRetired { .. }
            | Self::MenuBarClick { .. }
            | Self::NativeMenuBarSelection { .. }
            | Self::NativeMenuBarEvent { .. }
            | Self::NativeMenuBarRefreshRequest { .. }
            | Self::SelectionLost { .. }
            | Self::SelectionRefreshRequest { .. }
            | Self::NativeMenuBarItemsDiscarded { .. }
            | Self::NativeToolBarSelection { .. }
            | Self::Resize { .. }
            | Self::ResizeRequestCompleted { .. }
            | Self::WindowMoved { .. }
            | Self::WindowFullscreenChanged { .. }
            | Self::WindowIconifyChanged { .. }
            | Self::WindowFrameInsetsChanged { .. }
            | Self::Focus { .. }
            | Self::MonitorsChanged { .. }
            | Self::SystemFontsChanged { .. }
            | Self::SystemFontRenderingChanged { .. }
            | Self::SelectWindow { .. }
            | Self::WindowClose { .. }
            | Self::ImePreedit { .. }
            | Self::TtyHangup { .. }
            | Self::DisplayDisconnected
            | Self::ThreadEvent { .. }
            | Self::DisplayReset
            | Self::WebView(_)
            | Self::SurfaceCreateFailed { .. }
            | Self::FrameShaderFailed { .. }
            | Self::VideoFailed { .. }
            | Self::TerminalCreateFailed { .. }
            | Self::TerminalExited { .. }
            | Self::TerminalTitleChanged { .. } => return None,
        };
        Some(LockableInput { source, notice })
    }

    /// Where a quit character in this event was typed, as its producer
    /// knows it, for the store-time quit check
    /// ([`neovm_value::quit::QuitRequest::quit_disposition`]).  The primary
    /// tty's bytes name the selected frame but come from its own terminal.
    pub fn quit_input_source(&self) -> Option<neovm_value::quit::QuitInputSource> {
        use neovm_value::quit::QuitInputSource;

        use neovm_value::display_vocab::{DisplayTerminalId, FrameId};

        Some(match self.lockable_input()?.source {
            KeyboardInputSource::Tty(TtyInputTarget::SelectedFrame) => QuitInputSource::Terminal(
                DisplayTerminalId::new(crate::emacs_core::eval::protocol::tty_host::TERMINAL_ID),
            ),
            KeyboardInputSource::Tty(TtyInputTarget::Frame(frame)) => {
                QuitInputSource::Frame(FrameId(frame.0))
            }
            KeyboardInputSource::Tty(TtyInputTarget::Terminal(terminal)) => {
                QuitInputSource::Terminal(DisplayTerminalId::new(terminal))
            }
            KeyboardInputSource::Frame(frame) => QuitInputSource::Frame(FrameId(frame)),
        })
    }

    /// The part of this input from its last quit character on: GNU's quit
    /// character empties the keyboard's queue, including what the same read
    /// delivered before it (`src/keyboard.c:3794-3812`).
    fn from_last_quit_char(self, quit_char: i64) -> Self {
        match self {
            Self::RawTtyBytes { mut bytes, target } => {
                if let Ok(quit) = u8::try_from(quit_char & 0o377)
                    && let Some(last) = bytes.iter().rposition(|&byte| byte == quit)
                {
                    bytes.drain(..last);
                }
                Self::RawTtyBytes { bytes, target }
            }
            other => other,
        }
    }

    /// Whether this typed input carries the quit character, which replaces
    /// what a locked-out keyboard had queued (`src/keyboard.c:3786-3811`).
    /// GNU compares only keystrokes (`ASCII_KEYSTROKE_EVENT`).
    pub fn is_quit_input(&self, quit_char: i64) -> bool {
        match self {
            Self::Tracked { event, .. }
            | Self::Observed { event, .. }
            | Self::FrameSwitchDeferred(event) => event.is_quit_input(quit_char),
            Self::RawTtyBytes { bytes, .. } => {
                u8::try_from(quit_char & 0o377).is_ok_and(|quit| bytes.contains(&quit))
            }
            Self::TtyByte { byte, .. } => i64::from(*byte) == quit_char,
            Self::TtyCharacter { character, .. } => i64::from(character.code()) == quit_char,
            Self::KeyPress { key, .. } => key.is_quit_char(quit_char),
            Self::NativeNonKey { .. }
            | Self::MousePress { .. }
            | Self::MouseRelease { .. }
            | Self::ScrollBar { .. }
            | Self::MouseMove { .. }
            | Self::PresentedRegion { .. }
            | Self::MouseScroll { .. }
            | Self::PixelScroll { .. }
            | Self::Pinch { .. }
            | Self::TouchEnd { .. }
            | Self::LayoutInvalidated
            | Self::ImageStateChanged { .. }
            | Self::MenuSelection { .. }
            | Self::FileDrop { .. }
            | Self::TextDrop { .. }
            | Self::ToolBarClick { .. }
            | Self::PresentedPointer { .. }
            | Self::PresentationActivated { .. }
            | Self::PresentationDiscarded { .. }
            | Self::PresentationRetired { .. }
            | Self::MenuBarClick { .. }
            | Self::NativeMenuBarSelection { .. }
            | Self::NativeMenuBarEvent { .. }
            | Self::NativeMenuBarRefreshRequest { .. }
            | Self::SelectionLost { .. }
            | Self::SelectionRefreshRequest { .. }
            | Self::NativeMenuBarItemsDiscarded { .. }
            | Self::NativeToolBarSelection { .. }
            | Self::Resize { .. }
            | Self::ResizeRequestCompleted { .. }
            | Self::WindowMoved { .. }
            | Self::WindowFullscreenChanged { .. }
            | Self::WindowIconifyChanged { .. }
            | Self::WindowFrameInsetsChanged { .. }
            | Self::Focus { .. }
            | Self::MonitorsChanged { .. }
            | Self::SystemFontsChanged { .. }
            | Self::SystemFontRenderingChanged { .. }
            | Self::SelectWindow { .. }
            | Self::WindowClose { .. }
            | Self::ImePreedit { .. }
            | Self::TtyHangup { .. }
            | Self::DisplayDisconnected
            | Self::ThreadEvent { .. }
            | Self::DisplayReset
            | Self::WebView(_)
            | Self::SurfaceCreateFailed { .. }
            | Self::FrameShaderFailed { .. }
            | Self::VideoFailed { .. }
            | Self::TerminalCreateFailed { .. }
            | Self::TerminalExited { .. }
            | Self::TerminalTitleChanged { .. } => false,
        }
    }

    /// Frame ids this transport event still names.
    ///
    /// The queue stores the id, not the frame object. GNU's keyboard buffer
    /// stores the frame Lisp object, which is what keeps a deleted frame
    /// alive (`frame.c` recent_keys). A zero id means "selected frame at
    /// read time" and does not name a frame to retain.
    pub(crate) fn retained_frame_ids(&self, out: &mut Vec<u64>) {
        match self {
            Self::Tracked { event, .. }
            | Self::Observed { event, .. }
            | Self::FrameSwitchDeferred(event) => event.retained_frame_ids(out),
            Self::RawTtyBytes { target, .. }
            | Self::TtyByte { target, .. }
            | Self::TtyCharacter { target, .. } => {
                if let TtyInputTarget::Frame(frame_id) = target {
                    out.push(frame_id.0);
                }
            }
            Self::KeyPress { emacs_frame_id, .. }
            | Self::NativeNonKey { emacs_frame_id, .. }
            | Self::ToolBarClick { emacs_frame_id, .. }
            | Self::PresentedPointer { emacs_frame_id, .. }
            | Self::PresentationActivated { emacs_frame_id, .. }
            | Self::PresentationDiscarded { emacs_frame_id, .. }
            | Self::MenuBarClick { emacs_frame_id, .. }
            | Self::NativeMenuBarEvent { emacs_frame_id, .. }
            | Self::Resize { emacs_frame_id, .. }
            | Self::ResizeRequestCompleted { emacs_frame_id, .. }
            | Self::WindowMoved { emacs_frame_id, .. }
            | Self::WindowFullscreenChanged { emacs_frame_id, .. }
            | Self::WindowIconifyChanged { emacs_frame_id, .. }
            | Self::WindowFrameInsetsChanged { emacs_frame_id, .. }
            | Self::Focus { emacs_frame_id, .. }
            | Self::WindowClose { emacs_frame_id, .. }
            | Self::ImePreedit { emacs_frame_id, .. } => {
                if *emacs_frame_id != 0 {
                    out.push(*emacs_frame_id);
                }
            }
            Self::MousePress {
                target_frame_id, ..
            }
            | Self::MouseRelease {
                target_frame_id, ..
            }
            | Self::ScrollBar {
                target_frame_id, ..
            }
            | Self::MouseMove {
                target_frame_id, ..
            }
            | Self::PresentedRegion {
                target_frame_id, ..
            }
            | Self::MouseScroll {
                target_frame_id, ..
            }
            | Self::PixelScroll {
                target_frame_id, ..
            }
            | Self::Pinch {
                target_frame_id, ..
            }
            | Self::TouchEnd {
                target_frame_id, ..
            }
            | Self::FileDrop {
                target_frame_id, ..
            }
            | Self::TextDrop {
                target_frame_id, ..
            } => {
                if *target_frame_id != 0 {
                    out.push(*target_frame_id);
                }
            }
            Self::LayoutInvalidated
            | Self::ImageStateChanged { .. }
            | Self::MenuSelection { .. }
            | Self::NativeMenuBarSelection { .. }
            | Self::NativeMenuBarRefreshRequest { .. }
            | Self::SelectionLost { .. }
            | Self::SelectionRefreshRequest { .. }
            | Self::NativeMenuBarItemsDiscarded { .. }
            | Self::NativeToolBarSelection { .. }
            | Self::PresentationRetired { .. }
            | Self::MonitorsChanged { .. }
            | Self::SystemFontsChanged { .. }
            | Self::SystemFontRenderingChanged { .. }
            | Self::SelectWindow { .. }
            | Self::TtyHangup { .. }
            | Self::DisplayDisconnected
            | Self::ThreadEvent { .. }
            | Self::DisplayReset
            | Self::WebView(_)
            | Self::SurfaceCreateFailed { .. }
            | Self::FrameShaderFailed { .. }
            | Self::VideoFailed { .. }
            | Self::TerminalCreateFailed { .. }
            | Self::TerminalExited { .. }
            | Self::TerminalTitleChanged { .. } => {}
        }
    }

    /// GNU `kbd_buffer_store_event_hold` (`src/keyboard.c:3776-3836`):
    /// intercept occurrences of the active `quit_char` at the input-producer
    /// boundary so they raise `QuitRequest` without ALSO being queued as
    /// ordinary keystrokes. Returns `(intercepted_count, remaining_event)`.
    ///
    /// For `RawTtyBytes`, only bytes matching `quit_char` are stripped; any
    /// surrounding bytes stay in order in `remaining_event`.
    pub fn intercept_quit_char(self, quit_char: i64) -> (u32, Option<Self>) {
        match self {
            Self::RawTtyBytes { mut bytes, target } => {
                let quit_byte = u8::try_from(quit_char & 0o377).ok();
                let count = quit_byte
                    .map(|qb| {
                        u32::try_from(bytes.iter().filter(|&&b| b == qb).count())
                            .unwrap_or(u32::MAX)
                    })
                    .unwrap_or(0);
                if count == 0 {
                    return (0, Some(Self::RawTtyBytes { bytes, target }));
                }
                if let Some(qb) = quit_byte {
                    bytes.retain(|&b| b != qb);
                }
                if bytes.is_empty() {
                    (count, None)
                } else {
                    (count, Some(Self::RawTtyBytes { bytes, target }))
                }
            }
            Self::TtyByte { byte, target } => {
                if i64::from(byte) == quit_char {
                    (1, None)
                } else {
                    (0, Some(Self::TtyByte { byte, target }))
                }
            }
            Self::TtyCharacter { character, target } => {
                if i64::from(character.code()) == quit_char {
                    (1, None)
                } else {
                    (0, Some(Self::TtyCharacter { character, target }))
                }
            }
            Self::KeyPress {
                key,
                emacs_frame_id,
            } => {
                if key.is_quit_char(quit_char) {
                    (1, None)
                } else {
                    (
                        0,
                        Some(Self::KeyPress {
                            key,
                            emacs_frame_id,
                        }),
                    )
                }
            }
            Self::FrameSwitchDeferred(event) => match event.intercept_quit_char(quit_char) {
                (count, Some(rest)) => (count, Some(Self::FrameSwitchDeferred(Box::new(rest)))),
                (count, None) => (count, None),
            },
            other => (0, Some(other)),
        }
    }

    /// How many default quit (`C-g` / `0x07`) presses this transport event
    /// carries. A single `RawTtyBytes` chunk may coalesce multiple `0x07`
    /// bytes; counting each preserves GNU's `force_quit_count` across rapid
    /// TTY presses.
    pub fn default_quit_count(&self) -> u32 {
        match self {
            Self::RawTtyBytes { bytes, .. } => {
                u32::try_from(bytes.iter().filter(|&&b| b == 0x07).count()).unwrap_or(u32::MAX)
            }
            Self::TtyByte { byte, .. } => u32::from(*byte == 0x07),
            Self::TtyCharacter { character, .. } => u32::from(character.code() == 0x07),
            Self::KeyPress { key, .. } => u32::from(key.is_default_quit_char()),
            Self::FrameSwitchDeferred(event) => event.default_quit_count(),
            Self::Tracked { .. }
            | Self::Observed { .. }
            | Self::NativeNonKey { .. }
            | Self::MousePress { .. }
            | Self::MouseRelease { .. }
            | Self::ScrollBar { .. }
            | Self::MouseMove { .. }
            | Self::PresentedRegion { .. }
            | Self::MouseScroll { .. }
            | Self::PixelScroll { .. }
            | Self::Pinch { .. }
            | Self::TouchEnd { .. }
            | Self::LayoutInvalidated
            | Self::ImageStateChanged { .. }
            | Self::MenuSelection { .. }
            | Self::FileDrop { .. }
            | Self::TextDrop { .. }
            | Self::ToolBarClick { .. }
            | Self::PresentedPointer { .. }
            | Self::PresentationActivated { .. }
            | Self::PresentationDiscarded { .. }
            | Self::PresentationRetired { .. }
            | Self::MenuBarClick { .. }
            | Self::NativeMenuBarSelection { .. }
            | Self::NativeMenuBarEvent { .. }
            | Self::NativeMenuBarRefreshRequest { .. }
            | Self::SelectionLost { .. }
            | Self::SelectionRefreshRequest { .. }
            | Self::NativeMenuBarItemsDiscarded { .. }
            | Self::NativeToolBarSelection { .. }
            | Self::Resize { .. }
            | Self::ResizeRequestCompleted { .. }
            | Self::WindowMoved { .. }
            | Self::WindowFullscreenChanged { .. }
            | Self::WindowIconifyChanged { .. }
            | Self::WindowFrameInsetsChanged { .. }
            | Self::Focus { .. }
            | Self::MonitorsChanged { .. }
            | Self::SystemFontsChanged { .. }
            | Self::SystemFontRenderingChanged { .. }
            | Self::SelectWindow { .. }
            | Self::WindowClose { .. }
            | Self::ImePreedit { .. }
            | Self::TtyHangup { .. }
            | Self::DisplayDisconnected
            // A THREAD_EVENT is an input event, never the quit character.
            | Self::ThreadEvent { .. }
            | Self::DisplayReset
            | Self::WebView(_)
            | Self::SurfaceCreateFailed { .. }
            | Self::FrameShaderFailed { .. }
            | Self::VideoFailed { .. }
            | Self::TerminalCreateFailed { .. }
            | Self::TerminalExited { .. }
            | Self::TerminalTitleChanged { .. } => 0,
        }
    }

    /// Whether this transport fact contains GNU Emacs's default quit input,
    /// `C-g`, and should wake an evaluator that is busy outside `read_char`.
    pub fn requests_default_quit(&self) -> bool {
        self.default_quit_count() != 0
    }
}

pub use neovm_value::keyboard_pure::MouseButton;

const fn mouse_button_of_number(number: u8) -> Option<MouseButton> {
    match number {
        1 => Some(MouseButton::Left),
        2 => Some(MouseButton::Middle),
        3 => Some(MouseButton::Right),
        4 => Some(MouseButton::Button4),
        5 => Some(MouseButton::Button5),
        _ => None,
    }
}

/// Element INDEX of a mouse position.
fn position_slot(position: Value, index: usize) -> Option<Value> {
    neovm_value::value::list_to_vec(&position)?
        .get(index)
        .copied()
}

/// GNU `Fcopy_alist`: Lisp code can change the event of the press, and the
/// start of the drag stays as it was.
fn copy_position(position: Value) -> Value {
    let Some(slots) = neovm_value::value::list_to_vec(&position) else {
        return position;
    };
    Value::list(
        slots
            .into_iter()
            .map(|slot| {
                if slot.is_cons() {
                    Value::cons(slot.cons_car(), slot.cons_cdr())
                } else {
                    slot
                }
            })
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// Prefix argument
// ---------------------------------------------------------------------------

const FRAME_SCALE_CHANGE_EPSILON: f64 = 1e-6;

#[derive(Debug, Clone, PartialEq, Eq)]
struct FrameResizeOutcome {
    frame_id: neovm_value::display_vocab::FrameId,
    bounds_changed: bool,
    rescaled_child_frames: Vec<neovm_value::display_vocab::FrameId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FrameResizePublication {
    frame_id: neovm_value::display_vocab::FrameId,
    window_bounds_changed: bool,
}

fn push_resize_outcome_publications(
    outcome: FrameResizeOutcome,
    publications: &mut Vec<FrameResizePublication>,
) {
    publications.push(FrameResizePublication {
        frame_id: outcome.frame_id,
        window_bounds_changed: outcome.bounds_changed,
    });
    for child_fid in outcome.rescaled_child_frames {
        publications.push(FrameResizePublication {
            frame_id: child_fid,
            window_bounds_changed: false,
        });
    }
}

fn collect_descendant_child_frames(
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    root_fid: neovm_value::display_vocab::FrameId,
) -> Vec<neovm_value::display_vocab::FrameId> {
    let all_frames = frames.frame_list();
    let max_depth = all_frames.len();
    let mut descendants = Vec::new();
    for candidate in all_frames {
        if candidate == root_fid {
            continue;
        }
        let mut current = candidate;
        for _ in 0..max_depth {
            let Some(parent) = frames.frame_parent_id(current) else {
                break;
            };
            if parent == root_fid {
                descendants.push(candidate);
                break;
            }
            current = parent;
        }
    }
    descendants
}

fn apply_resize_input_event_in_keyboard_runtime(
    frames: &mut crate::emacs_core::eval::data::window_state::FrameManager,
    buffers: &neovm_edit::buffer::BufferManager,
    width: u32,
    height: u32,
    scale_factor: f64,
    emacs_frame_id: u64,
) -> Option<FrameResizeOutcome> {
    let target_fid = if emacs_frame_id == 0 {
        frames.selected_frame().map(|frame| frame.id)
    } else {
        Some(neovm_value::display_vocab::FrameId(emacs_frame_id))
    };

    let fid = target_fid?;
    let new_scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };

    let (bounds_changed, scale_changed) = {
        let frame = frames.get_mut(fid)?;
        let old_scale = frame.device_scale_factor;
        let scale_changed = (old_scale - new_scale).abs() > FRAME_SCALE_CHANGE_EPSILON;
        frame.device_scale_factor = new_scale;
        let old_root_bounds = *frame.root_window().bounds();
        let pending = frame.pending_gui_resize;
        crate::emacs_core::eval::lifecycle::resize_frame_pixelwise_with_buffer_constraints(
            frame, buffers, width, height,
        );
        let (committed_cols, committed_lines, committed_text_width, committed_text_height) =
            frame.committed_text_geometry_snapshot();
        frame.pending_gui_resize = pending.and_then(|pending| {
            pending.after_native_size_applied(
                width,
                height,
                committed_cols,
                committed_lines,
                committed_text_width,
                committed_text_height,
            )
        });
        (
            old_root_bounds != *frame.root_window().bounds(),
            scale_changed,
        )
    };

    let mut rescaled_child_frames = Vec::new();
    if scale_changed {
        for child_fid in collect_descendant_child_frames(frames, fid) {
            if let Some(child) = frames.get_mut(child_fid)
                && (child.device_scale_factor - new_scale).abs() > FRAME_SCALE_CHANGE_EPSILON
            {
                child.device_scale_factor = new_scale;
                rescaled_child_frames.push(child_fid);
            }
        }
    }

    (bounds_changed || scale_changed).then_some(FrameResizeOutcome {
        frame_id: fid,
        bounds_changed,
        rescaled_child_frames,
    })
}

fn apply_gui_resize_request_completion(
    frames: &mut crate::emacs_core::eval::data::window_state::FrameManager,
    request_id: neovm_value::display_vocab::GuiResizeRequestId,
    emacs_frame_id: u64,
) {
    let fid = if emacs_frame_id == 0 {
        frames.selected_frame().map(|frame| frame.id)
    } else {
        Some(neovm_value::display_vocab::FrameId(emacs_frame_id))
    };
    if let Some(frame) = fid.and_then(|fid| frames.get_mut(fid)) {
        frame.pending_gui_resize = frame
            .pending_gui_resize
            .and_then(|pending| pending.after_request_completion(request_id));
    }
}

/// Update frame outer position from a native move event.
///
/// Returns `Some(fid)` only when a live frame's `(left_pos, top_pos)` actually
/// changed, matching GNU `src/xterm.c:21660-21684` so no-op notifications do
/// not emit `(move-frame (FRAME))` or fire `move-frame-functions`.
fn apply_window_moved_input_event_in_keyboard_runtime(
    frames: &mut crate::emacs_core::eval::data::window_state::FrameManager,
    x: i32,
    y: i32,
    emacs_frame_id: u64,
) -> Option<neovm_value::display_vocab::FrameId> {
    let fid = if emacs_frame_id == 0 {
        frames.selected_frame().map(|frame| frame.id)
    } else {
        Some(neovm_value::display_vocab::FrameId(emacs_frame_id))
    };
    let fid = fid?;
    let frame = frames.get_mut(fid)?;
    let left = i64::from(x);
    let top = i64::from(y);
    let changed = frame.left_pos != left || frame.top_pos != top;
    frame.record_position(Some(left), Some(top));
    changed.then_some(fid)
}

fn apply_window_frame_insets_input_event_in_keyboard_runtime(
    frames: &mut crate::emacs_core::eval::data::window_state::FrameManager,
    insets: neovm_value::display_vocab::NativeFrameInsets,
    emacs_frame_id: u64,
) {
    let fid = if emacs_frame_id == 0 {
        frames.selected_frame().map(|frame| frame.id)
    } else {
        Some(neovm_value::display_vocab::FrameId(emacs_frame_id))
    };
    let Some(frame) = fid.and_then(|fid| frames.get_mut(fid)) else {
        return;
    };
    let _ = frame.apply_host_native_frame_insets(insets);
}

fn apply_window_fullscreen_input_event_in_keyboard_runtime(
    frames: &mut crate::emacs_core::eval::data::window_state::FrameManager,
    fullscreen: neovm_value::display_vocab::FrameFullscreen,
    emacs_frame_id: u64,
) {
    use neovm_value::display_vocab::{FrameFullscreen, FrameParam};

    let fid = if emacs_frame_id == 0 {
        frames.selected_frame().map(|frame| frame.id)
    } else {
        Some(neovm_value::display_vocab::FrameId(emacs_frame_id))
    };
    let Some(frame) = fid.and_then(|fid| frames.get_mut(fid)) else {
        return;
    };
    let current = frame
        .known_parameter(FrameParam::Fullscreen)
        .and_then(|value| FrameFullscreen::from_symbol_value(&value));
    match fullscreen {
        FrameFullscreen::Windowed => {
            // Only clear modes that the native window backend tracks
            // (`maximized`, `fullboth`, `fullscreen`), matching GNU's
            // `x_net_wm_state` (`src/xterm.c:18005-18032`) without clobbering
            // partial `fullwidth`/`fullheight` parameters.
            if matches!(
                current,
                Some(
                    FrameFullscreen::Maximized
                        | FrameFullscreen::Fullboth
                        | FrameFullscreen::Fullscreen
                )
            ) {
                frame.set_parameter(Value::symbol("fullscreen"), Value::NIL);
            }
        }
        FrameFullscreen::Maximized => {
            frame.set_parameter(Value::symbol("fullscreen"), Value::symbol("maximized"));
        }
        FrameFullscreen::Fullboth | FrameFullscreen::Fullscreen => {
            if !matches!(
                current,
                Some(FrameFullscreen::Fullboth | FrameFullscreen::Fullscreen)
            ) {
                frame.set_parameter(Value::symbol("fullscreen"), Value::symbol("fullboth"));
            }
        }
        FrameFullscreen::Fullwidth => {
            frame.set_parameter(Value::symbol("fullscreen"), Value::symbol("fullwidth"));
        }
        FrameFullscreen::Fullheight => {
            frame.set_parameter(Value::symbol("fullscreen"), Value::symbol("fullheight"));
        }
    }
}

/// Stamp a TTY event's terminal target with the terminal's current frame
/// when moving it from the host channel into `pending_input_events`.
/// Matches GNU `tty_read_avail_input` (`src/keyboard.c:8310-8323`), which
/// records `tty->top_frame` (or a selected child frame on that terminal)
/// into `kbd_buffer` during `gobble_input` before `redisplay` can switch
/// frames for window-configuration hooks.
fn stamp_tty_input_target_in_frames(
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    event: InputEvent,
) -> InputEvent {
    match event {
        InputEvent::Observed { token, event } => InputEvent::Observed {
            token,
            event: Box::new(stamp_tty_input_target_in_frames(frames, *event)),
        },
        InputEvent::Tracked { receipt, event } => InputEvent::Tracked {
            receipt,
            event: Box::new(stamp_tty_input_target_in_frames(frames, *event)),
        },
        InputEvent::FrameSwitchDeferred(event) => InputEvent::FrameSwitchDeferred(Box::new(
            stamp_tty_input_target_in_frames(frames, *event),
        )),
        InputEvent::RawTtyBytes {
            bytes,
            target: TtyInputTarget::Terminal(terminal_id),
        } => InputEvent::RawTtyBytes {
            bytes,
            target: frames
                .tty_input_frame_for_terminal(terminal_id)
                .map_or(TtyInputTarget::Terminal(terminal_id), TtyInputTarget::Frame),
        },
        InputEvent::TtyByte {
            byte,
            target: TtyInputTarget::Terminal(terminal_id),
        } => InputEvent::TtyByte {
            byte,
            target: frames
                .tty_input_frame_for_terminal(terminal_id)
                .map_or(TtyInputTarget::Terminal(terminal_id), TtyInputTarget::Frame),
        },
        InputEvent::TtyCharacter {
            character,
            target: TtyInputTarget::Terminal(terminal_id),
        } => InputEvent::TtyCharacter {
            character,
            target: frames
                .tty_input_frame_for_terminal(terminal_id)
                .map_or(TtyInputTarget::Terminal(terminal_id), TtyInputTarget::Frame),
        },
        other => other,
    }
}

fn sync_pending_resize_events_in_keyboard_runtime(
    frames: &mut crate::emacs_core::eval::data::window_state::FrameManager,
    buffers: &neovm_edit::buffer::BufferManager,
    input_rx: Option<crossbeam_channel::Receiver<InputEvent>>,
    keyboard: &mut KeyboardRuntime,
    publications: &mut Vec<FrameResizePublication>,
) -> (bool, bool) {
    let mut applied_resize = false;
    let mut size_changed = false;
    let pending_input_events = &mut keyboard.pending_input_events;
    let is_resize_or_fullscreen = super::frontend_events::is_resize_or_fullscreen_event;

    let mut apply_event =
        |frames: &mut crate::emacs_core::eval::data::window_state::FrameManager,
         event: InputEvent| match event {
            InputEvent::ResizeRequestCompleted {
                request_id,
                emacs_frame_id,
            } => {
                apply_gui_resize_request_completion(frames, request_id, emacs_frame_id);
                applied_resize = true;
            }
            InputEvent::WindowFullscreenChanged {
                fullscreen,
                emacs_frame_id,
            } => {
                apply_window_fullscreen_input_event_in_keyboard_runtime(
                    frames,
                    fullscreen,
                    emacs_frame_id,
                );
            }
            InputEvent::WindowFrameInsetsChanged {
                insets,
                emacs_frame_id,
            } => {
                apply_window_frame_insets_input_event_in_keyboard_runtime(
                    frames,
                    insets,
                    emacs_frame_id,
                );
            }
            InputEvent::Resize {
                width,
                height,
                scale_factor,
                emacs_frame_id,
            } => {
                if let Some(outcome) = apply_resize_input_event_in_keyboard_runtime(
                    frames,
                    buffers,
                    width,
                    height,
                    scale_factor,
                    emacs_frame_id,
                ) {
                    size_changed = true;
                    push_resize_outcome_publications(outcome, publications);
                }
                applied_resize = true;
            }
            _ => unreachable!("non-resize event passed to apply_event"),
        };

    // GNU `XTread_socket` / `x_wait_for_event (f, ConfigureNotify)`
    // (`src/xterm.c:28432-28468`) delivers resize observations out-of-band to
    // frame geometry without letting queued Focus, image-decode, presentation,
    // or key events head-of-line block them. Extract every queued resize /
    // fullscreen event while keeping all other events in exact FIFO order, and
    // coalesce consecutive `InputEvent::Resize` observations for the same frame
    // without crossing any completion/fullscreen/insets barrier (#1317).
    let mut drained = pending_input_events.extract_resize_or_fullscreen();

    if let Some(rx) = input_rx {
        loop {
            match rx.try_recv() {
                Ok(event) if is_resize_or_fullscreen(&event) => drained.push(event),
                Ok(event) => {
                    pending_input_events.push_back(stamp_tty_input_target_in_frames(frames, event));
                }
                Err(crossbeam_channel::TryRecvError::Empty)
                | Err(crossbeam_channel::TryRecvError::Disconnected) => break,
            }
        }
    }

    let selected_frame_id = frames.selected_frame().map(|frame| frame.id.0);
    for event in coalesce_resize_events(drained, selected_frame_id) {
        apply_event(frames, event);
    }

    (applied_resize, size_changed)
}

/// Coalesce consecutive `InputEvent::Resize` events for the same logical frame
/// (normalizing `emacs_frame_id == 0` to `selected_frame_id`) while preserving
/// every non-resize barrier (`ResizeRequestCompleted`,
/// `WindowFullscreenChanged`, `WindowFrameInsetsChanged`, or any unknown future
/// variant) in exact order.
fn coalesce_resize_events(
    events: Vec<InputEvent>,
    selected_frame_id: Option<u64>,
) -> Vec<InputEvent> {
    let resolve_fid = |fid: u64| {
        if fid == 0 {
            selected_frame_id.unwrap_or(0)
        } else {
            fid
        }
    };
    let mut out: Vec<InputEvent> = Vec::with_capacity(events.len());
    for event in events {
        if let InputEvent::Resize { emacs_frame_id, .. } = &event {
            let target_fid = resolve_fid(*emacs_frame_id);
            // Walk backwards until we see either an earlier Resize for the
            // same logical frame (which this newer size supersedes) or any
            // barrier event for the same frame (or an unknown variant).
            let mut superseded = None;
            for (idx, prev) in out.iter().enumerate().rev() {
                match prev {
                    InputEvent::Resize {
                        emacs_frame_id: prev_fid,
                        ..
                    } => {
                        if resolve_fid(*prev_fid) == target_fid {
                            superseded = Some(idx);
                            break;
                        }
                    }
                    InputEvent::ResizeRequestCompleted {
                        emacs_frame_id: prev_fid,
                        ..
                    }
                    | InputEvent::WindowFullscreenChanged {
                        emacs_frame_id: prev_fid,
                        ..
                    }
                    | InputEvent::WindowFrameInsetsChanged {
                        emacs_frame_id: prev_fid,
                        ..
                    } => {
                        if resolve_fid(*prev_fid) == target_fid {
                            break;
                        }
                    }
                    // Conservative barrier for any future event variant added
                    // to `is_resize_or_fullscreen_event`.
                    _ => break,
                }
            }
            if let Some(idx) = superseded {
                out.remove(idx);
            }
        }
        out.push(event);
    }
    out
}

fn apply_opening_gui_frame_size_in_keyboard_runtime(
    frames: &mut crate::emacs_core::eval::data::window_state::FrameManager,
    buffers: &neovm_edit::buffer::BufferManager,
    size: crate::emacs_core::eval::GuiFrameHostSize,
) -> Option<neovm_value::display_vocab::FrameId> {
    let trace_host_sync = diagnostic_knobs::trace_host_sync_enabled();
    if size.width == 0 || size.height == 0 {
        if trace_host_sync {
            tracing::debug!(
                "sync_opening_gui_frame_size_from_host: ignoring zero host size {}x{}",
                size.width,
                size.height
            );
        }
        return None;
    }
    let Some(fid) = frames.selected_frame().map(|frame| frame.id) else {
        if trace_host_sync {
            tracing::debug!("sync_opening_gui_frame_size_from_host: no selected frame");
        }
        return None;
    };
    let Some(frame) = frames.get_mut(fid) else {
        if trace_host_sync {
            tracing::debug!(
                "sync_opening_gui_frame_size_from_host: selected frame {:?} missing",
                fid
            );
        }
        return None;
    };
    if frame.effective_window_system().is_none() {
        if trace_host_sync {
            tracing::debug!(
                "sync_opening_gui_frame_size_from_host: selected frame {:?} is not gui (size={}x{})",
                fid,
                frame.width,
                frame.height
            );
        }
        return None;
    }
    if frame.width == size.width && frame.height == size.height {
        if trace_host_sync {
            tracing::debug!(
                "sync_opening_gui_frame_size_from_host: selected frame {:?} already matches host size {}x{}",
                fid,
                size.width,
                size.height
            );
        }
        return None;
    }
    tracing::debug!(
        "sync_opening_gui_frame_size_from_host: resizing selected frame {:?} from {}x{} to {}x{}",
        fid,
        frame.width,
        frame.height,
        size.width,
        size.height
    );
    crate::emacs_core::eval::lifecycle::resize_frame_pixelwise_with_buffer_constraints(
        frame,
        buffers,
        size.width,
        size.height,
    );
    Some(fid)
}

#[derive(Clone, Copy, Debug)]
struct MousePosnMetrics {
    point: Option<i64>,
    col: Option<i64>,
    row: Option<i64>,
    width: Option<i64>,
    height: Option<i64>,
    anchor_x: Option<i64>,
    anchor_y: Option<i64>,
}

impl MousePosnMetrics {
    /// A chrome line has no buffer position (`textpos = -1`,
    /// src/keyboard.c:5900).
    fn of_chrome_line_hit(
        hit: &crate::emacs_core::eval::data::window_state::ChromeLineHit<'_>,
    ) -> Self {
        Self {
            point: None,
            col: Some(hit.col),
            row: Some(hit.row),
            width: Some(hit.width),
            height: Some(hit.height),
            anchor_x: Some(hit.dx),
            anchor_y: Some(hit.dy),
        }
    }

    fn of_window_posn(posn: &crate::emacs_core::eval::data::shown_rows::WindowPosn<'_>) -> Self {
        Self {
            point: Some(posn.point.as_i64()),
            col: Some(posn.col),
            row: Some(posn.row),
            width: Some(posn.width),
            height: Some(posn.height),
            anchor_x: Some(posn.dx),
            anchor_y: Some(posn.dy),
        }
    }
}

/// Coordinate comparison precision for matching a cached
/// `PresentedMouseObservation` against an incoming pointer event.
#[derive(Clone, Copy, Debug)]
enum PresentedCoordMatch {
    /// Bit-exact `f32` match (pointer press, drag edge, glyph bounds).
    ExactF32(f32, f32),
    /// Rounded integer pixel match (`help-echo` lookup).
    RoundedI64(i64, i64),
}

/// Result of validating `kboard.presented_mouse_observation` against a frame's
/// active presentation AND live window tree (`Window::is_leaf`).
enum PresentedHitLookup {
    /// No active-presentation observation matches `(frame, coords)`, or `hit` is `None`.
    Absent,
    /// Active presentation hit a frame-level region (`region.window().is_none()`).
    FrameRegion {
        presentation: u64,
        hit: neomacs_display_protocol::PresentedHit,
    },
    /// Active presentation hit a window that is still a live leaf on `frame`.
    LiveWindow {
        presentation: u64,
        hit: neomacs_display_protocol::PresentedHit,
        window_id: neovm_edit::emacs_core::display_metrics::WindowId,
    },
    /// Active presentation hit a window that has been deleted (or is no longer
    /// a live leaf) on `frame`.
    DeletedWindow,
}

/// Outcome of resolving a mouse position from the active presentation.
enum PresentedMousePosition {
    /// Resolved against a live window or frame-level region in the active presentation.
    Resolved(Value),
    /// The active presentation hit a window deleted from `frame`'s live tree;
    /// fall through to live `frame.coordinate_hit` (matching GNU `window_from_coordinates`).
    StaleDeletedWindow,
    /// No matching active presentation observation for `(frame_id, x, y)`.
    NoObservation,
}

#[derive(Clone, Copy, Debug)]
struct MousePosnDescriptor {
    time: EventTime,
    window_or_frame: Value,
    area: Option<&'static str>,
    x: i64,
    y: i64,
    /// `(STRING . CHARPOS)` for a position on a displayed string.
    string: Option<Value>,
    image: PosnImage,
    metrics: MousePosnMetrics,
}

/// When `read_char` finds an event in `unread-command-events`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnreadEventArrival {
    /// Before it waits for input, or while it waits to echo or to save: the
    /// event is read again (GNU `read_char`, src/keyboard.c:2599 and 2992).
    BeforeInputWait,
    /// While it waits for input, from a timer or a process filter: GNU
    /// `kbd_buffer_get_event` returns the event like a typed one
    /// (src/keyboard.c:4076, 4166).
    DuringInputWait,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QueuedEventPopPolicy {
    /// Pop any queued event, including asynchronous background special events
    /// (`file-notify`, `dbus-event`).
    IncludeBackgroundSpecial,
    /// Pop only foreground queues, deferring background special events so
    /// pending user input (`C-g`, keyboard, mouse, resize) or a periodic
    /// redisplay/process-service pass can run first (issue #1405).
    ForegroundOnly,
}

enum QueuedReadCharEvent {
    None,
    HandledInternally(crate::emacs_core::eval::data::command_loop::QueuedUnreadEventPriority),
    Event(ReadCharEvent),
}

impl crate::emacs_core::eval::Context {
    /// [`Self::try_service_leading_internal_frontend_events`] for callers that
    /// cannot propagate a Flow (the auto-save pending-input probe, fixtures).
    /// A host-affine event whose routed host half did not run stays at the
    /// head of the queue for the next Result-path reader (S3b.1 class 8).
    #[doc(hidden)]
    pub fn service_leading_internal_frontend_events(
        &mut self,
    ) -> super::frontend_events::InternalEventEffects {
        match self.try_service_leading_internal_frontend_events() {
            Ok(effects) => effects,
            Err(_flow) => {
                tracing::warn!(
                    "a display event's host half did not run; it stays queued for the next reader"
                );
                super::frontend_events::InternalEventEffects {
                    redisplay_needed: true,
                }
            }
        }
    }

    /// Service the internal frontend events at the head of the World queue.
    /// A host-affine one (ImageStateChanged) runs its host half where the
    /// display host is (S3b.1 class 8, `display_event_host`); if that hop
    /// does not complete, the event goes back to the head and the Flow
    /// returns, so it is never consumed without its host half.
    #[doc(hidden)]
    pub fn try_service_leading_internal_frontend_events(
        &mut self,
    ) -> Result<super::frontend_events::InternalEventEffects, neovm_value::error::Flow> {
        let mut effects = super::frontend_events::InternalEventEffects::default();
        while let Some(event) = self
            .command_loop
            .keyboard
            .pending_input_events
            .take_leading_internal()
        {
            let event_effects = match event {
                super::frontend_events::InternalFrontendEvent::PresentedRegion {
                    presentation,
                    hit,
                    x,
                    y,
                    target_frame_id,
                } => {
                    // This observation precedes its pointer action in the
                    // same queue. It is not Lisp input, but must be consumed
                    // during input waits so later resize events can progress.
                    if let Some(frame_id) = self.event_frame_id(target_frame_id)
                        && let Some(frame) = self.frames.get(frame_id)
                        && frame.active_presentation().map(|id| id.get()) == Some(presentation)
                    {
                        self.command_loop
                            .keyboard
                            .kboard
                            .presented_mouse_observation = Some(PresentedMouseObservation {
                            presentation,
                            hit,
                            x,
                            y,
                            frame_id: frame_id.0,
                        });
                    }
                    super::frontend_events::InternalEventEffects::default()
                }
                super::frontend_events::InternalFrontendEvent::PresentationRetired {
                    presentation,
                } => {
                    self.retire_interaction_presentation(presentation);
                    if let Some(presentation) =
                        crate::emacs_core::eval::data::window_state::PresentationId::try_new(
                            presentation,
                        )
                    {
                        for frame in self.frame_manager_mut().frames_mut() {
                            frame.retire_display_presentation(presentation);
                        }
                    }
                    super::frontend_events::InternalEventEffects::default()
                }
                super::frontend_events::InternalFrontendEvent::PresentationActivated {
                    presentation,
                    emacs_frame_id,
                } => {
                    if let Some(presentation) =
                        crate::emacs_core::eval::data::window_state::PresentationId::try_new(
                            presentation,
                        )
                        && let Some(frame) = self
                            .frame_manager_mut()
                            .get_mut(neovm_value::display_vocab::FrameId(emacs_frame_id))
                        && let Err(error) = frame.activate_display_presentation(presentation)
                    {
                        tracing::debug!(
                            ?error,
                            emacs_frame_id,
                            "ignored activation for a presentation no longer prepared"
                        );
                    }
                    super::frontend_events::InternalEventEffects::default()
                }
                super::frontend_events::InternalFrontendEvent::PresentationDiscarded {
                    presentation,
                    emacs_frame_id,
                } => {
                    self.retire_interaction_presentation(presentation);
                    if let Some(presentation) =
                        crate::emacs_core::eval::data::window_state::PresentationId::try_new(
                            presentation,
                        )
                        && let Some(frame) = self
                            .frame_manager_mut()
                            .get_mut(neovm_value::display_vocab::FrameId(emacs_frame_id))
                    {
                        frame.discard_display_presentation(presentation);
                    }
                    super::frontend_events::InternalEventEffects::default()
                }
                super::frontend_events::InternalFrontendEvent::LayoutInvalidated => {
                    self.invalidate_media();
                    super::frontend_events::InternalEventEffects {
                        redisplay_needed: true,
                    }
                }
                super::frontend_events::InternalFrontendEvent::ImageStateChanged { event } => {
                    // Async media completed or lost renderer residency, so
                    // retained image glyphs must not be reused. Reconcile the
                    // exact identity before bumping media_generation.
                    if let Err(flow) = self.run_display_event_host(
                        super::display_event_host::image_state_request(event),
                        InputEvent::ImageStateChanged { event },
                    ) {
                        if effects.redisplay_needed {
                            self.invalidate_redisplay();
                        }
                        return Err(flow);
                    }
                    self.invalidate_media();
                    super::frontend_events::InternalEventEffects {
                        redisplay_needed: true,
                    }
                }
            };
            effects = effects.merge(event_effects);
        }
        Ok(effects)
    }

    pub fn begin_interaction_presentation(&mut self) -> u64 {
        self.command_loop.presented_interactions.begin()
    }

    pub fn last_interaction_presentation(&self) -> u64 {
        self.command_loop.presented_interactions.last_issued()
    }

    pub fn register_presented_mouse_target(
        &mut self,
        presentation: u64,
        target: PresentedMouseTarget,
    ) -> u32 {
        self.command_loop
            .presented_interactions
            .register_mouse_target(presentation, target)
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn resolve_presented_mouse_target(
        &self,
        presentation: u64,
        interaction: u32,
    ) -> Option<PresentedMouseTarget> {
        self.command_loop
            .presented_interactions
            .resolve(presentation, interaction)
    }

    pub fn retire_interaction_presentation(&mut self, presentation: u64) {
        self.command_loop
            .presented_interactions
            .retire(presentation);
    }

    #[doc(hidden)]
    pub fn restore_delayed_selection_event(&mut self, delayed_selection_event: &mut Option<Value>) {
        if let Some(event) = delayed_selection_event.take() {
            self.command_loop.keyboard.set_unread_selection_event(event);
        }
    }

    /// Make the buffer clicked on current while a sequence that begins with a
    /// click is read. `saved` is the buffer to go back to.
    fn enter_clicked_buffer(
        &mut self,
        events: &[Value],
        saved: &mut Option<neovm_edit::buffer::BufferId>,
    ) -> Result<ClickedBuffer, neovm_value::error::Flow> {
        if saved.is_some() {
            return Ok(ClickedBuffer::Unchanged);
        }
        let current = self.edit.buffers.current_buffer_id();
        match Self::key_sequence_target_buffer_id(events, &self.frames, self.symbol_mode()) {
            Some(target) if current != Some(target) => {
                *saved = current;
                self.switch_current_buffer(target)?;
                Ok(ClickedBuffer::Entered)
            }
            Some(_) | None => Ok(ClickedBuffer::Unchanged),
        }
    }

    #[doc(hidden)]
    pub fn restore_key_sequence_current_buffer(
        &mut self,
        saved_current_buffer: &mut Option<neovm_edit::buffer::BufferId>,
    ) {
        if let Some(buffer_id) = saved_current_buffer.take() {
            self.restore_current_buffer_if_live(buffer_id);
        }
    }

    #[doc(hidden)]
    pub fn has_switch_frame_event_kind(event: &Value, mode: SymbolMode) -> bool {
        match event.kind() {
            ValueKind::Cons => {
                let pair_car = event.cons_car();
                let _pair_cdr = event.cons_cdr();
                matches!(
                    pair_car.as_symbol_name(mode),
                    Some("switch-frame") | Some("select-window")
                )
            }
            _ => false,
        }
    }

    #[doc(hidden)]
    pub fn lispy_frame_event_target(&self, emacs_frame_id: u64) -> Option<Value> {
        if emacs_frame_id == 0 {
            self.frames
                .selected_frame()
                .map(|frame| Value::make_frame(frame.id.0))
        } else {
            let fid = neovm_value::display_vocab::FrameId(emacs_frame_id);
            self.frames.get(fid)?;
            Some(Value::make_frame(emacs_frame_id))
        }
    }

    #[doc(hidden)]
    /// Record a native focus change as GNU's `highlight_frame`: a FocusIn
    /// makes its frame the display's one focused frame; a FocusOut clears it.
    /// Each frame whose focus changed is redisplayed so its cursor switches
    /// between the selected and the non-selected kind, as GNU's
    /// `x_frame_rehighlight` redraws both frames' cursors (xterm.c).
    pub(crate) fn note_native_frame_focus(&mut self, focused: bool, emacs_frame_id: u64) {
        use crate::emacs_core::eval::data::window_state::FrameDisplayFocus;
        let target = if emacs_frame_id == 0 {
            self.frames.selected_frame().map(|frame| frame.id)
        } else {
            Some(neovm_value::display_vocab::FrameId(emacs_frame_id))
        };
        let Some(target) = target.filter(|fid| self.frames.get(*fid).is_some()) else {
            return;
        };
        let mut changed = Vec::new();
        for fid in self.frames.frame_list() {
            let Some(frame) = self.frames.get_mut(fid) else {
                continue;
            };
            let next = if fid == target {
                if focused {
                    FrameDisplayFocus::Focused
                } else {
                    FrameDisplayFocus::Unfocused
                }
            } else if focused {
                // One highlight frame per display.
                FrameDisplayFocus::Unfocused
            } else {
                frame.display_focus
            };
            if frame.display_focus != next {
                frame.display_focus = next;
                changed.push((fid, frame.window_list()));
            }
        }
        for (fid, windows) in changed {
            self.gnu_mark_frame_redisplay(fid);
            for window in windows {
                self.force_body_redisplay(
                    crate::emacs_core::eval::data::window_state::ForcedBodyRedisplay::Window(
                        window,
                    ),
                );
                self.gnu_mark_window_redisplay(window);
            }
            self.invalidate_redisplay();
        }
    }

    /// Apply an OS-observed iconification/deiconification transition to a live
    /// GUI frame, mirroring GNU Emacs 31.1 `src/w32term.c:5822-5905`,
    /// `src/xterm.c:18786-18810`, `src/nsterm.m:8758-8804`, and
    /// `src/pgtkterm.c:5598-5677`.
    ///
    /// Returns the transitioned [`FrameId`] when visibility actually changed,
    /// so the caller dispatches `(iconify-frame (FRAME))` or
    /// `(make-frame-visible (FRAME))`. Explicitly invisible frames
    /// (`FrameVisibility::Invisible`) are never exposed by a deiconify event.
    pub(crate) fn apply_window_iconify_input_event(
        &mut self,
        transition: neovm_value::display_vocab::WindowIconifyTransition,
        emacs_frame_id: u64,
    ) -> Option<neovm_value::display_vocab::FrameId> {
        use neovm_value::display_vocab::{FrameId, FrameVisibility, WindowIconifyTransition};

        let target = if emacs_frame_id == 0 {
            self.frames.selected_frame().map(|frame| frame.id)
        } else {
            Some(FrameId(emacs_frame_id))
        };
        let fid = target.filter(|fid| self.frames.get(*fid).is_some())?;
        let windows = {
            let frame = self.frames.get_mut(fid)?;
            // GNU `src/xterm.c:20072-20081` (`if (visible || FRAME_ICONIFIED_P (f))`)
            // and `src/w32term.c:5822-5828`: programmatic `iconify-frame` (C-z)
            // sets `Iconified` synchronously before the OS confirms the minimize,
            // and the OS confirmation must still dispatch `(iconify-frame (FRAME))`
            // so `special-event-map` handlers such as `dframe-handle-iconify-frame`
            // run. Conversely, `DEICONIFY_EVENT` only fires when leaving `Iconified`
            // (`src/w32term.c:5842,5893`, `src/xterm.c:20187`), and explicitly
            // withdrawn `Invisible` frames never emit either event.
            let should_dispatch = match (frame.visibility, transition) {
                (
                    FrameVisibility::Visible | FrameVisibility::Iconified,
                    WindowIconifyTransition::Iconified,
                )
                | (FrameVisibility::Iconified, WindowIconifyTransition::Deiconified) => true,
                (FrameVisibility::Invisible, _)
                | (FrameVisibility::Visible, WindowIconifyTransition::Deiconified) => false,
            };
            if !should_dispatch {
                return None;
            }
            frame.visibility = transition.target_visibility();
            frame.window_list()
        };
        if transition == WindowIconifyTransition::Deiconified {
            // Mirror GNU `SET_FRAME_GARBAGED(f)` on deiconify so the restored
            // window is immediately redisplayed and presented.
            self.gnu_mark_frame_redisplay(fid);
            for window in windows {
                self.force_body_redisplay(
                    crate::emacs_core::eval::data::window_state::ForcedBodyRedisplay::Window(
                        window,
                    ),
                );
                self.gnu_mark_window_redisplay(window);
            }
        }
        self.invalidate_redisplay();
        Some(fid)
    }

    pub fn make_lispy_focus_event(&self, focused: bool, emacs_frame_id: u64) -> Option<Value> {
        let frame = self.lispy_frame_event_target(emacs_frame_id)?;
        Some(Value::list(vec![
            Value::symbol(if focused { "focus-in" } else { "focus-out" }),
            frame,
        ]))
    }

    #[doc(hidden)]
    pub fn make_lispy_delete_frame_event(&self, emacs_frame_id: u64) -> Option<Value> {
        let frame = self.lispy_frame_event_target(emacs_frame_id)?;
        Some(Value::list(vec![
            Value::symbol("delete-frame"),
            Value::list(vec![frame]),
        ]))
    }

    #[doc(hidden)]
    pub fn make_lispy_select_window_event(
        &self,
        window_id: neovm_edit::emacs_core::display_metrics::WindowId,
    ) -> Option<Value> {
        for frame_id in self.frames.frame_list() {
            let Some(frame) = self.frames.get(frame_id) else {
                continue;
            };
            if frame.find_window(window_id).is_some() {
                return Some(Value::list(vec![
                    Value::symbol("select-window"),
                    Value::list(vec![Value::make_window(window_id.0)]),
                ]));
            }
        }
        None
    }

    #[doc(hidden)]
    pub fn special_event_binding(&self, event: &Value) -> Option<Value> {
        let special_event_map = self.builtin_var_value(SPECIAL_EVENT_MAP.id())?;
        // GNU `read_char` calls `access_keymap` on the event head, so a
        // full lispy event like `(focus-in FRAME)` must match a keymap entry
        // stored under just `focus-in`.
        let lookup_event = match event.kind() {
            ValueKind::Cons => event.cons_car(),
            _ => *event,
        };
        let binding = crate::emacs_core::eval::keymap_lookup::lookup_key_in_keymaps_in_obarray(
            self.variables(),
            self.edit.buffers.current_buffer(),
            &[special_event_map],
            &[lookup_event],
            true,
            self.symbol_mode(),
        );
        if binding.is_nil() || binding.is_fixnum() {
            None
        } else {
            Some(binding)
        }
    }

    #[doc(hidden)]
    pub fn execute_special_event_if_bound(
        &mut self,
        event: Value,
    ) -> Result<bool, neovm_value::error::Flow> {
        let Some(binding) = self.special_event_binding(&event) else {
            return Ok(false);
        };
        if !self.function_value_is_callable(&binding) {
            return Ok(false);
        }

        self.assign_by_id(LAST_INPUT_EVENT.id(), event);
        let keys = Value::vector(vec![event]);
        self.apply(
            Value::symbol(&COMMAND_EXECUTE),
            vec![binding, Value::NIL, keys, Value::T],
        )?;
        Ok(true)
    }

    #[doc(hidden)]
    fn lookup_key_sequence_suffix_translation(
        &mut self,
        map: Value,
        events: &[Value],
        prompt: Value,
    ) -> Result<Option<KeySequenceSuffixTranslation>, neovm_value::error::Flow> {
        use crate::emacs_core::eval::keymap_lookup::is_list_keymap;

        if map.is_nil() || !is_list_keymap(&map, self.symbol_mode()) {
            return Ok(None);
        }

        for start in 0..events.len() {
            // GNU `keyremap_step` walks the translation map one event at a
            // time with `access_keymap (..., autoload)` — menu-item `:filter`s
            // run mid-walk (`evil-esc-mode` lives at this exact spot), and a
            // filter result that is a prefix keymap composes with the parent
            // chain so the walk can descend into it.  The old whole-suffix
            // structural lookup stopped at a filter-resolved prefix and
            // reported the deep translation as unreachable.
            let mut current_map = map;
            let suffix = &events[start..];
            for (index, event) in suffix.iter().enumerate() {
                let binding =
                    crate::emacs_core::eval::keymap_lookup::list_keymap_lookup_one_runtime(
                        self,
                        &current_map,
                        event,
                        true,
                    )?;
                let prefix_map = crate::emacs_core::eval::keymap_lookup::maybe_keymap_in_runtime(
                    self, &binding, true,
                )?;
                if !prefix_map.is_nil() {
                    current_map = prefix_map;
                    continue;
                }
                // GNU errors when a *called* translation returns something
                // invalid; a nil resolution (an explicit nil binding or an
                // unbound suffix) is simply not a translation for this start.
                // A translation that ends before the last event is not a
                // suffix translation: taking it would drop the later events.
                if binding.is_nil() || index + 1 != suffix.len() {
                    break;
                }
                let Some(replacement) = self.call_key_sequence_translation(binding, prompt)? else {
                    break;
                };
                return Ok(Some(KeySequenceSuffixTranslation { start, replacement }));
            }
        }

        Ok(None)
    }

    /// Take an already filter-resolved translation binding: when it is
    /// callable, call it with `prompt` (GNU `access_keymap_keyremap`'s
    /// DO_FUNCALL branch) and validate the result; otherwise the binding is
    /// not a translation.  The menu-item filter was already applied by the
    /// runtime walk, so it must not run twice.
    #[doc(hidden)]
    pub fn call_key_sequence_translation(
        &mut self,
        binding: Value,
        prompt: Value,
    ) -> Result<Option<Vec<Value>>, neovm_value::error::Flow> {
        let resolved = if self.function_value_is_callable(&binding) {
            self.apply(binding, vec![prompt])?
        } else {
            binding
        };
        Ok(key_sequence_translation_events(
            resolved,
            self.symbol_mode(),
        ))
    }

    #[doc(hidden)]
    pub fn translation_map_has_pending_suffix_prefix(&self, map: Value, events: &[Value]) -> bool {
        use crate::emacs_core::eval::keymap_lookup::{
            lookup_key_in_obarray, resolve_keymap, resolve_keymap_or_autoload,
        };

        let symbol_mode = self.symbol_mode();
        let Some(resolved_map) = resolve_keymap(map, Some(self.obarray()), symbol_mode) else {
            return false;
        };

        (0..events.len()).any(|start| {
            let binding = lookup_key_in_obarray(
                self.obarray(),
                &resolved_map,
                &events[start..],
                false,
                symbol_mode,
            );
            resolve_keymap_or_autoload(binding, Some(self.obarray()), symbol_mode).is_some()
        })
    }

    #[doc(hidden)]
    fn apply_translation_map_to_events(
        &mut self,
        map: Value,
        mut translated: Vec<ProvenancedKey>,
        prompt: Value,
    ) -> Result<CurrentKeySequenceTranslation, neovm_value::error::Flow> {
        let mut has_pending_translation_prefix = false;
        let mut application = KeySequenceTranslationApplication::NotApplied;

        let events: Vec<Value> = translated.iter().map(|key| key.event).collect();
        if let Some(suffix_translation) =
            self.lookup_key_sequence_suffix_translation(map, &events, prompt)?
        {
            let replaced = &translated[suffix_translation.start..];
            let replacement_origin =
                if !replaced.is_empty() && replaced.iter().all(|key| key.origin.is_menu_origin()) {
                    KeyEventOrigin::MenuSelection
                } else {
                    KeyEventOrigin::Translation
                };
            translated.truncate(suffix_translation.start);
            translated.extend(
                suffix_translation
                    .replacement
                    .into_iter()
                    .map(|event| ProvenancedKey::new(event, replacement_origin)),
            );
            application = KeySequenceTranslationApplication::Applied;
        }
        let post_events: Vec<Value> = translated.iter().map(|key| key.event).collect();
        has_pending_translation_prefix |=
            self.translation_map_has_pending_suffix_prefix(map, &post_events);

        Ok(CurrentKeySequenceTranslation {
            translated_keys: translated,
            has_pending_translation_prefix,
            application,
        })
    }

    #[doc(hidden)]
    pub fn translate_upper_case_key_bindings_enabled(&self) -> bool {
        self.eval_symbol_by_id(TRANSLATE_UPPER_CASE_KEY_BINDINGS.id())
            .is_ok_and(|value| !value.is_nil())
    }

    /// Whether GNU's keyboard reader considers the input interactive enough
    /// to display a prompt or pending key sequence.
    ///
    /// GNU `INTERACTIVE` is false in batch mode and while replaying a keyboard
    /// macro (`commands.h`).  Its delayed prefix-echo path separately rejects
    /// `noninteractive` (`keyboard.c:2854-2863`).  Neomacs currently renders a
    /// positive `echo-keystrokes` value immediately, so applying the stronger
    /// `INTERACTIVE` gate here also prevents a fast keyboard macro from
    /// spuriously materializing echo-area buffers.
    #[doc(hidden)]
    pub fn keyboard_input_is_interactive(&self) -> bool {
        !self.noninteractive()
            && self
                .eval_symbol_by_id(EXECUTING_KBD_MACRO.id())
                .is_ok_and(|value| value.is_nil())
    }

    /// GNU `read_char_x_menu_prompt` (src/keyboard.c:10094-10152): the
    /// branch of `read_char` that reads the next event from a mouse popup
    /// menu instead of the keyboard, when the pending lookup map is a
    /// keymap and the previous event was a positional mouse event.
    ///
    /// The guards fold the call-site conditions (keyboard.c:2909-2919) and
    /// the body's event checks (:10107-10110), which test the same
    /// predicates.  The popup runs through the `x-popup-menu` subr, whose
    /// modal session performs its own nested `read_key_sequence`; the
    /// caller saves and restores the in-progress sequence around this
    /// call.  `begin_key_sequence_read` clears `last-nonmenu-event` for
    /// that nested read, so a prefix reached inside menu navigation cannot
    /// re-enter this prompt.
    fn read_char_x_menu_prompt(
        &mut self,
        map: Value,
    ) -> Result<MouseMenuPrompt, neovm_value::error::Flow> {
        if !self.keyboard_input_is_interactive() {
            return Ok(MouseMenuPrompt::NotApplicable);
        }
        let prev_event = self
            .eval_symbol_by_id(LAST_NONMENU_EVENT.id())
            .unwrap_or(Value::NIL);
        // EVENT_HAS_PARAMETERS (keyboard.c:2417 region): a cons whose cdr is
        // a cons -- keyboard events and bare symbols do not qualify.
        if !(prev_event.is_cons() && prev_event.cons_cdr().is_cons()) {
            return Ok(MouseMenuPrompt::NotApplicable);
        }
        let mode = self.symbol_mode();
        if let Some(head) = prev_event.cons_car().as_symbol_name(mode)
            && matches!(head, "menu-bar" | "tab-bar" | "tool-bar")
        {
            return Ok(MouseMenuPrompt::NotApplicable);
        }
        // "Don't bring up a menu if we already have another event"
        // (keyboard.c:2918-2919).
        if self
            .eval_symbol_by_id(WellKnown::UnreadCommandEvents.id())
            .is_ok_and(|pending| pending.is_cons())
        {
            return Ok(MouseMenuPrompt::NotApplicable);
        }
        // `menu-prompting` gates only the prompt itself (keyboard.c:10102,
        // DEFVAR_BOOL keyboard.c:13978), not the call that returns its result.
        if self
            .visible_variable_value_or_nil("menu-prompting")
            .is_nil()
        {
            return Ok(MouseMenuPrompt::MenusOff);
        }
        // keyboard.c:10115: `x_popup_menu_1 (prev_event, get_keymap (map, 0,
        // 1))`, not the Lisp function, which would start the raw keys over
        // (src/menu.c:1479).  `map` is already a resolved keymap here.  The
        // menu returns the selection as the event
        // path -- `(choose)' for a top-level item, `(parent child)' from a
        // submenu -- which is GNU's `value' list shape.
        let value = super::hooks_proof::display::popup_menu(self, prev_event, map)?;
        if value.is_nil() {
            return Ok(MouseMenuPrompt::Rejected);
        }
        if !value.is_cons() {
            self.record_menu_key(value);
            return Ok(MouseMenuPrompt::Selected(value));
        }
        // GNU keyboard.c:10117-10141: return the first event of the path,
        // record every remaining event, and unread them.  A symbol or
        // fixnum tail event is wrapped as `(EVENT . disabled)` so the later
        // read can tell it came from the menu; read_char unwraps it and
        // keeps `last-nonmenu-event` on the mouse event that opened the
        // menu (keyboard.c:2623-2632).  The wrapper is what lets a nested
        // submenu selection complete as `[mouse parent child]` instead of
        // treating `[mouse parent]` as a prefix and re-opening the menu.
        let selection = value.cons_car();
        let root_scope = self.save_specpdl_roots();
        self.push_specpdl_root(value);
        self.record_menu_key(selection);
        let mut tail = value.cons_cdr();
        let mut unread_events = Vec::new();
        while tail.is_cons() {
            let event = tail.cons_car();
            self.push_specpdl_root(event);
            // Each event is recorded now; reading it again does not.
            self.record_menu_key(event);
            unread_events.push(if event.is_symbol(mode) || event.is_fixnum() {
                Value::cons(event, Value::symbol("disabled"))
            } else {
                event
            });
            tail = tail.cons_cdr();
        }
        if !unread_events.is_empty() {
            let existing = self
                .eval_symbol_by_id(WellKnown::UnreadCommandEvents.id())
                .unwrap_or(Value::NIL);
            self.push_specpdl_root(existing);
            let mut unread = existing;
            for event in unread_events.into_iter().rev() {
                unread = Value::cons(event, unread);
                self.push_specpdl_root(unread);
            }
            self.assign_by_id(WellKnown::UnreadCommandEvents.id(), unread);
        }
        self.restore_specpdl_roots(root_scope);
        Ok(MouseMenuPrompt::Selected(selection))
    }

    /// GNU `record_menu_key` (src/keyboard.c:3426-3447): a key that the user
    /// chose in a menu is a command key, and it ends the echo.
    fn record_menu_key(&mut self, event: Value) {
        self.record_input_event_history(event);
        self.command_loop.keyboard.kboard.key_echo_continuation = KeyEchoContinuation::Ends;
        self.publish_command_key(event);
        self.accept_input_event(event);
    }

    /// GNU read_char's undo of the marker `read_char_x_menu_prompt` puts on
    /// the tail of a selected menu event path (keyboard.c:2623-2632):
    /// `(EVENT . disabled)` with a symbol or fixnum EVENT is a re-read menu
    /// event.  The caller must treat the iteration as `used_mouse_menu`, so
    /// the event does not overwrite `last-nonmenu-event`.
    pub(crate) fn unwrap_disabled_menu_event(
        &self,
        value: Value,
        mode: SymbolMode,
    ) -> Option<Value> {
        if !value.is_cons() {
            return None;
        }
        let event = value.cons_car();
        if !(event.is_symbol(mode) || event.is_fixnum()) {
            return None;
        }
        value
            .cons_cdr()
            .is_symbol_named("disabled", mode)
            .then_some(event)
    }

    /// Return true if EVENT matches `help-char` (default `Ctrl-h`
    /// == 8) or any entry in `help-event-list`.
    ///
    /// Mirrors GNU `keyboard.c:3014-3031` (`help_char_p`): the
    /// predicate used by `read_key_sequence` to decide whether an
    /// incoming event is a "help event" for the purposes of
    /// dispatching `prefix-help-command`.
    #[doc(hidden)]
    pub fn event_matches_help_char(&self, event: &Value) -> bool {
        let help_char = self.eval_symbol_by_id(HELP_CHAR.id()).unwrap_or(Value::NIL);
        if !help_char.is_nil()
            && self.symbol_mode().unwrap(*event) == self.symbol_mode().unwrap(help_char)
        {
            return true;
        }
        let help_event_list = self
            .eval_symbol_by_id(HELP_EVENT_LIST.id())
            .unwrap_or(Value::NIL);
        if help_event_list.is_nil() {
            return false;
        }
        let mut cursor = help_event_list;
        while cursor.is_cons() {
            if self.symbol_mode().unwrap(cursor.cons_car()) == self.symbol_mode().unwrap(*event) {
                return true;
            }
            cursor = cursor.cons_cdr();
        }
        false
    }

    #[doc(hidden)]
    pub fn cancel_key_echo_state(&mut self) {
        let kboard = &mut self.command_loop.keyboard.kboard;
        kboard.key_echo_state = KeyEchoState::Inactive;
        kboard.key_echo_continuation = KeyEchoContinuation::Ends;
    }

    #[doc(hidden)]
    pub fn prepend_unread_post_input_method_events(
        &mut self,
        events: Value,
    ) -> Result<(), neovm_value::error::Flow> {
        if events.is_nil() {
            return Ok(());
        }

        let current = self
            .eval_symbol_by_id(UNREAD_POST_INPUT_METHOD_EVENTS.id())
            .unwrap_or(Value::NIL);
        let new_list = crate::emacs_core::builtins::builtin_nconc(self, &[events, current])?;
        self.assign_by_id(UNREAD_POST_INPUT_METHOD_EVENTS.id(), new_list);
        Ok(())
    }

    /// Invoke `input-method-function` on a just-read character event.
    ///
    /// Mirrors GNU `keyboard.c:3237-3311`: when the function returns a cons,
    /// the car becomes the current event immediately and only the cdr is
    /// appended ahead of the existing `unread-post-input-method-events`.  Any
    /// non-cons result means the input method produced no events, so the
    /// original character is consumed and the caller retries input.
    ///
    /// Keyboard audit Finding 10.
    #[doc(hidden)]
    fn maybe_apply_input_method_function(
        &mut self,
        event: Value,
    ) -> Result<InputMethodEvent, neovm_value::error::Flow> {
        // Only translate ordinary printable characters. GNU
        // skips non-character events (function keys, mouse,
        // etc.) and the NUL byte. We apply the same filter.
        let Some(c) = event.as_fixnum() else {
            return Ok(InputMethodEvent::NotApplied);
        };
        // GNU keyboard.c::read_char only calls input-method-function for
        // single-byte printable characters: ' ' <= c < 256 && c != DEL.
        // Control bytes such as ESC must remain ordinary key-sequence input
        // so terminal Meta prefixes keep working.
        if !(i64::from(b' ') <= c && c < 256 && c != 127) {
            return Ok(InputMethodEvent::NotApplied);
        }

        let im_fn = self
            .eval_symbol_by_id(INPUT_METHOD_FUNCTION.id())
            .unwrap_or(Value::NIL);
        if im_fn.is_nil() {
            return Ok(InputMethodEvent::NotApplied);
        }

        // Retain the existing recursion guard. GNU instead documents that
        // input methods should bind input-method-function to nil for subreads;
        // its immediate_echo flag is saved display state, not such a guard.
        if self.command_loop.keyboard.kboard.in_input_method_function {
            return Ok(InputMethodEvent::NotApplied);
        }
        let result = self.apply_input_method_with_saved_reader(im_fn, event)?;

        if !result.is_cons() {
            return Ok(InputMethodEvent::Consumed);
        }

        let first = result.cons_car();
        self.prepend_unread_post_input_method_events(result.cons_cdr())?;
        Ok(InputMethodEvent::Translated(first))
    }

    #[doc(hidden)]
    pub fn shift_translated_key_sequence_event(event: Value) -> Option<Value> {
        let key_event = crate::emacs_core::eval::keymap_lookup::emacs_event_to_key_event(&event)?;

        match key_event {
            crate::emacs_core::eval::keymap_lookup::KeyEvent::Char {
                code,
                ctrl,
                meta,
                shift,
                super_,
                hyper,
                alt,
            } => {
                if shift {
                    return Some(
                        crate::emacs_core::eval::keymap_lookup::key_event_to_emacs_event(
                            &crate::emacs_core::eval::keymap_lookup::KeyEvent::Char {
                                code,
                                ctrl,
                                meta,
                                shift: false,
                                super_,
                                hyper,
                                alt,
                            },
                        ),
                    );
                }

                if !code.is_uppercase() {
                    return None;
                }

                let lowered = code.to_lowercase().next().unwrap_or(code);
                if lowered == code {
                    return None;
                }

                Some(
                    crate::emacs_core::eval::keymap_lookup::key_event_to_emacs_event(
                        &crate::emacs_core::eval::keymap_lookup::KeyEvent::Char {
                            code: lowered,
                            ctrl,
                            meta,
                            shift,
                            super_,
                            hyper,
                            alt,
                        },
                    ),
                )
            }
            crate::emacs_core::eval::keymap_lookup::KeyEvent::Function {
                name,
                ctrl,
                meta,
                shift,
                super_,
                hyper,
                alt,
            } => {
                if !shift {
                    return None;
                }

                Some(
                    crate::emacs_core::eval::keymap_lookup::key_event_to_emacs_event(
                        &crate::emacs_core::eval::keymap_lookup::KeyEvent::Function {
                            name,
                            ctrl,
                            meta,
                            shift: false,
                            super_,
                            hyper,
                            alt,
                        },
                    ),
                )
            }
        }
    }

    #[doc(hidden)]
    fn apply_shift_translation_to_current_key_sequence(
        &mut self,
    ) -> Option<KeySequenceShiftTranslation> {
        let translated = self
            .command_loop
            .keyboard
            .kboard
            .current_key_sequence
            .translated_keys();
        let (index, original_key) = translated
            .len()
            .checked_sub(1)
            .map(|index| (index, translated[index]))?;
        let translated_event = Self::shift_translated_key_sequence_event(original_key.event)?;
        let mut rewritten = translated;
        rewritten[index] = ProvenancedKey::new(translated_event, KeyEventOrigin::Translation);
        self.rewrite_key_sequence_translation(
            rewritten,
            KeySequenceTranslationApplication::Applied,
        );
        self.sync_last_nonmenu_event(LastNonmenuEventUpdate::AfterRewrite);
        Some(KeySequenceShiftTranslation {
            index,
            original_key,
        })
    }

    #[doc(hidden)]
    fn finalize_shift_translated_key_sequence(
        &mut self,
        sequence_is_undefined: bool,
        options: ReadKeySequenceOptions,
        shift_translation: Option<KeySequenceShiftTranslation>,
    ) {
        let mut shift_translated = false;

        if let Some(shift_translation) = shift_translation {
            let current_len = self
                .command_loop
                .keyboard
                .kboard
                .current_key_sequence
                .translated_events()
                .len();
            let restore_original = (options.dont_downcase_last || sequence_is_undefined)
                && shift_translation.index + 1 == current_len;
            if restore_original {
                let mut translated = self
                    .command_loop
                    .keyboard
                    .kboard
                    .current_key_sequence
                    .translated_keys();
                translated[shift_translation.index] = shift_translation.original_key;
                self.rewrite_key_sequence_translation(
                    translated,
                    KeySequenceTranslationApplication::Applied,
                );
            } else {
                shift_translated = true;
            }
        }

        self.assign_by_id(
            THIS_COMMAND_KEYS_SHIFT_TRANSLATED.id(),
            if shift_translated {
                Value::T
            } else {
                Value::NIL
            },
        );
    }

    #[doc(hidden)]
    pub fn apply_resize_input_event(
        &mut self,
        width: u32,
        height: u32,
        scale_factor: f64,
        emacs_frame_id: u64,
        trigger_redisplay: bool,
    ) -> Result<(), neovm_value::error::Flow> {
        let trace_frame_geometry = std::env::var("NEOMACS_TRACE_FRAME_GEOMETRY")
            .ok()
            .is_some_and(|value| value == "1");
        let target_fid = if emacs_frame_id == 0 {
            self.frames.selected_frame().map(|frame| frame.id)
        } else {
            Some(neovm_value::display_vocab::FrameId(emacs_frame_id))
        };
        let selected_fid = self.frames.selected_frame().map(|selected| selected.id);
        tracing::debug!(
            "apply_resize_input_event: {}x{} emacs_frame_id=0x{:x} target_fid={:?}",
            width,
            height,
            emacs_frame_id,
            target_fid
        );
        if let Some(fid) = target_fid {
            if trace_frame_geometry && let Some(frame) = self.frames.get(fid) {
                tracing::debug!(
                    "apply_resize_input_event: before fid={:?} selected={:?} size={}x{} effective_ws={:?} param_ws={:?}",
                    fid,
                    selected_fid,
                    frame.width,
                    frame.height,
                    frame.effective_window_system(),
                    frame
                        .fixed_parameter(neovm_value::display_vocab::FrameQueryParam::WindowSystem)
                );
            }
            if let Some(outcome) = apply_resize_input_event_in_keyboard_runtime(
                &mut self.frames,
                &self.edit.buffers,
                width,
                height,
                scale_factor,
                emacs_frame_id,
            ) {
                let mut publications = Vec::new();
                push_resize_outcome_publications(outcome, &mut publications);
                self.publish_frame_resize_outcomes(&publications);
                // A child frame's size or scale lives in its own geometry,
                // which no parent redisplay signature covers, and a pure DPI
                // scale transition keeps logical bounds unchanged while still
                // requiring a fresh device-scaled presentation.
                self.invalidate_redisplay();
            }
            if let Some(frame) = self.frames.get(fid) {
                tracing::debug!(
                    "apply_resize_input_event: resized frame {:?} to {}x{}",
                    fid,
                    frame.width,
                    frame.height
                );
                if trace_frame_geometry {
                    tracing::debug!(
                        "apply_resize_input_event: after fid={:?} selected={:?} size={}x{} effective_ws={:?} param_ws={:?}",
                        fid,
                        selected_fid,
                        frame.width,
                        frame.height,
                        frame.effective_window_system(),
                        frame.fixed_parameter(
                            neovm_value::display_vocab::FrameQueryParam::WindowSystem
                        )
                    );
                }
            }
        }
        if trigger_redisplay {
            self.redisplay()?;
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn sync_pending_resize_events(&mut self) -> bool {
        self.sync_pending_resize_events_inner().0
    }

    /// Like [`Self::sync_pending_resize_events`], but reports `true` only when
    /// a drained resize actually changed a frame's bounds (GNU
    /// `do_pending_window_change` at `src/xdisp.c:18170` only raises
    /// `windows_or_buffers_changed` when dimensions change, never on a
    /// completion ACK or a no-op resize notification).
    #[doc(hidden)]
    pub(super) fn sync_pending_resize_events_for_redisplay(&mut self) -> bool {
        self.sync_pending_resize_events_inner().1
    }

    /// Apply any delayed frame size changes queued by GNU `change_frame_size(..., delay = true)`
    /// (`src/dispnew.c:6665-6690`, `do_pending_window_change`).
    ///
    /// `safe` mirrors GNU's `safe` parameter: when `false`, returns immediately
    /// while a redisplay pass is already in progress.
    ///
    /// Returns `true` when at least one frame's window geometry changed.
    #[doc(hidden)]
    pub fn do_pending_window_change(&mut self, safe: bool) -> bool {
        if !safe && (self.gnu_redisplay_hooks.is_active() || self.world_redisplay_held_by_other()) {
            return false;
        }
        let mut changed_frames = Vec::new();
        loop {
            let mut applied_any = false;
            let frame_ids = self.frames.frame_list();
            for fid in frame_ids {
                let Some(frame) = self.frames.get_mut(fid) else {
                    continue;
                };
                let Some(pending) = frame.pending_delayed_size_change.take() else {
                    continue;
                };
                applied_any = true;
                let old_root_bounds = *frame.root_window().bounds();
                let old_top_line = frame.root_window().top_line();
                crate::emacs_core::eval::lifecycle::resize_frame_pixelwise_with_buffer_constraints(
                    frame,
                    &self.edit.buffers,
                    pending.width,
                    pending.height,
                );
                if (*frame.root_window().bounds() != old_root_bounds
                    || frame.root_window().top_line() != old_top_line)
                    && !changed_frames.contains(&fid)
                {
                    changed_frames.push(fid);
                }
            }
            if !applied_any {
                break;
            }
        }
        for fid in &changed_frames {
            super::redisplay_hooks::adjust_gui_glyph_matrices(self, *fid, false);
            self.gnu_mark_frame_redisplay(*fid);
            self.gnu_mark_frame_window_change(*fid);
        }
        !changed_frames.is_empty()
    }

    fn sync_opening_gui_frame_size_from_host(
        &mut self,
    ) -> Option<neovm_value::display_vocab::FrameId> {
        let trace_host_sync = diagnostic_knobs::trace_host_sync_enabled();
        // Opening GUI frame adoption only happens on Main (workers cannot open
        // the initial GUI frame, and `sync_pending_resize_events_inner` is an
        // infallible non-rooted boundary that must never park or swallow Quit).
        let Some(host) = self.local_display_host_ref() else {
            if trace_host_sync {
                tracing::debug!("sync_opening_gui_frame_size_from_host: no local display host");
            }
            return None;
        };
        if !host.opening_gui_frame_pending() {
            if trace_host_sync {
                tracing::debug!(
                    "sync_opening_gui_frame_size_from_host: no opening gui frame pending"
                );
            }
            return None;
        }
        let Some(size) = host.current_primary_window_size() else {
            if trace_host_sync {
                tracing::debug!("sync_opening_gui_frame_size_from_host: host size unavailable");
            }
            return None;
        };
        apply_opening_gui_frame_size_in_keyboard_runtime(&mut self.frames, &self.edit.buffers, size)
    }
    fn publish_frame_resize_outcomes(&mut self, publications: &[FrameResizePublication]) {
        for publication in publications {
            super::redisplay_hooks::adjust_gui_glyph_matrices(self, publication.frame_id, false);
            self.gnu_mark_frame_redisplay(publication.frame_id);
            if publication.window_bounds_changed {
                self.gnu_mark_frame_window_change(publication.frame_id);
            }
        }
    }

    fn sync_pending_resize_events_inner(&mut self) -> (bool, bool) {
        if self.command_loop.keyboard.pending_input_events.is_empty()
            && !self.has_host_input()
            && self.local_display_host_ref().is_none()
        {
            return (false, false);
        }
        // Per-call Rust IDs only, owned through exclusive &mut Context.
        // Do NOT service `NativeMenuBarRefreshRequest` here: callers include
        // redisplay and geometry primitives (`frame-pixel-height`, etc.), where
        // running `activate-menubar-hook` / `menu-bar-update-hook` would
        // re-enter Lisp. Refreshes are serviced only at genuine wait points
        // (`read_char` and `service_wait_request_special_input`, which covers
        // `wait_for_resize_ack_until` / `set-frame-size`).
        let mut publications = Vec::new();
        let host_input = self.host_input_receiver();
        let (applied_resize, mut size_changed) = sync_pending_resize_events_in_keyboard_runtime(
            &mut self.frames,
            &self.edit.buffers,
            host_input,
            &mut self.command_loop.keyboard,
            &mut publications,
        );
        if let Some(frame) = self.sync_opening_gui_frame_size_from_host() {
            size_changed = true;
            publications.push(FrameResizePublication {
                frame_id: frame,
                window_bounds_changed: true,
            });
        }
        self.publish_frame_resize_outcomes(&publications);
        if applied_resize {
            // Same reason as `apply_resize_input_event`: the legacy policy
            // has no publication queue, and a child's geometry is not part
            // of the parent's redisplay signature.
            self.invalidate_redisplay();
        }
        (applied_resize, size_changed)
    }

    pub fn set_native_menu_bar_refresh_handler(&mut self, handler: NativeMenuBarRefreshFn) {
        self.global_state_mut().native_menu_bar_refresh_fn = Some(handler);
    }

    pub fn next_native_menu_bar_generation(
        &mut self,
    ) -> neomacs_display_protocol::menu::MenuBarGeneration {
        self.global_state_mut()
            .native_menu_bar_dispatch
            .next_generation()
    }

    pub fn native_menu_bar_boundary_changed(
        &self,
        frame_id: neovm_value::display_vocab::FrameId,
        enabled: bool,
        rebuild_generation: super::MenuBarRebuildGeneration,
        buffer_modified: bool,
    ) -> bool {
        self.global_state()
            .native_menu_bar_dispatch
            .shallow_boundary_changed(frame_id, enabled, rebuild_generation, buffer_modified)
    }

    pub fn native_menu_bar_shallow_headings(
        &self,
        frame_id: neovm_value::display_vocab::FrameId,
    ) -> Option<Vec<(String, String)>> {
        self.global_state()
            .native_menu_bar_dispatch
            .shallow_headings_for_frame(frame_id)
    }

    pub fn record_native_menu_bar_shallow_if_changed(
        &mut self,
        frame_id: neovm_value::display_vocab::FrameId,
        enabled: bool,
        rebuild_generation: super::MenuBarRebuildGeneration,
        buffer_modified: bool,
        headings: &[(String, String)],
    ) -> bool {
        self.global_state_mut()
            .native_menu_bar_dispatch
            .record_shallow_if_changed(
                frame_id,
                enabled,
                rebuild_generation,
                buffer_modified,
                headings,
            )
    }

    pub fn set_native_menu_bar_shallow_signature(
        &mut self,
        frame_id: neovm_value::display_vocab::FrameId,
        enabled: bool,
        rebuild_generation: super::MenuBarRebuildGeneration,
        buffer_modified: bool,
        headings: Vec<(String, String)>,
    ) {
        self.global_state_mut()
            .native_menu_bar_dispatch
            .set_shallow_signature(
                frame_id,
                enabled,
                rebuild_generation,
                buffer_modified,
                headings,
            );
    }

    pub fn update_native_menu_bar_dispatch(
        &mut self,
        generation: neomacs_display_protocol::menu::MenuBarGeneration,
        frame_id: neovm_value::display_vocab::FrameId,
        pane_key: Option<String>,
        entries: std::collections::BTreeMap<u32, Vec<NativeMenuBarEventKey>>,
    ) {
        self.global_state_mut()
            .native_menu_bar_dispatch
            .update(generation, frame_id, pane_key, entries);
    }

    /// A deep snapshot was published: its entries are current and displayed.
    pub fn publish_native_menu_bar_deep_dispatch(
        &mut self,
        generation: neomacs_display_protocol::menu::MenuBarGeneration,
        frame_id: neovm_value::display_vocab::FrameId,
        entries: std::collections::BTreeMap<u32, Vec<NativeMenuBarEventKey>>,
    ) {
        self.global_state_mut()
            .native_menu_bar_dispatch
            .publish_deep(generation, frame_id, entries);
    }

    /// The AppKit side discarded the items of `generation` (GH #983 N2).
    pub fn release_native_menu_bar_displayed_dispatch(
        &mut self,
        generation: neomacs_display_protocol::menu::MenuBarGeneration,
    ) -> bool {
        self.global_state_mut()
            .native_menu_bar_dispatch
            .release_displayed(generation)
    }

    /// The generation whose items may still be on display (GH #983 N2).
    pub fn native_menu_bar_displayed_generation(
        &self,
    ) -> Option<neomacs_display_protocol::menu::MenuBarGeneration> {
        self.global_state()
            .native_menu_bar_dispatch
            .displayed_generation()
    }

    /// Visit every Lisp value the menu-bar dispatch tables hold, the way the
    /// GC's root tracing does.
    pub fn trace_native_menu_bar_dispatch_roots(&self, visit: &mut dyn FnMut(Value)) {
        self.global_state()
            .native_menu_bar_dispatch
            .trace_roots_with(visit);
    }

    /// The frame was deleted: nothing built for it is on display any more.
    pub fn drop_native_menu_bar_displayed_dispatch_for_frame(
        &mut self,
        frame_id: neovm_value::display_vocab::FrameId,
    ) {
        self.global_state_mut()
            .native_menu_bar_dispatch
            .drop_displayed_for_frame(frame_id);
    }

    /// Service one AppKit `menuNeedsUpdate:` request.
    ///
    /// On a throw out of the menu-bar hooks the `Err` is returned before the
    /// reply is sent: `reply_tx` is then dropped, which the waiting AppKit
    /// side observes as an abort (`DeepReply::Aborted`), never as an answer.
    pub fn service_native_menu_bar_refresh_request(
        &mut self,
        frame_id: neovm_value::display_vocab::FrameId,
        pane_key: Option<String>,
        reply_tx: crossbeam_channel::Sender<neomacs_display_protocol::menu::NativeMenuBarSnapshot>,
    ) -> Result<(), neovm_value::error::Flow> {
        let Some(handler) = self.global_state().native_menu_bar_refresh_fn else {
            return Ok(());
        };
        let snapshot = handler(self, frame_id, pane_key.as_deref())?;
        let _ = reply_tx.send(snapshot);
        Ok(())
    }

    /// Run Lisp's selection-loss path after the native display reports that
    /// another client took SELECTION away from this process.
    pub fn service_selection_lost(
        &mut self,
        selection: neomacs_display_protocol::SelectionName,
        generation: neomacs_display_protocol::SelectionGeneration,
    ) -> Result<(), neovm_value::error::Flow> {
        let function = intern("neo--handle-lost-selection");
        let selection_symbol = Value::from_sym_id(intern(selection.symbol_name()));
        let generation_value = Value::fixnum(generation.value() as i64);
        if self.obarray.fboundp_id(function) {
            self.funcall_general(
                Value::from_sym_id(function),
                vec![selection_symbol, generation_value],
            )?;
        } else {
            let hook_sym = crate::emacs_core::hook_runtime::hook_symbol_by_name(
                self,
                "x-lost-selection-functions",
            );
            crate::emacs_core::hook_runtime::run_named_hook(self, hook_sym, &[selection_symbol])?;
        }
        Ok(())
    }

    /// Reconvert SELECTION's dynamic Lisp value for the native selection owner.
    ///
    /// The reply is `None` when no local value exists or conversion fails;
    /// the caller then declines the external request rather than serving a
    /// stale snapshot from before the buffer changed.
    pub fn service_selection_refresh_request(
        &mut self,
        selection: neomacs_display_protocol::SelectionName,
        generation: neomacs_display_protocol::SelectionGeneration,
        reply_tx: crossbeam_channel::Sender<
            Option<std::sync::Arc<neomacs_display_protocol::SelectionOfferData>>,
        >,
    ) -> Result<(), neovm_value::error::Flow> {
        let function = intern("neo--selection-refresh-offer");
        if !self.obarray.fboundp_id(function) {
            let _ = reply_tx.send(None);
            return Ok(());
        }
        let value = self.funcall_general(
            Value::from_sym_id(function),
            vec![
                Value::from_sym_id(intern(selection.symbol_name())),
                Value::fixnum(generation.value() as i64),
            ],
        )?;
        let offer = crate::emacs_core::builtins::selection_offer_from_lisp(self, &value)?;
        let offer = offer
            .map(|offer| std::sync::Arc::new(offer.as_ref().clone().with_generation(generation)));
        let _ = reply_tx.send(offer);
        Ok(())
    }

    pub fn publish_native_tool_bar_if_changed(
        &mut self,
        frame_id: u64,
        visible: bool,
        inhibit_implied_resize: bool,
        items: &[NativeToolBarItemSignature],
    ) -> Option<neomacs_display_protocol::tool_bar::NativeToolBarSnapshot> {
        self.global_state_mut()
            .native_tool_bar_dispatch
            .publish_if_changed(frame_id, visible, inhibit_implied_resize, items)
    }

    pub fn remove_native_tool_bar_frame(&mut self, frame_id: u64) {
        self.global_state_mut()
            .native_tool_bar_dispatch
            .remove_frame(frame_id);
    }

    #[doc(hidden)]
    pub fn wait_for_pending_resize_events(&mut self, timeout: Duration) -> bool {
        let resize_acknowledged =
            crate::emacs_core::eval::hooks_proof::wait::wait_for_resize_ack_until(
                self,
                Instant::now() + timeout,
            )
            .unwrap_or(false);
        if let Some(frame) = self.sync_opening_gui_frame_size_from_host() {
            super::redisplay_hooks::adjust_gui_glyph_matrices(self, frame, false);
            self.gnu_mark_frame_redisplay(frame);
            self.gnu_mark_frame_window_change(frame);
        }
        resize_acknowledged
    }

    /// Whether `event` should be drained here by the wait-request special-input
    /// service. Uses the frontend-event policy, except a
    /// `MouseMove` counts as special only when track-mouse is OFF.
    ///
    /// GNU keeps a pending mouse motion as readable command input while
    /// track-mouse is on (keyboard.c `some_mouse_moved` / `readable_events`):
    /// the motion must stay queued so the pending-input query (and the
    /// `read_char` path) can see it, rather than being silently consumed as a
    /// bare cursor-position update here. With track-mouse off it is a pure
    /// position update and is consumed as before.
    #[doc(hidden)]
    pub fn input_event_is_wait_request_special_now(&self, event: &InputEvent) -> bool {
        super::frontend_events::is_wait_special(event, self.track_mouse_enabled())
    }

    #[doc(hidden)]
    pub fn take_next_wait_request_special_input_event(
        &mut self,
        internal_effects: &mut super::frontend_events::InternalEventEffects,
        idle_policy: IdleTransitionPolicy,
    ) -> Result<Option<InputEvent>, neovm_value::error::Flow> {
        *internal_effects =
            (*internal_effects).merge(self.try_service_leading_internal_frontend_events()?);
        if let Some(event) = self
            .command_loop
            .keyboard
            .pending_input_events
            .front()
            .cloned()
        {
            if self.input_event_is_wait_request_special_now(&event) {
                self.command_loop
                    .keyboard
                    .pending_input_events
                    .pop_visible_front();
                idle_policy.stop_idle(self);
                return Ok(Some(event));
            }
            return Ok(None);
        }

        if self.stage_next_host_input_event_if_available()? {
            *internal_effects =
                (*internal_effects).merge(self.try_service_leading_internal_frontend_events()?);
            if let Some(event) = self
                .command_loop
                .keyboard
                .pending_input_events
                .front()
                .cloned()
                && self.input_event_is_wait_request_special_now(&event)
            {
                self.command_loop
                    .keyboard
                    .pending_input_events
                    .pop_visible_front();
                idle_policy.stop_idle(self);
                return Ok(Some(event));
            }
            return Ok(None);
        }

        Ok(None)
    }

    #[doc(hidden)]
    pub fn stage_next_host_input_event_if_available(
        &mut self,
    ) -> Result<bool, neovm_value::error::Flow> {
        let Some(rx) = self.host_input_receiver() else {
            return Ok(false);
        };
        match rx.try_recv() {
            Ok(event) => {
                self.push_staged_host_input_event(event);
                Ok(true)
            }
            Err(crossbeam_channel::TryRecvError::Empty) => Ok(false),
            Err(crossbeam_channel::TryRecvError::Disconnected) => {
                if std::env::var_os("NEOVM_DEBUG_QUIT").is_some() {
                    eprintln!(
                        "[quit-debug] input channel Disconnected -> quit; backtrace:\n{}",
                        std::backtrace::Backtrace::force_capture()
                    );
                }
                self.handle_display_terminal_disconnect();
                Err(neovm_value::error::signal(LispCondition::Quit, vec![]))
            }
        }
    }

    #[doc(hidden)]
    pub fn wait_for_next_host_input_event(
        &mut self,
        timeout: Duration,
        waiting_for_user_input: bool,
    ) -> Result<bool, neovm_value::error::Flow> {
        let Some(rx) = self.host_input_receiver() else {
            if !timeout.is_zero() {
                self.with_reclaim_suspended_for_os_wait(
                    "wait_for_next_host_input_event::sleep",
                    |token| token.sleep(timeout),
                );
            }
            return Ok(false);
        };

        let previous_waiting_for_input = self.waiting_for_user_input;
        self.waiting_for_user_input = waiting_for_user_input;
        let has_pending_quit_char = self.has_pending_quit_char_for_read_char();
        let wait_result = if has_pending_quit_char {
            Err(crossbeam_channel::RecvTimeoutError::Timeout)
        } else if timeout.is_zero() {
            rx.try_recv().map_err(|err| match err {
                crossbeam_channel::TryRecvError::Empty => {
                    crossbeam_channel::RecvTimeoutError::Timeout
                }
                crossbeam_channel::TryRecvError::Disconnected => {
                    crossbeam_channel::RecvTimeoutError::Disconnected
                }
            })
        } else {
            // Channel-fallback wait has no poller wake for a quit-only signal;
            // slice long waits so a cross-thread quit still wakes promptly.
            // Keep Main's QSBR participant PINNED across each
            // `has_pending_quit_char_for_read_char()` (which reads Lisp state)
            // and suspend ONLY around the OS `rx.recv_timeout(slice)` call (N1).
            const QUIT_POLL_SLICE: Duration = Duration::from_millis(10);
            let deadline = std::time::Instant::now().checked_add(timeout);
            loop {
                if self.has_pending_quit_char_for_read_char() {
                    break Err(crossbeam_channel::RecvTimeoutError::Timeout);
                }
                let remaining = match deadline {
                    Some(dl) => dl.saturating_duration_since(std::time::Instant::now()),
                    None => timeout,
                };
                if remaining.is_zero() {
                    break Err(crossbeam_channel::RecvTimeoutError::Timeout);
                }
                let slice = remaining.min(QUIT_POLL_SLICE);
                match self.with_reclaim_suspended_for_os_wait(
                    "wait_for_next_host_input_event::recv_timeout",
                    |token| token.recv_crossbeam_timeout(&rx, slice),
                ) {
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                    other => break other,
                }
            }
        };
        self.waiting_for_user_input = previous_waiting_for_input;

        match wait_result {
            Ok(event) => {
                self.push_staged_host_input_event(event);
                Ok(true)
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => Ok(false),
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                self.handle_display_terminal_disconnect();
                Err(neovm_value::error::signal(LispCondition::Quit, vec![]))
            }
        }
    }

    #[doc(hidden)]
    pub fn stage_pending_command_input_for_wait_request(
        &mut self,
        query: super::frontend_events::FrontendInputQuery,
    ) -> Result<bool, neovm_value::error::Flow> {
        self.try_service_leading_internal_frontend_events()?;
        if self.command_loop.keyboard.has_pending_kboard_input() || self.has_frontend_input(query) {
            return Ok(true);
        }

        while self.stage_next_host_input_event_if_available()? {
            self.try_service_leading_internal_frontend_events()?;
            if self.command_loop.keyboard.has_pending_kboard_input()
                || self.has_frontend_input(query)
            {
                return Ok(true);
            }
        }

        if self.command_loop.keyboard.has_pending_kboard_input() {
            return Ok(true);
        }

        Ok(self.has_frontend_input(query))
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn service_wait_request_special_input_events(
        &mut self,
    ) -> Result<SpecialInputServiceOutcome, neovm_value::error::Flow> {
        self.service_wait_request_special_input_events_with_idle_policy(
            IdleTransitionPolicy::Manage,
        )
    }

    #[doc(hidden)]
    pub fn service_wait_request_special_input_events_with_idle_policy(
        &mut self,
        idle_policy: IdleTransitionPolicy,
    ) -> Result<SpecialInputServiceOutcome, neovm_value::error::Flow> {
        let mut outcome = SpecialInputServiceOutcome::default();
        let mut internal_effects = super::frontend_events::InternalEventEffects::default();

        crate::emacs_core::builtins::drain_file_notify_events(self)?;
        crate::emacs_core::eval::lifecycle::dbusbind_drain_events(self)?;

        if self.sync_pending_resize_events() {
            outcome = outcome.merge(SpecialInputServiceOutcome::resize_with_redisplay());
        }

        while let Some(event) =
            self.take_next_wait_request_special_input_event(&mut internal_effects, idle_policy)?
        {
            if super::frontend_events::interrupts(&event)
                && crate::emacs_core::eval::input_hooks::interrupt_for_input_event_if_requested(
                    self,
                    event.clone(),
                )?
            {
                continue;
            }

            match event {
                InputEvent::ResizeRequestCompleted {
                    request_id,
                    emacs_frame_id,
                } => {
                    apply_gui_resize_request_completion(
                        &mut self.frames,
                        request_id,
                        emacs_frame_id,
                    );
                    outcome = outcome.merge(SpecialInputServiceOutcome::resize_with_redisplay());
                }
                InputEvent::WindowMoved {
                    x,
                    y,
                    emacs_frame_id,
                    notify,
                } => {
                    let changed_fid = apply_window_moved_input_event_in_keyboard_runtime(
                        &mut self.frames,
                        x,
                        y,
                        emacs_frame_id,
                    );
                    match notify {
                        neovm_value::display_vocab::WindowMoveNotify::DispatchMoveFrame => {
                            idle_policy.resume_idle(self);
                            if let Some(fid) = changed_fid {
                                outcome = outcome.merge(
                                    SpecialInputServiceOutcome::any_activity().after_callback(),
                                );
                                // GNU `src/keyboard.c:6246-6248`: `(move-frame (FRAME))`,
                                // dispatched via `special-event-map` to `handle-move-frame`.
                                let event = Value::list(vec![
                                    Value::symbol("move-frame"),
                                    Value::list(vec![Value::make_frame(fid.0)]),
                                ]);
                                let _ = self.execute_special_event_if_bound(event)?;
                            } else {
                                outcome = outcome.merge(SpecialInputServiceOutcome::any_activity());
                            }
                        }
                        // GNU `src/nsterm.m:8185-8213` updates `left_pos`/`top_pos`
                        // without queuing `MOVE_FRAME_EVENT`, so idle timers do not
                        // restart and no special event is dispatched.
                        neovm_value::display_vocab::WindowMoveNotify::PositionOnly => {}
                    }
                }
                InputEvent::WindowFullscreenChanged {
                    fullscreen,
                    emacs_frame_id,
                } => {
                    outcome = outcome.merge(SpecialInputServiceOutcome::any_activity());
                    apply_window_fullscreen_input_event_in_keyboard_runtime(
                        &mut self.frames,
                        fullscreen,
                        emacs_frame_id,
                    );
                    idle_policy.resume_idle(self);
                }
                InputEvent::WindowIconifyChanged {
                    transition,
                    emacs_frame_id,
                } => {
                    let changed_fid =
                        self.apply_window_iconify_input_event(transition, emacs_frame_id);
                    idle_policy.resume_idle(self);
                    if let Some(fid) = changed_fid {
                        if transition
                            == neovm_value::display_vocab::WindowIconifyTransition::Deiconified
                        {
                            outcome = outcome
                                .merge(SpecialInputServiceOutcome::any_activity_with_redisplay());
                        }
                        let event = Value::list(vec![
                            Value::symbol(transition.lisp_event_symbol()),
                            Value::list(vec![Value::make_frame(fid.0)]),
                        ]);
                        if self.execute_special_event_if_bound(event)? {
                            outcome = outcome
                                .merge(SpecialInputServiceOutcome::any_activity().after_callback());
                        } else {
                            // Preserve the already-constructed Lisp event for a
                            // blocked reader (e.g. `read-event`) without
                            // re-applying the visibility mutation.
                            self.command_loop.keyboard.unread_event(event);
                            outcome = outcome.merge(SpecialInputServiceOutcome::any_activity());
                        }
                    } else {
                        outcome = outcome.merge(SpecialInputServiceOutcome::any_activity());
                    }
                }
                InputEvent::WindowFrameInsetsChanged {
                    insets,
                    emacs_frame_id,
                } => {
                    apply_window_frame_insets_input_event_in_keyboard_runtime(
                        &mut self.frames,
                        insets,
                        emacs_frame_id,
                    );
                }
                InputEvent::Resize {
                    width,
                    height,
                    scale_factor,
                    emacs_frame_id,
                } => {
                    outcome = outcome.merge(SpecialInputServiceOutcome::resize_with_redisplay());
                    self.apply_resize_input_event(
                        width,
                        height,
                        scale_factor,
                        emacs_frame_id,
                        false,
                    )?;
                }
                InputEvent::MonitorsChanged { monitors } => {
                    outcome =
                        outcome.merge(SpecialInputServiceOutcome::any_activity().after_callback());
                    crate::emacs_core::builtins::set_neomacs_monitor_info(monitors);
                    let hook_sym = crate::emacs_core::hook_runtime::hook_symbol_by_name(
                        self,
                        "display-monitors-changed-functions",
                    );
                    let terminal = crate::emacs_core::eval::lifecycle::terminal_handle_value();
                    let _ = crate::emacs_core::hook_runtime::run_named_hook(
                        self,
                        hook_sym,
                        &[terminal],
                    )?;
                }
                InputEvent::SystemFontsChanged { fonts, display } => {
                    if self.handle_system_fonts_input_event(fonts, display)? {
                        outcome =
                            outcome.merge(SpecialInputServiceOutcome::resize_with_redisplay());
                    }
                }
                InputEvent::SystemFontRenderingChanged { display } => {
                    if self.handle_system_font_rendering_input_event(display)? {
                        outcome =
                            outcome.merge(SpecialInputServiceOutcome::resize_with_redisplay());
                    }
                }
                InputEvent::NativeMenuBarItemsDiscarded { generation } => {
                    // Bookkeeping only: nothing to redisplay.
                    self.release_native_menu_bar_displayed_dispatch(generation);
                }
                InputEvent::NativeMenuBarRefreshRequest {
                    frame_id,
                    pane_key,
                    reply_tx,
                    ..
                } => {
                    self.service_native_menu_bar_refresh_request(frame_id, pane_key, reply_tx)?;
                }
                InputEvent::SelectionLost {
                    selection,
                    generation,
                } => {
                    outcome =
                        outcome.merge(SpecialInputServiceOutcome::any_activity().after_callback());
                    self.service_selection_lost(selection, generation)?;
                }
                InputEvent::SelectionRefreshRequest {
                    selection,
                    generation,
                    reply,
                } => {
                    self.service_selection_refresh_request(selection, generation, reply)?;
                    outcome = outcome.merge(SpecialInputServiceOutcome::default().after_callback());
                }
                InputEvent::MouseMove {
                    x,
                    y,
                    target_frame_id,
                    ..
                } => {
                    outcome = outcome.merge(SpecialInputServiceOutcome::any_activity());
                    self.note_mouse_move_input_event(x, y, target_frame_id);
                    idle_policy.resume_idle(self);
                }
                InputEvent::WindowClose { emacs_frame_id } => {
                    outcome =
                        outcome.merge(SpecialInputServiceOutcome::any_activity().after_callback());
                    self.handle_window_close_input_event(emacs_frame_id, idle_policy)?;
                }
                InputEvent::TtyHangup { terminal_id } => {
                    outcome =
                        outcome.merge(SpecialInputServiceOutcome::any_activity().after_callback());
                    self.delete_input_terminal_noelisp(terminal_id)?;
                }
                InputEvent::DisplayDisconnected => {
                    outcome =
                        outcome.merge(SpecialInputServiceOutcome::any_activity().after_callback());
                    self.handle_display_disconnected_input_event()?;
                }
                InputEvent::DisplayReset => {
                    // Like Resize: apply here, let the outcome trigger the
                    // redisplay after servicing.
                    outcome = outcome.merge(SpecialInputServiceOutcome::resize_with_redisplay());
                    self.handle_display_reset_input_event()?;
                }
                InputEvent::WebView(event) => {
                    if crate::emacs_core::eval::hooks_proof::frontend::apply_xwidget_frontend_event(
                        self, &event,
                    )? {
                        outcome =
                            outcome.merge(SpecialInputServiceOutcome::resize_with_redisplay());
                    }
                }
                InputEvent::SurfaceCreateFailed { id, error } => {
                    // The hook may change displayed Lisp state, just like the
                    // monitor callback, even though geometry did not change.
                    self.handle_surface_create_failed_input_event(id, &error)?;
                    outcome = outcome.merge(SpecialInputServiceOutcome::default().after_callback());
                }
                InputEvent::FrameShaderFailed { error } => {
                    let effects =
                        super::frontend_events::report_frame_shader_failure(self, &error)?;
                    outcome =
                        outcome.merge(SpecialInputServiceOutcome::from_internal_effects(effects));
                }
                InputEvent::VideoFailed { id, error } => {
                    let effects = super::frontend_events::report_video_failure(self, id, &error)?;
                    outcome =
                        outcome.merge(SpecialInputServiceOutcome::from_internal_effects(effects));
                }
                InputEvent::TerminalCreateFailed { id, error } => {
                    self.handle_terminal_create_failed_input_event(id, &error)?;
                    outcome = outcome.merge(SpecialInputServiceOutcome::default().after_callback());
                }
                InputEvent::TerminalExited { id } => {
                    self.handle_terminal_exited_input_event(id)?;
                    outcome = outcome.merge(SpecialInputServiceOutcome::default().after_callback());
                }
                InputEvent::TerminalTitleChanged { id, title } => {
                    self.handle_terminal_title_changed_input_event(id, &title)?;
                    outcome = outcome.merge(SpecialInputServiceOutcome::default().after_callback());
                }
                _ => {}
            }
        }

        outcome = outcome.merge(SpecialInputServiceOutcome::from_internal_effects(
            internal_effects,
        ));

        Ok(outcome)
    }

    #[doc(hidden)]
    pub fn handle_system_fonts_input_event(
        &mut self,
        fonts: crate::emacs_core::eval::protocol::SystemFonts,
        display: neomacs_display_protocol::GraphicalDisplayIdentity,
    ) -> Result<bool, neovm_value::error::Flow> {
        use super::display_event_host::DisplayEventHost;
        use crate::emacs_core::eval::protocol::SystemFontRole;
        use crate::host_effect::display_event::DisplayEventReply;

        // The host half (compare, then update even when font-use-system-font
        // is nil) runs where the display host is (S3b.1 class 8).
        let request = super::display_event_host::system_fonts_request(&fonts);
        let event = InputEvent::SystemFontsChanged {
            fonts,
            display: display.clone(),
        };
        let (monospace, application) = match self.run_display_event_host(request, event)? {
            DisplayEventHost::Ran(DisplayEventReply::SystemFontsChanged {
                monospace,
                application,
            }) => (monospace, application),
            DisplayEventHost::Ran(DisplayEventReply::Done) => {
                debug_assert!(false, "system fonts host half replied Done");
                tracing::error!("system fonts host half replied Done");
                return Ok(false);
            }
            DisplayEventHost::NoHost => return Ok(false),
        };
        let changes = [
            (SystemFontRole::Monospace, monospace),
            (SystemFontRole::Application, application),
        ];
        let mut font_event = false;
        for (role, changed) in changes {
            if !changed {
                continue;
            }
            let setting = match role {
                SystemFontRole::Monospace => {
                    // GNU declares `font-use-system-font' only in xsettings.c /
                    // haikufont.c; on NS/macOS it is unbound (`boundp' -> nil).
                    // Treat an unbound variable as not opted in rather than
                    // signalling `void-variable' inside special-event service.
                    if self
                        .variable_value_or_nil_without_buffer(
                            neovm_value::symbol::BufferlessAccess::ProcessOrFrameGlobal,
                            intern("font-use-system-font"),
                        )
                        .is_nil()
                    {
                        continue;
                    }
                    "monospace-font-name"
                }
                SystemFontRole::Application => "font-name",
            };
            let event = Value::list(vec![
                Value::symbol("config-changed-event"),
                Value::symbol(setting),
                Value::string(display.terminal_name()),
            ]);
            // The existing Lisp handler checks opt-in again and applies via
            // set-frame-font, including its current/future-frame semantics.
            let handled = self.execute_special_event_if_bound(event)?;
            font_event |= handled && role == SystemFontRole::Monospace;
        }
        Ok(font_event)
    }

    /// GNU PGTK's xsettings.c `store_font_options_changed` emits
    /// `(config-changed-event font-render DISPLAY)`. The existing Lisp handler
    /// reconsiders frame fonts, including their policy-dependent metrics.
    #[doc(hidden)]
    pub fn handle_system_font_rendering_input_event(
        &mut self,
        display: neomacs_display_protocol::GraphicalDisplayIdentity,
    ) -> Result<bool, neovm_value::error::Flow> {
        if display.backend() != neomacs_display_protocol::GraphicalBackend::Wayland {
            return Ok(false);
        }
        let event = Value::list(vec![
            Value::symbol("config-changed-event"),
            Value::symbol("font-render"),
            Value::string(display.terminal_name()),
        ]);
        let result = self.execute_special_event_if_bound(event);
        // A -Q/bootstrap context can have no Lisp binding yet. The already
        // published connection options still require a fresh frame then, and
        // also when a user handler exits nonlocally.
        self.invalidate_redisplay();
        result?;
        Ok(true)
    }

    /// The display lost its GPU device and rebuilt from scratch
    /// (`InputEvent::DisplayReset`). Ask the display host to re-resolve
    /// everything renderer-resident (media memos, images, the frame
    /// shader), then bust the redisplay signature: nothing in buffer or
    /// window state changed, so without this the next redisplay would
    /// early-return on an unchanged signature and never republish the
    /// frame. (The WindowResize path gets the signature change for free
    /// from the geometry update.)
    #[doc(hidden)]
    pub fn handle_display_reset_input_event(&mut self) -> Result<(), neovm_value::error::Flow> {
        tracing::warn!(
            "display reset: re-resolving GPU-resident media and forcing a full redisplay"
        );
        // Host half where the display host is (S3b.1 class 8).
        self.run_display_event_host(
            crate::host_effect::display_event::DisplayEventRequest::DisplayReset,
            InputEvent::DisplayReset,
        )?;
        self.invalidate_redisplay();
        Ok(())
    }

    /// A shader surface failed to build on the render thread past naga
    /// pre-validation (a device-specific wgpu rejection). Run
    /// `neomacs-surface-error-functions` with the surface id and the error
    /// string so Lisp can report it (the default member messages the user);
    /// without this the failure only appears in a log line while the quad
    /// renders blank. Mirrors `MonitorsChanged` running its hook here.
    #[doc(hidden)]
    pub fn handle_surface_create_failed_input_event(
        &mut self,
        id: u32,
        error: &str,
    ) -> neovm_value::error::EvalResult {
        let args = [
            Value::symbol("neomacs-surface-error-functions"),
            Value::fixnum(i64::from(id)),
            Value::string(error),
        ];
        crate::emacs_core::hook_runtime::run_named_hook_with_args(self, &args)
    }

    #[doc(hidden)]
    pub fn handle_terminal_exited_input_event(
        &mut self,
        id: crate::emacs_core::eval::protocol::TerminalId,
    ) -> neovm_value::error::EvalResult {
        let args = [
            Value::symbol("neo-term-exit-functions"),
            Value::fixnum(i64::from(id.get())),
        ];
        crate::emacs_core::hook_runtime::run_named_hook_with_args(self, &args)
    }

    #[doc(hidden)]
    pub fn handle_terminal_create_failed_input_event(
        &mut self,
        id: crate::emacs_core::eval::protocol::TerminalId,
        error: &str,
    ) -> neovm_value::error::EvalResult {
        let args = [
            Value::symbol("neo-term-create-failed-functions"),
            Value::fixnum(i64::from(id.get())),
            Value::string(error),
        ];
        crate::emacs_core::hook_runtime::run_named_hook_with_args(self, &args)
    }

    #[doc(hidden)]
    pub fn handle_terminal_title_changed_input_event(
        &mut self,
        id: crate::emacs_core::eval::protocol::TerminalId,
        title: &str,
    ) -> neovm_value::error::EvalResult {
        let args = [
            Value::symbol("neo-term-title-changed-functions"),
            Value::fixnum(i64::from(id.get())),
            Value::string(title),
        ];
        crate::emacs_core::hook_runtime::run_named_hook_with_args(self, &args)
    }

    #[doc(hidden)]
    pub fn handle_window_close_input_event(
        &mut self,
        emacs_frame_id: u64,
        idle_policy: IdleTransitionPolicy,
    ) -> Result<(), neovm_value::error::Flow> {
        idle_policy.resume_idle(self);
        if let Some(event) = self.make_lispy_delete_frame_event(emacs_frame_id)
            && self.execute_special_event_if_bound(event)?
        {
            return Ok(());
        }
        self.command_loop.running = false;
        Err(neovm_value::error::signal(LispCondition::Quit, vec![]))
    }

    fn delete_input_terminal_noelisp(
        &mut self,
        terminal_id: u64,
    ) -> Result<(), neovm_value::error::Flow> {
        // Do not turn a terminal read failure into a public frame-close
        // event. The existing noelisp terminal deletion removes every
        // attached frame newest-first and queues its hooks; the timer
        // boundary drains those calls LIFO, after all objects are dead.
        // GNU keyboard.c:8113-8124. The last terminal
        // (`!terminal_list->next_terminal`) calls
        // `terminate_due_to_signal(SIGHUP, 10)` before `Fdelete_terminal`.
        // emacs.c:441-462 turns that into `Fkill_emacs(make_fixnum(sig))`
        // while the frame and terminal are still live. Another live
        // terminal only queues the noelisp delete. The decision and the
        // absent-slot skip live in `delete_terminal_noelisp_owned`.
        // RESOLVED: this shared helper is the one facade call. It passes
        // the typed Hangup request. The facade shuts down only when this
        // is the last live display terminal, so a non-last terminal never
        // shuts down.
        crate::emacs_core::eval::lifecycle::delete_terminal_noelisp_owned(
            self,
            crate::emacs_core::eval::lifecycle::NoelispTerminalDisconnect::Terminal {
                terminal_id,
                shutdown_if_last: crate::emacs_core::eval::ShutdownRequest::fatal_signal(
                    FatalSignal::Hangup,
                ),
            },
        )
        .map(|_| ())
    }

    fn handle_display_disconnected_input_event(&mut self) -> Result<(), neovm_value::error::Flow> {
        // GNU `x_connection_closed` (`src/xterm.c:26745-26982`): retire only
        // live graphical terminals and their frames via `noelisp`, never
        // touching initial/TTY terminals or fabricating a `delete-frame` event.
        // If no other live terminal remains and shutdown is not already active,
        // exit with `EX_SOFTWARE` (70), matching `Fkill_emacs (make_fixnum (70), Qnil)`,
        // and propagate both `Flow::shutdown` and any non-local exit from `kill-emacs-hook`.
        crate::emacs_core::eval::lifecycle::delete_terminal_noelisp_owned(
            self,
            crate::emacs_core::eval::lifecycle::NoelispTerminalDisconnect::GraphicalDisplay {
                shutdown_if_last: crate::emacs_core::eval::ShutdownRequest {
                    exit_code: 70,
                    restart: false,
                },
            },
        )?;
        Ok(())
    }

    /// Read a complete key sequence through keymaps.
    ///
    /// Mirrors GNU Emacs `read_key_sequence()` (keyboard.c:10098). Reads keys
    /// one at a time, following prefix keymaps until a complete binding or
    /// undefined key is found. Accepting fresh input also clears a previous
    /// logical echo-area message; GNU's `read_menu_command` deliberately uses
    /// this same reader.
    ///
    /// After each key, checks translation maps in order:
    /// 1. `input-decode-map` — terminal-specific key decoding
    /// 2. `local-function-key-map` (inherits `function-key-map`) — function
    ///    key translation
    /// 3. `key-translation-map` — user-defined key translations
    ///
    /// Returns `(key_events_as_emacs_values, binding)`; binding is nil if the
    /// key sequence is undefined.
    #[doc(hidden)]
    pub fn read_key_sequence(&mut self) -> Result<(Vec<Value>, Value), neovm_value::error::Flow> {
        let (keys, binding) =
            self.read_key_sequence_with_options(ReadKeySequenceOptions::default())?;
        Ok((keys, binding.executed()))
    }

    /// Read one command-loop key sequence, preserving GNU's typed distinction
    /// between a command and the zero-length result that ends a macro
    /// iteration.  Lisp-facing key readers continue to use
    /// `read_key_sequence_with_options`, because an exhausted macro is only a
    /// control boundary for `command_loop_1` (GNU keyboard.c/macros.c).
    #[doc(hidden)]
    pub fn read_command_key_sequence_with_options(
        &mut self,
        options: ReadKeySequenceOptions,
    ) -> Result<CommandKeySequenceRead, neovm_value::error::Flow> {
        self.with_key_reader_scope(|this| -> Result<CommandKeySequenceRead, _> {
            if this.command_input_kbd_macro_iteration_is_exhausted() {
                // GNU's `read_key_sequence` reaches its common `done` label and
                // calls `echo_update` before returning zero.  Neomacs does not yet
                // retain GNU's separate immediate-echo string, so the equivalent
                // terminal-cell effect is to finish the transient echo-area
                // message at this reader boundary.
                this.begin_key_sequence_read(options.recording);
                this.clear_key_echo_message()?;
                return Ok(CommandKeySequenceRead::End(
                    CommandKeySequenceEnd::KeyboardMacroIteration,
                ));
            }

            // GNU command_loop_1 calls `read_key_sequence` directly, not
            // `read_key_sequence_vs`, so a rejected menu is its typed -1 result
            // rather than the quit the Lisp-facing reader converts it to.
            match this.read_echoed_key_sequence(options)? {
                KeySequenceReadOutcome::MenuRejected => Ok(CommandKeySequenceRead::End(
                    CommandKeySequenceEnd::MenuRejected,
                )),
                KeySequenceReadOutcome::KeyboardMacroIterationEnd => Ok(
                    CommandKeySequenceRead::End(CommandKeySequenceEnd::KeyboardMacroIteration),
                ),
                KeySequenceReadOutcome::InputEnd => {
                    Ok(CommandKeySequenceRead::End(CommandKeySequenceEnd::Input))
                }
                KeySequenceReadOutcome::Sequence { keys, binding } => {
                    if keys.is_empty() && binding.executed().is_nil() {
                        let end = if this.command_input_kbd_macro_iteration_is_exhausted() {
                            CommandKeySequenceEnd::KeyboardMacroIteration
                        } else {
                            CommandKeySequenceEnd::Input
                        };
                        Ok(CommandKeySequenceRead::End(end))
                    } else {
                        Ok(CommandKeySequenceRead::Command { keys, binding })
                    }
                }
            }
        })
    }

    #[doc(hidden)]
    pub fn command_input_kbd_macro_iteration_is_exhausted(&self) -> bool {
        // GNU `at_end_of_macro_p` treats Lisp-visible
        // `executing-kbd-macro == t` as an explicit early-termination request.
        //
        // Only REQUEUED events defer the boundary: GNU's mid-read check is
        // `at_end_of_macro_p () && !requeued_events_pending_p ()`
        // (keyboard.c:11204-11212), and `requeued_events_pending_p`
        // (keyboard.c:10847) covers just `unread-command-events` and the two
        // input-method queues.  Low-level special events still sitting in the
        // keyboard buffer (dbus, file-notify, selection) do NOT defer it --
        // `read_key_sequence` returns zero with the event left queued for the
        // next read.  Requiring those queues to drain pinned the boundary open
        // forever whenever a special event no read ever consumes was pending,
        // which is what stalled the helm batch sessions.
        let visible_macro_forces_end = self
            .visible_variable_value_or_nil_by_id(EXECUTING_KBD_MACRO.id())
            .is_t();
        let runtime_macro_at_end = matches!(
            self.command_loop.keyboard.kboard.executing_kbd_macro.as_ref(),
            Some(events) if self.command_loop.keyboard.kboard.kbd_macro_index >= events.len()
        );
        let macro_at_end = visible_macro_forces_end || runtime_macro_at_end;
        macro_at_end && !self.has_pending_requeued_events()
    }

    /// Note that a GUI frame's tab-bar or tool-bar changed height during
    /// redisplay, matching GNU `ignore_mouse_drag_p = true`
    /// (`src/xdisp.c:21527-21542`).
    pub fn note_gui_chrome_height_changed(&mut self) {
        self.command_loop
            .keyboard
            .kboard
            .mouse
            .suppress_drag_after_chrome_resize();
    }

    /// Reset GUI chrome-resize drag suppression at each top-level
    /// `command_loop_1` iteration, matching GNU `ignore_mouse_drag_p = false`
    /// (`src/keyboard.c:1380`).
    #[doc(hidden)]
    pub fn reset_gui_chrome_drag_suppression(&mut self) {
        self.command_loop
            .keyboard
            .kboard
            .mouse
            .reset_drag_tracking();
    }

    /// The prologue GNU `read_key_sequence` runs before it reads anything, at
    /// and after its `replay_sequence:` label (keyboard.c:11038-11054).
    ///
    /// Every key-sequence read starts here, including the zero-length read that
    /// discovers an exhausted keyboard macro, so the effects below are stated
    /// once above that dispatch rather than repeated in each branch.
    ///
    /// * `reset_key_sequence` clears the in-progress accumulator (GNU `t = 0`).
    /// * RECORDING says which of the keys recorded so far this read forgets.
    ///   A read with CONTINUE-ECHO nil forgets the command keys
    ///   (`this_command_key_count = 0; this_single_command_key_start = 0;`,
    ///   keyboard.c:11919-11923).  Otherwise a command's internal `read-key`
    ///   (subr.el), whose idle timer throws as soon as
    ///   `(this-command-keys-vector)` is non-empty (subr.el:3648-3665), would
    ///   return the invoking key at once (neomacs#187).
    /// * `last_nonmenu_event = Qnil` (keyboard.c:11054).  The variable holds the
    ///   key of the sequence CURRENTLY being read, assigned further down
    ///   (keyboard.c:11668-11673); it is not a durable record of the last key
    ///   pressed.  Lisp reads the cleared value after a keyboard macro finishes,
    ///   and code branches on its type: `imenu-choose-buffer-index`
    ///   (lisp/imenu.el:915) picks the mouse menu over the completing-read
    ///   prompt when `(listp last-nonmenu-event)`, so a leftover integer turns a
    ///   silent GNU `imenu` into a minibuffer prompt.
    #[doc(hidden)]
    pub fn begin_key_sequence_read(&mut self, recording: KeySequenceRecording) {
        self.command_loop.reset_key_sequence();
        match recording {
            KeySequenceRecording::StartOver => {
                self.restart_command_keys();
                self.restart_raw_keys();
            }
            KeySequenceRecording::ContinueCommand => self.restart_raw_keys(),
            KeySequenceRecording::WithinSequence | KeySequenceRecording::Unrecorded => {}
        }
        if recording != KeySequenceRecording::Unrecorded {
            self.command_loop.command_keys_mut().begin_sequence();
        }
        self.key_reader_scopes
            .begin_key_sequence_publication(recording, self.command_loop.command_keys().all());
        self.assign_by_id(LAST_NONMENU_EVENT.id(), Value::NIL);
    }

    /// GNU `read_char`'s step for a command key (src/keyboard.c:3363-3380):
    /// record EVENT and let the echo go on, unless the event is read again
    /// and the command has keys already.
    fn record_read_command_key(&mut self, event: Value, recording: CommandKeyRecording) {
        match recording {
            CommandKeyRecording::AppendIfEmpty if !self.command_loop.command_keys().is_empty() => {}
            CommandKeyRecording::Append | CommandKeyRecording::AppendIfEmpty => {
                self.let_key_echo_go_on(event);
                self.publish_command_key(event);
            }
        }
    }

    /// GNU `add_command_key` for the key-sequence read in progress.
    ///
    /// The command keys belong to the keyboard, so they grow by EVENT even
    /// after a nested read changed them. The invocation remembers what it
    /// published itself, so that a translation can publish it anew.
    fn publish_command_key(&mut self, event: Value) {
        self.command_loop.command_keys_mut().push(event);
        self.key_reader_scopes.record_published_command_key(event);
    }

    /// Update `last-nonmenu-event` from the in-progress key sequence according
    /// to GNU `read_key_sequence` (`src/keyboard.c:11054, 11668-11673`).
    fn sync_last_nonmenu_event(&mut self, update: LastNonmenuEventUpdate) {
        let sequence = &self.command_loop.keyboard.kboard.current_key_sequence;
        match update {
            LastNonmenuEventUpdate::OnEventEntry => {
                if let Some(last) = sequence.last_translated_key()
                    && last.origin.updates_last_nonmenu_event()
                {
                    self.record_nonmenu_input_event(last.event);
                }
            }
            LastNonmenuEventUpdate::AfterRewrite => {
                let next = sequence.last_nonmenu_event().unwrap_or(Value::NIL);
                self.record_nonmenu_input_event(next);
            }
        }
    }

    /// Enter EVENT, which `read_key_sequence` just read, into the sequence
    /// and into the raw keys (GNU `src/keyboard.c:11381-11386`), expand any
    /// imaginary mouse/bar area prefix before translation maps run
    /// (`src/keyboard.c:11403-11505`), and publish `last-nonmenu-event`
    /// (`src/keyboard.c:11668-11673`) so translation-map functions see it.
    fn enter_key_sequence_event(
        &mut self,
        event: Value,
        origin: KeyEventOrigin,
        recording: KeySequenceRecording,
    ) -> Result<(), neovm_value::error::Flow> {
        self.command_loop
            .keyboard
            .kboard
            .current_key_sequence
            .push_input_event_with_origin(event, origin);
        if recording != KeySequenceRecording::Unrecorded {
            self.mark_single_command_keys();
            // "Copy the event, in case it gets modified by side-effect by some
            // remapping function (bug#30955)."  The sequence keeps EVENT alive.
            let raw = if event.is_cons() {
                crate::emacs_core::builtins::builtin_copy_sequence_1(self, event)?
            } else {
                event
            };
            self.command_loop.keyboard.raw_keys_mut().push(raw);
        }
        let current_keys = self
            .command_loop
            .keyboard
            .kboard
            .current_key_sequence
            .translated_keys();
        if let Some(expanded) = self.expand_mouse_areas(&current_keys) {
            self.rewrite_key_sequence_translation(
                expanded,
                KeySequenceTranslationApplication::Applied,
            );
        }
        self.sync_last_nonmenu_event(LastNonmenuEventUpdate::OnEventEntry);
        Ok(())
    }

    /// The sequence being read is the last part of the command keys.
    fn mark_single_command_keys(&mut self) {
        let keyboard = &mut self.command_loop.keyboard.kboard;
        let length = keyboard.current_key_sequence.translated_events().len();
        keyboard.command_keys.sequence_has_length(length);
    }

    /// Whether `read_key_sequence` holds back the selection event EVENT
    /// until the sequence is done: unless it comes first and the caller
    /// accepts a bare selection event.
    fn key_sequence_defers_selection_event(
        &self,
        event: &Value,
        options: ReadKeySequenceOptions,
    ) -> bool {
        Self::has_switch_frame_event_kind(event, self.symbol_mode())
            && (!self
                .command_loop
                .keyboard
                .kboard
                .current_key_sequence
                .raw_events()
                .is_empty()
                || !options.can_return_switch_frame)
    }

    /// Record what a translation map made of the sequence, with the area of
    /// each new mouse event as a key before it, and update
    /// `last-nonmenu-event` when the sequence changed.
    fn publish_key_sequence_translation(
        &mut self,
        translation: &mut CurrentKeySequenceTranslation,
    ) {
        if let Some(expanded) = self.expand_mouse_areas(&translation.translated_keys) {
            translation.translated_keys = expanded;
            translation.application = KeySequenceTranslationApplication::Applied;
        }
        self.rewrite_key_sequence_translation(
            translation.translated_keys.clone(),
            translation.application,
        );
        if translation.application == KeySequenceTranslationApplication::Applied {
            self.sync_last_nonmenu_event(LastNonmenuEventUpdate::AfterRewrite);
        }
    }

    /// Rewrite the translated accumulator after a translation-map change.
    ///
    /// GNU's replay resets `this_command_key_count` to this invocation's
    /// starting count and replays the translated `keybuf`. Publication
    /// positions tracked by the scope frame preserve mouse-modifier-unstripped
    /// prefixes while discarding nested-read publication only when a
    /// translation actually rewrites the sequence.
    fn rewrite_key_sequence_translation(
        &mut self,
        keys: Vec<ProvenancedKey>,
        application: KeySequenceTranslationApplication,
    ) {
        let old_translated = self
            .command_loop
            .keyboard
            .kboard
            .current_key_sequence
            .translated_events()
            .to_vec();
        let events: Vec<Value> = keys.iter().map(|key| key.event).collect();
        if events == old_translated && application == KeySequenceTranslationApplication::NotApplied
        {
            return;
        }
        let published = self
            .key_reader_scopes
            .rewrite_published_command_keys(&old_translated, &events);
        self.command_loop
            .keyboard
            .kboard
            .current_key_sequence
            .replace_translated_keys(keys);
        if let Some(published) = published {
            self.command_loop.command_keys_mut().restore_keys(published);
            self.mark_single_command_keys();
        }
    }

    /// Take the undefined mouse event at the end of the sequence back, so that
    /// KEYS are left. GNU replays them from the first key on
    /// (src/keyboard.c:11722-11770), which leaves the raw keys alone.
    fn drop_undefined_mouse_event(&mut self, keys: Vec<ProvenancedKey>) {
        self.rewrite_key_sequence_translation(
            keys.clone(),
            KeySequenceTranslationApplication::Applied,
        );
        self.command_loop
            .keyboard
            .kboard
            .current_key_sequence
            .replace_events_with_keys(keys);
        self.sync_last_nonmenu_event(LastNonmenuEventUpdate::AfterRewrite);
    }

    /// Run `body` with a key-reader scope active.
    ///
    /// The outermost read commits its final state to `KBoard`; each nested
    /// read suspends the enclosing per-invocation reader state on entry and
    /// restores it on exit, including error, quit, and panic unwinds. This
    /// isolates the in-progress sequence accumulator from nested reads
    /// performed by timers, process filters, translation callbacks, menus, and
    /// input methods, matching GNU's `read_key_sequence` stack locals.
    ///
    /// Published keyboard state is intentionally shared across these scopes:
    /// GNU's `this_command_keys`/`raw_keybuf` and echo ownership belong to the
    /// keyboard, so a nested read's published keys stay visible on return and
    /// an ordinary message printed during the nested read keeps its
    /// `cancel_echoing` effect instead of restoring a stale prompt.
    fn with_key_reader_scope<R>(&mut self, body: impl FnOnce(&mut Self) -> R) -> R {
        let terminal_id = self.command_loop.keyboard.active_terminal_id();
        let scope = self
            .key_reader_scopes
            .enter(terminal_id, &mut self.command_loop.keyboard.kboard);
        // Catch Rust panics and re-raise them so the scope leaves exactly once
        // even when a redisplay or frontend callback panics; nested scopes
        // restore their own frames before this outer frame is popped.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(self)));
        if let Some(suspended) = self.key_reader_scopes.leave(scope) {
            self.command_loop
                .keyboard
                .restore_suspended_key_reader(suspended);
        }
        match result {
            Ok(value) => value,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    /// The Lisp-facing key-sequence read: GNU `read_key_sequence_vs`
    /// (keyboard.c:11903-11934) wrapped around the internal reader.  A read
    /// that ended with the user rejecting a mouse menu is GNU's -1 result,
    /// which `read_key_sequence_vs` surfaces to Lisp as a quit
    /// (keyboard.c:11929-11933: `Vquit_flag = Qt; maybe_quit ()`).  With
    /// `inhibit-quit` bound -- the popup modal session reads that way --
    /// `maybe_quit` declines to signal and the empty sequence returns, the
    /// same dismissal its caller already maps from a rejected menu.
    #[doc(hidden)]
    pub fn read_key_sequence_with_options(
        &mut self,
        options: ReadKeySequenceOptions,
    ) -> Result<(Vec<Value>, ReadCommandBinding), neovm_value::error::Flow> {
        self.with_key_reader_scope(|this| -> Result<_, neovm_value::error::Flow> {
            match this.read_echoed_key_sequence(options)? {
                KeySequenceReadOutcome::Sequence { keys, binding } => Ok((keys, binding)),
                KeySequenceReadOutcome::KeyboardMacroIterationEnd
                | KeySequenceReadOutcome::InputEnd => {
                    Ok((Vec::new(), ReadCommandBinding::unremapped(Value::NIL)))
                }
                KeySequenceReadOutcome::MenuRejected => {
                    // Owner-scoped write: GNU `Vquit_flag = Qt` (`keyboard.c:11929-11933`)
                    // overwrites this owner's undrained `C-g` press (preventing a
                    // spurious TTY 2nd-C-g emergency escape under `inhibit-quit`) while
                    // never touching a `ParallelActive` peer's press (#18052 r5 Finding C).
                    this.overwrite_owned_quit_flag(Value::T);
                    this.maybe_quit()?;
                    Ok((Vec::new(), ReadCommandBinding::unremapped(Value::NIL)))
                }
            }
        })
    }

    /// Returns the typed outcome of reading a key sequence (including the key
    /// events and command pair GNU's `done` label publishes: the keymaps'
    /// binding plus its one-level remapping). The command loop executes the
    /// latter and records the former, so it must not run `command-remapping`
    /// again.
    fn read_key_sequence_inner(
        &mut self,
        options: ReadKeySequenceOptions,
    ) -> Result<KeySequenceReadOutcome, neovm_value::error::Flow> {
        use super::keymap_lookup::resolve_active_key_binding;
        use crate::emacs_core::eval::keymap_lookup::{
            DefaultBindingMode, resolve_prefix_keymap_binding_in_obarray,
        };

        self.sync_keyboard_terminal_owner();
        self.begin_key_sequence_read(options.recording);

        // GNU `read_key_sequence` shows PROMPT as the start of the echo, so
        // `describe-key` asks before and while the user types the key
        // (`src/keyboard.c:10983-11005`, neomacs#187).
        if self.keyboard_input_is_interactive() {
            if let Some(prompt) = options.prompt.as_lisp_string().cloned() {
                self.start_key_echo(Some(prompt))?;
                if self.echo_keystrokes_delay().is_none() {
                    self.cancel_key_echo_state();
                }
            } else if self
                .visible_variable_value_or_nil("cursor-in-echo-area")
                .is_truthy()
                && self.echo_keystrokes_delay().is_some()
            {
                self.dash_key_echo()?;
            }
        }

        self.assign_by_id(THIS_COMMAND_KEYS_SHIFT_TRANSLATED.id(), Value::NIL);
        let mut shift_translation: Option<KeySequenceShiftTranslation> = None;
        let mut delayed_selection_event: Option<Value> = None;
        let mut saved_current_buffer: Option<neovm_edit::buffer::BufferId> = None;
        let mut replay_current_sequence = false;

        loop {
            if replay_current_sequence {
                replay_current_sequence = false;
                tracing::debug!("read_key_sequence: replaying buffered sequence");
            } else {
                // GNU `read_key_sequence` (keyboard.c:11204-11212): at the end
                // of a macro iteration with no requeued events pending, return
                // zero instead of reading.  `executing-kbd-macro` bound to t
                // is the documented "force an early exit" value
                // (macros.c:403), which is how the batch helm probes drive a
                // session to completion; without this check the reader blocks
                // on terminal input the harness never sends.  The requeued
                // events are drained first, so this fires only once the queue
                // is empty.
                if self.command_input_kbd_macro_iteration_is_exhausted() {
                    self.restore_delayed_selection_event(&mut delayed_selection_event);
                    self.restore_key_sequence_current_buffer(&mut saved_current_buffer);
                    return Ok(KeySequenceReadOutcome::KeyboardMacroIterationEnd);
                }
                let read_event = match self.read_char_event_with_timeout_for_key_sequence() {
                    Ok(Some(event)) => event,
                    Ok(None) => {
                        // GNU command_loop_2 treats EOF from command input as
                        // a nil return from command_loop_1. In a no-receiver
                        // context, looping here just retries the same EOF
                        // forever after queued events are exhausted.
                        self.restore_delayed_selection_event(&mut delayed_selection_event);
                        self.restore_key_sequence_current_buffer(&mut saved_current_buffer);
                        return Ok(KeySequenceReadOutcome::InputEnd);
                    }
                    Err(err) => {
                        self.restore_delayed_selection_event(&mut delayed_selection_event);
                        self.restore_key_sequence_current_buffer(&mut saved_current_buffer);
                        return Err(err);
                    }
                };
                let mut emacs_event = read_event.event;
                // GNU's NS_NONKEY_EVENT sets used_mouse_menu regardless of
                // the symbol it becomes (keyboard.c:4501-4505). The same
                // symbol from physical input remains an ordinary key.
                let mut event_origin = match read_event.origin {
                    ReadCharOrigin::NativeNonKey => KeyEventOrigin::NativeNonKey,
                    ReadCharOrigin::Ordinary => KeyEventOrigin::Keyboard,
                };
                // GNU read_char undoes the marker read_char_x_menu_prompt
                // puts on the tail of a selected menu event path
                // (keyboard.c:2623-2632) and keeps `used_mouse_menu` set,
                // so the re-read event leaves last-nonmenu-event on the
                // mouse event that opened the menu.
                if let Some(event) =
                    self.unwrap_disabled_menu_event(emacs_event, self.symbol_mode())
                {
                    emacs_event = event;
                    event_origin = KeyEventOrigin::MenuSelection;
                }
                self.clear_quit_flag_after_read_key_sequence_event(&emacs_event);
                if self.key_sequence_defers_selection_event(&emacs_event, options) {
                    delayed_selection_event = Some(emacs_event);
                    tracing::debug!("read_key_sequence: deferring selection event");
                    continue;
                }

                // GNU records the original input before invoking Quail.
                // Its no-record rereads must still enter key lookup, but must
                // not duplicate recent-keys or the macro being defined.
                match read_event.input_history {
                    InputHistoryRecording::BeforeInputMethod => {
                        self.record_input_event_history(emacs_event);
                    }
                    InputHistoryRecording::AfterInputMethod
                    | InputHistoryRecording::AlreadyRecorded => {}
                }

                // Keyboard audit Finding 10: input-method-function.
                // GNU `keyboard.c:3237-3311` applies the input method only to
                // the first printable character in a key sequence, replaces
                // that current event with the returned car, and queues the
                // returned cdr in `unread-post-input-method-events`.  Events
                // read from that post-input-method queue explicitly bypass
                // this call on their second pass.
                if read_event.allow_input_method
                    && self
                        .command_loop
                        .keyboard
                        .kboard
                        .current_key_sequence
                        .raw_events()
                        .is_empty()
                {
                    match self.maybe_apply_input_method_function(emacs_event)? {
                        InputMethodEvent::NotApplied => {}
                        InputMethodEvent::Consumed => {
                            replay_current_sequence = false;
                            shift_translation = None;
                            continue;
                        }
                        InputMethodEvent::Translated(event) => {
                            emacs_event = event;
                        }
                    }
                }

                // GNU `read_char` handles a help character before
                // `read_key_sequence` sees it (src/keyboard.c:3385-3420): it is
                // `last-input-event` while `help-form-show` runs, and the event
                // a nested `read_char` reads after the help takes its place.
                // That read has already applied the input method, recorded
                // the event and published its command key under GNU's
                // `add_command_key` rule, and handled a further help
                // character while this help was still shown.
                // `read_key_sequence` then defers a selection event, as it
                // does after any `read_char`.
                let input_history = if self.help_form_takes_event(&emacs_event) {
                    self.record_key_sequence_last_input_event(
                        emacs_event,
                        read_event.input_history,
                    );
                    let keys_local_start = self.command_loop.keyboard.command_key_mark();
                    match self.read_char_help_form(emacs_event) {
                        Ok(event) => emacs_event = event,
                        Err(err) => {
                            self.restore_delayed_selection_event(&mut delayed_selection_event);
                            self.restore_key_sequence_current_buffer(&mut saved_current_buffer);
                            return Err(err);
                        }
                    }
                    // GNU's `Vquit_flag = Qnil` after `read_char` returns
                    // (src/keyboard.c:11349) applies to the event read in the
                    // help character's place.
                    self.clear_quit_flag_after_read_key_sequence_event(&emacs_event);
                    if self.key_sequence_defers_selection_event(&emacs_event, options) {
                        // GNU `goto replay_key` drops the command keys the
                        // nested `read_char` published for it.
                        self.command_loop
                            .keyboard
                            .rewind_command_keys(keys_local_start);
                        delayed_selection_event = Some(emacs_event);
                        tracing::debug!("read_key_sequence: deferring selection event after help");
                        continue;
                    }
                    if self
                        .command_loop
                        .keyboard
                        .recorded_command_keys_since(keys_local_start)
                    {
                        self.key_reader_scopes
                            .record_published_command_key(emacs_event);
                    }
                    InputHistoryRecording::AlreadyRecorded
                } else {
                    if options.recording != KeySequenceRecording::Unrecorded {
                        self.record_read_command_key(emacs_event, read_event.command_key_recording);
                    }
                    read_event.input_history
                };

                // Timers/process filters can display another buffer during
                // the input wait while restoring the previously current one.
                // GNU reconciles it at the first event, before consulting maps
                // (keyboard.c, `if (NILP (first_event))`). Do not do this for
                // Lisp-facing reads or after a mouse event selected its buffer.
                if options.buffer_selection == KeySequenceBufferSelection::SelectedWindow
                    && self
                        .command_loop
                        .keyboard
                        .kboard
                        .current_key_sequence
                        .raw_events()
                        .is_empty()
                {
                    self.sync_current_buffer_to_selected_window();
                }
                if let Err(err) =
                    self.enter_key_sequence_event(emacs_event, event_origin, options.recording)
                {
                    self.restore_delayed_selection_event(&mut delayed_selection_event);
                    self.restore_key_sequence_current_buffer(&mut saved_current_buffer);
                    return Err(err);
                }

                self.record_key_sequence_last_input_event(emacs_event, input_history);

                tracing::debug!(
                    "read_key_sequence: event={} starting translation",
                    crate::emacs_core::print::diagnostic_value(&emacs_event)
                );
            }

            let mut translated_keys = self
                .command_loop
                .keyboard
                .kboard
                .current_key_sequence
                .translated_keys();

            let mut input_decode_translation = match self.apply_translation_map_to_events(
                self.command_loop.keyboard.input_decode_map(),
                translated_keys,
                options.prompt,
            ) {
                Ok(translation) => translation,
                Err(err) => {
                    self.restore_delayed_selection_event(&mut delayed_selection_event);
                    return Err(err);
                }
            };
            self.publish_key_sequence_translation(&mut input_decode_translation);
            translated_keys = input_decode_translation.translated_keys;
            let mut translated_events: Vec<Value> =
                translated_keys.iter().map(|key| key.event).collect();
            if let Err(err) =
                self.enter_clicked_buffer(&translated_events, &mut saved_current_buffer)
            {
                self.restore_delayed_selection_event(&mut delayed_selection_event);
                self.restore_key_sequence_current_buffer(&mut saved_current_buffer);
                return Err(err);
            }

            let lookup_position =
                Self::key_sequence_lookup_position(&translated_events, self.symbol_mode());
            let pre_function_key_resolution = match resolve_active_key_binding(
                self,
                &translated_events,
                DefaultBindingMode::Accept,
                false,
                lookup_position.as_ref(),
            ) {
                Ok(resolved) => resolved,
                Err(err) => {
                    self.restore_delayed_selection_event(&mut delayed_selection_event);
                    self.restore_key_sequence_current_buffer(&mut saved_current_buffer);
                    return Err(err);
                }
            };
            let pre_function_key_binding = pre_function_key_resolution.binding;
            let pre_function_key_undefined = pre_function_key_resolution.lookup.is_nil()
                || self
                    .symbol_mode()
                    .unwrap(pre_function_key_resolution.lookup)
                    == Value::symbol(&UNDEFINED_SYMBOL)
                || pre_function_key_binding.is_nil()
                || self.symbol_mode().unwrap(pre_function_key_binding)
                    == Value::symbol(&UNDEFINED_SYMBOL);
            let pre_function_key_is_prefix = resolve_prefix_keymap_binding_in_obarray(
                &self.obarray,
                &pre_function_key_resolution.lookup,
                self.symbol_mode(),
            )
            .is_some();
            let mut command_binding_resolution =
                CommandBindingResolution::Current(pre_function_key_resolution);

            let mut has_pending_translation_prefix =
                input_decode_translation.has_pending_translation_prefix;
            if pre_function_key_undefined || pre_function_key_is_prefix {
                let mut function_key_translation = match self.apply_translation_map_to_events(
                    self.command_loop.keyboard.local_function_key_map(),
                    translated_keys,
                    options.prompt,
                ) {
                    Ok(translation) => translation,
                    Err(err) => {
                        self.restore_delayed_selection_event(&mut delayed_selection_event);
                        return Err(err);
                    }
                };
                self.publish_key_sequence_translation(&mut function_key_translation);
                translated_keys = function_key_translation.translated_keys;
                has_pending_translation_prefix |=
                    function_key_translation.has_pending_translation_prefix;
                command_binding_resolution
                    .invalidate_if_applied(function_key_translation.application);
            }

            let mut key_translation = match self.apply_translation_map_to_events(
                self.eval_symbol_by_id(KEY_TRANSLATION_MAP.id())
                    .unwrap_or(Value::NIL),
                translated_keys,
                options.prompt,
            ) {
                Ok(translation) => translation,
                Err(err) => {
                    self.restore_delayed_selection_event(&mut delayed_selection_event);
                    return Err(err);
                }
            };
            self.publish_key_sequence_translation(&mut key_translation);
            translated_keys = key_translation.translated_keys;
            translated_events = translated_keys.iter().map(|key| key.event).collect();
            has_pending_translation_prefix |= key_translation.has_pending_translation_prefix;
            command_binding_resolution.invalidate_if_applied(key_translation.application);

            match self.enter_clicked_buffer(&translated_events, &mut saved_current_buffer) {
                Ok(ClickedBuffer::Entered) => command_binding_resolution.invalidate(),
                Ok(ClickedBuffer::Unchanged) => {}
                Err(err) => {
                    self.restore_delayed_selection_event(&mut delayed_selection_event);
                    self.restore_key_sequence_current_buffer(&mut saved_current_buffer);
                    return Err(err);
                }
            }
            let lookup_position =
                Self::key_sequence_lookup_position(&translated_events, self.symbol_mode());

            tracing::debug!(
                "read_key_sequence: looking up binding for {}",
                crate::emacs_core::print::diagnostic_values(&translated_events)
            );
            let mut resolved = match command_binding_resolution {
                CommandBindingResolution::Current(resolved) => resolved,
                CommandBindingResolution::Stale => {
                    match resolve_active_key_binding(
                        self,
                        &translated_events,
                        DefaultBindingMode::Accept,
                        false,
                        lookup_position.as_ref(),
                    ) {
                        Ok(resolved) => resolved,
                        Err(err) => {
                            self.restore_delayed_selection_event(&mut delayed_selection_event);
                            self.restore_key_sequence_current_buffer(&mut saved_current_buffer);
                            return Err(err);
                        }
                    }
                }
            };
            let mut binding = ReadCommandBinding::from_resolution(resolved);
            let mut lookup_is_undefined = resolved.lookup.is_nil()
                || self.symbol_mode().unwrap(resolved.lookup) == Value::symbol(&UNDEFINED_SYMBOL);
            let mut binding_is_undefined = binding.executed().is_nil()
                || self.symbol_mode().unwrap(binding.executed())
                    == Value::symbol(&UNDEFINED_SYMBOL);
            let mut sequence_is_undefined = lookup_is_undefined || binding_is_undefined;
            tracing::debug!(
                "read_key_sequence: binding={}",
                crate::emacs_core::print::diagnostic_value(&binding.executed())
            );

            if sequence_is_undefined {
                if has_pending_translation_prefix {
                    tracing::debug!(
                        "read_key_sequence: continuing because translation suffix is still a prefix"
                    );
                    continue;
                }
                if let Some(fallback) = self.resolve_undefined_mouse_sequence_fallback(
                    &translated_keys,
                    lookup_position.as_ref(),
                )? {
                    match fallback {
                        UndefinedMouseSequenceFallback::Rewrite {
                            keys,
                            resolved: rewritten_resolution,
                        } => {
                            let events: Vec<Value> = keys.iter().map(|key| key.event).collect();
                            tracing::debug!(
                                "read_key_sequence: simplifying undefined mouse event to {}",
                                crate::emacs_core::print::diagnostic_values(&events)
                            );
                            self.command_loop
                                .keyboard
                                .rewrite_key_sequence_mouse_fallback(keys);
                            // GNU `keyboard.c:11654-11673` stores the
                            // simplified mouse event in `keybuf` and
                            // `last_nonmenu_event` while keeping the
                            // unstripped event in `this_command_keys`.
                            self.sync_last_nonmenu_event(LastNonmenuEventUpdate::AfterRewrite);
                            resolved = rewritten_resolution;
                            binding = ReadCommandBinding::from_resolution(resolved);
                            lookup_is_undefined = resolved.lookup.is_nil()
                                || self.symbol_mode().unwrap(resolved.lookup)
                                    == Value::symbol(&UNDEFINED_SYMBOL);
                            binding_is_undefined = binding.executed().is_nil()
                                || self.symbol_mode().unwrap(binding.executed())
                                    == Value::symbol(&UNDEFINED_SYMBOL);
                            sequence_is_undefined = lookup_is_undefined || binding_is_undefined;
                        }
                        UndefinedMouseSequenceFallback::Drop { retained_keys } => {
                            let retained_events: Vec<Value> =
                                retained_keys.iter().map(|key| key.event).collect();
                            tracing::debug!(
                                "read_key_sequence: dropping undefined mouse event and retaining {}",
                                crate::emacs_core::print::diagnostic_values(&retained_events)
                            );
                            self.drop_undefined_mouse_event(retained_keys);
                            shift_translation = None;
                            continue;
                        }
                    }
                }
                if sequence_is_undefined {
                    // GNU `keyboard.c:11799-11812` dispatches
                    // `prefix-help-command` only after normal keymap
                    // lookup fails.  This matters for `C-h C-h`: the
                    // second `C-h` is a real `help-map` binding for
                    // `help-for-help`, not generic prefix help.
                    if self
                        .command_loop
                        .keyboard
                        .kboard
                        .current_key_sequence
                        .raw_events()
                        .len()
                        > 1
                        && let Some(last_raw) = self
                            .command_loop
                            .keyboard
                            .kboard
                            .current_key_sequence
                            .raw_events()
                            .last()
                            .copied()
                        && self.event_matches_help_char(&last_raw)
                    {
                        // GNU keyboard.c::read_key_sequence selects the help
                        // command without executing it. Preserve the complete
                        // sequence: describe-prefix-bindings removes the final
                        // help event itself, and command_loop_1 owns dispatch
                        // and its pre/post-command hooks. An empty sequence is
                        // reserved for end of input, never a handled command.
                        // The `done` label remaps this command like any other
                        // read_key_sequence_cmd (keyboard.c:11863-11868).
                        let help_command = self
                            .eval_symbol_by_id(PREFIX_HELP_COMMAND.id())
                            .unwrap_or(Value::NIL);
                        let help_remap = super::keymap_lookup::command_remapping_in_active_maps(
                            &*self,
                            help_command,
                        )?;
                        binding = ReadCommandBinding::remapped(help_command, help_remap);
                        self.finalize_shift_translated_key_sequence(
                            sequence_is_undefined,
                            options,
                            shift_translation.take(),
                        );
                        self.restore_delayed_selection_event(&mut delayed_selection_event);
                        self.restore_key_sequence_current_buffer(&mut saved_current_buffer);
                        let (translated, _) = self.command_loop.keyboard.key_sequence_snapshot();
                        return Ok(KeySequenceReadOutcome::Sequence {
                            keys: translated,
                            binding,
                        });
                    }
                    if self.translate_upper_case_key_bindings_enabled()
                        && let Some(applied_shift_translation) =
                            self.apply_shift_translation_to_current_key_sequence()
                    {
                        shift_translation = Some(applied_shift_translation);
                        replay_current_sequence = true;
                        tracing::debug!(
                            "read_key_sequence: replaying after shift/downcase translation"
                        );
                        continue;
                    }
                    self.finalize_shift_translated_key_sequence(
                        sequence_is_undefined,
                        options,
                        shift_translation.take(),
                    );
                    self.restore_delayed_selection_event(&mut delayed_selection_event);
                    self.restore_key_sequence_current_buffer(&mut saved_current_buffer);
                    let (translated, _) = self.command_loop.keyboard.key_sequence_snapshot();
                    return Ok(KeySequenceReadOutcome::Sequence {
                        keys: translated,
                        binding,
                    });
                }
            }

            let prefix_keymap = resolve_prefix_keymap_binding_in_obarray(
                &self.obarray,
                &resolved.lookup,
                self.symbol_mode(),
            );

            if let Some(prefix_keymap) = prefix_keymap {
                // The read that produces the next event of this sequence is
                // GNU `read_char (commandflag, current_binding,
                // last_nonmenu_event, ...)` (keyboard.c:11221-11224), and its
                // `read_char_x_menu_prompt` branch (call site
                // keyboard.c:2909-2925, body :10094-10152) pops a mouse menu
                // INSTEAD of waiting for the next key when the pending lookup
                // map is a keymap and the previous event was a positional
                // event.  The DOWN click therefore opens the menu at the
                // pointer, and the selection becomes the next event of THIS
                // key sequence: `[down-mouse-3 choose]` dispatches the
                // command bound under the menu keymap.  Without it, the down
                // event only selects the keymap and the following mouse-3
                // release reads as an unbound key -- the M-CTXMENU report.
                //
                // An echo shows the translated keys, not the bytes that a
                // terminal sent for them.
                self.update_key_echo()?;
                self.echo_keys_before_mouse_menu()?;
                match self.read_char_x_menu_prompt(prefix_keymap)? {
                    // GNU: the user rejected the menu, so `read_char` returns
                    // Qt and `read_key_sequence` returns -1
                    // (keyboard.c:11297-11302) -- no command runs and the
                    // command loop reads a fresh sequence.
                    MouseMenuPrompt::Rejected => {
                        self.restore_delayed_selection_event(&mut delayed_selection_event);
                        self.restore_key_sequence_current_buffer(&mut saved_current_buffer);
                        return Ok(KeySequenceReadOutcome::MenuRejected);
                    }
                    // GNU: `read_char` returns the selected event; back in
                    // `read_key_sequence` it lands in `keybuf[t++] = key`
                    // (keyboard.c:11663) with the record_menu_key bookkeeping
                    // already done by the prompt (keyboard.c:3432-3446).  The
                    // popup's own nested read is scoped, so the outer in-progress
                    // sequence is already restored; append the selection and
                    // replay the iteration to run the translation and lookup
                    // passes over the completed sequence without reading
                    // another event.
                    MouseMenuPrompt::Selected(selection) => {
                        self.enter_key_sequence_event(
                            selection,
                            KeyEventOrigin::MenuSelection,
                            options.recording,
                        )?;
                        replay_current_sequence = true;
                    }
                    // The nil key goes through the lookup of the next
                    // iteration, which finds the sequence undefined. It is a
                    // raw key but no command key: GNU `read_char` leaves
                    // before `add_command_key` (src/keyboard.c:2921-2931).
                    MouseMenuPrompt::MenusOff => {
                        self.enter_key_sequence_event(
                            Value::NIL,
                            KeyEventOrigin::Keyboard,
                            options.recording,
                        )?;
                        replay_current_sequence = true;
                    }
                    // The nested popup never ran, so the accumulator is
                    // untouched.
                    MouseMenuPrompt::NotApplicable => {}
                }
                // GNU doesn't publish a prefix merely because lookup found a
                // prefix map.  The following unbounded `read_char` owns the
                // delay: it waits `echo-keystrokes`, verifies that no input or
                // pre-existing echo-area message intervened, and only then
                // calls `echo_now` (keyboard.c:2850-2892).  Keeping that
                // transition solely in `delayed_key_echo_deadline` prevents
                // fast sequences and a pending startup message from flashing
                // an eager `C-x- (C-h for help)` prompt.
                continue;
            }

            self.finalize_shift_translated_key_sequence(
                sequence_is_undefined,
                options,
                shift_translation.take(),
            );
            self.restore_delayed_selection_event(&mut delayed_selection_event);
            self.restore_key_sequence_current_buffer(&mut saved_current_buffer);
            let (translated, _) = self.command_loop.keyboard.key_sequence_snapshot();
            return Ok(KeySequenceReadOutcome::Sequence {
                keys: translated,
                binding,
            });
        }
    }

    /// Read a single input event, blocking if necessary.
    ///
    /// Mirrors GNU Emacs `read_char()` (keyboard.c:2489).
    /// This is THE blocking point in the command loop.
    /// Before blocking, triggers redisplay.
    /// Move the motion events already waiting on the host input (and their
    /// `PresentedRegion` observations) into the pending queue, stopping after
    /// the first other event, which is queued behind them.
    fn pull_ready_motion_into_pending_queue(&mut self) {
        let Some(rx) = self.host_input_receiver() else {
            return;
        };
        loop {
            match rx.try_recv() {
                Ok(event) => {
                    let motion = matches!(
                        event,
                        InputEvent::MouseMove { .. } | InputEvent::PresentedRegion { .. }
                    );
                    self.push_staged_host_input_event(event);
                    if !motion {
                        return;
                    }
                }
                Err(crossbeam_channel::TryRecvError::Empty) => return,
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    self.handle_display_terminal_disconnect();
                    return;
                }
            }
        }
    }

    #[doc(hidden)]
    pub fn drain_ready_input_event_for_read_char(
        &mut self,
        idle_policy: IdleTransitionPolicy,
    ) -> Result<Option<InputEvent>, neovm_value::error::Flow> {
        let mut motion_coalesced = false;
        loop {
            self.try_service_leading_internal_frontend_events()?;
            self.stage_pending_thread_events()?;
            if let Some(event) = self.command_loop.keyboard.take_released_locked_out_input() {
                idle_policy.stop_idle(self);
                return Ok(Some(event));
            }
            if let Some(event) = self
                .command_loop
                .keyboard
                .pending_input_events
                .pop_visible_front()
            {
                let Some(event) = self.refuse_locked_out_input(event)? else {
                    continue;
                };
                if !motion_coalesced
                    && matches!(event, InputEvent::MouseMove { .. })
                    && self.command_loop.keyboard.pending_input_events.is_empty()
                {
                    // GNU keeps motion in one `mouse_moved` flag, so a burst
                    // that arrived while Lisp was busy is read as its latest
                    // position (keyboard.c, xterm.c x_note_mouse_movement).
                    // Pull only the motion that is already waiting, with its
                    // paired observations; the queue's push_back keeps the
                    // latest. The first other event stops the pull and stays
                    // queued after it, so nothing is reordered.
                    motion_coalesced = true;
                    self.command_loop
                        .keyboard
                        .pending_input_events
                        .push_back(event);
                    self.pull_ready_motion_into_pending_queue();
                    continue;
                }
                idle_policy.stop_idle(self);
                return Ok(Some(event));
            }

            let Some(rx) = self.host_input_receiver() else {
                return Ok(None);
            };
            match rx.try_recv() {
                Ok(event) => self.push_staged_host_input_event(event),
                Err(crossbeam_channel::TryRecvError::Empty) => return Ok(None),
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    self.handle_display_terminal_disconnect();
                    return Ok(None);
                }
            }
        }
    }

    /// GNU `read_event_from_main_queue` (`src/keyboard.c:2350-2385`): typed
    /// input from another keyboard while input is locked to the current one
    /// waits on its own keyboard's queue, and a character or mouse click
    /// says why nothing happens.  Returns the event when it may be read now.
    fn refuse_locked_out_input(
        &mut self,
        event: InputEvent,
    ) -> Result<Option<InputEvent>, neovm_value::error::Flow> {
        let Some(input) = event.lockable_input() else {
            return Ok(Some(event));
        };
        let Some((frame, kb)) = self.input_source_owner(input.source) else {
            return Ok(Some(event));
        };
        if self.input_lock_admits(kb) {
            return Ok(Some(event));
        }
        let quit_char = self.quit_requested.quit_char();
        let replaces_queue = event.is_quit_input(quit_char);
        // The event leaves the main queue here, as GNU's leaves `kbd_buffer`:
        // its delivery receipts are settled now, and replay routes it afresh.
        let mut event = event;
        let event = loop {
            event = match event {
                InputEvent::Tracked { receipt, event } => {
                    self.input_progress.consumed(receipt);
                    *event
                }
                InputEvent::Observed { token, event } => {
                    neomacs_display_protocol::input_latency::consumed(token);
                    *event
                }
                InputEvent::FrameSwitchDeferred(event) => *event,
                other => break other,
            };
        };
        let event = if replaces_queue {
            event.from_last_quit_char(quit_char)
        } else {
            event
        };
        self.command_loop.keyboard.defer_locked_out_input(
            kb.terminal().get(),
            event,
            replaces_queue,
        );
        // GNU deposits a quit character on its keyboard at store time,
        // before `read_event_from_main_queue` could announce it.
        match (input.notice, frame) {
            (LockedOutNotice::Announce, Some(frame)) if !replaces_queue => {
                self.run_main_lisp_in_read_char(|ctx| {
                    ctx.message_on_frame(
                        frame,
                        Value::string(
                            "Frame is locked; see `multiple-terminals-merge-keyboards' variable",
                        ),
                    )
                })?;
            }
            (LockedOutNotice::Announce, _) | (LockedOutNotice::Silent, _) => {}
        }
        Ok(None)
    }

    #[doc(hidden)]
    pub fn pop_lisp_event_queue_unrecorded(&mut self, symbol: &WellKnown) -> Option<Value> {
        let symbol = symbol.id();
        let current = self.eval_symbol_by_id(symbol).unwrap_or(Value::NIL);
        if !current.is_cons() {
            return None;
        }

        let mut head = current.cons_car();
        self.assign_by_id(symbol, current.cons_cdr());

        // GNU read_char undoes the x-popup-menu one-element event wrapping
        // when reading the input-method queues.
        if head.is_cons() && head.cons_cdr().is_nil() {
            let car = head.cons_car();
            if car.as_fixnum().is_some() || car.is_symbol(self.symbol_mode()) {
                head = car;
            }
        }
        Some(head)
    }

    #[doc(hidden)]
    pub fn pop_unread_post_input_method_event_unrecorded(&mut self) -> Option<Value> {
        self.pop_lisp_event_queue_unrecorded(&UNREAD_POST_INPUT_METHOD_EVENTS)
    }

    #[doc(hidden)]
    pub fn pop_unread_input_method_event_unrecorded(&mut self) -> Option<Value> {
        self.pop_lisp_event_queue_unrecorded(&UNREAD_INPUT_METHOD_EVENTS)
    }

    #[doc(hidden)]
    fn pop_queued_read_char_event(
        &mut self,
        idle_policy: IdleTransitionPolicy,
        policy: QueuedEventPopPolicy,
        arrival: UnreadEventArrival,
    ) -> Result<QueuedReadCharEvent, neovm_value::error::Flow> {
        use crate::emacs_core::eval::data::command_loop::QueuedUnreadEventPriority;

        if let Some(event) = self.pop_unread_post_input_method_event_unrecorded() {
            return Ok(QueuedReadCharEvent::Event(
                ReadCharEvent::post_input_method(event),
            ));
        }
        if let Some(event) = self.take_unread_command_event() {
            return Ok(QueuedReadCharEvent::Event(ReadCharEvent::unread_command(
                event, arrival,
            )));
        }
        if let Some(event) = self.pop_unread_input_method_event_unrecorded() {
            return Ok(QueuedReadCharEvent::Event(
                ReadCharEvent::reread_input_method_candidate(event),
            ));
        }
        if let Some(event) = self.command_loop.keyboard.take_unread_selection_event() {
            return Ok(QueuedReadCharEvent::Event(
                ReadCharEvent::fresh_input_method_candidate(event),
            ));
        }

        if let Some(next_event) = self.command_loop.keyboard.peek_next_unread_event() {
            let priority = KeyboardRuntime::classify_unread_event(next_event, self.symbol_mode());
            if policy == QueuedEventPopPolicy::ForegroundOnly
                && priority == QueuedUnreadEventPriority::BackgroundSpecial
            {
                return Ok(QueuedReadCharEvent::None);
            }
            if let Some(event) = self.command_loop.keyboard.pop_unread_event() {
                if self.handle_help_echo_event(event, idle_policy)? {
                    return Ok(QueuedReadCharEvent::HandledInternally(priority));
                }
                if self.execute_special_event_if_bound(event)? {
                    return Ok(QueuedReadCharEvent::HandledInternally(priority));
                }
                return Ok(QueuedReadCharEvent::Event(
                    ReadCharEvent::fresh_input_method_candidate(event),
                ));
            }
        }

        if let Some(event) = self.command_loop.keyboard.next_executing_kbd_macro_event() {
            self.assign(
                "executing-kbd-macro-index",
                Value::fixnum(self.command_loop.keyboard.kboard.kbd_macro_index as i64),
            );
            return Ok(QueuedReadCharEvent::Event(
                ReadCharEvent::fresh_input_method_candidate(event),
            ));
        }

        Ok(QueuedReadCharEvent::None)
    }

    #[doc(hidden)]
    pub fn handle_display_terminal_disconnect(&mut self) {
        self.retract_host_input();
        let _ = self.delete_input_terminal_noelisp(
            crate::emacs_core::eval::protocol::tty_host::TERMINAL_ID,
        );
    }

    /// Translate a freshly read character event through
    /// `keyboard-translate-table`.
    ///
    /// Mirrors GNU `read_char' (src/keyboard.c:3142-3176), the "Handle things
    /// that only apply to characters" block: a fixnum event is looked up in
    /// the table when the index is in range (any character for a char-table,
    /// below the length for a string or vector), and a non-nil entry replaces
    /// the event. GNU applies this only to events that just came out of
    /// `kbd_buffer_get_event', not to rereads from `unread-command-events' or
    /// a keyboard macro, which jump past this block to `reread_for_input_method'
    /// (src/keyboard.c:3252) -- so this runs at the host-input conversion sites
    /// only.
    ///
    /// This is what makes `normal-erase-is-backspace-mode' work on a ^H-erase
    /// terminal: it `key-translate's C-h to DEL (lisp/simple.el:11178), so the
    /// 0x08 the Backspace key sends must arrive at the key-sequence layer as
    /// 127 (DIVERGENCES.md entry 67).
    #[doc(hidden)]
    pub fn translate_fresh_character_event(&mut self, event: Value) -> Value {
        if event.as_fixnum().is_none() {
            return event;
        }
        // `KVAR (current_kboard, Vkeyboard_translate_table)`
        // (`src/keyboard.c:3149-3159`).
        let table = self
            .kvar(
                self.current_kboard(),
                neovm_value::forward::KeyboardVariable::KeyboardTranslateTable,
            )
            .unwrap_or(Value::NIL);
        let indexable = match table.kind() {
            // A char-table is indexed by any character; GNU's guard is
            // CHARACTERP, so modifier-bearing events (meta bit set) fall
            // through untranslated.
            ValueKind::Veclike(VecLikeType::CharTable) => event.is_char(),
            // GNU also accepts a string or vector table, bounded by its
            // length -- `aref' reports that bound by signalling, and an
            // out-of-range event stays untranslated either way.
            ValueKind::Veclike(VecLikeType::Vector) | ValueKind::String => true,
            _ => false,
        };
        if !indexable {
            return event;
        }
        match crate::emacs_core::builtins::collections::builtin_aref_2(self, table, event) {
            // nil in keyboard-translate-table means no translation.
            Ok(translated) if !translated.is_nil() => translated,
            _ => event,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn handle_read_char_input_event(
        &mut self,
        event: InputEvent,
        tty_input_decoding: TtyInputDecoding,
    ) -> Result<Option<Value>, neovm_value::error::Flow> {
        self.handle_read_char_input_event_with_idle_policy(
            event,
            tty_input_decoding,
            IdleTransitionPolicy::Manage,
        )
    }

    #[doc(hidden)]
    pub fn handle_read_char_input_event_with_idle_policy(
        &mut self,
        event: InputEvent,
        tty_input_decoding: TtyInputDecoding,
        idle_policy: IdleTransitionPolicy,
    ) -> Result<Option<Value>, neovm_value::error::Flow> {
        self.read_char_input_outcome(event, tty_input_decoding, idle_policy)
            .map(ReadCharInputOutcome::into_event)
    }

    fn read_char_input_outcome(
        &mut self,
        event: InputEvent,
        tty_input_decoding: TtyInputDecoding,
        idle_policy: IdleTransitionPolicy,
    ) -> Result<ReadCharInputOutcome, neovm_value::error::Flow> {
        self.handle_read_char_input_event_routed(event, tty_input_decoding, idle_policy, false)
    }

    /// Read a drop of PAYLOAD, the URLs or the text that was dropped.
    fn read_drop_event(
        &mut self,
        payload: Vec<String>,
        x: f32,
        y: f32,
        target_frame_id: u64,
        time: EventTime,
    ) -> Result<ReadCharInputOutcome, neovm_value::error::Flow> {
        if payload.is_empty() {
            return Ok(ReadCharInputOutcome::Consumed);
        }
        // GNU `make_lispy_event` (`src/keyboard.c:7203-7225`,
        // `DRAG_N_DROP_EVENT`) ignores drops on deleted frames and
        // builds `(drag-n-drop POSITION PAYLOAD)`.
        let Some(frame_id) = self.event_frame_id(target_frame_id) else {
            return Ok(ReadCharInputOutcome::Consumed);
        };
        if self.frames.get(frame_id).is_none() {
            return Ok(ReadCharInputOutcome::Consumed);
        }
        self.clear_current_message_for_keyboard_input()?;
        let position = Self::make_mouse_position(x, y, frame_id.0, time, self);
        let payload = Value::list(payload.into_iter().map(Value::string).collect());
        let event = Value::list(vec![Value::symbol("drag-n-drop"), position, payload]);
        if self.execute_special_event_if_bound(event)? {
            return Ok(ReadCharInputOutcome::Consumed);
        }
        Ok(ReadCharInputOutcome::Event(event))
    }

    fn handle_read_char_input_event_routed(
        &mut self,
        event: InputEvent,
        tty_input_decoding: TtyInputDecoding,
        idle_policy: IdleTransitionPolicy,
        frame_already_routed: bool,
    ) -> Result<ReadCharInputOutcome, neovm_value::error::Flow> {
        if super::frontend_events::interrupts(&event)
            && crate::emacs_core::eval::input_hooks::interrupt_for_input_event_if_requested(
                self,
                event.clone(),
            )?
        {
            return Ok(ReadCharInputOutcome::Consumed);
        }

        match event {
            InputEvent::Tracked { receipt, event } => {
                self.input_progress.consumed(receipt);
                self.handle_read_char_input_event_routed(
                    *event,
                    tty_input_decoding,
                    idle_policy,
                    frame_already_routed,
                )
            }
            InputEvent::Observed { token, event } => {
                neomacs_display_protocol::input_latency::consumed(token);
                self.handle_read_char_input_event_routed(
                    *event,
                    tty_input_decoding,
                    idle_policy,
                    frame_already_routed,
                )
            }
            InputEvent::FrameSwitchDeferred(event) => self.handle_read_char_input_event_routed(
                *event,
                tty_input_decoding,
                idle_policy,
                true,
            ),
            InputEvent::RawTtyBytes { bytes, target } => {
                self.route_tty_keyboard_input(target);
                // GNU stores each TTY byte as its own keyboard event
                // (tty_read_avail_input). A switch-frame raised here belongs
                // to the first byte; later bytes recheck their source frame
                // against the selection when they are read.
                let first_byte_deferred = self.command_loop.keyboard.has_unread_selection_event();
                for (index, byte) in bytes.into_iter().enumerate().rev() {
                    let event = InputEvent::TtyByte { byte, target };
                    self.command_loop.keyboard.pending_input_events.push_front(
                        if index == 0 && first_byte_deferred {
                            InputEvent::FrameSwitchDeferred(Box::new(event))
                        } else {
                            event
                        },
                    );
                }
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::TtyByte { byte, target } => {
                if frame_already_routed {
                    self.select_tty_keyboard_input_kboard(target);
                } else {
                    self.route_tty_keyboard_input(target);
                }
                match tty_input_decoding {
                    TtyInputDecoding::RawBytes => {
                        if self.command_loop.keyboard.has_unread_selection_event() {
                            // switch-frame is read first; the byte stays
                            // queued, untranslated and unrecorded.
                            self.command_loop.keyboard.pending_input_events.push_front(
                                InputEvent::FrameSwitchDeferred(Box::new(InputEvent::TtyByte {
                                    byte,
                                    target,
                                })),
                            );
                            return Ok(ReadCharInputOutcome::Consumed);
                        }
                        self.clear_current_message_for_keyboard_input()?;
                        let raw_event = Value::fixnum(i64::from(byte));
                        if self.event_is_quit_char(&raw_event) {
                            self.request_quit_from_keyboard_input();
                        }
                        let emacs_event = self.translate_fresh_character_event(raw_event);
                        self.store_kbd_macro_char(emacs_event);
                        Ok(ReadCharInputOutcome::Event(emacs_event))
                    }
                    TtyInputDecoding::KeyboardCodingSystem => {
                        let coding_system = neovm_value::intern::resolve_sym(
                            self.coding_systems.keyboard_coding_sym(),
                        )
                        .to_owned();
                        let eol_conversion = self.eol_conversion();
                        let characters = self.command_loop.keyboard.kboard.tty_input_decoder.push(
                            &[byte],
                            &coding_system,
                            eol_conversion,
                        );
                        let frame_switch_deferred = frame_already_routed
                            || self.command_loop.keyboard.has_unread_selection_event();
                        for character in characters.into_iter().rev() {
                            let event = InputEvent::TtyCharacter { character, target };
                            self.command_loop.keyboard.pending_input_events.push_front(
                                if frame_switch_deferred {
                                    InputEvent::FrameSwitchDeferred(Box::new(event))
                                } else {
                                    event
                                },
                            );
                        }
                        Ok(ReadCharInputOutcome::Consumed)
                    }
                }
            }
            InputEvent::TtyCharacter { character, target } => {
                if frame_already_routed {
                    self.select_tty_keyboard_input_kboard(target);
                } else {
                    self.route_tty_keyboard_input(target);
                }
                if self.command_loop.keyboard.has_unread_selection_event() {
                    self.command_loop.keyboard.pending_input_events.push_front(
                        InputEvent::FrameSwitchDeferred(Box::new(InputEvent::TtyCharacter {
                            character,
                            target,
                        })),
                    );
                    return Ok(ReadCharInputOutcome::Consumed);
                }
                self.clear_current_message_for_keyboard_input()?;
                let raw_event = Value::fixnum(i64::from(character.code()));
                // GNU compares the quit character against the byte the
                // terminal delivered (kbd_buffer_store_event, before read_char
                // translates), so quit detection stays on the raw event.
                if self.event_is_quit_char(&raw_event) {
                    self.request_quit_from_keyboard_input();
                }
                let emacs_event = self.translate_fresh_character_event(raw_event);
                self.store_kbd_macro_char(emacs_event);
                Ok(ReadCharInputOutcome::Event(emacs_event))
            }
            InputEvent::WindowClose { emacs_frame_id } => {
                self.handle_window_close_input_event(emacs_frame_id, idle_policy)?;
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::ImePreedit {
                text,
                cursor_range,
                emacs_frame_id,
            } => {
                if frame_already_routed {
                    self.select_keyboard_input_kboard(emacs_frame_id);
                } else {
                    self.route_keyboard_input_to_frame(emacs_frame_id);
                }
                if self.command_loop.keyboard.has_unread_selection_event() {
                    // Deliver the synthesized `switch-frame` first so
                    // `x-preedit-text` targets the same frame and window as
                    // subsequent committed `KeyPress` events.
                    self.command_loop.keyboard.pending_input_events.push_front(
                        InputEvent::FrameSwitchDeferred(Box::new(InputEvent::ImePreedit {
                            text,
                            cursor_range,
                            emacs_frame_id,
                        })),
                    );
                    return Ok(ReadCharInputOutcome::Consumed);
                }
                // GNU `PREEDIT_TEXT_EVENT` (`src/keyboard.c:4306, 7297-7298`,
                // `src/gtkutil.c:6412-6447`): build `(preedit-text TEXT-OR-NIL)`
                // with `'cursor t` at the IME caret when non-empty, then run
                // its `special-event-map` binding (`x-preedit-text`).
                let arg = match text.as_deref() {
                    Some(text) if !text.is_empty() => {
                        let string_val = Value::string(text);
                        let schars = text.chars().count();
                        if schars > 0
                            && let Some((start_byte, _)) = cursor_range
                        {
                            let cursor_char = text
                                .char_indices()
                                .take_while(|&(byte_idx, _)| byte_idx < start_byte)
                                .count();
                            let prop_start = cursor_char.min(schars - 1);
                            let prop_end = (cursor_char + 1).min(schars);
                            let root_scope = self.save_specpdl_roots();
                            self.push_specpdl_root(string_val);
                            let put_res =
                                neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
                                    self,
                                    Value::fixnum(prop_start as i64),
                                    Value::fixnum(prop_end as i64),
                                    Value::symbol("cursor"),
                                    Value::T,
                                    string_val,
                                );
                            self.restore_specpdl_roots(root_scope);
                            put_res?;
                        }
                        string_val
                    }
                    _ => Value::NIL,
                };
                let event = Value::list(vec![Value::symbol("preedit-text"), arg]);
                // Whenever the preedit's source frame differs from the
                // currently selected frame (e.g. `read-key-sequence` deferred
                // a synthesized `switch-frame` mid-prefix, across both the
                // replayed first update and any subsequent updates from that
                // frame), temporarily select the source frame, its selected
                // window's buffer (unrecorded via `Context::select_current_buffer`),
                // and that window's point inside RAII `ExcursionScope` guards so
                // edit-tracking markers restore the prior frame, buffer, and
                // point cleanly on both normal and error exits while preserving
                // any deferred `switch-frame`.
                let target_selection = if emacs_frame_id != 0 {
                    let target_fid = neovm_value::display_vocab::FrameId(emacs_frame_id);
                    let current_fid = self.frames.selected_frame().map(|f| f.id);
                    if current_fid != Some(target_fid) {
                        self.frames
                            .get(target_fid)
                            .and_then(|f| f.selected_window())
                            .and_then(|w| match w {
                                crate::emacs_core::eval::data::window_state::Window::Leaf {
                                    buffer_id,
                                    point,
                                    ..
                                } => Some((current_fid, target_fid, *buffer_id, *point)),
                                crate::emacs_core::eval::data::window_state::Window::Internal {
                                    ..
                                } => None,
                            })
                    } else {
                        None
                    }
                } else {
                    None
                };
                let dispatch_res = if let Some((prev_fid, target_fid, target_buf, target_point)) =
                    target_selection
                {
                    let prev_buf = self.edit.buffers.current_buffer_id();
                    let run_on_target_frame =
                        |ctx: &mut Self| -> Result<bool, neovm_value::error::Flow> {
                            let switched_frame = ctx.frames.select_frame(target_fid);
                            if switched_frame
                                && let Some(byte_pos) = ctx
                                    .edit
                                    .buffers
                                    .get(target_buf)
                                    .map(|b| b.lisp_pos_to_emacs_byte_pos(target_point))
                            {
                                let _ = ctx
                                    .buffer_manager_view_mut()
                                    .goto_buffer_emacs_byte_pos(target_buf, byte_pos);
                            }
                            let res = ctx.execute_special_event_if_bound(event);
                            if switched_frame && let Some(prev_fid) = prev_fid {
                                let _ = ctx.frames.select_frame(prev_fid);
                            }
                            res
                        };
                    let mut outer_excursion = super::specpdl::ExcursionScope::enter(self);
                    let inner_outcome = {
                        let ctx = outer_excursion.context();
                        // When `target_buf` differs from `prev_buf`, switch
                        // buffers and enter the inner excursion BEFORE
                        // selecting `target_fid` so the inner excursion never
                        // associates `target_buf`'s pre-load point with
                        // `target_fid`'s window. When `target_buf == prev_buf`,
                        // `outer_excursion` already preserves the shared
                        // buffer's point.
                        if prev_buf != Some(target_buf) {
                            let _ = ctx.select_current_buffer(
                                target_buf,
                                neovm_edit::buffer::BufferRecording::Unrecorded,
                            );
                            let mut inner_excursion = super::specpdl::ExcursionScope::enter(ctx);
                            let handler_res = run_on_target_frame(inner_excursion.context());
                            inner_excursion
                                .finish(handler_res.map(Value::bool_val))
                                .map(|v| v.is_truthy())
                        } else {
                            run_on_target_frame(ctx)
                        }
                    };
                    outer_excursion
                        .finish(inner_outcome.map(Value::bool_val))
                        .map(|v| v.is_truthy())
                } else {
                    self.execute_special_event_if_bound(event)
                };
                if dispatch_res? {
                    return Ok(ReadCharInputOutcome::Consumed);
                }
                Ok(ReadCharInputOutcome::Event(event))
            }
            InputEvent::TtyHangup { terminal_id } => {
                self.delete_input_terminal_noelisp(terminal_id)?;
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::DisplayDisconnected => {
                self.handle_display_disconnected_input_event()?;
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::ThreadEvent {
                sender,
                error_symbol,
                data,
            } => {
                // GNU's Lisp form (`src/thread.c:1011`, `event.arg = list3
                // (Fcurrent_thread (), error_symbol, data)`): the reader
                // builds the list, then `read_char` runs the
                // `special-event-map` binding on its head
                // (`src/keyboard.c`, THREAD_EVENT).  A bound handler
                // consumes the event (read-event keeps waiting); an unbound
                // one surfaces to Lisp like any other input event.
                //
                // The roots keep each object alive while this arm runs, so
                // the local values copied out of them stay valid through
                // `execute_special_event_if_bound`.
                let sender = self.thread_event_value(&sender)?;
                let error_symbol = self.thread_event_value(&error_symbol)?;
                let data = self.thread_event_value(&data)?;
                let event = Value::list(vec![
                    Value::symbol("thread-event"),
                    sender,
                    error_symbol,
                    data,
                ]);
                if self.execute_special_event_if_bound(event)? {
                    return Ok(ReadCharInputOutcome::Consumed);
                }
                Ok(ReadCharInputOutcome::Event(event))
            }
            InputEvent::Resize {
                width,
                height,
                scale_factor,
                emacs_frame_id,
            } => {
                self.apply_resize_input_event(width, height, scale_factor, emacs_frame_id, true)?;
                idle_policy.resume_idle(self);
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::ResizeRequestCompleted {
                request_id,
                emacs_frame_id,
            } => {
                apply_gui_resize_request_completion(&mut self.frames, request_id, emacs_frame_id);
                idle_policy.resume_idle(self);
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::WindowMoved {
                x,
                y,
                emacs_frame_id,
                notify,
            } => {
                let changed_fid = apply_window_moved_input_event_in_keyboard_runtime(
                    &mut self.frames,
                    x,
                    y,
                    emacs_frame_id,
                );
                match notify {
                    neovm_value::display_vocab::WindowMoveNotify::DispatchMoveFrame => {
                        idle_policy.resume_idle(self);
                        if let Some(fid) = changed_fid {
                            // GNU `src/keyboard.c:6246-6248`: `(move-frame (FRAME))`,
                            // dispatched via `special-event-map` to `handle-move-frame`,
                            // or surfaced to Lisp if unbound.
                            let event = Value::list(vec![
                                Value::symbol("move-frame"),
                                Value::list(vec![Value::make_frame(fid.0)]),
                            ]);
                            if self.execute_special_event_if_bound(event)? {
                                return Ok(ReadCharInputOutcome::Consumed);
                            }
                            return Ok(ReadCharInputOutcome::Event(event));
                        }
                    }
                    // GNU `src/nsterm.m:8185-8213` updates `left_pos`/`top_pos`
                    // without queuing `MOVE_FRAME_EVENT`, so idle timers do not
                    // restart and no event is surfaced.
                    neovm_value::display_vocab::WindowMoveNotify::PositionOnly => {}
                }
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::WindowFullscreenChanged {
                fullscreen,
                emacs_frame_id,
            } => {
                apply_window_fullscreen_input_event_in_keyboard_runtime(
                    &mut self.frames,
                    fullscreen,
                    emacs_frame_id,
                );
                idle_policy.resume_idle(self);
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::WindowIconifyChanged {
                transition,
                emacs_frame_id,
            } => {
                let changed_fid = self.apply_window_iconify_input_event(transition, emacs_frame_id);
                idle_policy.resume_idle(self);
                if let Some(fid) = changed_fid {
                    // GNU `src/keyboard.c:6238-6244`: `(iconify-frame (FRAME))`
                    // or `(make-frame-visible (FRAME))`, dispatched via
                    // `special-event-map` if bound (e.g. `dframe.el`), or
                    // surfaced to Lisp where `global-map` binds both to
                    // `ignore` (`lisp/bindings.el:1092-1093`).
                    let event = Value::list(vec![
                        Value::symbol(transition.lisp_event_symbol()),
                        Value::list(vec![Value::make_frame(fid.0)]),
                    ]);
                    if self.execute_special_event_if_bound(event)? {
                        if transition
                            == neovm_value::display_vocab::WindowIconifyTransition::Deiconified
                        {
                            self.redisplay()?;
                        }
                        return Ok(ReadCharInputOutcome::Consumed);
                    }
                    return Ok(ReadCharInputOutcome::Event(event));
                }
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::WindowFrameInsetsChanged {
                insets,
                emacs_frame_id,
            } => {
                apply_window_frame_insets_input_event_in_keyboard_runtime(
                    &mut self.frames,
                    insets,
                    emacs_frame_id,
                );
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::DisplayReset => {
                // Mirrors the WindowResize shape: apply, redisplay, resume
                // idle. The reset handler busts the redisplay signature
                // itself since no buffer/geometry state changed.
                self.handle_display_reset_input_event()?;
                self.redisplay()?;
                idle_policy.resume_idle(self);
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::WebView(event) => {
                if crate::emacs_core::eval::hooks_proof::frontend::apply_xwidget_frontend_event(
                    self, &event,
                )? {
                    self.redisplay()?;
                }
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::SurfaceCreateFailed { id, error } => {
                self.handle_surface_create_failed_input_event(id, &error)?;
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::FrameShaderFailed { error } => {
                let effects = super::frontend_events::report_frame_shader_failure(self, &error)?;
                if effects.redisplay_needed {
                    self.redisplay()?;
                }
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::VideoFailed { id, error } => {
                let effects = super::frontend_events::report_video_failure(self, id, &error)?;
                if effects.redisplay_needed {
                    self.redisplay()?;
                }
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::TerminalCreateFailed { id, error } => {
                self.handle_terminal_create_failed_input_event(id, &error)?;
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::TerminalExited { id } => {
                self.handle_terminal_exited_input_event(id)?;
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::TerminalTitleChanged { id, title } => {
                self.handle_terminal_title_changed_input_event(id, &title)?;
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::Focus {
                focused,
                emacs_frame_id,
            } => {
                self.note_native_frame_focus(focused, emacs_frame_id);
                if !focused {
                    // A frame that loses focus mid-drag never sees the button
                    // come up, and a session nothing closes would suppress
                    // motion for the rest of the session.
                    self.window_edge_drag.abandoned();
                }
                idle_policy.resume_idle(self);
                if let Some(event) = self.make_lispy_focus_event(focused, emacs_frame_id) {
                    if self.execute_special_event_if_bound(event)? {
                        return Ok(ReadCharInputOutcome::Consumed);
                    }
                    if focused {
                        // GNU `frame.el` routes `handle-focus-in` through the
                        // C primitive `internal-handle-focus-in`. In source
                        // bootstrap contexts that Lisp wrapper is not loaded
                        // yet, but focus-in still should not surface as a
                        // user event and must preserve the switch-frame side
                        // effect for other frames.
                        crate::emacs_core::builtins::symbols::builtin_internal_handle_focus_in(
                            self,
                            &[event],
                        )?;
                    }
                    return Ok(ReadCharInputOutcome::Consumed);
                }
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::MonitorsChanged { monitors } => {
                idle_policy.resume_idle(self);
                crate::emacs_core::builtins::set_neomacs_monitor_info(monitors);
                let hook_sym = crate::emacs_core::hook_runtime::hook_symbol_by_name(
                    self,
                    "display-monitors-changed-functions",
                );
                let terminal = crate::emacs_core::eval::lifecycle::terminal_handle_value();
                let _ =
                    crate::emacs_core::hook_runtime::run_named_hook(self, hook_sym, &[terminal])?;
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::SystemFontsChanged { fonts, display } => {
                if self.handle_system_fonts_input_event(fonts, display)? {
                    self.redisplay()?;
                }
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::SystemFontRenderingChanged { display } => {
                if self.handle_system_font_rendering_input_event(display)? {
                    self.redisplay()?;
                }
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::NativeMenuBarItemsDiscarded { generation } => {
                // Bookkeeping only: nothing to redisplay.
                self.release_native_menu_bar_displayed_dispatch(generation);
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::NativeMenuBarRefreshRequest {
                frame_id,
                pane_key,
                reply_tx,
                ..
            } => {
                self.service_native_menu_bar_refresh_request(frame_id, pane_key, reply_tx)?;
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::SelectionLost {
                selection,
                generation,
            } => {
                self.service_selection_lost(selection, generation)?;
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::SelectionRefreshRequest {
                selection,
                generation,
                reply,
            } => {
                self.service_selection_refresh_request(selection, generation, reply)?;
                Ok(ReadCharInputOutcome::Consumed)
            }
            InputEvent::NativeMenuBarSelection {
                generation,
                frame_id,
                pane_key,
                item_id,
            } => {
                // Validate generation/item_id and live frame BEFORE routing so
                // a stale click cannot synthesize a `switch-frame` event and
                // then be dropped.
                let Some(path) = self
                    .global_state()
                    .native_menu_bar_dispatch
                    .lookup(generation, frame_id, &pane_key, item_id)
                    .map(|keys| keys.to_vec())
                else {
                    return Ok(ReadCharInputOutcome::Consumed);
                };
                if path.is_empty() || self.frames.get(frame_id).is_none() {
                    return Ok(ReadCharInputOutcome::Consumed);
                }
                if frame_already_routed {
                    self.select_keyboard_input_kboard(frame_id.0);
                } else {
                    self.route_keyboard_input_to_frame(frame_id.0);
                }
                if self.command_loop.keyboard.has_unread_selection_event() {
                    self.command_loop.keyboard.pending_input_events.push_front(
                        InputEvent::FrameSwitchDeferred(Box::new(
                            InputEvent::NativeMenuBarSelection {
                                generation,
                                frame_id,
                                pane_key,
                                item_id,
                            },
                        )),
                    );
                    return Ok(ReadCharInputOutcome::Consumed);
                }
                self.clear_current_message_for_keyboard_input()?;
                // Push trailing keys onto the front of pending_input_events in
                // reverse order so `read_key_sequence` reads
                // `[(menu-bar) <pane> <subprefix...> <item>]` identically to
                // GNU `find_and_call_menu_selection` + `MENU_BAR_EVENT`
                // (`src/menu.c:929-955`, `src/keyboard.c:7228-7235`).
                for key in path.into_iter().rev() {
                    self.command_loop.keyboard.pending_input_events.push_front(
                        InputEvent::NativeMenuBarEvent {
                            key,
                            emacs_frame_id: frame_id.0,
                        },
                    );
                }
                let prefix = Value::list(vec![Value::symbol("menu-bar")]);
                self.store_kbd_macro_char(prefix);
                Ok(ReadCharInputOutcome::Event(prefix))
            }
            InputEvent::NativeMenuBarEvent {
                key,
                emacs_frame_id,
            } => {
                if frame_already_routed {
                    self.select_keyboard_input_kboard(emacs_frame_id);
                } else {
                    self.route_keyboard_input_to_frame(emacs_frame_id);
                }
                let event = key.to_value();
                self.store_kbd_macro_char(event);
                Ok(ReadCharInputOutcome::Event(event))
            }
            InputEvent::NativeToolBarSelection {
                generation,
                frame_id,
                item_id,
                modifiers,
            } => {
                // Validate generation/item_id and live frame BEFORE routing so
                // a stale click cannot synthesize a `switch-frame` event and
                // then be dropped.
                let Some(event_key) = self
                    .global_state()
                    .native_tool_bar_dispatch
                    .lookup(generation, frame_id, item_id)
                else {
                    return Ok(ReadCharInputOutcome::Consumed);
                };
                if self
                    .frames
                    .get(neovm_value::display_vocab::FrameId(frame_id))
                    .is_none()
                {
                    return Ok(ReadCharInputOutcome::Consumed);
                }
                if frame_already_routed {
                    self.select_keyboard_input_kboard(frame_id);
                } else {
                    self.route_keyboard_input_to_frame(frame_id);
                }
                if self.command_loop.keyboard.has_unread_selection_event() {
                    self.command_loop.keyboard.pending_input_events.push_front(
                        InputEvent::FrameSwitchDeferred(Box::new(
                            InputEvent::NativeToolBarSelection {
                                generation,
                                frame_id,
                                item_id,
                                modifiers,
                            },
                        )),
                    );
                    return Ok(ReadCharInputOutcome::Consumed);
                }
                self.clear_current_message_for_keyboard_input()?;
                let frame = self.event_frame_value(frame_id);
                // GNU `TOOL_BAR_EVENT` (`src/keyboard.c:7242-7248`,
                // `apply_modifiers_uncached` `src/keyboard.c:7495-7500`):
                // apply modifier prefixes in exact `A-C-H-M-S-s-` order for
                // symbol keys, and pass non-symbol keys through unmodified.
                let head = apply_tool_bar_event_key_modifiers(event_key, modifiers);
                let event = Value::list(vec![
                    head,
                    Value::list(vec![frame, Value::symbol("tool-bar")]),
                ]);
                self.store_kbd_macro_char(event);
                Ok(ReadCharInputOutcome::Event(event))
            }
            InputEvent::SelectWindow { window_id } => {
                idle_policy.resume_idle(self);
                Ok(self
                    .make_lispy_select_window_event(window_id)
                    .map_or(ReadCharInputOutcome::Consumed, ReadCharInputOutcome::Event))
            }
            InputEvent::NativeNonKey {
                kind,
                emacs_frame_id,
            } => {
                if frame_already_routed {
                    self.select_keyboard_input_kboard(emacs_frame_id);
                } else {
                    self.route_keyboard_input_to_frame(emacs_frame_id);
                }
                if self.command_loop.keyboard.has_unread_selection_event() {
                    self.command_loop.keyboard.pending_input_events.push_front(
                        InputEvent::FrameSwitchDeferred(Box::new(InputEvent::NativeNonKey {
                            kind,
                            emacs_frame_id,
                        })),
                    );
                    return Ok(ReadCharInputOutcome::Consumed);
                }
                self.clear_current_message_for_keyboard_input()?;
                if let NativeNonKeyKind::OpenFile(path) = &kind {
                    // Expose the filename when its command event is read. As
                    // in the NS backend, ns-find-file pops the oldest path.
                    let pending = self
                        .builtin_var_value_by_name("ns-input-file")
                        .unwrap_or(Value::NIL);
                    let new_file = Value::cons(Value::string(path), Value::NIL);
                    let files = crate::emacs_core::builtins::builtin_append_slice(
                        self,
                        &[pending, new_file],
                    )?;
                    self.assign_by_id(intern("ns-input-file"), files);
                }
                let event = kind.to_emacs_event_value();
                self.store_kbd_macro_char(event);
                Ok(ReadCharInputOutcome::Event(event))
            }
            InputEvent::KeyPress {
                key,
                emacs_frame_id,
            } => {
                if frame_already_routed {
                    self.select_keyboard_input_kboard(emacs_frame_id);
                } else {
                    self.route_keyboard_input_to_frame(emacs_frame_id);
                }
                if self.command_loop.keyboard.has_unread_selection_event() {
                    // GNU kbd_buffer_get_event returns switch-frame first and
                    // leaves the original key in the queue. Do not translate,
                    // record or feed this key to an input method twice.
                    self.command_loop.keyboard.pending_input_events.push_front(
                        InputEvent::FrameSwitchDeferred(Box::new(InputEvent::KeyPress {
                            key,
                            emacs_frame_id,
                        })),
                    );
                    return Ok(ReadCharInputOutcome::Consumed);
                }
                tracing::debug!("read_char: received KeyPress {:?}", key);
                self.clear_current_message_for_keyboard_input()?;
                // GNU `make_lispy_event` (`src/keyboard.c:6410`): read
                // `KVAR (current_kboard, Vsystem_key_alist)` (falling back to
                // the symbol slot in bare test contexts without kboard
                // forwarders).
                let system_key_alist = self
                    .kvar(
                        self.current_kboard(),
                        neovm_value::forward::KeyboardVariable::SystemKeyAlist,
                    )
                    .unwrap_or_else(|| self.eval_symbol("system-key-alist").unwrap_or(Value::NIL));
                let raw_event = key.to_emacs_event_value_with_system_key_alist(system_key_alist);
                self.cache_key_symbol_properties(raw_event)?;
                if self.event_is_quit_char(&raw_event) {
                    self.request_quit_from_keyboard_input();
                }
                let emacs_event = self.translate_fresh_character_event(raw_event);
                self.store_kbd_macro_char(emacs_event);
                Ok(ReadCharInputOutcome::Event(emacs_event))
            }
            InputEvent::MousePress {
                button,
                x,
                y,
                modifiers,
                target_frame_id,
                time,
            } => {
                self.note_mouse_button_input_event(x, y, target_frame_id);
                self.clear_current_message_for_keyboard_input()?;
                // A drag of a window edge begins here, at the moment the
                // command loop consumes the press rather than the moment the
                // render thread saw it. Redisplay runs between two of these
                // reads, so a session opened here covers exactly the
                // presentations the drag goes on to cause. Deciding it on the
                // render thread instead would race the drag's own frames: the
                // release is observed there while the last commits are still
                // in flight on the frame channel, and they would animate.
                if let Some(grab) = self.grabbed_window_edge(button, x, y, target_frame_id) {
                    self.window_edge_drag.grabbed(grab);
                }
                let position = Self::make_mouse_position(x, y, target_frame_id, time, self);
                let event = self.mouse_press_event(
                    button,
                    modifiers,
                    (x, y),
                    target_frame_id,
                    time,
                    position,
                );
                self.store_kbd_macro_char(event);
                Ok(ReadCharInputOutcome::Event(event))
            }
            InputEvent::MouseRelease {
                button,
                x,
                y,
                target_frame_id,
                modifiers,
                time,
            } => {
                self.note_mouse_button_input_event(x, y, target_frame_id);
                self.clear_current_message_for_keyboard_input()?;
                self.window_edge_drag.released(button);
                let position = Self::make_mouse_position(x, y, target_frame_id, time, self);
                let Some(event) = self.mouse_release_event(
                    button,
                    modifiers,
                    (x, y),
                    target_frame_id,
                    time,
                    position,
                )?
                else {
                    return Ok(ReadCharInputOutcome::Consumed);
                };
                self.store_kbd_macro_char(event);
                Ok(ReadCharInputOutcome::Event(event))
            }
            InputEvent::ScrollBar {
                event,
                modifiers,
                target_frame_id: _,
                time,
            } => {
                let window = u64::try_from(event.window.get())
                    .ok()
                    .map(neovm_edit::emacs_core::display_metrics::WindowId)
                    .filter(|window| self.frames.find_window_frame_id(*window).is_some());
                // The window was deleted before the event was read.
                let Some(window) = window else {
                    return Ok(ReadCharInputOutcome::Consumed);
                };
                self.clear_current_message_for_keyboard_input()?;
                let event = self.scroll_bar_event(event, &modifiers, window, time);
                self.store_kbd_macro_char(event);
                Ok(ReadCharInputOutcome::Event(event))
            }
            InputEvent::MouseScroll {
                delta_x,
                delta_y,
                travel,
                x,
                y,
                modifiers,
                target_frame_id,
                time,
            } => {
                self.note_button_for_mouse_motion();
                self.command_loop.keyboard.kboard.mouse.reset_pixel_scroll();
                if !delta_x.is_finite()
                    || !delta_y.is_finite()
                    || (delta_x == 0.0 && delta_y == 0.0)
                {
                    return Ok(ReadCharInputOutcome::Consumed);
                }
                let direction = WheelDirection::of_delta(delta_x, delta_y);
                let clicks = self.count_mouse_press(
                    ClickSource::Wheel(direction),
                    (x, y),
                    target_frame_id,
                    time,
                );
                let head = self.wheel_event_head(direction, &modifiers, clicks);
                let position = Self::make_mouse_position(x, y, target_frame_id, time, self);
                // Frontends accumulate fractional wheel units before this
                // integral command boundary. Preserve multiple steps in GNU's
                // LINE-COUNT field, keeping custom wheel bindings in control.
                let count = delta_x.abs().max(delta_y.abs()).round().max(1.0) as i64;
                let mut event = vec![head, position, clicks.value(), Value::fixnum(count)];
                if let Some((x, y)) = self.wheel_travel_pixels(travel, target_frame_id) {
                    event.push(Value::cons(Value::make_float(x), Value::make_float(y)));
                }
                let event = Value::list(event);
                self.store_kbd_macro_char(event);
                Ok(ReadCharInputOutcome::Event(event))
            }
            InputEvent::PixelScroll {
                delta_x,
                delta_y,
                x,
                y,
                modifiers,
                target_frame_id,
                time,
            } => {
                self.note_button_for_mouse_motion();
                if !delta_x.is_finite()
                    || !delta_y.is_finite()
                    || (delta_x == 0.0 && delta_y == 0.0)
                {
                    return Ok(ReadCharInputOutcome::Consumed);
                }
                let policy = self.pixel_scroll_coalesce_policy(target_frame_id);
                let CoalescedScroll::Emit { primary, secondary } = self
                    .command_loop
                    .keyboard
                    .kboard
                    .mouse
                    .coalesce_pixel_scroll(f64::from(delta_x), f64::from(delta_y), policy)
                else {
                    return Ok(ReadCharInputOutcome::Consumed);
                };
                if let Some(secondary) = secondary {
                    // Drain both ready axes immediately when a diagonal scroll
                    // crosses horizontal and vertical thresholds together so
                    // saved steps never replay during a later gesture.
                    self.command_loop.keyboard.pending_input_events.push_front(
                        InputEvent::PixelScroll {
                            delta_x: secondary.pixel_x as f32,
                            delta_y: secondary.pixel_y as f32,
                            x,
                            y,
                            modifiers,
                            target_frame_id,
                            time,
                        },
                    );
                }
                let CoalescedScrollStep {
                    direction,
                    line_count,
                    pixel_x,
                    pixel_y,
                } = primary;
                // GNU `make_lispy_event` (`src/keyboard.c:6806-6855`): every
                // emitted wheel event (coalesced or uncoalesced) updates the
                // click counter and emits `(HEAD POS CLICK-COUNT LINE-COUNT
                // (PIXEL-X . PIXEL-Y))`.
                let clicks = self.count_mouse_press(
                    ClickSource::Wheel(direction),
                    (x, y),
                    target_frame_id,
                    time,
                );
                let head = self.wheel_event_head(direction, &modifiers, clicks);
                let position = Self::make_mouse_position(x, y, target_frame_id, time, self);
                let event = Value::list(vec![
                    head,
                    position,
                    clicks.value(),
                    line_count.map_or(Value::NIL, Value::fixnum),
                    Value::cons(Value::make_float(pixel_x), Value::make_float(pixel_y)),
                ]);
                self.store_kbd_macro_char(event);
                Ok(ReadCharInputOutcome::Event(event))
            }
            InputEvent::Pinch {
                dx,
                dy,
                scale,
                angle,
                x,
                y,
                modifiers,
                target_frame_id,
                time,
            } => {
                self.note_button_for_mouse_motion();
                if !dx.is_finite()
                    || !dy.is_finite()
                    || !scale.is_finite()
                    || !angle.is_finite()
                    || scale <= 0.0
                {
                    return Ok(ReadCharInputOutcome::Consumed);
                }
                let mut symbol = String::new();
                Self::append_modifier_prefix(&modifiers, &mut symbol);
                symbol.push_str("pinch");
                Self::mark_event_head_kind(self, "pinch", EventHeadKind::Pinch);
                Self::mark_event_head_kind(self, &symbol, EventHeadKind::Pinch);
                let base_id = intern("pinch");
                let head_id = intern(&symbol);
                let _ = crate::emacs_core::builtins::symbols::builtin_internal_event_symbol_parse_modifiers(
                    self,
                    &[Value::from_sym_id(base_id)],
                );
                if head_id != base_id {
                    let _ = crate::emacs_core::builtins::symbols::builtin_internal_event_symbol_parse_modifiers(
                        self,
                        &[Value::from_sym_id(head_id)],
                    );
                }
                let position = Self::make_mouse_position(x, y, target_frame_id, time, self);
                // GNU keyboard.c make_lispy_event (PINCH_EVENT):
                // (HEAD POSITION DX DY SCALE ANGLE).
                let event = Value::list(vec![
                    Value::from_sym_id(head_id),
                    position,
                    Value::make_float(dx),
                    Value::make_float(dy),
                    Value::make_float(scale),
                    Value::make_float(angle),
                ]);
                self.store_kbd_macro_char(event);
                Ok(ReadCharInputOutcome::Event(event))
            }
            InputEvent::TouchEnd {
                x,
                y,
                target_frame_id,
                time,
            } => {
                self.note_button_for_mouse_motion();
                // GNU keyboard.c:6872-6873 (`case TOUCH_END_EVENT:`):
                // ignore touch-end events queued for a deleted frame.
                let target_live = if target_frame_id == 0 {
                    self.frames.selected_frame().is_some()
                } else {
                    self.frames
                        .get(neovm_value::display_vocab::FrameId(target_frame_id))
                        .is_some()
                };
                if !target_live {
                    return Ok(ReadCharInputOutcome::Consumed);
                }
                let position = Self::make_mouse_position(x, y, target_frame_id, time, self);
                // GNU keyboard.c:6865-6879 (`case TOUCH_END_EVENT:`):
                // `(touch-end POSITION)` with no modifiers and `event-kind` nil.
                let event = Value::list(vec![Value::from_sym_id(intern("touch-end")), position]);
                self.store_kbd_macro_char(event);
                Ok(ReadCharInputOutcome::Event(event))
            }
            InputEvent::PresentedRegion { .. }
            | InputEvent::LayoutInvalidated
            | InputEvent::ImageStateChanged { .. } => {
                unreachable!("internal frontend events are serviced before read_char")
            }
            InputEvent::MenuSelection { index, token } => {
                // A native-menu selection is fresh user input, like the event
                // returned by GNU Emacs's read_menu_command/read_char path.
                // Clear only the logical echo-area message here; redisplay may
                // remain inhibited by the modal native-menu session.
                self.clear_current_message_for_keyboard_input()?;
                let mut parts = vec![Value::symbol("menu-selection"), Value::fixnum(index as i64)];
                if let Some(token) = token {
                    parts.push(Value::fixnum(token.session as i64));
                    parts.push(Value::fixnum(token.revision as i64));
                }
                let event = Value::list(parts);
                Ok(ReadCharInputOutcome::Event(event))
            }
            InputEvent::FileDrop {
                paths,
                x,
                y,
                target_frame_id,
                time,
            } => {
                let uris = paths.iter().map(|path| dropped_path_to_dnd_uri(path));
                self.read_drop_event(uris.collect(), x, y, target_frame_id, time)
            }
            // GNU hands dropped text to the same Lisp handler as dropped URLs
            // (`src/nsterm.m:9587-9598`, `ns-drag-n-drop`).
            InputEvent::TextDrop {
                text,
                x,
                y,
                target_frame_id,
                time,
            } => self.read_drop_event(vec![text], x, y, target_frame_id, time),
            InputEvent::ToolBarClick {
                index,
                emacs_frame_id,
            } => {
                let Some(key) = self.tool_bar_key_at_index(index, emacs_frame_id) else {
                    return Ok(ReadCharInputOutcome::Consumed);
                };
                let frame = self.event_frame_value(emacs_frame_id);
                let event = Value::list(vec![
                    key,
                    Value::list(vec![frame, Value::symbol("tool-bar")]),
                ]);
                self.store_kbd_macro_char(event);
                Ok(ReadCharInputOutcome::Event(event))
            }
            InputEvent::PresentedPointer {
                presentation,
                interaction,
                pressed,
                button,
                x,
                y,
                emacs_frame_id,
                time,
            } => {
                let Some(target) = self.resolve_presented_mouse_target(presentation, interaction)
                else {
                    return Ok(ReadCharInputOutcome::Consumed);
                };
                let Some(frame_id) = self.event_frame_id(emacs_frame_id) else {
                    return Ok(ReadCharInputOutcome::Consumed);
                };
                if self.frames.get(frame_id).is_none() {
                    return Ok(ReadCharInputOutcome::Consumed);
                }
                let Some(button) = mouse_button_of_number(button) else {
                    return Ok(ReadCharInputOutcome::Consumed);
                };
                let area = match target.area {
                    PresentedMouseArea::TabBar => "tab-bar",
                };
                let position = Self::mouse_posn_descriptor_value(MousePosnDescriptor {
                    time,
                    window_or_frame: Value::make_frame(frame_id.0),
                    area: Some(area),
                    x: x.round() as i64,
                    y: y.round() as i64,
                    string: None,
                    image: PosnImage::default(),
                    metrics: MousePosnMetrics {
                        point: None,
                        col: None,
                        row: None,
                        width: None,
                        height: None,
                        anchor_x: None,
                        anchor_y: None,
                    },
                });
                let Some(mut position_parts) = neovm_value::value::list_to_vec(&position) else {
                    return Ok(ReadCharInputOutcome::Consumed);
                };
                position_parts[4] = target.posn_string;
                let position = Value::list(position_parts);
                let (gesture, clicks) = if pressed {
                    {
                        let mouse = &mut self.command_loop.keyboard.kboard.mouse;
                        mouse.reset_pixel_scroll();
                        mouse.reset_drag_tracking();
                    }
                    let clicks = self.count_mouse_press(
                        ClickSource::Button(button),
                        (x, y),
                        frame_id.0,
                        time,
                    );
                    (ButtonGesture::Down(position), clicks)
                } else {
                    let mouse = &mut self.command_loop.keyboard.kboard.mouse;
                    mouse.reset_pixel_scroll();
                    let clicks = mouse.release_chrome(button, ClickPoint::new(x, y));
                    (ButtonGesture::Click(position), clicks)
                };
                let event = self.make_mouse_event(button, &Modifiers::none(), gesture, clicks);
                self.store_kbd_macro_char(event);
                Ok(ReadCharInputOutcome::Event(event))
            }
            InputEvent::PresentationActivated { .. }
            | InputEvent::PresentationDiscarded { .. }
            | InputEvent::PresentationRetired { .. } => {
                unreachable!("internal frontend events are serviced before read_char")
            }
            InputEvent::MenuBarClick {
                request_id,
                index,
                key,
                menu_x,
                menu_y,
                anchor_x,
                anchor_y,
                anchor_width,
                anchor_height,
                emacs_frame_id,
                time,
            } => {
                if index < 0 {
                    return Ok(ReadCharInputOutcome::Consumed);
                }
                let Some(frame_id) = self.event_frame_id(emacs_frame_id) else {
                    return Ok(ReadCharInputOutcome::Consumed);
                };
                if self.frames.get(frame_id).is_none() {
                    return Ok(ReadCharInputOutcome::Consumed);
                }
                self.pending_menu_bar_popup_anchor = Some(crate::emacs_core::MenuBarPopupAnchor {
                    request_id,
                    frame_id,
                    menu_key: Some(key.clone()),
                    menu_x: menu_x.round() as i64,
                    x: anchor_x.round() as i64,
                    y: anchor_y.round() as i64,
                    width: anchor_width.round() as i64,
                    height: anchor_height.round() as i64,
                });
                let Some(event) = self.chrome_mouse_click_event(
                    "menu-bar",
                    index,
                    menu_x,
                    menu_y,
                    Some((anchor_x, anchor_y)),
                    anchor_width,
                    anchor_height,
                    emacs_frame_id,
                    time,
                ) else {
                    return Ok(ReadCharInputOutcome::Consumed);
                };
                self.store_kbd_macro_char(event);
                Ok(ReadCharInputOutcome::Event(event))
            }
            InputEvent::MouseMove {
                x,
                y,
                modifiers: _,
                target_frame_id,
                time,
            } => {
                self.note_mouse_move_input_event(x, y, target_frame_id);
                idle_policy.resume_idle(self);
                // GNU notes every motion and only `some_mouse_moved` looks at
                // `track-mouse` and `ignore_mouse_drag_p`
                // (`src/keyboard.c:1292-1308`).
                self.note_mouse_glyph(x, y, target_frame_id);
                if !self.effective_track_mouse_enabled() {
                    return Ok(ReadCharInputOutcome::Consumed);
                }
                if !self.take_unread_mouse_motion(target_frame_id) {
                    return Ok(ReadCharInputOutcome::SuppressedMotion);
                }
                self.clear_current_message_for_keyboard_input()?;
                let event = self.make_lispy_movement(x, y, target_frame_id, time);
                self.store_kbd_macro_char(event);
                Ok(ReadCharInputOutcome::Event(event))
            }
        }
    }

    #[doc(hidden)]
    fn read_char_event_with_timeout(
        &mut self,
        timeout: Option<std::time::Duration>,
        tty_input_decoding: TtyInputDecoding,
    ) -> Result<Option<ReadCharEvent>, neovm_value::error::Flow> {
        self.read_char_event_with_timeout_policy(timeout, false, tty_input_decoding)
    }

    #[doc(hidden)]
    fn read_char_event_with_timeout_for_key_sequence(
        &mut self,
    ) -> Result<Option<ReadCharEvent>, neovm_value::error::Flow> {
        self.read_char_event_with_timeout_policy(None, true, TtyInputDecoding::KeyboardCodingSystem)
    }

    /// GNU `read_char` (`src/keyboard.c:4097-4100`, `2794-2838`, `3081-3250`):
    /// when a quit interrupt is pending (`quit_requested` or `Vquit_flag`),
    /// synthesize `quit_char` directly as a fresh keyboard input event instead
    /// of relying on a duplicate `KeyPress(C-g)` queued on `input_rx`.
    ///
    /// - Drains `quit_requested` into `Vquit_flag` (preserving GNU's
    ///   `force_quit_count` and controlling-TTY emergency-escape rules).
    /// - Honors `(setq quit-flag 'kill-emacs)` via `process_quit_flag`.
    /// - Leaves `while-no-input`'s `throw-on-input` sentinel untouched.
    /// - Under `inhibit-quit`, clears `Vquit_flag = nil` (`keyboard.c:2811-2812`);
    ///   when `inhibit-quit` is nil, leaves `Vquit_flag` non-nil so callers
    ///   like `read-event` still observe the pending quit while
    ///   `read_key_sequence` clears it (`keyboard.c:11349`).
    /// - Runs `keyboard-translate-table` and `store_kbd_macro_char`, returning
    ///   a fresh `ReadCharEvent` so `recent-keys`, `this-command-keys`, and
    ///   `last-input-event` follow GNU's `non_reread:` path identically.
    fn try_synthesize_quit_char_for_read_char(
        &mut self,
        idle_policy: IdleTransitionPolicy,
    ) -> Result<Option<ReadCharEvent>, neovm_value::error::Flow> {
        #[cfg(any(test, feature = "test-support"))]
        self.run_before_quit_claim_for_test();
        // GNU decides C-g ownership by who reads it: `kbd_buffer_store_event_hold`
        // calls `handle_interrupt` (`src/keyboard.c:3836`), which throws into
        // `read_char` only when that thread's per-thread `waiting_for_input` is
        // set (`src/thread.h:184-185`, `src/keyboard.c:12747`), and an idle Main
        // waking from select must reacquire the global lock behind any runnable
        // peer (`src/thread.c` `really_call_select`). Decide ownership ONCE under
        // `Control.state` with an epoch-tied take, unconditionally on
        // `inhibit-quit` (since `command_loop_1` binds `inhibit-quit = t` around
        // `read_key_sequence`).
        self.claim_pending_quit_for_idle_reader()?;
        let quit_flag = self.raw_quit_flag_value();
        if quit_flag.is_nil() {
            return Ok(None);
        }
        let symbol_mode = self.symbol_mode();
        if quit_flag.as_symbol_id(symbol_mode) == Some(self.kill_emacs_symbol) {
            self.process_quit_flag()?;
            return Ok(None);
        }
        let throw_on_input = self.variable_value_or_nil_without_buffer(
            neovm_value::symbol::BufferlessAccess::ProcessOrFrameGlobal,
            self.throw_on_input_symbol,
        );
        if !throw_on_input.is_nil()
            && neovm_value::value::equal_value(&quit_flag, &throw_on_input, 0)
        {
            return Ok(None);
        }

        idle_policy.stop_idle(self);
        self.clear_current_message_for_keyboard_input()?;
        if self.is_inhibit_quit_live() {
            self.set_quit_flag_raw_value(Value::NIL);
        }
        let raw_event = Value::fixnum(self.quit_char());
        let emacs_event = self.translate_fresh_character_event(raw_event);
        self.store_kbd_macro_char(emacs_event);
        Ok(Some(ReadCharEvent::fresh_input_method_candidate(
            emacs_event,
        )))
    }

    /// Whether GNU's `input_was_pending` latch (`src/keyboard.c:310`, `:2707`,
    /// `:3424`) is currently set.
    #[inline]
    pub fn input_was_pending(&self) -> bool {
        self.command_loop.input_was_pending.is_pending()
    }

    /// Update GNU's `input_was_pending` latch (`src/keyboard.c:2707`, `:3424`).
    #[doc(hidden)]
    #[inline]
    pub fn set_input_was_pending(&mut self, pending: bool) {
        self.command_loop.input_was_pending =
            super::data::command_loop::ReadCharInputPendingLatch::from_pending(pending);
    }

    fn push_staged_host_input_event(&mut self, event: InputEvent) {
        let event = stamp_tty_input_target_in_frames(&self.frames, event);
        self.command_loop
            .keyboard
            .pending_input_events
            .push_back(event);
    }

    /// Move any immediately ready transport events from the host channel into
    /// `pending_input_events` without servicing leading internal events or
    /// tearing down the terminal on EOF (EOF is handled only once
    /// `pending_input_events` has been drained).
    fn stage_ready_host_input_events_nonblocking(&mut self) {
        if let Some(rx) = self.host_input_receiver() {
            while let Ok(event) = rx.try_recv() {
                self.push_staged_host_input_event(event);
            }
        }
    }

    /// GNU `Fdiscard_input` (`src/keyboard.c`): end the keyboard macro that is
    /// being defined, without its last command, and forget pending input.
    #[doc(hidden)]
    pub fn discard_input(&mut self) {
        if self.defining_kbd_macro() {
            self.cancel_kbd_macro_runtime_events();
            // It fails only when no macro is being defined.
            let _ = self.end_kbd_macro_runtime();
        }
        self.assign_by_id(
            neovm_value::intern::WellKnown::UnreadCommandEvents.id(),
            Value::NIL,
        );
        self.stage_ready_host_input_events_nonblocking();
        self.command_loop
            .keyboard
            .pending_input_events
            .discard_user_input();
    }

    /// Stage any immediately ready transport events from the host channel into
    /// `pending_input_events` and swallow leading internal frontend events,
    /// mirroring GNU `gobble_input` + `swallow_events(false)` before checking
    /// `input_pending`.
    #[doc(hidden)]
    pub fn pull_ready_host_events_into_pending_queue(
        &mut self,
    ) -> Result<(), neovm_value::error::Flow> {
        self.stage_ready_host_input_events_nonblocking();
        self.try_service_leading_internal_frontend_events()?;
        self.stage_pending_thread_events()?;
        Ok(())
    }

    /// Stage ready transport and thread events for `swallow_events` without
    /// servicing internal frontend media/presentation events.
    ///
    /// GNU `swallow_events` (`src/keyboard.c:4675-4686`) runs
    /// `process_special_events ()` (selection requests/clears only) and
    /// `get_input_pending (READABLE_EVENTS_DO_TIMERS_NOW)`; it does not drain
    /// asynchronous display/media notifications or invalidate window layout
    /// before `Fredisplay`'s own `redisplay_preserve_echo_area (2)`.
    ///
    /// Servicing `ImageStateChanged` or `LayoutInvalidated` inside `Fredisplay`
    /// bumps `media_generation` (even for unrelated async tool-bar icon
    /// decodes) and forces full window rebuilds instead of cursor-only replay,
    /// and would also run mid-transaction while `display_host` is taken during
    /// nested `(redisplay)` callbacks. Staging transport and thread events
    /// preserves exact `has_pending_readable_events()` detection while leaving
    /// internal frontend events queued for command-loop / input-wait servicing
    /// (`pull_ready_host_events_into_pending_queue`).
    #[doc(hidden)]
    pub fn pull_ready_host_events_for_swallow_events(
        &mut self,
    ) -> Result<(), neovm_value::error::Flow> {
        self.stage_ready_host_input_events_nonblocking();
        self.stage_pending_thread_events()?;
        Ok(())
    }

    /// Test-only counter proving `builtin_redisplay` took the O(1) idle
    /// `swallow_events` fast path (compiled out in production builds).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn record_swallow_events_fast_path_hit(&self) {
        SWALLOW_EVENTS_FAST_PATH_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn swallow_events_fast_path_hits(&self) -> u64 {
        SWALLOW_EVENTS_FAST_PATH_HITS.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// O(1) idle fast-path check for `swallow_events(do_display)` in `Fredisplay`.
    ///
    /// Returns `true` only when `swallow_events` is guaranteed to be an
    /// observable no-op:
    /// - no host transport event is queued (one atomic load when unattached),
    /// - no frontend event is already staged in `pending_input_events`,
    /// - no main-thread mailbox event is pending, and
    /// - either `quit-flag` is non-nil (GNU `get_input_pending` short-circuits
    ///   before `timer_check`) or there are no pending safe funcalls, no
    ///   ordinary timers (`timer-list` is nil), and either Emacs is not idle or
    ///   `timer-idle-list` is nil.
    #[inline(always)]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn swallow_events_is_idle_noop(&self) -> bool {
        if self.host_input_queued()
            || !self.command_loop.keyboard.pending_input_events.is_empty()
            || (self.threads.current_thread_id() == 0
                && self.threads.has_pending_main_thread_events())
        {
            return false;
        }
        if !self.quit_flag_value().is_nil() {
            return true;
        }
        if !self.pending_safe_funcalls.is_empty() {
            return false;
        }
        if self
            .builtin_var_value(neovm_value::intern::WellKnown::TimerList.id())
            .is_some_and(|value| !value.is_nil())
        {
            return false;
        }
        if self.command_loop.idle_clock.is_active()
            && self
                .builtin_var_value(neovm_value::intern::WellKnown::TimerIdleList.id())
                .is_some_and(|value| !value.is_nil())
        {
            return false;
        }
        true
    }

    /// Whether readable host/terminal input is queued for `read_char` (GNU
    /// `input_pending` after `swallow_events(false)` — buffered terminal
    /// events only, not `Vquit_flag`).
    #[doc(hidden)]
    pub fn has_pending_read_char_host_input(&self) -> bool {
        self.has_frontend_input(super::frontend_events::FrontendInputQuery::Readable)
    }

    /// Whether low-level readable terminal or kboard events are pending,
    /// mirroring GNU `readable_events (0)` (`src/keyboard.c:3649-3713`):
    /// includes buffered host input and kboard `unread_events`, and excludes
    /// Lisp `unread-command-events` and `unread_switch_frame`.
    #[doc(hidden)]
    pub fn has_pending_readable_events(&self) -> bool {
        self.has_pending_read_char_host_input()
            || self
                .command_loop
                .keyboard
                .has_pending_kboard_unread_events()
    }

    /// Monotonic count of completed timer callbacks (GNU `unsigned timers_run`,
    /// `src/keyboard.c:340`, `:4876`).
    #[doc(hidden)]
    pub fn timers_run(&self) -> u32 {
        self.command_loop.timers_run
    }

    /// Record one completed `timer-event-handler` invocation (GNU
    /// `timers_run++`, `src/keyboard.c:4876`).
    #[doc(hidden)]
    pub fn increment_timers_run(&mut self) {
        self.command_loop.timers_run = self.command_loop.timers_run.wrapping_add(1);
    }

    /// GNU `read_char` exit (`src/keyboard.c:3424`): `input_was_pending = input_pending;`
    /// Must not consume leading internal frontend events (e.g. a
    /// `PresentationRetired` following a just-read `PresentedPointer`).
    fn latch_read_char_input_was_pending(&mut self) {
        self.stage_ready_host_input_events_nonblocking();
        let pending = self.has_pending_read_char_host_input()
            || self.command_loop.keyboard.has_pending_low_level_input();
        self.set_input_was_pending(pending);
    }

    #[doc(hidden)]
    fn read_char_event_with_timeout_policy(
        &mut self,
        timeout: Option<std::time::Duration>,
        command_input: bool,
        tty_input_decoding: TtyInputDecoding,
    ) -> Result<Option<ReadCharEvent>, neovm_value::error::Flow> {
        // Main marks `idle_in_read_char` ONLY around the non-Lisp blocking
        // waits (`block_for_wait_request`, timer sleep, and
        // `claim_pending_quit_for_idle_reader`) rather than around the entire
        // `read_char` loop, keeping `eval_sub`/`apply` free of any hot-path
        // branch (#18052 S4) while every Lisp callback dispatched inside
        // `read_char` runs through `run_main_lisp_in_read_char` (#18052 F6/S3).
        let result = self.read_char_event_with_timeout_policy_inner(
            timeout,
            command_input,
            tty_input_decoding,
        );
        if result.is_ok() {
            self.latch_read_char_input_was_pending();
        }
        result
    }

    fn read_char_event_with_timeout_policy_inner(
        &mut self,
        timeout: Option<std::time::Duration>,
        command_input: bool,
        tty_input_decoding: TtyInputDecoding,
    ) -> Result<Option<ReadCharEvent>, neovm_value::error::Flow> {
        let wait_mode = ReadCharWaitMode::from_timeout(timeout);
        let deadline = wait_mode.deadline();
        let idle_policy = wait_mode.idle_policy();
        // GNU read_char re-decorates an echo that is already up before it
        // starts waiting (keyboard.c:2759-2768).
        self.resume_key_echo()?;
        let mut idle_auto_save_deadline = None;
        let mut key_echo_deadline = self.delayed_key_echo_deadline(timeout)?;
        const MAX_CONSECUTIVE_BACKGROUND_SPECIAL_EVENTS: usize = 8;
        let mut redisplay_phase = ReadCharRedisplayPhase::Preliminary;
        let mut pass_cause = ReadCharPassCause::Other;
        let mut preliminary_redisplay_done = false;
        let mut consecutive_background_specials = 0usize;
        let mut unread_arrival = UnreadEventArrival::BeforeInputWait;

        loop {
            use crate::emacs_core::eval::data::command_loop::QueuedUnreadEventPriority;

            let this_pass = std::mem::replace(&mut pass_cause, ReadCharPassCause::Other);
            self.sync_keyboard_terminal_owner();
            // Service cross-thread tasks (e.g. diagnostics profile capture) at
            // this Lisp-safe point — between forms, never mid-primitive. Runs on
            // every idle wake, so a request is handled within one iteration.
            self.run_main_lisp_in_read_char(|ctx| -> Result<(), neovm_value::error::Flow> {
                ctx.drain_eval_tasks();
                crate::emacs_core::builtins::drain_file_notify_events(ctx)?;
                crate::emacs_core::eval::lifecycle::dbusbind_drain_events(ctx)?;
                Ok(())
            })?;
            let next_unread_is_background_special = self
                .command_loop
                .keyboard
                .peek_next_unread_event()
                .is_some_and(|event| {
                    KeyboardRuntime::classify_unread_event(event, self.symbol_mode())
                        == QueuedUnreadEventPriority::BackgroundSpecial
                });
            let pop_policy = if next_unread_is_background_special {
                // Before dispatching an asynchronous background notification
                // (`file-notify`, `dbus-event`), probe host input, `C-g`, and
                // pending resize events so interactive user input and
                // redisplay/process service are never starved by a
                // notification burst (issue #1405).
                if self.sync_pending_resize_events() {
                    self.redisplay()?;
                }
                self.pull_ready_host_events_into_pending_queue()?;
                if self.has_pending_read_char_host_input()
                    || self.has_pending_quit_char_for_read_char()
                    || consecutive_background_specials >= MAX_CONSECUTIVE_BACKGROUND_SPECIAL_EVENTS
                {
                    QueuedEventPopPolicy::ForegroundOnly
                } else {
                    QueuedEventPopPolicy::IncludeBackgroundSpecial
                }
            } else {
                QueuedEventPopPolicy::IncludeBackgroundSpecial
            };
            match self.pop_queued_read_char_event(idle_policy, pop_policy, unread_arrival)? {
                QueuedReadCharEvent::Event(event) => return Ok(Some(event)),
                QueuedReadCharEvent::HandledInternally(priority) => {
                    if priority == QueuedUnreadEventPriority::BackgroundSpecial {
                        consecutive_background_specials =
                            consecutive_background_specials.saturating_add(1);
                    } else {
                        consecutive_background_specials = 0;
                    }
                    redisplay_phase = ReadCharRedisplayPhase::Preliminary;
                    preliminary_redisplay_done = false;
                    continue;
                }
                QueuedReadCharEvent::None => {}
            }

            if self.sync_pending_resize_events() {
                self.redisplay()?;
            }
            // GNU `read_char` (`src/keyboard.c:2694-2721`):
            // Before popping host input on a fresh read (not resuming after a
            // blocking wait), decide preliminary redisplay with the single
            // `!(input_pending && input_was_pending)` rule for both GUI & -nw.
            if !preliminary_redisplay_done && this_pass != ReadCharPassCause::HostInput {
                self.pull_ready_host_events_into_pending_queue()?;
                let input_pending = self.has_pending_read_char_host_input();
                if input_pending {
                    if !self.input_was_pending() {
                        // GNU `keyboard.c:2707-2711`: latch `input_was_pending`
                        // before redisplay so `redisplay-skip-fontification-on-input`
                        // observes it, then perform one feedback redisplay.
                        self.set_input_was_pending(true);
                        self.run_main_lisp_in_read_char(|ctx| ctx.redisplay_for_input_wait())?;
                        match self.pop_queued_read_char_event(
                            idle_policy,
                            QueuedEventPopPolicy::ForegroundOnly,
                            unread_arrival,
                        )? {
                            QueuedReadCharEvent::Event(event) => return Ok(Some(event)),
                            QueuedReadCharEvent::HandledInternally(_) => {
                                redisplay_phase = ReadCharRedisplayPhase::Preliminary;
                                preliminary_redisplay_done = false;
                                continue;
                            }
                            QueuedReadCharEvent::None => {}
                        }
                    }
                    preliminary_redisplay_done = true;
                } else {
                    self.set_input_was_pending(false);
                }
            }
            // GNU `handle_interrupt` -> `quit_throw_to_read_char`
            // (`src/keyboard.c:12747-12748`): when `C-g` arrives while
            // `read_char` is already waiting for user input (`HostInput` wake),
            // deliver `quit_char` ahead of follow-up keys that arrived with or
            // after it (e.g. coalesced `b"\x07y"` / `b"\x07\x1b:..."`).
            // On initial entry from busy Lisp (`Other`), GNU's
            // `kbd_buffer_get_event` (`src/keyboard.c:4092-4100`) drains
            // already-queued `kbd_buffer` events before checking `Vquit_flag`.
            if this_pass == ReadCharPassCause::HostInput
                && let Some(event) = self.try_synthesize_quit_char_for_read_char(idle_policy)?
            {
                return Ok(Some(event));
            }
            if let Some(event) = self.drain_ready_input_event_for_read_char(idle_policy)? {
                let origin = event.read_char_origin();
                match self.run_main_lisp_in_read_char(|ctx| {
                    ctx.read_char_input_outcome(event, tty_input_decoding, idle_policy)
                })? {
                    ReadCharInputOutcome::Event(value) => {
                        return Ok(Some(ReadCharEvent {
                            origin,
                            ..ReadCharEvent::fresh_input_method_candidate(value)
                        }));
                    }
                    // A wake whose only input so far is suppressed motion
                    // resumes the same wait, as GNU's wait loop does when
                    // x_note_mouse_movement queues nothing.
                    ReadCharInputOutcome::SuppressedMotion
                        if this_pass == ReadCharPassCause::HostInput =>
                    {
                        redisplay_phase = ReadCharRedisplayPhase::IdleMaintenance;
                        pass_cause = ReadCharPassCause::HostInput;
                    }
                    ReadCharInputOutcome::SuppressedMotion | ReadCharInputOutcome::Consumed => {
                        redisplay_phase = ReadCharRedisplayPhase::Preliminary;
                        preliminary_redisplay_done = false;
                    }
                }
                continue;
            }
            if let Some(event) = self.try_synthesize_quit_char_for_read_char(idle_policy)? {
                return Ok(Some(event));
            }
            if self.shutdown_request.is_some() {
                return Err(neovm_value::error::signal(LispCondition::Quit, vec![]));
            }

            // Timer service also flushes deferred safe Lisp callbacks. A
            // pending callback is real work even when no timer is due.
            if self.has_pending_safe_funcalls() {
                redisplay_phase = ReadCharRedisplayPhase::Preliminary;
            }
            crate::emacs_core::eval::hooks_proof::wait::service_read_char_preliminary_redisplay(
                self,
                idle_policy,
                redisplay_phase,
            )?;
            // Preserve ordinary event/callback retry boundaries. Only a pure
            // maintenance timeout below opts into reusing this preparation.
            redisplay_phase = ReadCharRedisplayPhase::Preliminary;
            preliminary_redisplay_done = true;
            consecutive_background_specials = 0;

            // GNU read_char re-checks Vunread_command_events after idle
            // timers/sit-for/read-event can requeue input, before consulting
            // the terminal queue.  Keep that priority so `M-x` replay from
            // sit-for cannot be overtaken by the next host byte.
            match self.pop_queued_read_char_event(
                idle_policy,
                QueuedEventPopPolicy::IncludeBackgroundSpecial,
                unread_arrival,
            )? {
                QueuedReadCharEvent::Event(event) => return Ok(Some(event)),
                QueuedReadCharEvent::HandledInternally(priority) => {
                    if priority == QueuedUnreadEventPriority::BackgroundSpecial {
                        consecutive_background_specials = 1;
                    }
                    continue;
                }
                QueuedReadCharEvent::None => {}
            }

            // GNU read_char performs preliminary redisplay and timer/input
            // service, then rechecks unread events, before the main queue's
            // deadline check (keyboard.c:2693-2721, 2992-3010, 2336-2337).
            // Even a deadline consumed by the initial drain must reach that
            // service pass; the deadline still prevents any further wait.
            if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
                idle_policy.stop_idle(self);
                return Ok(None);
            }

            tracing::debug!(
                "read_char: blocking on input (host input={})...",
                self.has_host_input()
            );

            if self.sync_pending_resize_events() {
                self.redisplay()?;
            }

            // The initial pass above already drained any pre-queued host input;
            // a quit arriving during preliminary redisplay/timers while waiting
            // for input takes priority over follow-up bytes in the same burst.
            if let Some(event) = self.try_synthesize_quit_char_for_read_char(idle_policy)? {
                return Ok(Some(event));
            }
            if let Some(event) = self.drain_ready_input_event_for_read_char(idle_policy)? {
                let origin = event.read_char_origin();
                match self.run_main_lisp_in_read_char(|ctx| {
                    ctx.read_char_input_outcome(event, tty_input_decoding, idle_policy)
                })? {
                    ReadCharInputOutcome::Event(value) => {
                        return Ok(Some(ReadCharEvent {
                            origin,
                            ..ReadCharEvent::fresh_input_method_candidate(value)
                        }));
                    }
                    // The preliminary redisplay above already ran and
                    // nothing since then owes another one.
                    ReadCharInputOutcome::SuppressedMotion => {
                        redisplay_phase = ReadCharRedisplayPhase::IdleMaintenance;
                        pass_cause = ReadCharPassCause::HostInput;
                    }
                    ReadCharInputOutcome::Consumed => {
                        preliminary_redisplay_done = false;
                    }
                }
                continue;
            }
            if self.shutdown_request.is_some() {
                return Err(neovm_value::error::signal(LispCondition::Quit, vec![]));
            }

            // GNU starts the idle epoch only for an unbounded read. A timed
            // Lisp `read-char` must not recursively activate idle timers, but
            // the command loop's unbounded read does (`keyboard.c:2869-2875`).
            // In `HostInputMode::BatchBlocking` (real CLI `--batch` process),
            // GNU enters `wait_reading_process_output` with no timeout
            // (`keyboard.c:4149`) and blocks for input/timers rather than
            // returning synthetic EOF. In `HostInputMode::DetachedEof`
            // (embedded/unit `Context` with no host channel, or after terminal
            // disconnect), service pending timers via the unified QSBR-safe
            // wait path and return EOF (`Ok(None)`) once no wake source remains.
            idle_policy.start_idle(self);

            // `auto-save-timeout` is not a Lisp idle timer. GNU computes it
            // inside `read_char`, then folds the resulting `sit_for` deadline
            // into the same input/process/timer wait. Keep one fixed deadline
            // across ordinary timer and process wakeups so background activity
            // cannot postpone auto-save forever.  GNU does this only under
            // `INTERACTIVE` (src/keyboard.c:2932).
            if command_input
                && idle_auto_save_deadline.is_none()
                && self.keyboard_input_is_interactive()
            {
                idle_auto_save_deadline = self
                    .command_idle_auto_save_delay()
                    .and_then(|delay| std::time::Instant::now().checked_add(delay));
            }
            // GNU waits for the echo and the auto-save first, and only then for
            // the input itself.
            unread_arrival = if key_echo_deadline.is_none() && idle_auto_save_deadline.is_none() {
                UnreadEventArrival::DuringInputWait
            } else {
                UnreadEventArrival::BeforeInputWait
            };

            let detached_eof_timer_deadline = if deadline.is_none()
                && self.host_input_mode() == super::host_input::HostInputMode::DetachedEof
                && !crate::emacs_core::builtins::has_active_file_notify_watches()
                && !crate::emacs_core::eval::lifecycle::dbusbind_has_active_watches()
                && self.processes.live_process_ids().is_empty()
            {
                let next_timer_timeout = [
                    crate::emacs_core::eval::hooks_proof::timer::next_ordinary_gnu_timer_timeout_before(self),
                    crate::emacs_core::eval::hooks_proof::timer::next_idle_gnu_timer_timeout(self),
                ]
                .into_iter()
                .flatten()
                .min();
                match next_timer_timeout {
                    None => {
                        idle_policy.stop_idle(self);
                        return Ok(None);
                    }
                    Some(timer_timeout) if timer_timeout.is_zero() => {
                        crate::emacs_core::eval::hooks_proof::wait::service_timers_without_redisplay(
                            self,
                        )?;
                        continue;
                    }
                    Some(timer_timeout) => std::time::Instant::now()
                        .checked_add(timer_timeout.min(std::time::Duration::from_millis(50))),
                }
            } else {
                None
            };

            let display_idle_deadline =
                self.display_idle_maintenance_deadline(command_input, timeout.is_some())?;
            let wait_deadline = [
                deadline,
                detached_eof_timer_deadline,
                idle_auto_save_deadline,
                key_echo_deadline,
                display_idle_deadline,
            ]
            .into_iter()
            .flatten()
            .min();
            let wait_result =
                crate::emacs_core::eval::hooks_proof::wait::wait_for_command_input_with_idle_policy(
                    self,
                    wait_deadline,
                    idle_policy,
                    // The read's own end time, not `wait_deadline`: an unbounded
                    // command read still arms auto-save/display maintenance
                    // deadlines, and a process filter that requeues
                    // `unread-command-events` must wake this wait so the top of
                    // the loop can pop the event.
                    deadline.is_none(),
                );

            match wait_result? {
                CommandInputWaitOutcome::InputPending => {
                    idle_policy.stop_idle(self);
                    pass_cause = ReadCharPassCause::HostInput;
                    continue;
                }
                CommandInputWaitOutcome::DeadlineElapsed => {
                    let now = std::time::Instant::now();
                    if deadline.is_some_and(|deadline| now >= deadline) {
                        idle_policy.stop_idle(self);
                        return Ok(None);
                    }
                    let only_maintenance = display_idle_deadline
                        .is_some_and(|deadline| now >= deadline)
                        && !key_echo_deadline.is_some_and(|deadline| now >= deadline)
                        && !idle_auto_save_deadline.is_some_and(|deadline| now >= deadline);
                    if key_echo_deadline.is_some_and(|deadline| now >= deadline) {
                        key_echo_deadline = None;
                        if self.current_message_value().is_none()
                            && matches!(
                                self.command_loop.keyboard.kboard.key_echo_state,
                                KeyEchoState::Inactive
                            )
                        {
                            self.run_main_lisp_in_read_char(|ctx| {
                                ctx.start_key_echo(None)?;
                                ctx.redisplay()
                            })?;
                        }
                    }
                    if idle_auto_save_deadline.is_some_and(|deadline| now >= deadline) {
                        idle_auto_save_deadline = None;
                        self.run_main_lisp_in_read_char(|ctx| {
                            ctx.run_command_loop_auto_save("idle timeout");
                            ctx.redisplay()
                        })?;
                    }
                    if only_maintenance {
                        redisplay_phase = ReadCharRedisplayPhase::IdleMaintenance;
                    } else {
                        preliminary_redisplay_done = false;
                    }
                    continue;
                }
                CommandInputWaitOutcome::Interrupted => {
                    // Resize/focus/display maintenance is not user input. Its
                    // handlers preserve the idle epoch; do not start a fresh
                    // epoch (and re-arm repeating idle timers) merely because
                    // the unified wait was interrupted.
                    idle_policy.resume_idle(self);
                    preliminary_redisplay_done = false;
                    continue;
                }
            }
        }
    }

    #[doc(hidden)]
    pub fn display_idle_maintenance_deadline(
        &mut self,
        command_input: bool,
        timed_read: bool,
    ) -> Result<Option<std::time::Instant>, neovm_value::error::Flow> {
        if !command_input
            || timed_read
            || self.command_loop.keyboard.has_pending_low_level_input()
            || self.has_pending_command_input_for_query()
            || self.host_input_queued()
        {
            return Ok(None);
        }
        let Some(mut maintenance) = self.display_idle_maintenance_fn.take() else {
            return Ok(None);
        };
        let outcome = maintenance(self);
        self.display_idle_maintenance_fn = Some(maintenance);
        // Native publication is complete (or deferred) in the frontend. It
        // cannot invalidate the accepted base or enter Lisp-bearing redisplay.
        Ok(outcome
            .next_wake
            .and_then(|delay| std::time::Instant::now().checked_add(delay)))
    }

    /// GNU's buffer-size-scaled delay for `auto-save-timeout`.
    ///
    /// This is command-input policy, not general timer policy: ordinary Lisp
    /// `read-char` calls must never cause automatic saves. Returning `None`
    /// means there has been no input since the last auto-save or the user has
    /// disabled idle auto-saving.
    #[doc(hidden)]
    pub fn command_idle_auto_save_delay(&mut self) -> Option<std::time::Duration> {
        if self.num_nonmacro_input_events() <= self.command_loop.last_auto_save_input_events {
            return None;
        }

        let timeout = self
            .eval_symbol_by_id(AUTO_SAVE_TIMEOUT.id())
            .ok()
            .and_then(|value| value.as_fixnum())
            .filter(|timeout| *timeout > 0)? as u64;

        let selected = self.frames.selected_frame().and_then(|frame| {
            frame.selected_window().map(|window| {
                (
                    frame.minibuffer_window == Some(window.id()),
                    window.buffer_id(),
                )
            })
        });
        if let Some((false, Some(buffer_id))) = selected
            && let Some(buffer) = self.edit.buffers.get(buffer_id)
        {
            self.command_loop.last_non_minibuffer_size = buffer.accessible_char_len().get();
        }

        let mut scaled_size = (self.command_loop.last_non_minibuffer_size >> 8) + 1;
        let mut delay_level = 0_u64;
        while scaled_size > 64 {
            delay_level += 1;
            scaled_size -= scaled_size >> 2;
        }
        delay_level = delay_level.max(4);

        Some(std::time::Duration::from_secs(
            timeout.saturating_mul(delay_level) / 4,
        ))
    }

    #[doc(hidden)]
    pub fn read_char_with_timeout(
        &mut self,
        timeout: Option<std::time::Duration>,
    ) -> Result<Option<Value>, neovm_value::error::Flow> {
        self.read_char_with_input_method(
            ReadLimit::from_now(timeout),
            TtyInputDecoding::KeyboardCodingSystem,
            ReadCharInputMethod::Skip,
        )
    }

    /// GNU `modify_event_symbol` leaves the modifiers and the base of every
    /// key symbol it makes on the symbol (src/keyboard.c:7582-7595, 7660).
    /// `read-char` reads them to find the character of a key.
    fn cache_key_symbol_properties(
        &mut self,
        event: Value,
    ) -> Result<(), neovm_value::error::Flow> {
        let Some(symbol) = event.as_symbol_id(self.symbol_mode()) else {
            return Ok(());
        };
        let parsed = intern("event-symbol-element-mask");
        if self.obarray().get_property_id(symbol, parsed).is_none() {
            crate::emacs_core::builtins::symbols::builtin_internal_event_symbol_parse_modifiers(
                self,
                &[event],
            )?;
        }
        Ok(())
    }

    /// One read of GNU `read_filtered_event`, whose PREV_EVENT of t both
    /// skips the input method and asks for the bytes of the terminal.
    #[doc(hidden)]
    pub fn read_char_for_filtered_event(
        &mut self,
        limit: ReadLimit,
        input_method: ReadCharInputMethod,
    ) -> Result<Option<Value>, neovm_value::error::Flow> {
        let tty_input_decoding = match input_method {
            ReadCharInputMethod::Skip => TtyInputDecoding::RawBytes,
            ReadCharInputMethod::Apply => TtyInputDecoding::KeyboardCodingSystem,
        };
        self.read_char_with_input_method(limit, tty_input_decoding, input_method)
    }

    /// Whether EVENT is one that GNU `read_filtered_event` puts off until a
    /// character came: `switch-frame` or `select-window`, which share their
    /// `event-kind` (src/keyboard.c:10632-10640).
    #[doc(hidden)]
    pub fn event_switches_frame(&self, event: &Value) -> bool {
        self.event_head_is(event, EventHeadKind::SwitchFrame)
    }

    /// The character, with modifiers, that EVENT stands for when it is a key
    /// such as `return` or `M-kp-5`: its base symbol has an `ascii-character`
    /// (GNU src/keyboard.c:10648-10663).
    #[doc(hidden)]
    pub fn character_of_key_symbol(&self, event: &Value) -> Option<i64> {
        let mode = self.symbol_mode();
        let property = |symbol: Value, name: &str| {
            self.obarray()
                .get_property_id(symbol.as_symbol_id(mode)?, intern(name))
        };
        let parsed = property(*event, "event-symbol-element-mask")?;
        if !parsed.is_cons() || !parsed.cons_cdr().is_cons() {
            return None;
        }
        let character = property(parsed.cons_car(), "ascii-character")?.as_fixnum()?;
        let modifiers = parsed.cons_cdr().cons_car().as_fixnum()?;
        Some(character | modifiers)
    }

    /// GNU `read_char` with INPUT_METHOD saying whether its PREV_EVENT is
    /// nil, the condition under which it passes a printable character to
    /// `input-method-function` before recording it (src/keyboard.c:3252-3333).
    fn read_char_with_input_method(
        &mut self,
        limit: ReadLimit,
        tty_input_decoding: TtyInputDecoding,
        input_method: ReadCharInputMethod,
    ) -> Result<Option<Value>, neovm_value::error::Flow> {
        self.with_key_reader_scope(|this| -> Result<_, neovm_value::error::Flow> {
            let read_event = loop {
                let Some(mut read_event) =
                    this.read_char_event_with_timeout(limit.remaining(), tty_input_decoding)?
                else {
                    return Ok(None);
                };
                // GNU `read_char` undoes `read_char_x_menu_prompt`'s
                // `(EVENT . disabled)` wrapper on a queued event before the
                // input method and recording see it (src/keyboard.c:2621-2629).
                if let Some(event) =
                    this.unwrap_disabled_menu_event(read_event.event, this.symbol_mode())
                {
                    read_event.event = event;
                }
                match input_method {
                    ReadCharInputMethod::Skip => break read_event,
                    ReadCharInputMethod::Apply if !read_event.allow_input_method => {
                        break read_event;
                    }
                    ReadCharInputMethod::Apply => {}
                }
                // GNU records live input before the input method sees it
                // and queued input after (`if (!recorded) record_char (c)`).
                if let InputHistoryRecording::BeforeInputMethod = read_event.input_history {
                    this.record_input_event_history(read_event.event);
                    read_event.input_history = InputHistoryRecording::AlreadyRecorded;
                }
                match this.maybe_apply_input_method_function(read_event.event)? {
                    InputMethodEvent::NotApplied => break read_event,
                    // GNU `goto retry`: the input method returned no events.
                    InputMethodEvent::Consumed => continue,
                    InputMethodEvent::Translated(event) => {
                        read_event.event = event;
                        break read_event;
                    }
                }
            };
            // An input method's event is held only here until it becomes
            // `last-input-event`, and refreshing the key echo can run Lisp.
            let roots = this.save_vm_roots();
            this.push_vm_frame_root(read_event.event);
            if limit == ReadLimit::Unlimited {
                this.record_read_command_key(read_event.event, read_event.command_key_recording);
                this.update_key_echo()?;
            }
            // GNU `read_char` (src/keyboard.c:3385) updates `last_input_event` for
            // every accepted event — including `executing_kbd_macro` (`from_macro:`),
            // `unread_command_events`, and live input — regardless of whether a
            // `SECONDS` timeout was supplied. Macro playback suppresses non-macro
            // history recording inside `record_input_event`.
            match read_event.input_history {
                InputHistoryRecording::BeforeInputMethod
                | InputHistoryRecording::AfterInputMethod => {
                    this.record_input_event(read_event.event);
                }
                InputHistoryRecording::AlreadyRecorded => {
                    this.accept_input_event(read_event.event);
                }
            }
            this.restore_vm_roots(roots);
            if this.is_inhibit_quit_live() && this.event_is_quit_char(&read_event.event) {
                this.clear_quit_flag_after_read_char_under_inhibit_quit();
            }
            this.read_char_help_form(read_event.event).map(Some)
        })
    }

    /// GNU `read_char` updates `last-input-event` for every accepted event
    /// before keymap lookup, including keyboard-macro events.  The recording
    /// layer independently suppresses macro playback from recent-keys and
    /// the non-macro input counter.
    fn record_key_sequence_last_input_event(
        &mut self,
        event: Value,
        input_history: InputHistoryRecording,
    ) {
        match input_history {
            InputHistoryRecording::AfterInputMethod => self.record_input_event(event),
            InputHistoryRecording::BeforeInputMethod | InputHistoryRecording::AlreadyRecorded => {
                self.accept_input_event(event);
            }
        }
    }

    /// Whether `read_char` shows the help for EVENT: GNU's
    /// `!NILP (Vhelp_form) && help_char_p (c)` (src/keyboard.c:3389).
    fn help_form_takes_event(&self, event: &Value) -> bool {
        self.visible_variable_value_or_nil("help-form").is_truthy()
            && self.event_matches_help_char(event)
    }

    /// GNU `read_char`'s help-character step (src/keyboard.c:3388-3420),
    /// run once EVENT is `last-input-event`.  For a help character with
    /// `help-form` non-nil, save the selected frame's window configuration,
    /// call `help-form-show` through its function cell, and read the next
    /// event in its place with a nested `read_char`, which handles a further
    /// help character while this help is still shown.  The configuration
    /// comes back when the help ends, unless a mouse click came meanwhile.
    /// A space after the help is dismissed and one more event is read.  Any
    /// other EVENT is returned unchanged.
    pub(crate) fn read_char_help_form(
        &mut self,
        event: Value,
    ) -> Result<Value, neovm_value::error::Flow> {
        if !self.help_form_takes_event(&event) {
            return Ok(event);
        }
        let count = self.specpdl().len();
        let configuration =
            crate::emacs_core::builtins::SavedWindowConfiguration::capture(self, Value::NIL)?;
        let unwind = self.record_native_unwind(super::NativeUnwindAction::HelpFormWindows {
            saved: super::HelpFormSavedWindows::Restore(configuration),
        });
        let shown = self
            .apply(Value::symbol("help-form-show"), Vec::new())
            .and_then(|_| {
                self.cancel_key_echo_state();
                loop {
                    let next = self.read_char_after_help()?;
                    if self.event_head_is(&next, EventHeadKind::MouseClick)
                        && let Some(super::NativeUnwindAction::HelpFormWindows { saved }) =
                            self.native_unwind_action_mut(unwind)
                    {
                        *saved = super::HelpFormSavedWindows::Keep;
                    }
                    if !next.is_buffer() {
                        break Ok(next);
                    }
                }
            });
        // Restoring the configuration and redisplay run Lisp, which may
        // collect: the event read under the help stays rooted until it is
        // returned (it is also `last-input-event`, which that Lisp may set).
        let roots = self.save_vm_roots();
        let restored = self.unbind_to_with_result(count, shown).and_then(|next| {
            self.push_vm_frame_root(next);
            self.redisplay()?;
            Ok(next)
        });
        self.restore_vm_roots(roots);
        let next = restored?;
        if next != Value::fixnum(i64::from(b' ')) {
            return Ok(next);
        }
        self.cancel_key_echo_state();
        loop {
            let next = self.read_char_after_help()?;
            if !next.is_buffer() {
                return Ok(next);
            }
        }
    }

    /// GNU's `read_char (0, Qnil, Qnil, 0, NULL)` inside the help step: no
    /// timeout, and PREV_EVENT nil, so keyboard decoding applies whatever
    /// mode the help character was read in and the input method sees the
    /// event before the caller tests it for a space.
    fn read_char_after_help(&mut self) -> Result<Value, neovm_value::error::Flow> {
        Ok(self
            .read_char_with_input_method(
                ReadLimit::Unlimited,
                TtyInputDecoding::KeyboardCodingSystem,
                ReadCharInputMethod::Apply,
            )?
            .unwrap_or(Value::NIL))
    }

    /// GNU `EVENT_HAS_PARAMETERS (c) && EQ (EVENT_HEAD_KIND (EVENT_HEAD (c)),
    /// KIND)`, as at src/keyboard.c:3404-3405.
    fn event_head_is(&self, event: &Value, wanted: EventHeadKind) -> bool {
        if !event.is_cons() {
            return false;
        }
        // `Fget` on the head symbol itself, and `EQ` against the interned
        // kind: an uninterned head or kind is a different symbol.
        let mode = self.symbol_mode();
        mode.unwrap(event.cons_car())
            .as_symbol_id(mode)
            .and_then(|head| self.obarray().get_property_id(head, intern("event-kind")))
            .is_some_and(|kind| mode.unwrap(kind) == wanted.symbol())
    }

    #[doc(hidden)]
    pub fn read_char(&mut self) -> Result<Value, neovm_value::error::Flow> {
        Ok(self.read_char_with_timeout(None)?.unwrap_or(Value::NIL))
    }

    #[doc(hidden)]
    pub fn resolve_input_frame_id(
        &self,
        emacs_frame_id: u64,
    ) -> Option<neovm_value::display_vocab::FrameId> {
        if emacs_frame_id == 0 {
            self.frames.selected_frame().map(|frame| frame.id)
        } else {
            let frame_id = neovm_value::display_vocab::FrameId(emacs_frame_id);
            self.frames.get(frame_id).map(|frame| frame.id)
        }
    }

    #[doc(hidden)]
    pub fn record_mouse_pixel_position(
        &mut self,
        frame_id: Option<neovm_value::display_vocab::FrameId>,
        x: i64,
        y: i64,
    ) {
        self.command_loop
            .keyboard
            .set_mouse_pixel_position(frame_id, x, y);
    }

    #[doc(hidden)]
    pub fn make_help_echo_event(
        frame: Value,
        help: Value,
        window: Value,
        object: Value,
        pos: Value,
    ) -> Value {
        Value::list(vec![
            Value::symbol("help-echo"),
            frame,
            help,
            window,
            object,
            pos,
        ])
    }

    #[doc(hidden)]
    pub fn resolve_text_area_help_echo_event(
        &mut self,
        frame_id: neovm_value::display_vocab::FrameId,
        x: i64,
        y: i64,
    ) -> Option<Value> {
        let frame = self.frames.get(frame_id)?;
        let (window_id, buffer_position, presented_generation) = match Self::lookup_presented_hit(
            frame,
            PresentedCoordMatch::RoundedI64(x, y),
            self,
        ) {
            PresentedHitLookup::LiveWindow {
                presentation,
                hit,
                window_id,
            } => match hit.region().kind() {
                neomacs_display_protocol::PresentedRegionKind::TextBody => {
                    match frame.active_window_presentation(window_id)? {
                        crate::emacs_core::eval::data::window_state::WindowPresentationSnapshot::LiveWindow(_) => {}
                        crate::emacs_core::eval::data::window_state::WindowPresentationSnapshot::GeometryOnly(_) => return None,
                    }
                    let position = hit.text_position()?;
                    (window_id, position.buffer_position(), Some(presentation))
                }
                neomacs_display_protocol::PresentedRegionKind::HeaderLine
                | neomacs_display_protocol::PresentedRegionKind::ModeLine
                | neomacs_display_protocol::PresentedRegionKind::TabLine => {
                    // GNU `note_line_or_margin_highlight` (`src/xdisp.c:36549-36575`)
                    // reads `help-echo` from `mode_line_string`'s returned `(STRING . POS)`
                    // for header-line, mode-line, and tab-line glyphs (including images
                    // and stretches carrying `'help-echo`), clamping the lookup index to
                    // `min(charpos, SCHARS(string) - 1)` while preserving `charpos` in
                    // the emitted `help-echo` event.
                    match frame.active_window_presentation(window_id)? {
                        crate::emacs_core::eval::data::window_state::WindowPresentationSnapshot::LiveWindow(_) => {}
                        crate::emacs_core::eval::data::window_state::WindowPresentationSnapshot::GeometryOnly(_) => return None,
                    }
                    let window_ref = frame.find_window(window_id)?;
                    if window_ref
                        .display()
                        .and_then(|display| display.redisplay_output())
                        .is_some_and(|output| output.generation.get() != presentation)
                    {
                        return None;
                    }
                    let posn_string =
                        Self::presented_string_position_value(self, frame, window_id, hit)?;
                    if !posn_string.is_cons() {
                        return None;
                    }
                    let object = posn_string.cons_car();
                    let pos = posn_string.cons_cdr();
                    let Some(lisp_str) = object.as_lisp_string() else {
                        return None;
                    };
                    let schars = lisp_str.schars();
                    if schars == 0 {
                        return None;
                    }
                    let charpos = pos.as_fixnum()?;
                    let lookup_pos = Value::fixnum(charpos.clamp(0, (schars - 1) as i64));
                    let help_echo =
                        neovm_edit::emacs_core::textprop::builtin_get_text_property_in_state(
                            self.variables(),
                            &self.edit.buffers,
                            &[lookup_pos, Value::symbol("help-echo"), object],
                        )
                        .ok()?;
                    if help_echo.is_nil() {
                        return None;
                    }
                    return Some(Self::make_help_echo_event(
                        Value::make_frame(frame_id.0),
                        help_echo,
                        Value::make_window(window_id.0),
                        object,
                        pos,
                    ));
                }
                _ => return None,
            },
            PresentedHitLookup::FrameRegion { .. } | PresentedHitLookup::DeletedWindow => {
                return None;
            }
            PresentedHitLookup::Absent => {
                if frame.effective_window_system().is_some()
                    && frame.active_presentation().is_some()
                {
                    // GUI pointer observations are delivered from the renderer's exact
                    // presentation. Missing/mismatched observations must not silently
                    // fall back to mutable live-window arithmetic.
                    return None;
                }
                // GNU's `note_mouse_highlight` asks `window_from_coordinates` for
                // the window and the part before it looks anything up
                // (src/xdisp.c), and a mode-line or header-line `help-echo` comes
                // from `mode_line_string`'s glyph rather than from a buffer
                // position. Only a coordinate the classifier placed outside the
                // chrome lines has a position to read a text property at.
                let hit = frame.coordinate_hit(x, y)?;
                let crate::emacs_core::eval::data::window_state::WindowCoordinate::Buffer {
                    at,
                    ..
                } = hit.coordinate
                else {
                    return None;
                };
                let snapshot = frame.redisplay_snapshot(hit.window)?;
                let point = snapshot.point_at_coords(at)?;
                (hit.window, point.buffer_pos.as_i64(), None)
            }
        };
        let window = frame.find_window(window_id)?;
        let buffer_id = window.buffer_id()?;
        if let Some(presented_gen) = presented_generation
            && window
                .display()
                .and_then(|display| display.redisplay_output())
                .is_some_and(|output| output.generation.get() != presented_gen)
        {
            // A newer prepared output can be accurate without being visible.
            // Its source stamp cannot authorize an older renderer-active hit.
            return None;
        }
        if window.gnu_text_hover_is_current(&self.edit.buffers) == Some(false) {
            return None;
        }

        let pair =
            neovm_edit::emacs_core::textprop::builtin_get_char_property_and_overlay_in_state(
                self.variables(),
                &self.edit.buffers,
                &[
                    Value::fixnum(buffer_position),
                    Value::symbol("help-echo"),
                    Value::make_buffer(buffer_id),
                ],
            )
            .ok()?;
        if !pair.is_cons() {
            return None;
        };
        let pair_car = pair.cons_car();
        let pair_cdr = pair.cons_cdr();
        if pair_car.is_nil() {
            return None;
        }
        let object = if pair_cdr.is_nil() {
            Value::make_buffer(buffer_id)
        } else {
            pair_cdr
        };
        Some(Self::make_help_echo_event(
            Value::make_frame(frame_id.0),
            pair_car,
            Value::make_window(window_id.0),
            object,
            Value::fixnum(buffer_position),
        ))
    }

    #[doc(hidden)]
    pub fn queue_mouse_help_echo_update(
        &mut self,
        frame_id: Option<neovm_value::display_vocab::FrameId>,
        x: i64,
        y: i64,
    ) {
        let next = frame_id.and_then(|fid| self.resolve_text_area_help_echo_event(fid, x, y));
        let previous = self.command_loop.keyboard.kboard.last_help_echo_event;
        let changed = match (previous, next) {
            (Some(prev), Some(next)) => !neovm_value::value::equal_value(&prev, &next, 0),
            (None, None) => false,
            _ => true,
        };
        if !changed {
            return;
        }

        match next {
            Some(event) => {
                self.command_loop.keyboard.unread_event(event);
                self.command_loop.keyboard.kboard.last_help_echo_event = Some(event);
            }
            None => {
                if let Some(fid) = frame_id
                    && let Some(frame) = Value::registered_frame(fid.0)
                {
                    self.command_loop
                        .keyboard
                        .unread_event(Self::make_help_echo_event(
                            frame,
                            Value::NIL,
                            Value::NIL,
                            Value::NIL,
                            Value::fixnum(0),
                        ));
                }
                self.command_loop.keyboard.kboard.last_help_echo_event = None;
            }
        }
    }

    /// GNU `frame_make_pointer_invisible` (`src/frame.c:6973-6985`):
    /// when `make-pointer-invisible` is non-nil and the selected frame's owning
    /// root frame is a live graphical frame, notify the GUI host on the
    /// Visible -> Invisible edge and record the frame invisible only after the
    /// host accepts the transition (so a transient refusal retries on the next
    /// keypress). Child frames share their root frame's native window and OS
    /// pointer, so pointer visibility is tracked once on the root frame.
    #[doc(hidden)]
    pub fn make_selected_frame_pointer_invisible(&mut self) {
        use crate::emacs_core::eval::data::window_state::FramePointerVisibility;

        if !self
            .special_variable_value_by_id(neovm_value::intern::WellKnown::MakePointerInvisible.id())
            .is_some_and(Value::is_truthy)
        {
            return;
        }
        let Some(selected_fid) = self.frames.selected_frame().map(|frame| frame.id) else {
            return;
        };
        let Some(root_fid) = self.frames.root_frame_id(selected_fid) else {
            return;
        };
        let should_hide = self.frames.get(root_fid).is_some_and(|frame| {
            frame.effective_window_system().is_some()
                && frame.pointer_visibility != FramePointerVisibility::Invisible
        });
        if !should_hide {
            return;
        }
        match self.frame_host(
            crate::emacs_core::eval::frame_host::FrameHostRequest::PointerVisible {
                frame: root_fid.0,
                visible: false,
            },
        ) {
            Ok(_) => {
                if let Some(frame) = self.frames.get_mut(root_fid) {
                    frame.pointer_visibility = FramePointerVisibility::Invisible;
                }
            }
            Err(error) => {
                tracing::debug!(
                    frame = root_fid.0,
                    ?error,
                    "display host refused hiding pointer while typing; will retry on next keypress"
                );
            }
        }
    }

    #[doc(hidden)]
    pub fn note_mouse_move_for_frame(
        &mut self,
        frame_id: Option<neovm_value::display_vocab::FrameId>,
        x: i64,
        y: i64,
    ) {
        use crate::emacs_core::eval::data::window_state::FramePointerVisibility;

        // GNU `frame_make_pointer_visible` (`src/frame.c:6988-6998`):
        // mouse movement restores pointer visibility unconditionally (even if
        // `make-pointer-invisible` was cleared after the pointer was hidden).
        // Child frames share their root frame's native window and OS pointer,
        // so normalize to the owning root frame as the single source of truth.
        let target_fid = frame_id.or_else(|| self.frames.selected_frame().map(|f| f.id));
        let root_fid = target_fid.and_then(|fid| self.frames.root_frame_id(fid));
        let needs_restore = root_fid.and_then(|fid| {
            let frame = self.frames.get(fid)?;
            (frame.pointer_visibility != FramePointerVisibility::Visible)
                .then(|| (fid, frame.effective_window_system().is_some()))
        });
        if let Some((fid, is_gui)) = needs_restore {
            let accepted = if is_gui {
                match self.frame_host(
                    crate::emacs_core::eval::frame_host::FrameHostRequest::PointerVisible {
                        frame: fid.0,
                        visible: true,
                    },
                ) {
                    Ok(_) => true,
                    Err(error) => {
                        tracing::debug!(
                            frame = fid.0,
                            ?error,
                            "display host refused restoring pointer visibility on mouse move; will retry"
                        );
                        false
                    }
                }
            } else {
                true
            };
            if accepted && let Some(frame) = self.frames.get_mut(fid) {
                frame.pointer_visibility = FramePointerVisibility::Visible;
            }
        }
        self.record_mouse_pixel_position(frame_id, x, y);
        self.queue_mouse_help_echo_update(frame_id, x, y);
    }

    #[doc(hidden)]
    pub fn note_mouse_move_input_event(&mut self, x: f32, y: f32, target_frame_id: u64) {
        self.note_mouse_move_for_frame(
            self.resolve_input_frame_id(target_frame_id),
            x.round() as i64,
            y.round() as i64,
        );
    }

    /// Which glyph a mouse position means: `mouse-prefer-closest-glyph`.
    pub fn mouse_glyph_choice(&self) -> crate::emacs_core::eval::data::shown_rows::GlyphChoice {
        use crate::emacs_core::eval::data::shown_rows::GlyphChoice;
        let closest = self
            .variables()
            .value_in_buffer(
                self.edit.buffers.current_buffer(),
                intern("mouse-prefer-closest-glyph"),
            )
            .is_some_and(|value| value.is_truthy());
        if closest {
            GlyphChoice::Closest
        } else {
            GlyphChoice::Under
        }
    }

    /// The `(STRING . INDEX)` of a posn on a graphical window.
    pub fn window_posn_string(
        &self,
        posn: &crate::emacs_core::eval::data::shown_rows::WindowPosn<'_>,
    ) -> Option<Value> {
        let (root, index) = posn.string?;
        let object = self.materialize(root).ok()?.value();
        Some(Value::cons(object, Value::fixnum(i64::from(index))))
    }

    /// The image of a posn on a graphical window.
    pub fn window_posn_image(
        &self,
        posn: &crate::emacs_core::eval::data::shown_rows::WindowPosn<'_>,
    ) -> PosnImage {
        self.posn_image(posn.image, posn.dx, posn.dy)
    }

    /// The image of a posn on a tab, header or mode line.
    pub fn chrome_line_image(
        &self,
        hit: &crate::emacs_core::eval::data::window_state::ChromeLineHit<'_>,
    ) -> PosnImage {
        self.posn_image(hit.image, hit.dx, hit.dy)
    }

    fn posn_image(&self, spec: Option<&ImageSpecRoot>, dx: i64, dy: i64) -> PosnImage {
        spec.and_then(|spec| self.materialize(spec.root()).ok())
            .map_or_else(PosnImage::default, |spec| {
                PosnImage::at(spec.value(), ImagePixel::new(dx, dy))
            })
    }

    fn mouse_fine_grained_tracking_enabled(&self) -> bool {
        let fine_grained = self
            .variables()
            .value_in_buffer(
                self.edit.buffers.current_buffer(),
                intern("mouse-fine-grained-tracking"),
            )
            .unwrap_or(Value::NIL)
            .is_truthy();
        if fine_grained {
            return true;
        }
        // GNU `remember_mouse_glyph` (`src/xdisp.c:2800`) also uses 1x1 pixel
        // boxes when `window-resize-pixelwise` is non-nil.
        self.variables()
            .value_in_buffer(
                self.edit.buffers.current_buffer(),
                intern("window-resize-pixelwise"),
            )
            .unwrap_or(Value::NIL)
            .is_truthy()
    }

    /// GNU `note_mouse_movement` + `remember_mouse_glyph`
    /// (`src/pgtkterm.c:5899-5947`, `src/xdisp.c:2789-2820`): motion that stays
    /// inside the remembered glyph on the same frame is not a movement; motion
    /// off it remembers the new glyph and sets `f->mouse_moved`.
    fn note_mouse_glyph(&mut self, x: f32, y: f32, target_frame_id: u64) {
        use crate::emacs_core::eval::data::command_loop::{
            FrameMouseMotion, LastMouseMotionGlyph, UnreadMotion,
        };
        let Some(frame_id) = self.resolve_input_frame_id(target_frame_id) else {
            self.forget_mouse_motion();
            return;
        };
        let Some(frame) = self.frames.get(frame_id) else {
            self.forget_mouse_motion();
            return;
        };
        let px = x.round() as i64;
        let py = y.round() as i64;
        let fine_grained = self.mouse_fine_grained_tracking_enabled();

        if let Some(prev) = frame.mouse_motion.glyph
            && prev.contains(px, py)
            && (!fine_grained || (prev.width <= 1 && prev.height <= 1))
        {
            return;
        }

        let (rx, ry, rw, rh) = if fine_grained {
            (px, py, 1, 1)
        } else {
            let presented_rect = match Self::lookup_presented_hit(
                frame,
                PresentedCoordMatch::ExactF32(x, y),
                self,
            ) {
                PresentedHitLookup::LiveWindow { hit, .. } => {
                    hit.text_position().and_then(|point| {
                        let bounds = point.bounds();
                        let bx = bounds.x().floor() as i64;
                        let by = bounds.y().floor() as i64;
                        let bw = bounds.width().ceil().max(1.0) as i64;
                        let bh = bounds.height().ceil().max(1.0) as i64;
                        (px >= bx
                            && px < bx.saturating_add(bw)
                            && py >= by
                            && py < by.saturating_add(bh))
                        .then_some((bx, by, bw, bh))
                    })
                }
                PresentedHitLookup::Absent
                | PresentedHitLookup::FrameRegion { .. }
                | PresentedHitLookup::DeletedWindow => None,
            };
            presented_rect.unwrap_or_else(|| {
                let cw = frame.char_width.max(1.0).round() as i64;
                let ch = frame.char_height.max(1.0).round() as i64;
                (px.div_euclid(cw) * cw, py.div_euclid(ch) * ch, cw, ch)
            })
        };

        // One remembered glyph per display (GNU `last_mouse_glyph_frame`):
        // motion on this frame forgets any other frame's rectangle.
        self.forget_mouse_motion();
        if let Some(frame) = self.frames.get_mut(frame_id) {
            frame.mouse_motion = FrameMouseMotion {
                glyph: Some(LastMouseMotionGlyph {
                    x: rx,
                    y: ry,
                    width: rw,
                    height: rh,
                }),
                unread: UnreadMotion::Pending,
            };
        }
    }

    /// GNU `some_mouse_moved` and the position hook that answers it: whether
    /// the frame has motion Lisp has not read, which this reads.  Motion that
    /// names no live frame has no glyph to stay inside of, so it is reported.
    fn take_unread_mouse_motion(&mut self, target_frame_id: u64) -> bool {
        use crate::emacs_core::eval::data::command_loop::UnreadMotion;
        let Some(frame_id) = self.resolve_input_frame_id(target_frame_id) else {
            return true;
        };
        let Some(frame) = self.frames.get_mut(frame_id) else {
            return true;
        };
        std::mem::take(&mut frame.mouse_motion.unread) == UnreadMotion::Pending
    }

    /// Forget the pointer's glyph on every frame, as GNU clears
    /// `last_mouse_glyph_frame` (the next motion reports a movement).
    fn forget_mouse_motion(&mut self) {
        for frame_id in self.frames.frame_list() {
            if let Some(frame) = self.frames.get_mut(frame_id) {
                frame.mouse_motion = Default::default();
            }
        }
    }

    /// A button, scroll or touch event ends the motion before it: "any
    /// subsequent mouse-movement Emacs events should reflect only motion after
    /// the ButtonPress" (GNU w32term.c and xterm.c).
    fn note_button_for_mouse_motion(&mut self) {
        use crate::emacs_core::eval::data::command_loop::GlyphAfterButton;
        for frame_id in self.frames.frame_list() {
            if let Some(frame) = self.frames.get_mut(frame_id) {
                frame.mouse_motion.after_button(GlyphAfterButton::HOST);
            }
        }
    }

    /// A button event also says where the pointer is, which is what
    /// `mouse-position` answers with; it is not a movement.
    fn note_mouse_button_input_event(&mut self, x: f32, y: f32, target_frame_id: u64) {
        self.note_button_for_mouse_motion();
        self.record_mouse_pixel_position(
            self.resolve_input_frame_id(target_frame_id),
            x.round() as i64,
            y.round() as i64,
        );
    }

    #[doc(hidden)]
    pub fn handle_help_echo_event(
        &mut self,
        event: Value,
        idle_policy: IdleTransitionPolicy,
    ) -> Result<bool, neovm_value::error::Flow> {
        let Some(parts) = neovm_value::value::list_to_vec(&event) else {
            return Ok(false);
        };
        if parts.len() != 6 {
            return Ok(false);
        }
        let head = parts[0];
        if !head.is_symbol_named("help-echo", self.symbol_mode()) {
            return Ok(false);
        }

        self.show_help_echo_with_idle_policy(parts[2], parts[3], parts[4], parts[5], idle_policy)?;
        Ok(true)
    }

    /// Resolve and publish GNU `show_help_echo` state for mouse regions and
    /// native menus through one path.
    #[doc(hidden)]
    pub fn show_help_echo(
        &mut self,
        help: Value,
        window: Value,
        object: Value,
        pos: Value,
    ) -> Result<(), neovm_value::error::Flow> {
        self.show_help_echo_with_idle_policy(
            help,
            window,
            object,
            pos,
            IdleTransitionPolicy::Manage,
        )
    }

    #[doc(hidden)]
    pub fn show_help_echo_with_idle_policy(
        &mut self,
        mut help: Value,
        window: Value,
        object: Value,
        pos: Value,
        idle_policy: IdleTransitionPolicy,
    ) -> Result<(), neovm_value::error::Flow> {
        // User help callbacks may run while the GUI invalidates this intent.
        // Preserve the starting context, not the callback-completion context.
        // Root the incoming Values across the hop: callers such as
        // `TtyMenuHelpUpdate::publish` pass freshly allocated strings and
        // mouse help-echo passes values from mutable buffer/overlay properties.
        let tooltip_generation = self.routed_host_hop(&[help, window, object, pos][..], |ctx| {
            ctx.tooltip_generation_host()
        })?;
        if !help.is_nil() && !help.is_string() {
            help = if self.function_value_is_callable(&help) {
                self.funcall_general(help, vec![window, object, pos])?
            } else {
                self.eval_value(&help)?
            };
            if !help.is_nil() && !help.is_string() {
                return Ok(());
            }
        }

        help = self.fixup_help_echo_message(help)?;

        if help.is_string() {
            help = self.substitute_help_echo_command_keys(help)?;
            // Carry the originating native input context through Lisp's timer,
            // not the context that happens to be current when the timer fires.
            if let Some(generation) = tooltip_generation {
                let copied = Value::heap_string(help.as_lisp_string().unwrap().clone());
                if let Some(properties) =
                    neovm_value::value::get_string_text_properties_for_value(help)
                {
                    neovm_value::value::set_string_text_properties_for_value(copied, properties);
                }
                let len = copied.as_lisp_string().unwrap().schars();
                if len > 0 {
                    neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
                        self,
                        Value::fixnum(0),
                        Value::fixnum(len as i64),
                        Value::symbol("neomacs-tooltip-generation"),
                        Value::fixnum(generation.raw() as i64),
                        copied,
                    )?;
                }
                help = copied;
            }
        }

        let show_help_function = self
            .builtin_var_value_by_name("show-help-function")
            .unwrap_or(Value::NIL);
        if self.function_value_is_callable(&show_help_function) {
            let _ = self.funcall_general(show_help_function, vec![help])?;
        } else if let Some(message) = help.as_lisp_string() {
            self.set_current_message(Some(message.clone()));
            self.redisplay()?;
        } else {
            self.clear_current_message()?;
        }

        idle_policy.resume_idle(self);
        Ok(())
    }

    #[doc(hidden)]
    pub fn fixup_help_echo_message(
        &mut self,
        help: Value,
    ) -> Result<Value, neovm_value::error::Flow> {
        // GNU `show_help_echo` applies `mouse-fixup-help-message` whenever the
        // resolved help text is a string; it is not conditional on whether the
        // current runtime is actively polling host input.
        if help.as_utf8_str().is_none() {
            return Ok(help);
        }

        match self.obarray.symbol_function("mouse-fixup-help-message") {
            Some(function)
                if !crate::emacs_core::autoload::is_autoload_value(
                    &function,
                    self.symbol_mode(),
                ) =>
            {
                self.funcall_general(Value::symbol("mouse-fixup-help-message"), vec![help])
            }
            _ => Ok(help),
        }
    }

    #[doc(hidden)]
    pub fn substitute_help_echo_command_keys(
        &mut self,
        help: Value,
    ) -> Result<Value, neovm_value::error::Flow> {
        if help.is_nil() || help.as_utf8_str().is_none() {
            return Ok(help);
        }

        // GNU keyboard.c:2221-2226 inspects only the first character,
        // and skips the property lookup for an empty help string.
        if help
            .as_lisp_string()
            .is_some_and(|string| string.schars() > 0)
        {
            let inhibit = neovm_edit::emacs_core::textprop::builtin_get_text_property_in_state(
                self.variables(),
                &self.edit.buffers,
                &[
                    Value::fixnum(0),
                    Value::symbol("help-echo-inhibit-substitution"),
                    help,
                ],
            )?;
            if inhibit.is_truthy() {
                return Ok(help);
            }
        }

        match self.obarray.symbol_function("substitute-command-keys") {
            Some(function)
                if !crate::emacs_core::autoload::is_autoload_value(
                    &function,
                    self.symbol_mode(),
                ) =>
            {
                self.funcall_general(Value::symbol("substitute-command-keys"), vec![help])
            }
            _ => Ok(help),
        }
    }

    /// The number of clicks in a row, when a button goes down or the wheel
    /// turns at the frame-relative POINT.
    fn count_mouse_press(
        &mut self,
        source: ClickSource,
        point: (f32, f32),
        target_frame_id: u64,
        time: EventTime,
    ) -> ClickCount {
        let on_window_system = self
            .event_frame_id(target_frame_id)
            .and_then(|frame_id| self.frames.get(frame_id))
            .is_some_and(|frame| frame.effective_window_system().is_some());
        let fuzz = self.double_click_fuzz();
        let fuzz = if on_window_system {
            fuzz
        } else {
            fuzz.in_characters()
        };
        let limit = DoubleClickTime::from_value(
            self.eval_symbol("double-click-time").unwrap_or(Value::NIL),
        );
        let place = ClickPoint::new(point.0, point.1);
        self.command_loop
            .keyboard
            .kboard
            .mouse
            .count(source, place, time, fuzz, limit)
    }

    fn double_click_fuzz(&self) -> ClickFuzz {
        ClickFuzz::new(
            self.eval_symbol("double-click-fuzz")
                .ok()
                .and_then(|fuzz| fuzz.as_fixnum())
                .unwrap_or(3),
        )
    }

    /// The event for BUTTON going down (GNU `make_lispy_event`,
    /// src/keyboard.c:6600-6620).
    fn mouse_press_event(
        &mut self,
        button: MouseButton,
        modifiers: Modifiers,
        point: (f32, f32),
        target_frame_id: u64,
        time: EventTime,
        position: Value,
    ) -> Value {
        self.command_loop.keyboard.kboard.mouse.reset_pixel_scroll();
        let count =
            self.count_mouse_press(ClickSource::Button(button), point, target_frame_id, time);
        let line_number_cols = self
            .event_frame_id(target_frame_id)
            .and_then(|frame_id| self.frames.get(frame_id))
            .map_or(0, |frame| {
                Self::line_number_cols(frame, frame.selected_window)
            });
        self.command_loop.keyboard.kboard.mouse.hold(
            button,
            copy_position(position),
            ClickPoint::new(point.0, point.1),
            line_number_cols,
        );
        self.make_mouse_event(button, &modifiers, ButtonGesture::Down(position), count)
    }

    fn line_number_cols(
        frame: &crate::emacs_core::eval::data::window_state::Frame,
        window: neovm_edit::emacs_core::display_metrics::WindowId,
    ) -> i64 {
        frame
            .redisplay_snapshot(window)
            .map_or(0, |snapshot| snapshot.line_number_cols)
    }

    /// The event for BUTTON going up: a click or a drag, or nothing when the
    /// press was not seen (GNU `make_lispy_event`, src/keyboard.c:6622-6745).
    fn mouse_release_event(
        &mut self,
        button: MouseButton,
        modifiers: Modifiers,
        point: (f32, f32),
        target_frame_id: u64,
        time: EventTime,
        position: Value,
    ) -> Result<Option<Value>, neovm_value::error::Flow> {
        let place = ClickPoint::new(point.0, point.1);
        let mouse = &mut self.command_loop.keyboard.kboard.mouse;
        mouse.reset_pixel_scroll();
        let Some(press) = mouse.release(button, place) else {
            return Ok(None);
        };
        let suppress_drag = mouse.take_drag_suppression();
        let start = press.start;
        let same_window = position_slot(start, 0) == position_slot(position, 0);
        let same_part = position_slot(start, 1) == position_slot(position, 1);
        // The text can also have moved away under the mouse: by scrolling, and
        // then it is a drag, or because the line numbers became wider. If a
        // GUI tab bar or tool bar changed height since the press
        // (`ignore_mouse_drag_p`, `src/keyboard.c:6637-6638`), treat the
        // release as a click instead of a drag.
        let dragged = !suppress_drag
            && (self.double_click_fuzz().dragged(press.place, place)
                || (same_window && !same_part && !self.line_numbers_moved_text(&press, position)));
        let gesture = if dragged {
            self.command_loop.keyboard.kboard.mouse.end_drag();
            ButtonGesture::Drag {
                start,
                end: position,
            }
        } else if same_window && same_part {
            ButtonGesture::Click(position)
        } else {
            ButtonGesture::Click(
                self.position_in_pressed_window(&press, target_frame_id, time)?
                    .unwrap_or(position),
            )
        };
        Ok(Some(self.make_mouse_event(
            button,
            &modifiers,
            gesture,
            press.count,
        )))
    }

    /// Whether the text at the mouse differs only because the line numbers
    /// changed their width since the press (GNU `line_number_mode_hscroll`).
    fn line_numbers_moved_text(&self, press: &ReleasedButton, position: Value) -> bool {
        let (Some(before), Some(start), Some(end)) = (
            press.line_number_cols,
            position_slot(press.start, 6),
            position_slot(position, 6),
        ) else {
            return false;
        };
        if !start.is_cons() || !end.is_cons() || start.cons_car() != end.cons_car() {
            return false;
        }
        let now = position_slot(position, 0)
            .and_then(|window| window.as_window_id())
            .map(neovm_edit::emacs_core::display_metrics::WindowId)
            .and_then(|window| {
                let frame = self.frames.find_window_frame_id(window)?;
                Some(Self::line_number_cols(self.frames.get(frame)?, window))
            });
        now.is_some_and(|now| now != before)
    }

    /// Another window, or another part of one, came under the mouse while the
    /// button was down, although the mouse did not move. The click is still for
    /// the window of the press: return the position there.
    fn position_in_pressed_window(
        &mut self,
        press: &ReleasedButton,
        target_frame_id: u64,
        time: EventTime,
    ) -> Result<Option<Value>, neovm_value::error::Flow> {
        let on_text = position_slot(press.start, 1).is_some_and(|part| part.is_fixnum());
        let window = position_slot(press.start, 0).filter(|window| {
            window.as_window_id().is_some_and(|id| {
                self.frames
                    .find_window_frame_id(neovm_edit::emacs_core::display_metrics::WindowId(id))
                    .is_some()
            })
        });
        let (true, Some(window), Some(frame_id)) =
            (on_text, window, self.event_frame_id(target_frame_id))
        else {
            return Ok(None);
        };
        if !self.obarray().fboundp("window-edges") {
            return Ok(None);
        }
        let edges = self.funcall_general(
            Value::symbol("window-edges"),
            vec![window, Value::T, Value::NIL, Value::T],
        )?;
        let edge = |index| position_slot(edges, index).and_then(|edge| edge.as_fixnum());
        let (Some(left), Some(top), Some(right), Some(bottom)) =
            (edge(0), edge(1), edge(2), edge(3))
        else {
            return Ok(None);
        };
        let inside = |at: i64, first: i64, end: i64| at.min(end - 1).max(first);
        let x = inside(press.place.x(), left, right);
        let y = inside(press.place.y(), top, bottom);
        let position = self.funcall_general(
            Value::symbol("posn-at-x-y"),
            vec![
                Value::fixnum(x),
                Value::fixnum(y),
                Value::make_frame(frame_id.0),
            ],
        )?;
        // `posn-at-x-y` has the time 0; this is the position of an event. It
        // answers nil for a window that was not displayed yet.
        let mut slots = neovm_value::value::list_to_vec(&position).unwrap_or_default();
        Ok(Some(match slots.get_mut(3) {
            Some(timestamp) => {
                *timestamp = event_timestamp(time);
                Value::list(slots)
            }
            None => Self::make_mouse_position(x as f32, y as f32, frame_id.0, time, self),
        }))
    }

    /// The event for one use of a toolkit scroll bar.
    fn scroll_bar_event(
        &mut self,
        event: neomacs_display_protocol::ScrollBarEvent,
        modifiers: &Modifiers,
        window: neovm_edit::emacs_core::display_metrics::WindowId,
        time: EventTime,
    ) -> Value {
        use neomacs_display_protocol::ScrollBarButtonPhase;
        // `make_scroll_bar_position` (src/keyboard.c:6114).
        let position = Value::list(vec![
            Value::make_window(window.0),
            Value::symbol(event.axis.area_symbol()),
            Value::cons(
                Value::fixnum(event.ratio.portion),
                Value::fixnum(event.ratio.whole),
            ),
            event_timestamp(time),
            Value::symbol(<&'static str>::from(event.part())),
        ]);
        let gesture = match event.toolkit.button_phase() {
            ScrollBarButtonPhase::Click => ButtonGesture::Click(position),
            ScrollBarButtonPhase::Press => ButtonGesture::Down(position),
        };
        // The toolkit counts no clicks and names no button.
        self.make_mouse_event(MouseButton::Left, modifiers, gesture, ClickCount::SINGLE)
    }

    /// GNU's three shapes of a button event: `(HEAD START END)` for a drag,
    /// `(HEAD POSITION COUNT)` for more than one click, `(HEAD POSITION)`.
    fn make_mouse_event(
        &mut self,
        button: MouseButton,
        modifiers: &Modifiers,
        gesture: ButtonGesture,
        count: ClickCount,
    ) -> Value {
        let stem = match button {
            MouseButton::Left => "mouse-1",
            MouseButton::Middle => "mouse-2",
            MouseButton::Right => "mouse-3",
            MouseButton::Button4 => "mouse-4",
            MouseButton::Button5 => "mouse-5",
        };
        let mut name = String::new();
        Self::append_modifier_prefix(modifiers, &mut name);
        name.push_str(count.modifier());
        name.push_str(gesture.modifier());
        name.push_str(stem);
        let head = self.mouse_click_head(stem, &name);
        match gesture {
            ButtonGesture::Drag { start, end } => Value::list(vec![head, start, end]),
            ButtonGesture::Down(position) | ButtonGesture::Click(position)
                if count.is_multiple() =>
            {
                Value::list(vec![head, position, count.value()])
            }
            ButtonGesture::Down(position) | ButtonGesture::Click(position) => {
                Value::list(vec![head, position])
            }
        }
    }

    /// Active platform policy for touchpad pixel-scroll coalescing.
    ///
    /// On the macOS/NS surface, GNU `src/nsterm.m:7828-7882` uses a single
    /// `lineHeight` for both vertical and horizontal touchpad scrolling:
    /// `ns-mwheel-line-height` when it is a positive fixnum, otherwise the
    /// target frame's default line pixel height (never `char_width`), along
    /// with `ns-use-mwheel-acceleration` for multi-line bursts. It counts the
    /// lines whether or not `mwheel-coalesce-scroll-events` is set. Off the NS
    /// surface, `ns-mwheel-line-height` is ignored so shared init files cannot
    /// affect X11/Wayland/Windows scrolling.
    fn pixel_scroll_coalesce_policy(&self, target_frame_id: u64) -> PixelScrollCoalescePolicy {
        let coalesce = self
            .visible_variable_value_or_nil("mwheel-coalesce-scroll-events")
            .is_truthy();
        let (col_width, default_line_height) = self
            .event_frame_id(target_frame_id)
            .and_then(|frame_id| self.frames.get(frame_id))
            .map_or((8.0, 16.0), |frame| {
                (
                    f64::from(frame.char_width.max(1.0)),
                    f64::from(frame.char_height.max(1.0)),
                )
            });
        if crate::platform_surface::platform_surface()
            == crate::platform_surface::PlatformSurface::Ns
        {
            let line_height = self
                .visible_variable_value_or_nil("ns-mwheel-line-height")
                .as_fixnum()
                .filter(|&n| n > 0)
                .map_or(default_line_height, |n| n as f64);
            let accelerate = self
                .visible_variable_value_or_nil("ns-use-mwheel-acceleration")
                .is_truthy();
            let delta_factor = self.scroll_input_policy().ns_pixel_delta_factor();
            return PixelScrollCoalescePolicy::NsTouchpad {
                line_height,
                accelerate,
                delta_factor,
                emission: if coalesce {
                    NsTouchpadEmission::WholeLines
                } else {
                    NsTouchpadEmission::EveryDelta
                },
            };
        }
        if !coalesce {
            return PixelScrollCoalescePolicy::Uncoalesced;
        }
        PixelScrollCoalescePolicy::IndependentAxes {
            col_width,
            line_height: default_line_height,
        }
    }

    /// The pixels in a wheel click's fifth element, as in GNU's `list3` at
    /// `src/nsterm.m:7918`.
    ///
    /// GNU also adds them while `mwheel-coalesce-scroll-events` is nil. That
    /// is the state `pixel-scroll-precision-mode` sets, which `neo-win.el`
    /// turns on at startup and GNU does not. The mode scrolls by these pixels,
    /// and macOS reports a slow click as a tenth of a line, so a click would
    /// move the text by one pixel instead of one line.
    fn wheel_travel_pixels(
        &self,
        travel: Option<WheelTravel>,
        target_frame_id: u64,
    ) -> Option<(f64, f64)> {
        let travel = travel?;
        if self
            .visible_variable_value_or_nil("mwheel-coalesce-scroll-events")
            .is_nil()
        {
            return None;
        }
        let frame = self.frames.get(self.event_frame_id(target_frame_id)?)?;
        Some(travel.pixels(
            frame.char_width,
            frame.char_height,
            self.scroll_input_policy().ns_pixel_delta_factor(),
        ))
    }

    fn wheel_event_head(
        &mut self,
        direction: WheelDirection,
        modifiers: &Modifiers,
        clicks: ClickCount,
    ) -> Value {
        let mut name = String::new();
        Self::append_modifier_prefix(modifiers, &mut name);
        name.push_str(clicks.modifier());
        name.push_str(direction.event_name());
        self.mouse_click_head(direction.event_name(), &name)
    }

    /// The head of a mouse click event. GNU `modify_event_symbol` marks the
    /// base stem as `mouse-click` and `apply_modifiers` copies that kind to
    /// every derived head (`src/keyboard.c:7806-7823`, `7653-7670`). The key
    /// for the area reads it (`src/keyboard.c:11403-11406`).
    fn mouse_click_head(&mut self, stem: &str, head: &str) -> Value {
        for name in [stem, head] {
            Self::mark_event_head_kind(self, name, EventHeadKind::MouseClick);
        }
        Value::from_sym_id(intern(head))
    }

    /// GNU `Fput (symbol, Qevent_kind, kind)` for a synthesized event head.
    fn mark_event_head_kind(eval: &mut Self, head: &str, kind: EventHeadKind) {
        let key = intern("event-kind");
        let _ = eval
            .obarray_mut()
            .put_property_id(intern(head), key, kind.symbol());
    }

    #[doc(hidden)]
    pub fn event_position(event: &Value, mode: SymbolMode) -> Option<Value> {
        let event_slots = neovm_value::value::list_to_vec(event)?;
        let position = *event_slots.get(1)?;
        let position_slots = neovm_value::value::list_to_vec(&position)?;
        if position_slots.len() >= 4 || Self::event_position_area(&position, mode).is_some() {
            Some(position)
        } else {
            None
        }
    }

    /// The position whose keymaps a sequence is read with: that of a click it
    /// begins with. The key for the click's area may come first. GNU
    /// `active_maps` (src/keyboard.c).
    #[doc(hidden)]
    pub fn key_sequence_lookup_position(events: &[Value], mode: SymbolMode) -> Option<Value> {
        let (first, rest) = events.split_first()?;
        Self::event_position(first, mode).or_else(|| {
            let position = Self::event_position(rest.first()?, mode)?;
            let area = Self::event_position_area(&position, mode)?;
            (mode.unwrap(*first) == mode.unwrap(area)).then_some(position)
        })
    }

    #[doc(hidden)]
    pub fn key_sequence_target_buffer_id(
        events: &[Value],
        frames: &crate::emacs_core::eval::data::window_state::FrameManager,
        mode: SymbolMode,
    ) -> Option<neovm_edit::buffer::BufferId> {
        let position = Self::key_sequence_lookup_position(events, mode)?;
        let slots = neovm_value::value::list_to_vec(&position)?;
        let first = *slots.first()?;
        let wid = first.as_window_id()?;
        let window_id = neovm_edit::emacs_core::display_metrics::WindowId(wid);

        for frame_id in frames.frame_list() {
            let Some(frame) = frames.get(frame_id) else {
                continue;
            };
            let Some(window) = frame.find_window(window_id) else {
                continue;
            };
            if let Some(buffer_id) = window.buffer_id() {
                return Some(buffer_id);
            }
        }

        None
    }

    /// Element `index` of a proper Lisp list; `None` for a shorter or
    /// improper list (the `list_to_vec` contract).
    #[doc(hidden)]
    pub fn list_slot(list: &Value, index: usize) -> Option<Value> {
        neovm_value::value::list_to_vec(list)?.get(index).copied()
    }

    #[doc(hidden)]
    pub fn event_position_area(position: &Value, mode: SymbolMode) -> Option<Value> {
        let area_or_pos = Self::list_slot(position, 1)?;
        match mode.unwrap(area_or_pos).kind() {
            ValueKind::Symbol(_) => Some(area_or_pos),
            ValueKind::Cons => {
                let head = area_or_pos.cons_car();
                head.as_symbol_name(mode).map(|_| head)
            }
            _ => None,
        }
    }

    /// The key that GNU `read_key_sequence` puts before `key`
    /// (src/keyboard.c:11389-11505), such as `mode-line`.
    fn mouse_area_key(&self, key: ProvenancedKey) -> Option<MouseAreaKey> {
        let event = &key.event;
        if !event.is_cons() {
            return None;
        }
        let mode = self.symbol_mode();
        let area = Self::list_slot(&Self::list_slot(event, 1)?, 1)?;
        let area_name = area.as_symbol_name(mode)?;
        let kind = event
            .cons_car()
            .as_symbol_name(mode)
            .and_then(|name| {
                self.obarray()
                    .get_property_id(intern(name), intern("event-kind"))
            })
            .and_then(|kind| kind.as_symbol_name(mode));
        if let Some("mouse-click" | "touchscreen") = kind {
            return Some(MouseAreaKey::Click(area));
        }
        // A function in a translation map may return another event of a bar,
        // such as a movement, without wanting the key.
        if key.origin.admits_bar_area_prefix()
            && matches!(area_name, "menu-bar" | "tool-bar" | "tab-bar")
        {
            Some(MouseAreaKey::Bar(area))
        } else {
            None
        }
    }

    /// `keys` with a key for the area before each mouse event that has not
    /// got one in this read. `None` if there is no such event. Each key's
    /// own [`KeyEventOrigin`] decides whether bar-area expansion applies.
    fn expand_mouse_areas(&mut self, keys: &[ProvenancedKey]) -> Option<Vec<ProvenancedKey>> {
        if keys.is_empty() {
            return None;
        }
        let mut expanded = Vec::with_capacity(keys.len() + 1);
        for &key in keys {
            let mut pushed_key = key;
            let sequence = &self.command_loop.keyboard.kboard.current_key_sequence;
            if !sequence.is_expanded(&key.event)
                && let Some(area_key) = self.mouse_area_key(key)
            {
                match area_key {
                    MouseAreaKey::Click(area) => {
                        expanded.push(ProvenancedKey::new(area, KeyEventOrigin::SyntheticArea));
                    }
                    // Lisp sees that the event has been expanded: GNU makes
                    // the area a list. GNU `src/keyboard.c:11496-11504` also
                    // shifts the bar event to `keybuf[t + 1]` without shifting
                    // `used_mouse_menu_history`, so replay publishes the
                    // expanded event to `last-nonmenu-event` while
                    // `mock_input = t + 2` prevents repeated expansion.
                    MouseAreaKey::Bar(area) => {
                        expanded.push(ProvenancedKey::new(area, KeyEventOrigin::SyntheticArea));
                        if let Some(position) = Self::list_slot(&key.event, 1) {
                            position.cons_cdr().set_car(Value::list(vec![area]));
                        }
                        pushed_key = ProvenancedKey::new(key.event, KeyEventOrigin::Translation);
                    }
                }
                self.command_loop
                    .keyboard
                    .kboard
                    .current_key_sequence
                    .mark_expanded(key.event);
            }
            expanded.push(pushed_key);
        }
        (expanded.len() != keys.len()).then_some(expanded)
    }

    #[doc(hidden)]
    pub fn mouse_event_symbol_name(event: &Value, mode: SymbolMode) -> Option<String> {
        match mode.unwrap(*event).kind() {
            ValueKind::Symbol(_) => event.as_symbol_name(mode).map(str::to_owned),
            ValueKind::Cons => {
                let slots = neovm_value::value::list_to_vec(event)?;
                slots.first()?.as_symbol_name(mode).map(str::to_owned)
            }
            _ => None,
        }
    }

    #[doc(hidden)]
    pub fn rewrite_mouse_event_symbol(
        event: Value,
        symbol_name: &str,
        mode: SymbolMode,
    ) -> Option<Value> {
        match mode.unwrap(event).kind() {
            ValueKind::Symbol(_) => Some(Value::from_sym_id(intern(symbol_name))),
            ValueKind::Cons => {
                let mut slots = neovm_value::value::list_to_vec(&event)?;
                let head = slots.first_mut()?;
                head.as_symbol_name(mode)?;
                *head = Value::from_sym_id(intern(symbol_name));
                Some(Value::list(slots))
            }
            _ => None,
        }
    }

    #[doc(hidden)]
    fn simplify_mouse_event_once(
        event: Value,
        mode: SymbolMode,
    ) -> Option<(MouseEventFallbackStep, Option<Value>)> {
        let symbol_name = Self::mouse_event_symbol_name(&event, mode)?;
        let (modifier_prefix, base) =
            neovm_value::keyboard_pure::split_symbol_modifiers(&symbol_name);
        let mut rewritten_name = modifier_prefix;

        let rewritten_base = if let Some(rest) = base.strip_prefix("triple-") {
            rewritten_name.push_str("double-");
            rewritten_name.push_str(rest);
            return Some((
                MouseEventFallbackStep::Rewrite,
                Self::rewrite_mouse_event_symbol(event, &rewritten_name, mode),
            ));
        } else if let Some(rest) = base.strip_prefix("double-") {
            rest
        } else if let Some(rest) = base.strip_prefix("drag-") {
            rest
        } else if base.starts_with("down-") || base.starts_with("up-") {
            return Some((MouseEventFallbackStep::Drop, None));
        } else {
            return None;
        };

        rewritten_name.push_str(rewritten_base);
        Some((
            MouseEventFallbackStep::Rewrite,
            Self::rewrite_mouse_event_symbol(event, &rewritten_name, mode),
        ))
    }

    #[doc(hidden)]
    fn resolve_undefined_mouse_sequence_fallback(
        &mut self,
        keys: &[ProvenancedKey],
        lookup_position: Option<&Value>,
    ) -> Result<Option<UndefinedMouseSequenceFallback>, neovm_value::error::Flow> {
        use super::keymap_lookup::resolve_active_key_binding;
        use crate::emacs_core::eval::keymap_lookup::DefaultBindingMode;

        let Some(last_index) = keys.len().checked_sub(1) else {
            return Ok(None);
        };
        let events: Vec<Value> = keys.iter().map(|key| key.event).collect();
        let sequence = &self.command_loop.keyboard.kboard.current_key_sequence;
        let last_event_start = sequence.last_event_start(&events);
        let has_area_key = sequence.is_expanded(&events[last_index]);
        let mut rewritten_keys = keys.to_vec();
        let mut rewritten_events = events;
        let rewritten_origin = if keys[last_index].origin.is_menu_origin() {
            KeyEventOrigin::MenuSelection
        } else {
            KeyEventOrigin::Translation
        };

        loop {
            let Some((step, rewritten_event)) =
                Self::simplify_mouse_event_once(rewritten_events[last_index], self.symbol_mode())
            else {
                return Ok(None);
            };

            match step {
                MouseEventFallbackStep::Rewrite => {
                    let Some(rewritten_event) = rewritten_event else {
                        return Ok(None);
                    };
                    rewritten_events[last_index] = rewritten_event;
                    rewritten_keys[last_index] =
                        ProvenancedKey::new(rewritten_event, rewritten_origin);
                    let resolved = resolve_active_key_binding(
                        self,
                        &rewritten_events,
                        DefaultBindingMode::Accept,
                        false,
                        lookup_position,
                    )?;
                    let lookup_is_undefined = resolved.lookup.is_nil()
                        || self.symbol_mode().unwrap(resolved.lookup)
                            == Value::symbol(UNDEFINED_SYMBOL);
                    let binding_is_undefined = resolved.binding.is_nil()
                        || self.symbol_mode().unwrap(resolved.binding)
                            == Value::symbol(UNDEFINED_SYMBOL);
                    if !(lookup_is_undefined || binding_is_undefined) {
                        if has_area_key {
                            self.command_loop
                                .keyboard
                                .kboard
                                .current_key_sequence
                                .mark_expanded(rewritten_event);
                        }
                        return Ok(Some(UndefinedMouseSequenceFallback::Rewrite {
                            keys: rewritten_keys,
                            resolved,
                        }));
                    }
                }
                MouseEventFallbackStep::Drop => {
                    rewritten_keys.truncate(last_event_start);
                    return Ok(Some(UndefinedMouseSequenceFallback::Drop {
                        retained_keys: rewritten_keys,
                    }));
                }
            }
        }
    }

    #[doc(hidden)]
    pub fn window_point(
        window: &crate::emacs_core::eval::data::window_state::Window,
    ) -> Option<i64> {
        match window {
            crate::emacs_core::eval::data::window_state::Window::Leaf { point, .. } => {
                Some(point.as_i64())
            }
            crate::emacs_core::eval::data::window_state::Window::Internal { .. } => None,
        }
    }

    #[doc(hidden)]
    /// GNU `make_lispy_position` frame branch (`src/keyboard.c:6059-6093`):
    /// when no window owns the coordinate, return a 4-element list
    /// `(FRAME POSN (X . Y) TIMESTAMP)` with `POSN` set to the internal-border
    /// part symbol whenever `internal-border-width > 0` and
    /// `drag-internal-border` is non-nil.
    fn make_frame_mouse_position(
        frame: &crate::emacs_core::eval::data::window_state::Frame,
        x: i64,
        y: i64,
        area: Option<&'static str>,
        time: EventTime,
    ) -> Value {
        let area = area.or_else(|| frame.frame_posn_internal_border_area(x, y));
        Value::list(vec![
            Value::make_frame(frame.id.0),
            area.map(Value::symbol).unwrap_or(Value::NIL),
            Value::cons(Value::fixnum(x), Value::fixnum(y)),
            event_timestamp(time),
        ])
    }

    fn make_tty_border_frame_position(
        frame_id: neovm_value::display_vocab::FrameId,
        part: crate::emacs_core::eval::data::window_state::InternalBorderPart,
        time: EventTime,
    ) -> Value {
        Value::list(vec![
            Value::make_frame(frame_id.0),
            part.area_symbol().map(Value::symbol).unwrap_or(Value::NIL),
            Value::cons(Value::fixnum(0), Value::fixnum(0)),
            event_timestamp(time),
        ])
    }

    fn mouse_posn_descriptor_value(desc: MousePosnDescriptor) -> Value {
        let area_or_pos = match desc.area {
            Some(area) => Value::symbol(area),
            None => desc.metrics.point.map(Value::fixnum).unwrap_or(Value::NIL),
        };
        let pos = desc.metrics.point.map(Value::fixnum).unwrap_or(Value::NIL);
        let col_row = match (desc.metrics.col, desc.metrics.row) {
            (Some(col), Some(row)) => Value::cons(Value::fixnum(col), Value::fixnum(row)),
            _ => Value::NIL,
        };
        let width_height = match (desc.metrics.width, desc.metrics.height) {
            (Some(width), Some(height)) => Value::cons(Value::fixnum(width), Value::fixnum(height)),
            _ => Value::NIL,
        };

        Value::list(vec![
            desc.window_or_frame,
            desc.image.area_or(area_or_pos),
            Value::cons(Value::fixnum(desc.x), Value::fixnum(desc.y)),
            event_timestamp(desc.time),
            desc.string.unwrap_or(Value::NIL),
            pos,
            col_row,
            desc.image.object(),
            Value::cons(
                Value::fixnum(desc.metrics.anchor_x.unwrap_or(0)),
                Value::fixnum(desc.metrics.anchor_y.unwrap_or(0)),
            ),
            width_height,
        ])
    }

    #[doc(hidden)]
    pub fn event_frame_id(
        &self,
        emacs_frame_id: u64,
    ) -> Option<neovm_value::display_vocab::FrameId> {
        if emacs_frame_id == 0 {
            self.frames.selected_frame().map(|frame| frame.id)
        } else {
            Some(neovm_value::display_vocab::FrameId(emacs_frame_id))
        }
    }

    #[doc(hidden)]
    pub fn event_frame_value(&self, emacs_frame_id: u64) -> Value {
        // A queued toolbar click stores the id. The object is rooted while
        // that id is held (`Context::retained_frame_pins`). A reclaimed id
        // returns nil and does not call `make_frame`.
        self.event_frame_id(emacs_frame_id)
            .and_then(|frame_id| Value::registered_frame(frame_id.0))
            .unwrap_or(Value::NIL)
    }

    #[allow(clippy::too_many_arguments)] // event geometry mirrors the Lisp mouse-event payload
    #[doc(hidden)]
    pub fn chrome_mouse_click_event(
        &mut self,
        area: &'static str,
        index: i32,
        x: f32,
        y: f32,
        anchor: Option<(f32, f32)>,
        width: f32,
        height: f32,
        emacs_frame_id: u64,
        time: EventTime,
    ) -> Option<Value> {
        if index < 0 {
            return None;
        }
        let frame_id = self.event_frame_id(emacs_frame_id)?;
        self.frames.get(frame_id)?;
        let window_or_frame = if area == "menu-bar" {
            Value::NIL
        } else {
            Value::make_frame(frame_id.0)
        };
        let position = Self::mouse_posn_descriptor_value(MousePosnDescriptor {
            time,
            window_or_frame,
            area: Some(area),
            x: x.round() as i64,
            y: y.round() as i64,
            string: None,
            image: PosnImage::default(),
            metrics: MousePosnMetrics {
                point: None,
                col: None,
                row: None,
                width: Some(width.round() as i64),
                height: Some(height.round() as i64),
                anchor_x: anchor.map(|(x, _)| x.round() as i64),
                anchor_y: anchor.map(|(_, y)| y.round() as i64),
            },
        });
        let head = self.mouse_click_head("mouse-1", "mouse-1");
        Some(Value::list(vec![head, position]))
    }

    #[doc(hidden)]
    pub fn tool_bar_key_at_index(&self, index: i32, emacs_frame_id: u64) -> Option<Value> {
        if index < 0 {
            return None;
        }
        let raw_map = self.tool_bar_map_for_frame(emacs_frame_id);
        let keymap = crate::emacs_core::eval::keymap_lookup::maybe_keymap_in_obarray(
            self.obarray(),
            &raw_map,
            self.symbol_mode(),
        )?;
        let mut remaining = index as usize;
        let mut found = None;
        crate::emacs_core::eval::keymap_lookup::list_keymap_for_each_binding(
            &keymap,
            Some(self.obarray()),
            |key, def| {
                if found.is_some() {
                    return;
                }
                if !Self::is_rendered_tool_bar_item(&key, &def, self.symbol_mode()) {
                    return;
                }
                if remaining == 0 {
                    found = Some(key);
                } else {
                    remaining -= 1;
                }
            },
            self.symbol_mode(),
        );
        found
    }

    #[doc(hidden)]
    pub fn tool_bar_map_for_frame(&self, emacs_frame_id: u64) -> Value {
        if emacs_frame_id == 0 {
            return self.current_tool_bar_map();
        }
        if let Some(frame_id) = self.event_frame_id(emacs_frame_id)
            && let Some(buffer_id) = self
                .frames
                .get(frame_id)
                .and_then(|frame| frame.selected_window())
                .and_then(|window| window.buffer_id())
            && let Some(buffer) = self.edit.buffers.get(buffer_id)
            && let Some(local) = buffer.buffer_local_value("tool-bar-map")
        {
            return local;
        }
        self.default_tool_bar_map()
    }

    #[doc(hidden)]
    pub fn default_tool_bar_map(&self) -> Value {
        self.variables()
            .default_value(intern("tool-bar-map"))
            .unwrap_or(Value::NIL)
    }

    #[doc(hidden)]
    pub fn current_tool_bar_map(&self) -> Value {
        if let Some(buffer) = self.edit.buffers.current_buffer()
            && let Some(local) = buffer.buffer_local_value("tool-bar-map")
        {
            return local;
        }
        self.default_tool_bar_map()
    }

    #[doc(hidden)]
    pub fn is_rendered_tool_bar_item(key: &Value, def: &Value, mode: SymbolMode) -> bool {
        let key_name = key.as_symbol_name(mode).unwrap_or_default();
        if key_name.starts_with("separator") {
            return true;
        }
        let def = if def.is_cons() && def.cons_cdr().is_nil() {
            def.cons_car()
        } else {
            *def
        };
        if !def.is_cons() {
            return def.as_symbol_name(mode) == Some("menu-bar-separator");
        }
        let car = def.cons_car();
        KeymapMarker::MenuItem.is_value(car, mode) || car.is_string()
    }

    /// GNU make_lispy_movement emits an unmodified event head. The constructor
    /// deliberately has no modifier argument: motion is not a button gesture.
    #[doc(hidden)]
    pub fn make_lispy_movement(
        &self,
        x: f32,
        y: f32,
        target_frame_id: u64,
        time: EventTime,
    ) -> Value {
        let position = Self::make_mouse_position(x, y, target_frame_id, time, self);
        Value::list(vec![Value::symbol("mouse-movement"), position])
    }

    #[doc(hidden)]
    pub fn make_mouse_position(
        x: f32,
        y: f32,
        target_frame_id: u64,
        time: EventTime,
        eval: &Self,
    ) -> Value {
        let frame_id = if target_frame_id == 0 {
            match eval.frames.selected_frame() {
                Some(frame) => frame.id.0,
                None => 0,
            }
        } else {
            target_frame_id
        };

        let Some(frame) = (if frame_id == 0 {
            eval.frames.selected_frame()
        } else {
            eval.frames
                .get(neovm_value::display_vocab::FrameId(frame_id))
        }) else {
            return Self::mouse_posn_descriptor_value(MousePosnDescriptor {
                time,
                window_or_frame: Value::NIL,
                area: None,
                x: x.round() as i64,
                y: y.round() as i64,
                string: None,
                image: PosnImage::default(),
                metrics: MousePosnMetrics {
                    point: None,
                    col: None,
                    row: None,
                    width: None,
                    height: None,
                    anchor_x: None,
                    anchor_y: None,
                },
            });
        };

        let stale_deleted_window =
            match Self::resolve_presented_mouse_position(frame, frame_id, x, y, time, eval) {
                PresentedMousePosition::Resolved(position) => return position,
                PresentedMousePosition::StaleDeletedWindow => true,
                PresentedMousePosition::NoObservation => false,
            };

        let frame_x = x.round() as i64;
        let frame_y = y.round() as i64;
        if !stale_deleted_window
            && frame.effective_window_system().is_some()
            && frame.active_presentation().is_some()
        {
            return Self::make_frame_mouse_position(frame, frame_x, frame_y, None, time);
        }
        let frame_height = frame.height as i64;
        let menu_bar_height = frame.menu_bar_height as i64;
        // The omitted gap is text. Classify it with the reserved height, the
        // same pixels `frame-edges` and layout use (`FRAME_TOOLBAR_HEIGHT`).
        let tool_bar_height = i64::from(frame.reserved_tool_bar_height());
        let tab_bar_height = frame.tab_bar_height as i64;

        let is_gui = frame.effective_window_system().is_some();
        let bar_window_or_frame = if is_gui {
            Value::make_frame(frame.id.0)
        } else {
            Value::NIL
        };

        if menu_bar_height > 0 && frame_y < menu_bar_height {
            let menu_bar_x = if is_gui {
                frame_x
            } else {
                (x / frame.char_width.max(1.0)).floor() as i64
            };
            return Self::mouse_posn_descriptor_value(MousePosnDescriptor {
                time,
                window_or_frame: bar_window_or_frame,
                area: Some("menu-bar"),
                x: menu_bar_x,
                y: frame_y,
                string: None,
                image: PosnImage::default(),
                metrics: MousePosnMetrics {
                    point: None,
                    col: None,
                    row: None,
                    width: None,
                    height: None,
                    anchor_x: None,
                    anchor_y: None,
                },
            });
        }
        if tool_bar_height > 0 && frame_y < menu_bar_height + tool_bar_height {
            return Self::mouse_posn_descriptor_value(MousePosnDescriptor {
                time,
                window_or_frame: bar_window_or_frame,
                area: Some("tool-bar"),
                x: frame_x,
                y: frame_y - menu_bar_height,
                string: None,
                image: PosnImage::default(),
                metrics: MousePosnMetrics {
                    point: None,
                    col: None,
                    row: None,
                    width: None,
                    height: None,
                    anchor_x: None,
                    anchor_y: None,
                },
            });
        }
        if tab_bar_height > 0 && frame_y < menu_bar_height + tool_bar_height + tab_bar_height {
            return Self::mouse_posn_descriptor_value(MousePosnDescriptor {
                time,
                window_or_frame: bar_window_or_frame,
                area: Some("tab-bar"),
                x: frame_x,
                y: frame_y - menu_bar_height - tool_bar_height,
                string: None,
                image: PosnImage::default(),
                metrics: MousePosnMetrics {
                    point: None,
                    col: None,
                    row: None,
                    width: None,
                    height: None,
                    anchor_x: None,
                    anchor_y: None,
                },
            });
        }

        // GNU asks this question ONCE, in `window_from_coordinates`, and
        // `make_lispy_position` branches on the part it answers before any
        // buffer position is looked up (src/keyboard.c:5793 and 5862-5975).
        // `posn-at-x-y` reaches the same classifier, so the two cannot disagree
        // about the same coordinate.
        let Some(hit) = frame.coordinate_hit(frame_x, frame_y) else {
            return Self::make_frame_mouse_position(
                frame,
                frame_x,
                frame_y.min(frame_height.saturating_sub(1)),
                None,
                time,
            );
        };
        if frame.effective_window_system().is_none()
            && let Some((child_id, border_part)) = eval
                .frames
                .tty_child_frame_border_position(frame.id, frame_x, frame_y)
        {
            return Self::make_tty_border_frame_position(child_id, border_part, time);
        }
        let window_id = hit.window;
        let Some(window) = frame.find_window(window_id) else {
            return Self::make_frame_mouse_position(frame, frame_x, frame_y, None, time);
        };

        let fallback_metrics = MousePosnMetrics {
            point: Self::window_point(window),
            col: None,
            row: None,
            width: None,
            height: None,
            anchor_x: None,
            anchor_y: None,
        };
        let column_width = frame.char_width.max(1.0).round() as i64;

        match hit.coordinate {
            crate::emacs_core::eval::data::window_state::WindowCoordinate::ChromeLine {
                line,
                window_x,
                window_y,
            } => {
                // `mode_line_string` reads the window's current matrix and
                // never re-runs a walk (src/dispnew.c:6444-6519), and GNU sets
                // `textpos = -1` for this branch (src/keyboard.c:5900) -- so a
                // chrome posn has no buffer position at all.
                let unfilled =
                    crate::emacs_core::eval::data::window_state::WindowDisplaySnapshot::default();
                let retained = frame.redisplay_snapshot(window_id).unwrap_or(&unfilled);
                let chrome = retained.chrome_line_hit(
                    line,
                    window_x,
                    window_y,
                    hit.geometry.bottom_y - hit.geometry.top_y,
                    crate::emacs_core::eval::data::window_state::ChromeLineUnits::of_frame(frame),
                );
                Self::mouse_posn_descriptor_value(MousePosnDescriptor {
                    time,
                    window_or_frame: Value::make_window(window_id.0),
                    area: line.part().area_symbol(),
                    x: window_x,
                    y: window_y,
                    string: chrome.string.and_then(|string| string.posn_object(eval)),
                    image: eval.chrome_line_image(&chrome),
                    metrics: MousePosnMetrics::of_chrome_line_hit(&chrome),
                })
            }
            crate::emacs_core::eval::data::window_state::WindowCoordinate::Buffer {
                part,
                at,
                window_x,
                ..
            } => {
                // Single posn-space table shared with `make_presented_mouse_position`,
                // `posn-at-x-y`, and `x-popup-menu` (`WindowPart::posn_coordinate`).
                let (report_x, report_y) = part
                    .posn_coordinate(
                        (frame_x as f32, frame_y as f32),
                        hit.geometry.posn_origins(),
                    )
                    .xy();
                if let Some(posn) = frame.redisplay_snapshot(window_id).and_then(|snapshot| {
                    snapshot.window_posn(part, window_x, at, eval.mouse_glyph_choice())
                }) {
                    return Self::mouse_posn_descriptor_value(MousePosnDescriptor {
                        time,
                        window_or_frame: Value::make_window(window_id.0),
                        area: part.area_symbol(),
                        x: report_x,
                        y: report_y,
                        string: eval.window_posn_string(&posn),
                        image: eval.window_posn_image(&posn),
                        metrics: MousePosnMetrics::of_window_posn(&posn),
                    });
                }
                if let Some(snapshot) = frame.redisplay_snapshot(window_id)
                    && let Some(point) = snapshot.point_at_coords(at)
                {
                    let (object_width, object_height) = if part
                        == crate::emacs_core::eval::data::window_state::WindowPart::Text
                        && frame.effective_window_system().is_none()
                    {
                        crate::emacs_core::eval::data::posn_object_extent::retained_posn_extent(
                            Some(snapshot),
                            point.row,
                            point.col,
                            neomacs_display_protocol::glyph_matrix::GlyphArea::Text,
                        )
                        .dimensions()
                    } else {
                        (point.width.max(1), point.height.max(1))
                    };
                    return Self::mouse_posn_descriptor_value(MousePosnDescriptor {
                        time,
                        window_or_frame: Value::make_window(window_id.0),
                        area: part.area_symbol(),
                        x: report_x,
                        y: report_y,
                        string: None,
                        image: PosnImage::default(),
                        metrics: MousePosnMetrics {
                            point: Some(point.buffer_pos.as_i64()),
                            // GNU has ONE function here: `make_lispy_position`
                            // builds the posn for a real mouse event and for
                            // `posn-at-x-y` alike, and
                            // `buffer_posn_from_coords` counts the columns past
                            // the end of a line for both
                            // (src/dispnew.c:6428-6430). Share the rule so the
                            // two cannot drift apart.
                            col: Some(point.column_for_click(report_x, column_width)),
                            row: Some(point.row),
                            width: Some(object_width),
                            height: Some(object_height),
                            anchor_x: None,
                            anchor_y: None,
                        },
                    });
                }
                Self::mouse_posn_descriptor_value(MousePosnDescriptor {
                    time,
                    window_or_frame: Value::make_window(window_id.0),
                    area: part.area_symbol(),
                    x: report_x,
                    y: report_y,
                    string: None,
                    image: PosnImage::default(),
                    metrics: fallback_metrics,
                })
            }
        }
    }

    /// Validate `kboard.presented_mouse_observation` against `frame`'s active
    /// presentation AND live window tree (`Window::is_leaf`).
    ///
    /// Every consumer of renderer-presented pointer observations routes through
    /// this single gate so a window deleted on the evaluator side before the
    /// next frame swap can never leak into mouse event posns, window-edge
    /// drags, `help-echo` events, or `last_mouse_glyph`.
    fn lookup_presented_hit(
        frame: &crate::emacs_core::eval::data::window_state::Frame,
        coords: PresentedCoordMatch,
        eval: &Self,
    ) -> PresentedHitLookup {
        let Some(observation) = eval
            .command_loop
            .keyboard
            .kboard
            .presented_mouse_observation
        else {
            return PresentedHitLookup::Absent;
        };
        let coords_match = match coords {
            PresentedCoordMatch::ExactF32(x, y) => {
                observation.x.to_bits() == x.to_bits() && observation.y.to_bits() == y.to_bits()
            }
            PresentedCoordMatch::RoundedI64(x, y) => {
                observation.x.round() as i64 == x && observation.y.round() as i64 == y
            }
        };
        if observation.frame_id != frame.id.0
            || !coords_match
            || frame.active_presentation().map(|id| id.get()) != Some(observation.presentation)
        {
            return PresentedHitLookup::Absent;
        }
        let Some(hit) = observation.hit else {
            return PresentedHitLookup::Absent;
        };
        match hit.region().window() {
            None => PresentedHitLookup::FrameRegion {
                presentation: observation.presentation,
                hit,
            },
            Some(raw_window_id) => {
                let Some(raw_u64) = u64::try_from(raw_window_id.get())
                    .ok()
                    .filter(|&id| id != 0)
                else {
                    return PresentedHitLookup::DeletedWindow;
                };
                let window_id = neovm_edit::emacs_core::display_metrics::WindowId(raw_u64);
                if frame
                    .find_window(window_id)
                    .is_some_and(crate::emacs_core::eval::data::window_state::Window::is_leaf)
                {
                    PresentedHitLookup::LiveWindow {
                        presentation: observation.presentation,
                        hit,
                        window_id,
                    }
                } else {
                    PresentedHitLookup::DeletedWindow
                }
            }
        }
    }

    /// The window edge this press took hold of, if it landed on one.
    ///
    /// Guarded by [`Self::lookup_presented_hit`]: an observation belongs to
    /// this press only if it names the same frame, the same coordinates, the
    /// presentation still on screen, and a window that is still a live leaf on
    /// `frame`.
    #[doc(hidden)]
    pub(crate) fn grabbed_window_edge(
        &self,
        button: MouseButton,
        x: f32,
        y: f32,
        target_frame_id: u64,
    ) -> Option<crate::emacs_core::eval::data::window_edge_drag::WindowEdgeGrab> {
        let frame_id = self.event_frame_id(target_frame_id)?;
        let frame = self.frames.get(frame_id)?;
        let hit = match Self::lookup_presented_hit(frame, PresentedCoordMatch::ExactF32(x, y), self)
        {
            PresentedHitLookup::LiveWindow { hit, .. } => hit,
            PresentedHitLookup::FrameRegion { .. }
            | PresentedHitLookup::Absent
            | PresentedHitLookup::DeletedWindow => return None,
        };
        crate::emacs_core::eval::data::window_edge_drag::WindowEdgeGrab::of(
            button,
            hit.region().kind(),
        )
    }

    #[doc(hidden)]
    pub fn make_presented_mouse_position(
        frame: &crate::emacs_core::eval::data::window_state::Frame,
        frame_id: u64,
        x: f32,
        y: f32,
        time: EventTime,
        eval: &Self,
    ) -> Option<Value> {
        match Self::resolve_presented_mouse_position(frame, frame_id, x, y, time, eval) {
            PresentedMousePosition::Resolved(position) => Some(position),
            PresentedMousePosition::StaleDeletedWindow | PresentedMousePosition::NoObservation => {
                None
            }
        }
    }

    fn resolve_presented_mouse_position(
        frame: &crate::emacs_core::eval::data::window_state::Frame,
        frame_id: u64,
        x: f32,
        y: f32,
        time: EventTime,
        eval: &Self,
    ) -> PresentedMousePosition {
        if frame.id.0 != frame_id {
            return PresentedMousePosition::NoObservation;
        }
        let (presentation, hit, window_id) =
            match Self::lookup_presented_hit(frame, PresentedCoordMatch::ExactF32(x, y), eval) {
                PresentedHitLookup::Absent => return PresentedMousePosition::NoObservation,
                PresentedHitLookup::DeletedWindow => {
                    return PresentedMousePosition::StaleDeletedWindow;
                }
                PresentedHitLookup::FrameRegion { presentation, hit } => (presentation, hit, None),
                PresentedHitLookup::LiveWindow {
                    presentation,
                    hit,
                    window_id,
                } => (presentation, hit, Some(window_id)),
            };
        let region = hit.region();
        // Delegated, not re-derived: `WindowPart::posn` is GNU's own table
        // (src/keyboard.c:5900-5990), and the hand-written copy that used to
        // live here had drifted from it on both dividers.
        let part =
            crate::emacs_core::eval::data::posn_object_extent::window_part_of_region(region.kind());
        let area = match part {
            Some(part) => part.area_symbol(),
            // Not part of a window at all — the frame bars replace the window
            // in GNU's posn, so they name themselves.
            None => match region.kind() {
                neomacs_display_protocol::PresentedRegionKind::ToolBar => Some("tool-bar"),
                neomacs_display_protocol::PresentedRegionKind::TabBar => Some("tab-bar"),
                // A compact bar is a menu bar that has swallowed the tab bar,
                // and GNU has no posn for the combination.
                neomacs_display_protocol::PresentedRegionKind::MenuBar
                | neomacs_display_protocol::PresentedRegionKind::CompactBar => Some("menu-bar"),
                _ => None,
            },
        };
        let Some(window_id) = window_id else {
            if area.is_none() {
                return PresentedMousePosition::Resolved(Self::make_frame_mouse_position(
                    frame,
                    x.round() as i64,
                    y.round() as i64,
                    None,
                    time,
                ));
            }
            return PresentedMousePosition::Resolved(Self::mouse_posn_descriptor_value(
                MousePosnDescriptor {
                    time,
                    window_or_frame: Value::make_frame(frame.id.0),
                    area,
                    x: x.round() as i64,
                    y: y.round() as i64,
                    string: None,
                    image: PosnImage::default(),
                    metrics: MousePosnMetrics {
                        point: None,
                        col: None,
                        row: None,
                        width: None,
                        height: None,
                        anchor_x: None,
                        anchor_y: None,
                    },
                },
            ));
        };
        let Some(publication) = frame.active_presentation_geometry() else {
            return PresentedMousePosition::NoObservation;
        };
        let Some(regions) = crate::emacs_core::eval::display_query_hooks::window_regions_at(
            &publication,
            crate::emacs_core::eval::data::window_state::PresentationId::new(presentation),
            window_id,
        ) else {
            return PresentedMousePosition::NoObservation;
        };
        let outer = regions.outer();
        let origins =
            crate::emacs_core::eval::data::window_state::PosnOrigins::from_regions(&regions);
        let (posn_x, posn_y) = match part {
            // The click stays in the publication's units; `posn_coordinate`
            // rounds the composed difference once.
            Some(part) => part.posn_coordinate((x, y), origins).xy(),
            None => (
                (x - outer.origin().x().get()).round() as i64,
                (y - outer.origin().y().get()).round() as i64,
            ),
        };
        let fallback_point = frame.find_window(window_id).and_then(Self::window_point);
        // A presented text position is only a position in the window's own
        // buffer for the `LiveWindow` variant. An inactive mini-window's
        // geometry describes an echo buffer, not `w->contents`; matching the
        // publication enum keeps that semantic permission attached to the
        // snapshot instead of reconstructing it with a separate boolean.
        let Some(active_window_presentation) = frame.active_window_presentation(window_id) else {
            return PresentedMousePosition::NoObservation;
        };
        // A graphical window answers from the rows it shows, as `posn-at-x-y`
        // does.
        if let crate::emacs_core::eval::data::window_state::WindowPresentationSnapshot::LiveWindow(
            snapshot,
        ) = active_window_presentation
            && let Some(part) = part
        {
            let window_x = (x - outer.origin().x().get()).round() as i64;
            let at = part.walk_coordinate(
                window_x,
                (y - outer.origin().y().get()).round() as i64,
                (regions.text_body().origin().x().get() - outer.origin().x().get()).round() as i64,
                snapshot.header_line_height + snapshot.tab_line_height,
            );
            if let Some(posn) = snapshot.window_posn(part, window_x, at, eval.mouse_glyph_choice())
            {
                let string = eval
                    .window_posn_string(&posn)
                    .or_else(|| Self::presented_string_position_value(eval, frame, window_id, hit));
                return PresentedMousePosition::Resolved(Self::mouse_posn_descriptor_value(
                    MousePosnDescriptor {
                        time,
                        window_or_frame: Value::make_window(window_id.0),
                        area,
                        x: posn_x,
                        y: posn_y,
                        string,
                        image: eval.window_posn_image(&posn),
                        metrics: MousePosnMetrics::of_window_posn(&posn),
                    },
                ));
            }
        }
        // `mode_line_string` reads the rows on the screen, as `posn-at-x-y`
        // does.
        if let Some(line) =
            part.and_then(crate::emacs_core::eval::data::window_state::WindowChromeLine::of_part)
        {
            let snapshot = active_window_presentation.display_snapshot();
            if snapshot.shown_rows.is_some() {
                let chrome = snapshot.chrome_line_hit(
                    line,
                    posn_x,
                    posn_y,
                    outer.height.get().round() as i64,
                    crate::emacs_core::eval::data::window_state::ChromeLineUnits::of_frame(frame),
                );
                return PresentedMousePosition::Resolved(Self::mouse_posn_descriptor_value(
                    MousePosnDescriptor {
                        time,
                        window_or_frame: Value::make_window(window_id.0),
                        area,
                        x: posn_x,
                        y: posn_y,
                        string: chrome
                            .string
                            .and_then(|string| string.posn_object(eval))
                            .or_else(|| {
                                Self::presented_string_position_value(eval, frame, window_id, hit)
                            }),
                        image: eval.chrome_line_image(&chrome),
                        metrics: MousePosnMetrics::of_chrome_line_hit(&chrome),
                    },
                ));
            }
        }
        // Where the display walk rests for a click the publication put on no
        // text: past the last line that is the end of the buffer (GNU
        // `buffer_posn_from_coords`, src/dispnew.c:6261-6437).  `posn-at-x-y`
        // asks the same function, so an event and a query agree.
        let walked_from_blank =
            |snapshot: &crate::emacs_core::eval::data::window_state::WindowDisplaySnapshot| {
                part.filter(|_| {
                    region.kind() == neomacs_display_protocol::PresentedRegionKind::TextBody
                })?
                .text_area_coordinate(
                    (x - regions.text_body().origin().x().get()).round() as i64,
                    (y - outer.origin().y().get()).round() as i64,
                    snapshot.header_line_height + snapshot.tab_line_height,
                )
                .and_then(|at| snapshot.point_at_coords(at))
            };
        let metrics = match (active_window_presentation, hit.text_position()) {
            (
                crate::emacs_core::eval::data::window_state::WindowPresentationSnapshot::LiveWindow(
                    snapshot,
                ),
                Some(point),
            ) => {
                let bounds = point.bounds();
                let mut object_dimensions = (
                    bounds.width().round().max(1.0) as i64,
                    bounds.height().round().max(1.0) as i64,
                );
                if region.kind() == neomacs_display_protocol::PresentedRegionKind::TextBody
                    && frame.effective_window_system().is_none()
                {
                    let output_row = snapshot
                        .body_rows
                        .iter()
                        .find(|row| row.body_row == point.row())
                        .map(|row| row.output_row)
                        .unwrap_or(point.row());
                    let mut matrix_position = (output_row, point.column());
                    if point.point_role() == neomacs_display_protocol::posn_object_extent::PosnPointRole::SyntheticBoundary {
                        if let Some(at) = crate::emacs_core::eval::data::window_state::WindowPart::Text.text_area_coordinate(
                            (x - regions.text_body().origin().x().get()).round() as i64,
                            (y - outer.origin().y().get()).round() as i64,
                            snapshot.header_line_height + snapshot.tab_line_height)
                            && let Some(walked) = snapshot.point_at_coords(at)
                        { matrix_position = (walked.row, walked.col); }
                    }
                    object_dimensions = crate::emacs_core::eval::data::posn_object_extent::retained_posn_extent(
                        Some(snapshot),
                        matrix_position.0,
                        matrix_position.1,
                        neomacs_display_protocol::glyph_matrix::GlyphArea::Text,
                    )
                    .dimensions();
                }
                MousePosnMetrics {
                    point: Some(point.buffer_position()),
                    col: Some(point.column()),
                    row: Some(point.row()),
                    width: Some(object_dimensions.0),
                    height: Some(object_dimensions.1),
                    anchor_x: None,
                    anchor_y: None,
                }
            }
            (crate::emacs_core::eval::data::window_state::WindowPresentationSnapshot::LiveWindow(snapshot), None)
                if region.kind() == neomacs_display_protocol::PresentedRegionKind::TextBody
                    && frame.effective_window_system().is_none() =>
            {
                let extent = walked_from_blank(snapshot)
                    .map_or(
                        neomacs_display_protocol::posn_object_extent::PosnObjectExtent::Undrawn,
                        |point| {
                            crate::emacs_core::eval::data::posn_object_extent::retained_posn_extent(
                                Some(snapshot),
                                point.row,
                                point.col,
                                neomacs_display_protocol::glyph_matrix::GlyphArea::Text,
                            )
                        },
                    );
                let (width, height) = extent.dimensions();
                MousePosnMetrics {
                    point: fallback_point,
                    col: None,
                    row: None,
                    width: Some(width),
                    height: Some(height),
                    anchor_x: None,
                    anchor_y: None,
                }
            }
            (crate::emacs_core::eval::data::window_state::WindowPresentationSnapshot::LiveWindow(snapshot), None)
                if let Some(point) = walked_from_blank(snapshot) =>
            {
                let column_width = frame.char_width.max(1.0).round() as i64;
                let (body_row, body_y) = snapshot.text_body_position(point.row, point.y);
                MousePosnMetrics {
                    point: Some(point.buffer_pos.as_i64()),
                    col: Some(point.column_for_click(posn_x, column_width)),
                    row: Some(body_row),
                    // A row's end draws one blank of the frame's column width.
                    width: Some(if point.width > 0 { point.width } else { column_width }),
                    height: Some(point.height.max(1)),
                    anchor_x: Some(posn_x.saturating_sub(point.x)),
                    anchor_y: Some(posn_y.saturating_sub(body_y)),
                }
            }
            (crate::emacs_core::eval::data::window_state::WindowPresentationSnapshot::LiveWindow(_), None)
            | (crate::emacs_core::eval::data::window_state::WindowPresentationSnapshot::GeometryOnly(_), _) => MousePosnMetrics {
                point: fallback_point,
                col: None,
                row: None,
                width: None,
                height: None,
                anchor_x: None,
                anchor_y: None,
            },
        };
        let string =
            Self::presented_string_position_value(eval, frame, window_id, hit).or_else(|| {
                if area.is_some() {
                    return None;
                }
                let point = hit.text_position()?;
                let snapshot = active_window_presentation.display_snapshot();
                let output_row = snapshot
                    .body_rows
                    .iter()
                    .find(|row| row.body_row == point.row())
                    .map(|row| row.output_row)
                    .unwrap_or(point.row());
                let body_x =
                    (point.bounds().x() - regions.text_body().origin().x().get()).round() as i64;
                let (root, charpos) = snapshot.display_strings.lookup(
                    output_row,
                    body_x,
                    point.column(),
                    neovm_edit::buffer::LispCharPos1::new(point.buffer_position()),
                )?;
                let object = eval.materialize(root).ok()?.value();
                Some(Value::cons(object, Value::fixnum(i64::from(charpos))))
            });
        PresentedMousePosition::Resolved(Self::mouse_posn_descriptor_value(MousePosnDescriptor {
            time,
            window_or_frame: Value::make_window(window_id.0),
            area,
            x: posn_x,
            y: posn_y,
            string,
            image: PosnImage::default(),
            metrics,
        }))
    }

    #[doc(hidden)]
    pub fn presented_string_position_value(
        eval: &Self,
        frame: &crate::emacs_core::eval::data::window_state::Frame,
        window: neovm_edit::emacs_core::display_metrics::WindowId,
        hit: neomacs_display_protocol::PresentedHit,
    ) -> Option<Value> {
        let position = hit.string_position()?;
        let area = position.area();
        let snapshot = frame.active_window_presentation(window)?.display_snapshot();
        let source = snapshot
            .chrome_strings
            .iter()
            .find(|source| source.area() == area && source.string_id() == position.string())?;
        let object = eval.materialize(source.object()).ok()?.value();
        Some(Value::cons(
            object,
            Value::fixnum(position.char_index().min(i64::MAX as u64) as i64),
        ))
    }

    /// Append modifier prefix characters to a symbol name string in GNU's
    /// canonical `A-C-H-M-S-s-` order (`apply_modifiers_uncached`,
    /// `src/keyboard.c:7495-7500`).
    #[doc(hidden)]
    pub fn append_modifier_prefix(modifiers: &Modifiers, out: &mut String) {
        modifiers.push_prefix(out);
    }

    #[doc(hidden)]
    pub fn current_idle_duration(&self) -> Option<std::time::Duration> {
        self.command_loop
            .idle_clock
            .active_start()
            .map(|start| start.elapsed())
    }

    #[doc(hidden)]
    pub fn current_idle_time_value(&self) -> Value {
        let Some(idle_duration) = self.current_idle_duration() else {
            return Value::NIL;
        };
        let secs = idle_duration.as_secs() as i64;
        let usecs = idle_duration.subsec_micros() as i64;
        Value::list(vec![
            Value::fixnum((secs >> 16) & 0xFFFF_FFFF),
            Value::fixnum(secs & 0xFFFF),
            Value::fixnum(usecs),
            Value::fixnum(0),
        ])
    }

    #[doc(hidden)]
    pub fn timer_start_idle(&mut self) {
        if self.command_loop.idle_clock.is_active() {
            return;
        }
        // Install the background compiles that finished (P2.4): a leaf whose
        // function is not called again would otherwise stay pending.
        #[cfg(feature = "jit")]
        crate::emacs_core::jit::cache::drain_ready_pending(Some(self));
        let now = std::time::Instant::now();
        self.command_loop.idle_clock.start(now);

        if self.obarray.fboundp_id(INTERNAL_TIMER_START_IDLE.id())
            && let Err(err) = self.apply(Value::symbol(&INTERNAL_TIMER_START_IDLE), vec![])
        {
            tracing::warn!("internal-timer-start-idle failed: {:?}", err);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn idle_timer_running(&self) -> bool {
        self.command_loop.idle_clock.is_active()
    }

    #[doc(hidden)]
    pub fn timer_stop_idle(&mut self) {
        self.command_loop.idle_clock.stop();
    }

    #[doc(hidden)]
    pub fn timer_resume_idle(&mut self) {
        self.command_loop.idle_clock.resume();
    }

    /// GNU `read_char`'s last step for every event it accepts:
    /// `last_input_event = c; num_input_events++` (src/keyboard.c:3385-3386).
    pub(crate) fn accept_input_event(&mut self, event: Value) {
        self.assign_by_id(LAST_INPUT_EVENT.id(), event);
        *self.num_input_events += 1;
    }

    #[doc(hidden)]
    pub fn record_input_event(&mut self, event: Value) {
        self.accept_input_event(event);
        self.record_input_event_history(event);
    }

    /// GNU `record_char` does not publish `last_input_event`. Input methods
    /// observe the newly recorded physical key and the previously accepted
    /// last-input-event until `read_char` accepts their translated result.
    #[doc(hidden)]
    pub fn record_input_event_history(&mut self, event: Value) {
        match self.command_loop.record_input_event(event) {
            NonmacroInputEvent::Counted => self.advance_num_nonmacro_input_events(),
            NonmacroInputEvent::SuppressedByMacroPlayback => {}
        }
    }

    /// GNU's `num_nonmacro_input_events` (`src/keyboard.c:106`), which is the
    /// `DEFVAR_INT` `num-nonmacro-input-events` (`src/keyboard.c:13903`) and
    /// not a separate global: `record_char` increments the same `intmax_t`
    /// Lisp reads, and `maybe_call_debugger` compares it against
    /// `when_entered_debugger` (`src/eval.c:2212`).
    ///
    /// Reading it through the forwarder rather than from a Rust field is the
    /// whole point -- a `setq` of the Lisp name has to move the counter, and
    /// before ledger 183 it did not, because there were two slots.
    #[doc(hidden)]
    pub fn num_nonmacro_input_events(&self) -> i64 {
        self.obarray
            .int_forwarder(num_nonmacro_input_events_symbol())
            .map_or(0, neovm_value::forward::LispIntFwd::get_i64)
    }

    /// GNU `record_char`'s `num_nonmacro_input_events++` (`src/keyboard.c:3576`).
    #[doc(hidden)]
    pub fn advance_num_nonmacro_input_events(&mut self) {
        let next = self.num_nonmacro_input_events().saturating_add(1);
        if let Some(fwd) = self
            .obarray
            .int_forwarder(num_nonmacro_input_events_symbol())
        {
            fwd.set(neovm_value::forward::LispInteger::from_i64(next));
        }
    }

    #[doc(hidden)]
    pub fn record_recent_command(&mut self, command: Value) {
        self.command_loop.record_recent_command(command);
    }

    #[doc(hidden)]
    pub fn record_nonmenu_input_event(&mut self, event: Value) {
        self.assign_by_id(LAST_NONMENU_EVENT.id(), event);
    }

    #[doc(hidden)]
    pub fn recent_input_events(&self) -> &[Value] {
        self.command_loop.recent_input_events()
    }

    #[doc(hidden)]
    pub fn clear_recent_input_events(&mut self) {
        self.command_loop.clear_recent_input_events();
    }

    /// Make KEYS the keys of the current command.
    #[doc(hidden)]
    pub fn set_read_command_keys(&mut self, keys: Vec<Value>) {
        self.command_loop.command_keys_mut().replace(keys);
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn set_command_key_sequences(&mut self, translated: Vec<Value>, raw: Vec<Value>) {
        self.set_read_command_keys(translated);
        self.restart_raw_keys();
        for event in raw {
            self.command_loop.keyboard.raw_keys_mut().push(event);
        }
    }

    /// Forget the command keys, as GNU does when a command ends.
    #[doc(hidden)]
    pub fn restart_command_keys(&mut self) {
        self.command_loop.command_keys_mut().restart();
    }

    /// Put back the command keys that a minibuffer saved.
    #[doc(hidden)]
    pub fn restore_command_keys(&mut self, keys: Vec<Value>) {
        self.command_loop.command_keys_mut().restore_keys(keys);
    }

    #[doc(hidden)]
    pub fn read_command_keys(&self) -> &[Value] {
        self.command_loop.command_keys().all()
    }

    /// The keys of the last key sequence of the current command.
    #[doc(hidden)]
    pub fn single_command_keys(&self) -> &[Value] {
        self.command_loop.command_keys().single()
    }

    #[doc(hidden)]
    pub fn read_raw_command_keys(&self) -> &[Value] {
        self.command_loop.keyboard.raw_keys().events()
    }

    /// GNU `init_raw_keybuf_count` (src/keyboard.c:10554).
    #[doc(hidden)]
    pub fn restart_raw_keys(&mut self) {
        self.command_loop.keyboard.raw_keys_mut().start_over();
    }

    /// GNU `!NILP (KVAR (current_kboard, defining_kbd_macro))`: the
    /// current keyboard's slot, as Lisp last set or bound it.
    pub fn kbd_macro_recording(&self) -> Option<KbdMacroRecording> {
        self.kvar(
            self.current_kboard(),
            neovm_value::forward::KeyboardVariable::DefiningKbdMacro,
        )
        .is_some_and(|value| !value.is_nil())
        .then_some(KbdMacroRecording { _checked: () })
    }

    /// Whether the current keyboard is defining a keyboard macro.
    pub fn defining_kbd_macro(&self) -> bool {
        self.kbd_macro_recording().is_some()
    }

    /// GNU `KVAR (current_kboard, Vlast_kbd_macro)`.
    pub fn last_kbd_macro(&self) -> Value {
        self.kvar(
            self.current_kboard(),
            neovm_value::forward::KeyboardVariable::LastKbdMacro,
        )
        .unwrap_or(Value::NIL)
    }

    /// GNU `store_kbd_macro_char` (`src/macros.c:180-199`): EVENT joins the
    /// current keyboard's macro buffer while its `defining-kbd-macro` slot
    /// is non-nil.
    pub(crate) fn store_kbd_macro_char(&mut self, event: Value) {
        if let Some(recording) = self.kbd_macro_recording() {
            self.command_loop
                .keyboard
                .kboard
                .record_kbd_macro_event(&recording, event);
        }
    }

    #[doc(hidden)]
    pub fn sync_keyboard_macro_runtime_vars(&mut self) {
        let executing_kbd_macro = self
            .command_loop
            .keyboard
            .kboard
            .executing_kbd_macro
            .as_ref()
            .map(|events| Value::vector(events.clone()))
            .unwrap_or(Value::NIL);
        self.assign_by_id(EXECUTING_KBD_MACRO.id(), executing_kbd_macro);
        self.assign(
            "executing-kbd-macro-index",
            Value::fixnum(self.command_loop.keyboard.kboard.kbd_macro_index as i64),
        );
    }

    /// GNU `Fstart_kbd_macro`'s state change (`src/macros.c:53-120`): the
    /// buffer starts empty or with the macro being appended to, and the
    /// current keyboard's `defining-kbd-macro` slot becomes `t`, appending
    /// or not (`kmacro.el` sets `append` itself).
    #[doc(hidden)]
    pub fn start_kbd_macro_runtime(
        &mut self,
        initial_events: &[Value],
    ) -> Result<(), neovm_value::error::Flow> {
        if self.defining_kbd_macro() {
            return Err(neovm_value::error::signal(
                "error",
                vec![Value::string("Already defining kbd macro")],
            ));
        }
        self.command_loop
            .keyboard
            .kboard
            .reset_kbd_macro_buffer(initial_events);
        self.kset(
            self.current_kboard(),
            neovm_value::forward::KeyboardVariable::DefiningKbdMacro,
            Value::T,
        );
        // GNU macros.c raises update_mode_lines at successful recording entry.
        self.request_mode_line_update(crate::emacs_core::eval::ModeLineUpdateTarget::AllBuffers);
        Ok(())
    }

    #[doc(hidden)]
    pub fn store_kbd_macro_runtime_event(&mut self, event: Value) {
        self.store_kbd_macro_char(event);
    }

    #[doc(hidden)]
    pub fn finalize_kbd_macro_runtime_chars(&mut self) {
        self.command_loop.finalize_kbd_macro_chars();
    }

    #[doc(hidden)]
    pub fn cancel_kbd_macro_runtime_events(&mut self) {
        self.command_loop.cancel_kbd_macro_events();
    }

    /// GNU `end_kbd_macro` (`src/macros.c:125-133`): the current keyboard
    /// stops defining, and its `last-kbd-macro` slot becomes a vector of the
    /// finalized events.  The macro it replaces joins the macro ring.
    #[doc(hidden)]
    pub fn end_kbd_macro_runtime(&mut self) -> Result<Vec<Value>, neovm_value::error::Flow> {
        use neovm_value::forward::KeyboardVariable;

        if !self.defining_kbd_macro() {
            return Err(neovm_value::error::signal(
                "error",
                vec![Value::string("Not defining kbd macro")],
            ));
        }
        let previous = self.last_kbd_macro();
        let previous = previous.as_vector_data().map(|events| events.to_vec());
        let recorded = self
            .command_loop
            .keyboard
            .kboard
            .finalized_kbd_macro_events()
            .to_vec();
        let kb = self.current_kboard();
        self.kset(kb, KeyboardVariable::DefiningKbdMacro, Value::NIL);
        self.kset(
            kb,
            KeyboardVariable::LastKbdMacro,
            Value::vector(recorded.clone()),
        );
        if let Some(previous) = previous {
            self.kmacro.macro_ring.push(previous);
        }
        // GNU end_kbd_macro removes the recording indicator on the next display.
        self.request_mode_line_update(crate::emacs_core::eval::ModeLineUpdateTarget::AllBuffers);
        Ok(recorded)
    }

    #[doc(hidden)]
    pub fn begin_executing_kbd_macro_runtime(&mut self, events: Vec<Value>) {
        self.command_loop.begin_executing_kbd_macro(events);
        self.sync_keyboard_macro_runtime_vars();
    }

    #[doc(hidden)]
    pub fn snapshot_executing_kbd_macro_runtime(&self) -> ExecutingKbdMacroRuntimeSnapshot {
        self.command_loop
            .keyboard
            .kboard
            .snapshot_executing_kbd_macro_runtime()
    }

    #[doc(hidden)]
    pub fn restore_executing_kbd_macro_runtime(
        &mut self,
        snapshot: ExecutingKbdMacroRuntimeSnapshot,
    ) {
        self.command_loop
            .keyboard
            .kboard
            .restore_executing_kbd_macro_runtime(snapshot);
        self.sync_keyboard_macro_runtime_vars();
    }

    #[doc(hidden)]
    pub fn set_executing_kbd_macro_runtime_index(&mut self, index: usize) {
        self.command_loop
            .keyboard
            .kboard
            .set_executing_kbd_macro_index(index);
        self.sync_keyboard_macro_runtime_vars();
    }

    #[doc(hidden)]
    pub fn note_executing_kbd_macro_iteration(&mut self, success_count: usize) {
        self.command_loop
            .keyboard
            .kboard
            .note_executing_kbd_macro_iteration(success_count);
        self.sync_keyboard_macro_runtime_vars();
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn finish_executing_kbd_macro_runtime(&mut self) {
        self.command_loop.finish_executing_kbd_macro();
        self.sync_keyboard_macro_runtime_vars();
    }

    #[doc(hidden)]
    pub fn clear_command_key_state(&mut self, keep_record: bool) {
        self.command_loop.command_keys_mut().forget_keys();
        if !keep_record {
            self.clear_recent_input_events();
        }
    }

    #[doc(hidden)]
    pub fn set_this_command_keys_from_string(
        &mut self,
        keys: &LispString,
    ) -> Result<(), neovm_value::error::Flow> {
        let key_bytes = keys.as_bytes();
        let mut translated = Vec::new();
        let mut pos = 0;
        let mut idx = 0;
        while pos < key_bytes.len() {
            let (code, len) = neovm_value::emacs_char::string_char(&key_bytes[pos..]);
            let mut code = code.code();
            // Match GNU `keyboard.c:12239-12252`: byte8 chars are normalized
            // back to raw 8-bit bytes before the `M-x` special case runs.
            if neovm_value::emacs_char::char_byte8_p(code) {
                code = neovm_value::emacs_char::char_to_byte8(code) as u32;
            }
            let event = if idx == 0 && code == 248 {
                Value::fixnum(('x' as i64) | KEY_CHAR_META)
            } else {
                Value::fixnum(code as i64)
            };
            translated.push(event);
            pos += len;
            idx += 1;
        }
        self.set_read_command_keys(translated);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Interactive spec parsing
// ---------------------------------------------------------------------------

/// Parsed interactive argument specification.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Debug)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum InteractiveCode {
    /// No arguments.
    None,
    /// Buffer name (with completion).
    BufferName(LispString),
    /// Character.
    Character(LispString),
    /// Point (cursor position).
    Point,
    /// Mark.
    Mark,
    /// Region (point and mark).
    Region,
    /// String from minibuffer.
    StringArg(LispString),
    /// Number from minibuffer.
    NumberArg(LispString),
    /// File name (with completion).
    FileName(LispString),
    /// Directory name.
    DirectoryName(LispString),
    /// Prefix argument (numeric).
    PrefixNumeric,
    /// Raw prefix argument.
    PrefixRaw,
    /// Function name (with completion).
    FunctionName(LispString),
    /// Variable name (with completion).
    VariableName(LispString),
    /// Command name (with completion).
    CommandName(LispString),
    /// Key sequence.
    KeySequenceArg(LispString),
    /// Lisp expression.
    Expression(LispString),
}

#[cfg(any(test, feature = "test-support"))]
fn interactive_prompt_lisp_string(prompt: &str) -> LispString {
    crate::emacs_core::builtins::plain_str_to_lisp_string(prompt, !prompt.is_ascii())
}

/// Parse an interactive specification string.
/// Example: "sSearch for: \nnRepeat count: "
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn parse_interactive_spec(spec: &str) -> Vec<InteractiveCode> {
    if spec.is_empty() {
        return vec![InteractiveCode::None];
    }

    let mut codes = Vec::new();
    let parts: Vec<&str> = spec.split('\n').collect();

    for part in parts {
        if part.is_empty() {
            continue;
        }
        let code = part.chars().next().unwrap();
        let prompt = &part[1..];
        let prompt = interactive_prompt_lisp_string(prompt);

        codes.push(match code {
            'b' => InteractiveCode::BufferName(prompt.clone()),
            'B' => InteractiveCode::BufferName(prompt.clone()),
            'c' => InteractiveCode::Character(prompt.clone()),
            'd' => InteractiveCode::Point,
            'm' => InteractiveCode::Mark,
            'r' => InteractiveCode::Region,
            's' => InteractiveCode::StringArg(prompt.clone()),
            'S' => InteractiveCode::StringArg(prompt.clone()),
            'n' => InteractiveCode::NumberArg(prompt.clone()),
            'N' => InteractiveCode::NumberArg(prompt.clone()),
            'f' => InteractiveCode::FileName(prompt.clone()),
            'F' => InteractiveCode::FileName(prompt.clone()),
            'D' => InteractiveCode::DirectoryName(prompt.clone()),
            'p' => InteractiveCode::PrefixNumeric,
            'P' => InteractiveCode::PrefixRaw,
            'a' => InteractiveCode::FunctionName(prompt.clone()),
            'C' => InteractiveCode::CommandName(prompt.clone()),
            'v' => InteractiveCode::VariableName(prompt.clone()),
            'k' => InteractiveCode::KeySequenceArg(prompt.clone()),
            'x' | 'X' => InteractiveCode::Expression(prompt.clone()),
            _ => InteractiveCode::StringArg(prompt),
        });
    }

    codes
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn key_sequence_translation_events(
    translation: Value,
    mode: SymbolMode,
) -> Option<Vec<Value>> {
    if translation.is_nil() || translation.is_fixnum() {
        return None;
    }
    if crate::emacs_core::eval::keymap_lookup::is_list_keymap(&translation, mode) {
        return None;
    }

    if translation.is_vector() {
        return Some(translation.as_vector_data()?.to_vec());
    }

    if let Some(s) = translation.as_utf8_str() {
        return Some(s.chars().map(|ch| Value::fixnum(ch as i64)).collect());
    }

    Some(vec![translation])
}

/// Convert a dropped filesystem path (or already-schemed URI) into a GNU
/// `dnd.el`-compatible URI string (`file:///...` on POSIX, `file:...` on
/// Windows drive paths). Percent-encodes spaces, `%`, `#`, `?`, and all
/// non-ASCII UTF-8 bytes so `dnd-get-local-file-name` -> `dnd--unescape-uri`
/// -> `decode-coding-string` recovers the exact path.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn dropped_path_to_dnd_uri(path: &str) -> String {
    if has_uri_scheme(path) {
        return path.to_owned();
    }
    let normalized;
    let (prefix, body) = if let Some(rest) = path.strip_prefix('/') {
        ("file:///", rest)
    } else if path.as_bytes().get(1) == Some(&b':')
        && path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
    {
        // Mirror GNU `w32-dropped-file-to-url` (`lisp/term/w32-win.el:127-131`):
        // `"file:"` prefix lets `dnd-get-local-file-name` strip `"file:"` and
        // recover `C:/...`.
        normalized = path.replace('\\', "/");
        ("file:", normalized.as_str())
    } else {
        ("file:", path)
    };
    let mut out = String::with_capacity(prefix.len() + body.len());
    out.push_str(prefix);
    for &byte in body.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/' | b':') {
            out.push(byte as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

fn has_uri_scheme(s: &str) -> bool {
    let Some((scheme, rest)) = s.split_once(':') else {
        return false;
    };
    scheme.len() >= 2
        && scheme.as_bytes()[0].is_ascii_alphabetic()
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        && (rest.starts_with("//") || scheme.eq_ignore_ascii_case("file"))
}

// ===========================================================================
// Tests
// ===========================================================================

// keyboard_test.rs and its gnu-oracle/extended-keysyms/frame-focus subfiles
// moved to core moved_eval (option-A re-home); eval keeps no test module here.

#[cfg(test)]
mod key_reader_scope_tests {
    use super::*;
    use std::panic::AssertUnwindSafe;

    fn read_key(ctx: &mut crate::emacs_core::Context, key: Value) {
        ctx.record_read_command_key(key, CommandKeyRecording::Append);
        ctx.enter_key_sequence_event(
            key,
            KeyEventOrigin::Keyboard,
            KeySequenceRecording::ContinueCommand,
        )
        .expect("a plain key enters the sequence");
    }

    fn translated_keys(events: &[i64]) -> Vec<ProvenancedKey> {
        events
            .iter()
            .map(|&n| ProvenancedKey::new(Value::fixnum(n), KeyEventOrigin::Translation))
            .collect()
    }

    #[test]
    fn key_reader_scope_restores_enclosing_reader_on_panic() {
        let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        let terminal_id = ctx.command_loop.keyboard.active_terminal_id();
        ctx.command_loop
            .keyboard
            .kboard
            .current_key_sequence
            .push_input_event(Value::fixnum(1));
        ctx.publish_command_key(Value::fixnum(1));

        let outer_scope = ctx
            .key_reader_scopes
            .enter(terminal_id, &mut ctx.command_loop.keyboard.kboard);
        let caught = std::panic::catch_unwind(AssertUnwindSafe(|| {
            ctx.with_key_reader_scope(|inner| {
                inner
                    .command_loop
                    .keyboard
                    .kboard
                    .current_key_sequence
                    .push_input_event(Value::fixnum(2));
                // Nested reads publish globally; no unwind may roll back the
                // keyboard-wide command-key publication.
                inner.publish_command_key(Value::fixnum(2));
                inner
                    .command_loop
                    .keyboard
                    .raw_keys_mut()
                    .push(Value::fixnum(2));
                panic!("injected panic inside key reader scope");
            })
        }));
        assert!(caught.is_err());
        assert_eq!(
            ctx.command_loop
                .keyboard
                .kboard
                .current_key_sequence
                .raw_events(),
            &[Value::fixnum(1)]
        );
        assert_eq!(
            ctx.read_command_keys(),
            &[Value::fixnum(1), Value::fixnum(2)]
        );
        assert_eq!(ctx.read_raw_command_keys(), &[Value::fixnum(2)]);
        assert!(ctx.key_reader_scopes.leave(outer_scope).is_none());
        let fresh_scope = ctx
            .key_reader_scopes
            .enter(terminal_id, &mut ctx.command_loop.keyboard.kboard);
        assert!(ctx.key_reader_scopes.leave(fresh_scope).is_none());
    }

    #[test]
    fn nested_key_reader_scope_keeps_nested_command_key_publication() {
        let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        let terminal_id = ctx.command_loop.keyboard.active_terminal_id();
        ctx.command_loop
            .keyboard
            .kboard
            .current_key_sequence
            .push_input_event(Value::fixnum(1));
        ctx.publish_command_key(Value::fixnum(1));

        let outer_scope = ctx
            .key_reader_scopes
            .enter(terminal_id, &mut ctx.command_loop.keyboard.kboard);
        ctx.with_key_reader_scope(|inner| {
            inner
                .command_loop
                .keyboard
                .kboard
                .current_key_sequence
                .push_input_event(Value::fixnum(2));
            // GNU `read-key-sequence` with CONTINUE-ECHO nil clears the
            // published command keys at entry and records its own event.
            inner.restart_command_keys();
            inner.publish_command_key(Value::fixnum(97));
            inner.restart_raw_keys();
            inner
                .command_loop
                .keyboard
                .raw_keys_mut()
                .push(Value::fixnum(97));
        });
        // The nested reader's in-progress accumulator is discarded and the
        // outer one restored, but its publication remains visible to Lisp.
        assert_eq!(
            ctx.command_loop
                .keyboard
                .kboard
                .current_key_sequence
                .raw_events(),
            &[Value::fixnum(1)]
        );
        assert_eq!(ctx.read_command_keys(), &[Value::fixnum(97)]);
        assert_eq!(ctx.read_raw_command_keys(), &[Value::fixnum(97)]);

        // The outer reader's next fresh event appends to the published keys
        // without overwriting them from its restored accumulator.
        read_key(&mut ctx, Value::fixnum(98));
        assert_eq!(
            ctx.command_loop
                .keyboard
                .kboard
                .current_key_sequence
                .raw_events(),
            &[Value::fixnum(1), Value::fixnum(98)]
        );
        assert_eq!(
            ctx.read_command_keys(),
            &[Value::fixnum(97), Value::fixnum(98)]
        );
        assert_eq!(
            ctx.read_raw_command_keys(),
            &[Value::fixnum(97), Value::fixnum(98)]
        );
        assert!(ctx.key_reader_scopes.leave(outer_scope).is_none());
    }

    #[test]
    fn nested_key_reader_scope_does_not_revive_cancelled_key_echo() {
        let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        let terminal_id = ctx.command_loop.keyboard.active_terminal_id();
        ctx.command_loop
            .keyboard
            .kboard
            .current_key_sequence
            .push_input_event(Value::fixnum(1));
        ctx.command_loop.keyboard.kboard.key_echo_state = KeyEchoState::immediate(
            Some(neovm_value::heap_types::LispString::from_utf8("outer: ")),
            neovm_value::heap_types::LispString::from_utf8("outer: "),
        );

        let outer_scope = ctx
            .key_reader_scopes
            .enter(terminal_id, &mut ctx.command_loop.keyboard.kboard);
        ctx.with_key_reader_scope(|inner| {
            inner
                .command_loop
                .keyboard
                .kboard
                .current_key_sequence
                .push_input_event(Value::fixnum(2));
            // Ordinary message publication during a nested read cancels the
            // keyboard's echo ownership via `set_current_message`.
            inner.set_current_message(Some(neovm_value::heap_types::LispString::from_utf8(
                "ordinary message",
            )));
        });
        assert_eq!(
            ctx.command_loop
                .keyboard
                .kboard
                .current_key_sequence
                .raw_events(),
            &[Value::fixnum(1)]
        );
        assert_eq!(
            ctx.command_loop.keyboard.kboard.key_echo_state,
            KeyEchoState::Inactive
        );
        assert!(ctx.key_reader_scopes.leave(outer_scope).is_none());
    }

    #[test]
    fn translation_rewrite_restores_invocation_publication_after_nested_read() {
        let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        let terminal_id = ctx.command_loop.keyboard.active_terminal_id();
        let outer_scope = ctx
            .key_reader_scopes
            .enter(terminal_id, &mut ctx.command_loop.keyboard.kboard);
        ctx.begin_key_sequence_read(KeySequenceRecording::StartOver);
        read_key(&mut ctx, Value::fixnum(1));
        read_key(&mut ctx, Value::fixnum(2));
        assert_eq!(
            ctx.read_command_keys(),
            &[Value::fixnum(1), Value::fixnum(2)]
        );

        // Translation callback's nested read clears and republishes the
        // keyboard-wide keys, while the outer accumulator stays `[1, 2]`.
        ctx.with_key_reader_scope(|inner| {
            inner.begin_key_sequence_read(KeySequenceRecording::StartOver);
            read_key(inner, Value::fixnum(97));
        });
        assert_eq!(ctx.read_command_keys(), &[Value::fixnum(97)]);
        assert_eq!(ctx.read_raw_command_keys(), &[Value::fixnum(97)]);

        ctx.rewrite_key_sequence_translation(
            translated_keys(&[1, 99]),
            KeySequenceTranslationApplication::Applied,
        );
        assert_eq!(
            ctx.read_command_keys(),
            &[Value::fixnum(1), Value::fixnum(99)]
        );
        // Translation replay does not rewrite GNU's raw_keybuf publication.
        assert_eq!(ctx.read_raw_command_keys(), &[Value::fixnum(97)]);
        assert_eq!(
            ctx.command_loop
                .keyboard
                .kboard
                .current_key_sequence
                .translated_events(),
            &[Value::fixnum(1), Value::fixnum(99)]
        );
        assert!(ctx.key_reader_scopes.leave(outer_scope).is_none());
    }

    #[test]
    fn translation_rewrite_preserves_unstripped_mouse_fallback_prefix() {
        let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        let terminal_id = ctx.command_loop.keyboard.active_terminal_id();
        let outer_scope = ctx
            .key_reader_scopes
            .enter(terminal_id, &mut ctx.command_loop.keyboard.kboard);
        ctx.begin_key_sequence_read(KeySequenceRecording::StartOver);
        read_key(&mut ctx, Value::fixnum(1));
        read_key(&mut ctx, Value::fixnum(5));
        ctx.command_loop
            .keyboard
            .rewrite_key_sequence_mouse_fallback(translated_keys(&[1, 6]));
        ctx.rewrite_key_sequence_translation(
            translated_keys(&[1, 6, 7]),
            KeySequenceTranslationApplication::Applied,
        );
        assert_eq!(
            ctx.read_command_keys(),
            &[Value::fixnum(1), Value::fixnum(5), Value::fixnum(7)]
        );
        assert!(ctx.key_reader_scopes.leave(outer_scope).is_none());
    }

    #[test]
    fn translation_rewrite_keeps_continue_echo_baseline_prefix() {
        let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        let terminal_id = ctx.command_loop.keyboard.active_terminal_id();
        ctx.set_read_command_keys(vec![Value::fixnum(100)]);
        let outer_scope = ctx
            .key_reader_scopes
            .enter(terminal_id, &mut ctx.command_loop.keyboard.kboard);
        ctx.begin_key_sequence_read(KeySequenceRecording::ContinueCommand);
        read_key(&mut ctx, Value::fixnum(1));
        ctx.rewrite_key_sequence_translation(
            translated_keys(&[2]),
            KeySequenceTranslationApplication::Applied,
        );
        assert_eq!(
            ctx.read_command_keys(),
            &[Value::fixnum(100), Value::fixnum(2)]
        );
        assert!(ctx.key_reader_scopes.leave(outer_scope).is_none());
    }

    #[test]
    fn translation_rewrite_replays_applied_unchanged_events() {
        let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        let terminal_id = ctx.command_loop.keyboard.active_terminal_id();
        let outer_scope = ctx
            .key_reader_scopes
            .enter(terminal_id, &mut ctx.command_loop.keyboard.kboard);
        ctx.begin_key_sequence_read(KeySequenceRecording::StartOver);
        read_key(&mut ctx, Value::fixnum(98));

        ctx.with_key_reader_scope(|inner| {
            inner.begin_key_sequence_read(KeySequenceRecording::StartOver);
            read_key(inner, Value::fixnum(97));
        });
        assert_eq!(ctx.read_command_keys(), &[Value::fixnum(97)]);

        // A not-applied map leaves the ordinary nested publication visible.
        ctx.rewrite_key_sequence_translation(
            translated_keys(&[98]),
            KeySequenceTranslationApplication::NotApplied,
        );
        assert_eq!(ctx.read_command_keys(), &[Value::fixnum(97)]);

        // An applied translation replays its publication even when the
        // translated event list compares equal to the accumulator.
        ctx.rewrite_key_sequence_translation(
            translated_keys(&[98]),
            KeySequenceTranslationApplication::Applied,
        );
        assert_eq!(ctx.read_command_keys(), &[Value::fixnum(98)]);
        assert_eq!(ctx.read_raw_command_keys(), &[Value::fixnum(97)]);
        assert!(ctx.key_reader_scopes.leave(outer_scope).is_none());
    }

    #[test]
    fn key_provenance_drives_bar_prefix_and_last_nonmenu_event_updates() {
        assert!(KeyEventOrigin::Keyboard.admits_bar_area_prefix());
        assert!(KeyEventOrigin::NativeNonKey.admits_bar_area_prefix());
        assert!(!KeyEventOrigin::MenuSelection.admits_bar_area_prefix());
        assert!(!KeyEventOrigin::Translation.admits_bar_area_prefix());
        assert!(!KeyEventOrigin::SyntheticArea.admits_bar_area_prefix());

        assert!(KeyEventOrigin::Keyboard.updates_last_nonmenu_event());
        assert!(!KeyEventOrigin::NativeNonKey.updates_last_nonmenu_event());
        assert!(!KeyEventOrigin::MenuSelection.updates_last_nonmenu_event());
        assert!(KeyEventOrigin::Translation.updates_last_nonmenu_event());
        assert!(KeyEventOrigin::SyntheticArea.updates_last_nonmenu_event());

        let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        let terminal_id = ctx.command_loop.keyboard.active_terminal_id();
        let outer_scope = ctx
            .key_reader_scopes
            .enter(terminal_id, &mut ctx.command_loop.keyboard.kboard);
        ctx.begin_key_sequence_read(KeySequenceRecording::StartOver);
        assert!(
            ctx.eval_symbol_by_id(LAST_NONMENU_EVENT.id())
                .unwrap()
                .is_nil()
        );

        // Entering a keyboard event publishes `last-nonmenu-event` immediately.
        ctx.enter_key_sequence_event(
            Value::fixnum(97),
            KeyEventOrigin::Keyboard,
            KeySequenceRecording::StartOver,
        )
        .unwrap();
        assert_eq!(
            ctx.eval_symbol_by_id(LAST_NONMENU_EVENT.id()).unwrap(),
            Value::fixnum(97)
        );

        // A menu event keeps `last-nonmenu-event` on the preceding non-menu key.
        ctx.enter_key_sequence_event(
            Value::symbol("choose"),
            KeyEventOrigin::MenuSelection,
            KeySequenceRecording::StartOver,
        )
        .unwrap();
        assert_eq!(
            ctx.eval_symbol_by_id(LAST_NONMENU_EVENT.id()).unwrap(),
            Value::fixnum(97)
        );

        // An ordinary `NativeNonKey` event leaves `last-nonmenu-event` nil.
        ctx.begin_key_sequence_read(KeySequenceRecording::StartOver);
        ctx.enter_key_sequence_event(
            Value::symbol("ns-open-file"),
            KeyEventOrigin::NativeNonKey,
            KeySequenceRecording::StartOver,
        )
        .unwrap();
        assert!(
            ctx.eval_symbol_by_id(LAST_NONMENU_EVENT.id())
                .unwrap()
                .is_nil()
        );

        // A direct native toolbar event (`NativeNonKey`) expands its `tool-bar`
        // prefix and, matching GNU's replay at `src/keyboard.c:11202, 11496-11504`,
        // publishes the expanded event to `last-nonmenu-event` without allowing
        // repeated bar expansion.
        ctx.begin_key_sequence_read(KeySequenceRecording::StartOver);
        let toolbar_event = Value::list(vec![
            Value::symbol("save-buffer"),
            Value::list(vec![Value::NIL, Value::symbol("tool-bar")]),
        ]);
        ctx.enter_key_sequence_event(
            toolbar_event,
            KeyEventOrigin::NativeNonKey,
            KeySequenceRecording::StartOver,
        )
        .unwrap();
        assert_eq!(
            ctx.command_loop
                .keyboard
                .kboard
                .current_key_sequence
                .translated_events(),
            &[Value::symbol("tool-bar"), toolbar_event]
        );
        assert_eq!(
            ctx.eval_symbol_by_id(LAST_NONMENU_EVENT.id()).unwrap(),
            toolbar_event
        );

        // A rewrite to empty clears `last-nonmenu-event` to nil.
        ctx.rewrite_key_sequence_translation(
            Vec::new(),
            KeySequenceTranslationApplication::Applied,
        );
        ctx.sync_last_nonmenu_event(LastNonmenuEventUpdate::AfterRewrite);
        assert!(
            ctx.eval_symbol_by_id(LAST_NONMENU_EVENT.id())
                .unwrap()
                .is_nil()
        );

        assert!(ctx.key_reader_scopes.leave(outer_scope).is_none());
    }

    #[test]
    fn coalesce_resize_events_collapses_burst_per_frame_and_preserves_barriers() {
        let req_id = neovm_value::display_vocab::GuiResizeRequestId::new(7).unwrap();
        let events = vec![
            InputEvent::Resize {
                width: 810,
                height: 600,
                scale_factor: 1.0,
                emacs_frame_id: 1,
            },
            InputEvent::Resize {
                width: 500,
                height: 400,
                scale_factor: 1.0,
                emacs_frame_id: 2,
            },
            InputEvent::Resize {
                width: 820,
                height: 600,
                scale_factor: 1.0,
                emacs_frame_id: 1,
            },
            InputEvent::Resize {
                width: 830,
                height: 600,
                scale_factor: 1.0,
                emacs_frame_id: 1,
            },
            InputEvent::ResizeRequestCompleted {
                request_id: req_id,
                emacs_frame_id: 1,
            },
            InputEvent::Resize {
                width: 840,
                height: 600,
                scale_factor: 1.0,
                emacs_frame_id: 1,
            },
            InputEvent::Resize {
                width: 850,
                height: 600,
                scale_factor: 1.0,
                emacs_frame_id: 1,
            },
            InputEvent::Resize {
                width: 520,
                height: 400,
                scale_factor: 1.0,
                emacs_frame_id: 2,
            },
        ];

        let coalesced = coalesce_resize_events(events, Some(1));
        assert_eq!(coalesced.len(), 4);
        assert!(matches!(
            coalesced[0],
            InputEvent::Resize {
                width: 830,
                height: 600,
                emacs_frame_id: 1,
                ..
            }
        ));
        assert!(matches!(
            coalesced[1],
            InputEvent::ResizeRequestCompleted {
                request_id,
                emacs_frame_id: 1,
            } if request_id == req_id
        ));
        assert!(matches!(
            coalesced[2],
            InputEvent::Resize {
                width: 850,
                height: 600,
                emacs_frame_id: 1,
                ..
            }
        ));
        assert!(matches!(
            coalesced[3],
            InputEvent::Resize {
                width: 520,
                height: 400,
                emacs_frame_id: 2,
                ..
            }
        ));

        // Mixing `emacs_frame_id == 0` with the selected frame's explicit ID
        // must respect fullscreen and insets barriers and coalesce same-frame
        // resizes across 0 / selected-id aliasing.
        let aliased = vec![
            InputEvent::Resize {
                width: 900,
                height: 600,
                scale_factor: 1.0,
                emacs_frame_id: 0,
            },
            InputEvent::WindowFullscreenChanged {
                fullscreen: neovm_value::display_vocab::FrameFullscreen::Maximized,
                emacs_frame_id: 1,
            },
            InputEvent::Resize {
                width: 910,
                height: 600,
                scale_factor: 1.0,
                emacs_frame_id: 1,
            },
            InputEvent::Resize {
                width: 920,
                height: 600,
                scale_factor: 1.0,
                emacs_frame_id: 0,
            },
            InputEvent::WindowFrameInsetsChanged {
                insets: neovm_value::display_vocab::NativeFrameInsets::default(),
                emacs_frame_id: 0,
            },
            InputEvent::Resize {
                width: 930,
                height: 600,
                scale_factor: 1.0,
                emacs_frame_id: 1,
            },
        ];
        let aliased_coalesced = coalesce_resize_events(aliased, Some(1));
        assert_eq!(aliased_coalesced.len(), 5);
        assert!(matches!(
            aliased_coalesced[0],
            InputEvent::Resize { width: 900, .. }
        ));
        assert!(matches!(
            aliased_coalesced[1],
            InputEvent::WindowFullscreenChanged { .. }
        ));
        assert!(matches!(
            aliased_coalesced[2],
            InputEvent::Resize { width: 920, .. }
        ));
        assert!(matches!(
            aliased_coalesced[3],
            InputEvent::WindowFrameInsetsChanged { .. }
        ));
        assert!(matches!(
            aliased_coalesced[4],
            InputEvent::Resize { width: 930, .. }
        ));
    }
}
