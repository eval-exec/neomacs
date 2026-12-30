//! Command-loop and keyboard state owned by the evaluator (stage-4 W2/E6b).
//!
//! Plain data moved verbatim out of `keyboard.rs`: the command loop, the
//! keyboard runtime with its active and parked `KBoard` state, prefix
//! arguments, presented-interaction records and the echo-keystroke state,
//! together with the fixed keyboard symbol table the read path shares with it.
//! Display and system behaviour operate on this state from above; the GC walk
//! keeps the same per-field visit order (`gc_pacing.rs`, group `command_loop`).

use std::collections::{HashMap, VecDeque};
use std::time::Instant;

use neovm_value::display_vocab::FrameId;
use neovm_value::heap_types::LispString;
use neovm_value::system_vocab::input::{
    ExecutingKbdMacroRuntimeSnapshot, InputPendingFilter, KeySequenceRecording,
};

use crate::emacs_core::eval::frontend_events::FrontendEventQueue;
use crate::emacs_core::eval::keyboard::InputEvent;
#[cfg(any(test, feature = "test-support"))]
use crate::emacs_core::eval::keyboard::KeyEvent;
use crate::emacs_core::eval::keyboard_input::KeyboardInputDecoder;
use neovm_edit::buffer::{CharLen, CharPos0, CharRange, TextPropertyTable};
use neovm_value::intern::{WellKnown, intern};
use neovm_value::tagged::value::SymbolMode;
use neovm_value::value::Value;

/// Lisp mouse area retained by an immutable displayed presentation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PresentedMouseArea {
    TabBar,
}

/// Evaluator-owned meaning for one opaque renderer interaction id.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PresentedMouseTarget {
    pub area: PresentedMouseArea,
    pub posn_string: Value,
}

#[derive(Default)]
struct InteractionPresentation {
    targets: Vec<PresentedMouseTarget>,
}

/// Retains the Lisp meaning paired with immutable displayed frame snapshots.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct PresentedInteractions {
    next_presentation: u64,
    presentations: HashMap<u64, InteractionPresentation>,
}

impl Default for PresentedInteractions {
    fn default() -> Self {
        Self {
            next_presentation: 1,
            presentations: HashMap::new(),
        }
    }
}

impl PresentedInteractions {
    pub fn begin(&mut self) -> u64 {
        let id = self.next_presentation;
        self.next_presentation = self.next_presentation.saturating_add(1);
        id
    }

    pub fn last_issued(&self) -> u64 {
        self.next_presentation.saturating_sub(1)
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn register_mouse_target(
        &mut self,
        presentation: u64,
        target: PresentedMouseTarget,
    ) -> u32 {
        let presentation = self.presentations.entry(presentation).or_default();
        let id = u32::try_from(presentation.targets.len())
            .expect("interaction presentation exceeds u32 target capacity");
        presentation.targets.push(target);
        id
    }

    pub fn resolve(&self, presentation: u64, interaction: u32) -> Option<PresentedMouseTarget> {
        self.presentations
            .get(&presentation)?
            .targets
            .get(interaction as usize)
            .copied()
    }

    pub fn retire(&mut self, presentation: u64) {
        self.presentations.remove(&presentation);
    }
}

impl neovm_value::gc_trace::GcTrace for PresentedInteractions {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        for presentation in self.presentations.values() {
            roots.extend(presentation.targets.iter().map(|target| target.posn_string));
        }
    }
}

/// Where one key in the in-progress `read-key-sequence` buffer came from.
///
/// GNU Emacs (`src/keyboard.c:11389-11675`) tracks provenance through separate
/// reader flags (`mock_input <= t`, `used_mouse_menu`, `fake_prefixed_keys`).
/// Carrying provenance on every buffered key lets area-key expansion,
/// `last-nonmenu-event` updates, and translation replays derive their behavior
/// from one typed source of truth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum KeyEventOrigin {
    /// Freshly read from the keyboard or unread queue (GNU `mock_input <= t`,
    /// `!used_mouse_menu`).
    Keyboard,
    /// Direct native non-key event from the platform input queue (e.g.
    /// `NS_NONKEY_EVENT` / `NativeToolBarSelection`: GNU `mock_input <= t`,
    /// `used_mouse_menu = true`). Admits bar-area prefix expansion like any
    /// directly read event, while leaving `last-nonmenu-event` untouched.
    NativeNonKey,
    /// Selected via a mouse popup menu or `(EVENT . disabled)` menu tail
    /// marker (GNU `used_mouse_menu = true`, not a direct bar event).
    MenuSelection,
    /// Produced by a translation map (`input-decode-map`,
    /// `local-function-key-map`, `key-translation-map`), mouse modifier
    /// fallback, or shift translation.
    Translation,
    /// Imaginary prefix key inserted for a mouse or bar area (e.g.
    /// `mode-line`, `menu-bar`, `tool-bar`, `tab-bar`).
    SyntheticArea,
}

impl KeyEventOrigin {
    /// Whether an event of this origin may become a bar-area prefix target
    /// (`menu-bar`, `tool-bar`, `tab-bar` non-click events: GNU
    /// `mock_input <= t`, `src/keyboard.c:11484-11492`).
    #[inline]
    pub(crate) const fn admits_bar_area_prefix(self) -> bool {
        matches!(self, Self::Keyboard | Self::NativeNonKey)
    }

    /// Whether this event updates `last-nonmenu-event` (GNU
    /// `if (!used_mouse_menu) last_nonmenu_event = key`,
    /// `src/keyboard.c:11672-11673`).
    #[inline]
    pub(crate) const fn updates_last_nonmenu_event(self) -> bool {
        !self.is_menu_origin()
    }

    /// Whether this event originated from a native non-key or popup menu
    /// (GNU `used_mouse_menu`).
    #[inline]
    pub(crate) const fn is_menu_origin(self) -> bool {
        matches!(self, Self::NativeNonKey | Self::MenuSelection)
    }
}

/// One key in `read-key-sequence` together with its provenance.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct ProvenancedKey {
    pub(crate) event: Value,
    pub(crate) origin: KeyEventOrigin,
}

impl ProvenancedKey {
    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) const fn new(event: Value, origin: KeyEventOrigin) -> Self {
        Self { event, origin }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct ReadKeySequenceBuffers {
    raw_events: Vec<Value>,
    translated_events: Vec<Value>,
    /// Per-key provenance aligned 1:1 with `translated_events`.
    translated_origins: Vec<KeyEventOrigin>,
    /// The mouse events that got a key for their area in this read: GNU
    /// `fake_prefixed_keys`. They are known by identity, and kept alive here
    /// so that no later event can take the place of one.
    expanded_mouse_events: Vec<Value>,
}

#[derive(Clone, Debug, Default)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct ReadKeySequenceState {
    buffers: Option<Box<ReadKeySequenceBuffers>>,
}

impl PartialEq for ReadKeySequenceState {
    fn eq(&self, other: &Self) -> bool {
        self.raw_events() == other.raw_events()
            && self.translated_events() == other.translated_events()
            && self.translated_origins() == other.translated_origins()
            && self.expanded_mouse_events() == other.expanded_mouse_events()
    }
}

impl neovm_value::gc_trace::GcTrace for ReadKeySequenceState {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        if let Some(buffers) = &self.buffers {
            for events in [
                &buffers.raw_events,
                &buffers.translated_events,
                &buffers.expanded_mouse_events,
            ] {
                roots.extend(events.iter().copied());
            }
        }
    }
}

impl ReadKeySequenceState {
    pub fn new() -> Self {
        Self::default()
    }

    fn buffers_mut(&mut self) -> &mut ReadKeySequenceBuffers {
        self.buffers.get_or_insert_with(Default::default)
    }

    pub fn reset(&mut self) {
        if let Some(buffers) = &mut self.buffers {
            buffers.raw_events.clear();
            buffers.translated_events.clear();
            buffers.translated_origins.clear();
            buffers.expanded_mouse_events.clear();
        }
    }

    /// Remember that the key before `event` says where the mouse was.
    pub(crate) fn mark_expanded(&mut self, event: Value) {
        if !self.is_expanded(&event) {
            self.buffers_mut().expanded_mouse_events.push(event);
        }
    }

    pub(crate) fn is_expanded(&self, event: &Value) -> bool {
        self.expanded_mouse_events().contains(event)
    }

    fn expanded_mouse_events(&self) -> &[Value] {
        self.buffers
            .as_deref()
            .map_or(&[], |buffers| &buffers.expanded_mouse_events)
    }

    /// Where the last of `events` starts, with the key for its area: GNU
    /// `last_real_key_start`. Dropping the event keeps what is before it.
    pub(crate) fn last_event_start(&self, events: &[Value]) -> usize {
        match events {
            [] => 0,
            [before @ .., last] if self.is_expanded(last) => before.len().saturating_sub(1),
            [before @ .., _] => before.len(),
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn push_input_event(&mut self, event: Value) {
        self.push_input_event_with_origin(event, KeyEventOrigin::Keyboard);
    }

    pub(crate) fn push_input_event_with_origin(&mut self, event: Value, origin: KeyEventOrigin) {
        let buffers = self.buffers_mut();
        buffers.raw_events.push(event);
        buffers.translated_events.push(event);
        buffers.translated_origins.push(origin);
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn replace_translated_keys(&mut self, keys: Vec<ProvenancedKey>) {
        let buffers = self.buffers_mut();
        buffers.translated_events.clear();
        buffers.translated_origins.clear();
        buffers.translated_events.reserve(keys.len());
        buffers.translated_origins.reserve(keys.len());
        for key in keys {
            buffers.translated_events.push(key.event);
            buffers.translated_origins.push(key.origin);
        }
    }

    pub(crate) fn replace_events_with_keys(&mut self, keys: Vec<ProvenancedKey>) {
        let buffers = self.buffers_mut();
        buffers.raw_events.clear();
        buffers.translated_events.clear();
        buffers.translated_origins.clear();
        buffers.raw_events.reserve(keys.len());
        buffers.translated_events.reserve(keys.len());
        buffers.translated_origins.reserve(keys.len());
        for key in keys {
            buffers.raw_events.push(key.event);
            buffers.translated_events.push(key.event);
            buffers.translated_origins.push(key.origin);
        }
    }

    pub(crate) fn raw_events(&self) -> &[Value] {
        self.buffers
            .as_deref()
            .map_or(&[], |buffers| &buffers.raw_events)
    }

    pub(crate) fn translated_events(&self) -> &[Value] {
        self.buffers
            .as_deref()
            .map_or(&[], |buffers| &buffers.translated_events)
    }

    pub(crate) fn translated_origins(&self) -> &[KeyEventOrigin] {
        self.buffers
            .as_deref()
            .map_or(&[], |buffers| &buffers.translated_origins)
    }

    pub(crate) fn translated_keys(&self) -> Vec<ProvenancedKey> {
        self.translated_events()
            .iter()
            .copied()
            .zip(self.translated_origins().iter().copied())
            .map(|(event, origin)| ProvenancedKey::new(event, origin))
            .collect()
    }

    pub(crate) fn last_translated_key(&self) -> Option<ProvenancedKey> {
        let event = *self.translated_events().last()?;
        let origin = *self.translated_origins().last()?;
        Some(ProvenancedKey::new(event, origin))
    }

    /// Last buffered key whose provenance permits updating `last-nonmenu-event`.
    pub(crate) fn last_nonmenu_event(&self) -> Option<Value> {
        self.translated_events()
            .iter()
            .copied()
            .zip(self.translated_origins().iter().copied())
            .rev()
            .find_map(|(event, origin)| origin.updates_last_nonmenu_event().then_some(event))
    }

    pub fn snapshot(&self) -> (Vec<Value>, Vec<Value>) {
        (
            self.translated_events().to_vec(),
            self.raw_events().to_vec(),
        )
    }
}

/// The current prefix argument state.
#[derive(Clone, Debug, PartialEq)]
pub enum PrefixArg {
    /// No prefix argument.
    None,
    /// Numeric prefix (e.g., C-u 4, M-3).
    Numeric(i64),
    /// Raw prefix (C-u without number).
    Raw(i32), // number of C-u presses: 1 = (4), 2 = (16), etc.
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MousePixelPositionState {
    pub frame_id: Option<FrameId>,
    pub x: i64,
    pub y: i64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub struct PresentedMouseObservation {
    pub presentation: u64,
    pub hit: Option<neomacs_display_protocol::PresentedHit>,
    pub x: f32,
    pub y: f32,
    pub frame_id: u64,
}

impl PrefixArg {
    /// Convert to Lisp value for `current-prefix-arg`.
    pub fn to_value(&self) -> Value {
        match self {
            PrefixArg::None => Value::NIL,
            PrefixArg::Numeric(n) => Value::fixnum(*n),
            PrefixArg::Raw(n) => {
                let val = 4i64.pow(*n as u32);
                Value::list(vec![Value::fixnum(val)])
            }
        }
    }

    /// Numeric value (for commands that use the prefix as a count).
    pub fn numeric_value(&self) -> i64 {
        match self {
            PrefixArg::None => 1,
            PrefixArg::Numeric(n) => *n,
            PrefixArg::Raw(n) => 4i64.pow(*n as u32),
        }
    }
}

// ---------------------------------------------------------------------------
// Command loop state
// ---------------------------------------------------------------------------

/// Payload of an active immediate key echo (`KeyEchoState::Immediate`).
///
/// Boxed inside `KeyEchoState` so cold echo-area strings stay off the hot
/// inline `CommandLoop` / `KBoard` layout inside `Context`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct ImmediateKeyEcho {
    /// Original Lisp prompt text, including interval properties.  GNU's
    /// kboard stores `echo_prompt` as a Lisp string rather than flattening
    /// it to bytes, so rebuilding a prefix echo must retain faces and
    /// other display properties.
    pub prompt: Option<LispString>,
    /// GNU `echo_string`: what the echo area shows, prompt and dash
    /// included.
    pub text: LispString,
}

/// Ownership of the echo-area message by GNU's keyboard echo machinery.
///
/// `immediate_echo` in GNU `keyboard.c` is not just a rendering preference:
/// once the idle delay has elapsed, each subsequently read event clears the
/// old cells and immediately rebuilds the complete pending key sequence.  A
/// closed state keeps that lifecycle distinct from ordinary Lisp messages.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum KeyEchoState {
    #[default]
    Inactive,
    Immediate(Box<ImmediateKeyEcho>),
}

impl KeyEchoState {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn immediate(prompt: Option<LispString>, text: LispString) -> Self {
        Self::Immediate(Box::new(ImmediateKeyEcho { prompt, text }))
    }
}

/// GNU `ok_to_echo_at_next_pause` (`src/keyboard.c:181-184`): whether the echo
/// on display goes on when the next read starts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum KeyEchoContinuation {
    /// Something other than a key was shown last. The next read leaves it on
    /// display and starts its echo afresh.
    #[default]
    Ends,
    /// The keyboard recorded a key, and no message came after it.
    GoesOn,
}

impl neovm_value::gc_trace::GcTrace for KeyEchoState {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        self.trace_roots_with(&mut |root| roots.push(root));
    }

    fn trace_roots_with(&self, visit: &mut dyn FnMut(Value)) {
        match self {
            Self::Inactive => {}
            Self::Immediate(echo) => {
                if let Some(prompt) = &echo.prompt {
                    prompt.trace_roots_with(visit);
                }
                echo.text.trace_roots_with(visit);
            }
        }
    }
}

/// Per-invocation state of the active key reader suspended while a nested key
/// read runs.
///
/// GNU `read_key_sequence` keeps its in-progress accumulator (`keybuf`, `t`)
/// and result in C stack locals, so a timer, process filter, translation
/// callback, menu popup, or input method that performs its own key read
/// automatically gets an independent reader. Neomacs stores the active reader
/// on `KBoard`; saving and restoring this bundle around a nested read gives
/// the same isolation.
///
/// Published keyboard state is deliberately not part of this bundle. GNU's
/// `this_command_keys`/`raw_keybuf` and `immediate_echo` belong to the
/// `kboard`, not to one `read_key_sequence` invocation: a nested read's
/// published keys and echo changes remain visible after it returns, and an
/// ordinary message printed during a nested read keeps GNU's `cancel_echoing`
/// effect. GNU only saves/restores those fields around the input method call
/// (`src/keyboard.c:3268-3315`), which has its own snapshot.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SuspendedKeyReaderState {
    sequence: ReadKeySequenceState,
}

impl SuspendedKeyReaderState {
    pub(crate) fn take(keyboard: &mut KBoard) -> Self {
        Self {
            sequence: std::mem::take(&mut keyboard.current_key_sequence),
        }
    }

    pub(crate) fn restore(self, keyboard: &mut KBoard) {
        keyboard.current_key_sequence = self.sequence;
    }

    pub(crate) fn trace_roots_with(&self, visit: &mut dyn FnMut(Value)) {
        let mut roots = Vec::new();
        neovm_value::gc_trace::GcTrace::trace_roots(&self.sequence, &mut roots);
        roots.into_iter().for_each(visit);
    }
}

/// Identity of one entered key-reader scope, used to remove only that scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct KeyReaderScopeToken(u64);

/// A suspended reader together with the terminal whose board owns it.
///
/// Nested reads can switch the selected terminal. Restoring must target the
/// originating terminal's board without selecting it or touching the board of
/// the terminal that happened to be selected when the nested read returned.
#[derive(Debug)]
pub(crate) struct SuspendedKeyReader {
    terminal_id: u64,
    state: SuspendedKeyReaderState,
}

#[derive(Debug)]
enum KeyReaderFrameKind {
    /// The outermost read owns `KBoard`'s reader state directly. Its final
    /// state remains published when the read returns.
    Outermost,
    /// A nested read owns `KBoard` while its caller's state is suspended here.
    Suspended(SuspendedKeyReader),
}

/// Publication positions owned by one `read_key_sequence` invocation.
///
/// Published command keys are keyboard-wide, but GNU's translation replay
/// (`this_command_key_count = keys_start` followed by replaying `keybuf`)
/// needs this invocation's own starting prefix and its published events
/// separately from the mutable accumulator. Keeping this per frame lets a
/// translation rewrite restore the invoking consumption point without
/// rolling back the shared publication when no translation occurs.
#[derive(Debug, Default)]
enum KeySequencePublication {
    /// The keys of this read are nobody's command keys.
    #[default]
    Unrecorded,
    Recorded {
        /// Published command keys present when this invocation began reading.
        baseline: Vec<Value>,
        /// Command keys this invocation published for its accumulator
        /// positions, retaining unstripped mouse fallback events where GNU
        /// keeps them.
        published: Vec<Value>,
    },
}

impl KeySequencePublication {
    fn begin(recording: KeySequenceRecording, command_keys: &[Value]) -> Self {
        match recording {
            KeySequenceRecording::StartOver
            | KeySequenceRecording::ContinueCommand
            | KeySequenceRecording::WithinSequence => Self::Recorded {
                baseline: command_keys.to_vec(),
                published: Vec::new(),
            },
            KeySequenceRecording::Unrecorded => Self::Unrecorded,
        }
    }

    fn record(&mut self, event: Value) {
        if let Self::Recorded { published, .. } = self {
            published.push(event);
        }
    }

    /// The command keys once EVENTS replace OLD_TRANSLATED, or nothing if
    /// this read records none.
    fn rewrite_translation(
        &mut self,
        old_translated: &[Value],
        events: &[Value],
    ) -> Option<Vec<Value>> {
        let Self::Recorded {
            baseline,
            published,
        } = self
        else {
            return None;
        };
        // Preserve any prefix elements that diverged from `translated_events`
        // only because of mouse modifier fallback (`double-down-mouse-1` ->
        // `down-mouse-1`, GNU `src/keyboard.c:11546-11673`).
        let shared_prefix = old_translated
            .iter()
            .zip(events.iter())
            .take_while(|(old, new)| old == new)
            .count()
            .min(published.len());
        published.truncate(shared_prefix);
        published.extend_from_slice(&events[shared_prefix..]);
        Some(baseline.iter().chain(&*published).copied().collect())
    }

    fn trace_roots_with(&self, visit: &mut dyn FnMut(Value)) {
        if let Self::Recorded {
            baseline,
            published,
        } = self
        {
            for event in baseline.iter().chain(published) {
                visit(*event);
            }
        }
    }
}

#[derive(Debug)]
struct KeyReaderFrame {
    token: KeyReaderScopeToken,
    kind: KeyReaderFrameKind,
    publication: KeySequencePublication,
}

/// Stack of key-reader invocations, following GNU's per-invocation
/// `read_key_sequence` stack state.
///
/// The outermost frame commits the result to `KBoard`; every nested frame
/// takes the enclosing reader state out of `KBoard` on entry and restores it
/// on exit, including error and quit unwinds.
#[derive(Debug, Default)]
pub(crate) struct KeyReaderScopeStack {
    frames: Vec<KeyReaderFrame>,
    next_token: u64,
}

impl KeyReaderScopeStack {
    pub(crate) fn enter(&mut self, terminal_id: u64, keyboard: &mut KBoard) -> KeyReaderScopeToken {
        let token = KeyReaderScopeToken(self.next_token);
        self.next_token = self.next_token.wrapping_add(1);
        let kind = if self.frames.is_empty() {
            KeyReaderFrameKind::Outermost
        } else {
            KeyReaderFrameKind::Suspended(SuspendedKeyReader {
                terminal_id,
                state: SuspendedKeyReaderState::take(keyboard),
            })
        };
        self.frames.push(KeyReaderFrame {
            token,
            kind,
            publication: KeySequencePublication::default(),
        });
        token
    }

    pub(crate) fn begin_key_sequence_publication(
        &mut self,
        recording: KeySequenceRecording,
        command_keys: &[Value],
    ) {
        if let Some(frame) = self.frames.last_mut() {
            frame.publication = KeySequencePublication::begin(recording, command_keys);
        }
    }

    pub(crate) fn record_published_command_key(&mut self, event: Value) {
        if let Some(frame) = self.frames.last_mut() {
            frame.publication.record(event);
        }
    }

    pub(crate) fn rewrite_published_command_keys(
        &mut self,
        old_translated: &[Value],
        events: &[Value],
    ) -> Option<Vec<Value>> {
        self.frames
            .last_mut()?
            .publication
            .rewrite_translation(old_translated, events)
    }

    pub(crate) fn leave(&mut self, token: KeyReaderScopeToken) -> Option<SuspendedKeyReader> {
        if !self.frames.last().is_some_and(|frame| frame.token == token) {
            debug_assert!(
                false,
                "key reader scope token does not match the active scope"
            );
            return None;
        }
        match self.frames.pop() {
            Some(KeyReaderFrame {
                kind: KeyReaderFrameKind::Suspended(suspended),
                ..
            }) => Some(suspended),
            _ => None,
        }
    }

    pub(crate) fn trace_roots_with(&self, visit: &mut dyn FnMut(Value)) {
        for frame in &self.frames {
            frame.publication.trace_roots_with(visit);
            if let KeyReaderFrameKind::Suspended(suspended) = &frame.kind {
                suspended.state.trace_roots_with(visit);
            }
        }
    }
}

/// Semantic pieces of a keyboard-owned echo message.
///
/// Keeping key names distinct from prose makes it impossible to change the
/// wording while accidentally retaining GNU's old numeric property offsets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyEchoSegment {
    Plain(&'static str),
    KeyBinding(&'static str),
}

impl KeyEchoSegment {
    #[doc(hidden)]
    pub const fn text(self) -> &'static str {
        match self {
            Self::Plain(text) | Self::KeyBinding(text) => text,
        }
    }
}

/// Build GNU `echo_add_key`'s help-event suffix with its semantic key names
/// carrying the `help-key-binding` face.
pub(crate) fn help_event_echo_suffix() -> LispString {
    const SEGMENTS: [KeyEchoSegment; 5] = [
        KeyEchoSegment::Plain(" (Type "),
        KeyEchoSegment::KeyBinding("?"),
        KeyEchoSegment::Plain(" for further options, "),
        KeyEchoSegment::KeyBinding("C-q"),
        KeyEchoSegment::Plain(" for quick help)"),
    ];

    let mut text = String::new();
    let mut key_binding_ranges = Vec::new();
    for segment in SEGMENTS {
        let start = CharPos0::new(text.chars().count());
        text.push_str(segment.text());
        if matches!(segment, KeyEchoSegment::KeyBinding(_)) {
            key_binding_ranges.push(CharRange::from_start_len(
                start,
                CharLen::new(segment.text().chars().count()),
            ));
        }
    }

    let suffix = LispString::from_utf8(&text);
    let mut properties = TextPropertyTable::new();
    for range in key_binding_ranges {
        properties.put_property_in_char_range(
            range,
            Value::symbol("face"),
            Value::symbol("help-key-binding"),
        );
    }
    suffix.with_text_properties(properties)
}

/// How many command keys one terminal's board had at one point of a key
/// sequence; only `KeyboardRuntime::command_key_mark` makes one, and it
/// rewinds the board it was taken from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CommandKeyMark {
    terminal_id: u64,
    count: usize,
}

/// The keys of the current command: GNU `this_command_keys` with its count
/// and `this_single_command_key_start` (src/keyboard.c:140-162).
///
/// The command's last key sequence starts at `single_start`; a prefix
/// argument or an earlier sequence comes before it. GNU can leave the start
/// behind the last key, and then no single sequence is known.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandKeys {
    keys: Vec<Value>,
    single_start: usize,
}

impl CommandKeys {
    /// Every key of the command, for `this-command-keys`.
    pub fn all(&self) -> &[Value] {
        &self.keys
    }

    /// The keys of the last key sequence, for `this-single-command-keys`.
    pub fn single(&self) -> &[Value] {
        self.keys.get(self.single_start..).unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// GNU `add_command_key`.
    pub(crate) fn push(&mut self, key: Value) {
        self.keys.push(key);
    }

    /// Forget the keys and where the last sequence starts, as at the end of
    /// a command.
    pub(crate) fn restart(&mut self) {
        self.replace(Vec::new());
    }

    /// Forget the keys only, as `clear-this-command-keys` does.
    pub(crate) fn forget_keys(&mut self) {
        self.keys.clear();
    }

    /// Make KEYS one key sequence, as `set--this-command-keys` does.
    pub(crate) fn replace(&mut self, keys: Vec<Value>) {
        self.keys = keys;
        self.single_start = 0;
    }

    /// Put back the KEYS that a minibuffer saved. GNU `read_minibuf_unwind`
    /// does not touch the start (src/minibuf.c:1144-1146).
    pub(crate) fn restore_keys(&mut self, keys: Vec<Value>) {
        self.keys = keys;
    }

    /// A key sequence starts after the keys recorded so far
    /// (src/keyboard.c:11012).
    pub(crate) fn begin_sequence(&mut self) {
        self.single_start = self.keys.len();
    }

    /// The key sequence being read has LENGTH keys now, and they are the
    /// last ones recorded (src/keyboard.c:11676-11688).
    pub(crate) fn sequence_has_length(&mut self, length: usize) {
        self.single_start = self.keys.len().saturating_sub(length);
    }

    fn truncate(&mut self, count: usize) {
        self.keys.truncate(count);
    }

    fn trace_roots(&self, roots: &mut Vec<Value>) {
        roots.extend(self.keys.iter().copied());
    }
}

/// The events that the key-sequence reader itself read, before translation:
/// GNU `raw_keybuf` (src/keyboard.c:151-154), for
/// `this-single-command-raw-keys`.
///
/// Like GNU's it belongs to the editor, not to one keyboard, and no replay,
/// minibuffer or input method takes a key back. It only grows until
/// something starts it over.
#[derive(Debug, Default)]
pub struct RawKeyBuffer {
    events: Vec<Value>,
}

impl RawKeyBuffer {
    pub fn events(&self) -> &[Value] {
        &self.events
    }

    pub(crate) fn push(&mut self, event: Value) {
        self.events.push(event);
    }

    pub(crate) fn start_over(&mut self) {
        self.events.clear();
    }

    fn trace_roots(&self, roots: &mut Vec<Value>) {
        roots.extend(self.events.iter().copied());
    }
}

/// Keyboard-local state owned by the active terminal/keyboard.
///
/// GNU Emacs keeps unread events, command-key history, translation maps, and
/// keyboard-macro playback on `kboard` state. NeoVM still has one active
/// keyboard, but it now models that owner explicitly.
pub struct KBoard {
    /// Stateful decoder for raw byte batches from this terminal.
    pub(crate) tty_input_decoder: KeyboardInputDecoder,
    /// Deferred switch-frame/select-window event that should be delivered
    /// before ordinary unread input, matching GNU
    /// `unread_switch_frame` plus read-key-sequence delayed selection events.
    pub(crate) unread_selection_event: Option<Value>,
    /// Last frame observed by `internal-handle-focus-in`, matching GNU
    /// `internal_last_event_frame`.
    pub(crate) internal_last_event_frame: Option<FrameId>,
    /// Last known mouse position in frame pixel coordinates.
    pub mouse_pixel_position: Option<MousePixelPositionState>,
    /// Last immutable semantic hit paired with the raw pointer coordinates.
    pub presented_mouse_observation: Option<PresentedMouseObservation>,
    /// Last queued internal `help-echo` event for deduping mouse-motion help.
    pub last_help_echo_event: Option<Value>,
    /// Unread command events in the Lisp-visible Emacs event form.
    pub unread_events: VecDeque<Value>,
    /// Input typed on this keyboard while another keyboard held the input
    /// lock: GNU queues it on the keyboard's `kbd_queue` instead of reading
    /// it (`read_event_from_main_queue`, `src/keyboard.c:2350-2385`).  It is
    /// read, in order, once the lock is released.
    pub(crate) locked_out_input: VecDeque<InputEvent>,
    /// Current raw/translated key sequence being accumulated by the active
    /// `read_key_sequence` invocation. Nested reads suspend this state through
    /// `KeyReaderScopeStack` and restore it when they return.
    pub(crate) current_key_sequence: ReadKeySequenceState,
    /// The keys of the current command on this keyboard.
    pub(crate) command_keys: CommandKeys,
    /// Recent input history published through `recent-keys`.
    pub recent_input_events: Vec<Value>,
    /// Whether the current echo-area message is owned by keyboard echoing.
    pub(crate) key_echo_state: KeyEchoState,
    /// Whether that echo goes on when the next read starts.
    pub(crate) key_echo_continuation: KeyEchoContinuation,
    /// Terminal-local `input-decode-map`.
    input_decode_map: Value,
    /// Terminal-local `local-function-key-map`.
    local_function_key_map: Value,
    /// GNU `kbd_macro_buffer` up to `kbd_macro_ptr`: the events of the
    /// keyboard macro being defined.  Whether one is being defined, and the
    /// last one defined, are the keyboard's `defining-kbd-macro` and
    /// `last-kbd-macro` slots themselves (`src/macros.c`), which Lisp may
    /// set or bind; only the buffer is private to the keyboard.
    pub kbd_macro_events: Vec<Value>,
    /// GNU `kbd_macro_end`: the prefix of `kbd_macro_events` that belongs to
    /// completed commands.
    pub kbd_macro_end: usize,
    /// Keyboard macro being executed, as Lisp-visible Emacs events.
    pub executing_kbd_macro: Option<Vec<Value>>,
    /// Index into executing keyboard macro.
    pub kbd_macro_index: usize,
    /// Number of successful iterations for the innermost executing macro.
    pub(crate) executing_kbd_macro_iterations: usize,
    /// Open dribble file handle. GNU
    /// `src/keyboard.c:64 (FILE *dribble)` is the global file
    /// handle that `open-dribble-file` opens and
    /// `record_input_event` writes to. Keyboard audit Finding 11.
    dribble: Option<std::fs::File>,
    /// Neomacs's recursion guard for `input-method-function`.
    /// Quail also binds the Lisp function to nil during its nested reads.
    /// The saved-reader call scopes this flag across normal and error returns.
    pub(crate) in_input_method_function: bool,
    /// Whether this keyboard's `system-key-alist` has already been initialized
    /// from X11 `vendor-specific-keysyms` (`src/xterm.c:30882-30907`).
    /// Fits in the padding next to the other flag fields.
    pub(crate) system_key_alist_init: SystemKeyAlistInit,
    /// The mouse buttons that are down, and how often one was clicked in a row.
    pub(crate) mouse: Box<super::mouse_clicks::MouseButtons>,
}

/// Whether a terminal's keyboard has already run X11 `vendor-specific-keysyms`
/// initialization (`src/xterm.c:30882-30907`).
///
/// Reopening/reusing an already-open X11 display shares the live keyboard and
/// must not overwrite user edits to `system-key-alist`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SystemKeyAlistInit {
    #[default]
    Uninitialized,
    Initialized,
}

/// Frame-pixel bounding box of the last glyph reported by `mouse-movement`,
/// stored on the frame it belongs to (GNU keeps it per display with
/// `last_mouse_glyph_frame`; the frame stands in for that pointer, and it
/// lives outside `Context` so the JIT-pinned `Context` layout is unchanged).
///
/// Matches GNU Emacs `dpyinfo->last_mouse_glyph` (`src/pgtkterm.c:5929-5944`,
/// `src/xdisp.c:2789-2820`): while `mouse-fine-grained-tracking` and
/// `window-resize-pixelwise` are nil, pointer motion remaining inside this box
/// on the same frame updates `mouse-pixel-position` without
/// generating redundant `(mouse-movement ...)` events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LastMouseMotionGlyph {
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
}

impl LastMouseMotionGlyph {
    /// GNU forgets the glyph on motion over another frame, on leaving or
    /// unmapping the frame, and, on some window systems, on a button event
    /// ([`GlyphAfterButton`]), never on redisplay, so a redrawn frame keeps it.
    pub fn contains(self, px: i64, py: i64) -> bool {
        px >= self.x
            && px < self.x.saturating_add(self.width.max(1))
            && py >= self.y
            && py < self.y.saturating_add(self.height.max(1))
    }
}

/// GNU's `f->mouse_moved` flag: whether motion off the remembered glyph is
/// still waiting for `track-mouse` to read it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UnreadMotion {
    #[default]
    None,
    Pending,
}

/// Pointer motion state of one frame: the glyph the pointer was last seen on
/// and whether that sighting has been reported to Lisp.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameMouseMotion {
    pub glyph: Option<LastMouseMotionGlyph>,
    pub unread: UnreadMotion,
}

/// What a button or scroll event does to the remembered glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlyphAfterButton {
    /// X11 and PGTK clear `last_mouse_glyph_frame` (xterm.c:21953, 23664,
    /// pgtkterm.c:6129): the next motion is reported wherever it goes.
    Forget,
    /// The w32 and NS ports leave `last_mouse_glyph` alone (w32term.c, the
    /// WM_LBUTTONDOWN case; nsterm.m `mouseDown:`): a hand that trembles
    /// inside one character during a click reports no movement.
    Keep,
}

impl GlyphAfterButton {
    pub const HOST: Self = if cfg!(any(windows, target_os = "macos")) {
        Self::Keep
    } else {
        Self::Forget
    };
}

impl FrameMouseMotion {
    /// A button or scroll event: motion seen before it is no longer reported.
    pub fn after_button(&mut self, rule: GlyphAfterButton) {
        self.unread = UnreadMotion::None;
        match rule {
            GlyphAfterButton::Forget => self.glyph = None,
            GlyphAfterButton::Keep => {}
        }
    }
}

impl KBoard {
    /// Copied key-echo state for the re-homed keyboard oracle; the KBoard
    /// field stays private (N1).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn key_echo_state_copied(&self) -> KeyEchoState {
        self.key_echo_state.clone()
    }

    pub fn new() -> Self {
        Self {
            tty_input_decoder: KeyboardInputDecoder::default(),
            unread_selection_event: None,
            internal_last_event_frame: None,
            mouse_pixel_position: None,
            presented_mouse_observation: None,
            last_help_echo_event: None,
            unread_events: VecDeque::new(),
            locked_out_input: VecDeque::new(),
            current_key_sequence: ReadKeySequenceState::new(),
            command_keys: CommandKeys::default(),
            recent_input_events: Vec::new(),
            key_echo_state: KeyEchoState::Inactive,
            key_echo_continuation: KeyEchoContinuation::Ends,
            input_decode_map: Value::NIL,
            local_function_key_map: Value::NIL,
            kbd_macro_events: Vec::new(),
            kbd_macro_end: 0,
            executing_kbd_macro: None,
            kbd_macro_index: 0,
            executing_kbd_macro_iterations: 0,
            dribble: None,
            in_input_method_function: false,
            system_key_alist_init: SystemKeyAlistInit::Uninitialized,
            mouse: Box::default(),
        }
    }

    /// Open the dribble file at PATH for input event logging.
    /// Closes any previously open file. Mirrors GNU
    /// `Fopen_dribble_file` (`src/keyboard.c:12327-12367`):
    ///
    ///   if (dribble) fclose (dribble);
    ///   dribble = fopen (file, "w");
    ///   if (! dribble) report_file_error ("Opening dribble", file);
    ///
    /// Keyboard audit Finding 11.

    pub fn open_dribble_file(&mut self, path: &std::path::Path) -> std::io::Result<()> {
        self.close_dribble_file();
        #[expect(
            clippy::disallowed_methods,
            reason = "Emacs dribble file the user asked for; GNU file primitive, not the artifact seam."
        )]
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)?;
        self.dribble = Some(file);
        Ok(())
    }

    /// Close the dribble file. Mirrors GNU's
    /// `Fopen_dribble_file (Qnil)` path.
    pub fn close_dribble_file(&mut self) {
        if let Some(mut f) = self.dribble.take() {
            use std::io::Write;
            let _ = f.flush();
        }
    }

    /// Write an input event to the dribble file. Mirrors GNU
    /// `dribble_event` / the inline writes inside
    /// `kbd_buffer_get_event` (`src/keyboard.c:4053-4087`).
    /// A nil event is logged as `nil`; ASCII printable characters
    /// are written as themselves; other events are formatted via
    /// the standard event-to-string fallback. The dribble is
    /// flushed after every event so a crash leaves a complete
    /// record on disk.
    pub(crate) fn dribble_event(&mut self, event: Value) {
        let Some(file) = self.dribble.as_mut() else {
            return;
        };
        use std::io::Write;
        if let Some(ch) = event.as_fixnum() {
            if (32..127).contains(&ch) {
                let _ = write!(file, "{}", ch as u8 as char);
                let _ = file.flush();
                return;
            }
            let _ = write!(file, " 0x{:x}", ch);
            let _ = file.flush();
            return;
        }
        let _ = write!(file, " {}", event);
        let _ = file.flush();
    }

    pub(crate) fn set_terminal_translation_maps(
        &mut self,
        input_decode_map: Value,
        local_function_key_map: Value,
    ) {
        self.input_decode_map = input_decode_map;
        self.local_function_key_map = local_function_key_map;
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_input_decode_map(&mut self, map: Value) {
        self.input_decode_map = map;
    }

    pub fn input_decode_map(&self) -> Value {
        self.input_decode_map
    }

    pub(crate) fn set_local_function_key_map(&mut self, map: Value) {
        self.local_function_key_map = map;
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn local_function_key_map(&self) -> Value {
        self.local_function_key_map
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn unread_event(&mut self, event: Value) {
        self.unread_events.push_back(event);
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_unread_selection_event(&mut self, event: Value) {
        self.unread_selection_event = Some(event);
    }

    pub(crate) fn internal_last_event_frame(&self) -> Option<FrameId> {
        self.internal_last_event_frame
    }

    pub(crate) fn set_internal_last_event_frame(&mut self, frame_id: FrameId) {
        self.internal_last_event_frame = Some(frame_id);
    }

    #[doc(hidden)]
    pub fn clear_internal_last_event_frame(&mut self) {
        self.internal_last_event_frame = None;
    }

    pub fn mouse_pixel_position(&self) -> Option<MousePixelPositionState> {
        self.mouse_pixel_position
    }

    pub fn set_mouse_pixel_position(&mut self, frame_id: Option<FrameId>, x: i64, y: i64) {
        self.mouse_pixel_position = Some(MousePixelPositionState { frame_id, x, y });
    }

    /// Bare frame ids this keyboard keeps across a collection.
    ///
    /// GNU's `recent_keys` and the last-event frame hold the frame object
    /// (`frame.c:2898-2901`). These slots hold the id. The runtime pins the
    /// object before an explicit collection while the id is still here.
    pub(crate) fn collect_retained_frame_ids(&self, out: &mut Vec<u64>) {
        for event in &self.locked_out_input {
            event.retained_frame_ids(out);
        }
        if let Some(frame_id) = self.internal_last_event_frame {
            out.push(frame_id.0);
        }
        if let Some(state) = self.mouse_pixel_position
            && let Some(frame_id) = state.frame_id
        {
            out.push(frame_id.0);
        }
        if let Some(observation) = self.presented_mouse_observation
            && observation.frame_id != 0
        {
            out.push(observation.frame_id);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn unread_key(&mut self, event: KeyEvent) {
        self.unread_event(event.to_emacs_event_value());
    }

    pub fn record_input_event(&mut self, event: Value) {
        self.recent_input_events.push(event);
        if self.recent_input_events.len() > crate::emacs_core::eval::RECENT_INPUT_EVENT_LIMIT {
            self.recent_input_events.remove(0);
        }
        // GNU `kbd_buffer_get_event` writes every read event to
        // the dribble file (if open). Mirroring that here at the
        // canonical lossage-ring entry point captures every event
        // that flows through the keyboard module.
        self.dribble_event(event);
    }

    pub fn record_recent_command(&mut self, command: Value) {
        self.recent_input_events
            .push(Value::cons(Value::NIL, command));
        if self.recent_input_events.len() > crate::emacs_core::eval::RECENT_INPUT_EVENT_LIMIT {
            self.recent_input_events.remove(0);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn recent_input_events(&self) -> &[Value] {
        &self.recent_input_events
    }

    /// `start-kbd-macro`'s buffer reset (`src/macros.c:64-110`): empty, or
    /// holding the macro being appended to.
    pub(crate) fn reset_kbd_macro_buffer(&mut self, initial_events: &[Value]) {
        self.kbd_macro_events.clear();
        self.kbd_macro_events.extend_from_slice(initial_events);
        self.kbd_macro_end = self.kbd_macro_events.len();
    }

    /// The store half of GNU `store_kbd_macro_char` (`src/macros.c:180-199`).
    /// The witness proves the keyboard's `defining-kbd-macro` slot is
    /// non-nil, which only [`crate::emacs_core::eval::Context`] can check.
    pub(crate) fn record_kbd_macro_event(
        &mut self,
        _recording: &crate::emacs_core::eval::keyboard::KbdMacroRecording,
        event: Value,
    ) {
        self.kbd_macro_events.push(event);
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn finalize_kbd_macro_chars(&mut self) {
        self.kbd_macro_end = self.kbd_macro_events.len();
    }

    pub(crate) fn cancel_kbd_macro_events(&mut self) {
        self.kbd_macro_events.truncate(self.kbd_macro_end);
    }

    /// The events `end_kbd_macro` makes the macro (`src/macros.c:125-133`).
    pub(crate) fn finalized_kbd_macro_events(&self) -> &[Value] {
        &self.kbd_macro_events[..self.kbd_macro_end]
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn begin_executing_kbd_macro(&mut self, events: Vec<Value>) {
        self.executing_kbd_macro = Some(events);
        self.kbd_macro_index = 0;
        self.executing_kbd_macro_iterations = 0;
    }

    pub(crate) fn is_executing_kbd_macro(&self) -> bool {
        self.executing_kbd_macro.is_some()
    }

    pub(crate) fn finish_executing_kbd_macro(&mut self) {
        self.executing_kbd_macro = None;
        self.kbd_macro_index = 0;
    }

    #[doc(hidden)]
    pub fn snapshot_executing_kbd_macro_runtime(&self) -> ExecutingKbdMacroRuntimeSnapshot {
        ExecutingKbdMacroRuntimeSnapshot {
            events: self.executing_kbd_macro.clone(),
            index: self.kbd_macro_index,
        }
    }

    #[doc(hidden)]
    pub fn restore_executing_kbd_macro_runtime(
        &mut self,
        snapshot: ExecutingKbdMacroRuntimeSnapshot,
    ) {
        self.executing_kbd_macro = snapshot.events;
        self.kbd_macro_index = snapshot.index;
    }

    #[doc(hidden)]
    pub fn set_executing_kbd_macro_index(&mut self, index: usize) {
        self.kbd_macro_index = index;
    }

    #[doc(hidden)]
    pub fn note_executing_kbd_macro_iteration(&mut self, success_count: usize) {
        self.executing_kbd_macro_iterations = success_count;
    }
}

impl Default for KBoard {
    fn default() -> Self {
        Self::new()
    }
}

impl neovm_value::gc_trace::GcTrace for KBoard {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        // GNU marks echo_prompt for every keyboard, including parked ones
        // (keyboard.c:14638); the Context echo message is only the active copy.
        self.key_echo_state.trace_roots(roots);
        if let Some(event) = self.unread_selection_event {
            roots.push(event);
        }
        if let Some(event) = self.last_help_echo_event {
            roots.push(event);
        }
        self.mouse.trace_roots(roots);
        roots.extend(self.unread_events.iter().copied());
        self.current_key_sequence.trace_roots(roots);
        self.command_keys.trace_roots(roots);
        roots.extend(self.recent_input_events.iter().copied());
        roots.push(self.input_decode_map);
        roots.push(self.local_function_key_map);
        roots.extend(self.kbd_macro_events.iter().copied());
        if let Some(events) = &self.executing_kbd_macro {
            roots.extend(events.iter().copied());
        }
    }
}

/// Keyboard runtime state shared by the command loop.
///
/// This owns transport-facing queues plus the active keyboard-local `KBoard`
/// state, which is the nearest NeoVM equivalent to GNU `keyboard.c` +
/// `kboard`.
pub struct KeyboardRuntime {
    /// Input event queue used by unit tests and non-blocking command-loop paths.
    pub event_queue: VecDeque<InputEvent>,
    /// Input already received from the host but not yet returned by `read_char`.
    pub pending_input_events: FrontendEventQueue,
    /// Terminal id for the currently active `kboard`.
    active_terminal_id: u64,
    /// Parked keyboard-local state for terminals that are not currently active.
    parked_kboards: HashMap<u64, KBoard>,
    /// Keyboard-local command-loop state.
    pub kboard: KBoard,
    /// GNU `single_kboard` (`src/keyboard.c:112`).
    input_lock: KboardInputLock,
    /// GNU `kboard_stack` (`src/keyboard.c:862-868`): the keyboards that
    /// were current when a nested single-keyboard scope began.
    kboard_stack: Vec<StackedKboard>,
    /// GNU `raw_keybuf`, one for all keyboards.
    raw_keys: RawKeyBuffer,
}

/// One GNU `kboard_stack` entry.  GNU's `pop_kboard` looks the remembered
/// keyboard up in `terminal_list` (`src/keyboard.c:886-902`); deleting a
/// keyboard marks its entries here instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StackedKboard {
    /// The keyboard of this live terminal.
    Live(u64),
    /// A keyboard whose terminal was deleted while the scope ran.
    Deleted,
}

/// Which keyboards input is read from: GNU's `single_kboard` flag
/// (`src/keyboard.c:111-112`).
///
/// A command, a nested recursive edit, a minibuffer read and a tty menu lock
/// input to the current keyboard (`temporarily_switch_to_single_kboard`,
/// `src/keyboard.c:918-943`); input typed on another terminal waits until
/// the lock is released.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KboardInputLock {
    /// GNU's "any-kboard state": every keyboard's input is read.
    #[default]
    AnyKboard,
    /// GNU's "single-kboard state": only the current keyboard's input is read.
    SingleKboard,
}

/// GNU's `num_nonmacro_input_events` slot, reached by its Lisp name because
/// in GNU the Lisp name *is* the slot (`src/keyboard.c:13903`).
pub(crate) fn num_nonmacro_input_events_symbol() -> neovm_value::intern::SymId {
    static SYMBOL: std::sync::OnceLock<neovm_value::intern::SymId> = std::sync::OnceLock::new();
    *SYMBOL.get_or_init(|| intern("num-nonmacro-input-events"))
}

// Fixed keyboard spellings with GNU DEFSYM ids. GNU holds these as the
// `Qundefined` DEFSYM and the DEFVAR_LISP queue variables; the read-char path
// compared the printed spelling of `undefined` and re-interned both queue
// names on every input-method probe.
pub(crate) static UNDEFINED_SYMBOL: WellKnown = WellKnown::Undefined;
pub(crate) static SPECIAL_EVENT_MAP: WellKnown = WellKnown::SpecialEventMap;
pub(crate) static LAST_INPUT_EVENT: WellKnown = WellKnown::LastInputEvent;
pub(crate) static COMMAND_EXECUTE: WellKnown = WellKnown::CommandExecute;
pub(crate) static INTERNAL_TIMER_START_IDLE: WellKnown = WellKnown::InternalTimerStartIdle;
pub(crate) static HELP_CHAR: WellKnown = WellKnown::HelpChar;
pub(crate) static HELP_EVENT_LIST: WellKnown = WellKnown::HelpEventList;
pub(crate) static ECHO_KEYSTROKES: WellKnown = WellKnown::EchoKeystrokes;
pub(crate) static ECHO_KEYSTROKES_HELP: WellKnown = WellKnown::EchoKeystrokesHelp;
pub(crate) static EXECUTING_KBD_MACRO: WellKnown = WellKnown::ExecutingKbdMacro;
pub(crate) static INPUT_METHOD_FUNCTION: WellKnown = WellKnown::InputMethodFunction;
pub(crate) static KEY_TRANSLATION_MAP: WellKnown = WellKnown::KeyTranslationMap;
pub(crate) static LAST_NONMENU_EVENT: WellKnown = WellKnown::LastNonmenuEvent;
pub(crate) static THIS_COMMAND_KEYS_SHIFT_TRANSLATED: WellKnown =
    WellKnown::ThisCommandKeysShiftTranslated;
pub(crate) static TRANSLATE_UPPER_CASE_KEY_BINDINGS: WellKnown =
    WellKnown::TranslateUpperCaseKeyBindings;
pub(crate) static PREFIX_HELP_COMMAND: WellKnown = WellKnown::PrefixHelpCommand;
pub(crate) static AUTO_SAVE_TIMEOUT: WellKnown = WellKnown::AutoSaveTimeout;
pub(crate) static UNREAD_POST_INPUT_METHOD_EVENTS: WellKnown =
    WellKnown::UnreadPostInputMethodEvents;
pub(crate) static UNREAD_INPUT_METHOD_EVENTS: WellKnown = WellKnown::UnreadInputMethodEvents;

/// Scheduling priority of a low-level event in `kboard.unread_events`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QueuedUnreadEventPriority {
    /// Interactive / synchronous events (`unread_key`, `help-echo`,
    /// `insert-special-event` for non-background events) that run before
    /// polling new host input.
    Foreground,
    /// Asynchronous OS notification events (`file-notify`, `dbus-event`) that
    /// yield to pending user input (`C-g`, keyboard, mouse, resize) and
    /// periodically yield to redisplay / process service so a notification
    /// storm cannot starve interactive responsiveness (issue #1405).
    BackgroundSpecial,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InputEventHistoryDisposition {
    Record,
    SuppressDuringMacroPlayback,
}

/// Whether an event that was just recorded advances GNU's
/// `num_nonmacro_input_events` (`src/keyboard.c:3576`).
///
/// The counter is the `DEFVAR_INT` `num-nonmacro-input-events`
/// (`src/keyboard.c:13903`) -- Lisp and C read and write the *same*
/// `intmax_t`, which `maybe_call_debugger` compares against
/// `when_entered_debugger` (`src/eval.c:2212`).  A second Rust-side copy of it
/// was what made `(setq num-nonmacro-input-events 5)` invisible to the stamp
/// (ledger 183), so [`CommandLoop`] no longer holds one: it reports the
/// decision and the layer that owns the obarray performs the increment.
///
/// `#[must_use]` because dropping the answer is exactly the bug: the event was
/// recorded in the lossage ring and the counter silently did not move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use = "a recorded non-macro event must advance num-nonmacro-input-events"]
pub enum NonmacroInputEvent {
    /// `record_char` reached its `num_nonmacro_input_events++`.
    Counted,
    /// The event came from an executing keyboard macro, which GNU excludes
    /// (`src/keyboard.c:3469-3590`).
    SuppressedByMacroPlayback,
}

impl KeyboardRuntime {
    #[doc(hidden)]
    pub fn kboards(&self) -> impl Iterator<Item = &KBoard> {
        std::iter::once(&self.kboard).chain(self.parked_kboards.values())
    }

    #[doc(hidden)]
    pub(crate) fn input_event_history_disposition(&self) -> InputEventHistoryDisposition {
        if self.kboard.is_executing_kbd_macro() {
            InputEventHistoryDisposition::SuppressDuringMacroPlayback
        } else {
            InputEventHistoryDisposition::Record
        }
    }

    #[doc(hidden)]
    pub fn low_level_event_kind(event: Value, mode: SymbolMode) -> Option<&'static str> {
        let head = if event.is_cons() {
            event.cons_car()
        } else {
            event
        };
        head.as_symbol_name(mode)
    }

    pub(crate) fn classify_unread_event(
        event: Value,
        mode: SymbolMode,
    ) -> QueuedUnreadEventPriority {
        if event.is_cons()
            && matches!(
                Self::low_level_event_kind(event, mode),
                Some("file-notify" | "dbus-event")
            )
        {
            QueuedUnreadEventPriority::BackgroundSpecial
        } else {
            QueuedUnreadEventPriority::Foreground
        }
    }

    #[doc(hidden)]
    pub fn low_level_event_counts_as_pending(
        event: Value,
        filter: InputPendingFilter,
        ignored_while_no_input: &impl Fn(&str) -> bool,
        mode: SymbolMode,
    ) -> bool {
        Self::low_level_event_kind(event, mode)
            .is_none_or(|kind| !filter.ignores(kind, ignored_while_no_input))
    }

    pub fn new() -> Self {
        Self {
            event_queue: VecDeque::new(),
            pending_input_events: FrontendEventQueue::default(),
            active_terminal_id: crate::emacs_core::eval::protocol::tty_host::TERMINAL_ID,
            parked_kboards: HashMap::new(),
            kboard: KBoard::new(),
            input_lock: KboardInputLock::AnyKboard,
            kboard_stack: Vec::new(),
            raw_keys: RawKeyBuffer::default(),
        }
    }

    /// GNU `single_kboard`.
    pub fn input_lock(&self) -> KboardInputLock {
        self.input_lock
    }

    pub(crate) fn set_input_lock(&mut self, lock: KboardInputLock) {
        self.input_lock = lock;
    }

    /// GNU `push_kboard`'s record of the current keyboard.
    pub(crate) fn push_kboard_record(&mut self) {
        self.kboard_stack
            .push(StackedKboard::Live(self.active_terminal_id));
    }

    /// GNU `pop_kboard`'s record, `None` when no scope is open.
    pub(crate) fn pop_kboard_record(&mut self) -> Option<StackedKboard> {
        self.kboard_stack.pop()
    }

    /// The keyboards whose queued input `read_char` may read: only the
    /// current one in the single-kboard state (GNU `readable_events`,
    /// `src/keyboard.c:3701-3712`, and `read_char`'s `!single_kboard` scan,
    /// `src/keyboard.c:3042`).
    fn readable_kboards(&self) -> impl Iterator<Item = &KBoard> {
        let parked = match self.input_lock {
            KboardInputLock::AnyKboard => Some(self.parked_kboards.values()),
            KboardInputLock::SingleKboard => None,
        };
        std::iter::once(&self.kboard).chain(parked.into_iter().flatten())
    }

    /// Queue `event` on `terminal`'s keyboard while another keyboard holds
    /// the input lock.  A quit character replaces what the keyboard had
    /// queued (`kbd_buffer_store_buffered_event`, `src/keyboard.c:3794-3812`).
    pub(crate) fn defer_locked_out_input(
        &mut self,
        terminal: u64,
        event: InputEvent,
        replaces_queue: bool,
    ) {
        let kboard = if terminal == self.active_terminal_id {
            &mut self.kboard
        } else {
            self.parked_kboards.entry(terminal).or_default()
        };
        if replaces_queue {
            kboard.locked_out_input.clear();
        }
        kboard.locked_out_input.push_back(event);
    }

    /// The oldest input a released lock let through: the current keyboard's
    /// first, then another keyboard's, which becomes current (GNU
    /// `read_char`, `src/keyboard.c:3020-3050`).  None while the lock holds
    /// for another keyboard.
    pub(crate) fn take_released_locked_out_input(&mut self) -> Option<InputEvent> {
        if let Some(event) = self.kboard.locked_out_input.pop_front() {
            return Some(event);
        }
        if self.input_lock == KboardInputLock::SingleKboard {
            return None;
        }
        self.poll_parked_kboard(|kboard| kboard.locked_out_input.pop_front())
    }

    /// Frame objects named by ids this keyboard still holds.
    ///
    /// Called before a major collection (explicit or automatic) arms deleted
    /// frames, and again before concurrent mark termination. The lookup runs
    /// against the caller's explicit heap rather than TLS `TAGGED_HEAP` and
    /// happens outside `trace_roots` so root enumeration never re-enters the
    /// heap. An id whose object is already gone is not pinned. The caller
    /// stores the vector at the end of `Context` so the pin does not shift
    /// the fields after `command_loop`.
    pub(crate) fn retained_frame_pins_with(
        &self,
        frame_value: impl Fn(u64) -> Option<Value>,
    ) -> Vec<Value> {
        let mut ids = Vec::new();
        for event in self.event_queue.iter() {
            event.retained_frame_ids(&mut ids);
        }
        for event in self.pending_input_events.iter() {
            event.retained_frame_ids(&mut ids);
        }
        self.kboard.collect_retained_frame_ids(&mut ids);
        for kboard in self.parked_kboards.values() {
            kboard.collect_retained_frame_ids(&mut ids);
        }
        ids.sort_unstable();
        ids.dedup();
        ids.into_iter().filter_map(frame_value).collect()
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn active_terminal_id(&self) -> u64 {
        self.active_terminal_id
    }

    /// Restore a suspended reader to the terminal board that owned it.
    ///
    /// The selected terminal is intentionally left unchanged: a nested read
    /// may have selected another terminal, whose board must remain untouched.
    /// If the originating terminal was deleted while the nested read ran,
    /// there is no board left to restore and the saved state is dropped.
    pub(crate) fn restore_suspended_key_reader(&mut self, suspended: SuspendedKeyReader) {
        let SuspendedKeyReader { terminal_id, state } = suspended;
        if self.active_terminal_id == terminal_id {
            state.restore(&mut self.kboard);
        } else if let Some(keyboard) = self.parked_kboards.get_mut(&terminal_id) {
            state.restore(keyboard);
        }
    }

    pub fn mouse_pixel_position(&self) -> Option<MousePixelPositionState> {
        self.kboard.mouse_pixel_position()
    }

    pub fn set_mouse_pixel_position(&mut self, frame_id: Option<FrameId>, x: i64, y: i64) {
        self.kboard.set_mouse_pixel_position(frame_id, x, y);
    }

    /// GNU `keys_local_start`: where the active board's command keys stand
    /// before one key of a key sequence is read (src/keyboard.c:11139).
    pub(crate) fn command_key_mark(&self) -> CommandKeyMark {
        CommandKeyMark {
            terminal_id: self.active_terminal_id,
            count: self.kboard.command_keys.all().len(),
        }
    }

    /// GNU `replay_key`'s `this_command_key_count = keys_local_start`
    /// (src/keyboard.c:11185): drop the command keys published since MARK on
    /// the board MARK was taken from, even if a nested read selected another
    /// terminal meanwhile.  A board whose terminal was deleted is gone.
    pub(crate) fn rewind_command_keys(&mut self, mark: CommandKeyMark) {
        let board = if self.active_terminal_id == mark.terminal_id {
            Some(&mut self.kboard)
        } else {
            self.parked_kboards.get_mut(&mark.terminal_id)
        };
        if let Some(board) = board {
            board.command_keys.truncate(mark.count);
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn select_terminal(&mut self, terminal_id: u64) {
        if self.active_terminal_id == terminal_id {
            return;
        }
        let current_id = self.active_terminal_id;
        let current = std::mem::take(&mut self.kboard);
        self.parked_kboards.insert(current_id, current);
        self.kboard = self.parked_kboards.remove(&terminal_id).unwrap_or_default();
        self.active_terminal_id = terminal_id;
    }

    /// Claim one-shot `system-key-alist` initialization for `terminal_id`.
    ///
    /// Returns `true` on the first call for this keyboard lifetime and `false`
    /// thereafter, so reopening an already-open X11 display preserves user
    /// overrides in `system-key-alist` (`src/xterm.c:30882-30907`).
    pub(crate) fn claim_system_key_alist_init(&mut self, terminal_id: u64) -> bool {
        let kboard = if self.active_terminal_id == terminal_id {
            &mut self.kboard
        } else {
            self.parked_kboards.entry(terminal_id).or_default()
        };
        match kboard.system_key_alist_init {
            SystemKeyAlistInit::Uninitialized => {
                kboard.system_key_alist_init = SystemKeyAlistInit::Initialized;
                true
            }
            SystemKeyAlistInit::Initialized => false,
        }
    }

    /// GNU `delete_kboard` (`src/keyboard.c:13164-13190`): the terminal's
    /// board ends with it.  When it was the current board, `successor`'s
    /// board becomes current (GNU: the selected frame's), so no board of a
    /// deleted terminal is ever parked.  A successor equal to `terminal_id`
    /// starts that terminal over with a fresh board.
    ///
    /// Deleting the current board also leaves the single-kboard state
    /// (`src/keyboard.c:13180`), and a scope that remembered the board
    /// finds it gone when it ends (`pop_kboard`, `src/keyboard.c:897-902`).
    pub fn delete_terminal_kboard(&mut self, terminal_id: u64, successor: u64) {
        self.parked_kboards.remove(&terminal_id);
        for entry in &mut self.kboard_stack {
            if *entry == StackedKboard::Live(terminal_id) {
                *entry = StackedKboard::Deleted;
            }
        }
        if self.active_terminal_id == terminal_id {
            self.kboard = self.parked_kboards.remove(&successor).unwrap_or_default();
            self.active_terminal_id = successor;
            self.input_lock = KboardInputLock::AnyKboard;
        }
    }

    #[doc(hidden)]
    pub fn parked_terminal_ids(&self) -> Vec<u64> {
        let mut ids =
            crate::emacs_core::eval::lifecycle::live_terminal_ids_in_keyboard_poll_order()
                .into_iter()
                .filter(|terminal_id| self.parked_kboards.contains_key(terminal_id))
                .collect::<Vec<_>>();
        let mut unknown_ids = self
            .parked_kboards
            .keys()
            .copied()
            .filter(|terminal_id| !ids.contains(terminal_id))
            .collect::<Vec<_>>();
        unknown_ids.sort_unstable();
        ids.extend(unknown_ids);
        ids
    }

    #[doc(hidden)]
    pub fn poll_parked_kboard<R>(
        &mut self,
        mut f: impl FnMut(&mut KBoard) -> Option<R>,
    ) -> Option<R> {
        for terminal_id in self.parked_terminal_ids() {
            let Some(kboard) = self.parked_kboards.get_mut(&terminal_id) else {
                continue;
            };
            let Some(result) = f(kboard) else {
                continue;
            };
            self.select_terminal(terminal_id);
            return Some(result);
        }
        None
    }

    pub(crate) fn take_unread_selection_event(&mut self) -> Option<Value> {
        self.kboard
            .unread_selection_event
            .take()
            .or_else(|| self.poll_parked_kboard(|kboard| kboard.unread_selection_event.take()))
    }

    #[doc(hidden)]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_unread_selection_event(&mut self, event: Value) {
        self.kboard.set_unread_selection_event(event);
    }

    #[doc(hidden)]
    pub fn has_unread_selection_event(&self) -> bool {
        self.kboard.unread_selection_event.is_some()
    }

    pub(crate) fn unread_events_len(&self) -> usize {
        self.readable_kboards()
            .map(|kboard| kboard.unread_events.len())
            .sum()
    }

    pub(crate) fn peek_next_unread_event(&self) -> Option<Value> {
        self.kboard
            .unread_events
            .front()
            .copied()
            .or_else(|| match self.input_lock {
                KboardInputLock::AnyKboard => {
                    self.parked_terminal_ids()
                        .into_iter()
                        .find_map(|terminal_id| {
                            self.parked_kboards
                                .get(&terminal_id)?
                                .unread_events
                                .front()
                                .copied()
                        })
                }
                KboardInputLock::SingleKboard => None,
            })
    }

    pub(crate) fn pop_unread_event(&mut self) -> Option<Value> {
        self.kboard
            .unread_events
            .pop_front()
            .or_else(|| match self.input_lock {
                KboardInputLock::AnyKboard => {
                    self.poll_parked_kboard(|kboard| kboard.unread_events.pop_front())
                }
                KboardInputLock::SingleKboard => None,
            })
    }

    pub(crate) fn next_executing_kbd_macro_event(&mut self) -> Option<Value> {
        if let Some(ref macro_events) = self.kboard.executing_kbd_macro
            && self.kboard.kbd_macro_index < macro_events.len()
        {
            let event = macro_events[self.kboard.kbd_macro_index];
            self.kboard.kbd_macro_index += 1;
            return Some(event);
        }
        self.poll_parked_kboard(|kboard| {
            let macro_events = kboard.executing_kbd_macro.as_ref()?;
            if kboard.kbd_macro_index >= macro_events.len() {
                return None;
            }
            let event = macro_events[kboard.kbd_macro_index];
            kboard.kbd_macro_index += 1;
            Some(event)
        })
    }

    /// Return whether any kboard has queued low-level unread events (GNU
    /// `kboard->kbd_queue_has_data`, `src/keyboard.c:3701-3712`),
    /// excluding deferred `unread_switch_frame` (`unread_selection_event`) and
    /// Lisp `unread-command-events`.
    ///
    /// GNU narrows this scan to `current_kboard` when `single_kboard` is set,
    /// and so does [`Self::readable_kboards`].
    pub(crate) fn has_pending_kboard_unread_events(&self) -> bool {
        self.readable_kboards()
            .any(|kboard| !kboard.unread_events.is_empty() || !kboard.locked_out_input.is_empty())
    }

    /// Return whether a keyboard read can consume a queued low-level or
    /// deferred-selection event before consulting the frontend transport.
    /// The filtered `input-pending-p` predicate is intentionally separate.
    pub(crate) fn has_pending_low_level_input(&self) -> bool {
        self.kboards()
            .any(|kboard| kboard.unread_selection_event.is_some())
            || self.has_pending_kboard_unread_events()
    }

    /// Whether GNU's filtered `input-pending-p` query sees a low-level event.
    ///
    /// `unread_selection_event` mirrors GNU's `unread_switch_frame`, which is
    /// intentionally absent from both `requeued_events_pending_p` and the
    /// terminal ring inspected by `readable_events`.  It remains readable but
    /// must not preempt idle work.  Events in `unread_events` mirror that
    /// terminal ring and therefore use GNU's configured event-kind filter.
    /// Input a released lock lets through is typed key and button input,
    /// which no filter ignores.
    #[doc(hidden)]
    pub fn has_pending_low_level_input_for_query(
        &self,
        filter: InputPendingFilter,
        ignored_while_no_input: impl Fn(&str) -> bool,
        mode: SymbolMode,
    ) -> bool {
        self.readable_kboards().any(|kboard| {
            !kboard.locked_out_input.is_empty()
                || kboard.unread_events.iter().copied().any(|event| {
                    Self::low_level_event_counts_as_pending(
                        event,
                        filter,
                        &ignored_while_no_input,
                        mode,
                    )
                })
        })
    }

    /// Apply one GNU-compatible command-input policy to every queue owned by
    /// the keyboard runtime. Deferred selection events remain readable but do
    /// not count as pending, matching GNU's separate `unread_switch_frame`.
    #[doc(hidden)]
    pub fn has_pending_command_input_for_query(
        &self,
        filter: InputPendingFilter,
        track_mouse: bool,
        ignored_while_no_input: impl Fn(&str) -> bool,
        mode: SymbolMode,
    ) -> bool {
        self.has_pending_low_level_input_for_query(filter, &ignored_while_no_input, mode)
            || self.pending_input_events.has_input(
                crate::emacs_core::eval::frontend_events::FrontendInputQuery::Pending(filter),
                track_mouse,
                &ignored_while_no_input,
            )
    }

    /// Return whether the next keyboard read can complete without waiting.
    /// Unlike `input-pending-p`, a keyboard read can consume the remaining
    /// events of an executing keyboard macro.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn has_pending_kboard_input(&self) -> bool {
        self.has_pending_low_level_input()
            || self.kboards().any(|kboard| {
                kboard
                    .executing_kbd_macro
                    .as_ref()
                    .is_some_and(|events| kboard.kbd_macro_index < events.len())
            })
    }

    pub(crate) fn set_terminal_translation_maps(
        &mut self,
        input_decode_map: Value,
        local_function_key_map: Value,
    ) {
        self.kboard
            .set_terminal_translation_maps(input_decode_map, local_function_key_map);
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_input_decode_map(&mut self, map: Value) {
        self.kboard.set_input_decode_map(map);
    }

    pub(crate) fn set_terminal_input_decode_map(&mut self, terminal_id: u64, map: Value) {
        if self.active_terminal_id == terminal_id {
            self.kboard.set_input_decode_map(map);
        } else if let Some(kboard) = self.parked_kboards.get_mut(&terminal_id) {
            kboard.set_input_decode_map(map);
        }
    }

    pub fn input_decode_map(&self) -> Value {
        self.kboard.input_decode_map()
    }

    pub(crate) fn set_local_function_key_map(&mut self, map: Value) {
        self.kboard.set_local_function_key_map(map);
    }

    pub(crate) fn set_terminal_local_function_key_map(&mut self, terminal_id: u64, map: Value) {
        if self.active_terminal_id == terminal_id {
            self.kboard.set_local_function_key_map(map);
        } else if let Some(kboard) = self.parked_kboards.get_mut(&terminal_id) {
            kboard.set_local_function_key_map(map);
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn local_function_key_map(&self) -> Value {
        self.kboard.local_function_key_map()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn enqueue_event(&mut self, event: InputEvent) {
        self.event_queue.push_back(event);
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn unread_event(&mut self, event: Value) {
        self.kboard.unread_events.push_back(event);
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn unread_key(&mut self, event: KeyEvent) {
        self.unread_event(event.to_emacs_event_value());
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn read_key_event(&mut self) -> Option<Value> {
        if let Some(event) = self.pop_unread_event() {
            return Some(event);
        }

        if let Some(event) = self.next_executing_kbd_macro_event() {
            return Some(event);
        }

        while let Some(event) = self.event_queue.pop_front() {
            let emacs_event = match event {
                InputEvent::KeyPress { key, .. } => key.to_emacs_event_value(),
                InputEvent::NativeNonKey { kind, .. } => kind.to_emacs_event_value(),
                _ => continue,
            };
            return Some(emacs_event);
        }

        None
    }

    pub(crate) fn reset_key_sequence(&mut self) {
        self.kboard.current_key_sequence.reset();
    }

    /// Replace only `keybuf` (`translated_events`) after mouse modifier
    /// reduction (`double`/`triple`/`drag` -> simpler click), keeping
    /// `command_keys` (`this-command-keys-vector` / `(interactive "e")`)
    /// unstripped as in GNU `read_key_sequence` (`src/keyboard.c:11654-11673`).
    pub(crate) fn rewrite_key_sequence_mouse_fallback(&mut self, keys: Vec<ProvenancedKey>) {
        self.kboard
            .current_key_sequence
            .replace_translated_keys(keys);
    }

    pub(crate) fn key_sequence_snapshot(&self) -> (Vec<Value>, Vec<Value>) {
        self.kboard.current_key_sequence.snapshot()
    }

    /// Whether some key was recorded since MARK was taken.
    pub(crate) fn recorded_command_keys_since(&self, mark: CommandKeyMark) -> bool {
        self.active_terminal_id == mark.terminal_id
            && self.kboard.command_keys.all().len() > mark.count
    }

    pub fn raw_keys(&self) -> &RawKeyBuffer {
        &self.raw_keys
    }

    pub(crate) fn raw_keys_mut(&mut self) -> &mut RawKeyBuffer {
        &mut self.raw_keys
    }

    pub fn record_input_event(&mut self, event: Value) {
        self.kboard.recent_input_events.push(event);
        if self.kboard.recent_input_events.len() > crate::emacs_core::eval::RECENT_INPUT_EVENT_LIMIT
        {
            self.kboard.recent_input_events.remove(0);
        }
    }

    pub fn record_recent_command(&mut self, command: Value) {
        self.kboard.record_recent_command(command);
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn recent_input_events(&self) -> &[Value] {
        &self.kboard.recent_input_events
    }

    pub(crate) fn clear_recent_input_events(&mut self) {
        self.kboard.recent_input_events.clear();
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn finalize_kbd_macro_chars(&mut self) {
        self.kboard.finalize_kbd_macro_chars();
    }

    pub(crate) fn cancel_kbd_macro_events(&mut self) {
        self.kboard.cancel_kbd_macro_events();
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn begin_executing_kbd_macro(&mut self, events: Vec<Value>) {
        self.kboard.begin_executing_kbd_macro(events);
    }

    pub(crate) fn finish_executing_kbd_macro(&mut self) {
        self.kboard.finish_executing_kbd_macro();
    }
}

impl Default for KeyboardRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl neovm_value::gc_trace::GcTrace for KeyboardRuntime {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        self.kboard.trace_roots(roots);
        for kboard in self.parked_kboards.values() {
            kboard.trace_roots(roots);
        }
        self.raw_keys.trace_roots(roots);
    }
}

/// GNU `input_was_pending` (`src/keyboard.c:280-310`, `:2705-2707`, `:3424`,
/// `src/xdisp.c:4682`): records whether readable input was still pending when
/// the previous `read_char` returned or entered preliminary redisplay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReadCharInputPendingLatch {
    #[default]
    Clear,
    Pending,
}

impl ReadCharInputPendingLatch {
    #[inline]
    pub const fn is_pending(self) -> bool {
        matches!(self, Self::Pending)
    }

    #[inline]
    pub const fn from_pending(pending: bool) -> Self {
        if pending { Self::Pending } else { Self::Clear }
    }
}

/// GNU-style idle timer epoch state machine.
///
/// Unifies the former `(idle_start_time, last_idle_start_time)` pair so
/// impossible states (active idle without a recorded epoch, or diverging
/// current and last epochs) are unrepresentable at compile time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum IdleClock {
    /// Never entered an idle period yet.
    #[default]
    NeverIdle,
    /// Currently idle since this instant (which is also the last idle epoch).
    Active(Instant),
    /// Previously idle; paused across non-user/internal activity and resumable.
    Suspended(Instant),
}

impl IdleClock {
    pub(crate) const fn is_active(self) -> bool {
        matches!(self, Self::Active(_))
    }

    pub(crate) const fn active_start(self) -> Option<Instant> {
        match self {
            Self::Active(start) => Some(start),
            Self::NeverIdle | Self::Suspended(_) => None,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) const fn last_start(self) -> Option<Instant> {
        match self {
            Self::Active(start) | Self::Suspended(start) => Some(start),
            Self::NeverIdle => None,
        }
    }

    pub(crate) fn start(&mut self, now: Instant) {
        *self = Self::Active(now);
    }

    pub(crate) fn stop(&mut self) {
        if let Self::Active(start) = *self {
            *self = Self::Suspended(start);
        }
    }

    pub(crate) fn resume(&mut self) {
        if let Self::Suspended(start) = *self {
            *self = Self::Active(start);
        }
    }
}

/// State of the command loop.
pub struct CommandLoop {
    /// Keyboard-local runtime state.
    pub keyboard: KeyboardRuntime,
    /// Lisp meanings paired with immutable displayed frame presentations.
    pub(crate) presented_interactions: PresentedInteractions,
    /// Next bounded native GUI maintenance opportunity while input is queued.
    pub(crate) gui_display_deadline: Option<Instant>,
    /// GNU `input_was_pending` latch governing preliminary redisplay skipping
    /// and `redisplay-skip-fontification-on-input`.
    pub(crate) input_was_pending: ReadCharInputPendingLatch,
    /// Whether we are in a recursive edit.
    pub recursive_depth: usize,
    /// Whether the command loop is running.
    pub running: bool,
    /// Whether C-g was pressed (quit flag).
    pub quit_flag: bool,
    /// Inhibit quit (during critical sections).
    pub inhibit_quit: bool,
    /// GNU-style idle timer epoch and resumable last-idle state.
    pub(crate) idle_clock: IdleClock,
    /// Value of `num_nonmacro_input_events` the last time an
    /// auto-save fired from the command loop. GNU tracks this in
    /// `static intmax_t last_auto_save` (`src/keyboard.c:237`) -- a plain C
    /// static with no `DEFVAR`, so unlike the counter it compares against it
    /// is right for it to live here.
    pub last_auto_save_input_events: i64,
    /// GNU `unsigned timers_run` (`src/keyboard.c:340`, `:4876`): incremented
    /// whenever `timer_check_2` finishes invoking `timer-event-handler` for a
    /// ripe timer. Stored as `u32` (GNU's C `unsigned`) so it packs into the
    /// existing 4-byte padding alongside the bool/enum flags without growing
    /// `CommandLoop` or shifting `Context` field offsets.
    pub(crate) timers_run: u32,
    /// Size of the most recently selected non-minibuffer buffer, in
    /// characters. GNU keeps this separately because a minibuffer input wait
    /// should scale idle auto-save latency from the edited buffer, not from
    /// the tiny minibuffer (`src/keyboard.c:229,2939-2941`).
    pub(crate) last_non_minibuffer_size: usize,
}

impl CommandLoop {
    /// Copied idle epoch observers for the re-homed keyboard oracle; the
    /// fields stay private (N1).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn idle_start_time_for_test(&self) -> Option<std::time::Instant> {
        self.idle_clock.active_start()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn last_idle_start_time_for_test(&self) -> Option<std::time::Instant> {
        self.idle_clock.last_start()
    }

    pub fn new() -> Self {
        Self {
            keyboard: KeyboardRuntime::new(),
            presented_interactions: PresentedInteractions::default(),
            gui_display_deadline: None,
            input_was_pending: ReadCharInputPendingLatch::Clear,
            recursive_depth: 0,
            running: false,
            quit_flag: false,
            inhibit_quit: false,
            idle_clock: IdleClock::NeverIdle,
            last_auto_save_input_events: 0,
            timers_run: 0,
            last_non_minibuffer_size: 0,
        }
    }

    /// Push an input event.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn enqueue_event(&mut self, event: InputEvent) {
        self.keyboard.enqueue_event(event);
    }

    /// Push an unread command event (to be processed before the queue).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn unread_event(&mut self, event: Value) {
        self.keyboard.unread_event(event);
    }

    /// Push an unread key event (to be processed before the queue).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn unread_key(&mut self, event: KeyEvent) {
        self.keyboard.unread_key(event);
    }

    /// Read the next key event as a Lisp-visible Emacs event.
    /// Returns from unread events first, then the event queue.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn read_key_event(&mut self) -> Option<Value> {
        self.keyboard.read_key_event()
    }

    /// Reset the key sequence accumulator.
    pub(crate) fn reset_key_sequence(&mut self) {
        self.keyboard.reset_key_sequence();
    }

    pub fn command_keys(&self) -> &CommandKeys {
        &self.keyboard.kboard.command_keys
    }

    pub(crate) fn command_keys_mut(&mut self) -> &mut CommandKeys {
        &mut self.keyboard.kboard.command_keys
    }

    pub fn record_input_event(&mut self, event: Value) -> NonmacroInputEvent {
        // GNU `read_char` publishes every accepted event through
        // `last-input-event`, but `record_char` excludes keyboard-macro
        // playback from recent-keys, the dribble file, and
        // `num_nonmacro_input_events` (keyboard.c:3385,3469-3590). Keep that
        // history policy here rather than making callers skip the whole
        // publication operation.
        //
        // The counter itself is NOT bumped here: it is the `DEFVAR_INT`
        // `num-nonmacro-input-events` (`src/keyboard.c:13903`), which lives in
        // the obarray this type cannot see.  Returning the decision instead of
        // duplicating the counter is what keeps GNU's one slot one slot; see
        // [`NonmacroInputEvent`].
        match self.keyboard.input_event_history_disposition() {
            InputEventHistoryDisposition::Record => {
                self.keyboard.record_input_event(event);
                NonmacroInputEvent::Counted
            }
            InputEventHistoryDisposition::SuppressDuringMacroPlayback => {
                NonmacroInputEvent::SuppressedByMacroPlayback
            }
        }
    }

    pub fn record_recent_command(&mut self, command: Value) {
        self.keyboard.record_recent_command(command);
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn recent_input_events(&self) -> &[Value] {
        self.keyboard.recent_input_events()
    }

    pub(crate) fn clear_recent_input_events(&mut self) {
        self.keyboard.clear_recent_input_events();
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn finalize_kbd_macro_chars(&mut self) {
        self.keyboard.finalize_kbd_macro_chars();
    }

    pub(crate) fn cancel_kbd_macro_events(&mut self) {
        self.keyboard.cancel_kbd_macro_events();
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn begin_executing_kbd_macro(&mut self, events: Vec<Value>) {
        self.keyboard.begin_executing_kbd_macro(events);
    }

    pub(crate) fn finish_executing_kbd_macro(&mut self) {
        self.keyboard.finish_executing_kbd_macro();
    }

    /// Signal a quit (C-g).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn signal_quit(&mut self) {
        if !self.inhibit_quit {
            self.quit_flag = true;
        }
    }

    /// Clear the quit flag and return whether it was set.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn check_quit(&mut self) -> bool {
        let was_set = self.quit_flag;
        self.quit_flag = false;
        was_set
    }
}

impl Default for CommandLoop {
    fn default() -> Self {
        Self::new()
    }
}

impl neovm_value::gc_trace::GcTrace for CommandLoop {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        self.keyboard.trace_roots(roots);
        self.presented_interactions.trace_roots(roots);
    }
}

#[cfg(test)]
mod key_reader_scope_tests {
    use super::*;

    #[test]
    fn nested_scope_isolates_accumulator_but_not_published_keyboard_state() {
        let mut keyboard = KBoard::new();
        keyboard
            .current_key_sequence
            .push_input_event(Value::fixnum(1));
        keyboard.command_keys.push(Value::fixnum(1));
        keyboard.key_echo_state = KeyEchoState::immediate(
            Some(LispString::from_utf8("outer: ")),
            LispString::from_utf8("outer: "),
        );

        let mut scopes = KeyReaderScopeStack::default();
        let outer = scopes.enter(7, &mut keyboard);
        let nested = scopes.enter(7, &mut keyboard);
        assert!(keyboard.current_key_sequence.raw_events().is_empty());
        // Published command keys and echo ownership are keyboard-wide GNU
        // state, not part of the suspended reader invocation.
        assert_eq!(keyboard.command_keys.all(), &[Value::fixnum(1)]);
        assert!(matches!(
            keyboard.key_echo_state,
            KeyEchoState::Immediate(_)
        ));

        keyboard
            .current_key_sequence
            .push_input_event(Value::fixnum(2));
        keyboard.command_keys.replace(vec![Value::fixnum(2)]);
        keyboard.key_echo_state = KeyEchoState::Inactive;

        let suspended = scopes
            .leave(nested)
            .expect("nested scope should return its suspended reader");
        suspended.state.restore(&mut keyboard);
        assert_eq!(
            keyboard.current_key_sequence.raw_events(),
            &[Value::fixnum(1)]
        );
        // The nested read's publication and echo cancellation persist.
        assert_eq!(keyboard.command_keys.all(), &[Value::fixnum(2)]);
        assert_eq!(keyboard.key_echo_state, KeyEchoState::Inactive);
        assert!(scopes.leave(outer).is_none());
    }

    #[test]
    fn suspended_reader_restores_to_originating_terminal_without_switching() {
        let mut runtime = KeyboardRuntime::new();
        runtime.active_terminal_id = 1;
        runtime
            .kboard
            .current_key_sequence
            .push_input_event(Value::fixnum(1));
        runtime.kboard.command_keys.push(Value::fixnum(1));

        let mut scopes = KeyReaderScopeStack::default();
        let outer = scopes.enter(runtime.active_terminal_id(), &mut runtime.kboard);
        let nested = scopes.enter(runtime.active_terminal_id(), &mut runtime.kboard);
        assert!(runtime.kboard.current_key_sequence.raw_events().is_empty());

        // A nested read switches to terminal B and records B's own sequence.
        runtime.select_terminal(2);
        runtime
            .kboard
            .current_key_sequence
            .push_input_event(Value::fixnum(2));
        runtime.kboard.command_keys.push(Value::fixnum(2));

        let suspended = scopes
            .leave(nested)
            .expect("nested scope should return its suspended reader");
        runtime.restore_suspended_key_reader(suspended);

        // Selected terminal stays B and B's board is untouched.
        assert_eq!(runtime.active_terminal_id(), 2);
        assert_eq!(
            runtime.kboard.current_key_sequence.raw_events(),
            &[Value::fixnum(2)]
        );
        assert_eq!(runtime.kboard.command_keys.all(), &[Value::fixnum(2)]);

        // Terminal A's parked board receives A's suspended reader state, while
        // its published command keys remain keyboard-wide.
        let a_board = runtime
            .parked_kboards
            .get(&1)
            .expect("terminal A board should remain parked");
        assert_eq!(
            a_board.current_key_sequence.raw_events(),
            &[Value::fixnum(1)]
        );
        assert_eq!(a_board.command_keys.all(), &[Value::fixnum(1)]);
        assert!(scopes.leave(outer).is_none());
    }
}
