//! Context — special forms, function application, and dispatch.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::collections::HashSet;
use std::hash::Hash;
use std::path::Path;
use std::sync::OnceLock;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use strum::{EnumString, IntoStaticStr};

use self::data::abbrev::AbbrevManager;
use self::data::minibuffer::MinibufferManager;
use self::data::register::RegisterManager;
use self::data::xwidget;
use self::interactive_registry::InteractiveRegistry;
use self::keymap_lookup::{list_keymap_define, list_keymap_set_parent, make_sparse_list_keymap};
use self::protocol::tty_host::TtyFrameHostFactory;
pub use self::protocol::{
    CharFontQuery, DisplayHost, FrameFontQuery, FrameFontRequest, FrameFontSelection,
    GraphicalConnectionEstablisher, GraphicalConnectionEstablisherSlot, GuiFrameFocusActivation,
    GuiFrameFocusTarget, OpenedGraphicalConnection, OpeningGuiFrameClaim, OpeningGuiFrameToken,
    SymbolFontPolicyInputs, TitleBarFile,
};
pub use self::protocol::{
    DriverPixelSize, FontOpeningSize, FrameFontSize, NonPositivePixelSize, TerminalCreateRequest,
    TerminalDisplayTarget, TerminalFloatPlacement, TerminalGridSize, TerminalId,
};
use super::advice::VariableWatcherList;
use super::autoload::AutoloadManager;
use super::builtins;
use super::builtins::from_value::FromValue;
use super::custom::CustomManager;
use super::debug_on_call::DebugOnCallCode;
use super::print::map_flow;
use super::threads::ThreadManager;
use crate::emacs_core::eval::data::face::FaceTable;
use crate::emacs_core::eval::data::process_state::ProcessManager;
use crate::emacs_core::eval::data::window_layout_query::{
    LayoutQueryEntry, LayoutQueryExit, LayoutQueryInstallError, LayoutQueryTake,
    WindowLayoutQueryAdapter, WindowLayoutQueryOutcome, WindowLayoutQueryScope,
    enter_layout_query_adapter, finish_layout_query_adapter, install_layout_query_adapter,
    restore_layout_query_adapter, take_layout_query_adapter,
};
use crate::emacs_core::eval::data::window_state::{
    BodyRedisplayRevision, BufferRedisplayRevisions, ForcedBodyRedisplay, FrameManager,
    RedisplayOptimizationsRevision,
};
pub use crate::host_effect::contracts::InitialWindowReadyOutcome;
pub use neomacs_display_protocol::GraphicalFaceAttribute;
use neovm_edit::buffer::{BufferId, BufferManager, CharPos0, EmacsBytePos, LispCharPos1};
use neovm_edit::emacs_core::bookmark::BookmarkManager;
use neovm_edit::emacs_core::display_metrics::WindowId;
use neovm_edit::emacs_core::mode::ModeRegistry;
use neovm_edit::emacs_core::rect::RectangleState;
use neovm_text::emacs_core::coding::CodingSystemManager;
use neovm_text::emacs_core::regex::MatchData;
pub use neovm_value::display_vocab::XwidgetScriptRequestId;
use neovm_value::display_vocab::{FontSlant, FontWeight, FontWidth, FrameFullscreen, FrameId};
use neovm_value::error::*;
use neovm_value::gc_trace::GcTrace;
use neovm_value::intern::{
    SymId, WellKnown, format_symbol_name_for_diagnostic, intern, is_canonical_id, is_keyword_id,
    make_uninterned_symbol, resolve_sym, symbol_name_id,
};
use neovm_value::kmacro::KmacroManager;
use neovm_value::symbol::{CanonicalAccess, ConstantWrite, Obarray};
pub(crate) use neovm_value::tagged::gc::condition_snapshots::ConditionSnapshotAdmission;
#[cfg(test)]
pub(crate) use neovm_value::tagged::gc::condition_snapshots::ConditionSnapshotAdmitError;
use neovm_value::tagged::header::{CLOSURE_ARGLIST, SubrDispatchKind, SubrInteractivity};
use neovm_value::value::*;

pub mod data;
pub mod protocol;
// Frontend input protocol and state re-homed under the eval manifest
// (stage-4 W2/E6b). Keyboard behaviour is split out over W4/E10/E13.
#[doc(hidden)]
pub mod frontend_events;
pub mod host_input;
pub mod keyboard;
#[doc(hidden)]
pub mod keyboard_input;
mod live_tail;
pub use self::live_tail::LiveTail;
pub(crate) mod print_buffer;
pub(crate) mod world;

/// Fail-closed RAII guard that aborts the process if dropped while still armed.
///
/// Protects non-recoverable carrier-TLS, stow/unstow, era-open, carrier-turn,
/// and `extern "C"` trampoline windows where unwinding would leave the runtime
/// half-detached or lose the exclusive `Baton`.
///
/// Uses an explicit `armed` flag rather than `std::thread::panicking()` so
/// clean transitions executed during an outer unwind (such as `Context::drop`
/// -> `green_teardown()` or `LiveEraOpenGuard::drop`) disarm cleanly instead
/// of falsely aborting the process.
///
/// Every normal exit must call [`Self::disarm`]; an early `?` or `return`
/// inside the guarded window drops the armed guard and aborts fail-closed.
#[must_use = "AbortOnUnwind aborts the process if dropped without calling disarm()"]
pub(crate) struct AbortOnUnwind {
    step: &'static str,
    reason: &'static str,
    armed: bool,
}

impl AbortOnUnwind {
    #[inline]
    pub(crate) fn arm(step: &'static str, reason: &'static str) -> Self {
        Self {
            step,
            reason,
            armed: true,
        }
    }

    #[inline]
    pub(crate) fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for AbortOnUnwind {
    fn drop(&mut self) {
        if self.armed {
            let thread = std::thread::current();
            tracing::error!(
                step = self.step,
                thread = thread.name().unwrap_or("?"),
                "{}",
                self.reason
            );
            std::process::abort();
        }
    }
}
#[doc(hidden)]
pub use world::ObarrayView;
#[doc(hidden)]
pub use world::ObarrayViewMut;
// TEST-SUPPORT-VIS row: re-homed tests above eval name the era keeper; the
// proof era itself follows value's provider batch.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub use world::Baton;
// TEST-SUPPORT-VIS row: the sole-owner compile contract names the driver from
// the real crate so that its crate-private constructor, not a fixture-local
// copy of the source, is the rejected item.
pub(crate) use world::WorldSlot;
pub(crate) use world::load_turn::LoadTurn;
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub use world::sole_owner::SoleOwnerDriver;
pub use world::{
    ContextShutdownError, DisplayAuthority, DisplayAuthorityCertificateReleaseError,
    DisplayAuthorityError, ObarrayWriteAccess, WorldEra,
};
pub(crate) use world::{OwnedRootRegistryView, WorldView};

pub(crate) mod subr_abi;
// TEST-SUPPORT-VIS row: re-homed doc tests call TaggedValue::subr through the
// eval-local canonical factory; the product build keeps the crate-private
// spelling.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) use subr_abi::SubrValueExt;
#[cfg(not(any(test, feature = "test-support")))]
use subr_abi::SubrValueExt;
use subr_abi::{SubrFn, SubrObj};

mod callback;
mod command_error;
#[doc(hidden)]
pub use command_error::{CommandErrorQuitPolicy, InhibitQuitBoundToken};
mod context_api;
pub(crate) mod derived_counters;
mod edit_host;
mod lexenv_cache;
mod lexical_symbols;
pub mod long_line;
mod text_host;
pub(crate) use self::lexenv_cache::LexenvAssqCache;
pub(crate) use callback::{CheckedNativeCallback, native_callback_cache_enabled};
pub(crate) mod parallel_entry;
#[doc(hidden)]
pub use frame_host::{HostFrameError, HostRouteTier};
#[doc(hidden)]
pub use green::{ParallelTarget, SerialTurnId, ThreadKey};
#[doc(hidden)]
pub use parallel_entry::source_entry::{
    SourceModuleObservation, install_source_module_scope_probe, source_module_observation,
};
#[allow(dead_code)] // Dormant E4-S0 executor substrate; E4 stage 1 consumes it.
#[doc(hidden)]
pub mod parallel_exec;
mod subr_layout;
mod subrs;
#[cfg(feature = "test-support")]
pub use subrs::SUBRS;
use subrs::{CallableHandler, EvaluatorHandler, SpecialFormHandler, evaluator_handler};
#[doc(hidden)]
pub use subrs::{FBOUNDP_SUBR, evaluator_dispatch_kind, register_public_subrs, register_subrs};

/// A host-side copy a Context keeps of one variable's visible value: a field
/// or World cell that code reads instead of looking the variable up. THE one
/// table of them: [`Context::sync_cached_runtime_binding_by_id`] and
/// [`Context::sync_keyboard_runtime_binding_by_id`] dispatch from it, and a
/// Green resume republishes exactly these ([`Context::refresh_owner_mirrors`]).
/// The rest of the runtime projection mask (display-invalidating variables,
/// GC settings) has no mirror here: redisplay and GC pacing read those
/// variables themselves.
/// Generates [`HostMirror`] and its table from one list of variants and
/// variable names, so a mirror cannot be added to the enum without joining
/// `ALL`, and the names are checked against the obarray's list at compile
/// time.
macro_rules! host_mirrors {
    ($($variant:ident => $name:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(u8)]
        pub(crate) enum HostMirror {
            $($variant),+
        }

        impl HostMirror {
            const NAMES: [&'static str; [$($name),+].len()] = [$($name),+];
            pub(crate) const ALL: [Self; Self::NAMES.len()] = [$(Self::$variant),+];
        }
    };
}

host_mirrors! {
    QuitFlag => "quit-flag",
    InhibitQuit => "inhibit-quit",
    ThrowOnInput => "throw-on-input",
    CompilerFunctionOverrides => "internal--compiler-function-overrides",
    Noninteractive => "noninteractive",
    SymbolsWithPosEnabled => "symbols-with-pos-enabled",
    PrintSymbolsBare => "print-symbols-bare",
    FrameAlphaLowerLimit => "frame-alpha-lower-limit",
    NsConfirmQuit => "ns-confirm-quit",
    MaxLispEvalDepth => "max-lisp-eval-depth",
    InputDecodeMap => "input-decode-map",
    LocalFunctionKeyMap => "local-function-key-map",
}

const _: () = {
    const fn same(a: &str, b: &str) -> bool {
        let (a, b) = (a.as_bytes(), b.as_bytes());
        if a.len() != b.len() {
            return false;
        }
        let mut i = 0;
        while i < a.len() {
            if a[i] != b[i] {
                return false;
            }
            i += 1;
        }
        true
    }
    let obarray_list = neovm_value::symbol::HOST_MIRRORED_VARIABLES;
    assert!(
        HostMirror::NAMES.len() == obarray_list.len(),
        "HostMirror and HOST_MIRRORED_VARIABLES list the same variables"
    );
    let mut index = 0;
    while index < HostMirror::ALL.len() {
        assert!(
            HostMirror::ALL[index] as usize == index,
            "HostMirror::ALL lists each variant at its discriminant"
        );
        assert!(
            same(HostMirror::NAMES[index], obarray_list[index]),
            "HostMirror and HOST_MIRRORED_VARIABLES agree in order"
        );
        index += 1;
    }
};

impl Context {
    /// The variable MIRROR copies.
    #[inline]
    pub(crate) fn host_mirror_symbol(&self, mirror: HostMirror) -> SymId {
        self.obarray.host_mirror_ids().id(mirror as usize)
    }

    /// The mirror of SYM_ID, if this Context keeps one: one AND rejects
    /// every other symbol.
    #[inline]
    pub(crate) fn host_mirror_of(&self, sym_id: SymId) -> Option<HostMirror> {
        self.obarray
            .host_mirror_ids()
            .index_of(sym_id)
            .map(|index| HostMirror::ALL[index])
    }
}

/// Stress-GC at every allocation-bearing safe point when `NEOVM_GC_STRESS=1`.
/// Mirrors the per-evaluator `gc_stress` test flag, exposed as an env hook so a
/// real binary run exercises the incremental/concurrent collectors hard (every
/// safe point collects). Default off — production behavior is unchanged.
fn gc_stress_from_env() -> bool {
    std::env::var("NEOVM_GC_STRESS").as_deref() == Ok("1")
}

/// Optional process-wide cap for controlled GC pacing experiments.
///
/// Lisp's `gc-cons-threshold` remains authoritative in normal runs. Setting
/// this hook lets the profiler measure the memory/time curve of configs that
/// deliberately defer GC (Doom uses `most-positive-fixnum` during startup)
/// without editing the user's configuration.
fn gc_threshold_cap_from_env() -> Option<usize> {
    static CAP: OnceLock<Option<usize>> = OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("NEOVM_GC_THRESHOLD_CAP_BYTES")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|cap| *cap > 0)
    })
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) const EVAL_STACK_RED_ZONE: usize = 128 * 1024;
const EVAL_STACK_SEGMENT: usize = 2 * 1024 * 1024;
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) const STACK_GROWTH_PROBE_START_DEPTH: usize = 16;
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) const STACK_GROWTH_PROBE_INTERVAL: usize = 16;
/// Capacity of the per-Context cache mapping symbol → resolved call
/// target.  The cache is keyed by `function_epoch` and invalidated
/// whenever the obarray's function cells change.  GNU Emacs has no such
/// cache (its dispatcher walks the symbol's function cell directly per
/// call), but in NeoMacs's debug build a fast path that avoids
/// `resolve_sym`/`intern` lock acquisitions per call is a major win
/// for byte-compiler workloads.  4096 entries comfortably covers the
/// distinct functions called during batch-byte-compile so the cache
/// never thrashes once warmed.
const NAMED_CALL_CACHE_CAPACITY: usize = 4096;
const LEXENV_SPECIAL_CACHE_CAPACITY: usize = 16;
const GC_DEFAULT_THRESHOLD_BYTES: usize = 100_000 * std::mem::size_of::<usize>();
const GC_THRESHOLD_FLOOR_BYTES: usize = GC_DEFAULT_THRESHOLD_BYTES / 10;
/// Bound peak arena growth while startup configs deliberately defer Lisp GC.
/// The host releases the ceiling after its bounded startup settling window.
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) const GC_STARTUP_THRESHOLD_CEILING_BYTES: usize = 4 * 1024 * 1024;
const GC_HI_THRESHOLD_BYTES: usize = (i64::MAX as usize) / 2;
pub(crate) const INTERNAL_COMPILER_FUNCTION_OVERRIDES: &str =
    "internal--compiler-function-overrides";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum EchoMessageClearResult {
    ClearEchoArea,
    PreserveEchoArea,
}

/// Definition/provenance records accepted by GNU's `load-history`.
///
/// Keep the Lisp encoding and its duplicate policy behind this enum so
/// definition primitives cannot invent raw cons shapes or accidentally apply
/// `require`'s deduplication rule to ordinary definitions.
#[derive(Clone, Copy, Debug)]
pub(crate) enum LoadHistoryEntry {
    Variable(SymId),
    Function {
        symbol: Value,
        definition_kind: FunctionDefinitionKind,
    },
    ProvidedFeature(Value),
    RequiredFeature(Value),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FunctionDefinitionKind {
    Concrete,
    Autoload,
}

#[derive(Clone, Copy, Debug, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
enum TaggedLoadHistoryKind {
    Defun,
    Provide,
    Require,
}

impl LoadHistoryEntry {
    #[doc(hidden)]
    pub fn function(
        symbol: Value,
        definition: Value,
        symbol_mode: neovm_value::tagged::SymbolMode,
    ) -> Self {
        let definition_kind = if super::autoload::is_autoload_value(&definition, symbol_mode) {
            FunctionDefinitionKind::Autoload
        } else {
            FunctionDefinitionKind::Concrete
        };
        Self::Function {
            symbol,
            definition_kind,
        }
    }

    #[doc(hidden)]
    pub fn into_lisp_value(self) -> Value {
        let (kind, subject) = match self {
            Self::Variable(symbol) => return value_from_symbol_id(symbol),
            Self::Function { symbol, .. } => (TaggedLoadHistoryKind::Defun, symbol),
            Self::ProvidedFeature(feature) => (TaggedLoadHistoryKind::Provide, feature),
            Self::RequiredFeature(feature) => (TaggedLoadHistoryKind::Require, feature),
        };
        let kind_name: &'static str = kind.into();
        Value::cons(Value::symbol(kind_name), subject)
    }

    /// `require` records a feature once, and only while a file is read; every
    /// other definition is always recorded.
    #[doc(hidden)]
    pub fn is_recorded_once_per_file(self) -> bool {
        matches!(self, Self::RequiredFeature(_))
    }

    #[doc(hidden)]
    pub fn is_autoload_definition(self) -> bool {
        matches!(
            self,
            Self::Function {
                definition_kind: FunctionDefinitionKind::Autoload,
                ..
            }
        )
    }
}

fn gnu_system_type() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows-nt"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "linux") {
        "gnu/linux"
    } else if cfg!(target_os = "android") {
        "android"
    } else {
        std::env::consts::OS
    }
}

/// GNU initializes `features' from the C subsystems a build actually linked:
/// one `configure` switch decides both the implementation and the `Fprovide`
/// that advertises it, so GNU cannot advertise what it did not build.  Ledger
/// 192 made that true here too -- the list is derived from
/// [`neovm_value::system_vocab::c_features::gnu_c_features`], a table whose every row names either
/// the implementation behind the feature or the reason there is none.
fn initial_feature_names() -> Vec<&'static str> {
    neovm_value::system_vocab::c_features::initial_feature_names()
}

fn initial_features_value(obarray: &mut Obarray) -> Value {
    Value::list(
        initial_feature_names()
            .into_iter()
            .map(|name| {
                let id = intern(name);
                obarray.ensure_interned_global_id(id);
                Value::from_sym_id(id)
            })
            .collect(),
    )
}

fn initial_feature_ids(obarray: &mut Obarray) -> Vec<SymId> {
    initial_feature_names()
        .into_iter()
        .map(|name| {
            let id = intern(name);
            obarray.ensure_interned_global_id(id);
            id
        })
        .collect()
}

/// GNU's `echo_buffer[2]`: the two buffers the echo area is allowed to display
/// (src/xdisp.c:785).
///
/// GNU holds them as Lisp OBJECTS and `ensure_echo_area_buffers'
/// (src/xdisp.c:12862-12884) replaces one only when it has DIED. Identity is
/// therefore the buffer itself, not its name, and two things follow that a
/// name lookup gets wrong in both directions: renaming an echo buffer must not
/// detach the echo area from it, and a user buffer that afterwards takes the
/// freed name must not become the echo area and be overwritten by the next
/// message. Both are measured against GNU Emacs 31.0.90 in
/// `scripts/l215-echo-area-identity-probe.el'.
///
/// A slot is filled by GNU's own `Fget_buffer_create', so a buffer already
/// standing at the canonical name when a slot needs filling DOES become the
/// echo buffer -- that is GNU's behaviour, and it is also what re-attaches
/// these slots to the buffers restored from a portable dump.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct EchoAreaBuffers {
    slots: [Option<neovm_edit::buffer::BufferId>; 2],
}

impl EchoAreaBuffers {
    #[doc(hidden)]
    pub const NAMES: [&'static str; 2] = [" *Echo Area 0*", " *Echo Area 1*"];

    /// The buffer the inactive echo area is laid out from.
    ///
    /// GNU chooses between the two slots per call through
    /// `with_echo_area_buffer''s WHICH argument; this port displays and mirrors
    /// through slot 0 only, which is recorded as a divergence rather than
    /// hidden here (ledger 215).
    #[doc(hidden)]
    pub const fn display_slot(self) -> Option<neovm_edit::buffer::BufferId> {
        self.slots[0]
    }
}

/// GNU `set_message_1`'s two decisions about the echo-area buffer, taken
/// together (src/xdisp.c:13588-13615).
///
/// First the buffer's representation:
///
/// ```c
///   if (!message_enable_multibyte
///       && unibyte_display_via_language_environment
///       && !NILP (BVAR (current_buffer, enable_multibyte_characters)))
///     Fset_buffer_multibyte (Qnil);
///   else if (NILP (BVAR (current_buffer, enable_multibyte_characters)))
///     Fset_buffer_multibyte (Qt);
/// ```
///
/// `message_enable_multibyte` is `STRING_MULTIBYTE (string)`, set by
/// `set_message` (src/xdisp.c:13568). The rule is asymmetric on purpose, and
/// GNU says why in its own comment: the echo buffer is ALWAYS made multibyte,
/// and only `unibyte-display-via-language-environment` can make it unibyte,
/// "because in that case unibyte characters should not be displayed as octal
/// escapes". Taking the message string's own multibyteness as the buffer's --
/// what this port did -- is a different rule that consults no variable and
/// turns the echo buffer unibyte for every ASCII message, ASCII string
/// literals being unibyte.
///
/// Then the insert: `insert_from_string (string, 0, 0, SCHARS, SBYTES, true)`
/// (src/xdisp.c:13615), which as GNU's comment there says "takes care of
/// single/multibyte conversion". This port's
/// `replace_buffer_contents_lisp_string` requires the string and the buffer to
/// agree already, so the conversion happens here -- and because the flag and
/// the converted text come out of the same constructor, a mismatch between
/// them is not representable.
struct EchoAreaMessageText {
    /// What `enable-multibyte-characters` must be set to before the insert.
    buffer_is_multibyte: bool,
    /// The message text in that representation, text properties carried.
    text: neovm_value::heap_types::LispString,
}

impl EchoAreaMessageText {
    #[doc(hidden)]
    pub fn resolve(
        message: &neovm_value::heap_types::LispString,
        buffer_is_multibyte: bool,
        unibyte_display_via_language_environment: bool,
    ) -> Self {
        let buffer_is_multibyte = if !message.is_multibyte()
            && unibyte_display_via_language_environment
            && buffer_is_multibyte
        {
            false
        } else if !buffer_is_multibyte {
            true
        } else {
            // GNU's `if/else if` has no third arm: the buffer is already
            // multibyte and is left alone.
            buffer_is_multibyte
        };
        Self {
            text: Self::convert(message, buffer_is_multibyte),
            buffer_is_multibyte,
        }
    }

    /// GNU `copy_text` as `insert_from_string` reaches it: a unibyte byte >=
    /// 0x80 becomes the corresponding raw-byte character, so the CHARACTER
    /// count is preserved and the string's char-indexed text properties
    /// transfer unchanged.
    #[doc(hidden)]
    pub fn convert(
        message: &neovm_value::heap_types::LispString,
        buffer_is_multibyte: bool,
    ) -> neovm_value::heap_types::LispString {
        if message.is_multibyte() == buffer_is_multibyte {
            return message.clone();
        }
        let converted = if buffer_is_multibyte {
            neovm_value::heap_types::LispString::from_emacs_bytes(
                neovm_value::emacs_char::str_to_multibyte(message.as_bytes()),
            )
        } else {
            neovm_value::heap_types::LispString::from_unibyte(
                neovm_value::emacs_char::str_to_unibyte(message.as_bytes()),
            )
        };
        if message.has_intervals() {
            converted.with_text_properties(message.intervals().to_owned_table())
        } else {
            converted
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) struct RedisplaySignature {
    fontset_generation: u64,
    compositor_scrolling_enabled: bool,
    compositor_pixel_scroll: bool,
    /// Presence tag for `active_minibuffer_window` (packed into the bool
    /// padding alongside `compositor_pixel_scroll` so `other_visible_frames`
    /// keeps `Option<RedisplaySignature>` at its exact 288-byte footprint and
    /// shifts zero `Context` offsets).
    has_active_minibuffer_window: bool,
    /// Presence tag for `minibuffer_selected_window` (packed alongside the
    /// other bool flags so `scroll_delta_factor_bits: u64` stores all 64
    /// IEEE-754 bits while keeping `Option<RedisplaySignature>` at 288 bytes).
    has_minibuffer_selected_window: bool,
    /// Exact bitpack of `NsSettings` (4 bits) + `ScrollInputPolicy` platform
    /// tag & booleans (4 bits).
    platform_policy_flags: u16,
    /// Selected window's `isearch-mode` key-routing policy for native web views
    /// (packed into the padding between `platform_policy_flags` and
    /// `scroll_delta_factor_bits`, preserving the 288-byte footprint).
    webview_key_policy: neomacs_display_protocol::WebViewKeyPolicy,
    /// Exact IEEE-754 bits of the active backend's scroll delta factor.
    scroll_delta_factor_bits: u64,
    input_checkpoint: Vec<neomacs_display_protocol::input_progress::InputCheckpoint>,
    selected_frame: Option<u64>,
    selected_window: Option<u64>,
    current_buffer: Option<u64>,
    current_message: Option<neovm_value::heap_types::LispString>,
    /// `0` when `has_active_minibuffer_window == false`.
    active_minibuffer_window: u64,
    /// `0` when `has_minibuffer_selected_window == false`.
    minibuffer_selected_window: u64,
    face_change_count: u64,
    redisplay_generation: u64,
    frame: Option<RedisplayFrameSignature>,
    /// All other redisplayable visible frames (`frame_redisplay_p`), in
    /// deterministic `frame_list()` order (`None` without allocation in the
    /// single-frame common case). Ensures non-chrome `let`-bound display-var
    /// changes in a non-selected visible frame's buffer still trigger redisplay.
    other_visible_frames: Option<Box<Vec<RedisplayFrameSignature>>>,
}

#[cfg(target_pointer_width = "64")]
static_assertions::const_assert_eq!(std::mem::size_of::<Option<RedisplaySignature>>(), 288);

/// Revision of GNU's frame menu-bar rebuild boundary.
///
/// This is intentionally distinct from the broader redisplay generation:
/// messages and ordinary buffer display changes can require a new frame
/// without satisfying `update_menu_bar`'s `windows_or_buffers_changed ||
/// update_mode_lines` predicate.  Keeping the revision opaque prevents a
/// menu projection from accidentally regressing to that broader cache key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MenuBarRebuildGeneration(u64);

/// Core events that cross GNU `update_menu_bar`'s rebuild boundary.
///
/// Callers cannot invalidate the menu with an unclassified boolean or a
/// generic redisplay revision: adding another owner requires extending this
/// enum and choosing its GNU-equivalent event explicitly.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum MenuBarRebuildReason {
    UpdateModeLines,
    WindowsOrBuffersChanged,
    FullFrameRedraw,
}

/// Target of GNU `force-mode-line-update` (`buffer.c`).
///
/// The local form is conditional: an undisplayed current buffer has no mode
/// line to invalidate, so it must not raise the global `update_mode_lines`
/// menu-rebuild predicate.  Encoding the two Lisp call shapes as a sum type
/// keeps that distinction explicit at every Rust call site.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum ModeLineUpdateTarget {
    CurrentBuffer(neovm_edit::buffer::BufferId),
    AllBuffers,
}

impl RedisplaySignature {
    /// The names of the parts that differ from OTHER, down to the window and
    /// buffer fields (diagnostics only; `neomacs::redisplay_sig` debug).
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn moved_fields(&self, other: &Self) -> Vec<String> {
        let mut moved = Vec::new();
        macro_rules! field {
            ($name:ident) => {
                if self.$name != other.$name {
                    moved.push(stringify!($name).to_string());
                }
            };
        }
        field!(compositor_scrolling_enabled);
        field!(compositor_pixel_scroll);
        if (self.platform_policy_flags, self.scroll_delta_factor_bits)
            != (other.platform_policy_flags, other.scroll_delta_factor_bits)
        {
            moved.push("platform_policy".to_string());
        }
        field!(webview_key_policy);
        field!(input_checkpoint);
        field!(selected_frame);
        field!(selected_window);
        field!(current_buffer);
        field!(current_message);
        if (
            self.has_active_minibuffer_window,
            self.active_minibuffer_window,
        ) != (
            other.has_active_minibuffer_window,
            other.active_minibuffer_window,
        ) {
            moved.push("active_minibuffer_window".to_string());
        }
        if (
            self.has_minibuffer_selected_window,
            self.minibuffer_selected_window,
        ) != (
            other.has_minibuffer_selected_window,
            other.minibuffer_selected_window,
        ) {
            moved.push("minibuffer_selected_window".to_string());
        }
        field!(face_change_count);
        field!(redisplay_generation);
        match (&self.frame, &other.frame) {
            (Some(a), Some(b)) => {
                if a.layout != b.layout {
                    moved.push("frame.layout".to_string());
                }
                if a.selected_window != b.selected_window {
                    moved.push("frame.selected_window".to_string());
                }
                if a.window_state_change != b.window_state_change {
                    moved.push("frame.window_state_change".to_string());
                }
                if a.windows.len() != b.windows.len() {
                    moved.push("frame.windows.len".to_string());
                }
                for (index, (wa, wb)) in a.windows.iter().zip(&b.windows).enumerate() {
                    if wa.layout != wb.layout {
                        moved.push(format!("window[{index}].layout"));
                    }
                    if wa.window_end != wb.window_end {
                        moved.push(format!("window[{index}].window_end"));
                    }
                    if wa.old_point != wb.old_point {
                        moved.push(format!("window[{index}].old_point"));
                    }
                    if wa.window_display_table != wb.window_display_table {
                        moved.push(format!("window[{index}].window_display_table"));
                    }
                    match (&wa.buffer, &wb.buffer) {
                        (Some(ba), Some(bb)) => {
                            if ba.layout != bb.layout {
                                moved.push(format!("window[{index}].buffer.layout"));
                            }
                            if ba.display_vars != bb.display_vars {
                                moved.push(format!("window[{index}].buffer.display_vars"));
                            }
                            if ba.save_modified_tick != bb.save_modified_tick
                                || ba.autosave_modified_tick != bb.autosave_modified_tick
                            {
                                moved.push(format!("window[{index}].buffer.modified"));
                            }
                            if ba.point != bb.point || ba.point_emacs_byte != bb.point_emacs_byte {
                                moved.push(format!("window[{index}].buffer.point"));
                            }
                            if ba.last_window_start != bb.last_window_start
                                || ba.last_selected_window != bb.last_selected_window
                            {
                                moved.push(format!("window[{index}].buffer.last_window"));
                            }
                        }
                        (a, b) if a.is_some() != b.is_some() => {
                            moved.push(format!("window[{index}].buffer"));
                        }
                        _ => {}
                    }
                }
            }
            (a, b) if a.is_some() != b.is_some() => moved.push("frame".to_string()),
            _ => {}
        }
        if self.other_visible_frames != other.other_visible_frames {
            moved.push("other_visible_frames".to_string());
        }
        moved
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) struct RedisplayFrameSignature {
    layout: crate::emacs_core::eval::data::window_state::FrameLayoutInputState,
    selected_window: u64,
    window_state_change: bool,
    windows: Vec<RedisplayWindowSignature>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RedisplayWindowSignature {
    layout: crate::emacs_core::eval::data::window_state::WindowLayoutInputState,
    window_end: crate::emacs_core::eval::data::window_state::WindowEndState,
    old_point: LispCharPos1,
    window_display_table: crate::emacs_core::eval::data::layout_input::SkipDisplayVarFingerprint,
    buffer: Option<RedisplayBufferSignature>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) struct RedisplayBufferSignature {
    layout: crate::emacs_core::eval::data::layout_input::BufferLayoutInputState,
    display_vars: crate::emacs_core::eval::data::layout_input::SkipDisplayVarFingerprint,
    save_modified_tick: i64,
    autosave_modified_tick: i64,
    point: CharPos0,
    point_emacs_byte: EmacsBytePos,
    last_window_start: LispCharPos1,
    last_selected_window: Option<u64>,
}

pub(crate) use subr_abi::SubrEntry;

impl RedisplaySignature {
    /// Copied frame half of the signature (C4; plain metadata type).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn frame_for_test(&self) -> Option<RedisplayFrameSignature> {
        self.frame.clone()
    }
}

impl RedisplayBufferSignature {
    /// Copied buffer-layout modified tick for the re-homed redisplay tests.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn layout_modified_tick_for_test(&self) -> i64 {
        self.layout.modified_tick
    }

    /// Copied overlay modified tick (C4).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn layout_overlay_modified_tick_for_test(&self) -> i64 {
        self.layout.overlay_modified_tick
    }
}

thread_local! {
    // Static subrs are encoded directly from `SymId`, so the registry should
    // be indexed by that dense id rather than hashed again at dispatch time.
    static GLOBAL_SUBR_TABLE: RefCell<Vec<Option<SubrEntry>>> = const { RefCell::new(Vec::new()) };

    /// `SymId`-indexed projection of the registry: the function pointer of
    /// every subr the bytecode interpreter and the JIT may call straight off
    /// the stack (`SubrDispatchKind::Builtin`, not VM-special). One bounds
    /// check and a 16-byte copy per inline-opcode dispatch, in place of the
    /// full entry copy plus a linear scan of the special-name list that used
    /// to run on every `CallBuiltinSym` (GNU's inline opcodes cost nothing
    /// comparable: `CASE (Bpoint)` is a direct case).
    static INLINE_SUBR_TABLE: RefCell<Vec<InlineSubr>> = const { RefCell::new(Vec::new()) };

    /// Test-only visibility into hot-path registry reads.  Primitive objects
    /// should carry the GNU `Lisp_Subr` metadata needed by `commandp` instead
    /// of re-entering this table for every M-x candidate.
    #[cfg(any(test, feature = "test-support"))]
    static GLOBAL_SUBR_LOOKUP_COUNT: Cell<usize> = const { Cell::new(0) };

    /// Test-only observation of GNU bytecode backedge polling cadence.
    #[cfg(test)]
    static BYTECODE_BRANCH_POLL_COUNT: Cell<usize> = const { Cell::new(0) };

    // The active quit-request slot is defined once in `neovm_value::quit`
    // (stage-3b T4.1); `tls_quit_pending` below is a re-export of its reader.
}

// The quit-poll reader (`tls_quit_pending`) and the test installer live in
// `neovm_value::quit` (stage-3b T4.1); the re-exports below keep the
// evaluator's call sites unchanged.

/// One bit per `SymId` (the first million): "registered with
/// `dispatch_kind == Builtin`". A lock-free mirror of `GLOBAL_SUBR_TABLE`
/// for the JIT's pure-read shim (`neovm_jit_cbsym_read`, ~34K reads per org
/// font-lock op), which paid a thread-local `RefCell` borrow per read.
const BUILTIN_SYM_BITS_WORDS: usize = 1 << 14;
static BUILTIN_SYM_BITS: [std::sync::atomic::AtomicU64; BUILTIN_SYM_BITS_WORDS] =
    [const { std::sync::atomic::AtomicU64::new(0) }; BUILTIN_SYM_BITS_WORDS];

/// The address and mask JIT-generated code uses to ask
/// [`global_subr_is_builtin`] without calling it.
///
/// `neovm_jit_cbsym_read`'s only DYNAMIC arming test is this bitmap read
/// (the arity check and the harness override are both compile-time under
/// JIT), so a site that inlines the read has to reproduce exactly this and
/// nothing else -- native registration sensitivity matches the shim.
/// Primitive opcodes bypass advice and fset changes to the function cell.
///
/// `None` for a symbol beyond the bitmap, whose answer lives in a
/// `RefCell`-guarded table that generated code must not touch; the caller
/// then emits nothing and keeps the shim.
///
/// Baking a host address makes any emission using this JIT-only.
pub(crate) fn builtin_sym_bit_probe(sym_id: SymId) -> Option<(usize, u64)> {
    let idx = sym_id.to_raw() as usize;
    if idx >= BUILTIN_SYM_BITS_WORDS * 64 {
        return None;
    }
    let word = &BUILTIN_SYM_BITS[idx >> 6];
    Some((std::ptr::from_ref(word) as usize, 1u64 << (idx & 63)))
}

fn set_builtin_sym_bit(sym_id: SymId, on: bool) {
    use std::sync::atomic::Ordering;
    let idx = sym_id.to_raw() as usize;
    if idx >= BUILTIN_SYM_BITS_WORDS * 64 {
        return;
    }
    let mask = 1u64 << (idx & 63);
    if on {
        BUILTIN_SYM_BITS[idx >> 6].fetch_or(mask, Ordering::Relaxed);
    } else {
        BUILTIN_SYM_BITS[idx >> 6].fetch_and(!mask, Ordering::Relaxed);
    }
}

/// Upper policy for static subr entry writes. The lower registration writer
/// owns the entry lock; the compiler's process-immutable selectors decide
/// whether that writer must take it. Test builds synchronize every writer
/// because per-thread compiler overrides may select Sink on another thread.
/// The production condition is decided once, before the first write during
/// Context setup, exactly as the compiler selectors are.
#[cfg(feature = "jit")]
fn static_subr_entry_write_sync() -> neovm_value::tagged::value::StaticSubrEntrySync {
    use neovm_value::tagged::value::StaticSubrEntrySync;
    #[cfg(test)]
    {
        StaticSubrEntrySync::Locked
    }
    #[cfg(not(test))]
    {
        use crate::emacs_core::jit::compile::{OptMode, jit_opt_mode, jit_opt_passes};
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *ON.get_or_init(|| jit_opt_mode() == OptMode::Opt && jit_opt_passes().sink) {
            StaticSubrEntrySync::Locked
        } else {
            StaticSubrEntrySync::Direct
        }
    }
}

#[cfg(not(feature = "jit"))]
fn static_subr_entry_write_sync() -> neovm_value::tagged::value::StaticSubrEntrySync {
    neovm_value::tagged::value::StaticSubrEntrySync::Direct
}

/// Register a subr entry in the global static table.
pub(crate) fn register_global_subr_entry(sym_id: SymId, entry: SubrEntry) {
    register_global_subr_entry_named(sym_id, resolve_sym(sym_id), entry, true);
}

/// Register a subr entry when the caller already holds `name` (avoiding a
/// redundant `resolve_sym(sym_id)` registry read) and optionally deferring
/// `publish_native_registration()` for batch callers (`register_subrs`).
pub(crate) fn register_global_subr_entry_named(
    sym_id: SymId,
    name: &str,
    entry: SubrEntry,
    publish: bool,
) {
    set_builtin_sym_bit(sym_id, entry.dispatch_kind == SubrDispatchKind::Builtin);
    GLOBAL_SUBR_TABLE.with(|table| {
        let idx = sym_id.to_raw() as usize;
        let mut table = table.borrow_mut();
        if table.len() <= idx {
            table.resize_with(idx + 1, || None);
        }
        table[idx] = Some(entry);
    });
    let inline = InlineSubr::for_entry(name, &entry);
    INLINE_SUBR_TABLE.with(|table| {
        let idx = sym_id.to_raw() as usize;
        let mut table = table.borrow_mut();
        if table.len() <= idx {
            table.resize_with(idx + 1, InlineSubr::default);
        }
        table[idx] = inline;
    });
    // SAFETY: cached objects use the sole SubrFn factory; registration retains
    // the existing selected lock and publishes its Release generation below.
    unsafe {
        neovm_value::tagged::value::update_static_subr_object_entry(
            sym_id,
            entry.function,
            entry.min_args,
            entry.max_args,
            entry.dispatch_kind,
            SubrInteractivity::from(entry.interactive_spec.is_some()),
            static_subr_entry_write_sync(),
        );
    }
    if publish {
        callback::publish_native_registration();
    }
}

pub(crate) fn publish_native_registration_batch() {
    callback::publish_native_registration();
}

/// VM-internal operations with exact operands rather than registered native
/// calling conventions. Ordinary builtins, including callback drivers, use
/// their registered function and physical width. Single source for both the
/// registration-time exclusion and the VM's internal by-id check.
pub(crate) const VM_SPECIAL_BUILTIN_NAMES: [&str; 3] =
    ["%%defvar", "%%defconst", "%%unimplemented-elc-bytecode"];

/// How the bytecode interpreter runs a `CallBuiltinSym` for one symbol —
/// the analogue of GNU `exec_byte_code`'s dedicated `CASE`s for the inline
/// opcodes (`Bpoint`, `Bcurrent_buffer`, ...), decided once at registration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum InlineSubrKind {
    /// General native signature, VM-internal operation, Lisp-only or unregistered.
    #[default]
    Generic,
    /// A fixed-arity subr of at most three arguments: the VM calls its
    /// function pointer straight from the operand stack.
    Direct,
    /// Pure reads of the current buffer, executed without any call.
    Point,
    PointMin,
    PointMax,
    CurrentBuffer,
}

/// Whether a registered primitive can run Lisp from its normal path (a
/// buffer-change hook, `word-boundary-function`, a callback variable,
/// redisplay), in which case the interpreter must publish its active frame
/// position before the call — GNU's `bc->fp` still names that frame while the
/// primitive runs.
///
/// The decision is a property of the REGISTRATION projection below, never a
/// hand-kept list at a call site, and it defaults to the SAFE answer: a
/// primitive nobody classified publishes, so a new primitive can never
/// silently skip the publish (the exhaustiveness test additionally requires
/// the audited lists to be registered subsets).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum PrimitiveReentry {
    /// The implementation may evaluate Lisp: publish the frame position.
    #[default]
    MayRunLisp,
    /// Audited unable to evaluate Lisp: no publish needed.
    NoLisp,
}

/// Primitives audited (by reading their Rust entry point and every path it
/// reaches) as unable to run Lisp. Deliberately small: each name is verified
/// against its implementation, and anything absent keeps the safe default.
pub(crate) const AUDITED_PURE_PRIMITIVES: &[&str] = &["setcar", "setcdr"];

/// Primitives the #1346 audit found CAN run Lisp from their normal path
/// (buffer-change hooks, `word-boundary-function`, ...). Kept next to the
/// pure list so both are one registration-time source of truth for the
/// exhaustiveness test.
#[cfg(test)]
pub(crate) const AUDITED_REENTRANT_PRIMITIVES: &[&str] =
    &["insert", "delete-region", "indent-to", "forward-word"];

/// The registration-time answer for one plain builtin name.
#[inline]
pub(crate) fn primitive_reentry(name: &str) -> PrimitiveReentry {
    if AUDITED_PURE_PRIMITIVES.contains(&name) {
        PrimitiveReentry::NoLisp
    } else {
        PrimitiveReentry::MayRunLisp
    }
}

/// `repr(C)` here is byte-identical to the previously asserted `repr(Rust)`
/// layout (`function`@0, `kind`@16, size 24, align 8): the new `reentry` byte
/// takes the pre-existing tail padding at offset 17, and `max_args` uses
/// offset 18 in that same padding. The frozen 64-bit serial layout in
/// `subr_layout.rs` is unchanged. It is spelled explicitly
/// because adding the byte let `repr(Rust)` reorder the two older fields.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct InlineSubr {
    pub(crate) function: Option<SubrFn>,
    pub(crate) kind: InlineSubrKind,
    pub(crate) reentry: PrimitiveReentry,
    /// Physical fixed width, frozen with the native function pointer.
    pub(crate) max_args: Option<u16>,
}

impl InlineSubr {
    #[doc(hidden)]
    pub fn for_entry(name: &str, entry: &SubrEntry) -> Self {
        if entry.dispatch_kind != SubrDispatchKind::Builtin
            || VM_SPECIAL_BUILTIN_NAMES.contains(&name)
        {
            return Self::default();
        }
        let kind = match (name, entry.function) {
            ("point", Some(SubrFn::A0(_))) => InlineSubrKind::Point,
            ("point-min", Some(SubrFn::A0(_))) => InlineSubrKind::PointMin,
            ("point-max", Some(SubrFn::A0(_))) => InlineSubrKind::PointMax,
            ("current-buffer", Some(SubrFn::A0(_))) => InlineSubrKind::CurrentBuffer,
            (_, Some(SubrFn::A0(_) | SubrFn::A1(_) | SubrFn::A2(_) | SubrFn::A3(_))) => {
                InlineSubrKind::Direct
            }
            _ => InlineSubrKind::Generic,
        };
        // The four pure buffer reads execute without any call at all, so
        // their reentry answer never gates a publish; keep it explicit rather
        // than routed through the audited name list.
        let reentry = match kind {
            InlineSubrKind::Point
            | InlineSubrKind::PointMin
            | InlineSubrKind::PointMax
            | InlineSubrKind::CurrentBuffer => PrimitiveReentry::NoLisp,
            InlineSubrKind::Direct | InlineSubrKind::Generic => primitive_reentry(name),
        };
        Self {
            function: entry.function,
            kind,
            reentry,
            max_args: entry.max_args,
        }
    }
}

/// The inline-dispatch record for `sym_id` (`kind == Generic` with no
/// function when the symbol is not a registered plain builtin).
#[inline]
pub(crate) fn inline_subr(sym_id: SymId) -> InlineSubr {
    INLINE_SUBR_TABLE.with(|table| {
        table
            .borrow()
            .get(sym_id.to_raw() as usize)
            .copied()
            .unwrap_or_default()
    })
}

/// The registration-time reentry answer for `sym_id`; unregistered symbols
/// carry the safe default (`MayRunLisp`).
#[inline]
pub(crate) fn inline_subr_reentry(sym_id: SymId) -> PrimitiveReentry {
    inline_subr(sym_id).reentry
}

/// Whether `sym_id` names a REGISTERED builtin — the opcode-like test the
/// JIT's pure-read shim keys on (like GNU's `Bpoint`, it ignores the live
/// function cell; the interpreter's inline tier does too). Reads one byte
/// instead of copying the entry.
#[inline]
pub(crate) fn global_subr_is_builtin(sym_id: SymId) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    GLOBAL_SUBR_LOOKUP_COUNT.with(|count| count.set(count.get() + 1));
    let idx = sym_id.to_raw() as usize;
    if idx < BUILTIN_SYM_BITS_WORDS * 64 {
        return BUILTIN_SYM_BITS[idx >> 6].load(std::sync::atomic::Ordering::Relaxed)
            & (1u64 << (idx & 63))
            != 0;
    }
    GLOBAL_SUBR_TABLE.with(|table| {
        table
            .borrow()
            .get(sym_id.to_raw() as usize)
            .is_some_and(|entry| {
                entry
                    .as_ref()
                    .is_some_and(|entry| entry.dispatch_kind == SubrDispatchKind::Builtin)
            })
    })
}

pub(crate) fn lookup_global_subr_entry(sym_id: SymId) -> Option<SubrEntry> {
    #[cfg(any(test, feature = "test-support"))]
    GLOBAL_SUBR_LOOKUP_COUNT.with(|count| count.set(count.get() + 1));
    GLOBAL_SUBR_TABLE.with(|table| {
        table
            .borrow()
            .get(sym_id.to_raw() as usize)
            .copied()
            .flatten()
    })
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn reset_global_subr_lookup_count() {
    GLOBAL_SUBR_LOOKUP_COUNT.with(|count| count.set(0));
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn global_subr_lookup_count() -> usize {
    GLOBAL_SUBR_LOOKUP_COUNT.with(Cell::get)
}

#[cfg(test)]
pub(crate) fn reset_bytecode_branch_poll_count() {
    BYTECODE_BRANCH_POLL_COUNT.with(|count| count.set(0));
}

#[cfg(test)]
pub(crate) fn bytecode_branch_poll_count() -> usize {
    BYTECODE_BRANCH_POLL_COUNT.with(Cell::get)
}

#[inline(always)]
pub(crate) fn subr_entry_from_value(function: Value) -> Option<(SymId, SubrEntry)> {
    let ptr = function.as_veclike_ptr()?;
    let header = unsafe { &*ptr };
    if header.type_tag != VecLikeType::Subr {
        return None;
    }
    let subr = unsafe { &*(ptr as *const SubrObj) };
    if subr.function_ref().is_none() && subr.metadata().dispatch_kind() == SubrDispatchKind::Builtin
    {
        return None;
    }
    #[cfg(feature = "vm-profile")]
    crate::emacs_core::bytecode::vm::vm_profile::bump_subr(subr.metadata().symbol_id());
    Some((
        subr.metadata().symbol_id(),
        SubrEntry {
            function: subr.function(),
            min_args: subr.metadata().min_args(),
            max_args: subr.metadata().max_args(),
            dispatch_kind: subr.metadata().dispatch_kind(),
            interactive_spec: lookup_global_subr_entry(subr.metadata().symbol_id())
                .and_then(|entry| entry.interactive_spec),
        },
    ))
}

/// Access a subr entry by reference (avoids cloning).
/// [`subr_entry_from_value`] for the CALL path: identical except that
/// `interactive_spec` is left `None` instead of re-reading the global subr
/// table for it. Nothing on the call path reads it — `commandp` and
/// `call-interactively` consult the registered entry directly — and that second
/// table read was a thread-local borrow plus a whole-entry copy on every
/// builtin call.
#[inline(always)]
pub(crate) fn subr_call_entry_from_value(function: Value) -> Option<(SymId, SubrEntry)> {
    let ptr = function.as_veclike_ptr()?;
    let header = unsafe { &*ptr };
    if header.type_tag != VecLikeType::Subr {
        return None;
    }
    let subr = unsafe { &*(ptr as *const SubrObj) };
    if subr.function_ref().is_none() && subr.metadata().dispatch_kind() == SubrDispatchKind::Builtin
    {
        return None;
    }
    #[cfg(feature = "vm-profile")]
    crate::emacs_core::bytecode::vm::vm_profile::bump_subr(subr.metadata().symbol_id());
    Some((
        subr.metadata().symbol_id(),
        SubrEntry {
            function: subr.function(),
            min_args: subr.metadata().min_args(),
            max_args: subr.metadata().max_args(),
            dispatch_kind: subr.metadata().dispatch_kind(),
            interactive_spec: None,
        },
    ))
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn with_global_subr_entry<R>(
    sym_id: SymId,
    f: impl FnOnce(&SubrEntry) -> R,
) -> Option<R> {
    GLOBAL_SUBR_TABLE.with(|table| {
        table
            .borrow()
            .get(sym_id.to_raw() as usize)
            .and_then(|entry| entry.as_ref().map(f))
    })
}

/// Clear all subr entries (used during heap reset).
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn clear_global_subr_table() {
    for word in BUILTIN_SYM_BITS.iter() {
        word.store(0, std::sync::atomic::Ordering::Relaxed);
    }
    GLOBAL_SUBR_TABLE.with(|table| table.borrow_mut().clear());
    INLINE_SUBR_TABLE.with(|table| table.borrow_mut().clear());
    callback::publish_native_registration();
}

/// Cached SymId for `internal--compiler-function-overrides`.
///
/// Hot evaluator and bytecode dispatch paths cache whether this variable has a
/// cons value. Keep the SymId cached as well so the mutation paths can refresh
/// that flag without re-interning the string.
fn internal_compiler_function_overrides_sym() -> SymId {
    static SYM: OnceLock<SymId> = OnceLock::new();
    *SYM.get_or_init(|| intern(INTERNAL_COMPILER_FUNCTION_OVERRIDES))
}

#[inline]
fn internal_make_interpreted_closure_function_symbol() -> SymId {
    static SYM: OnceLock<SymId> = OnceLock::new();
    *SYM.get_or_init(|| intern("internal-make-interpreted-closure-function"))
}

pub(crate) fn compiler_function_override_in_obarray(
    vars: VariableView<'_>,
    sym_id: SymId,
    mode: neovm_value::tagged::SymbolMode,
) -> Option<Value> {
    let overrides_sym = internal_compiler_function_overrides_sym();
    let mut cursor =
        vars.value_or_nil_without_buffer(BufferlessAccess::ProcessOrFrameGlobal, overrides_sym);
    while cursor.is_cons() {
        let entry = cursor.cons_car();
        cursor = cursor.cons_cdr();
        if entry.is_cons() && entry.cons_car().as_symbol_id(mode) == Some(sym_id) {
            return Some(entry.cons_cdr());
        }
    }
    None
}

#[derive(Clone, Debug)]
struct ExecutingKbdMacroRuntimeScope {
    snapshot: neovm_value::system_vocab::input::ExecutingKbdMacroRuntimeSnapshot,
    real_this_command: Value,
}

/// Saved symbol-cell value using GNU's `Qunbound` sentinel for absence.
///
/// `Option<Value>` is two words because every `Value` bit pattern is valid.
/// GNU already defines `Qunbound` as the exact old-value marker on the
/// specpdl, so retaining that representation internally is both narrower and
/// more faithful than adding a Rust enum discriminant.
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub struct SavedBindingValue(Value);

impl SavedBindingValue {
    #[inline]
    #[doc(hidden)]
    pub fn from_option(value: Option<Value>) -> Self {
        Self(value.unwrap_or(Value::UNBOUND))
    }

    /// A plain value cell as stored: `Value::UNBOUND` already means unbound.
    #[inline]
    #[doc(hidden)]
    pub fn from_plain(value: Value) -> Self {
        Self(value)
    }

    /// The cell contents to store back: `Value::UNBOUND` restores "unbound".
    #[inline]
    #[doc(hidden)]
    pub fn as_plain(self) -> Value {
        self.0
    }

    #[inline]
    #[doc(hidden)]
    pub fn get(self) -> Option<Value> {
        (!self.0.is_unbound()).then_some(self.0)
    }

    #[inline]
    #[doc(hidden)]
    pub fn set(&mut self, value: Option<Value>) {
        *self = Self::from_option(value);
    }
}

/// Optional buffer identity with zero reserved for `None`.
///
/// BufferManager allocates IDs monotonically from one. Capturing that
/// invariant in `NonZeroU64` lets Rust use the null niche instead of storing a
/// second word for `Option<BufferId>`.
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub struct SavedBufferId(Option<std::num::NonZeroU64>);

impl SavedBufferId {
    #[inline]
    #[doc(hidden)]
    pub fn from_option(buffer_id: Option<neovm_edit::buffer::BufferId>) -> Self {
        Self(buffer_id.map(|buffer_id| {
            std::num::NonZeroU64::new(buffer_id.0)
                .expect("live BufferId values are allocated from one")
        }))
    }

    #[inline]
    #[doc(hidden)]
    pub fn get(self) -> Option<neovm_edit::buffer::BufferId> {
        self.0
            .map(|buffer_id| neovm_edit::buffer::BufferId(buffer_id.get()))
    }
}

/// GNU's `unwind_excursion.window` slot (editfns.c:783-786): the selected
/// window at `save-excursion` capture time when it displayed the current
/// buffer, `Qnil` otherwise. Window ids start at 1, so 0 is a sentinel that
/// never names a window and the JIT-pinned `SpecBinding` payload width
/// (`jit_layout.rs` `ENTRY_WORDS`) is unchanged.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ExcursionWindow(u64);

impl ExcursionWindow {
    /// GNU's `Qnil`: no window was recorded at capture time.
    #[doc(hidden)]
    pub const NONE: Self = Self(0);

    /// GNU `save_excursion_save` (editfns.c:783-786): record the selected
    /// window when it displays BUFFER, `NONE` otherwise. Read-only: unlike
    /// `ensure_selected_frame_id_in_state` this never synthesizes a frame,
    /// so a frameless batch context records no window, like a GNU that never
    /// ran `window-init`.
    #[inline]
    #[doc(hidden)]
    pub fn capture(frames: &FrameManager, buffer: BufferId) -> Self {
        frames
            .selected_window()
            .filter(|window| window.buffer_id() == Some(buffer))
            .map_or(Self::NONE, |window| Self(window.id().0))
    }

    /// The recorded window, or `None` for GNU's `Qnil`.
    #[inline]
    #[doc(hidden)]
    pub fn window(self) -> Option<WindowId> {
        (self.0 != 0).then_some(WindowId(self.0))
    }
}

static_assertions::assert_eq_size!(ExcursionWindow, u64);
static_assertions::assert_eq_align!(ExcursionWindow, u64);

mod specbinding_layout;

specbinding_layout::define! {
/// A single entry on the specpdl (special binding stack).
/// Matches GNU Emacs's `union specbinding` SPECPDL_LET / SPECPDL_LET_LOCAL.
///
/// `repr(u8)` fixes each variant as a C-layout record beginning with its tag.
/// Small fields precede word fields, sharing the first word with the tag;
/// this keeps every entry at four words on the JIT's 64-bit hosts. The macro
/// emits the matching record types from this same field list for `offset_of!`.
/// Entries belong to their owning, thread-confined Context; a JIT push writes
/// all live fields before publishing the new specpdl length.
#[doc(hidden)]
pub enum SpecBinding {
    /// Plain dynamic let-binding: saves old obarray (global/default) value.
    ///
    /// `display_dirty_on_unwind` sits at byte 1 (in the existing alignment
    /// padding between `tag` and `sym_id`, adding 0 bytes to the record) and
    /// is armed only when `set-default-toplevel-value` rewrites the saved
    /// value of a display-affecting variable so unwinding publishes the
    /// deferred permanent default change.
    Let {
        display_dirty_on_unwind: bool,
        sym_id: SymId,
        old_value: SavedBindingValue,
    },
    /// Buffer-local let-binding: saves old buffer-local value and which buffer.
    /// On unbind, restores the value in that specific buffer (if still live).
    /// Matches GNU's SPECPDL_LET_LOCAL.
    ///
    /// `display_dirty_on_unwind` sits at byte 1 (0 bytes record growth) and is
    /// armed only when `set-buffer-local-toplevel-value` rewrites the saved
    /// value of a display-affecting variable.
    LetLocal {
        display_dirty_on_unwind: bool,
        sym_id: SymId,
        old_value: Value,
        buffer_id: neovm_edit::buffer::BufferId,
    },
    /// Default-value let-binding for buffer-local variables without a local
    /// binding in the current buffer. Saves/restores the obarray default value.
    /// Matches GNU's SPECPDL_LET_DEFAULT.
    ///
    /// `display_dirty_on_unwind` sits at byte 1 (0 bytes record growth) and is
    /// armed only when `set-default-toplevel-value` rewrites the saved value
    /// of a display-affecting variable.
    LetDefault {
        display_dirty_on_unwind: bool,
        sym_id: SymId,
        old_value: SavedBindingValue,
        buffer_id: SavedBufferId,
    },
    /// Lexical environment save/restore. Mirrors GNU's
    /// `specbind(Qinternal_interpreter_environment, ...)` which saves
    /// the current `Vinternal_interpreter_environment` on the specpdl.
    /// `unbind_to` restores `self.lexenv` to this value.
    LexicalEnv { old_lexenv: Value },
    /// Temporary GC root carried on the specpdl itself, mirroring GNU's
    /// use of specpdl-owned runtime state for unwind/helper temporaries.
    GcRoot { value: Value },
    /// Call frame for backtrace. Matches GNU SPECPDL_BACKTRACE.
    /// unbind_to discards these (no-op).
    ///
    /// `args.is_unevalled()` mirrors GNU's
    /// `nargs == UNEVALLED` marker (eval.c:2585 for special forms).
    /// In that shape, the payload is the original cons list of
    /// un-evaluated argument forms. The walker emits
    /// `(nil FUNC FORMS FLAGS)` for these (`backtrace_frame_apply`,
    /// eval.c:3993-3994).
    Backtrace {
        debug_on_exit: bool,
        function: Value,
        args: BacktraceArgs,
    },
    /// Common evaluated one-argument call, stored directly in the specpdl
    /// entry so callback-heavy paths do not clone into the owned side stack.
    Backtrace1 {
        debug_on_exit: bool,
        function: Value,
        arg: Value,
    },
    /// Common evaluated two-argument call. Omitting `debug_on_exit` is a type-
    /// level statement that this compact form is the ordinary non-debug frame;
    /// a future debugger setter must promote it to owned [`Self::Backtrace`]
    /// before enabling exit debugging.
    Backtrace2 {
        function: Value,
        arg0: Value,
        arg1: Value,
    },
    /// Backtrace frame whose arguments live in the JIT caller's native
    /// frame — GNU `specbinding.bt` exactly (`Lisp_Object *args` +
    /// nargs pointing at the caller's stack). Pushed only by
    /// `push_backtrace_frame_from_native_args` for arities the inline
    /// variants can't hold. Like the other inline variants,
    /// `debug_on_exit` is structurally false.
    ///
    /// Contract: `args_ptr` always addresses the call-args slot of a LIVE
    /// JIT frame, never a Rust local (a spread buffer is recorded by copy,
    /// `CalleeFrameArgs::Local`). A pusher pops its entry before returning
    /// to that frame, or, when it leaves the entry behind on a
    /// contained-panic path, first detaches it while the slot is still live
    /// (`Context::detach_native_frames_into`). So the stop-the-world root
    /// snapshot and backtrace walks may always read through the pointer.
    BacktraceNative {
        nargs: u32,
        function: Value,
        args_ptr: *const i64,
    },
    /// unwind-protect cleanup. Matches GNU SPECPDL_UNWIND.
    /// For interpreter: forms is a cons list, unbind_to calls sf_progn_value.
    /// For VM: forms is a callable (bytecode fn), unbind_to calls apply.
    /// Metered ITU bytecode records the owning source form's evaluation depth.
    UnwindProtect {
        forms: Value,
        lexenv: Value,
        eval_depth: Option<std::num::NonZeroUsize>,
    },
    /// save-excursion state. Matches GNU SPECPDL_UNWIND_EXCURSION.
    /// The owning evaluator's mutator records the original buffer id for
    /// diagnostics and retains the payload slot GNU gives to
    /// `unwind_excursion.window`. Restore follows the traced marker's live
    /// location (GNU editfns.c:792-803), since buffer-swap-text can move it
    /// away from the recording-time buffer identity.
    SaveExcursion {
        _saved_buffer_id: neovm_edit::buffer::BufferId,
        saved_window: ExcursionWindow,
        marker: Value,
    },
    /// save-current-buffer state. Matches GNU record_unwind_current_buffer.
    SaveCurrentBuffer { buffer_id: neovm_edit::buffer::BufferId },
    /// save-restriction state. Matches GNU SPECPDL_UNWIND with save_restriction_restore.
    SaveRestriction { state: SavedRestrictionUnwind },
    /// Restore `Context::loads_in_progress` to SAVED on unbind: GNU lread.c
    /// `Fload`'s `record_unwind_protect (record_load_unwind,
    /// Vloads_in_progress)`, which restores the list it saw rather than
    /// popping its own entry (see [`load_nesting`] for what that does when
    /// threads interleave). Carried on the specpdl (not restored
    /// imperatively in `load_file_*`) so EVERY unwind restores it:
    /// `Err(Flow)` propagation, condition-case unwinds, and the
    /// panic-containment boundary.
    LoadsInProgress {
        saved: ConsStack<neovm_value::heap_types::LispString>,
    },
    /// Restore `Context::require_stack` to SAVED on unbind: GNU fns.c
    /// `Frequire`'s `record_unwind_protect (require_unwind,
    /// require_nesting_list)`. Same rationale as
    /// [`SpecBinding::LoadsInProgress`].
    RequireStack { saved: ConsStack<SymId> },
    /// A typed native-runtime cleanup.  Unlike Lisp `unwind-protect`, each
    /// variant carries exactly the state its cleanup requires and is traced by
    /// the GC while live on the specpdl.
    NativeUnwind { action: NativeUnwindAction },
    /// Placeholder. Matches GNU SPECPDL_NOP.
    Nop,
}

}

/// Cold, owned payload for a `save-restriction` unwind entry.
///
/// `SavedRestrictionState` contains an optional `Vec` of labeled
/// restrictions. Keeping it inline made that rare payload set the stride of
/// every `SpecBinding`, including the backtrace entry pushed for every Lisp
/// call. The private box forces construction through
/// [`SpecBinding::save_restriction`] while retaining exhaustive typed unwind
/// handling.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct SavedRestrictionUnwind(Box<neovm_edit::buffer::SavedRestrictionState>);

impl SavedRestrictionUnwind {
    #[doc(hidden)]
    pub fn state(&self) -> &neovm_edit::buffer::SavedRestrictionState {
        &self.0
    }

    #[doc(hidden)]
    pub fn into_state(self) -> neovm_edit::buffer::SavedRestrictionState {
        *self.0
    }
}

impl SpecBinding {
    /// Read a logical frame's function without copying or reading its arguments.
    /// Keep this exhaustive so a new physical frame cannot disappear from
    /// profiler samples or caller queries until its function is accounted for.
    #[inline]
    #[doc(hidden)]
    pub fn backtrace_function(&self) -> Option<Value> {
        match self {
            Self::Backtrace { function, .. }
            | Self::Backtrace1 { function, .. }
            | Self::Backtrace2 { function, .. }
            | Self::BacktraceNative { function, .. } => Some(*function),
            Self::Let { .. }
            | Self::LetLocal { .. }
            | Self::LetDefault { .. }
            | Self::LexicalEnv { .. }
            | Self::GcRoot { .. }
            | Self::UnwindProtect { .. }
            | Self::SaveExcursion { .. }
            | Self::SaveCurrentBuffer { .. }
            | Self::SaveRestriction { .. }
            | Self::LoadsInProgress { .. }
            | Self::RequireStack { .. }
            | Self::NativeUnwind { .. }
            | Self::Nop => None,
        }
    }

    #[doc(hidden)]
    pub fn save_restriction(state: neovm_edit::buffer::SavedRestrictionState) -> Self {
        Self::SaveRestriction {
            state: SavedRestrictionUnwind(Box::new(state)),
        }
    }

    /// The symbol this entry dynamically rebinds, if it is one of GNU's
    /// "subkinds of LET".
    ///
    /// GNU asks the same question as `(--p)->kind >= SPECPDL_LET`
    /// (`src/eval.c:706`), which works only because `SPECPDL_LET`,
    /// `SPECPDL_LET_LOCAL` and `SPECPDL_LET_DEFAULT` are the last three
    /// enumerators and the comment on `src/lisp.h:3564` asks the next person
    /// to keep it that way.  An ordinal comparison is not a property the
    /// compiler checks; an exhaustive match is, so a new binding kind added
    /// below cannot silently answer "not a let-binding" -- it will not
    /// compile until this match says which it is.
    #[doc(hidden)]
    pub fn let_bound_symbol(&self) -> Option<SymId> {
        match *self {
            Self::Let { sym_id, .. }
            | Self::LetLocal { sym_id, .. }
            | Self::LetDefault { sym_id, .. } => Some(sym_id),
            Self::NativeUnwind {
                action: NativeUnwindAction::KeyboardBinding(ref binding),
            } => Some(binding.sym_id),
            Self::LexicalEnv { .. }
            | Self::GcRoot { .. }
            | Self::Backtrace { .. }
            | Self::Backtrace1 { .. }
            | Self::Backtrace2 { .. }
            | Self::BacktraceNative { .. }
            | Self::UnwindProtect { .. }
            | Self::SaveExcursion { .. }
            | Self::SaveCurrentBuffer { .. }
            | Self::SaveRestriction { .. }
            | Self::LoadsInProgress { .. }
            | Self::RequireStack { .. }
            | Self::NativeUnwind { .. }
            | Self::Nop => None,
        }
    }
}

/// A dynamic binding owned by one selected keyboard lifetime.
#[derive(Clone, Copy, Debug)]
pub struct KeyboardBinding {
    sym_id: SymId,
    display_dirty_on_unwind: bool,
    owner: neovm_value::forward::KeyboardBindingOwner,
    old_value: Value,
}

/// Native cleanups that must participate in GNU's specpdl unwind ordering.
///
/// Keep this closed and exhaustive: adding a lifecycle that can signal or
/// allocate requires an explicit tracing and execution arm here, rather than
/// an untyped callback whose captures the GC cannot see.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum NativeUnwindAction {
    /// GNU SPECPDL_LET's where.kbd: restore the captured keyboard even
    /// when the selected frame changed inside the dynamic extent.
    KeyboardBinding(Box<KeyboardBinding>),
    /// Scalar reserve state owned by this Context's mutator; restored on its
    /// own specpdl, without sharing a limit or a reserve between Contexts.
    RestoreEvalDepth { old_limit: i64 },
    RestoreWindowConfiguration {
        configuration: super::builtins::SavedWindowConfiguration,
        options: super::builtins::WindowConfigurationRestoreOptions,
    },
    MinibufferSession {
        state: Box<super::reader::MinibufferSessionUnwind>,
    },
    MinibufferBuffer {
        state: Box<super::reader::MinibufferBufferUnwind>,
    },
    /// GNU `record_unwind_protect_int (backtrace_eval_unrewind, -distance)`
    /// (eval.c:4255): re-swap the specpdl suffix a `backtrace-eval` unbound,
    /// restoring the frames' own bindings before their normal unwind.
    BacktraceEvalRewind { distance: usize },
    /// An owner-local dynamic binding of a projected variable (Phase 0 step
    /// 2): GNU's `SPECPDL_LET` family for a variable whose bindings live in
    /// its owner's slab. Unbinding restores the owner's slot; the values are
    /// the slab's, so the entry holds none.
    OwnerBinding(owner_bindings::OwnerBindingRef),
    /// print.c `record_unwind_protect (print_unwind, string)` (print.c:176-187)
    /// and `record_unwind_protect_void (print_free_buffer)` (:188-191): the
    /// World print accumulator's partial restore. The saved content lives on
    /// the accumulator's own LIFO stack, so the specpdl entry carries nothing;
    /// unbinding it runs [`print_buffer::WorldPrintBuffer::unwind`] (SCHARS
    /// bytes restored, `pos` left alone), on normal finish and on every
    /// non-local exit alike (design rev 2 A2).
    PrintBufferUnwind,
    /// GNU `record_unwind_protect_int (restore_kboard_configuration,
    /// was_locked)` (`src/keyboard.c:942-958`): end one single-keyboard
    /// scope, returning to WAS and to the keyboard current when it began.
    RestoreKboardConfiguration {
        was: crate::emacs_core::eval::data::command_loop::KboardInputLock,
    },
    /// GNU `record_unwind_protect (restore_buffer, BUFFER)`
    /// (src/buffer.c:2438): `Fset_buffer (BUFFER)`, which signals if BUFFER
    /// was killed meanwhile.
    RestoreBuffer { buffer: Value },
    /// GNU `record_unwind_protect (select_window_norecord, WINDOW)`
    /// (src/window.c:3767): `Fselect_window (WINDOW, Qt)` if WINDOW is
    /// still live.
    SelectWindowNorecord { window: Value },
    /// GNU `read_char_help_form_unwind` (src/keyboard.c:2304-2311): restore
    /// the window configuration `read_char` saved before `help-form-show`,
    /// unless a mouse click while the help was up cleared it
    /// (keyboard.c:3405-3406).
    HelpFormWindows { saved: HelpFormSavedWindows },
}

/// The window configuration one `help-form-show` call saved, GNU's car of
/// `help_form_saved_window_configs` (src/keyboard.c:3393-3395).
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum HelpFormSavedWindows {
    /// `Fset_window_configuration (CONFIG, Qnil, Qnil)` when the help ends.
    Restore(super::builtins::SavedWindowConfiguration),
    /// A mouse click arrived while the help was shown, so its window layout
    /// stays (`XSETCAR (help_form_saved_window_configs, Qnil)`).
    Keep,
}

impl NativeUnwindAction {
    #[doc(hidden)]
    pub fn trace_roots(&self, visit: &mut dyn FnMut(Value)) {
        match self {
            Self::RestoreEvalDepth { .. } => {}
            Self::RestoreWindowConfiguration { configuration, .. } => {
                visit(configuration.trace_value())
            }
            Self::MinibufferSession { state } => state.trace_roots(visit),
            Self::MinibufferBuffer { .. } => {}
            Self::BacktraceEvalRewind { .. } => {}
            Self::OwnerBinding(_) => {}
            Self::PrintBufferUnwind => {}
            Self::RestoreKboardConfiguration { .. } => {}
            Self::KeyboardBinding(binding) => visit(binding.old_value),
            Self::RestoreBuffer { buffer } => visit(*buffer),
            Self::SelectWindowNorecord { window } => visit(*window),
            Self::HelpFormWindows { saved } => match saved {
                HelpFormSavedWindows::Restore(configuration) => visit(configuration.trace_value()),
                HelpFormSavedWindows::Keep => {}
            },
        }
    }

    #[doc(hidden)]
    pub fn run(self, context: &mut Context) -> EvalResult {
        // The action has already been popped from the specpdl, so explicitly
        // root its payload while cleanup hooks and window hooks may collect.
        let root_scope = context.save_vm_roots();
        self.trace_roots(&mut |value| context.push_vm_frame_root(value));
        let result = match self {
            Self::KeyboardBinding(binding) => context
                .restore_keyboard_binding(*binding, true)
                .map(|()| Value::NIL),
            Self::RestoreEvalDepth { old_limit } => {
                context.restore_lisp_eval_depth_room(old_limit);
                Ok(Value::NIL)
            }
            Self::RestoreWindowConfiguration {
                configuration,
                options,
            } => configuration.restore(context, options),
            Self::MinibufferSession { state } => {
                crate::emacs_core::eval::lifecycle::unwind_minibuffer_session(context, *state)
            }
            Self::MinibufferBuffer { state } => {
                crate::emacs_core::eval::lifecycle::unwind_minibuffer_buffer(context, *state)
            }
            Self::BacktraceEvalRewind { distance } => context
                .specpdl_swap_suffix_for_backtrace_eval(distance, false)
                .map(|()| Value::NIL),
            Self::OwnerBinding(binding) => {
                context.unbind_owner_binding(binding).map(|()| Value::NIL)
            }
            Self::PrintBufferUnwind => {
                // GNU print_unwind / print_free_buffer: the destination bytes
                // are already inserted by print_finish; this is the partial
                // restore of the accumulator only.
                context.world_print().unwind_recorded();
                Ok(Value::NIL)
            }
            Self::RestoreKboardConfiguration { was } => {
                context.restore_kboard_configuration(was);
                Ok(Value::NIL)
            }
            Self::RestoreBuffer { buffer } => {
                neovm_edit::emacs_core::buffer::builtin_set_buffer_1(context, buffer)
            }
            Self::SelectWindowNorecord { window } => context.select_window_norecord(window),
            Self::HelpFormWindows { saved } => match saved {
                HelpFormSavedWindows::Restore(configuration) => {
                    configuration.restore(context, Default::default())
                }
                HelpFormSavedWindows::Keep => Ok(Value::NIL),
            },
        };
        context.restore_vm_roots(root_scope);
        result
    }
}

/// Stable handle for updating a typed native unwind before it fires.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct NativeUnwindToken {
    index: usize,
}

/// A live argument range in the bytecode value stack.
///
/// GNU stores a pointer and a count in its four-word backtrace entry.  Neomacs
/// indexes a relocating `Vec<Value>` instead, so the equivalent identity is a
/// `(start, len)` pair.  The checked packed form fits in the payload of
/// [`BacktraceArgs`]; callers that cannot be represented fall back to the
/// owned argument stack, so this type never imposes a semantic limit.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) struct BytecodeBacktraceSpan(usize);

impl BytecodeBacktraceSpan {
    #[doc(hidden)]
    pub const LEN_BITS: u32 = u16::BITS;
    #[doc(hidden)]
    pub const LEN_MASK: usize = (1usize << Self::LEN_BITS) - 1;
    #[doc(hidden)]
    pub const START_BITS: u32 = BacktraceArgs::PAYLOAD_BITS - Self::LEN_BITS;
    #[doc(hidden)]
    pub const START_MAX: usize = (1usize << Self::START_BITS) - 1;

    #[inline(always)]
    #[doc(hidden)]
    pub fn try_new(start: usize, len: usize) -> Option<Self> {
        (start <= Self::START_MAX && len <= Self::LEN_MASK)
            .then_some(Self((start << Self::LEN_BITS) | len))
    }

    #[inline]
    #[doc(hidden)]
    pub fn start(self) -> usize {
        self.0 >> Self::LEN_BITS
    }

    #[inline]
    #[doc(hidden)]
    pub fn len(self) -> usize {
        self.0 & Self::LEN_MASK
    }
}

/// Decoded view of the one-word backtrace argument descriptor.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) enum BacktraceArgsView {
    Unevalled(Value),
    Evaluated0,
    Evaluated(usize),
    EvaluatedBcStack(BytecodeBacktraceSpan),
}

/// One-word encoding of GNU's `(args, nargs)` backtrace fields.
///
/// Real Lisp values never use tagged-value tag `001` (it is reserved by GNU),
/// so a word with any other tag directly represents an UNEVALLED argument
/// form.  Internal descriptors use `001`, followed by a two-bit kind and a
/// checked payload. Evaluated argument vectors live in
/// `Context::backtrace_args_stack`; bytecode calls instead encode their live
/// caller-stack span directly. Keeping the bit protocol private makes an
/// invalid descriptor unconstructable outside this module.
#[repr(transparent)]
#[derive(Clone, Copy)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
#[doc(hidden)]
pub struct BacktraceArgs(usize);

impl BacktraceArgs {
    #[doc(hidden)]
    pub const DESCRIPTOR_TAG: usize = 0b001;
    #[doc(hidden)]
    pub const TAG_MASK: usize = 0b111;
    #[doc(hidden)]
    pub const KIND_SHIFT: u32 = 3;
    #[doc(hidden)]
    pub const KIND_BITS: u32 = 2;
    #[doc(hidden)]
    pub const KIND_MASK: usize = (1usize << Self::KIND_BITS) - 1;
    #[doc(hidden)]
    pub const PAYLOAD_SHIFT: u32 = Self::KIND_SHIFT + Self::KIND_BITS;
    #[doc(hidden)]
    pub const PAYLOAD_BITS: u32 = usize::BITS - Self::PAYLOAD_SHIFT;
    #[doc(hidden)]
    pub const PAYLOAD_MAX: usize = usize::MAX >> Self::PAYLOAD_SHIFT;
    #[doc(hidden)]
    pub const EVALUATED_0_KIND: usize = 0;
    #[doc(hidden)]
    pub const EVALUATED_KIND: usize = 1;
    #[doc(hidden)]
    pub const BYTECODE_STACK_KIND: usize = 2;

    const _BACKTRACE_ARGS_DISJOINT_FROM_DEAD: () = {
        let dead = Value::dead_sentinel_bits();
        let dead_kind = (dead >> Self::KIND_SHIFT) & Self::KIND_MASK;
        assert!(
            dead & Self::TAG_MASK != Self::DESCRIPTOR_TAG
                || (dead_kind != Self::EVALUATED_0_KIND
                    && dead_kind != Self::EVALUATED_KIND
                    && dead_kind != Self::BYTECODE_STACK_KIND)
        );
        let eval0 = (Self::EVALUATED_0_KIND << Self::KIND_SHIFT) | Self::DESCRIPTOR_TAG;
        let eval_n = (Self::EVALUATED_KIND << Self::KIND_SHIFT) | Self::DESCRIPTOR_TAG;
        let bc_span = (Self::BYTECODE_STACK_KIND << Self::KIND_SHIFT) | Self::DESCRIPTOR_TAG;
        // SAFETY: compile-time bit-pattern disjointness checks only; never dereferenced.
        assert!(!unsafe { Value::from_bits(eval0) }.is_dead());
        assert!(!unsafe { Value::from_bits(eval_n) }.is_dead());
        assert!(!unsafe { Value::from_bits(bc_span) }.is_dead());
    };

    /// Tests push arbitrary values as a frame's argument forms, so this
    /// constructor keeps the reserved-tag check in every build.
    #[cfg(test)]
    #[inline]
    #[doc(hidden)]
    pub fn unevalled(value: Value) -> Self {
        assert_ne!(
            value.tag(),
            Self::DESCRIPTOR_TAG,
            "real Lisp values cannot use GNU's reserved tag 001"
        );
        Self(value.bits())
    }

    /// [`Self::unevalled`] for the argument forms of a cons form `eval_sub`
    /// is evaluating: the cdr of a live cons, a real Lisp value, which can
    /// never carry the reserved tag, so the check is debug-only on this, the
    /// per-form path.  Other callers keep the release check.
    #[inline]
    #[doc(hidden)]
    pub fn unevalled_form_args(args: Value) -> Self {
        debug_assert_ne!(
            args.tag(),
            Self::DESCRIPTOR_TAG,
            "real Lisp values cannot use GNU's reserved tag 001"
        );
        Self(args.bits())
    }

    #[inline]
    #[doc(hidden)]
    pub fn evaluated0() -> Self {
        Self::descriptor(Self::EVALUATED_0_KIND, 0)
    }

    #[inline]
    #[doc(hidden)]
    pub fn evaluated(index: usize) -> Self {
        assert!(
            index <= Self::PAYLOAD_MAX,
            "a live Vec<LispArgVec> index must fit the descriptor payload"
        );
        Self::descriptor(Self::EVALUATED_KIND, index)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub(crate) fn evaluated_bc_stack(span: BytecodeBacktraceSpan) -> Self {
        Self::descriptor(Self::BYTECODE_STACK_KIND, span.0)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn descriptor(kind: usize, payload: usize) -> Self {
        debug_assert!(kind <= Self::KIND_MASK);
        debug_assert!(payload <= Self::PAYLOAD_MAX);
        Self((payload << Self::PAYLOAD_SHIFT) | (kind << Self::KIND_SHIFT) | Self::DESCRIPTOR_TAG)
    }

    #[inline]
    #[doc(hidden)]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn view(self) -> BacktraceArgsView {
        if self.0 & Self::TAG_MASK != Self::DESCRIPTOR_TAG {
            return BacktraceArgsView::Unevalled(unsafe {
                /* SAFETY: real Value word */
                Value::from_bits(self.0)
            });
        }
        let kind = (self.0 >> Self::KIND_SHIFT) & Self::KIND_MASK;
        let payload = self.0 >> Self::PAYLOAD_SHIFT;
        match kind {
            Self::EVALUATED_0_KIND => BacktraceArgsView::Evaluated0,
            Self::EVALUATED_KIND => BacktraceArgsView::Evaluated(payload),
            Self::BYTECODE_STACK_KIND => {
                BacktraceArgsView::EvaluatedBcStack(BytecodeBacktraceSpan(payload))
            }
            _ => unreachable!("private backtrace descriptor kind must be valid"),
        }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn owned_index(self) -> Option<usize> {
        let is_descriptor = self.0 & Self::TAG_MASK == Self::DESCRIPTOR_TAG;
        let kind = (self.0 >> Self::KIND_SHIFT) & Self::KIND_MASK;
        (is_descriptor && kind == Self::EVALUATED_KIND).then_some(self.0 >> Self::PAYLOAD_SHIFT)
    }

    /// The operand-stack span of an EVALD frame whose arguments lie there.
    #[inline]
    #[doc(hidden)]
    pub(crate) fn as_bc_stack_span(self) -> Option<BytecodeBacktraceSpan> {
        let is_descriptor = self.0 & Self::TAG_MASK == Self::DESCRIPTOR_TAG;
        let kind = (self.0 >> Self::KIND_SHIFT) & Self::KIND_MASK;
        (is_descriptor && kind == Self::BYTECODE_STACK_KIND)
            .then_some(BytecodeBacktraceSpan(self.0 >> Self::PAYLOAD_SHIFT))
    }

    #[inline]
    #[doc(hidden)]
    pub fn is_unevalled(self) -> bool {
        // `view()`'s first test, and its only Unevalled arm.
        self.0 & Self::TAG_MASK != Self::DESCRIPTOR_TAG
    }

    #[cfg(test)]
    #[inline]
    pub(crate) const fn raw_bits(self) -> usize {
        self.0
    }

    #[inline]
    #[doc(hidden)]
    pub fn is_bytecode_storage(self) -> bool {
        matches!(
            self.view(),
            BacktraceArgsView::EvaluatedBcStack(_) | BacktraceArgsView::Evaluated(_)
        )
    }
}

impl std::fmt::Debug for BacktraceArgs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.view().fmt(formatter)
    }
}

const _: () = assert!(std::mem::size_of::<BacktraceArgs>() == std::mem::size_of::<usize>());
const _: () = {
    assert!(!std::mem::needs_drop::<Value>());
    assert!(!std::mem::needs_drop::<BacktraceArgs>());
};

/// Proof that one bytecode-call backtrace frame was pushed at `base`.
///
/// The token is deliberately non-`Copy`: consuming it makes a second fast pop
/// impossible through the typed API, without borrowing `Context` across the
/// call or introducing lifetimes into the interpreter driver.
#[must_use = "a pushed bytecode backtrace frame must be consumed by a matching pop"]
#[repr(transparent)]
#[derive(Debug)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) struct BytecodeBacktraceFrame(usize);

impl BytecodeBacktraceFrame {
    /// `Vec` allocations are bounded by `isize::MAX` bytes, so a live
    /// `specpdl` length can never use the high bit. Reserve it to tell the
    /// return path that the packed bytecode span overflowed and owns a cold
    /// `backtrace_args_stack` slot. The overwhelmingly common token remains
    /// exactly the raw base and therefore needs no decode before `set_len`.
    #[doc(hidden)]
    pub const OWNED_ARGS_FLAG: usize = 1usize << (usize::BITS - 1);
    #[doc(hidden)]
    pub const BASE_MASK: usize = !Self::OWNED_ARGS_FLAG;

    #[inline(always)]
    #[doc(hidden)]
    pub fn new(base: usize, owns_args: bool) -> Self {
        debug_assert_eq!(
            base & Self::OWNED_ARGS_FLAG,
            0,
            "a Vec length cannot occupy the bytecode-frame ownership bit"
        );
        Self(base | (usize::from(owns_args) * Self::OWNED_ARGS_FLAG))
    }

    #[inline]
    #[doc(hidden)]
    pub fn base(&self) -> usize {
        self.0 & Self::BASE_MASK
    }

    /// Surrender this token to the iterative interpreter frame its `Bcall`
    /// opened, returning the one bit that frame does not already record.
    ///
    /// The callee frame stores the specpdl length taken right after this
    /// push as its `specpdl_base`, which is `base + 1`, so the base needs no
    /// storage of its own; what is left is whether the argument span owns a
    /// cold `backtrace_args_stack` slot. The frame keeps that bit beside its
    /// caller's resume slot, like GNU's `bc_frame` keeps `saved_top`, and
    /// [`Self::reclaim_from_frame`] rebuilds the token when the frame
    /// returns. Carrying the whole token as well would put a second word in
    /// every frame for a value the frame already knows.
    #[inline(always)]
    #[must_use = "the owns-args bit is the only trace of the parked backtrace token"]
    #[doc(hidden)]
    pub fn park_in_frame(self, frame_specpdl_base: usize) -> bool {
        debug_assert_eq!(
            self.base() + 1,
            frame_specpdl_base,
            "an iterative callee frame must record its specpdl base immediately \
             above the backtrace entry its Bcall pushed"
        );
        self.0 & Self::OWNED_ARGS_FLAG != 0
    }

    /// Rebuild a token surrendered by [`Self::park_in_frame`].
    ///
    /// # Safety
    ///
    /// `frame_specpdl_base` and `owns_args` must be the specpdl base and the
    /// returned bit of exactly one parked token, and that token must be
    /// reclaimed at most once: the result authorizes popping the backtrace
    /// entry at `frame_specpdl_base - 1`.
    #[inline(always)]
    #[doc(hidden)]
    pub unsafe fn reclaim_from_frame(frame_specpdl_base: usize, owns_args: bool) -> Self {
        debug_assert!(
            frame_specpdl_base > 0,
            "a parked bytecode backtrace entry sits below its frame's specpdl base"
        );
        Self::new(frame_specpdl_base - 1, owns_args)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn base_for_test(&self) -> usize {
        self.base()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn word_for_test(&self) -> usize {
        self.0
    }
}

const _: () =
    assert!(std::mem::size_of::<BytecodeBacktraceFrame>() == std::mem::size_of::<usize>());

/// What [`Context::pop_fast_bytecode_backtrace_frame`] did.
///
/// GNU's `Breturn` cannot be a bare `specpdl_ptr--` for a frame carrying
/// `debug_on_exit`: the exit debugger's return value REPLACES the call's
/// (`src/bytecode.c:825-828`).  Handing the token back rather than returning a
/// bare `bool` is what makes the refusal actionable -- a caller cannot pop the
/// frame some other way without a token, and it cannot drop the token without
/// tripping `BytecodeBacktraceFrame`'s own `#[must_use]`.
#[must_use = "a refused fast pop leaves the frame on the specpdl owing a debugger entry"]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) enum FastBytecodePop {
    /// The frame is gone: GNU's `specpdl_ptr--`.
    Popped,
    /// The frame owes `call_debugger (list2 (Qexit, val))` and is still on the
    /// specpdl.  Spend it with
    /// [`Context::pop_bytecode_backtrace_token_with_result`].
    OwesDebugOnExit(BytecodeBacktraceFrame),
}

#[derive(Clone, Debug)]
struct ThreadDynamicBindingState {
    lexenv: Value,
    specpdl: Vec<SpecBinding>,
    condition_stack: Vec<ConditionFrame>,
    /// GNU `lisp_eval_depth` lives in the thread state
    /// (`src/thread.h` `m_lisp_eval_depth`), so switching `current_thread`
    /// switches the counter. A new worker's state is zeroed and starts at 0.
    /// The simulation runs the next worker on this same `Context`, nested
    /// under the waiter, so the counter has to travel with the suspended
    /// stack or every parked waiter adds to the caller's depth.
    lisp_eval_depth: usize,
    /// `Some` is a simulated worker parked across a wait. `None` is the
    /// caller `enter_thread_runtime` suspended. Parked frames share this vec
    /// so a wait does not add a `Context` field.
    parked_thread: Option<u64>,
}

#[derive(Debug)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) struct ThreadDynamicBindingToken {
    suspended_depth: usize,
}

/// Copy-only state needed before discarding a trivially-unbound specpdl entry.
///
/// This is intentionally a separate closed enum: the fast pop below cannot
/// accidentally admit a new `SpecBinding` variant with an owned Rust payload.
#[derive(Clone, Copy)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) enum TrivialSpecBindingPop {
    NoOwnedArgs,
    BacktraceArgs(BacktraceArgs),
}

#[inline(always)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn trivial_spec_binding_pop(binding: &SpecBinding) -> Option<TrivialSpecBindingPop> {
    match binding {
        SpecBinding::GcRoot { .. }
        | SpecBinding::Nop
        | SpecBinding::Backtrace1 {
            debug_on_exit: false,
            ..
        }
        | SpecBinding::Backtrace2 { .. }
        | SpecBinding::BacktraceNative { .. } => Some(TrivialSpecBindingPop::NoOwnedArgs),
        SpecBinding::Backtrace {
            args,
            debug_on_exit: false,
            ..
        } => Some(TrivialSpecBindingPop::BacktraceArgs(*args)),
        _ => None,
    }
}

const _: () = assert!(!std::mem::needs_drop::<TrivialSpecBindingPop>());

/// `pop_simple_specpdl_suffix` retires a `SpecBinding::Let`, `LetLocal`,
/// `LetDefault`, `LexicalEnv`, `SaveCurrentBuffer` and a completed
/// `SaveExcursion` with `set_len` (GNU's `--specpdl_ptr`);
/// that is only sound while those variants' payloads own nothing.
const _: () = assert!(
    !std::mem::needs_drop::<SymId>()
        && !std::mem::needs_drop::<SavedBindingValue>()
        && !std::mem::needs_drop::<Value>()
        && !std::mem::needs_drop::<neovm_edit::buffer::BufferId>()
        && !std::mem::needs_drop::<SavedBufferId>()
        && !std::mem::needs_drop::<ExcursionWindow>()
);

#[derive(Clone, Debug, Default)]
pub(crate) struct VmRootFrame {
    pub(crate) roots: LispArgVec,
}

impl VmRootFrame {
    #[doc(hidden)]
    pub fn new() -> Self {
        Self {
            roots: LispArgVec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PendingSafeFuncall {
    pub(crate) function: Value,
    pub(crate) args: LispArgVec,
}

#[cfg(any(test, feature = "test-support"))]
pub type LispArgVec = SmallVec<[Value; 8]>;
#[cfg(not(any(test, feature = "test-support")))]
pub(crate) type LispArgVec = SmallVec<[Value; 8]>;

// `BacktraceArgs::evaluated` stores a Vec index in its descriptor payload.
// Rust cannot allocate enough non-zero-sized entries for a valid index to
// exceed that payload, on either 32- or 64-bit targets.
const _: () =
    assert!(isize::MAX as usize / std::mem::size_of::<LispArgVec>() <= BacktraceArgs::PAYLOAD_MAX);

mod timer_timestamp;
#[doc(hidden)]
pub use timer_timestamp::GnuTimerTimestamp;

#[derive(Clone, Copy, Debug)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) enum NamedCallTarget {
    Obarray(Value),
    Subr(Value),
    Void,
}

/// Continuation after loading one hop of a named autoload.
///
/// GNU `funcall_general` never applies the value returned by
/// `autoload-do-load` blindly.  It retries resolution through the original
/// symbol, because the loaded file may have installed another autoload.  Keep
/// that distinction in the type system so an autoload form cannot accidentally
/// flow into ordinary function-value dispatch.
#[derive(Clone, Copy, Debug)]
enum NamedAutoloadCallStep {
    RetrySymbol { autoload_form: Value },
    DispatchFunction { function: Value },
    Void,
}

/// Epoch tag stored inside direct-mapped, non-rooting per-`Context` symbol
/// dispatch caches ([`NamedCallCache`], [`FormHeadCache`], and
/// [`crate::emacs_core::bytecode::vm::SymbolByteCodeCallCache`]).
///
/// Reserves `u64::MAX` as [`Self::EMPTY`]; live `Obarray::function_epoch`
/// values start at `0` and never reach `u64::MAX`, so an empty slot never
/// matches a live epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub(crate) struct CachedFunctionEpoch(u64);

impl CachedFunctionEpoch {
    pub(crate) const EMPTY: Self = Self(u64::MAX);

    #[inline(always)]
    pub(crate) fn from_live(epoch: u64) -> Self {
        debug_assert_ne!(
            epoch,
            Self::EMPTY.0,
            "live function_epoch must never equal CachedFunctionEpoch::EMPTY"
        );
        Self(epoch)
    }

    #[inline(always)]
    pub(crate) const fn matches_live(self, epoch: u64) -> bool {
        self.0 == epoch
    }

    #[cfg(any(test, feature = "test-support"))]
    #[inline(always)]
    pub(crate) const fn is_occupied(self) -> bool {
        self.0 != Self::EMPTY.0
    }

    #[cfg(any(test, feature = "test-support"))]
    #[inline(always)]
    pub(crate) const fn raw(self) -> u64 {
        self.0
    }
}

const _: () = assert!(NAMED_CALL_CACHE_CAPACITY.is_power_of_two());

#[derive(Clone, Copy, Debug)]
struct NamedCallSlot {
    function_epoch: CachedFunctionEpoch,
    symbol: SymId,
    target: NamedCallTarget,
}

impl NamedCallSlot {
    const EMPTY: Self = Self {
        function_epoch: CachedFunctionEpoch::EMPTY,
        symbol: neovm_value::intern::NIL_SYM_ID,
        target: NamedCallTarget::Void,
    };
}

/// Direct-mapped, epoch-validated per-`Context` cache mapping `SymId` to its
/// resolved [`NamedCallTarget`].
///
/// # Soundness Invariants (Non-Rooted Cache)
/// - **Epoch invariant:** A slot is valid ONLY while
///   `slot.function_epoch.matches_live(current_function_epoch) && slot.symbol == sym_id`.
///   Every `fset`, `defalias`, `fmakunbound`, `advice-add`, and toggle of
///   `internal--compiler-function-overrides` advances `function_epoch`,
///   invalidating all slots immediately. Entries are never written while
///   `internal--compiler-function-overrides` is active.
/// - **Non-moving GC & non-rooting invariant:** Entries are NEVER traced as
///   strong GC roots (matching [`FormHeadCache`] and
///   [`crate::emacs_core::bytecode::vm::SymbolByteCodeCallCache`]). While
///   `function_epoch` is unchanged and the symbol is reachable, its live
///   function cell in `Obarray` already roots any `NamedCallTarget::Obarray(val)`
///   in Neomacs's non-moving heap. Unreachable uninterned symbols are evicted by
///   `release_unreached_uninterned_symbols` before their `SymId` is reused.
/// - **No capacity freeze:** Direct-mapped slots always overwrite in O(1)
///   regardless of how many distinct symbols have been called in the session.
pub(crate) struct NamedCallCache {
    slots: Box<[NamedCallSlot; NAMED_CALL_CACHE_CAPACITY]>,
}

impl NamedCallCache {
    pub(crate) fn new() -> Self {
        // Heap-allocate via `Vec` to avoid placing a 128 KiB temporary array on
        // the stack in debug builds.
        let slots = vec![NamedCallSlot::EMPTY; NAMED_CALL_CACHE_CAPACITY]
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("vec length matches NAMED_CALL_CACHE_CAPACITY"));
        Self { slots }
    }

    #[inline(always)]
    const fn index(sym_id: SymId) -> usize {
        sym_id.to_raw() as usize & (NAMED_CALL_CACHE_CAPACITY - 1)
    }

    #[inline(always)]
    pub(crate) fn get(&self, sym_id: SymId, function_epoch: u64) -> Option<NamedCallTarget> {
        let slot = &self.slots[Self::index(sym_id)];
        if slot.function_epoch.matches_live(function_epoch) && slot.symbol == sym_id {
            Some(slot.target)
        } else {
            None
        }
    }

    #[inline(always)]
    pub(crate) fn insert(&mut self, sym_id: SymId, function_epoch: u64, target: NamedCallTarget) {
        self.slots[Self::index(sym_id)] = NamedCallSlot {
            function_epoch: CachedFunctionEpoch::from_live(function_epoch),
            symbol: sym_id,
            target,
        };
    }

    #[inline]
    pub(crate) fn evict(&mut self, sym_id: SymId) {
        let slot = &mut self.slots[Self::index(sym_id)];
        if slot.symbol == sym_id {
            *slot = NamedCallSlot::EMPTY;
        }
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.slots.fill(NamedCallSlot::EMPTY);
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn contains_key(&self, sym_id: SymId) -> bool {
        let slot = &self.slots[Self::index(sym_id)];
        slot.function_epoch.is_occupied() && slot.symbol == sym_id
    }

    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub(crate) fn get_slot_for_test(&self, sym_id: SymId) -> Option<(u64, NamedCallTarget)> {
        let slot = &self.slots[Self::index(sym_id)];
        if slot.function_epoch.is_occupied() && slot.symbol == sym_id {
            Some((slot.function_epoch.raw(), slot.target))
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct LexenvSpecialCacheEntry {
    lexenv_bits: usize,
    symbol: SymId,
    declared_special: bool,
}

struct LexenvSpecialCache {
    entries: [Cell<Option<LexenvSpecialCacheEntry>>; LEXENV_SPECIAL_CACHE_CAPACITY],
}

impl Default for LexenvSpecialCache {
    fn default() -> Self {
        Self {
            entries: std::array::from_fn(|_| Cell::new(None)),
        }
    }
}

impl LexenvSpecialCache {
    #[inline]
    #[doc(hidden)]
    pub fn slot(lexenv_bits: usize, sym_id: SymId) -> usize {
        let mixed =
            lexenv_bits.rotate_left(7) ^ (sym_id.to_raw() as usize).wrapping_mul(0x9E37_79B1);
        mixed & (LEXENV_SPECIAL_CACHE_CAPACITY - 1)
    }

    #[inline]
    #[doc(hidden)]
    pub fn find(&self, lexenv_bits: usize, sym_id: SymId) -> Option<bool> {
        let entry = self.entries[Self::slot(lexenv_bits, sym_id)].get()?;
        (entry.lexenv_bits == lexenv_bits && entry.symbol == sym_id)
            .then_some(entry.declared_special)
    }

    #[inline]
    #[doc(hidden)]
    pub fn push(&self, entry: LexenvSpecialCacheEntry) {
        let index = Self::slot(entry.lexenv_bits, entry.symbol);
        self.entries[index].set(Some(entry));
    }

    #[inline]
    #[doc(hidden)]
    pub fn clear(&self) {
        for entry in &self.entries {
            entry.set(None);
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct MacroPerfCounter {
    calls: u64,
    total_us: u64,
    max_us: u64,
}

impl MacroPerfCounter {
    #[doc(hidden)]
    pub fn note_duration(&mut self, duration: std::time::Duration) {
        let elapsed_us = duration.as_micros() as u64;
        self.calls = self.calls.saturating_add(1);
        self.total_us = self.total_us.saturating_add(elapsed_us);
        self.max_us = self.max_us.max(elapsed_us);
    }

    #[doc(hidden)]
    pub fn summary(&self, label: &str) -> Option<String> {
        if self.calls == 0 {
            return None;
        }
        let avg_us = self.total_us / self.calls.max(1);
        Some(format!(
            "{label}=count:{} total:{:.2}ms avg:{:.3}ms max:{:.3}ms",
            self.calls,
            self.total_us as f64 / 1000.0,
            avg_us as f64 / 1000.0,
            self.max_us as f64 / 1000.0
        ))
    }
}

#[derive(Clone, Debug, Default)]
struct MacroPerfStats {
    scope_enter: MacroPerfCounter,
    scope_exit: MacroPerfCounter,
    macro_apply: MacroPerfCounter,
    expand_macro: MacroPerfCounter,
    eager_step1: MacroPerfCounter,
    eager_step3: MacroPerfCounter,
    eager_step4: MacroPerfCounter,
}

fn value_from_symbol_id(sym_id: SymId) -> Value {
    if is_canonical_id(sym_id) {
        if sym_id == nil_symbol() {
            return Value::NIL;
        }
        if sym_id == t_symbol() {
            return Value::T;
        }
        if is_keyword_id(sym_id) {
            return Value::from_kw_id(sym_id);
        }
    }
    Value::from_sym_id(sym_id)
}

fn hidden_internal_interpreter_environment_symbol() -> SymId {
    static HIDDEN_SYMBOL: OnceLock<SymId> = OnceLock::new();
    *HIDDEN_SYMBOL.get_or_init(|| make_uninterned_symbol("internal-interpreter-environment"))
}

fn hidden_load_read_stream_token() -> LoadReadStreamToken {
    static HIDDEN_SYMBOL: OnceLock<LoadReadStreamToken> = OnceLock::new();
    *HIDDEN_SYMBOL.get_or_init(|| LoadReadStreamToken(make_uninterned_symbol("get-file-char")))
}

fn default_directory_symbol() -> SymId {
    static SYMBOL: OnceLock<SymId> = OnceLock::new();
    *SYMBOL.get_or_init(|| intern("default-directory"))
}

fn lexical_binding_symbol() -> SymId {
    static SYMBOL: OnceLock<SymId> = OnceLock::new();
    *SYMBOL.get_or_init(|| intern("lexical-binding"))
}

fn nil_symbol() -> SymId {
    static SYMBOL: OnceLock<SymId> = OnceLock::new();
    *SYMBOL.get_or_init(|| intern("nil"))
}

fn t_symbol() -> SymId {
    static SYMBOL: OnceLock<SymId> = OnceLock::new();
    *SYMBOL.get_or_init(|| intern("t"))
}

fn buffer_undo_list_symbol() -> SymId {
    static SYMBOL: OnceLock<SymId> = OnceLock::new();
    *SYMBOL.get_or_init(|| intern("buffer-undo-list"))
}

#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn macroexp_dynvars_symbol() -> SymId {
    static SYMBOL: OnceLock<SymId> = OnceLock::new();
    *SYMBOL.get_or_init(|| intern("macroexp--dynvars"))
}

macro_rules! cached_symbol_id {
    ($fn_name:ident, $name:literal) => {
        #[inline(always)]
        fn $fn_name() -> SymId {
            static SYMBOL: OnceLock<SymId> = OnceLock::new();
            if let Some(id) = SYMBOL.get() {
                *id
            } else {
                *SYMBOL.get_or_init(|| intern($name))
            }
        }
    };
}

cached_symbol_id!(quote_symbol, "quote");
cached_symbol_id!(function_symbol, "function");
cached_symbol_id!(let_symbol, "let");
cached_symbol_id!(let_star_symbol, "let*");
cached_symbol_id!(setq_symbol, "setq");
cached_symbol_id!(if_symbol, "if");
cached_symbol_id!(while_symbol, "while");
cached_symbol_id!(prog1_symbol, "prog1");
cached_symbol_id!(defvar_symbol, "defvar");
cached_symbol_id!(defconst_symbol, "defconst");
cached_symbol_id!(catch_symbol, "catch");
cached_symbol_id!(unwind_protect_symbol, "unwind-protect");
cached_symbol_id!(condition_case_symbol, "condition-case");
cached_symbol_id!(interactive_symbol_id, "interactive");
cached_symbol_id!(lambda_symbol, "lambda");
cached_symbol_id!(closure_symbol, "closure");
cached_symbol_id!(declare_symbol, "declare");
cached_symbol_id!(macro_symbol, "macro");
cached_symbol_id!(max_lisp_eval_depth_symbol, "max-lisp-eval-depth");
// Symbol identity is global and immutable; values remain owned by each Context.
cached_symbol_id!(lisp_eval_depth_reserve_symbol, "lisp-eval-depth-reserve");
cached_symbol_id!(frame_alpha_lower_limit_symbol, "frame-alpha-lower-limit");
cached_symbol_id!(ns_confirm_quit_symbol, "ns-confirm-quit");
cached_symbol_id!(byte_code_literal_symbol, "byte-code-literal");
cached_symbol_id!(input_decode_map_symbol, "input-decode-map");
cached_symbol_id!(local_function_key_map_symbol, "local-function-key-map");
cached_symbol_id!(post_gc_hook_symbol, "post-gc-hook");
cached_symbol_id!(echo_area_clear_hook_symbol, "echo-area-clear-hook");
cached_symbol_id!(gc_elapsed_symbol, "gc-elapsed");
cached_symbol_id!(gcs_done_symbol, "gcs-done");
cached_symbol_id!(error_symbol, "error");
cached_symbol_id!(quit_symbol, "quit");
cached_symbol_id!(invalid_function_symbol, "invalid-function");
cached_symbol_id!(error_conditions_symbol, "error-conditions");
// Signal dispatch reads these on every signal (GNU reads the C variables).
cached_symbol_id!(signal_hook_function_symbol, "signal-hook-function");
cached_symbol_id!(inhibit_debugger_symbol, "inhibit-debugger");
cached_symbol_id!(debug_on_signal_symbol, "debug-on-signal");
cached_symbol_id!(debug_on_error_symbol, "debug-on-error");
cached_symbol_id!(debug_on_quit_symbol, "debug-on-quit");
cached_symbol_id!(debug_ignored_errors_symbol, "debug-ignored-errors");

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn is_lambda_like_symbol_id(id: SymId) -> bool {
    id == lambda_symbol() || id == closure_symbol()
}

fn cons_head_symbol_id(value: &Value, mode: neovm_value::tagged::SymbolMode) -> Option<SymId> {
    value
        .is_cons()
        .then(|| value.cons_car())
        .and_then(|head| head.as_symbol_id(mode))
}

struct CoreEvalSymbols {
    internal_interpreter_environment_symbol: SymId,
    load_read_stream_token: LoadReadStreamToken,
    compiler_function_overrides_symbol: SymId,
    quit_flag_symbol: SymId,
    inhibit_quit_symbol: SymId,
    throw_on_input_symbol: SymId,
    kill_emacs_symbol: SymId,
    noninteractive_symbol: SymId,
    symbols_with_pos_enabled_symbol: SymId,
    print_symbols_bare_symbol: SymId,
    runtime_projection_mask: Box<[u64]>,
}

fn install_core_eval_symbols(obarray: &mut Obarray, reset_runtime_values: bool) -> CoreEvalSymbols {
    // The evaluation environment lives on the process-interned HIDDEN symbol
    // below; the spelling must not be an obarray member. GNU creates
    // `Qinternal_interpreter_environment` in `syms_of_eval` and immediately
    // `Funintern`s it (`src/eval.c:4597`), so `(intern-soft
    // "internal-interpreter-environment")` is nil at startup. This used to
    // call `obarray.intern(...)` here and re-expose it.
    let internal_interpreter_environment_symbol = hidden_internal_interpreter_environment_symbol();
    obarray.seed_value_id(internal_interpreter_environment_symbol, Value::NIL);
    obarray.make_special_id(internal_interpreter_environment_symbol);
    let load_read_stream_token = hidden_load_read_stream_token();

    let compiler_function_overrides_symbol = internal_compiler_function_overrides_sym();

    let quit_flag_symbol = intern("quit-flag");
    if reset_runtime_values {
        obarray.seed_value_id(quit_flag_symbol, Value::NIL);
    }
    obarray.make_special_id(quit_flag_symbol);

    let inhibit_quit_symbol = intern("inhibit-quit");
    if reset_runtime_values {
        obarray.seed_value_id(inhibit_quit_symbol, Value::NIL);
    }
    obarray.make_special_id(inhibit_quit_symbol);

    let throw_on_input_symbol = intern("throw-on-input");
    if reset_runtime_values {
        obarray.seed_value_id(throw_on_input_symbol, Value::NIL);
    }
    obarray.make_special_id(throw_on_input_symbol);

    let kill_emacs_symbol = intern("kill-emacs");
    let noninteractive_symbol = intern("noninteractive");
    let symbols_with_pos_enabled_symbol = intern("symbols-with-pos-enabled");
    let print_symbols_bare_symbol = intern("print-symbols-bare");

    // Every symbol whose value cell this `Context` mirrors: the bind/unbind
    // fast tiers refuse them on `SymbolFlags::runtime_projected`, so a `let`
    // of one still republishes the cached copy (and `buffer-undo-list` still
    // reaches its shared undo state). A dump image decomposes the flags byte
    // into named fields and does not carry this bit, so it is re-armed here,
    // on both the fresh and the image construction paths.
    for projected in [
        quit_flag_symbol,
        inhibit_quit_symbol,
        throw_on_input_symbol,
        compiler_function_overrides_symbol,
        noninteractive_symbol,
        symbols_with_pos_enabled_symbol,
        print_symbols_bare_symbol,
        max_lisp_eval_depth_symbol(),
        buffer_undo_list_symbol(),
        frame_alpha_lower_limit_symbol(),
        ns_confirm_quit_symbol(),
    ] {
        obarray.mark_runtime_projected_id(projected);
    }
    // Every layout/display-invalidating variable (`WindowLayoutVariable`):
    // armed on its dedicated `display_affecting` byte inside the 32-bit
    // `SYMCELL_INLINE_WRITE_MASK` write window, so fast bind/unbind/write
    // tiers refuse them with zero extra instructions for non-display
    // variables while keeping `SymbolFlags::runtime_projected` (and parallel
    // symbol admission's `host_projected` check) completely unchanged.
    for var in neovm_value::display_vocab::WindowLayoutVariable::display_invalidating_vars() {
        obarray.mark_display_affecting_id(var.sym_id());
    }

    let runtime_projection_mask = runtime_projection::runtime_projection_mask_for(&[
        quit_flag_symbol,
        inhibit_quit_symbol,
        throw_on_input_symbol,
        compiler_function_overrides_symbol,
        noninteractive_symbol,
        symbols_with_pos_enabled_symbol,
        print_symbols_bare_symbol,
    ]);

    CoreEvalSymbols {
        runtime_projection_mask,
        internal_interpreter_environment_symbol,
        load_read_stream_token,
        compiler_function_overrides_symbol,
        quit_flag_symbol,
        inhibit_quit_symbol,
        throw_on_input_symbol,
        kill_emacs_symbol,
        noninteractive_symbol,
        symbols_with_pos_enabled_symbol,
        print_symbols_bare_symbol,
    }
}

/// The name `(let ((SYM VALUE)) ...)` must report as `(setting-constant SYM)`,
/// or `None` when the binding is one GNU performs.
///
/// GNU's `let`/`let*` have no constant check of their own: `Flet`/`Flet_star`
/// just `specbind`, and the refusal comes from `do_specbind`
/// (`src/eval.c:3597-3604`) handing a trapped-write symbol to `set_internal`,
/// whose `SYMBOL_NOWRITE` arm (`src/data.c:1687-1697`) lets a KEYWORD be
/// re-bound to the value it already has.  `(let ((:text :text)) ...)` is
/// therefore legal in GNU while `(let ((:text 5)) ...)` is not — and dash's
/// `-let` plist destructuring emits exactly the legal shape, binding `:text`
/// to the `:text` it just popped off the plist.
fn let_constant_error_name(obarray: &Obarray, sym_id: SymId, value: Value) -> Option<String> {
    match obarray.classify_constant_write(sym_id, value) {
        ConstantWrite::Writable | ConstantWrite::KeywordSelfAssign => None,
        ConstantWrite::Refused => Some(resolve_sym(sym_id).to_owned()),
    }
}

pub(crate) fn sync_features_variable_in_state(vars: &mut VariableStore<'_>, features: &[SymId]) {
    let values: Vec<Value> = features.iter().map(|id| Value::from_sym_id(*id)).collect();
    vars.store_by_name("features", Value::list(values));
}

pub(crate) fn refresh_features_from_variable_in_state(
    vars: VariableView<'_>,
    features: &mut Vec<SymId>,
    mode: neovm_value::tagged::SymbolMode,
) {
    let current = vars
        .value_by_name_without_buffer(BufferlessAccess::ProcessOrFrameGlobal, "features")
        .unwrap_or(Value::NIL);
    let mut parsed = Vec::new();
    if let Some(items) = list_to_vec(&current) {
        for item in items {
            if let Some(id) = item.as_symbol_id(mode) {
                parsed.push(id);
            }
        }
    }
    *features = parsed;
}

pub(crate) fn feature_present_in_state(
    vars: VariableView<'_>,
    features: &mut Vec<SymId>,
    name: &str,
    mode: neovm_value::tagged::SymbolMode,
) -> bool {
    refresh_features_from_variable_in_state(vars, features, mode);
    let id = intern(name);
    features.contains(&id)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn add_feature_in_state(
    vars: &mut VariableStore<'_>,
    features: &mut Vec<SymId>,
    name: &str,
    mode: neovm_value::tagged::SymbolMode,
) {
    refresh_features_from_variable_in_state(vars.view(), features, mode);
    let id = intern(name);
    add_feature_id_in_state(vars, features, id, mode);
}

pub(crate) fn add_feature_id_in_state(
    vars: &mut VariableStore<'_>,
    features: &mut Vec<SymId>,
    id: SymId,
    mode: neovm_value::tagged::SymbolMode,
) {
    refresh_features_from_variable_in_state(vars.view(), features, mode);
    if features.contains(&id) {
        return;
    }
    let current = vars
        .view()
        .value_by_name_without_buffer(BufferlessAccess::ProcessOrFrameGlobal, "features")
        .unwrap_or(Value::NIL);
    // Emacs pushes newly-provided features at the front.
    features.insert(0, id);
    vars.store_by_name("features", Value::cons(Value::from_sym_id(id), current));
}

pub(crate) fn remove_feature_in_state(
    vars: &mut VariableStore<'_>,
    features: &mut Vec<SymId>,
    name: &str,
    mode: neovm_value::tagged::SymbolMode,
) {
    refresh_features_from_variable_in_state(vars.view(), features, mode);
    let id = intern(name);
    features.retain(|feature| *feature != id);
    sync_features_variable_in_state(vars, features);
}

pub(crate) fn provide_value_in_state(
    vars: &mut VariableStore<'_>,
    features: &mut Vec<SymId>,
    feature: Value,
    subfeatures: Option<Value>,
    mode: neovm_value::tagged::SymbolMode,
) -> EvalResult {
    // Use symbol_id to transparently handle symbol-with-pos wrappers.
    let sym_id = super::builtins::symbols::symbol_id(&feature, mode).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), feature],
        )
    })?;
    if let Some(value) = subfeatures {
        if neovm_value::value::list_to_vec(&value).is_none() {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("listp"), value],
            ));
        }
        if value.is_nil() {
            add_feature_value_in_state(vars, features, sym_id, feature, mode);
            return Ok(feature);
        }
        vars.obarray()
            .put_property_id(sym_id, intern("subfeatures"), value)?;
    }
    add_feature_value_in_state(vars, features, sym_id, feature, mode);
    Ok(feature)
}

// GNU Fprovide stores the original symbol object after EQ membership checking.
fn add_feature_value_in_state(
    vars: &mut VariableStore<'_>,
    features: &mut Vec<SymId>,
    id: SymId,
    original: Value,
    mode: neovm_value::tagged::SymbolMode,
) {
    refresh_features_from_variable_in_state(vars.view(), features, mode);
    if !features.contains(&id) {
        features.insert(0, id);
        let current = vars
            .view()
            .value_by_name_without_buffer(BufferlessAccess::ProcessOrFrameGlobal, "features")
            .unwrap_or(Value::NIL);
        vars.store_by_name("features", Value::cons(original, current));
    }
}

/// Limit for stored recent input events to match GNU Emacs: 300 entries.
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) const RECENT_INPUT_EVENT_LIMIT: usize = 300;

#[derive(Clone, Copy)]
struct ScratchGcRoot {
    value: Value,
    heap_identity: usize,
}

impl ScratchGcRoot {
    #[doc(hidden)]
    pub fn new(value: Value, heap_identity: usize) -> Self {
        Self {
            value,
            heap_identity,
        }
    }
}

thread_local! {
    // Scratch scopes can span switches between evaluators on one thread.
    // Keep slot indices stable, but never seed a root into another heap or
    // read its object after the heap that supplied it has been dropped.
    static SCRATCH_GC_ROOTS: RefCell<Vec<ScratchGcRoot>> = const { RefCell::new(Vec::new()) };
}

#[inline]
pub fn save_scratch_gc_roots() -> usize {
    // SAFETY: a `borrow_mut` of the roots never outlives the call taking it.
    SCRATCH_GC_ROOTS.with(|scratch| unsafe { (*scratch.as_ptr()).len() })
}

pub fn push_scratch_gc_root(value: Value) {
    let heap_identity = neovm_value::tagged::gc::current_tagged_heap_identity().unwrap_or(0);
    SCRATCH_GC_ROOTS.with(|scratch| {
        scratch
            .borrow_mut()
            .push(ScratchGcRoot::new(value, heap_identity));
    });
}

/// Root every value in `values` with ONE thread-local access (a list
/// builder rooted its elements one push each: ~30 Ir per element).
pub fn push_scratch_gc_roots(values: &[Value]) {
    let heap_identity = neovm_value::tagged::gc::current_tagged_heap_identity().unwrap_or(0);
    SCRATCH_GC_ROOTS.with(|scratch| {
        scratch.borrow_mut().extend(
            values
                .iter()
                .map(|value| ScratchGcRoot::new(*value, heap_identity)),
        );
    });
}

/// Push one root slot and return its index; `set_scratch_gc_root` re-points
/// it in place so an accumulator can stay rooted across a build loop without
/// a push per step.
pub fn push_scratch_gc_root_slot(value: Value) -> usize {
    let heap_identity = neovm_value::tagged::gc::current_tagged_heap_identity().unwrap_or(0);
    SCRATCH_GC_ROOTS.with(|scratch| {
        let mut scratch = scratch.borrow_mut();
        scratch.push(ScratchGcRoot::new(value, heap_identity));
        scratch.len() - 1
    })
}

pub fn set_scratch_gc_root(slot: usize, value: Value) {
    let heap_identity = neovm_value::tagged::gc::current_tagged_heap_identity().unwrap_or(0);
    SCRATCH_GC_ROOTS
        .with(|scratch| scratch.borrow_mut()[slot] = ScratchGcRoot::new(value, heap_identity));
}

pub fn restore_scratch_gc_roots(saved_len: usize) {
    SCRATCH_GC_ROOTS.with(|scratch| scratch.borrow_mut().truncate(saved_len));
}

/// Initial frame background in 8-bit sRGB + alpha for native window
/// configuration before first paint (preserves `Eq` on [`GuiFrameHostRequest`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InitialFrameBackground {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub alpha: u8,
}

impl InitialFrameBackground {
    pub fn from_frame(frame: &crate::emacs_core::eval::data::window_state::Frame) -> Option<Self> {
        let color = frame
            .known_parameter(neovm_value::display_vocab::FrameParam::BackgroundColor)
            .and_then(|value| crate::emacs_core::eval::data::face::parse_color_value(&value))?;
        let active_frame_alpha = if frame.frame_alpha[0] >= 0.0 {
            frame.frame_alpha[0].clamp(0.0, 1.0)
        } else {
            1.0
        };
        let effective_alpha =
            (frame.background_alpha.clamp(0.0, 1.0) * active_frame_alpha).clamp(0.0, 1.0);
        let alpha = (effective_alpha * 255.0).round() as u8;
        Some(Self {
            r: color.r,
            g: color.g,
            b: color.b,
            alpha,
        })
    }

    pub const fn to_rgba_bytes(self) -> [u8; 4] {
        [self.r, self.g, self.b, self.alpha]
    }

    pub const fn from_rgba_bytes([r, g, b, alpha]: [u8; 4]) -> Self {
        Self { r, g, b, alpha }
    }

    pub fn to_linear_color(self) -> neomacs_display_protocol::Color {
        let mut color = neomacs_display_protocol::Color::from_pixel(
            ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32),
        );
        color.a = self.alpha as f32 / 255.0;
        color
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuiFrameHostRequest {
    pub frame_id: neovm_value::display_vocab::FrameId,
    pub resize_request_id: Option<neovm_value::display_vocab::GuiResizeRequestId>,
    pub width: u32,
    pub height: u32,
    pub title: neovm_value::heap_types::LispString,
    pub geometry_hints: neovm_edit::emacs_core::display_metrics::GuiFrameGeometryHints,
    pub visibility: neovm_value::display_vocab::FrameVisibility,
    pub decorated: bool,
    pub fullscreen: Option<FrameFullscreen>,
    /// Captured `ns-use-native-fullscreen` preference for this realization so
    /// the fullscreen request cannot race with an older frame or nested Lisp
    /// minibuffer creation.
    pub fullscreen_style: neomacs_display_protocol::NsFullscreenStyle,
    /// GNU's `x-no-window-manager`: create a new top-level window
    /// override-redirect so a window manager never adopts Emacs's own frames
    /// (notably EXWM, which otherwise tiles its floating frames as clients).
    /// Ignored by resize requests.
    pub override_redirect: bool,
    /// Initial frame background color + alpha when known at creation/finalization
    /// time so native windows can paint an opaque background before first GPU
    /// presentation. `None` on resize-only requests.
    pub background: Option<InitialFrameBackground>,
}

impl GuiFrameHostRequest {
    /// Snapshot final frame parameters without transferring evaluator-owned
    /// values to the native thread. Callers retain their creation guards.
    pub fn for_frame(
        frame: &crate::emacs_core::eval::data::window_state::Frame,
        grid: crate::emacs_core::eval::data::window_state::ResizeGrid,
    ) -> Self {
        Self {
            frame_id: frame.id,
            resize_request_id: None,
            width: frame.width,
            height: frame.height,
            title: frame.host_title_lisp_string(),
            geometry_hints: frame.gui_geometry_hints(grid),
            visibility: frame.visibility,
            decorated: frame
                .known_parameter(neovm_value::display_vocab::FrameParam::Undecorated)
                .is_none_or(|value| value.is_nil()),
            fullscreen: frame
                .known_parameter(neovm_value::display_vocab::FrameParam::Fullscreen)
                .and_then(|value| FrameFullscreen::from_symbol_value(&value)),
            fullscreen_style: neomacs_display_protocol::NsFullscreenStyle::Native,
            // Override-redirect is a creation-time X property already applied
            // when the window was created; finalizing a live frame does not
            // recreate the native window.
            override_redirect: false,
            background: InitialFrameBackground::from_frame(frame),
        }
    }

    #[must_use]
    pub const fn with_fullscreen_style(
        mut self,
        fullscreen_style: neomacs_display_protocol::NsFullscreenStyle,
    ) -> Self {
        self.fullscreen_style = fullscreen_style;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuiFrameHostSize {
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontSpecResolveRequest {
    pub selection: FontSpecSelection,
    pub frame_id: neovm_value::display_vocab::FrameId,
    /// GNU `:type` (`FONT_TYPE_INDEX`). Compared by symbol identity, including
    /// uninterned symbols (`src/font.c:2834, 2903`).
    pub driver: Option<SymId>,
    pub foundry: Option<neovm_value::heap_types::LispString>,
    pub family: Option<neovm_value::heap_types::LispString>,
    pub registry: Option<neovm_value::heap_types::LispString>,
    pub file: Option<neovm_value::heap_types::LispString>,
    pub postscript_name: Option<neovm_value::heap_types::LispString>,
    pub lang: Option<neovm_value::heap_types::LispString>,
    pub weight: Option<FontWeight>,
    pub slant: Option<FontSlant>,
    pub width: Option<FontWidth>,
    /// GNU `:otf` requirement. Font matching rejects a font whose
    /// GSUB/GPOS capability does not satisfy it (`src/font.c:2521-2533`).
    pub otf: Option<crate::emacs_core::eval::data::fontset_state::StoredOtfSpec>,
    /// GNU `:script` requirement with its `script-representative-chars` entry
    /// captured when the listing query is constructed (`src/ftfont.c:785-799`,
    /// `src/macfont.m:2058-2096`, `src/w32font.c`).
    pub script: Option<crate::emacs_core::eval::data::fontset_state::StoredFontScript>,
}

/// Listing constraints which must not alter the driver's single-font match
/// and opening operations. An absent size leaves scalable entities unsized.
#[derive(Clone, Debug, PartialEq)]
pub struct FontSpecListQuery {
    pub specification: FontSpecResolveRequest,
    pub foundry: Option<neovm_value::heap_types::LispString>,
    pub adstyle: Option<neovm_value::heap_types::LispString>,
    pub spacing: Option<i32>,
    pub size: Option<FontOpeningSize>,
    pub dpi: Option<u32>,
    pub average_width: Option<i32>,
}

/// An enumerated entity retains its catalog size rather than opening a font
/// at the selected frame's size. GNU uses zero for scalable entities.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedFontEntity {
    pub font: ResolvedFontSpecMatch,
    pub average_width: Option<i32>,
}

/// Font listing preserves failures from the native backend and the caller's
/// Lisp acceptance policy without changing the original Lisp condition.
#[derive(Debug)]
pub enum FontListError {
    Backend(String),
    Filter(Flow),
}

/// Synchronous acceptance over metadata, before retaining a native handle.
/// The callback must not reenter the display host.
pub type FontListFilter<'a> = dyn FnMut(&ListedFontEntity) -> Result<bool, Flow> + 'a;

/// GNU separates entity listing/selection from the font driver's `match`
/// operation. A driver match is authoritative, not another style-filtered
/// list (notably, ftfont_match deliberately omits Fontconfig style fields).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FontSpecSelection {
    #[default]
    Enumerate,
    DriverMatch,
    /// Open a parsed specification: prefer listed entities first, then try
    /// the driver matcher if the explicit specification has no candidates.
    OpenBySpec,
}

/// One exact opened font shared by layout, frame geometry, and Lisp font
/// objects.  The protocol realization is the canonical identity: in
/// particular, native selectors and variable coordinates must survive this
/// boundary instead of being flattened to a file plus collection index.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedOpenedFont {
    pub resolved: neomacs_display_protocol::font::ResolvedFont,
    pub foundry: Option<neovm_value::heap_types::LispString>,
    /// Emacs selector slant, which retains reverse slants that the render
    /// protocol intentionally normalizes to its three rasterizer slants.
    pub slant: FontSlant,
    /// Metrics captured from the exact opened font at realization time.
    pub metrics: FontPxProbeResult,
    /// Capability captured with the opened object; `query-font` must not
    /// reopen a file or depend on the currently selected frame. Shared via
    /// `Arc` because parsed OpenType tables are immutable per file identity
    /// and hot font lookups clone or discard `ResolvedOpenedFont` frequently.
    pub capability: Option<std::sync::Arc<FontOtfCapability>>,
}

impl ResolvedOpenedFont {
    pub fn weight(&self) -> FontWeight {
        FontWeight::from_css_weight(self.resolved.weight)
    }

    pub fn width(&self) -> FontWidth {
        match self.resolved.width {
            1 => FontWidth::UltraCondensed,
            2 => FontWidth::ExtraCondensed,
            3 => FontWidth::Condensed,
            4 => FontWidth::SemiCondensed,
            6 => FontWidth::SemiExpanded,
            7 => FontWidth::Expanded,
            8 => FontWidth::ExtraExpanded,
            9 => FontWidth::UltraExpanded,
            _ => FontWidth::Normal,
        }
    }

    /// Frame geometry comes from the same exact opened metrics as
    /// `query-font`; it must never run a second family-based selection.
    pub fn font_size_px(&self) -> f32 {
        self.metrics.pixel_size.max(1) as f32
    }

    pub fn char_width(&self) -> f32 {
        self.metrics.average_width.max(1) as f32
    }

    pub fn line_height(&self) -> f32 {
        self.metrics.height.max(1) as f32
    }
}

#[cfg(any(test, feature = "test-support"))]
#[allow(clippy::too_many_arguments)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn test_resolved_opened_font(
    family: &str,
    foundry: Option<&str>,
    file: Option<&str>,
    weight: FontWeight,
    slant: FontSlant,
    width: FontWidth,
    postscript_name: Option<&str>,
    metrics: FontPxProbeResult,
    capability: Option<FontOtfCapability>,
) -> ResolvedOpenedFont {
    use neomacs_display_protocol::font::{
        FontBackendKind, FontFileAsset, FontMemoryAsset, FontOutlineAsset, FontReplay,
        FontSlantKind, ResolvedFont, ResolvedFontId, ResolvedFontIdentity,
    };
    use std::sync::Arc;

    let identity = match file {
        Some(file) => ResolvedFontIdentity::from_file(file, 0, postscript_name.map(str::to_owned)),
        None => ResolvedFontIdentity::from_memory(
            FontBackendKind::Fontconfig,
            format!("test:{family}"),
            0,
            postscript_name.map(str::to_owned),
        ),
    };
    let replay = match file {
        Some(file) => FontReplay::Swash {
            asset: FontOutlineAsset::File(
                FontFileAsset::new(file, 0).expect("non-empty test font path"),
            ),
        },
        None => FontReplay::Swash {
            asset: FontOutlineAsset::Memory(
                FontMemoryAsset::new(format!("test:{family}"), Arc::new(vec![0, 1, 0, 0]), 0)
                    .expect("non-empty test memory font"),
            ),
        },
    };
    let slant_kind = match slant {
        FontSlant::Normal => FontSlantKind::Normal,
        FontSlant::Italic | FontSlant::ReverseItalic => FontSlantKind::Italic,
        FontSlant::Oblique | FontSlant::ReverseOblique => FontSlantKind::Oblique,
    };
    let width_class = match width {
        FontWidth::UltraCondensed => 1,
        FontWidth::ExtraCondensed => 2,
        FontWidth::Condensed => 3,
        FontWidth::SemiCondensed => 4,
        FontWidth::Normal => 5,
        FontWidth::SemiExpanded => 6,
        FontWidth::Expanded => 7,
        FontWidth::ExtraExpanded => 8,
        FontWidth::UltraExpanded => 9,
    };
    ResolvedOpenedFont {
        resolved: ResolvedFont {
            id: ResolvedFontId(0),
            identity,
            replay,
            family: family.to_owned(),
            full_name: None,
            postscript_name: postscript_name.map(str::to_owned),
            weight: weight.css_weight(),
            slant: slant_kind,
            width: width_class,
            pixel_size: metrics.pixel_size as f32,
            ascent_px: metrics.ascent as f32,
            descent_px: metrics.descent as f32,
            space_advance_px: metrics.space_width as f32,
            glyph_advance: Default::default(),
            spacing: None,
            raster_policy: neomacs_display_protocol::FaceRasterPolicy::Unmatched,
        },
        foundry: foundry.map(neovm_value::heap_types::LispString::from_utf8),
        slant,
        metrics,
        capability: capability.map(Arc::new),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedFontMatch {
    pub font: ResolvedOpenedFont,
    /// Glyph code (font-driver glyph index) from this exact realization — GNU
    /// `font->driver->encode_char`, the cdr of `internal-char-font`.
    pub glyph_code: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedFrameFont {
    pub font: ResolvedOpenedFont,
    /// GNU Lisp face height in 1/10 pt for this realized font.
    ///
    /// GNU `set_lface_from_font` stores
    /// `PIXEL_TO_POINT(font->pixel_size * 10, FRAME_RES(f))` in
    /// `LFACE_HEIGHT_INDEX`; keep the point-height value beside the pixel
    /// metrics so core code never has to guess a frame DPI from pixels.
    pub height_tenths: i32,
}

impl ResolvedFrameFont {
    /// Compare the stable font characteristics that determine a realized
    /// Lisp face, deliberately excluding transient host handles and metrics.
    ///
    /// Native materializers may return a fresh `ResolvedFontId` for the same
    /// opened font. GNU's face-support predicate compares realized font
    /// properties, so handle allocation must not turn fallback to the default
    /// font into an apparent successful selection.
    #[doc(hidden)]
    pub fn same_face_selection_as(&self, other: &Self) -> bool {
        self.font.resolved.identity == other.font.resolved.identity
            && self.font.weight() == other.font.weight()
            && self.font.slant == other.font.slant
            && self.font.width() == other.font.width()
            && self.height_tenths == other.height_tenths
    }
}

/// GNU `FONT_SIZE_INDEX` of a font entity a driver lists: 0 for a scalable
/// face, the strike's pixel size for a fixed one (`src/ftfont.c:269-274`,
/// `src/w32font.c:1268-1272`, `src/macfont.m:933-937`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntityPixelSize {
    Scalable,
    Fixed(std::num::NonZeroU32),
}

impl EntityPixelSize {
    /// The entity's Lisp-visible `:size`.
    pub fn lisp_value(self) -> i64 {
        match self {
            Self::Scalable => 0,
            Self::Fixed(pixels) => i64::from(pixels.get()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedFontSpecMatch {
    /// Exact host selection, retained independently of public font properties.
    pub coverage_handle: Option<neovm_value::display_vocab::FontEntityHandle>,
    /// GNU `FONT_TYPE_INDEX` driver symbol for the owning platform backend.
    pub driver: Option<SymId>,
    pub family: neovm_value::heap_types::LispString,
    pub foundry: Option<neovm_value::heap_types::LispString>,
    pub registry: Option<neovm_value::heap_types::LispString>,
    pub file: Option<neovm_value::heap_types::LispString>,
    pub weight: Option<FontWeight>,
    pub slant: Option<FontSlant>,
    pub width: Option<FontWidth>,
    pub spacing: Option<i32>,
    pub postscript_name: Option<neovm_value::heap_types::LispString>,
    /// `None` while discovery has not classified the face as scalable or
    /// fixed; the entity then carries no `:size`.
    pub size: Option<EntityPixelSize>,
}

/// Metrics of a font file probed at an exact pixel size, following GNU
/// `font_open_entity` + `ftcrfont_open` semantics (the values `font-info`
/// reports for a font entity). Produced by the layout engine's FreeType
/// probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FontPxProbeResult {
    pub pixel_size: u32,
    pub height: i32,
    pub ascent: i32,
    pub descent: i32,
    pub max_width: i32,
    pub space_width: i32,
    pub average_width: i32,
}

/// Request to open a platform font entity for the metrics reported by
/// `font-info`.
///
/// A native entity is not necessarily file-backed: CoreText can identify an
/// exact face by PostScript name and provide its metrics without exposing a
/// path that a portable parser can reopen.
#[derive(Clone, Debug, PartialEq)]
pub struct FontEntityMetricsRequest {
    pub frame_id: neovm_value::display_vocab::FrameId,
    pub handle: Option<neovm_value::display_vocab::FontEntityHandle>,
    pub family: Option<neovm_value::heap_types::LispString>,
    pub registry: Option<neovm_value::heap_types::LispString>,
    pub file: Option<neovm_value::heap_types::LispString>,
    pub postscript_name: Option<neovm_value::heap_types::LispString>,
    pub weight: Option<FontWeight>,
    pub slant: Option<FontSlant>,
    pub width: Option<FontWidth>,
    pub size: FontOpeningSize,
}

/// Complete native answer for `font-info` on a font entity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedFontEntityMetrics {
    /// The strike the host opened and measured.
    pub metrics: FontPxProbeResult,
    /// GNU `font->pixel_size`, which `font-info` reports and names.
    pub driver_pixel_size: DriverPixelSize,
    pub file: Option<neovm_value::heap_types::LispString>,
    pub capability: Option<std::sync::Arc<FontOtfCapability>>,
}

/// Request to open one exact font entity for `open-font`.
///
/// The entity handle is the catalog identity `find-font`/`list-fonts`
/// published; opening it must reuse that exact face rather than re-resolve
/// the visible properties (a family can hold several selectable faces).
#[derive(Clone, Debug, PartialEq)]
pub struct FontOpenEntityRequest {
    pub frame_id: neovm_value::display_vocab::FrameId,
    pub handle: Option<neovm_value::display_vocab::FontEntityHandle>,
    pub size: FontOpeningSize,
    /// GNU's `font_open_entity` `pixel_size` argument as Lisp observes it in
    /// the font object's `:size`. `None` lets the host substitute the pixel
    /// size it actually opened (used for point sizes).
    pub reported_size: Option<i64>,
}

/// What `open_font_entity` opened (S3b.1 class 1b-v): the exact opened font,
/// the `:size` operand GNU stores in the object, and the entity's spacing.
/// The calling Lisp thread builds the font object from it in its own heap.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenedFontEntity {
    pub font: ResolvedOpenedFont,
    /// GNU `font->pixel_size`, which `query-font` and the object's name
    /// report; `font` holds the strike the host actually opened.
    pub driver_pixel_size: DriverPixelSize,
    pub reported_size: i64,
    pub spacing: Option<i32>,
}

pub use neomacs_display_protocol::font::{FontOtfCapability, OtfSideCapability};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum VideoResolveSource {
    File(neovm_value::heap_types::LispString),
    Uri(neovm_value::heap_types::LispString),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VideoResolveRequest {
    pub source: VideoResolveSource,
    pub loop_count: i32,
    pub autoplay: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedVideo {
    pub video_id: neomacs_display_protocol::VideoId,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum WebKitResolveSource {
    File(neovm_value::heap_types::LispString),
    Uri(neovm_value::heap_types::LispString),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WebKitResolveRequest {
    pub source: WebKitResolveSource,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedWebKit {
    pub webview_id: neomacs_display_protocol::WebViewId,
}

/// One named user uniform for a shader surface, in slot order
/// (`docs/display-engine/SHADER_SURFACES.md`). `components` (1..=4) selects
/// the WGSL accessor type (f32/vec2/vec3/vec4).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ShaderSurfaceUniformInit {
    pub name: String,
    pub value: [f32; 4],
    pub components: u8,
}

/// Shader source dialect: native WGSL, or Shadertoy-dialect GLSL
/// (`void mainImage(out vec4 fragColor, in vec2 fragCoord)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ShaderSurfaceLanguage {
    Wgsl,
    Glsl,
}

/// Which media cache an `iChannel0` binding samples from
/// (`docs/display-engine/SHADER_SURFACES.md`): another shader surface, a
/// decoded image, or a (playing) video's current frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum SurfaceChannelKind {
    Surface,
    Image,
    Video,
}

/// Content of a shader surface: user shader source rendered by the
/// compositor, or raw RGBA8 pixels uploaded once.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum ShaderSurfaceContent {
    Shader {
        language: ShaderSurfaceLanguage,
        source: String,
        uniforms: Vec<ShaderSurfaceUniformInit>,
        /// Media sampled as `iChannel0` in the shader.
        channel0: Option<(SurfaceChannelKind, u32)>,
    },
    Pixels {
        data: Vec<u8>,
    },
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ShaderSurfaceCreateRequest {
    pub content: ShaderSurfaceContent,
    pub width: u32,
    pub height: u32,
    pub animate: bool,
    /// Per-surface animation frame-rate cap (`:fps`), if any. `None` renders
    /// at the display refresh rate; `Some(n)` re-renders at most n times/sec
    /// and lets the compositor idle between (battery).
    pub fps: Option<u32>,
}

/// Declarative shader-surface resolution: a `(surface :shader …)` display
/// spec resolved during redisplay, memoized by content like
/// [`VideoResolveRequest`] (the spec IS the identity; no Lisp-side id).
/// Uniform values are carried as `f32::to_bits` so the request derives
/// `Hash`/`Eq` for the host memo.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SurfaceResolveRequest {
    pub language: ShaderSurfaceLanguage,
    pub source: String,
    /// `(name, value bits, component count)` in slot order.
    pub uniforms: Vec<(String, [u32; 4], u8)>,
    pub width: u32,
    pub height: u32,
    pub animate: bool,
    /// Per-surface animation frame-rate cap (`:fps`), part of the memo key so
    /// specs differing only by cap are distinct surfaces.
    pub fps: Option<u32>,
    /// Media sampled as `iChannel0` (resolved to a cache id before memoizing,
    /// so the memo key distinguishes different sources).
    pub channel0: Option<(SurfaceChannelKind, u32)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedSurface {
    pub surface_id: u32,
}

/// The evaluator and GUI share one owned presentation record. Lisp event
/// values remain in the evaluator's rooted session, never in this record.
pub type PopupMenuEntry = neomacs_display_protocol::menu::PopupMenuItem;

/// A menu the window system's popup shows and runs.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolkitMenu {
    pub placement: neomacs_display_protocol::PopupPlacement,
    pub title: Option<String>,
    pub entries: Vec<PopupMenuEntry>,
    /// The entry the arrow keys are on.
    pub selected: usize,
}

/// What a display host puts on the glass for a menu.
#[derive(Clone, Debug, PartialEq)]
pub enum MenuPresentation {
    Toolkit(ToolkitMenu),
    /// The evaluator runs a terminal's menu, so the host only draws it.
    Terminal(neomacs_display_protocol::menu::TerminalMenuPicture),
}

#[derive(Clone, Debug, PartialEq)]
pub struct PopupMenuRequest {
    pub tooltips: Option<neomacs_display_protocol::tooltip::MenuTooltips>,
    pub request_id: Option<neomacs_display_protocol::menu::MenuBarRequestId>,
    pub token: neomacs_display_protocol::menu::MenuToken,
    pub frame_id: neovm_value::display_vocab::FrameId,
    pub presentation: MenuPresentation,
}

impl PopupMenuRequest {
    /// The window system's menu, if this is one.
    #[must_use]
    pub fn toolkit(&self) -> Option<&ToolkitMenu> {
        match &self.presentation {
            MenuPresentation::Toolkit(menu) => Some(menu),
            MenuPresentation::Terminal(_) => None,
        }
    }
}

/// How a `(throw 'exit VALUE)` unwinds a recursive command loop.
///
/// GNU's `recursive_edit_1` (keyboard.c:749-758) dispatches on the thrown
/// value's type, not on its truthiness: only `t` means "abort with a plain
/// `quit`".  A function is *called*, which is how
/// `minibuffer-quit-recursive-edit` raises `minibuffer-quit` rather than the
/// plain `quit` that `abort-recursive-edit` raises.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum CommandLoopExit {
    /// Any other value, notably `nil` (`exit-recursive-edit`).
    Normal,
    /// `t` — `abort-recursive-edit`.
    Quit,
    /// A string, re-signaled as `error` with the string as its datum.
    Error(Value),
    /// A function, called for effect.
    Call(Value),
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
#[doc(hidden)]
pub enum ConditionFrame {
    Catch {
        tag: Value,
        resume: ResumeTarget,
    },
    ConditionCase {
        conditions: Value,
        resume: ResumeTarget,
    },
    HandlerBind {
        conditions: Value,
        handler: Value,
        mute_span: usize,
    },
    SkipConditions {
        remaining: usize,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) enum ConditionControlSymbol {
    Debug,
}

impl ConditionControlSymbol {
    #[doc(hidden)]
    pub fn from_lisp_value(value: &Value) -> Option<Self> {
        value.as_bare_symbol_name()?.parse().ok()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn name(self) -> &'static str {
        self.into()
    }
}

#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn condition_value_contains_debug(value: &Value) -> bool {
    match value.kind() {
        ValueKind::Symbol(_) => {
            ConditionControlSymbol::from_lisp_value(value) == Some(ConditionControlSymbol::Debug)
        }
        ValueKind::Cons => {
            list_to_vec(value).is_some_and(|items| items.iter().any(condition_value_contains_debug))
        }
        _ => false,
    }
}

fn wants_debugger(
    setting: &Value,
    conditions: &Value,
    mode: neovm_value::tagged::SymbolMode,
) -> bool {
    if setting.is_nil() {
        return false;
    }
    let Some(entries) = list_to_vec(setting) else {
        return true;
    };
    let signal_conditions = list_to_vec(conditions).unwrap_or_else(|| vec![*conditions]);
    entries.iter().any(|entry| {
        signal_conditions.iter().any(|condition| {
            neovm_value::value::eq_value_swp(
                condition,
                entry,
                mode == neovm_value::tagged::SymbolMode::Positioned,
            )
        })
    })
}

fn signal_hook_payload_value(sig: &SignalData) -> Value {
    if let Some(raw) = &sig.raw_data {
        *raw
    } else if sig.data.is_empty() {
        Value::NIL
    } else {
        Value::list(sig.data.clone())
    }
}

/// Metadata for a single active bytecode frame in the contiguous `bc_buf`.
pub(crate) struct BcFrame {
    /// Index in `Context::bc_buf` where this frame's stack region starts.
    pub base: usize,
    /// The function value — keeps the bytecode object (and its constants)
    /// reachable by GC.
    pub fun: Value,
}

/// Result of consulting the bytecode tier dispatcher for a stack-backed call.
///
/// The interpreter owns the `Interpret` transition so a bytecode caller can
/// install the callee frame without recursively constructing another VM.
/// Native execution remains hidden behind `Complete`; a deopt returns
/// `Interpret` (when no GC could have relocated `func_value`) or
/// `InterpretRelocated` (when `nmjit` ran and fell back to pc-0 Interpret, so
/// the caller must re-derive `bc_data` from the GC-updated `*func_value`).
pub(crate) enum BytecodeStackCallDispatch {
    Interpret,
    InterpretRelocated,
    Complete(EvalResult),
}

/// A unit of work to run synchronously on the Lisp thread at a safe point.
///
/// Other threads (e.g. the diagnostics server) send these over a channel and
/// wake the Lisp thread with a [`Context::wait_notifier`]; the Lisp thread
/// drains and runs them between evaluated forms. This is the generic "run on
/// the eval thread" seam — no diagnostics-specific type enters `neovm-core`.
pub type EvalThreadTask = Box<dyn FnOnce(&mut Context) + Send + 'static>;

/// Opaque identity bound to `standard-input` during a `load`/`eval-buffer`
/// readevalloop so `(read)` consumes the same stream as the loader.
///
/// GNU removes `Qget_file_char` from the obarray and recognizes it with
/// `BASE_EQ`, so Lisp cannot manufacture the internal stream by interning its
/// printed name.  Keep the `SymId` private behind a distinct Rust type for the
/// same reason: call sites can bind or recognize this token, but cannot
/// accidentally compare an arbitrary stream by symbol name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub struct LoadReadStreamToken(SymId);

impl LoadReadStreamToken {
    #[doc(hidden)]
    pub fn as_lisp_value(self) -> Value {
        Value::from_sym_id(self.0)
    }

    #[doc(hidden)]
    pub fn identifies(self, symbol: SymId) -> bool {
        self.0 == symbol
    }
}

/// How a [`LoadReadCursor`] obtains `read-symbol-shorthands` for
/// `(read STREAM=standard-input)`.
/// File-level `read-symbol-shorthands` snapshot captured when a `load` stream
/// starts (`load` derives a file's value from its Local Variables section
/// without dynamically binding the variable, matching GNU `src/lread.c:4956-5010`).
pub(crate) type LoadReadShorthands = Option<super::value_reader::ReadSymbolShorthands>;

/// Backing stream source for an active [`LoadReadCursor`].
pub(crate) enum LoadReadCursorSource {
    /// Decoded Lisp source string (`.el` load) stored in an `Rc` so repeated
    /// `(read)` or `load-read-function` invocations clone only the handle in
    /// O(1) without copying the file payload.
    LispString(std::rc::Rc<neovm_value::heap_types::LispString>),
    /// Raw encoded `.elc` file bytes with absolute file offset and GNU's `#@`
    /// saved-doc-block ring buffer (`streaming_readevalloop`).
    EncodedFileBytes {
        bytes: std::rc::Rc<[u8]>,
        content_start: crate::emacs_core::doc::DocBytePosition,
        saved_doc_blocks: super::value_reader::SavedDocBlocks,
    },
}

/// One active load-read cursor: the stream source being read plus a byte offset
/// into it that BOTH the readevalloop and `(read)` advance. See
/// [`LoadReadStreamToken`] and [`Context::load_read_cursors`].
pub(crate) struct LoadReadCursor {
    /// Backing source bytes / heap `LispString` for this load stream.
    pub(crate) source: LoadReadCursorSource,
    /// Lisp-visible source object used as `end-of-file' signal data. Neomacs
    /// parses a string/byte snapshot, while GNU retains the original buffer or
    /// file identity for reader diagnostics.
    pub(crate) eof_source: Option<Value>,
    /// Shared byte offset into `source`, advanced by both the readevalloop and
    /// `(read STREAM=standard-input)`.
    pub(crate) pos: usize,
    /// How `(read STREAM=standard-input)` resolves `read-symbol-shorthands`.
    pub(crate) shorthands: LoadReadShorthands,
}

/// Result of reading a Lisp variable before choosing whether an unbound cell
/// should signal.  GNU's C hot paths frequently read predeclared `V...` state
/// as optional data, while Lisp evaluation must turn the same unbound state
/// into `void-variable`.  Keeping those outcomes distinct prevents optional
/// internal reads from constructing and then discarding a Lisp signal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SymbolValueLookup {
    Bound(Value),
    Unbound,
}

/// Lifecycle transitions emitted by the evaluator to the host daemon supervisor.
///
/// Matches GNU Emacs 31.1 `Fdaemon_initialized` (`src/emacs.c:3431-3462`) and
/// `Fkill_emacs` (`src/emacs.c:3005-3010`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DaemonLifecycleEvent {
    /// `(daemon-initialized)` succeeded after init files loaded.
    Initialized,
    /// `kill-emacs` (including `SIGTERM`/`SIGHUP`/`SIGINT`) is entering
    /// shutdown after `(daemon-initialized)` has already run.
    Stopping,
}

/// Host notification hook for daemon lifecycle transitions.
pub type DaemonNotifier = Box<dyn FnMut(DaemonLifecycleEvent) -> Result<(), String> + Send>;

/// Daemon lifecycle phase matching GNU `daemon_type` sign transitions:
/// - `Initializing`: before `(daemon-initialized)` (`daemon_type > 0`)
/// - `Running`: after `(daemon-initialized)` (`daemon_type < 0`)
/// - `Stopping`: shutdown notification already dispatched in `kill-emacs`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DaemonLifecyclePhase {
    Initializing,
    Running,
    Stopping,
}

#[doc(hidden)]
pub struct DaemonState {
    pub(crate) name: Option<neovm_value::foreign_bytes::ForeignBytes>,
    pub(crate) phase: DaemonLifecyclePhase,
    pub(crate) notify: Option<DaemonNotifier>,
}

impl DaemonState {
    /// Whether `(daemon-initialized)` has already run.
    #[inline]
    pub fn is_initialized(&self) -> bool {
        !matches!(self.phase, DaemonLifecyclePhase::Initializing)
    }
}

/// Host-installed process restart metadata used by `kill-emacs` pre-shutdown
/// validation (GNU `src/emacs.c:2979-3003`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ProcessRestartPreflight {
    /// No host process attached (unit-test evaluators): skip executable
    /// validation and let `ShutdownRequest { restart: true }` unwind cleanly.
    #[default]
    Unconfigured,
    /// Platform defers re-exec resolution to the OS launcher at shutdown
    /// (GNU `#ifdef WINDOWSNT` `w32_reexec_emacs`).
    DeferredToOs,
    /// Unix pre-shutdown validation (GNU `src/emacs.c:2979-3003`): require a
    /// non-empty initial argv and an existing executable path before running
    /// `kill-emacs-hook`.
    UnixExecutable {
        argv0: Option<String>,
        executable: Option<std::path::PathBuf>,
    },
}

/// Why `kill-emacs` with non-nil `RESTART` refused to begin shutdown
/// (GNU `src/emacs.c:2993-3002`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestartPreflightError {
    MissingArgv,
    UnknownExecutable,
    ExecutableNotFound { argv0: String },
}

impl ProcessRestartPreflight {
    /// Validate that the host can re-execute the editor before running
    /// `kill-emacs-hook` and tearing down the session.
    pub fn validate(&self) -> Result<(), RestartPreflightError> {
        match self {
            Self::Unconfigured | Self::DeferredToOs => Ok(()),
            Self::UnixExecutable { argv0, executable } => {
                let Some(argv0) = argv0 else {
                    return Err(RestartPreflightError::MissingArgv);
                };
                let Some(executable) = executable else {
                    return Err(RestartPreflightError::UnknownExecutable);
                };
                if !executable.exists() {
                    return Err(RestartPreflightError::ExecutableNotFound {
                        argv0: argv0.clone(),
                    });
                }
                Ok(())
            }
        }
    }
}

// GNU DEFVAR_LISP spellings probed by the input and echo-area paths on every
// command. Their by-name reads re-interned each spelling per probe; the
// handles are compile-time ids and cache no value.
static UNREAD_COMMAND_EVENTS: WellKnown = WellKnown::UnreadCommandEvents;
static UNREAD_POST_INPUT_METHOD_EVENTS: WellKnown = WellKnown::UnreadPostInputMethodEvents;
static UNREAD_INPUT_METHOD_EVENTS: WellKnown = WellKnown::UnreadInputMethodEvents;
static INHIBIT_MESSAGE: WellKnown = WellKnown::InhibitMessage;
static INHIBIT_EOL_CONVERSION: WellKnown = WellKnown::InhibitEolConversion;
static CLEAR_MESSAGE_FUNCTION: WellKnown = WellKnown::ClearMessageFunction;

/// `Fkill_emacs` relative to `shut_down_emacs` (`emacs.c:3104-3110`).
///
/// `#[repr(u8)]` keeps the field the same size as the bool it replaced, so
/// the pinned `Context` offset does not move. `Dying` is GNU's
/// `Vrun_hooks = Qnil` plus `Vinhibit_redisplay = Qt`: neither assignment is
/// specbound, and hook bodies do not run again.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShutdownPhase {
    /// `shut_down_emacs` has not been entered.
    Running = 0,
    /// The first `Fkill_emacs` is on the stack, before `shut_down_emacs`.
    InProgress = 1,
    /// `shut_down_emacs` has been entered. Later `kill-emacs` skips hook bodies.
    Dying = 2,
}

const _: () = assert!(std::mem::size_of::<ShutdownPhase>() == 1);
const _: () = assert!(std::mem::align_of::<ShutdownPhase>() == 1);

/// Native auto-save write policy owned by one Context's cold owner slab.
///
/// GNU fileio.c keeps `auto_saving` and `auto_save_mode_bits` separately.
/// Leaving any `do-auto-save`, including a nested one, clears the active
/// flag without restoring the previous flag or creation mode. Keep the
/// inactive mode explicit so that callbacks cannot accidentally restore an
/// outer active operation. This state contains no Lisp values and is never
/// serialized into a portable dump.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoSaveNativeWritePolicy {
    /// Ordinary native writes ignore the retained auto-save mode bits.
    Ordinary { preserved_mode: u32 },
    /// Auto-save native writes use the mode computed from the visited file.
    Active { creation_mode: u32 },
}

/// Fixed owner role of a [`Context`], determined once at construction so
/// Main vs non-Main classification never depends on mutable World-shared
/// `ThreadManager` state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ContextRole {
    /// Primary Emacs main thread (`ThreadKey::Main`).
    Main,
    /// Seated Green Baton worker (`new_green_owner*`).
    Green,
    /// Unseated hosted parallel owner (`new_unseated_serial_owner*`).
    ParallelOwner,
    /// Keeper / auxiliary internal context.
    #[allow(dead_code)]
    Keeper,
}

impl ContextRole {
    /// True iff this `Context` is the primary Main owner.
    #[inline(always)]
    pub const fn is_main(self) -> bool {
        match self {
            Self::Main => true,
            Self::Green | Self::ParallelOwner | Self::Keeper => false,
        }
    }
}

/// Whether GNU's preloaded Lisp surface (`loadup.el` / pdump) has finished
/// loading into this [`Context`].
///
/// Bare unit-test `Context`s stay in [`Self::BarePrimitivesOnly`] so C
/// primitives that call preloaded Lisp helpers (`display-warning`,
/// `function-documentation`, `substitute-command-keys`,
/// `undo-auto--undoable-change`, `undo-auto--add-boundary`,
/// `make-lock-file-name`, etc.) still fall back when no Lisp library was
/// loaded. Once bootstrap finishes (or a pdump is restored), the state
/// transitions to [`Self::Loaded`] and those primitives invoke the Lisp
/// function cell unconditionally, matching GNU Emacs (including signalling
/// `void-function` if user code `fmakunbound`s them).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub enum PreloadedLispSurface {
    /// Only Rust primitives (plus whatever a unit test or in-progress
    /// `loadup.el` has bound so far) are present.
    #[default]
    BarePrimitivesOnly,
    /// Full preloaded Lisp surface has been loaded or restored from pdump.
    Loaded,
}

impl Context {
    /// Mark GNU's preloaded Lisp surface as loaded on this World.
    #[doc(hidden)]
    pub fn mark_preloaded_lisp_loaded(&mut self) {
        self.global_state_mut().preloaded_lisp_surface = PreloadedLispSurface::Loaded;
    }

    /// Whether a C primitive should invoke a preloaded Lisp helper symbol.
    ///
    /// Returns `true` unconditionally once the preloaded Lisp surface is
    /// loaded in this World (so `fmakunbound` surfaces `void-function`,
    /// matching GNU, on Main and every spawned worker thread alike), and falls
    /// back to `fboundp` in bare primitive-only unit-test contexts.
    #[inline]
    pub fn should_invoke_preloaded_lisp(&self, sym: SymId) -> bool {
        self.global_state().preloaded_lisp_surface == PreloadedLispSurface::Loaded
            || self.obarray.fboundp_id(sym)
    }
}

/// The evaluator state owned by the mutator thread that constructs it.
///
/// Host hooks, Rc leases and active TLS registry views remain on that thread.
/// Parallel Lisp creates a Context on each mutator over the shared World.
/// `repr(C)` with the fields in the order rustc chose for main at
/// e5fd507ac9 (round 3w, plan-3w.md section 3): every Context offset,
/// including each one the JIT reads, is fixed by this declaration order, not
/// by rustc's layout heuristics, so a field's change of type (a
/// `WorldSlot`) moves no other field. `context_layout_test` pins the offsets.
#[repr(C)]
pub struct Context {
    /// Global keymap selected by `use-global-map`.
    ///
    /// GNU stores this separately from the dynamically bindable Lisp variable
    /// `global-map`; preserving that distinction is observable through
    /// `current-global-map`, active key lookup, and legacy `global-set-key`.
    selected_global_map: WorldSlot<crate::emacs_core::eval::keymap_lookup::SelectedGlobalMap>,
    /// Current echo-area message text, mirroring GNU `current-message`.
    pub(crate) current_message: WorldSlot<Option<neovm_value::heap_types::LispString>>,
    /// GNU `echo_buffer[2]`, held by identity rather than by name.
    pub(crate) echo_area_buffers: WorldSlot<EchoAreaBuffers>,
    /// Window that was selected when the active minibuffer session began.
    pub(crate) minibuffer_selected_window:
        WorldSlot<Option<neovm_edit::emacs_core::display_metrics::WindowId>>,
    /// Currently active minibuffer window, if any.
    pub(crate) active_minibuffer_window:
        WorldSlot<Option<neovm_edit::emacs_core::display_metrics::WindowId>>,
    /// Thread manager — cooperative threading primitives.
    pub(crate) threads: WorldSlot<ThreadManager>,
    /// Command loop state — event queue, prefix args, kbd macros, quit flag.
    /// Used by the interactive command loop (recursive-edit → command_loop).
    pub(crate) command_loop: WorldSlot<crate::emacs_core::eval::data::command_loop::CommandLoop>,
    /// Consecutive graphical scroll commands retain a pixel goal, not a
    /// possibly clipped buffer column. Owned exclusively by this VM.
    #[doc(hidden)]
    pub scroll_goal: Option<crate::emacs_core::eval::data::window_state::ScrollGoal>,
    /// Source identity for the display-facing `face_table` derived from a
    /// frame's authoritative Lisp face specifications.  Equal identity means
    /// redisplay can reuse the table without scanning every face again.
    materialized_face_table_source: WorldSlot<Option<(neovm_value::display_vocab::FrameId, u64)>>,
    /// Pending GNU display ownership and private transaction state. Each
    /// exclusively borrowed Context owns it; never a process/TLS Lisp cache.
    #[doc(hidden)]
    pub(crate) gnu_redisplay_hooks: redisplay_hooks::RedisplayHookOwnership,
    /// Cached Lisp-visible GC tuning variables used on every safe point.
    ///
    /// GNU updates its low-level GC tuning state when the watched variables
    /// change, then keeps `maybe_gc` itself cheap.  Mirror that split here:
    /// refresh the cache on the mutation sites, and let safe points combine
    /// the cached values with current heap usage.
    gc_runtime_settings_cache: GcRuntimeSettingsCache,
    /// Bootstrapped standard interpreted-closure filter function object.
    /// Rooted so the dumped startup state's runtime closure hook remains live.
    interpreted_closure_filter_fn: Option<Value>,
    pub(crate) in_flight_registry: neovm_value::error::InFlightRegistryHandle,
    #[doc(hidden)]
    pub(crate) cached_standard_case_table: Option<Value>,
    /// Edit-owned runtime state: the buffer manager and the insdel
    /// change-combining state. Embedded by value so field access stays one
    /// offset; stage-3 inversion keeps the evaluator above the edit domain.
    pub edit: neovm_edit::buffer::EditRuntime,
    /// Frontend-installed synchronous window layout query.
    ///
    /// `window-end` with UPDATE non-nil, and every geometry query in the `posn`
    /// family, must use the same row producer as redisplay — GNU runs
    /// `start_display` + `move_it_to` for all of them and has no second
    /// algorithm. The layout engine lives above neovm-core in the dependency
    /// graph, so the frontend installs this typed seam. Taking the callback
    /// while invoking it is tracked explicitly: recursive/exclusively-borrowed
    /// queries report `LayoutBusy` instead of silently returning stale state.
    pub(crate) window_layout_query_adapter: WindowLayoutQueryAdapter,
    /// Native anchor for the next Lisp-driven menu-bar popup.
    #[doc(hidden)]
    pub pending_menu_bar_popup_anchor: Option<super::MenuBarPopupAnchor>,
    /// Reusable scratch-buffer lifecycle shared by code-conversion entry
    /// points. This is transient runtime state, like GNU's
    /// `Vcode_conversion_reused_workbuf` and `reused_workbuf_in_use`.
    pub(crate) code_conversion_workspace:
        neovm_text::code_conversion_workspace::CodeConversionWorkspace,
    /// Last visible state submitted to redisplay.  Mirrors GNU's fast
    /// `needs_no_redisplay` path by skipping layout when none of the visible
    /// inputs changed.
    last_redisplay_signature: WorldSlot<Option<RedisplaySignature>>,
    /// Match data from the last successful search/match operation.
    #[doc(hidden)]
    pub match_data: Option<MatchData>,
    /// Host-input receiving owner. Only HostInputPublisher can attach a queue
    /// paired with this Context's process wait backend.
    #[doc(hidden)]
    /// Tasks queued from other threads (e.g. the diagnostics server) to run on
    /// the Lisp thread at a safe point. Drained in the `read_char` loop.
    eval_task_rx: Option<crossbeam_channel::Receiver<EvalThreadTask>>,
    /// Specpdl — special binding stack that writes directly to the obarray.
    /// Matches GNU Emacs's specpdl design.
    #[doc(hidden)]
    pub(crate) specpdl: Vec<SpecBinding>,
    /// Binding stacks parked while a nested simulated thread runs. GNU owns a
    /// separate specpdl per thread; keeping suspended stacks out of the active
    /// `specpdl` gives the single-threaded runtime the same isolation while
    /// retaining every parked value as a GC root.
    suspended_thread_bindings: Vec<ThreadDynamicBindingState>,
    /// Features currently being resolved through `require`: GNU's
    /// `require_nesting_list`, World-wide (see [`load_nesting`]).
    pub(crate) require_stack: WorldSlot<ConsStack<SymId>>,
    /// Files currently being loaded: GNU's `Vloads_in_progress`, World-wide
    /// (see [`load_nesting`]).
    pub(crate) loads_in_progress: WorldSlot<ConsStack<neovm_value::heap_types::LispString>>,
    /// Stack of active load-read cursors (nested loads).  Each entry pairs the
    /// heap `LispString` being read with a byte offset that BOTH the
    /// readevalloop AND `(read STREAM=standard-input)` advance — mirroring GNU's
    /// `readcharfun`/`instream` shared cursor (lread.c `readevalloop`).  A file
    /// that calls `(read)` mid-load thus consumes the *next* top-level form and
    /// the loop resumes after it.  Transient process state: never serialized.
    /// The `source` Values are kept alive by a `push_specpdl_root` at push time,
    /// not by this Vec (which GC does not trace).
    pub(crate) load_read_cursors: Vec<LoadReadCursor>,
    /// Bookmark manager — persistent named positions.
    pub(crate) bookmarks: WorldSlot<BookmarkManager>,
    /// Rectangle state — stores the last killed rectangle for yank-rectangle.
    pub(crate) rectangle: WorldSlot<RectangleState>,
    /// Interactive command registry — tracks interactive commands.
    pub(crate) interactive: WorldSlot<InteractiveRegistry>,
    /// Minibuffer runtime state — active minibuffer stack, prompt metadata, and history.
    pub(crate) minibuffers: WorldSlot<MinibufferManager>,
    /// Mode registry — major/minor modes.
    pub(crate) modes: WorldSlot<ModeRegistry>,
    /// Keyboard macro metadata — ring/counter state layered above the
    /// keyboard-owned live recording/playback runtime.
    ///
    /// The oracle uses the pre-existing public `Context::kmacro_mut()` path;
    /// the field itself stays pub(crate) (rubric 7 re-point, LEAD 14:0xZ).
    pub(crate) kmacro: WorldSlot<KmacroManager>,
    /// Active VM-local root frames. Mirrors GNU's model more closely than a
    /// single save/truncate side vector by keeping VM dynamic roots in explicit
    /// nested frames.
    vm_root_frames: Vec<VmRootFrame>,
    /// Evaluated arguments for active backtrace frames. GNU backtrace entries
    /// store an argument pointer/count; keep Neomacs' hot specpdl entry
    /// similarly compact while this side stack owns the exact-GC roots.
    backtrace_args_stack: Vec<LispArgVec>,
    /// Exact-GC mirror of GNU eval.c's transient C stack Lisp_Object slots.
    /// Examples include a sequence frame seeing the previous evaluated call's
    /// argument array while it evaluates the next form, and `Flet` retaining
    /// its `temps` array until `SAFE_FREE_UNBIND_TO`.
    eval_temp_roots: Vec<Value>,
    /// Per-sequence-frame mirror of the argument array GNU's `eval_sub`
    /// leaves in its own C frame (`argvals`/`vals`, `src/eval.c:2607/2643`)
    /// and points the backtrace entry at (`set_backtrace_args`).  The last
    /// evaluated call's arguments for the innermost sequence frame live at
    /// `[frame.call_base ..]`; frames below hold their own frozen runs, so
    /// the whole vector is exactly the live set and the GC walks it flat.
    /// Grow-only, like `bc_buf`.
    eval_call_roots: Vec<Value>,
    sequence_temp_root_frames: Vec<SequenceTempRootFrame>,
    /// Contiguous bytecode stack buffer, matching GNU Emacs's bc_thread_state.
    /// All bytecode frames share this single buffer. GC scans it directly.
    pub(crate) bc_buf: Vec<Value>,
    /// JIT residual-root window stack: generated code stores the operand-stack
    /// values live across a GC-capable shim call into `[top..top+N)` slots of
    /// this stack and bumps `jit_root_stack_top` for the call's duration (see
    /// `emit_cond_residual_roots_pre` in jit/compile.rs) — replacing the
    /// per-call scratch-root save/push/restore shim trio. Grow-only; every
    /// slot below `len` always holds a valid tagged Value (initialized NIL,
    /// only ever overwritten with tagged stores), so tracing `0..top` is
    /// always sound and no per-frame fill is needed.
    pub(crate) jit_root_stack: Vec<Value>,
    /// Frame metadata for each active bytecode invocation.
    /// Each entry records where the frame's stack region starts in bc_buf
    /// and the function object (so GC can trace its constants).
    pub(crate) bc_frames: Vec<BcFrame>,
    /// Shared condition runtime mirror for active catch/condition handlers.
    pub(crate) condition_stack: Vec<ConditionFrame>,
    /// GNU `pending_funcalls` equivalent for internal no-Lisp teardown paths.
    pub(crate) pending_safe_funcalls: WorldSlot<Vec<PendingSafeFuncall>>,
    /// Thread-private backing stores for the interpreter's per-entry stacks
    /// (see `vm::InterpreterStackPool`). Live frames leave this empty cache
    /// before execution; parked roots are published separately, never here.
    pub(crate) interpreter_stacks: crate::emacs_core::bytecode::vm::InterpreterStackPool,
    /// specpdl depths of the dynamic bindings generated code has made in
    /// the current native frames (`neovm_jit_varbind` pushes, `Op::Unbind`
    /// pops N, a frame exit truncates to its base).  A Context field, not a
    /// thread-local: every shim already holds the Context, and the
    /// thread-local's lookup plus RefCell borrow ran on every bind, unbind
    /// and native entry.
    pub(crate) jit_bind_stack: Vec<usize>,
    /// `cconv-make-interpreted-closure` statistics and effect counters
    /// (`NEOVM_CCONV_MEMO`, P4.1 Stage 0).
    pub(crate) cconv_memo: cconv_memo::CconvMemo,
    /// Compact render of the live Lisp backtrace captured when the most recent
    /// *uncaught* signal was dispatched (specpdl still intact), for the command
    /// loop's error log.  Only populated when debug-level tracing is active, so
    /// it costs nothing in production.  Taken (cleared) when logged.  See
    /// `dispatch_signal` and `command_loop_2`.
    #[doc(hidden)]
    pub last_uncaught_signal_backtrace: Option<String>,
    pub(crate) daemon: WorldSlot<Option<DaemonState>>,
    /// Process manager — owns all tracked processes.
    pub(crate) processes: WorldSlot<ProcessManager>,
    pub(crate) abbrevs: WorldSlot<AbbrevManager>,
    /// GNU-compatible CPU and managed-allocation profiler state.
    pub(crate) profiler: profiler::ProfilerState,
    /// Pending orderly shutdown requested by GNU C-owned primitives such as
    /// `kill-emacs`.
    pub(crate) shutdown_request: Option<ShutdownRequest>,
    /// The window edge the pointer is holding, if any.
    ///
    /// Updated as `read_char` consumes each pointer press and release, so it is
    /// ordered against the redisplays those events cause: every presentation
    /// composed between a grab and its release is stamped as the drag's, and
    /// none after it is.
    pub(crate) window_edge_drag: data::window_edge_drag::WindowEdgeDrag,
    /// Arithmetic policy ownership, reconstructed rather than dumped.
    pub(crate) integer_width_context: super::builtins::IntegerWidthContext,
    pub(crate) owned_roots: OwnedRootRegistryView,
    /// Tagged pointer heap — sole GC and allocator.
    #[doc(hidden)]
    pub(crate) tagged_heap: WorldView<neovm_value::tagged::gc::TaggedHeap>,
    /// The obarray — unified symbol table with value cells, function cells, plists.
    pub(crate) obarray: ObarrayView,
    /// `runtime_binding_has_projection`'s membership as a bitset over symbol
    /// ids (see `runtime_projection_mask_for`).
    runtime_projection_mask: Box<[u64]>,
    /// Features list (for require/provide).
    pub(crate) features: WorldView<Vec<SymId>>,
    /// GNU xwidget runtime state: internal model/view lists and id counter.
    pub(crate) xwidgets: WorldSlot<xwidget::XwidgetState>,
    /// Network manager — owns network connections, filters, and sentinels.
    /// Variable watcher list — callbacks on variable changes.
    pub(crate) watchers: WorldView<VariableWatcherList>,
    /// Symbols whose variable watchers are currently running.
    ///
    /// GNU `notify_variable_watchers` temporarily sets the symbol's trapped
    /// write state to `SYMBOL_UNTRAPPED_WRITE` to suppress recursive watcher
    /// notification while a watcher callback mutates the same symbol.
    pub(crate) active_variable_watchers: WorldView<HashSet<SymId>>,
    /// Register manager — quick storage and retrieval of text, positions, etc.
    pub(crate) registers: WorldSlot<RegisterManager>,
    /// Autoload manager — deferred function loading.
    pub(crate) autoloads: WorldView<AutoloadManager>,
    /// Tree-sitter runtime manager — loaded grammars, parser state, node handles,
    /// and compiled queries backing `treesit-*` builtins.
    pub(crate) treesit: WorldView<neovm_text::emacs_core::treesit::TreeSitterManager>,
    /// Frame manager — owns all frames and windows.
    pub(crate) frames: WorldView<FrameManager>,
    /// Cross-thread quit signal. The input-bridge thread flips this to
    /// `true` when it observes a `quit-char` keystroke; the evaluator
    /// drains it from `maybe_quit` into `Vquit_flag` on its next poll.
    ///
    /// GNU handles this case with `sys_longjmp` from the signal or
    /// keystroke handler straight into `read_char`'s `setjmp` target
    /// (`keyboard.c:12738`, `keyboard.c:3812`). Rust can't do that
    /// across owned borrows, so we use an atomic flag and rely on
    /// `maybe_quit` polling from `eval_sub` / `Ffuncall` / the bytecode
    /// VM to pick it up.
    pub quit_requested: QuitRequest,
    /// Shaped-gstring cache (GNU `gstring_hash_table`,
    /// composition_gstring_put_cache/lookup_cache, src/composite.c): keyed
    /// by the gstring header's font family + pixel size + characters, valued
    /// by the shaped gstring with its ID slot assigned.
    pub(crate) gstring_shape_cache:
        WorldSlot<HashMap<neovm_value::display_vocab::GstringShapeCacheKey, Value>>,
    /// Coding system manager — encoding/decoding registry.
    pub(crate) coding_systems: WorldView<CodingSystemManager>,
    /// Face table — global registry of named face definitions.
    pub(crate) face_table: WorldSlot<FaceTable>,
    pub input_progress: neomacs_display_protocol::input_progress::InputProgress,
    body_redisplay_by_window: FxHashMap<WindowId, u64>,
    body_redisplay_by_buffer: FxHashMap<BufferId, BufferRedisplayRevisions>,
    /// Which windows' chrome (mode/header/tab line) must be re-generated on
    /// the next redisplay. See [`ChromeDirty`].
    chrome_dirty: crate::emacs_core::eval::data::window_state::ChromeDirty,
    /// See `SymbolByteCodeCallCache`: what each symbol's function cell resolves
    /// to for a bytecode stack call, epoch-tagged.
    pub(crate) symbol_bytecode_call_cache: crate::emacs_core::bytecode::vm::SymbolByteCodeCallCache,
    /// Hot cache for named callable resolution in `funcall`/`apply`.
    /// Direct-mapped by symbol id and validated against the obarray's
    /// `function_epoch` (non-rooting, matching `SymbolByteCodeCallCache` and
    /// `FormHeadCache`).
    pub(crate) named_call_cache: NamedCallCache,
    macro_perf_stats: WorldView<MacroPerfStats>,
    /// User-defined fringe bitmaps registered via `define-fringe-bitmap`.
    /// GC-safe: holds no raw `Value`s (bits are `Vec<u16>`, faces are names).
    pub(crate) fringe_bitmaps: WorldSlot<super::builtins::fringe_bitmap::FringeBitmapRegistry>,
    // Semantic registries belong to this heap; TLS only selects an active view.
    pub(crate) ccl_registry: neovm_text::emacs_core::ccl::CclRegistryHandle,
    pub(crate) charset_registry: neovm_text::emacs_core::charset::CharsetRegistryHandle,
    pub(crate) font_registry: self::data::face_registry::FontRegistryHandle,
    pub(crate) terminal_registry: self::data::terminal_state::TerminalRegistryHandle,
    pub(crate) file_notify_registry: super::builtins::FileNotifyRegistryHandle,
    pub(crate) window_configuration_registry: super::builtins::WindowConfigurationRegistryHandle,
    pub(crate) dynamic_module_registry: data::dynamic_module_registry::DynamicModuleRegistryHandle,
    /// Mmap-backed pdump image that owns any mapped heap payloads borrowed by
    /// this evaluator's Lisp objects.
    /// The loaded pdump mapping, LEAKED to 'static at install: process-global
    /// structures (the symbol interner's dump-name aliases — see
    /// `intern_dump_lisp_string` — and the mapped tagged-heap objects) hold
    /// pointers into it, so the mapping must outlive every Context. One
    /// bounded leak per load; production loads once per process.
    pub(crate) pdump_image: Option<&'static super::pdump::mmap_image::LoadedMmapImage>,
    /// Runtime-owned `system-name` object used to distinguish GNU's cached
    /// hostname from an explicit Lisp replacement.  This is transient process
    /// state and is deliberately reconstructed rather than serialized in a
    /// portable dump.
    pub(crate) cached_system_name: WorldSlot<Value>,
    /// Lexical environment: flat cons alist mirroring GNU Emacs's
    /// `Vinternal_interpreter_environment`.
    pub(crate) lexenv: Value,
    pub(crate) quit_flag: Value,
    #[doc(hidden)]
    pub inhibit_quit: Value,
    /// `throw-on-input`'s value, cached beside the two flags it is polled
    /// with.  GNU's `QUIT` reads C globals; reading this one out of the
    /// obarray instead put a symbol lookup on every safe point, because the
    /// poll's guard is true in any session that owns an input channel -- 8 M
    /// lookups in a 20-keystroke rust-lsp run.
    throw_on_input: Value,
    /// Nonzero while `unbind_to` is running unwind cleanup forms.
    ///
    /// GNU `unbind_to` clears `Vquit_flag` and then runs cleanup forms without
    /// polling the input layer again; input processing sets `Vquit_flag` before
    /// the evaluator observes it.  Neomacs has an evaluator-side
    /// `throw-on-input` poll to bridge host input, so suppress that extra poll
    /// during cleanup to preserve GNU's unwind semantics.
    unwind_cleanup_depth: usize,
    /// Canonical Lisp object returned by `standard-syntax-table`.
    ///
    /// GNU Emacs stores this in `Vstandard_syntax_table`; NeoVM keeps the
    /// authoritative identity here and mirrors it into thread-local state for
    /// no-evaluator syntax builtins.
    pub(crate) standard_syntax_table: Value,
    /// GNU's `Vsyntax_code_object`: canonical `(CODE)` conses for the 16 bare
    /// syntax classes. Standard syntax tables and `string-to-syntax` share
    /// these objects, so `eq` identity is observable.
    pub(crate) syntax_code_objects: Value,
    /// Last `syntax-ppss` parser state for the current evaluator.
    ///
    /// GNU implements `syntax-ppss` in Lisp as an incremental cache over
    /// `parse-partial-sexp`.  Fields 2 and 6 of the returned state are
    /// intentionally cache-dependent, so keeping the last state is part of
    /// matching the observable behavior of repeated `syntax-ppss` calls.
    /// Canonical Lisp object returned by `standard-category-table`.
    ///
    /// Like `standard_syntax_table`, this is mirrored into thread-local state
    /// because the category-table helpers currently expose some no-evaluator
    /// entry points.
    pub(crate) standard_category_table: Value,
    /// Current buffer-local keymap (set by `use-local-map`).
    pub(crate) current_local_map: Value,
    /// GNU `num_input_events` (keyboard.c:231).
    pub(crate) num_input_events: WorldSlot<u64>,
    /// Lisp-visible `quit_char` used by `current-input-mode` and low-level
    /// keyboard quit detection.
    pub(crate) quit_char: WorldSlot<i64>,
    /// Redisplay callback — called before blocking for input in `read_char()`.
    ///
    /// In GNU Emacs, `read_char()` calls `redisplay()` directly (keyboard.c
    /// calls xdisp.c, both in the same binary). In our crate structure,
    /// `neomacs-layout-engine` depends on `neovm-core`, so neovm-core cannot
    /// call the layout engine directly (circular dependency). Instead,
    /// `neomacs-bin` sets this callback to run the layout engine and send
    /// the resulting `FrameGlyphBuffer` to the render thread.
    ///
    /// `None` in batch mode (no display). The callback reports whether it
    /// painted ([`RedisplayOutcome`]); readers record the displayed state
    /// only for a painted frame (C4b-redisplay R4).
    #[allow(clippy::type_complexity)]
    // frontend callback seam avoids a core/layout dependency cycle
    pub redisplay_fn: Option<frontend_seams::RedisplayCallback>,
    /// First non-local mode-line exit deferred across the frontend's void
    /// redisplay callback. Each Context belongs to one mutator at a time;
    /// independent mutators own independent slots. Flow owns its payload's
    /// GC pins until redisplay restores its state and returns the exit.
    pub(crate) mode_line_display_flow: Option<Flow>,
    /// Renderer-inert mini/echo geometry preparation before window-change
    /// hooks. Exclusively invoked by the guarded redisplay transaction.
    #[allow(clippy::type_complexity)]
    pub redisplay_prepare_fn:
        Option<Box<dyn FnMut(&mut Self, RedisplayMiniGeometryRequest) -> EvalResult>>,
    /// Frontend-installed font driver vtable (`N-font-driver-vtable`, GNU
    /// `struct font_driver`). Holds shaping (`font->driver->shape`), glyph
    /// text extents (`font->driver->text_extents`), and sealed realized-fontset
    /// lookup in one 16-byte slot at offset 10648. `None` in batch mode (no
    /// display font system attached).
    pub font_driver: Option<Box<dyn font_shape::FontDriver>>,
    /// Optional GUI observer of a complete marker-backed scroll transition.
    #[allow(clippy::type_complexity)]
    pub scroll_preview_fn: Option<
        Box<
            dyn FnMut(
                &Self,
                neovm_value::display_vocab::FrameId,
                neovm_edit::emacs_core::display_metrics::WindowId,
                Vec<neomacs_display_protocol::input_progress::InputReceipt>,
            ),
        >,
    >,
    /// One bounded, read-only display maintenance step during idle input waits
    /// or a GUI command boundary when input remains queued. Publication is
    /// handled natively by the frontend, never by evaluator redisplay. The
    /// outcome requests only another idle wakeup. Installing this also enables
    /// periodic GUI service.
    #[allow(clippy::type_complexity)]
    pub display_idle_maintenance_fn: Option<Box<dyn FnMut(&Self) -> DisplayMaintenanceOutcome>>,
    /// Frontend-installed frame snapshot hook (`neomacs--frame-snapshot`).
    /// Same seam pattern as `redisplay_fn`: neovm-core cannot reach the
    /// layout engine, so the frontend lays out the requested frames on
    /// demand and returns the serialized snapshot. Take/call/reinstall.
    #[allow(clippy::type_complexity)]
    pub frame_snapshot_fn: Option<
        Box<
            dyn FnMut(
                &mut Self,
                &neovm_value::display_vocab::SnapshotRequest,
            ) -> Result<String, String>,
        >,
    >,
    /// Host-display bridge for GUI frame realization. Private to `eval`'s
    /// host-routing facade (`PARALLEL-IN-HOSTED-r6` §2.3): callers outside
    /// `eval` MUST route through [`Context::host_route_tier`],
    /// [`Context::with_local_display_host`], [`Context::local_display_host_ref`],
    /// or [`Context::has_hosted_display_session`].
    display_host: Option<Box<dyn DisplayHost>>,
    /// Frontend-owned opener for additional text terminals requested by
    /// `make-terminal-frame`. The VM owns identities; platform code owns the
    /// device, raw-mode, input, renderer, and lifecycle resources.
    #[doc(hidden)]
    pub tty_frame_host_factory: Option<Box<dyn TtyFrameHostFactory>>,
    /// Incremented when any face attribute changes; layout engine uses
    /// this to invalidate its resolved face cache.
    #[doc(hidden)]
    pub(crate) face_change_count: u64,
    /// Incremented when any display-affecting buffer-local/global variable is
    /// set (truncate-lines, bidi-*, ctl-arrow, buffer-display-table,
    /// buffer-invisibility-spec, fill-column-indicator, overlay-arrow,
    /// display-line-numbers, …). These change layout with NO buffer-text/face/
    /// overlay tick, so the incremental fast paths key on this counter to force
    /// a full rebuild (adversarial-review fix). Rare event → a global counter
    /// (over-invalidating all windows) is acceptable and simpler than per-var keys.
    #[doc(hidden)]
    pub(crate) display_var_change_count: u64,
    /// Explicit redisplay invalidation generation, used for state that GNU
    /// marks with update_mode_lines/window redisplay flags.
    ///
    /// This counter also moves for presentation-only work (chrome, menu,
    /// mode-line), so it must NOT be the reason a window relayouts its body
    /// text; retained bodies key on [`BodyRedisplayRevision`] instead.
    redisplay_generation: u64,
    /// Body-only redisplay revisions for `(force-window-update)`; see
    /// [`BodyRedisplayRevision`]. Kept per window and per buffer so a targeted
    /// force does not rebuild unrelated windows.
    body_redisplay_all: u64,
    /// GNU `update_menu_bar` invalidation boundary.  This is narrower than
    /// `redisplay_generation`; see [`MenuBarRebuildGeneration`].
    menu_bar_rebuild_generation: WorldSlot<u64>,
    /// Process-unique id for THIS evaluator instance. Lets thread-local
    /// caches outside neovm-core (e.g. the layout engine's menu-bar item
    /// cache) refuse entries from a previous Context: tests create many
    /// evaluators per thread, and generation counters restart at 0 while
    /// heap addresses recycle, so without this a cache key could collide
    /// across instances.
    context_instance_id: u64,
    /// Bumped when asynchronously decoded media (images) reaches a terminal
    /// state, so a completed decode escalates past the retained-matrix reuse
    /// key as well as the redisplay signature.
    ///
    /// Redisplay has two independent gates: `redisplay_generation` decides
    /// whether to redisplay at all, while `RetainedWindowKey` decides whether a
    /// window may reuse its retained matrix. An image finishing its decode
    /// changed neither the buffer ticks nor the geometry in that key, so
    /// redisplay ran and then reused the matrix that had captured the image's
    /// 1x1 `Pending` placeholder — every async-decoded buffer image stayed one
    /// pixel for the lifetime of the buffer.
    media_generation: u64,
    /// GNU `lisp_eval_depth`: one shared counter for interpreted cons-form
    /// evaluation, Lisp-visible `funcall`, and bytecode `Bcall`.
    /// Private in EVERY arm (peer #982/#1005): consumers read it through
    /// `depth_for_test` and set it through the AUTHORITY setter fence, so a
    /// cross-crate write is a compile error, not a ledger audit.
    pub(crate) depth: usize,
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    eval_counter: u64,
    /// Maximum recursion depth.
    pub(crate) max_depth: usize,
    /// Total number of GC collections performed.
    pub(crate) gc_count: u64,

    /// Last thread that activated this Context, for cold cache invalidation.
    last_activation_thread: Option<std::thread::ThreadId>,
    /// Nested depth of explicit GC inhibition scopes.
    pub(crate) gc_inhibit_depth: usize,

    /// Mirror of `jit_root_stack.as_mut_ptr()`, republished on growth; read by
    /// generated code via a compile-time field offset.
    pub(crate) jit_root_stack_ptr: *mut Value,
    /// Live top: slots `0..top` are GC roots. Written by generated code around
    /// each rooted shim call; always back at its frame-entry value between
    /// sites (each site restores it), so a fresh load at any site sees the
    /// frame base.
    pub(crate) jit_root_stack_top: usize,
    /// Mirror of `jit_root_stack.len()` (the usable capacity), republished on
    /// growth; generated code compares `top + N` against it and calls the
    /// grow shim on overflow.
    pub(crate) jit_root_stack_cap: usize,
    /// The native-stack guard of compiled leaves (`native_stack`): the lowest
    /// address a leaf's caller-owned result slot may sit at when a leaf that
    /// can re-enter Lisp is entered, or 0 for no guard. Read by generated
    /// code via a compile-time field offset.
    pub(crate) jit_stack_limit: usize,
    /// The adaptive sampled-probe state of the same guard (see
    /// [`native_stack::NativeStackProbe`]): the remaining stack measured at
    /// the previous probe and the stack the last inter-probe interval
    /// consumed. Thread-confined like the Context; no TLS.
    pub(crate) native_stack_probe: native_stack::NativeStackProbe,
    /// GNU's bytecode stack (`BC_STACK_SIZE`, src/bytecode.c:337) as used by
    /// the byte-compiled frames active on this thread, held as the absolute
    /// frame POSITION the chain has reached: a frame's charge is one add and
    /// setup_frame's overflow test is one compare against the constant
    /// limit, and a return restores the position its caller had (one LIFO
    /// store).  The dummy bottom header `init_bc_thread` parks at the base
    /// (src/bytecode.c:382-385) and is folded into the limit.  This mirror is
    /// the cross-tier source of truth at runtime boundaries (a subr, a JIT
    /// leaf or a signal handler that re-enters bytecode reads it);
    /// thread-confined like the Context.
    pub(crate) bytecode_stack_position: usize,
    /// Where that guard's cold side parks a leaf's entry parameters after
    /// the vmctx across its measuring call.
    pub(crate) jit_stack_scratch: [usize; native_stack::JIT_STACK_SCRATCH_WORDS],
    /// Stable identity source for VM resume targets stored in the shared
    /// condition runtime.
    next_resume_id: u64,
    /// This owner's slab of dynamic bindings of projected variables (Phase 0
    /// step 2), or none. It occupies the former reserved opcode-epoch word,
    /// with the same size, alignment and niche, so no Context offset moves.
    /// Thread-confined like the Context: only this owner mutates the slab.
    #[doc(hidden)]
    pub(crate) owner: owner_bindings::OwnerSlot,
    /// The function epoch at which `apply` was last found to be the builtin
    /// with compiler overrides inactive (`Vm::call_apply_native`). Genuine
    /// calls must recheck after advice, redefinition or an overrides toggle.
    pub(crate) apply_fast_path_epoch: std::cell::Cell<u64>,
    /// Hot cache for what an interpreted form's head symbol resolves to,
    /// validated against the obarray's `function_epoch`.
    form_head_cache: FormHeadCache,
    /// Small hot cache for GNU-shaped lexical env alist lookups.
    lexenv_assq_cache: LexenvAssqCache,
    /// Small hot cache for GNU-shaped lexical special declarations.
    lexenv_special_cache: LexenvSpecialCache,
    /// Nested depth of active macro-expansion scopes.
    macro_expansion_scope_depth: usize,
    /// Monotonic counter for Lisp-visible mutations performed while a macro
    /// expander is running. Eager-load caches use this to preserve GNU
    /// `eval-and-compile` side effects during replay.
    macro_expansion_mutation_epoch: u64,
    /// Diagnostic counters for eager/runtime macro expansion.
    pub(crate) macro_expand_calls: u64,
    pub(crate) macro_expand_total_us: u64,
    /// GNU `eval.c` keeps `Vinternal_interpreter_environment` on a hidden
    /// symbol object by `Funintern`ing the public name from the obarray.
    /// NeoVM keeps the actual evaluator-owned symbol identity here so the
    /// public `internal-interpreter-environment` symbol can stay visible
    /// while remaining unbound and non-special.
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(crate) internal_interpreter_environment_symbol: SymId,
    /// GNU `eval.c` hot-path DEFVARs exposed via direct globals like
    /// `Vquit_flag`, `Vinhibit_quit`, and `Vthrow_on_input`.
    ///
    /// NeoVM still stores their values in the obarray's symbol cells so Lisp
    /// sees ordinary variables, but evaluator boundaries keep their symbol
    /// identities cached here to avoid repeated name interning/lookups.
    quit_flag_symbol: SymId,
    inhibit_quit_symbol: SymId,
    #[doc(hidden)]
    pub throw_on_input_symbol: SymId,
    kill_emacs_symbol: SymId,
    /// The attention word (`attention.rs`): one bit per input a safe point
    /// or a speculated call site must look at.  Derived from `quit_flag`,
    /// `throw_on_input`, `compiler_function_overrides_active` and the
    /// force-slow-spec harness and callback census, and written ONLY by
    /// `refresh_attention` and the constructors; compiled code reads it at
    /// `CONTEXT_ATTENTION_OFFSET`.
    attention: u32,
    noninteractive_symbol: SymId,
    symbols_with_pos_enabled_symbol: SymId,
    print_symbols_bare_symbol: SymId,
    /// Uninterned, identity-only Lisp token for the active load stream.
    #[doc(hidden)]
    pub load_read_stream_token: LoadReadStreamToken,
    /// Redirected debugging output stream. Mirrors GNU print.c's
    /// `redirect-debugging-output` redirection target for writes through
    /// `external-debugging-output`.
    /// Reserve for the World's value (plan-3w.md section 3).
    #[allow(dead_code)]
    _reserved_debugging_output_file: Option<std::fs::File>,
    /// Cached truth of `internal--compiler-function-overrides`.
    ///
    /// GNU's hot evaluator path reads the function cell directly. Neomacs only
    /// needs the override alist during compiler/macro machinery, so keep the
    /// nil/common case as a cached flag for genuine calls and refresh it through the same runtime
    /// binding paths that already maintain `quit-flag` and `noninteractive`.
    compiler_function_overrides_symbol: SymId,
    /// One-shot runtime flag set by file pdump loads.  GNU keeps this as
    /// pdumper runtime state, not as a public obarray symbol.
    pub(crate) after_pdump_load_hook_pending: bool,
    pub(crate) noninteractive: bool,
    /// When true, `symbolp`/`eq`/hash operations transparently unwrap
    /// symbol-with-pos objects. Bound to `t` by the byte-compiler.
    #[doc(hidden)]
    pub symbols_with_pos_enabled: bool,
    /// When true, the printer outputs bare symbol names for symbol-with-pos.
    pub(crate) print_symbols_bare: bool,
    /// Buffer that owns the deferred after-change records, mirroring GNU
    /// Emacs's `combine_after_change_buffer` (insdel.c). When the change
    /// buffer differs, the pending list is flushed before recording the new
    /// change.
    /// GNU `message_log_need_newline`: the last `*Messages*' log was a
    /// fragment (echo-area printer output), so the next complete message
    /// first terminates that line.
    /// Reserve for the World's value (plan-3w.md section 3).
    #[allow(dead_code)]
    _reserved_message_log_need_newline: bool,
    /// Pending request to resize the echo-area mini-window *exactly* to its
    /// content on the next redisplay, mirroring GNU `resize_echo_area_exactly`
    /// (src/xdisp.c:13228-13245). GNU's `command_loop_1` (src/keyboard.c:1344)
    /// runs `resize_echo_area_exactly` after every command when a message is
    /// displayed, passing `exact_p = (minibuf_level == 0)`. We set this flag at
    /// the same post-command point and consume it in the redisplay layout pass
    /// so a `grow-only` echo window shrinks back to fit a shorter (even
    /// non-empty) message once the command finishes with no active minibuffer.
    #[doc(hidden)]
    pub echo_area_resize_exact_pending: bool,
    /// True after print output has selected the current echo area buffer.
    ///
    /// Mirrors GNU xdisp.c `message_buf_print`: `message`/clear reset it, and
    /// the next print-to-echo starts with a fresh echo buffer instead of
    /// appending to the previous message.
    /// Reserve for the World's value (plan-3w.md section 3).
    #[allow(dead_code)]
    _reserved_message_buf_print: bool,
    /// Where this process is relative to `shut_down_emacs` (`emacs.c:3104`).
    ///
    /// One byte, at the offset `context_layout_test` pins for the old bool.
    #[doc(hidden)]
    pub shutdown_phase: ShutdownPhase,
    /// Batch-compatible input-mode interrupt flag for `current-input-mode`.
    /// Reserve for the World's value (plan-3w.md section 3).
    #[allow(dead_code)]
    _reserved_input_mode_interrupt: bool,
    /// True while the command loop is blocked waiting for external input.
    pub(crate) waiting_for_user_input: bool,
    /// Set when allocation crosses the GC threshold; cleared by `gc_collect`.
    pub(crate) gc_pending: bool,

    /// True while the mutator-side collection driver
    /// (`gc_collect_from_current_roots_impl`) is on the stack. Set and cleared
    /// INLINE, deliberately not via a Drop guard: a panic that unwinds out of
    /// the driver must LEAVE the flag set, so module-boundary panic containment
    /// can detect "this panic escaped GC machinery — heap invariants unknown"
    /// and re-raise instead of containing. A guard that cleared it on unwind
    /// would erase exactly the evidence the detector exists to preserve.
    /// True while the mutator-side collection driver
    /// (`gc_collect_from_current_roots_impl`) is on the stack. Set and cleared
    /// INLINE, deliberately not via a Drop guard: a panic that unwinds out of
    /// the driver must LEAVE the flag set, so module-boundary panic containment
    /// can detect "this panic escaped GC machinery — heap invariants unknown"
    /// and re-raise instead of containing. A guard that cleared it on unwind
    /// would erase exactly the evidence the detector exists to preserve.
    pub(crate) gc_driver_active: bool,
    /// Stress-test mode: force GC at every safe point regardless of threshold.
    /// Private in EVERY arm (peer #982/#1005): consumers read it through
    /// `gc_stress_for_test` and set it through the AUTHORITY setter fence, so
    /// a cross-crate write is a compile error, not a ledger audit.
    pub(crate) gc_stress: bool,

    compiler_function_overrides_active: bool,
    /// When true, collect detailed timing counters for macro/eager-load paths.
    macro_perf_enabled: bool,
    pub(crate) custom: CustomManager,
    /// Native construction state, never serialized. Unlike an ordinary
    /// runtime redump, loadup must omit build-only environment derivatives.
    /// Use trailing padding to preserve the pinned Context field offsets.
    #[doc(hidden)]
    pub loadup_dump_mode: Option<super::load::LoadupDumpMode>,
    /// GNU `dispnew.c`'s static `frame_and_buffer_state`: the internal state
    /// vector used by `(frame-or-buffer-changed-p)` when VARIABLE is nil.
    /// Appended after the pinned layout; only the Context size grows.
    #[doc(hidden)]
    pub frame_and_buffer_state: Option<Value>,
    /// Frame objects named by bare ids the keyboard still holds: queued
    /// input, the last event frame, the mouse position, and a presented
    /// pointer observation. Refreshed before an explicit or automatic major
    /// collection arms deleted frames (and before concurrent mark termination).
    /// Appended after the pinned layout so the fields the JIT and the bytecode
    /// loop load do not move. GNU keeps the same frames alive because
    /// `recent_keys` stores the frame object (`frame.c:2898-2901`).
    retained_frame_pins: Vec<Value>,
    /// Serial admission of published condition snapshots. `Dormant` until
    /// [`Self::admit_condition_snapshots`]. One niche-optimized pointer,
    /// appended as the trailing field so every earlier offset stays put.
    /// Startup does not admit. The hot signal pair and `run_loop` do not
    /// load this field.
    condition_snapshots: ConditionSnapshotAdmission,
    /// Armed dead-object ephemeron batch (retired processes, killed buffers,
    /// and deleted frames/windows) owned by the in-flight AUTOMATIC major
    /// collection. A concurrent cycle spans several safe-point driver calls,
    /// so the batch outlives one call; explicit `garbage-collect` uses its
    /// stack guard instead. Boxed (8 bytes, niche-optimized) and placed after
    /// the pinned layout so every earlier offset stays put.
    automatic_ephemerons: Option<Box<command_loop::AutomaticEphemeronBatch>>,
    /// One frame whose bounded redisplay exhausted without a publishable
    /// candidate. The transaction consumes the owned request after the
    /// callback. This does not advance `accepted_serial` and does not publish
    /// glyphs. Appended last so every earlier offset stays put.
    no_safe_handled_frame: Option<neovm_value::display_vocab::FrameId>,
    /// Interpreted-Function Tier-Up (`NEOVM_ITU`, ITU-2): hidden-bytecode
    /// side-table cache, live mutation guard, and lazy backtrace reconstruction
    /// state. Boxed (8 bytes) and appended last so every earlier offset stays put.
    pub(crate) itu: Box<itu::ItuState>,
    /// Open-era `nmjit` handles (`registry`, `ring_waiter`, `turn_stats`) cached
    /// directly on Main's `Context` while a live parallel era is open (`None`
    /// outside an era). Boxed (8 bytes, niche-optimized) and appended after `itu`
    /// so every pinned offset in `context_layout_test` stays put.
    #[cfg(feature = "jit")]
    pub(crate) cached_nmjit_era: Option<Box<NmjitMainEraCache>>,
    /// Per-redisplay-pass direct-mapped memo for `buffer_display_var_fingerprint`.
    /// Boxed (8 bytes, `Send + Sync`) and appended last so no pinned offset shifts.
    pub(crate) display_var_fingerprint_memo:
        Box<crate::emacs_core::eval::data::layout_input::DisplayVarFingerprintMemo>,
    /// Inline fast-path mirror of `display_var_fingerprint_memo.is_active()`
    /// (1 byte + 7 tail pad, `Send + Sync`) so central Lisp re-entry doors check
    /// memo activation with a single relaxed load and zero pointer indirection.
    pub(crate) display_var_fingerprint_memo_active: std::sync::atomic::AtomicBool,
    /// Fixed owner role of this `Context`, determined once at construction.
    /// Packed into the 7-byte alignment pad after `display_var_fingerprint_memo_active`
    /// so neither `quit_suspensions` nor `size_of::<Context>()` changes by a byte.
    pub(crate) role: ContextRole,
    /// Monotonic latch set to `true` once any backtrace frame in this Context
    /// has had `debug_on_exit` enabled (`set_backtrace_debug_on_exit(_, true)`).
    /// Packed into the 2-byte alignment pad after `role` so neither any pinned
    /// offset nor `size_of::<Context>()` changes by a byte.
    pub(crate) debug_on_exit_armed: bool,
    /// Current nesting depth of `wait_reading_process_output` on this thread's
    /// `Context`, used to arm `WaitFdClaimReleaseGuard` eagerly on nested waits
    /// (matching GNU `record_unwind_protect_int(wait_reading_process_output_unwind)`
    /// even when a nested zero-timeout wait returns on its first pass).
    /// Packed into the remaining 4 bytes of alignment pad before
    /// `quit_suspensions` so neither any pinned offset nor `size_of::<Context>()`
    /// changes by a byte.
    pub(crate) wait_reading_process_output_depth: u32,
    /// Unified owner-local quit-suspension stack shared by BOTH outermost
    /// `let` (`specbind_owner`) and `UnwindQuitScope` (#18052 r7 R1). Boxed
    /// (8 bytes, niche-optimized) and appended last so every pinned offset in
    /// `context_layout_test` stays put.
    pub(crate) quit_suspensions: Option<Box<QuitSuspensionStack>>,
    /// Always-on QSBR/epoch reclamation participant owned by Main / active
    /// `Context` (G6, `PVM-ARCHITECTURE.md` r7 §5.5).
    ///
    /// - Main registers its single participant at `Context` creation (before
    ///   Step 6a, decoupled from Step 10).
    /// - Non-Main Green Baton workers unregister while parked so parked threads
    ///   never inflate `registered_count > 1` (Item 4).
    /// - Parallel owner `Context`s start with `None` and temporarily borrow
    ///   their OS thread's single `Mutator` participant only while attached to
    ///   a serial turn (`Option<Box<T>>` keeps the exact +8-byte niche size at
    ///   the tail so every pinned offset in `context_layout_test` stays
    ///   unchanged).
    pub(crate) reclaim_participant: Option<Box<neovm_value::tagged::gc::ReclaimParticipant>>,
    /// Per-owner stack of active key-reader invocations. Appended after the
    /// pinned layout so every earlier `Context` offset stays put; only the
    /// total size grows. Nested reads from timers, filters, menus, or input
    /// methods suspend and restore the enclosing reader state here instead of
    /// sharing `KBoard::current_key_sequence`.
    pub(crate) key_reader_scopes: crate::emacs_core::eval::data::command_loop::KeyReaderScopeStack,
    /// Optional late graphical-connection establisher for unhosted daemons.
    /// Appended after the pinned layout so every earlier `Context` offset stays put.
    pub(crate) graphical_connection_establisher: protocol::GraphicalConnectionEstablisherSlot,
    /// GNU `Vsignaling_function` (`src/eval.c:49`): the function that signaled
    /// most recently, or nil. Every signal overwrites it, a handled one too,
    /// and [`Context::report_command_error`] clears it. Appended after the
    /// pinned layout.
    pub(crate) signaling_function: Value,
}

/// Token identifying one active suspension entry in [`QuitSuspensionStack`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct QuitSuspensionId(u64);

/// ONE unified owner-local quit-suspension entry shared by BOTH `let`
/// (`specbind_owner`, all nesting depths) and `UnwindQuitScope` (#18052 r8 R1+N1+N2).
///
/// Covers BOTH raw `quit-flag` (`saved_raw`) AND pending `C-g` presses
/// (`saved_presses`, moved out of `QuitPendingProtocol` into this entry so
/// `ASYNC_ATTENTION` and `QuitPendingProtocol.pending` stay zero while
/// suspended, keeping `maybe_quit` and `quit_pending` on the fast path).
/// `saved_raw` is traced by `Context::trace_root_groups` for both GC and parking.
#[derive(Clone, Copy, Debug)]
pub(crate) struct QuitSuspensionEntry {
    pub(crate) id: QuitSuspensionId,
    pub(crate) saved_raw: Value,
    pub(crate) saved_presses: u32,
    pub(crate) raw_was_nil: bool,
}

/// ONE unified owner-local quit-suspension stack shared by BOTH `let`
/// (`specbind_owner`) and `UnwindQuitScope` (#18052 r8 R1+N1+N2).
#[derive(Default)]
pub(crate) struct QuitSuspensionStack {
    next_id: u64,
    entries: Vec<QuitSuspensionEntry>,
}

impl QuitSuspensionStack {
    pub(crate) fn push(
        &mut self,
        saved_raw: Value,
        saved_presses: u32,
        raw_was_nil: bool,
    ) -> QuitSuspensionId {
        self.next_id = self.next_id.wrapping_add(1);
        let id = QuitSuspensionId(self.next_id);
        self.entries.push(QuitSuspensionEntry {
            id,
            saved_raw,
            saved_presses,
            raw_was_nil,
        });
        id
    }

    pub(crate) fn remove(&mut self, id: QuitSuspensionId) -> Option<QuitSuspensionEntry> {
        let pos = self.entries.iter().rposition(|entry| entry.id == id)?;
        Some(self.entries.remove(pos))
    }

    pub(crate) fn trace_roots(&self, visit: &mut dyn FnMut(Value)) {
        for entry in &self.entries {
            if entry.saved_raw.is_heap_object() {
                visit(entry.saved_raw);
            }
        }
    }
}

/// Open-era `nmjit` handles cached on Main's `Context` so `probe_nmjit_on_main`
/// avoids per-call `RefCell::borrow` and `Arc::clone` while keeping `Context`
/// growth to one niche-optimized pointer (+8 B).
#[cfg(feature = "jit")]
pub(crate) struct NmjitMainEraCache {
    pub(crate) registry: std::sync::Arc<crate::emacs_core::jit::parallel::NmjitCodeRegistry>,
    pub(crate) ring_waiter: Option<std::sync::Arc<parallel_entry::driver_core::RingWaiter>>,
    pub(crate) turn_stats: std::sync::Arc<parallel_entry::driver_core::TurnStats>,
    /// Live `NativeFrameAnchor` heads (stored as `usize` addresses behind a
    /// `Mutex` so `NmjitMainEraCache` stays `Send + Sync` and adds zero auto-trait
    /// `!Send`/`!Sync` noise to `Context`) pushed during Main's `nmjit` `on_poll`
    /// safepoints (covering both `maybe_quit_slow` Lisp hooks and `green_yield`
    /// parks across arbitrary keeper stops). Walked by `Context::trace_roots`
    /// using the exact same `push_native_roots` scanner parallel owners use (`F1`).
    pub(crate) active_native_anchors: std::sync::Arc<std::sync::Mutex<Vec<usize>>>,
}
#[cfg(feature = "jit")]
static_assertions::assert_impl_all!(NmjitMainEraCache: Send, Sync);

impl Context {
    /// Retire any compiled Slice 3.1 `nmjit` loop entry associated with
    /// `prev_fn` when a symbol's function cell is overwritten or unbound
    /// (`fset`, `fmakunbound`, `unload-feature`, `defalias`, `DefaliasAction::CallHook`; `N6`).
    ///
    /// Uses Main's cached `NmjitMainEraCache` fast path when present, and falls
    /// back to `live_era_nmjit_registry()` when called on a green carrier or
    /// parallel-owner serial turn so redefinitions from any thread retire code.
    #[inline]
    pub(crate) fn retire_nmjit_for_fn(&self, prev_fn: Value) {
        #[cfg(feature = "jit")]
        {
            use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt as _;
            if let Some(old_bc) = prev_fn.bytecode_data_if_materialized() {
                if let Some(cache) = self.cached_nmjit_era.as_deref() {
                    cache.registry.retire_for_bytecode(old_bc);
                } else if self.legacy_jit_withdrawn()
                    && let Some(registry) = self.live_era_nmjit_registry()
                {
                    registry.retire_for_bytecode(old_bc);
                }
            }
        }
        #[cfg(not(feature = "jit"))]
        let _ = prev_fn;
    }

    /// Always-on QSBR/epoch reclamation participant currently installed on this
    /// `Context` (G6).
    #[cfg(test)]
    #[inline]
    pub(crate) fn reclaim_participant(&self) -> &neovm_value::tagged::gc::ReclaimParticipant {
        self.reclaim_participant
            .as_deref()
            .expect("Context has no installed ReclaimParticipant")
    }

    /// Mutable access to this `Context`'s QSBR/epoch reclamation participant
    /// and `RetireBag` (G6).
    #[cfg(test)]
    #[inline]
    pub(crate) fn reclaim_participant_mut(
        &mut self,
    ) -> &mut neovm_value::tagged::gc::ReclaimParticipant {
        self.reclaim_participant
            .as_deref_mut()
            .expect("Context has no installed ReclaimParticipant")
    }

    /// Install a parallel owner OS thread's single `ReclaimParticipant` onto
    /// its attached serial `Context` (Item 4).
    #[inline]
    pub(crate) fn install_reclaim_participant(
        &mut self,
        participant: Box<neovm_value::tagged::gc::ReclaimParticipant>,
    ) {
        debug_assert!(
            self.reclaim_participant.is_none(),
            "Context already has an installed ReclaimParticipant"
        );
        self.reclaim_participant = Some(participant);
    }

    /// Take back a parallel owner OS thread's single `ReclaimParticipant` when
    /// its serial `Context` detaches (Item 4).
    #[inline]
    pub(crate) fn take_reclaim_participant(
        &mut self,
    ) -> Option<Box<neovm_value::tagged::gc::ReclaimParticipant>> {
        self.reclaim_participant.take()
    }

    /// Consume `AsyncSource::EpochAdvance` at a clean safepoint, refresh this
    /// participant's pinned QSBR epoch (clearing ONLY its own per-participant
    /// nudge bit), reclaim outside locks if its `RetireBag` hit soft threshold,
    /// and re-raise `AsyncSource::EpochAdvance` if any other `Context` still
    /// has an unserviced nudge (G6 / R1f / Item 4).
    #[inline]
    pub(crate) fn service_reclaim_epoch_advance(&mut self) {
        if !neovm_value::quit::ASYNC_ATTENTION.take(neovm_value::quit::AsyncSource::EpochAdvance) {
            return;
        }
        if let Some(participant) = self.reclaim_participant.as_deref_mut() {
            let _ = participant.take_nudge();
            // SAFETY: `service_reclaim_epoch_advance` runs only at clean
            // evaluator safepoints (`maybe_quit_slow`) where zero raw pointers
            // derived from QSBR-protected backings are live.
            let mut safepoint = unsafe {
                neovm_value::tagged::gc::QsbrSafepointScope::assume_no_live_backing_ptrs()
            };
            participant.refresh_epoch_at_safepoint(&mut safepoint);
            participant.maybe_reclaim_outside_locks(&mut safepoint);
        }
        if self
            .tagged_heap
            .reclaim_registry()
            .has_pending_context_nudge()
        {
            neovm_value::quit::ASYNC_ATTENTION.raise(neovm_value::quit::AsyncSource::EpochAdvance);
        }
    }

    /// Transition Main / this `Context`'s QSBR participant to
    /// `EPOCH_INACTIVE (0)` before a blocking park, OS wait, or stop
    /// acknowledgement (G6 / F6).
    #[inline]
    pub(crate) fn suspend_reclaim_for_park(&mut self) -> u32 {
        #[cfg(test)]
        let skip_for_fault = matches!(
            self.f6_park_fault_mode_for_test(),
            F6ParkFaultModeForTest::SkipSuspendAssert
                | F6ParkFaultModeForTest::SkipSuspendForDeadlockProbe
        );
        let Some(participant) = self.reclaim_participant.as_deref_mut() else {
            return 0;
        };
        #[cfg(test)]
        if skip_for_fault {
            participant.note_f6_fault_skip_observed_for_test();
            return participant.pin_depth();
        }
        participant.suspend_for_park()
    }

    /// Central F6 invariant check executed at entry to every blocking wait,
    /// park, stop-acknowledgement, and teardown boundary: Main/Context MUST
    /// hold `epoch_state == EPOCH_INACTIVE (0)` while blocked, parked,
    /// stopped, or torn down.
    ///
    /// Active in BOTH debug and release builds (one cheap local check on a
    /// cold boundary).
    #[inline]
    pub(crate) fn assert_reclaim_inactive_for_park(&self, site: &str) {
        #[cfg(test)]
        if self.f6_park_fault_mode_for_test() == F6ParkFaultModeForTest::SkipSuspendForDeadlockProbe
        {
            return;
        }
        if let Some(participant) = self.reclaim_participant.as_deref() {
            assert!(
                participant.is_inactive(),
                "F6 invariant violated at {site}: Main/Context ReclaimParticipant must be EPOCH_INACTIVE (0) while blocked/parked/stopped (pin_depth={}, epoch={})",
                participant.pin_depth(),
                participant.pinned_epoch()
            );
        }
    }

    /// Fail-closed release-build invariant check (N1): evaluator paths that
    /// read Lisp heap state, variables, buffer-local values, or run hooks
    /// (such as `maybe_quit_slow`, `service_pending_non_quit_signals_slow`,
    /// and `has_pending_quit_char_for_read_char`) MUST execute while this
    /// `Context`'s QSBR participant is actively pinned (NOT `EPOCH_INACTIVE`).
    ///
    /// Cost: one cheap local field read (`pin_depth == 0`) on an already-cold
    /// path, active in both debug and release builds.
    #[inline]
    pub(crate) fn assert_reclaim_pinned_for_heap_access(&self, site: &'static str) {
        let participant = self.reclaim_participant.as_deref().unwrap_or_else(|| {
            panic!(
                "G6 N1/B.1 invariant violated at {site}: Context has no ReclaimParticipant while accessing Lisp heap/variables/hooks"
            )
        });
        assert!(
            !participant.is_inactive(),
            "G6 N1 invariant violated at {site}: Context ReclaimParticipant must be pinned while accessing Lisp heap/variables/hooks (pin_depth={}, epoch={})",
            participant.pin_depth(),
            participant.pinned_epoch()
        );
        #[cfg(any(test, feature = "test-support"))]
        RECLAIM_PINNED_HEAP_ACCESS_CHECKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Re-pin Main / this `Context`'s QSBR participant after resuming from a
    /// blocking wait, park, or stop acknowledgement (G6 / F6).
    #[inline]
    pub(crate) fn resume_reclaim_after_park(&mut self, saved_depth: u32) {
        let Some(participant) = self.reclaim_participant.as_deref_mut() else {
            return;
        };
        if participant.pin_depth() == saved_depth {
            return;
        }
        participant.resume_from_park(saved_depth);
    }

    /// Central F6 blocking-wait RAII wrapper for pure OS blocking waits
    /// (`sleep`, channel `recv`/`recv_timeout`, `libc::poll`, `JoinHandle::join`)
    /// (Item 3 / N1).
    ///
    /// Transitions this `Context`'s QSBR participant to `EPOCH_INACTIVE (0)`
    /// (failing closed in release on nested pins), asserts F6 inactivity, runs
    /// `f(&ReclaimSuspendedToken)` without handing `&mut Context` into the
    /// unpinned window, and restores the prior pin on normal return OR panic
    /// unwind.
    #[doc(hidden)]
    #[inline]
    pub fn with_reclaim_suspended_for_os_wait<R>(
        &mut self,
        site: &'static str,
        f: impl FnOnce(&ReclaimSuspendedToken) -> R,
    ) -> R {
        let saved_depth = self.suspend_reclaim_for_park();
        self.assert_reclaim_inactive_for_park(site);
        let _guard = ReclaimSlotWaitGuard::new(&mut self.reclaim_participant, saved_depth);
        let token = ReclaimSuspendedToken(std::marker::PhantomData);
        f(&token)
    }

    /// Central F6 blocking-wait RAII wrapper for OS process-poller waits
    /// (`ProcessWaitBackend::wait_for_events_snapshot`) (Item 3 / N1 / B.5).
    ///
    /// Disjointly borrows `self.reclaim_participant` (suspending to
    /// `EPOCH_INACTIVE`) and `&self.processes.wait_backend` (pure OS poller
    /// fd/latch handle holding ZERO `Process` records and ZERO Lisp `Value`s),
    /// restoring the pin on return or unwind.
    #[doc(hidden)]
    #[inline]
    pub fn with_reclaim_suspended_for_wait_backend<R>(
        &mut self,
        site: &'static str,
        f: impl FnOnce(&self::data::process_state::ProcessWaitBackend) -> R,
    ) -> R {
        let saved_depth = self.suspend_reclaim_for_park();
        self.assert_reclaim_inactive_for_park(site);
        let _guard = ReclaimSlotWaitGuard::new(&mut self.reclaim_participant, saved_depth);
        f(&self.processes.wait_backend)
    }

    /// Suspend (Main) or unregister (non-Main Green Baton worker) this
    /// `Context`'s QSBR participant across `green_park_impl` so parked Baton
    /// workers neither hold back `min_pinned` nor inflate `registered_count`
    /// above 1 (Item 4).
    #[inline]
    pub(crate) fn suspend_reclaim_for_green_park(&mut self, is_main: bool) -> ParkedReclaimState {
        if is_main {
            let saved = self.suspend_reclaim_for_park();
            self.assert_reclaim_inactive_for_park("green_park_impl");
            return ParkedReclaimState::Suspended(saved);
        }
        #[cfg(test)]
        if matches!(
            self.f6_park_fault_mode_for_test(),
            F6ParkFaultModeForTest::SkipSuspendAssert
                | F6ParkFaultModeForTest::SkipSuspendForDeadlockProbe
        ) {
            let saved = self
                .reclaim_participant
                .as_deref()
                .map_or(0, |p| p.pin_depth());
            self.assert_reclaim_inactive_for_park("green_park_impl");
            return ParkedReclaimState::Suspended(saved);
        }
        let Some(mut participant) = self.reclaim_participant.take() else {
            return ParkedReclaimState::None;
        };
        let saved = participant.suspend_for_park();
        // Dropping `participant` unregisters the parked Baton worker
        // (`registered_count -= 1`) and hands off any pending retired entries.
        drop(participant);
        ParkedReclaimState::UnregisteredBaton {
            was_pinned: saved > 0,
        }
    }

    /// Restore Main's suspended pin or re-register a waking Green Baton worker's
    /// QSBR participant after `green_park_impl` (Item 4).
    #[inline]
    pub(crate) fn resume_reclaim_after_green_park(&mut self, state: ParkedReclaimState) {
        match state {
            ParkedReclaimState::None => {}
            ParkedReclaimState::Suspended(saved) => self.resume_reclaim_after_park(saved),
            ParkedReclaimState::UnregisteredBaton { was_pinned } => {
                let mut p = self.tagged_heap.reclaim_registry().register_main();
                if was_pinned {
                    p.enter_pin();
                }
                self.reclaim_participant = Some(Box::new(p));
            }
        }
    }
    #[cfg(test)]
    #[inline]
    pub(crate) fn f6_park_fault_mode_for_test(&self) -> F6ParkFaultModeForTest {
        match self
            .reclaim_participant
            .as_deref()
            .map_or(0, |p| p.f6_park_fault_mode_for_test())
        {
            1 => F6ParkFaultModeForTest::SkipSuspendAssert,
            2 => F6ParkFaultModeForTest::SkipSuspendForDeadlockProbe,
            _ => F6ParkFaultModeForTest::Normal,
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn set_f6_park_fault_mode_for_test(
        &mut self,
        mode: F6ParkFaultModeForTest,
    ) -> F6ParkFaultModeForTest {
        let code = match mode {
            F6ParkFaultModeForTest::Normal => 0,
            F6ParkFaultModeForTest::SkipSuspendAssert => 1,
            F6ParkFaultModeForTest::SkipSuspendForDeadlockProbe => 2,
        };
        let prev = self
            .reclaim_participant_mut()
            .set_f6_park_fault_mode_for_test(code);
        match prev {
            1 => F6ParkFaultModeForTest::SkipSuspendAssert,
            2 => F6ParkFaultModeForTest::SkipSuspendForDeadlockProbe,
            _ => F6ParkFaultModeForTest::Normal,
        }
    }
}

/// Zero-sized `!Send`/`!Sync` capability token minted exclusively inside
/// [`Context::with_reclaim_suspended_for_os_wait`] (G6 / N1).
///
/// Passing this token instead of `&mut Context` narrows the unpinned closure
/// signature so it receives no direct `Context` borrow and exposes typed
/// blocking OS primitives (`sleep`, `join_thread`, `recv_mpsc`,
/// `recv_crossbeam`, `recv_crossbeam_timeout`, `read_to_end`, `read_line`)
/// that can only be invoked while QSBR reclamation is suspended. Helper
/// functions that perform blocking waits from the evaluator accept
/// `&ReclaimSuspendedToken` so calling them with a pinned `Context` is a
/// compile-time error.
///
/// Deliberately non-`Copy` / non-`Clone` / `!Send` / `!Sync` with a private
/// field so external code cannot forge a token.
#[doc(hidden)]
pub struct ReclaimSuspendedToken(std::marker::PhantomData<*const ()>);

impl ReclaimSuspendedToken {
    /// Block the current thread for `duration` while QSBR reclamation is
    /// suspended.
    #[inline]
    pub fn sleep(&self, duration: std::time::Duration) {
        std::thread::sleep(duration);
    }

    /// Join an OS thread handle while QSBR reclamation is suspended.
    #[inline]
    pub fn join_thread<T>(&self, handle: std::thread::JoinHandle<T>) -> std::thread::Result<T> {
        handle.join()
    }

    /// Receive from a `std::sync::mpsc::Receiver` while QSBR reclamation is
    /// suspended.
    #[inline]
    pub fn recv_mpsc<T>(
        &self,
        rx: &std::sync::mpsc::Receiver<T>,
    ) -> Result<T, std::sync::mpsc::RecvError> {
        rx.recv()
    }

    /// Receive from a `crossbeam_channel::Receiver` while QSBR reclamation is
    /// suspended.
    #[inline]
    pub fn recv_crossbeam<T>(
        &self,
        rx: &crossbeam_channel::Receiver<T>,
    ) -> Result<T, crossbeam_channel::RecvError> {
        rx.recv()
    }

    /// Receive with timeout from a `crossbeam_channel::Receiver` while QSBR
    /// reclamation is suspended.
    #[inline]
    pub fn recv_crossbeam_timeout<T>(
        &self,
        rx: &crossbeam_channel::Receiver<T>,
        timeout: std::time::Duration,
    ) -> Result<T, crossbeam_channel::RecvTimeoutError> {
        rx.recv_timeout(timeout)
    }

    /// Read all bytes from `reader` into `buf` while QSBR reclamation is
    /// suspended.
    #[inline]
    pub fn read_to_end<R: std::io::Read>(
        &self,
        reader: &mut R,
        buf: &mut Vec<u8>,
    ) -> std::io::Result<usize> {
        reader.read_to_end(buf)
    }

    /// Read a line from `reader` into `buf` while QSBR reclamation is
    /// suspended.
    #[inline]
    pub fn read_line<R: std::io::BufRead>(
        &self,
        reader: &mut R,
        buf: &mut String,
    ) -> std::io::Result<usize> {
        reader.read_line(buf)
    }

    /// Mint a scoped test-only token without creating a full [`Context`] when
    /// testing pure OS helpers that require `&ReclaimSuspendedToken`.
    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn with_for_test<R>(f: impl FnOnce(&Self) -> R) -> R {
        let token = Self(std::marker::PhantomData);
        f(&token)
    }
}

/// Shared RAII guard that restores a `Context`'s QSBR `ReclaimParticipant`
/// pin depth on normal return or panic unwind after suspending it across a
/// blocking wait.
pub(crate) struct ReclaimSlotWaitGuard<'a> {
    participant: &'a mut Option<Box<neovm_value::tagged::gc::ReclaimParticipant>>,
    saved_depth: u32,
}

impl<'a> ReclaimSlotWaitGuard<'a> {
    #[inline]
    pub(crate) fn new(
        participant: &'a mut Option<Box<neovm_value::tagged::gc::ReclaimParticipant>>,
        saved_depth: u32,
    ) -> Self {
        Self {
            participant,
            saved_depth,
        }
    }
}

impl Drop for ReclaimSlotWaitGuard<'_> {
    fn drop(&mut self) {
        if let Some(participant) = self.participant.as_deref_mut()
            && participant.pin_depth() != self.saved_depth
        {
            participant.resume_from_park(self.saved_depth);
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
static RECLAIM_PINNED_HEAP_ACCESS_CHECKS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Number of pinned-reclaim heap-access checks executed (N1 test helper).
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn reclaim_pinned_heap_access_checks_for_test() -> usize {
    RECLAIM_PINNED_HEAP_ACCESS_CHECKS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Saved QSBR participant state across `green_park_impl`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParkedReclaimState {
    None,
    Suspended(u32),
    UnregisteredBaton { was_pinned: bool },
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum F6ParkFaultModeForTest {
    /// Normal production behavior: suspend to `EPOCH_INACTIVE` and enforce the
    /// central F6 `assert!`.
    Normal,
    /// Negative control (assert check): skip the `EPOCH_INACTIVE` transition
    /// so the central F6 `assert!` fires on park/stop entry.
    SkipSuspendAssert,
    /// Negative control (backpressure deadlock probe): skip the
    /// `EPOCH_INACTIVE` transition AND suppress the `assert!` so tests can
    /// observe the deterministic backpressure stall.
    SkipSuspendForDeadlockProbe,
}

// A mutex does not make the host hooks, Rc leases or TLS views transferable.
static_assertions::assert_not_impl_any!(Context: Send, Sync);
// Construction state must fit the single trailing byte without growing
// Context or shifting its pinned native/JIT ABI.
static_assertions::const_assert_eq!(
    std::mem::size_of::<Option<super::load::LoadupDumpMode>>(),
    1
);

/// Whether Lisp forms may still be evaluated in this session.
///
/// # Why this is a state here and is not one in GNU
///
/// GNU's `Fkill_emacs` (src/emacs.c:2954-3088) is declared
/// `attributes: noreturn` (:2974).  Its whole body is `safe_run_hooks
/// (Qkill_emacs_hook)` (:3015-3021), `shut_down_emacs` (:3028) and
/// `exit (exit_code)`.  **It never touches the specpdl.**  So every
/// `unwind-protect` cleanup form between the `kill-emacs` call and the top
/// level is ABANDONED: GNU's exit is an `exit(2)`, not a nonlocal exit, and
/// `unbind_to` is never reached for those frames.
///
/// That is load-bearing for `lisp/startup.el:784-818` (GNU `:774-808`), which is one
/// `unwind-protect` whose body is `(command-line)` and whose cleanup ends in
/// `(unless inhibit-startup-hooks (run-hooks 'emacs-startup-hook
/// 'term-setup-hook))`.  `command-line` ends every batch session at `:1757` (GNU `:1739`)
/// with `(if noninteractive (kill-emacs t))`, so **GNU never runs
/// `emacs-startup-hook` in `--batch`.**
///
/// This port cannot exit from inside the evaluator the way GNU exits from
/// inside a subr: control has to walk back out to `main`, so the specpdl
/// really is drained ([`Context::drain_unwind_to`]).  That makes the interval
/// between `kill-emacs` and the process exit a *state*, where GNU has none,
/// and this enum is that state's name.
///
/// # The invariant
///
/// [`Context::lisp_execution`] is the only place the state is derived, and
/// [`Context::unbind_to_result`]'s `SpecBinding::UnwindProtect` arm is the only
/// place a cleanup form is evaluated -- it matches on this enum exhaustively.
/// A third session state therefore cannot be added without deciding, at
/// compile time, whether Lisp still runs in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LispExecution {
    /// No shutdown has been requested.  GNU is still below `Fkill_emacs` and
    /// `unbind_to` runs cleanup forms: GNU `eval.c:3921-3945`.
    Live,
    /// A [`ShutdownRequest`] is recorded, so GNU has already called `exit`.
    /// Nothing written in Lisp anywhere can run again in this session.
    ExitedAlready,
}

#[derive(Clone, Copy, Debug)]
struct GcRuntimeSettingsCache {
    gc_cons_threshold_bytes: usize,
    gc_cons_percentage: Option<f64>,
    memory_full: GcMemoryPressure,
    /// The four Lisp variables the threshold formula reads, resolved against
    /// the LIVE interner on every settings refresh (rare) instead of through
    /// process-lifetime `cached_symbol_id!` OnceLocks: these ids are first
    /// needed while activating a Context, which can precede a pdump load that
    /// remaps symbol ids, and four `intern()` lookups at GC time cost nothing.
    /// (Defensive: the 2026-08-28 "gc-cons-threshold ignored in --batch" bug
    /// turned out to be the startup GC ceiling never released in
    /// noninteractive sessions — see `configure_gnu_startup_state`.) `None`
    /// until first resolved.
    syms: Option<GcSettingSyms>,
    /// The exclusive owning mutator publishes a pinned stack activation only
    /// during a synchronous GC-inhibited callback. It restores the previous
    /// pointer before the activation dies; Context transfers occur outside
    /// that borrowed scope. No process or thread-local Lisp state is added.
    hash_test_accounting: HashTestGcAccountingSlot,
}

/// One Context-owned accounting pointer and a sticky live-settings fallback.
/// Only the exclusive owning mutator updates this slot. The low address bit
/// records that a GC variable acquired an alias or localized redirect; it is
/// retained while nested guards replace and restore the aligned stack pointer.
/// `map_addr` preserves pointer provenance, and all readers remove the bit
/// before forming a `NonNull` or dereferencing the accounting. No Lisp state
/// is shared between independent mutators. Keeping one pointer word preserves
/// the runtime-settings cache's size and its word-sized discriminant niche.
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
struct HashTestGcAccountingSlot(*mut neovm_value::hashtab::HashTestGcInhibitAccounting);

impl HashTestGcAccountingSlot {
    #[doc(hidden)]
    pub const NEEDS_LIVE_SETTINGS: usize = 1;

    #[inline]
    #[doc(hidden)]
    pub fn accounting(
        self,
    ) -> Option<std::ptr::NonNull<neovm_value::hashtab::HashTestGcInhibitAccounting>> {
        std::ptr::NonNull::new(
            self.0
                .map_addr(|address| address & !Self::NEEDS_LIVE_SETTINGS),
        )
    }

    #[inline]
    #[doc(hidden)]
    pub fn replace_accounting(
        &mut self,
        pointer: Option<std::ptr::NonNull<neovm_value::hashtab::HashTestGcInhibitAccounting>>,
    ) -> Option<std::ptr::NonNull<neovm_value::hashtab::HashTestGcInhibitAccounting>> {
        let previous = self.accounting();
        let visibility = self.0.addr() & Self::NEEDS_LIVE_SETTINGS;
        self.0 = pointer
            .map_or(std::ptr::null_mut(), std::ptr::NonNull::as_ptr)
            .map_addr(|address| address | visibility);
        previous
    }

    #[inline]
    #[doc(hidden)]
    pub fn needs_live_settings(self) -> bool {
        self.0.addr() & Self::NEEDS_LIVE_SETTINGS != 0
    }

    #[inline]
    #[doc(hidden)]
    pub fn mark_live_settings(&mut self) {
        self.0 = self
            .0
            .map_addr(|address| address | Self::NEEDS_LIVE_SETTINGS);
    }
}

impl Default for HashTestGcAccountingSlot {
    fn default() -> Self {
        Self(std::ptr::null_mut())
    }
}

const _: () = {
    assert!(std::mem::align_of::<neovm_value::hashtab::HashTestGcInhibitAccounting>() >= 2);
    assert!(std::mem::size_of::<HashTestGcAccountingSlot>() == std::mem::size_of::<usize>());
};

/// The Context-owned cache's two memory-pressure states. The word-sized
/// discriminant preserves the former `Option<u64>`'s large invalid-tag niche:
/// that niche determines where Rust places this cache inside `Context`.
/// Independent mutators read and refresh their own cache; no state is shared.
#[repr(u64)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GcMemoryPressure {
    Normal = 0,
    Full = 1,
}

impl GcMemoryPressure {
    #[inline]
    #[doc(hidden)]
    pub fn from_full(full: bool) -> Self {
        if full { Self::Full } else { Self::Normal }
    }

    #[inline]
    #[doc(hidden)]
    pub fn is_full(self) -> bool {
        self == Self::Full
    }
}

/// See [`GcRuntimeSettingsCache::syms`].
#[derive(Clone, Copy, Debug)]
struct GcSettingSyms {
    /// Id zero is permanently `nil`; the distinct `gc-cons-threshold`
    /// symbol cannot have that id. Its null niche keeps `Option<Self>` at
    /// four symbol words, making room for the accounting pointer without
    /// growing the cache or moving Context's baked JIT field offsets.
    threshold: std::num::NonZeroU32,
    percentage: SymId,
    memory_full: SymId,
    startup_ceiling: SymId,
}

impl GcSettingSyms {
    #[doc(hidden)]
    pub fn resolve() -> Self {
        Self {
            threshold: std::num::NonZeroU32::new(intern("gc-cons-threshold").to_raw())
                .expect("gc-cons-threshold is distinct from the nil symbol"),
            percentage: intern("gc-cons-percentage"),
            memory_full: intern("memory-full"),
            startup_ceiling: intern("neomacs--startup-gc-ceiling-active"),
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn threshold(self) -> SymId {
        // SAFETY: round-trip: NonZero niche of an interned symbol id (peer seal N8).
        unsafe { SymId::from_raw(self.threshold.get()) }
    }

    #[doc(hidden)]
    pub fn all(&self) -> [SymId; 4] {
        [
            self.threshold(),
            self.percentage,
            self.memory_full,
            self.startup_ceiling,
        ]
    }

    #[doc(hidden)]
    pub fn contains(&self, sym_id: SymId) -> bool {
        sym_id == self.threshold()
            || sym_id == self.percentage
            || sym_id == self.memory_full
            || sym_id == self.startup_ceiling
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<Option<GcSettingSyms>>() == 16);
    assert!(std::mem::size_of::<GcMemoryPressure>() == 8);
    assert!(std::mem::size_of::<GcRuntimeSettingsCache>() == 56);
    assert!(std::mem::align_of::<GcRuntimeSettingsCache>() == 8);
};

impl Default for GcRuntimeSettingsCache {
    fn default() -> Self {
        Self {
            gc_cons_threshold_bytes: GC_DEFAULT_THRESHOLD_BYTES,
            gc_cons_percentage: Some(0.1),
            memory_full: GcMemoryPressure::Normal,
            syms: None,
            hash_test_accounting: HashTestGcAccountingSlot::default(),
        }
    }
}

pub(crate) enum RequirePlan {
    Return(Value),
    Load {
        sym_id: SymId,
        name: String,
        /// The name GNU's `Frequire` hands the loader: FILENAME when the
        /// caller passed one, otherwise `Fsymbol_name (feature)` (`src/fns.c`)
        /// -- never a resolved path.  `Fload` relativizes the `load-history`
        /// entry against THIS name under `purify-flag` and pushes it onto
        /// `preloaded-file-list`, so collapsing it into `found` is what bakes
        /// a build-tree path into a dump.
        requested: neovm_value::heap_types::LispString,
        /// Where the search actually landed -- GNU's `found`.
        found: neovm_value::heap_types::LispString,
        path: std::path::PathBuf,
        missing_file: super::load::MissingFilePolicy,
    },
}

pub(crate) fn plan_require_in_context(
    eval: &mut Context,
    feature: Value,
    filename: Option<Value>,
    noerror: Option<Value>,
) -> Result<RequirePlan, Flow> {
    let mode = eval.symbol_mode();
    eval.refresh_features_from_variable();
    // Use symbol_id to transparently handle symbol-with-pos wrappers.
    let sym_id = super::builtins::symbols::symbol_id(&feature, mode).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), feature],
        )
    })?;
    let name = resolve_sym(sym_id).to_owned();
    if eval.features.contains(&sym_id) {
        return Ok(RequirePlan::Return(feature));
    }

    // GNU Emacs fns.c:Frequire tracks recursive requires in
    // require_nesting_list, but it does not treat an in-progress require as a
    // provided feature.  Recursive require is legitimate up to GNU's guard.
    let nesting = eval
        .require_stack
        .iter()
        .filter(|stacked_sym_id| **stacked_sym_id == sym_id)
        .count();
    if nesting > 3 {
        return Err(signal(
            "error",
            vec![Value::string(format!(
                "Recursive `require' for feature `{name}'"
            ))],
        ));
    }

    // GNU keys MUST-SUFFIX off whether a FILENAME was supplied, not off its value.
    let filename_given = matches!(&filename, Some(value) if !value.is_nil());
    let missing_file = super::load::MissingFilePolicy::from_noerror(
        noerror.as_ref().is_some_and(|value| value.is_truthy()),
    );
    let requested = match filename {
        Some(v) if v.is_nil() => neovm_value::heap_types::LispString::from_utf8(&name),
        Some(v) if v.is_string() => v.as_lisp_string().expect("checked string").clone(),
        Some(other) => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), other],
            ));
        }
        None => neovm_value::heap_types::LispString::from_utf8(&name),
    };
    let requirement = super::load::LoadSuffixRequirement::for_require(filename_given);

    let mut roots = crate::emacs_core::eval::data::file_coding::FileCodingRoots::enter(eval);
    roots.root_value(feature);
    roots.root_string_properties(&requested);
    if let Some(v) = filename {
        roots.root_value(v);
    }
    if let Some(v) = noerror {
        roots.root_value(v);
    }

    match super::load::resolve_load_path_file_in_context(roots.context(), &requested, requirement)?
    {
        Some(resolved) => Ok(RequirePlan::Load {
            sym_id,
            name,
            requested,
            found: resolved.found,
            path: resolved.os_path,
            missing_file,
        }),
        None => {
            if missing_file == super::load::MissingFilePolicy::ReturnNil {
                return Ok(RequirePlan::Return(Value::NIL));
            }
            Err(super::load::cannot_open_load_file_signal(&requested))
        }
    }
}

pub(crate) fn finish_require_in_state(
    features: &[SymId],
    sym_id: SymId,
    name: &str,
    loaded_path: Option<&Path>,
) -> EvalResult {
    if features.contains(&sym_id) {
        Ok(Value::from_sym_id(intern(name)))
    } else {
        let message = if let Some(path) = loaded_path {
            format!(
                "Loading file {} failed to provide feature '{}'",
                path.display(),
                name
            )
        } else {
            format!("Required feature '{}' was not provided", name)
        };
        Err(signal("error", vec![Value::string(message)]))
    }
}

pub(crate) fn parse_eval_lexical_arg(arg: Option<Value>) -> Result<(bool, Option<Value>), Flow> {
    // GNU eval.c Feval (src/eval.c:2527):
    //   specbind(Qinternal_interpreter_environment,
    //            CONSP(lexical) || NILP(lexical) ? lexical : list_of_t);
    //
    // GNU ALWAYS specbinds — no case leaves the environment untouched.
    // We must always return Some(...) so the caller saves/restores lexenv.
    let Some(arg) = arg else {
        // No LEXICAL arg: clear lexical env (dynamic mode).
        return Ok((false, Some(Value::NIL)));
    };
    if arg.is_nil() {
        // LEXICAL is nil: clear lexical env (dynamic mode).
        return Ok((false, Some(Value::NIL)));
    }

    // Non-nil atom (like t) => lexical mode, env = (t)  [the list!]
    if !arg.is_cons() {
        // GNU `list1 (Qt)`: one cons, no heap vector (this runs once per
        // `(eval FORM t)` — 3,923 times per org font-lock op).
        return Ok((true, Some(Value::list_from_slice(&[Value::T]))));
    };

    // Cons (alist) => lexical mode, env = the alist
    if list_to_vec(&arg).is_none() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), arg],
        ));
    }

    Ok((true, Some(arg)))
}

fn lexical_binding_default(vars: VariableView<'_>) -> bool {
    vars.value_without_buffer(BufferlessAccess::ExplicitDefault, lexical_binding_symbol())
        .is_some_and(|v| v.is_truthy())
}

#[inline]
fn top_level_lexenv_sentinel() -> Value {
    Value::list(vec![Value::T])
}

#[inline]
fn lexenv_is_active(lexenv: Value) -> bool {
    !lexenv.is_nil()
}

#[inline]
fn is_top_level_lexenv_sentinel(lexenv: Value) -> bool {
    lexenv.is_cons() && lexenv.cons_car().is_t() && lexenv.cons_cdr().is_nil()
}

pub(crate) struct ActiveEvalLexicalArgState {
    specpdl_count: usize,
}

pub(crate) fn begin_eval_with_lexical_arg_in_state(
    lexenv: &mut Value,
    specpdl: &mut Vec<SpecBinding>,
    lexical_arg: Option<Value>,
) -> Result<ActiveEvalLexicalArgState, Flow> {
    let (_use_lexical, lexenv_value) = parse_eval_lexical_arg(lexical_arg)?;
    // Mirrors GNU eval.c Feval:
    //   specbind(Qinternal_interpreter_environment, new_env);
    //   return unbind_to(count, eval_sub(form));
    //
    // We push a SpecBinding::LexicalEnv entry (saving the old lexenv)
    // and set lexenv to the new value. unbind_to restores it
    // automatically, providing unwind-safe cleanup on non-local exits.
    let specpdl_count = specpdl.len();
    if let Some(env) = lexenv_value {
        let old_lexenv = *lexenv;
        self::specpdl::push_specpdl_entry_with(specpdl, || SpecBinding::LexicalEnv { old_lexenv });
        *lexenv = env;
    }
    Ok(ActiveEvalLexicalArgState { specpdl_count })
}

pub(crate) fn finish_eval_with_lexical_arg_in_state(
    lexenv: &mut Value,
    specpdl: &mut Vec<SpecBinding>,
    state: ActiveEvalLexicalArgState,
) {
    // Mirrors GNU: unbind_to(count, result) which pops the
    // SpecBinding::LexicalEnv entry and restores self.lexenv.
    while specpdl.len() > state.specpdl_count {
        let binding = specpdl.pop().unwrap();
        match binding {
            SpecBinding::LexicalEnv { old_lexenv } => {
                *lexenv = old_lexenv;
            }
            other => {
                // Should not happen — begin only pushes LexicalEnv.
                // Put it back if it does.
                specpdl.push(other);
                break;
            }
        }
    }
}

pub(crate) struct ActiveLambdaCallState {
    specpdl_count: usize,
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) struct ActiveMacroExpansionScopeState {
    saved_specpdl_len: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct EvalTempRootScopeState {
    saved_len: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SequenceTempRootScopeState {
    eval_base: usize,
    call_base: usize,
}

/// Where one body sequence's transient roots live in the two arenas.
///
/// Four indices, `Copy`: pushing and popping a sequence frame no longer
/// constructs and drops two `SmallVec`s per `progn`.
#[derive(Clone, Copy, Debug)]
struct SequenceTempRootFrame {
    /// `eval_temp_roots.len()` at push: the pop floor.
    eval_base: usize,
    /// Floor of this frame's retained let/let* temps run.  A returned
    /// special form's temps stay visible to the rest of the sequence: Neo's
    /// own deterministic, conservative retention rule (the enclosing
    /// sequence owns the run until the sequence ends), not an emulation of
    /// any particular GNU stack-slot state.
    let_floor: usize,
    /// Length of that run.
    let_len: usize,
    /// `eval_call_roots.len()` at push.  This frame's call-argument run is
    /// `eval_call_roots[call_base..]`, so its length is implicit and the
    /// recorder never writes the frame back.
    call_base: usize,
}

#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct VmRootScopeState {
    pushed_vm_root_frame: bool,
    saved_vm_root_frame_len: Option<usize>,
}

/// Opaque specpdl depth token for the edit host (PEER-RULING-STAGE3 C3):
/// edit code counts dynamic bindings only through
/// `EditHost::specpdl_index`, never a raw `usize`, so it can neither
/// mint a count nor do arithmetic on one.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct SpecpdlCount {
    count: usize,
}

/// Opaque GcRoot suffix mark for the edit host (PEER-RULING-STAGE3 C3):
/// minted only by `EditHost::save_specpdl_roots`, consumed only by
/// `EditHost::restore_specpdl_roots`.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct SpecpdlRootScopeState {
    saved_len: usize,
}

/// Handle to an updatable specpdl GcRoot entry; see
/// [`Context::push_specpdl_root_slot`]. Opaque to edit code
/// (PEER-RULING-STAGE3 C3): minted by `EditHost::push_specpdl_root_slot`,
/// re-pointed by `EditHost::set_specpdl_root_slot`.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct SpecpdlRootSlot {
    index: usize,
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn bind_lexical_value_rooted_in_specpdl(
    lexenv: &mut Value,
    specpdl: &mut Vec<SpecBinding>,
    sym: SymId,
    value: Value,
) {
    specpdl.push(SpecBinding::GcRoot { value });
    let binding = Value::make_cons(Value::from_sym_id(sym), value);
    match specpdl.last_mut() {
        Some(SpecBinding::GcRoot { value }) => *value = binding,
        other => panic!("expected temporary specpdl gc root entry, got {other:?}"),
    }
    *lexenv = Value::make_cons(binding, *lexenv);
    match specpdl.pop() {
        Some(SpecBinding::GcRoot { .. }) => {}
        other => panic!("expected temporary specpdl gc root entry, got {other:?}"),
    }
}

/// Heap-wide quit-dispatch inhibit. GNU has one `garbage_collection_inhibited`.
/// A per-Context depth does not stop another thread's collector from freeing
/// the dispatching thread's raw locals. Every collector entry reads this.
static QUIT_DISPATCH_GC_INHIBIT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// True while any thread holds [`GcInhibitGuard::enter_quit_dispatch`].
#[inline]
pub(crate) fn quit_dispatch_gc_inhibited() -> bool {
    QUIT_DISPATCH_GC_INHIBIT.load(std::sync::atomic::Ordering::Acquire) != 0
}

/// Panic-safe scope for [`Context::gc_inhibit_depth`]: construction increments
/// the depth, `Drop` decrements it, so the inhibition rebalances even when the
/// wrapped code unwinds — a leaked increment would disable safe-point GC for
/// the rest of the session once panics become catchable. Same ctor-sets /
/// Drop-restores shape as
/// [`neovm_value::symbol::ObarraySymbolCellSkipGuard`]. The guard holds
/// the only live `&mut Context` for its scope; reach it via
/// [`GcInhibitGuard::context`].
///
/// [`Self::enter_quit_dispatch`] also bumps [`QUIT_DISPATCH_GC_INHIBIT`], so a
/// collector on any thread refuses to run while quit-dispatch Lisp holds raw
/// values. The second field is that heap bump.
pub(crate) struct GcInhibitGuard<'a>(&'a mut Context, bool);

impl<'a> GcInhibitGuard<'a> {
    #[doc(hidden)]
    pub fn enter(cx: &'a mut Context) -> Self {
        cx.gc_inhibit_depth += 1;
        Self(cx, false)
    }

    /// Quit dispatch (`probably_quit`'s `inhibit_garbage_collection`).
    ///
    /// The only constructor that authorizes [`Self::dispatch_quit`].
    #[doc(hidden)]
    pub fn enter_quit_dispatch(cx: &'a mut Context) -> Self {
        QUIT_DISPATCH_GC_INHIBIT.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        cx.gc_inhibit_depth += 1;
        Self(cx, true)
    }

    #[doc(hidden)]
    pub fn context(&mut self) -> &mut Context {
        self.0
    }
}

impl Drop for GcInhibitGuard<'_> {
    fn drop(&mut self) {
        self.0.gc_inhibit_depth -= 1;
        if self.1 {
            let prev = QUIT_DISPATCH_GC_INHIBIT.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
            debug_assert!(prev > 0, "quit-dispatch inhibit dropped below zero");
        }
    }
}

/// Panic-safe scope for [`Context::unwind_cleanup_depth`], the flag that stops
/// `throw-on-input` polling from throwing out of an `unwind-protect` cleanup
/// body. Construction increments, `Drop` decrements, so a cleanup body that
/// unwinds cannot leave the depth stuck nonzero — which would permanently
/// disable `throw-on-input` once panics become catchable. Same shape as
/// [`GcInhibitGuard`].
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct UnwindCleanupGuard<'a> {
    context: &'a mut Context,
    incoming_eval_depth: Option<usize>,
}

impl<'a> UnwindCleanupGuard<'a> {
    #[doc(hidden)]
    pub fn enter(context: &'a mut Context, eval_depth: Option<std::num::NonZeroUsize>) -> Self {
        context.unwind_cleanup_depth += 1;
        let incoming_eval_depth =
            eval_depth.map(|depth| std::mem::replace(&mut context.depth, depth.get()));
        Self {
            context,
            incoming_eval_depth,
        }
    }

    #[doc(hidden)]
    pub fn context(&mut self) -> &mut Context {
        self.context
    }
}

impl Drop for UnwindCleanupGuard<'_> {
    fn drop(&mut self) {
        if let Some(depth) = self.incoming_eval_depth {
            self.context.depth = depth;
        }
        self.context.unwind_cleanup_depth -= 1;
    }
}

/// Boundary-entry snapshot of the evaluator state a propagating `Err(Flow)`
/// would have restored frame-by-frame. The module ABI takes one before running
/// Lisp (or module code) under `catch_unwind`; a caught panic skipped all of
/// that per-frame restoration, so [`Context::restore_module_boundary`] replays
/// it wholesale — the same recovery GNU performs in `unwind_to_catch`. The
/// JIT dispatch seam (`CompiledLeaf::invoke_native` in jit/compile.rs) records
/// the same snapshot once per native call, at LEAF entry; a panic contained at
/// a shim boundary (`jit_shim_contain!`) is healed against it through
/// [`Context::restore_jit_shim_boundary`], the truncation-only subset
/// appropriate there.
///
/// Deliberately NOT covered (see the PS-T4 design): `gc_inhibit_depth` /
/// `unwind_cleanup_depth` (Drop-guarded, already rebalanced by the unwind),
/// `MODULE_CTX` (Drop-guarded), and every piece of heap/GC protocol state —
/// in particular `TAGGED_HEAP_CONCURRENT_ACTIVE`, whose recovery point is the
/// `set_tagged_heap` resync, never a catch handler.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct ModuleBoundarySnapshot {
    spec_depth: usize,
    condition_len: usize,
    bc_frames_len: usize,
    bc_buf_len: usize,
    backtrace_args_len: usize,
    eval_temp_roots_len: usize,
    eval_call_roots_len: usize,
    sequence_temp_root_frames_len: usize,
    vm_root_frames_len: usize,
    scratch_gc_roots_len: usize,
    itu_active_frames_len: usize,
    depth: usize,
    bytecode_stack_position: usize,
    lexenv: Value,
    macro_expansion_scope_depth: usize,
}

impl ModuleBoundarySnapshot {
    /// Condition-stack length at the boundary — the base the JIT healing
    /// points compute their truncation floor from (`entry + ours` at the
    /// match shim, `entry` at leaf exit).
    #[doc(hidden)]
    pub fn condition_len(&self) -> usize {
        self.condition_len
    }

    /// Scratch-GC-root depth at the boundary. The module restore truncates
    /// to it directly; the JIT boundary reads it as the leaf-entry floor for
    /// its deferred root sweep (`restore_jit_shim_boundary` itself must NOT
    /// truncate roots — the pending-root-sweep floor in jit/compile.rs owns
    /// that lifecycle).
    #[doc(hidden)]
    pub fn scratch_gc_roots_len(&self) -> usize {
        self.scratch_gc_roots_len
    }
}

/// FrameManager wired for the Lisp runtime: every new frame gets its
/// lface vectors seeded, mirroring GNU init_frame_faces in the frame.c
/// creation paths.
fn lisp_frame_manager() -> FrameManager {
    let mut frames = FrameManager::new();
    frames.set_frame_init_hook(crate::emacs_core::eval::lifecycle::frame_init_hook());
    frames
}

impl Context {
    /// Finish the marker and reclaim native resources on this Context's owner
    /// thread before consuming its stationary allocation.
    ///
    /// Module finalizers and SQLite teardown may block or fail. Automatic Drop
    /// skips those operations; callers use this explicit lifecycle boundary.
    ///
    /// # Errors
    /// Returns `MarkerFinish` if marker completion cannot be established; Drop
    /// retains marker-readable storage and skips native callbacks. Returns
    /// `OutstandingViews` if an extracted storage view prevents exclusive World
    /// reclamation. Those views remain valid; explicit native finalizers are
    /// skipped.
    pub fn shutdown(self: Box<Self>) -> Result<(), ContextShutdownError> {
        self.shutdown_world()
    }

    /// Stop and finish this owner's concurrent marker before orderly teardown.
    ///
    /// This may wait for the marker. Drop instead retains reader-visible
    /// storage when no explicit completion has been established.
    ///
    /// # Errors
    /// Returns an error if the worker completion is missing/disconnected or
    /// collector queues are poisoned. The heap then refuses reclamation.
    pub fn finish_concurrent_mark(
        &mut self,
    ) -> Result<(), neovm_value::tagged::gc::MarkFinishError> {
        self.tagged_heap.finish_concurrent_mark()
    }

    #[doc(hidden)]
    pub fn module_boundary_snapshot(&self) -> ModuleBoundarySnapshot {
        ModuleBoundarySnapshot {
            spec_depth: self.specpdl.len(),
            condition_len: self.condition_stack.len(),
            bc_frames_len: self.bc_frames.len(),
            bc_buf_len: self.bc_buf.len(),
            backtrace_args_len: self.backtrace_args_stack.len(),
            eval_temp_roots_len: self.eval_temp_roots.len(),
            eval_call_roots_len: self.eval_call_roots.len(),
            sequence_temp_root_frames_len: self.sequence_temp_root_frames.len(),
            vm_root_frames_len: self.vm_root_frames.len(),
            scratch_gc_roots_len: save_scratch_gc_roots(),
            itu_active_frames_len: self.itu.active_frames().len(),
            depth: self.depth,
            bytecode_stack_position: self.bytecode_stack_position,
            lexenv: self.lexenv,
            macro_expansion_scope_depth: self.macro_expansion_scope_depth,
        }
    }

    /// Restore the evaluator to `snap` after a panic was caught at a module
    /// boundary. Mirrors GNU `unwind_to_catch`: pop dead handler frames, run
    /// the specpdl unwind (unwind-protect cleanups, binding/buffer/lexenv
    /// restoration), then truncate the bytecode and root side stacks and reset
    /// the scalar depths.
    #[doc(hidden)]
    pub fn restore_module_boundary(&mut self, snap: &ModuleBoundarySnapshot) {
        // A Rust unwind skipped the ITU activation scopes it passed through.
        // Truncate to the boundary's depth, not to empty: a module called
        // from Lisp inside an activation has live frames BELOW this snapshot,
        // and their scopes still own them. The dead frames above name the
        // panicked extent's specpdl and VM state, and the cleanups below run
        // Lisp, so they go before any of them can observe a dead activation.
        self.itu
            .truncate_activation_stack(snap.itu_active_frames_len);
        // Handler frames above the boundary carry resume targets into frames
        // the panic destroyed. Drop them BEFORE running cleanups so a signal
        // raised inside a cleanup can never select a dead resume target.
        self.condition_stack.truncate(snap.condition_len);
        // The cleanups below run Lisp (and GC), and a re-entrant bytecode
        // call charges from the Context mirror: restore the boundary's
        // position BEFORE them, not after. The snapshot was taken at the
        // module boundary, where the caller published the active frame's
        // position.
        self.bytecode_stack_position = snap.bytecode_stack_position;
        // Defense in depth for the `BacktraceNative` contract: a native frame
        // above the boundary may name a call-args slot of a frame the panic
        // destroyed, and the cleanups below run Lisp (and GC). Keep each one's
        // function and drop its words, reading nothing.
        self.forget_native_frame_args_above(snap.spec_depth);
        // `unbind_to_result` returns early (Err) when an unwind-protect
        // cleanup itself signals; the failing entry was already popped, so
        // looping makes progress and terminates. The cleanup's signal has no
        // handler here — recovery swallows it, like GNU dropping a second
        // error raised while unwinding to a catch.
        while self.specpdl.len() > snap.spec_depth {
            let before = self.specpdl.len();
            let _ = self.unbind_to_result(snap.spec_depth);
            if self.specpdl.len() >= before {
                debug_assert!(false, "specpdl unwind must make progress");
                self.specpdl.truncate(snap.spec_depth);
                break;
            }
        }
        self.bc_frames.truncate(snap.bc_frames_len);
        self.bc_buf.truncate(snap.bc_buf_len);
        // Normally already synced by the Backtrace arm of the unwind above;
        // truncate again in case the panic hit between an args push and its
        // owning specpdl entry.
        self.backtrace_args_stack.truncate(snap.backtrace_args_len);
        self.eval_temp_roots.truncate(snap.eval_temp_roots_len);
        self.eval_call_roots.truncate(snap.eval_call_roots_len);
        self.sequence_temp_root_frames
            .truncate(snap.sequence_temp_root_frames_len);
        self.vm_root_frames.truncate(snap.vm_root_frames_len);
        // The panicked extent's skipped scratch-root pops: dead pushes above
        // the boundary would pin their objects forever (and grow without
        // bound over repeated contained panics). The cleanups above have
        // finished — their own scratch usage is balanced — so the entry
        // depth is exact. Safe direction: extra roots only ever pin.
        restore_scratch_gc_roots(snap.scratch_gc_roots_len);
        self.depth = snap.depth;
        self.lexenv = snap.lexenv;
        self.macro_expansion_scope_depth = snap.macro_expansion_scope_depth;
        self.lexenv_assq_cache.clear();
        self.lexenv_special_cache.clear();
    }

    /// Rewrite every `BacktraceNative` entry above DEPTH to its
    /// function-only form, without reading its argument words (see
    /// [`Self::restore_module_boundary`]).
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn forget_native_frame_args_above(&mut self, depth: usize) {
        let from = depth.min(self.specpdl.len());
        for entry in &mut self.specpdl[from..] {
            if let SpecBinding::BacktraceNative { function, .. } = *entry {
                *entry = SpecBinding::Backtrace {
                    function,
                    args: BacktraceArgs::evaluated0(),
                    debug_on_exit: false,
                };
            }
        }
    }

    /// Heal the evaluator after a panic was contained at a JIT-SHIM boundary
    /// (`jit_shim_contain!` in jit/compile.rs): the TRUNCATION subset of
    /// [`restore_module_boundary`] — condition frames, the bytecode and root
    /// side stacks, the scalars, and the lexenv caches — with deliberately
    /// NO specpdl unwind, run against the LEAF-ENTRY snapshot the dispatch
    /// seam (`CompiledLeaf::invoke_native`) recorded once per native call.
    /// Leaf-entry bases suffice because every field here is BALANCED across
    /// each individual shim call the leaf makes (the leaf itself only touches
    /// them through shims, and callee extents restore them on every non-panic
    /// exit) — so its leaf-entry value IS its value at every shim entry.
    ///
    /// Called from the two points that see a contained panic, never from the
    /// catch handler itself (which must stay free of per-call cost and of
    /// lisp/allocation):
    /// - `neovm_jit_match_handler` entry, with `cond_floor = entry + ours`:
    ///   the match shim pops the leaf's own frames by COUNT, so the panicked
    ///   extent's leaked frames above the leaf's own must go, while the
    ///   leaf's own (the `ours` directly on the entry base) must stay.
    /// - the leaf-exit path in `invoke_native`, with `cond_floor = entry`:
    ///   the leaf is dead, everything above its entry goes.
    ///
    /// The panicked extent's specpdl entries — unwind-protect cleanups
    /// included — are NOT unwound here; they are swept by the depth-based
    /// unwind that runs immediately after, at rooted-or-discarded points:
    /// the match shim's `unbind_to`, the leaf-exit parity unwind in
    /// `invoke_native`, or the enclosing frame's cleanup. (Control never
    /// returns to foreign code in the panicked extent — it goes straight
    /// into the signal plumbing, so deferring the unwind is sound.)
    ///
    /// Why each truncation cannot wait for that later unwind:
    /// - `condition_stack` FIRST: `neovm_jit_match_handler` pops the leaf's
    ///   own frames by COUNT, and signal dispatch selects the innermost
    ///   matching frame — leaked frames would desynchronize the count and
    ///   could select a dead resume target.
    /// - `bc_frames`: context-rooted interpreter entries release their frame by
    ///   `pop()`, so panic-skipped entries would permanently corrupt the stack.
    ///   Iterative children instead root in consumed `bc_buf` operands and are
    ///   healed by the following `bc_buf` truncation.
    /// - `bc_buf` + the root side stacks: owned by Rust frames the panic
    ///   destroyed; nothing else would ever pop them (safe-direction leak,
    ///   but unbounded over repeated contained panics).
    /// - surviving backtraces first retain arguments whose `bc_buf` or
    ///   `backtrace_args_stack` storage will be retired. The later cleanup
    ///   can collect and walk these frames, so their original values must
    ///   remain rooted until the deferred specpdl unwind releases them.
    /// - `depth` / `macro_expansion_scope_depth`: managed relatively
    ///   (`+= 1` / `-= 1`); skipped decrements would drift them permanently.
    /// - `lexenv` (+ cache clears): the boundary value is authoritative for
    ///   the continuation, same argument as the module restore.
    ///
    /// Scratch GC roots are deliberately not handled here: on the match path
    /// the generated code's own paired `gc_restore` already swept the
    /// residue (and the dispatch block's live roots must survive), while the
    /// leaf-exit path sweeps them against the recorded entry depth (see the
    /// pending-root-sweep floor in jit/compile.rs).
    #[doc(hidden)]
    pub fn restore_jit_shim_boundary(&mut self, snap: &ModuleBoundarySnapshot, cond_floor: usize) {
        self.condition_stack.truncate(cond_floor);
        self.retain_backtrace_args_for_recovery(snap.bc_buf_len, snap.backtrace_args_len);
        self.bc_frames.truncate(snap.bc_frames_len);
        self.bc_buf.truncate(snap.bc_buf_len);
        self.eval_temp_roots.truncate(snap.eval_temp_roots_len);
        self.eval_call_roots.truncate(snap.eval_call_roots_len);
        self.sequence_temp_root_frames
            .truncate(snap.sequence_temp_root_frames_len);
        self.vm_root_frames.truncate(snap.vm_root_frames_len);
        self.depth = snap.depth;
        self.bytecode_stack_position = snap.bytecode_stack_position;
        self.lexenv = snap.lexenv;
        self.macro_expansion_scope_depth = snap.macro_expansion_scope_depth;
        self.lexenv_assq_cache.clear();
        self.lexenv_special_cache.clear();
    }

    /// True when a panic caught at a module boundary must NOT be contained:
    /// it escaped the collection driver, or poisoned a GC lock — either way
    /// heap invariants are unknown and converting the panic into a Lisp error
    /// would keep a possibly-torn heap mutating. Callers re-raise instead
    /// (aborting at the `extern "C"` shim, i.e. pre-containment behavior).
    /// The JIT shim boundary reuses this probe unchanged.
    #[doc(hidden)]
    pub fn module_panic_recovery_blocked(&self) -> bool {
        self.gc_driver_active || self.tagged_heap.gc_locks_poisoned()
    }
}

impl Context {
    #[doc(hidden)]
    pub fn current_global_map(&self) -> Value {
        self.selected_global_map.value()
    }

    #[doc(hidden)]
    pub fn select_global_map(&mut self, keymap: Value) {
        let mode = self.symbol_mode();
        self.selected_global_map.select(keymap, mode);
    }

    #[inline]
    #[doc(hidden)]
    pub fn subr_dispatch_kind(&self, sym_id: SymId) -> Option<SubrDispatchKind> {
        lookup_global_subr_entry(sym_id).map(|e| e.dispatch_kind)
    }

    #[inline]
    #[doc(hidden)]
    pub fn subr_dispatch_kind_or_builtin(&self, sym_id: SymId) -> SubrDispatchKind {
        self.subr_dispatch_kind(sym_id)
            .unwrap_or(SubrDispatchKind::Builtin)
    }

    #[inline]
    #[doc(hidden)]
    pub fn subr_is_special_form_id(&self, sym_id: SymId) -> bool {
        self.subr_dispatch_kind_or_builtin(sym_id) == SubrDispatchKind::SpecialForm
    }

    #[inline]
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn subr_is_context_callable_id(&self, sym_id: SymId) -> bool {
        self.subr_dispatch_kind_or_builtin(sym_id) == SubrDispatchKind::ContextCallable
    }

    #[inline]
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn has_registered_subr(&self, sym_id: SymId) -> bool {
        lookup_global_subr_entry(sym_id).is_some_and(|e| e.function.is_some())
    }
}

impl Context {
    #[inline]
    #[doc(hidden)]
    pub fn maybe_grow_eval_stack<R>(&mut self, callback: impl FnOnce(&mut Self) -> R) -> R {
        let depth = self.depth;
        if depth < STACK_GROWTH_PROBE_START_DEPTH
            || !depth.is_multiple_of(STACK_GROWTH_PROBE_INTERVAL)
        {
            return callback(self);
        }
        native_stack::maybe_grow_tracking_jit_limit(
            self,
            Self::jit_stack_limit_mut,
            Self::native_stack_probe_mut,
            EVAL_STACK_RED_ZONE,
            EVAL_STACK_SEGMENT,
            callback,
        )
    }

    /// [`Self::maybe_grow_eval_stack`] without its depth sampling, for a cold
    /// path that nests a Rust frame per occurrence whatever the Lisp depth.
    #[cfg(feature = "jit")]
    #[doc(hidden)]
    pub fn grow_eval_stack<R>(&mut self, callback: impl FnOnce(&mut Self) -> R) -> R {
        native_stack::maybe_grow_tracking_jit_limit(
            self,
            Self::jit_stack_limit_mut,
            Self::native_stack_probe_mut,
            EVAL_STACK_RED_ZONE,
            EVAL_STACK_SEGMENT,
            callback,
        )
    }

    /// Whether lexical-binding is currently enabled.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn lexical_binding(&self) -> bool {
        lexenv_is_active(self.lexenv)
    }

    #[doc(hidden)]
    pub fn current_input_mode_tuple(&self) -> (bool, bool, bool, i64) {
        // Batch oracle compatibility: flow-control and meta are fixed to
        // nil/t respectively; quit-char remains mutable like GNU Emacs.
        (self.input_mode_interrupt(), false, true, *self.quit_char)
    }

    #[doc(hidden)]
    pub fn set_input_mode_interrupt(&mut self, interrupt: bool) {
        self.set_input_mode_interrupt_flag(interrupt);
    }

    /// Publish the canonical global (non-`let`, non-buffer-local) values of
    /// `inhibit-quit`, `quit-flag`, and `throw-on-input` to the interim
    /// `QuitRequest::global_quit_flags` mirror (`Release`).
    ///
    /// INTERIM until Step 6a (`PVM-ARCHITECTURE.md` r7 §1, A1/A2).
    #[inline]
    pub(crate) fn sync_global_quit_flags_to_request(&self) {
        let global_non_nil = |id: SymId| {
            self.obarray
                .canonical_value_raw(neovm_value::symbol::CanonicalAccess::STORAGE, id)
                .is_some_and(|v| !v.is_nil())
        };
        self.quit_requested
            .publish_global_quit_flags(neovm_value::quit::GlobalQuitFlags {
                inhibit_quit: global_non_nil(self.inhibit_quit_symbol),
                quit_flag: global_non_nil(self.quit_flag_symbol),
                throw_on_input: global_non_nil(self.throw_on_input_symbol),
            });
    }

    /// True if THIS owner has a per-thread `let` binding in its `OwnerSlab`
    /// or a buffer-local binding for `sym_id`, so its detached view must use
    /// its captured local value rather than the global symbol value.
    #[inline]
    pub(crate) fn has_local_binding_for_quit_symbol(&self, sym_id: SymId) -> bool {
        let has_slab_binding =
            self.obarray
                .thread_projection_of(sym_id)
                .is_some_and(|projection| {
                    let channel = self::owner_bindings::access_channel(
                        &self.edit.buffers,
                        sym_id,
                        projection,
                    );
                    self.owner.slab().is_some_and(|slab| {
                        slab.slot(projection.index(), channel).value().is_some()
                            || (channel != self::owner_bindings::Channel::Default
                                && slab
                                    .slot(
                                        projection.index(),
                                        self::owner_bindings::Channel::Default,
                                    )
                                    .value()
                                    .is_some())
                    })
                });
        let has_buffer_local = self
            .edit
            .buffers
            .current_buffer()
            .is_some_and(|b| b.has_buffer_local_by_sym_id(sym_id));
        has_slab_binding || has_buffer_local
    }

    #[inline]
    #[doc(hidden)]
    pub fn sync_cached_runtime_binding_by_id(&mut self, sym_id: SymId, value: Value) {
        let Some(mirror) = self.host_mirror_of(sym_id) else {
            return;
        };
        match mirror {
            HostMirror::QuitFlag => {
                self.quit_flag = value;
                self.refresh_attention();
                let global_non_nil = self
                    .obarray
                    .canonical_value_raw(neovm_value::symbol::CanonicalAccess::STORAGE, sym_id)
                    .is_some_and(|v| !v.is_nil());
                self.quit_requested.publish_global_quit_flag(global_non_nil);
            }
            HostMirror::InhibitQuit => {
                self.inhibit_quit = value;
                let global_non_nil = self
                    .obarray
                    .canonical_value_raw(neovm_value::symbol::CanonicalAccess::STORAGE, sym_id)
                    .is_some_and(|v| !v.is_nil());
                self.quit_requested
                    .publish_global_inhibit_quit(global_non_nil);
            }
            HostMirror::ThrowOnInput => {
                self.throw_on_input = value;
                self.refresh_attention();
                let global_non_nil = self
                    .obarray
                    .canonical_value_raw(neovm_value::symbol::CanonicalAccess::STORAGE, sym_id)
                    .is_some_and(|v| !v.is_nil());
                self.quit_requested
                    .publish_global_throw_on_input(global_non_nil);
            }
            HostMirror::CompilerFunctionOverrides => {
                let active = value.is_cons();
                if active != self.compiler_function_overrides_active {
                    // The stack-call cache keys on the function epoch; a change
                    // here changes what every symbol resolves to.
                    self.obarray.invalidate_all_function_bindings(
                        neovm_value::symbol::FunctionEpochBump::CompilerOverrides,
                    );
                }
                self.compiler_function_overrides_active = active;
                self.refresh_attention();
            }
            HostMirror::Noninteractive => self.noninteractive = value.is_truthy(),
            HostMirror::SymbolsWithPosEnabled => {
                let enabled = value.is_truthy();
                if enabled != self.symbols_with_pos_enabled {
                    // EQ changes with this dynamic binding. Cache hits remain
                    // branch-free; invalidate both positive and negative answers.
                    self.lexenv_assq_cache.clear();
                    self.lexenv_special_cache.clear();
                    self.coding_systems.invalidate_lookup_cache();
                }
                self.symbols_with_pos_enabled = enabled;
            }
            HostMirror::PrintSymbolsBare => self.print_symbols_bare = value.is_truthy(),
            HostMirror::FrameAlphaLowerLimit => {
                // Any owner's store (setq, let and its unwind) publishes the
                // limit to the World cell the display reads when it applies
                // alpha; GNU reads the variable at that point (xterm.c:6954).
                let limit = self::data::frame_alpha::lower_limit(value);
                self.world_lease()
                    .frame_alpha_lower_limit()
                    .store(limit.to_bits(), std::sync::atomic::Ordering::Release);
            }
            HostMirror::NsConfirmQuit => {
                // AppKit cannot read evaluator-owned Lisp. Publish only the
                // completed store's scalar truth value, including let/unlet;
                // pre-store watcher failures never reach this boundary.
                if self.host_route_tier().is_local() {
                    let _ = self.with_local_display_host(|_ctx, host| {
                        host.set_ns_confirm_quit(value.is_truthy());
                    });
                }
            }
            HostMirror::MaxLispEvalDepth => {
                if let Some(depth) = value.as_fixnum() {
                    self.max_depth = depth.max(100) as usize;
                }
            }
            // Published by `sync_keyboard_runtime_binding_by_id`.
            HostMirror::InputDecodeMap | HostMirror::LocalFunctionKeyMap => {}
        }
    }

    /// Test-only view of the cached `throw-on-input`, so a test can assert the
    /// cache still agrees with the obarray after each write path.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn cached_throw_on_input_for_test(&self) -> Value {
        self.throw_on_input
    }

    /// Publish a completed runtime-variable write to every derived subsystem.
    ///
    /// The obarray/buffer slot is the canonical value.  Evaluator fast fields,
    /// keyboard translation state, GC pacing, and redisplay are projections of
    /// that value and must move together after any `set`/bytecode `varset`.
    /// Keeping that fan-out behind one boundary prevents compiled assignment
    /// from updating the Lisp-visible cell while leaving a stale host cache.
    #[doc(hidden)]
    pub fn publish_runtime_binding_write_by_id(&mut self, sym_id: SymId, value: Value) {
        self.sync_cached_runtime_binding_by_id(sym_id, value);
        self.sync_keyboard_runtime_binding_by_id(sym_id, value);
        self.refresh_gc_runtime_settings_after_change_by_id(sym_id);
        self.mark_redisplay_dirty_if_display_var(sym_id);
    }

    /// The same publication for a caller that has already walked the alias
    /// chain, which the bytecode `varset` path has: `assign_var_id` resolves
    /// the symbol before it decides which cell to write, and then handed the
    /// resolved id to a publisher that resolved it again.  On the call
    /// microbenchmark that second walk ran 404,373 times -- once per variable
    /// write -- to compute its own argument.
    ///
    /// The unresolved entry point above stays for callers that genuinely hold
    /// a possibly-aliased symbol; `try_set_runtime_binding_by_id` is
    /// `pub(crate)` and cannot promise otherwise.
    #[doc(hidden)]
    pub fn publish_runtime_binding_write_by_resolved_id(&mut self, resolved: SymId, value: Value) {
        self.sync_cached_runtime_binding_by_id(resolved, value);
        self.sync_keyboard_runtime_binding_by_id(resolved, value);
        self.refresh_gc_runtime_settings_after_change_by_id(resolved);
        self.mark_redisplay_dirty_if_display_var_resolved(resolved);
    }

    /// Dynamic `let` bind/unwind/thread-switch counterpart of
    /// [`Self::publish_runtime_binding_write_by_resolved_id`].
    ///
    /// Keeps `display_var_change_count` as a dirty hint and invalidates
    /// redisplay only for chrome/frame-bar variables whose full values are not
    /// covered by per-buffer [`DisplayVarFingerprint`].
    #[doc(hidden)]
    pub fn publish_let_binding_write_by_resolved_id(&mut self, resolved: SymId, value: Value) {
        self.sync_cached_runtime_binding_by_id(resolved, value);
        self.sync_keyboard_runtime_binding_by_id(resolved, value);
        self.refresh_gc_runtime_settings_after_change_by_id(resolved);
        self.mark_display_var_let_transition_resolved(resolved);
    }

    /// Buffer-local counterpart of [`Self::publish_runtime_binding_write_by_resolved_id`]
    /// when a write landed in `buffer`'s own local slot or BLV entry.
    #[doc(hidden)]
    pub fn publish_buffer_local_binding_write_by_resolved_id(
        &mut self,
        buffer: neovm_edit::buffer::BufferId,
        resolved: SymId,
        value: Value,
    ) {
        self.sync_cached_runtime_binding_by_id(resolved, value);
        self.sync_keyboard_runtime_binding_by_id(resolved, value);
        self.refresh_gc_runtime_settings_after_change_by_id(resolved);
        self.mark_buffer_redisplay_dirty_if_display_var_resolved(buffer, resolved);
    }

    /// Whether a just-completed write to `resolved` with buffer `buf_id`
    /// landed in `buf_id`'s own local storage (a `BufferObjFwd` slot or a
    /// `Localized` BLV entry found in `buf_id`) rather than global/default storage.
    pub(super) fn binding_write_was_buffer_local(
        &self,
        resolved: SymId,
        buf_id: neovm_edit::buffer::BufferId,
    ) -> bool {
        use neovm_value::forward::ForwardSlot;
        use neovm_value::symbol::ValueCell;

        let Some(sym) = self.obarray.get_by_id(resolved) else {
            return false;
        };
        match sym.value_cell() {
            ValueCell::Forwarded(fwd) => matches!(
                fwd.slot(),
                ForwardSlot::BufferObj(buf_fwd) if buf_fwd.buffer_slot().is_some()
            ),
            ValueCell::Localized(_) => sym.blv_cache_hit(buf_id).is_some_and(|hit| hit.found()),
            _ => false,
        }
    }

    /// GNU `set_internal`'s `SYMBOL_PLAINVAL` arm — `SET_SYMBOL_VAL` and
    /// return — for the one shape where neomacs' general write path would
    /// reach the same single store: an interned, plain, untrapped cell that
    /// is not a keyword and that no host projection mirrors. Returns `false`
    /// (having written nothing) for anything else, which then takes
    /// `assign_var_id`'s full path.
    ///
    /// Every refusal matches a step of the general path the store would
    /// otherwise skip:
    /// - not `Plainval` (alias, buffer-local, forwarded): a different cell;
    /// - `NoWrite`: the setting-constant rule, including a keyword's silent
    ///   self-assign. A keyword needs no test of its own: it is marked
    ///   `NoWrite` when it becomes a global member (GNU `intern_sym`), and
    ///   the fast path requires membership — asserted in debug builds;
    /// - `Trapped`: variable watchers;
    /// - a projection (`runtime_binding_has_projection`, the union of what
    ///   `publish_runtime_binding_write_by_resolved_id` republishes: cached
    ///   quit/inhibit flags, GC settings, keyboard maps, display variables)
    ///   or the flag byte's own projected bit (`buffer-undo-list`);
    /// - not a global member: the general store marks membership first.
    ///
    /// A plain cell has no forward type to check, and nothing here allocates
    /// or reaches a safe point, so the value needs no rooting. The general
    /// path costs ~800 instructions per write; GNU's `Bvarset` on a plain
    /// cell, a handful.
    #[inline]
    #[doc(hidden)]
    pub fn try_set_plain_variable(&mut self, id: SymId, value: Value) -> bool {
        // The bit test first, so the store's shape test is the one slot visit.
        if self.runtime_binding_has_projection(id) {
            return false;
        }
        let stored = self.obarray.set_plain_untrapped_value_id(id, value);
        debug_assert!(!stored || !neovm_value::intern::is_keyword_id(id));
        stored
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn compiler_function_overrides_active(&self) -> bool {
        self.compiler_function_overrides_active
    }

    #[doc(hidden)]
    pub fn sync_keyboard_runtime_binding_by_id(&mut self, sym_id: SymId, value: Value) {
        match self.host_mirror_of(sym_id) {
            Some(HostMirror::InputDecodeMap) => {
                let terminal_id = self
                    .keyboard_forwarder(neovm_value::forward::KeyboardVariable::InputDecodeMap)
                    .and_then(|forwarder| forwarder.binding_owner())
                    .map(|owner| owner.terminal())
                    .unwrap_or_else(|| self.command_loop.keyboard.active_terminal_id());
                self.command_loop
                    .keyboard
                    .set_terminal_input_decode_map(terminal_id, value);
            }
            Some(HostMirror::LocalFunctionKeyMap) => {
                let terminal_id = self
                    .keyboard_forwarder(neovm_value::forward::KeyboardVariable::LocalFunctionKeyMap)
                    .and_then(|forwarder| forwarder.binding_owner())
                    .map(|owner| owner.terminal())
                    .unwrap_or_else(|| self.command_loop.keyboard.active_terminal_id());
                self.command_loop
                    .keyboard
                    .set_terminal_local_function_key_map(terminal_id, value);
            }
            // Published by `sync_cached_runtime_binding_by_id`, or no mirror.
            _ => {}
        }
    }

    pub(super) fn sync_keyboard_runtime_binding_for_terminal(
        &mut self,
        terminal_id: u64,
        sym_id: SymId,
        value: Value,
    ) {
        match self.host_mirror_of(sym_id) {
            Some(HostMirror::InputDecodeMap) => self
                .command_loop
                .keyboard
                .set_terminal_input_decode_map(terminal_id, value),
            Some(HostMirror::LocalFunctionKeyMap) => self
                .command_loop
                .keyboard
                .set_terminal_local_function_key_map(terminal_id, value),
            // Only the two terminal-local keymaps have a per-terminal copy.
            _ => {}
        }
    }

    #[doc(hidden)]
    pub fn sync_keyboard_runtime_from_obarray(&mut self) {
        let input_decode_map = self
            .builtin_var_value_by_name("input-decode-map")
            .unwrap_or(Value::NIL);
        let local_function_key_map = self
            .builtin_var_value_by_name("local-function-key-map")
            .unwrap_or(Value::NIL);
        self.command_loop
            .keyboard
            .set_terminal_translation_maps(input_decode_map, local_function_key_map);
    }

    #[doc(hidden)]
    pub fn waiting_for_user_input(&self) -> bool {
        self.waiting_for_user_input
    }

    #[doc(hidden)]
    pub fn set_waiting_for_user_input(&mut self, waiting: bool) {
        self.waiting_for_user_input = waiting;
    }

    #[doc(hidden)]
    pub fn has_input_receiver(&self) -> bool {
        self.has_host_input()
    }

    #[doc(hidden)]
    pub fn pop_unread_command_event(&mut self) -> Option<Value> {
        use neovm_value::system_vocab::input::UnreadCommandEvent;
        let unread = self.take_unread_command_event()?;
        // GNU `read_char` undoes a `(EVENT . disabled)` menu wrapper on a
        // queued event before recording it (src/keyboard.c:2621-2629).
        let queued = unread.event();
        let event = self
            .unwrap_disabled_menu_event(queued, self.symbol_mode())
            .unwrap_or(queued);
        match unread {
            UnreadCommandEvent::Fresh(_) | UnreadCommandEvent::Reread(_) => {
                self.record_input_event(event);
            }
            UnreadCommandEvent::AlreadyRecorded(_) => {
                self.accept_input_event(event);
            }
        }
        Some(event)
    }

    #[doc(hidden)]
    pub fn take_unread_command_event(
        &mut self,
    ) -> Option<neovm_value::system_vocab::input::UnreadCommandEvent> {
        let current = match self.eval_symbol_by_id(UNREAD_COMMAND_EVENTS.id()) {
            Ok(value) => value,
            Err(_) => Value::NIL,
        };
        match current.kind() {
            ValueKind::Cons => {
                let head = current.cons_car();
                let tail = current.cons_cdr();
                self.assign_by_id(UNREAD_COMMAND_EVENTS.id(), tail);
                Some(neovm_value::system_vocab::input::UnreadCommandEvent::decode(head))
            }
            _ => None,
        }
    }

    #[doc(hidden)]
    pub fn peek_unread_command_event(&self) -> Option<Value> {
        let current = match self.eval_symbol_by_id(UNREAD_COMMAND_EVENTS.id()) {
            Ok(value) => value,
            Err(_) => Value::NIL,
        };
        match current.kind() {
            ValueKind::Cons => Some(
                neovm_value::system_vocab::input::UnreadCommandEvent::decode(current.cons_car())
                    .event(),
            ),
            _ => None,
        }
    }

    /// Whether any Lisp-visible input-processing queue has an event to replay.
    ///
    /// Mirrors GNU `requeued_events_pending_p` (keyboard.c): ending a keyboard
    /// macro must wait for ordinary command events and both input-method queues
    /// that were populated while consuming that macro.
    #[doc(hidden)]
    pub fn has_pending_requeued_events(&self) -> bool {
        self.eval_symbol_by_id(UNREAD_COMMAND_EVENTS.id())
            .is_ok_and(|value| value.is_cons())
            || [
                &UNREAD_POST_INPUT_METHOD_EVENTS,
                &UNREAD_INPUT_METHOD_EVENTS,
            ]
            .into_iter()
            .any(|symbol| {
                self.eval_symbol_by_id(symbol.id())
                    .is_ok_and(|value| value.is_truthy())
            })
    }

    /// Prepend an event to the `unread-command-events` list so that the next
    /// `read_char` / `pop_unread_command_event` will consume it first.
    #[doc(hidden)]
    pub fn push_unread_command_event(&mut self, event: Value) {
        let current = match self.eval_symbol_by_id(UNREAD_COMMAND_EVENTS.id()) {
            Ok(value) => value,
            Err(_) => Value::NIL,
        };
        let new_list = Value::cons(event, current);
        self.assign_by_id(UNREAD_COMMAND_EVENTS.id(), new_list);
    }

    /// Queue a low-level special event on the keyboard event path.
    ///
    /// GNU's `kbd_buffer_store_event` feeds DBus, file-notify, and similar
    /// events through `special-event-map` even when no terminal input is
    /// available.
    #[doc(hidden)]
    pub fn queue_special_event(&mut self, event: Value) {
        self.command_loop.keyboard.unread_event(event);
    }

    #[doc(hidden)]
    pub fn replace_unread_command_event_with_singleton(&mut self, event: Value) {
        self.assign("unread-command-events", Value::list(vec![event]));
    }

    /// Set the file-level `lexical-binding` (per-buffer) and sync the
    /// top-level lexical environment.
    ///
    /// Called at file-loading boundaries (load.rs, lread.rs) and test
    /// setup. Mirrors GNU Emacs where the file loader both sets the
    /// `lexical-binding` buffer-local AND specbinds
    /// `Vinternal_interpreter_environment` to `(t)` or `nil`.
    ///
    /// Uses the runtime assignment path so the visible binding is
    /// updated even when a caller has dynamically let-bound
    /// `lexical-binding`. This matches GNU `Fset`, which mutates the
    /// current binding cell before `readevalloop`.
    ///
    /// Note: `Feval` (begin_eval_with_lexical_arg) does NOT call this.
    /// `Feval` only saves/restores `self.lexenv` without touching the
    /// per-buffer `lexical-binding`, matching GNU where nested eval
    /// calls never clobber the file-level setting.
    pub fn set_lexical_binding(&mut self, enabled: bool) {
        let _ =
            self.try_set_runtime_binding_by_id(intern("lexical-binding"), Value::bool_val(enabled));
        if enabled {
            if self.lexenv.is_nil() {
                self.lexenv = top_level_lexenv_sentinel();
            }
        } else if is_top_level_lexenv_sentinel(self.lexenv) {
            self.lexenv = Value::NIL;
        }
    }

    /// True when the evaluator's OS process wait backend (`polling::Poller`)
    /// has already been initialized. Pre-fork zygote parents assert this is
    /// `false` right before `fork()` so forked children never share one poller.
    #[doc(hidden)]
    pub fn has_process_wait_backend(&self) -> bool {
        self.processes.has_wait_backend()
    }

    /// Reset transient evaluator state at a completed top-level boundary.
    ///
    /// GNU reaches interactive/runtime boundaries by unwinding dynamic state
    /// back to the top level, not by discarding the binding stack.  NeoVM's
    /// source bootstrap can transiently accumulate bindings, lexical
    /// environments, and catch state while loading `loadup.el` and early
    /// startup Lisp, but those structures must be unwound before the
    /// evaluator is reused.
    #[doc(hidden)]
    pub fn clear_top_level_eval_state(&mut self) {
        self.unbind_to(0);
        self.lexenv = if lexical_binding_default(self.variables()) {
            top_level_lexenv_sentinel()
        } else {
            Value::NIL
        };
        self.condition_stack.clear();
        self.depth = 0;
        // Named-call resolution is a runtime memoization layer, not part of
        // GNU's persisted Lisp surface. If it survives bootstrap/pdump
        // boundaries it can disagree with restored function cells while still
        // carrying a matching function epoch.
        self.named_call_cache.clear();
        // Same reasoning: a resolution memoized before a pdump boundary can
        // disagree with the restored function cells while still carrying a
        // matching epoch.
        self.form_head_cache.clear();
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn top_level_eval_state_is_clean(&self) -> bool {
        let clean_lexenv = self.lexenv.is_nil()
            || (self.lexical_binding() && is_top_level_lexenv_sentinel(self.lexenv));
        self.specpdl.is_empty()
            && clean_lexenv
            && self.vm_root_frames.is_empty()
            && self.condition_stack.is_empty()
            && self.depth == 0
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn condition_stack_depth_for_test(&self) -> usize {
        self.condition_stack.len()
    }

    /// Copied observer for the re-homed eval tests (P1 CLASSES C4: reads).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn vm_root_frames_len_for_test(&self) -> usize {
        self.vm_root_frames.len()
    }

    /// Copied first root of the newest VM root frame (never a frame borrow).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn vm_root_frames_last_first_root_for_test(&self) -> Option<Value> {
        self.vm_root_frames
            .last()
            .and_then(|frame| frame.roots.first().copied())
    }

    /// Copied last VM root frame's root count (C4/N4: never a frame borrow).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn vm_root_frames_last_roots_len_for_test(&self) -> Option<usize> {
        self.vm_root_frames.last().map(|frame| frame.roots.len())
    }

    /// Copied eval-depth limit observer (C4).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn max_depth_for_test(&self) -> usize {
        self.max_depth
    }

    /// Copied current eval-depth observer (peer #982/#1005): the field is
    /// private in every arm; consumers read it through this getter and write
    /// it through the AUTHORITY setter fence.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn depth_for_test(&self) -> usize {
        self.depth
    }

    /// Copied display-variable change counter observer (C4/N2).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn display_var_change_count_for_test(&self) -> u64 {
        self.display_var_change_count
    }

    /// Copied internal interpreter environment symbol (C4).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn internal_interpreter_environment_symbol_for_test(&self) -> SymId {
        self.internal_interpreter_environment_symbol
    }

    /// Copied variable-watcher membership predicate (C4/N2: the set stays private).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn variable_watched_for_test(&self, sym: SymId) -> bool {
        self.active_variable_watchers.contains(&sym)
    }

    /// Copied GC runtime memory-full predicate (C4/N2: the cache stays private).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn gc_runtime_memory_full_for_test(&self) -> bool {
        self.gc_runtime_settings_cache.memory_full.is_full()
    }

    /// Copied unwind-cleanup depth observer (C4).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn unwind_cleanup_depth_for_test(&self) -> usize {
        self.unwind_cleanup_depth
    }

    /// Public read access to the face table.
    pub fn face_table(&self) -> &FaceTable {
        &self.face_table
    }

    /// Public mutable access to the face table.
    pub fn face_table_mut(&mut self) -> &mut FaceTable {
        &mut self.face_table
    }

    /// Active platform logical color map (e.g. Win32 `Control Panel\Colors`).
    pub fn platform_colors(&self) -> &neomacs_display_protocol::PlatformColorMap {
        &self.frame_manager().platform_colors
    }

    /// Shared handle to the active platform logical color map.
    pub fn platform_colors_arc(
        &self,
    ) -> std::sync::Arc<neomacs_display_protocol::PlatformColorMap> {
        std::sync::Arc::clone(&self.frame_manager().platform_colors)
    }

    /// Resolve a live `PlatformColorMap` view reflecting any Lisp mutations to
    /// `w32-color-map` on Win32 (GNU `w32_color_map_lookup`,
    /// `src/w32fns.c:852-879`, **UNATTESTED** against a Windows GNU Emacs 31.1
    /// binary).
    ///
    /// On non-Win32 backends (`X11`, `Ns`), returns a cheap `Arc::clone` of
    /// the stored map with zero allocation and no Lisp variable lookup.
    /// On Win32, when `w32-color-map` is bound, walks the live alist (with
    /// Floyd cycle detection) into [`PlatformColorMap::win32_live`]; if
    /// `w32-color-map` is unbound (e.g. unit tests without `x-open-connection`),
    /// returns the stored `PlatformColorMap` handle.
    pub fn live_platform_colors_arc(
        &self,
    ) -> std::sync::Arc<neomacs_display_protocol::PlatformColorMap> {
        if !self.frame_manager().platform_colors.is_win32() {
            return std::sync::Arc::clone(&self.frame_manager().platform_colors);
        }
        let Some(map_val) = self.variable_value_in_buffer(
            self.buffer_manager().current_buffer(),
            neovm_value::intern::intern("w32-color-map"),
        ) else {
            return std::sync::Arc::clone(&self.frame_manager().platform_colors);
        };
        let mut entries = Vec::new();
        let mut cursor = map_val;
        let mut slow = map_val;
        let mut advance_slow = false;
        while cursor.is_cons() {
            let elt = cursor.cons_car();
            if elt.is_cons()
                && let Some(key) = elt.cons_car().as_lisp_string()
                && let Some(colorref) = elt.cons_cdr().as_fixnum()
            {
                let r = (colorref & 0xff) as u8;
                let g = ((colorref >> 8) & 0xff) as u8;
                let b = ((colorref >> 16) & 0xff) as u8;
                entries.push((key.as_bytes().to_vec(), (r, g, b)));
            }
            cursor = cursor.cons_cdr();
            if advance_slow && slow.is_cons() {
                slow = slow.cons_cdr();
                if cursor == slow {
                    break;
                }
            }
            advance_slow = !advance_slow;
        }
        std::sync::Arc::new(neomacs_display_protocol::PlatformColorMap::win32_live(
            entries,
        ))
    }

    /// Install the platform logical color map established by `x-open-connection`
    /// and invalidate cached face realizations so subsequent lookups see it.
    ///
    /// When the incoming map equals the current map (for example empty -> empty
    /// on Linux/macOS), this is a no-op with zero allocation or cache invalidation.
    pub fn set_platform_colors(&mut self, colors: neomacs_display_protocol::PlatformColorMap) {
        if *self.frame_manager().platform_colors == colors {
            debug_assert!(
                self.face_table
                    .platform_colors_ptr_eq(&self.frame_manager().platform_colors)
            );
            return;
        }
        let colors = std::sync::Arc::new(colors);
        self.frame_manager_mut().platform_colors = std::sync::Arc::clone(&colors);
        self.face_table.set_platform_colors(colors);
        *self.materialized_face_table_source = None;
        self.face_change_count = self.face_change_count.wrapping_add(1);
    }

    /// Refresh the render-facing face table from this frame's Lisp face
    /// vectors before redisplay.
    pub fn sync_runtime_faces_for_frame(
        &mut self,
        frame_id: neovm_value::display_vocab::FrameId,
    ) -> bool {
        if self.frame_manager().platform_colors.is_win32() {
            let live = self.live_platform_colors_arc();
            if *self.frame_manager().platform_colors != *live {
                self.frame_manager_mut().platform_colors = std::sync::Arc::clone(&live);
                self.face_table.set_platform_colors(live);
                *self.materialized_face_table_source = None;
                self.face_change_count = self.face_change_count.wrapping_add(1);
            }
        }
        if crate::emacs_core::eval::data::face::enabled() {
            return crate::emacs_core::eval::lifecycle::prepare_runtime_faces(self, frame_id);
        }
        let source = (frame_id, self.face_change_count);
        if (*self.materialized_face_table_source) == Some(source) {
            debug_assert!(
                self.face_table
                    .platform_colors_ptr_eq(&self.frame_manager().platform_colors)
            );
            return false;
        }
        crate::emacs_core::eval::lifecycle::sync_runtime_face_table(self, frame_id);
        debug_assert!(
            self.face_table
                .platform_colors_ptr_eq(&self.frame_manager().platform_colors)
        );
        *self.materialized_face_table_source = Some(source);
        true
    }

    /// Set a face attribute and bump the change counter.
    /// This is the canonical way to modify face definitions at runtime.
    pub fn set_face_attribute(
        &mut self,
        face_name: &str,
        attr: neovm_value::display_vocab::LFaceAttr,
        value: crate::emacs_core::eval::data::face::FaceAttrValue,
    ) -> bool {
        // GNU Emacs stores the internal face ID as the symbol's `face`
        // property during `internal-make-lisp-face`.  Ensure this is set
        // so that `check-face`, `face-id`, `face-equal`, etc. work.
        let _ = crate::emacs_core::eval::lifecycle::ensure_lisp_face_id_property(self, face_name);
        let changed = self.face_table.set_attribute(face_name, attr, value);
        if changed {
            self.face_change_count += 1;
        }
        changed
    }

    // -----------------------------------------------------------------------
    // Public API
    // -----------------------------------------------------------------------

    /// Evaluate a Lisp expression string. Convenience for tests.
    /// Reads via the Value-native reader and evaluates via eval_sub.
    /// GNU's reader interns every symbol token into the current obarray as it
    /// reads it (`Fintern`, `src/lread.c:4674-4709`). The Value-native reader
    /// allocates canonical ids only, so callers that read source materialize
    /// the same obarray side effect here. Without this, a spelling the
    /// profile does not DEFSYM at startup (`fontsize` on Linux, `access` on
    /// macOS) answers `intern-soft` nil even though Lisp has just read it.
    fn intern_read_form_symbols(&mut self, forms: &[Value]) {
        for form in forms {
            self.obarray_mut().intern_member_symbols_in(*form);
        }
    }

    /// Debug builds assert at entry to an outer door before touching TLS;
    /// release builds enforce the same refusal inside `setup_thread_locals`
    /// before the first TLS write. The armed test-fallback heap is not a
    /// Context.
    #[inline]
    fn debug_assert_outer_door_heap(&self) {
        debug_assert!(
            !neovm_value::tagged::gc::tagged_heap_is_installed()
                || neovm_value::tagged::gc::tagged_heap_is_current(&self.tagged_heap)
                || neovm_value::tagged::gc::installed_slot_is_armed_test_fallback(),
            "dormant Context: this thread's installed heap is not this Context"
        );
    }

    pub fn eval_str(&mut self, source: &str) -> Result<Value, EvalError> {
        self.with_redisplay_lisp_reentry(|ctx| ctx.eval_str_inner(source))
    }

    fn eval_str_inner(&mut self, source: &str) -> Result<Value, EvalError> {
        self.debug_assert_outer_door_heap();
        self.setup_thread_locals();
        let mut pos = 0usize;
        let mut result = Value::NIL;
        loop {
            let parsed = match super::value_reader::read_one_from_str_live(self, source, pos) {
                Ok(Some((form, next_pos))) => {
                    pos = next_pos;
                    form
                }
                Ok(None) => break,
                Err(super::value_reader::LiveReadError::Read(e)) => {
                    super::reader::reset_obarray_after_reader_error(self, &e);
                    return Err(EvalError::signal(
                        neovm_value::intern::intern("error"),
                        vec![Value::string(format!("Read error: {}", e.message))],
                        None,
                    ));
                }
                Err(super::value_reader::LiveReadError::CallbackFlow { flow, .. }) => {
                    return Err(self
                        .finalize_public_eval_result(Err(flow))
                        .expect_err("Err(flow) finalizes to Err"));
                }
            };
            let specpdl_root_scope = self.save_specpdl_roots();
            self.push_specpdl_root(parsed);
            // The reader interns as it reads (GNU `Fintern`); materialize that
            // membership after the form is rooted, because interning can
            // allocate and collect.
            self.intern_read_form_symbols(&[parsed]);
            // Each form is one top-level evaluation: its root group ends
            // when the form returns (GNU's Feval frame).
            let eval_result = {
                let mut boundary = special_forms::EvalBoundaryRoots::enter(self);
                boundary.context().eval_sub(parsed)
            };
            let finalized = self.finalize_public_eval_result(eval_result);
            self.restore_specpdl_roots(specpdl_root_scope);
            match finalized {
                Ok(v) => result = v,
                Err(e) => return Err(e),
            }
        }
        Ok(result)
    }

    /// Evaluate a single Value form and return a public EvalError on failure.
    /// Evaluate a single Value form, mapping Flow errors to EvalError.
    pub fn eval_form(&mut self, form: Value) -> Result<Value, EvalError> {
        self.with_redisplay_lisp_reentry(|ctx| {
            ctx.debug_assert_outer_door_heap();
            ctx.setup_thread_locals();
            let eval_result = {
                let mut boundary = special_forms::EvalBoundaryRoots::enter(ctx);
                boundary.context().eval_sub(form)
            };
            ctx.finalize_public_eval_result(eval_result)
        })
    }

    #[doc(hidden)]
    pub fn finalize_public_eval_result(&mut self, result: EvalResult) -> Result<Value, EvalError> {
        match result.kinded() {
            Ok(value) => Ok(value),
            Err(FlowKind::Signal(sig)) => match self.dispatch_signal_if_needed(sig) {
                Ok(dispatched) => Err(map_flow(Flow::signal_boxed(dispatched))),
                Err(flow) => Err(map_flow(flow)),
            },
            Err(flow) => Err(map_flow(Flow::from_kind(flow))),
        }
    }

    /// Legacy eval_value: delegates to eval_sub inside one evaluation
    /// boundary (GNU `Feval`: the frame's temp roots die when it returns).
    pub fn eval_value(&mut self, value: &Value) -> EvalResult {
        let form = *value;
        self.with_redisplay_lisp_reentry(|ctx| {
            ctx.debug_assert_outer_door_heap();
            if !neovm_value::tagged::gc::tagged_heap_is_current(&ctx.tagged_heap) {
                ctx.setup_thread_locals();
            }
            let mut boundary = special_forms::EvalBoundaryRoots::enter(ctx);
            boundary.context().eval_sub(form)
        })
    }

    /// Evaluate all forms in a source string and return per-form results.
    /// Uses the Value-native reader.
    pub fn eval_str_each(&mut self, source: &str) -> Vec<Result<Value, EvalError>> {
        self.with_redisplay_lisp_reentry(|ctx| ctx.eval_str_each_inner(source))
    }

    fn eval_str_each_inner(&mut self, source: &str) -> Vec<Result<Value, EvalError>> {
        self.debug_assert_outer_door_heap();
        self.setup_thread_locals();
        let specpdl_root_scope = self.save_specpdl_roots();
        let mut results = Vec::new();
        let mut pos = 0usize;
        loop {
            let form = match super::value_reader::read_one_from_str_live(self, source, pos) {
                Ok(Some((form, next_pos))) => {
                    pos = next_pos;
                    form
                }
                Ok(None) => break,
                Err(super::value_reader::LiveReadError::Read(e)) => {
                    super::reader::reset_obarray_after_reader_error(self, &e);
                    results.push(Err(EvalError::signal(
                        intern("error"),
                        vec![Value::string(format!("Read error: {}", e.message))],
                        None,
                    )));
                    break;
                }
                Err(super::value_reader::LiveReadError::CallbackFlow {
                    flow,
                    resumable_pos,
                }) => {
                    results.push(Err(map_flow(flow)));
                    match resumable_pos {
                        Some(next_pos) => {
                            pos = next_pos;
                            continue;
                        }
                        None => break,
                    }
                }
            };
            let form_roots = self.save_specpdl_roots();
            self.push_specpdl_root(form);
            // Reader interning happens after rooting: it can allocate and collect.
            self.intern_read_form_symbols(&[form]);
            // Each form is one top-level evaluation: its root group ends when
            // the form returns (GNU's Feval frame).
            let result = {
                let mut boundary = special_forms::EvalBoundaryRoots::enter(self);
                boundary.context().eval_sub(form).map_err(map_flow)
            };
            self.restore_specpdl_roots(form_roots);
            if let Ok(ref val) = result {
                self.push_specpdl_root(*val);
            }
            results.push(result);
        }
        self.restore_specpdl_roots(specpdl_root_scope);
        results
    }

    /// Set a global variable.
    pub fn set_variable(&mut self, name: &str, value: Value) {
        let sym_id = intern(name);
        self.note_macro_expansion_mutation();
        // GNU set_internal (data.c:1762) for SYMBOL_FORWARDED routes
        // the write through `store_symval_forwarding` which for the
        // BUFFER_OBJFWD arm writes to the current buffer's slot.
        // Mirror that here so callers like
        // `obarray.set_symbol_value("default-directory", ...)`
        // (and the test surface that uses set_variable) actually
        // update the visible per-buffer slot rather than just the
        // obarray symbol value (which a FORWARDED symbol no longer
        // consults at read time).
        if let Some(buf_fwd) = self
            .obarray
            .get_by_id(sym_id)
            .and_then(|sym| sym.forwarded_descriptor())
            .and_then(|fwd| fwd.as_buffer_obj_fwd())
            && let Some(buf_id) = self.edit.buffers.current_buffer_id()
        {
            if let Some(slot) = buf_fwd.buffer_slot()
                && let Some(buf) = self.edit.buffers.get_mut(buf_id)
            {
                buf.set_slot(slot, value);
                self.refresh_gc_runtime_settings_after_change_by_id(sym_id);
                let resolved =
                    builtins::resolve_variable_alias_id_in_obarray(&self.obarray, sym_id)
                        .unwrap_or(sym_id);
                self.mark_buffer_redisplay_dirty_if_display_var_resolved(buf_id, resolved);
                return;
            }
        }
        self.store_variable_by_name(name, value);
        self.sync_cached_runtime_binding_by_id(sym_id, value);
        self.refresh_gc_runtime_settings_after_change_by_id(sym_id);
        self.mark_redisplay_dirty_if_display_var(sym_id);
    }

    #[inline]
    #[doc(hidden)]
    pub fn noninteractive(&self) -> bool {
        self.noninteractive
    }

    /// Symbol interpretation for this mutator's current dynamic binding.
    #[inline]
    pub fn symbol_mode(&self) -> neovm_value::tagged::SymbolMode {
        if self.symbols_with_pos_enabled {
            neovm_value::tagged::SymbolMode::Positioned
        } else {
            neovm_value::tagged::SymbolMode::Bare
        }
    }

    /// If `symbols-with-pos-enabled` and `val` is a symbol-with-pos,
    /// return the bare symbol. Otherwise return `val` unchanged.
    #[inline]
    pub(crate) fn unwrap_symbol(&self, val: Value) -> Value {
        self.symbol_mode().unwrap(val)
    }

    #[doc(hidden)]
    pub fn sync_thread_runtime_bindings(&mut self) {
        if let Some(main_thread) = self.threads.thread_handle(0) {
            // thread.c:1307 DEFVAR_LISP -- GNU installs the main thread object
            // (and DEFVAR specialness) at C init.
            self.obarray
                .define_special_variable("main-thread", main_thread);
        }
    }

    /// Set a function binding.
    pub fn set_function(&mut self, name: &str, value: Value) {
        self.note_macro_expansion_mutation();
        self.obarray.set_symbol_function(name, value);
    }

    /// GNU `do_symval_forwarding` (`src/data.c:1337-1360`) for the descriptor
    /// variants whose storage is the descriptor itself: `Lisp_Intfwd`,
    /// `Lisp_Boolfwd` and `Lisp_Objfwd` are one load each.
    /// `Lisp_Kboard_Objfwd` resolves in keyboard context and
    /// `Lisp_Buffer_Objfwd` in buffer context, so both answer `None` and
    /// leave their reads to [`Self::forwarded_buffer_obj_value`] and the
    /// full walk.
    #[inline]
    #[doc(hidden)]
    pub fn forwarded_descriptor_value(
        &self,
        sym: &neovm_value::symbol::LispSymbol,
    ) -> Option<Value> {
        use neovm_value::forward::ForwardSlot;

        let fwd = sym.forwarded_descriptor()?;
        match fwd.slot() {
            ForwardSlot::Int(_) | ForwardSlot::Bool(_) | ForwardSlot::Obj(_) => fwd.load(),
            ForwardSlot::BufferObj(_) | ForwardSlot::KboardObj(_) => None,
        }
    }

    /// A per-buffer forwarder's value in the current buffer, or `None` for
    /// any other cell. A thread projection's header has no slot: its
    /// variable's own value answers instead (`thread_projection`).
    #[inline]
    #[doc(hidden)]
    pub(crate) fn forwarded_buffer_obj_value(
        &self,
        sym_id: SymId,
        sym: &neovm_value::symbol::LispSymbol,
    ) -> Option<SymbolValueLookup> {
        let fwd = sym.forwarded_descriptor()?;
        let buf_fwd = fwd.as_buffer_obj_fwd()?;
        let Some(slot) = buf_fwd.buffer_slot() else {
            return self.forwarded_thread_projection_value_cold(sym_id, fwd);
        };
        Some(SymbolValueLookup::Bound(
            self.per_buffer_value(buf_fwd, slot),
        ))
    }

    #[cold]
    #[inline(never)]
    fn forwarded_thread_projection_value_cold(
        &self,
        sym_id: SymId,
        fwd: neovm_value::forward::FwdRef,
    ) -> Option<SymbolValueLookup> {
        fwd.thread_projection()
            .map(|projection| self.read_projected_value_fast(sym_id, projection))
    }

    /// A real per-buffer forwarder's value in the current buffer, falling
    /// back to the buffer defaults and then the forwarder's own default.
    #[inline(always)]
    #[doc(hidden)]
    pub fn per_buffer_value(
        &self,
        buf_fwd: &neovm_value::forward::LispBufferObjFwd,
        slot: neovm_edit::buffer::buffer::BufferSlot,
    ) -> Value {
        let off = slot.index();
        if let Some(buf) = self.edit.buffers.current_buffer() {
            let local = buf_fwd.local_flags_idx < 0 || buf.slot_local_flag(slot);
            if local && off < buf.slots().len() {
                return buf.slots()[off];
            }
        }

        if off < self.edit.buffers.buffer_defaults.len() {
            self.edit.buffers.buffer_defaults[off]
        } else {
            buf_fwd.default
        }
    }

    #[doc(hidden)]
    pub fn set_buffer_local_binding_by_id(
        &mut self,
        buffer_id: neovm_edit::buffer::BufferId,
        sym_id: SymId,
        value: Value,
    ) -> Result<(), Flow> {
        let resolved = builtins::resolve_variable_alias_id_in_obarray(&self.obarray, sym_id)?;
        if neovm_edit::buffer::buffer::lookup_buffer_slot_by_sym_id(resolved).is_some()
            || resolved == buffer_undo_list_symbol()
        {
            let _ = self
                .edit
                .buffers
                .set_buffer_local_property_by_sym_id(buffer_id, resolved, value);
            // Finding 6: `setq-local`/`set` on a display-affecting slot.
            self.mark_buffer_redisplay_dirty_if_display_var_resolved(buffer_id, resolved);
            return Ok(());
        }

        if !self
            .obarray
            .get_by_id(resolved)
            .is_some_and(|sym| sym.redirect() == neovm_value::symbol::SymbolRedirect::Localized)
        {
            let default = self
                .obarray
                .canonical_find_value(CanonicalAccess::STORAGE, resolved)
                .unwrap_or(Value::UNBOUND);
            self.obarray.make_symbol_localized(resolved, default);
        }

        let _ = self
            .edit
            .buffers
            .set_buffer_local_property_by_sym_id(buffer_id, resolved, value);
        let target_buf = Value::make_buffer(buffer_id);
        let alist = self
            .edit
            .buffers
            .get(buffer_id)
            .map(|buf| buf.local_var_alist_value())
            .unwrap_or(Value::NIL);
        let _ = self.obarray.find_symbol_value_in_buffer(
            resolved,
            Some(buffer_id),
            target_buf,
            alist,
            None,
            0,
            None,
        );
        // Finding 6: a LOCALIZED display var set buffer-locally.
        self.mark_buffer_redisplay_dirty_if_display_var_resolved(buffer_id, resolved);
        Ok(())
    }

    /// GNU `find_symbol_value`: the dynamic value alone, no lexenv consult.
    /// Internal state reads (search options, change hooks) call this. A
    /// DEFVAR'd special can have a lexical cell, because a lambda argument is
    /// always lexical, but GNU's C code never sees that cell.
    /// Value of a variable known to be special (a `defvar`/`DEFVAR_*`
    /// symbol): GNU reads these through `find_symbol_value`, never through a
    /// lexical environment, so no lexical binding is consulted.
    /// `None` when void.
    #[doc(hidden)]
    pub fn special_variable_value_by_id(&self, sym_id: SymId) -> Option<Value> {
        match self.find_symbol_value_by_id(sym_id) {
            Ok(SymbolValueLookup::Bound(value)) => Some(value),
            _ => None,
        }
    }

    #[doc(hidden)]
    pub(crate) fn find_symbol_value_by_id(&self, sym_id: SymId) -> Result<SymbolValueLookup, Flow> {
        // Fast path — GNU `find_symbol_value`'s SYMBOL_PLAINVAL leaf: an
        // ordinary global with a bound plain cell answers from one slot
        // read. Aliases, localized/forwarded symbols, unbound cells (where
        // the keyword/t/nil fallbacks below may still bind), and
        // `buffer-undo-list` (stored in SharedUndoState, special-cased
        // below) all fall through to the full walk. Everything the slow
        // path consults per read (keyword memo, alias resolution, canonical
        // checks) is per-call TLS traffic this leaf never needs.
        if sym_id != buffer_undo_list_symbol()
            && let Some(sym) = self.obarray.get_by_id(sym_id)
        {
            match sym.value_cell() {
                neovm_value::symbol::ValueCell::Plain(value) => {
                    if !value.is_unbound() {
                        return Ok(SymbolValueLookup::Bound(value));
                    }
                }
                // Localized/Forwarded leaves: a non-Varalias symbol IS its own
                // alias resolution, so the per-read alias walk + canonical
                // checks below are pure overhead for these (GNU
                // `find_symbol_value` dispatches on the redirect tag
                // directly). `read_localized`'s same-buffer epoch check makes
                // the common read one compare + one cdr.
                neovm_value::symbol::ValueCell::Localized(_) => {
                    if let Some(buf) = self.edit.buffers.current_buffer()
                        && let Some(value) = self.obarray.read_localized_symbol_for_buffer(
                            sym_id,
                            sym,
                            buf.id(),
                            buf.local_var_alist_value(),
                        )
                    {
                        if value.is_unbound() {
                            return Ok(SymbolValueLookup::Unbound);
                        }
                        return Ok(SymbolValueLookup::Bound(
                            self.project_quit_flag_read(sym_id, value),
                        ));
                    }
                }
                neovm_value::symbol::ValueCell::Forwarded(fwd) => {
                    // GNU's `*-consed` DEFVAR_INTs live in the allocation
                    // accounting; only an `Int` forwarder can be one, so
                    // thread-projected (`BufferObj`) and other forwarders skip
                    // the 7-symbol scan (projected `Int` forwarders check it
                    // inside `read_projected_value_fast`).
                    if fwd.ty() == neovm_value::forward::LispFwdType::Int
                        && let Some(value) = self.derived_memory_use_read(sym_id)
                    {
                        return Ok(SymbolValueLookup::Bound(value));
                    }
                    if let Some(lookup) = self.forwarded_buffer_obj_value(sym_id, sym) {
                        return Ok(lookup);
                    }
                    // The remaining descriptor variants are GNU's one-load
                    // `do_symval_forwarding` cases.  Without them every read
                    // of a C-defined global (`char-script-table`,
                    // `inhibit-changing-match-data`, `default-text-properties`
                    // ...) walked the keyword memo, the alias chain and the
                    // canonical checks to reach the same load.
                    if let Some(value) = self.forwarded_descriptor_value(sym) {
                        return Ok(SymbolValueLookup::Bound(value));
                    }
                }
                neovm_value::symbol::ValueCell::Alias(_) => {}
            }
        }

        // GNU keywords are self-valued constants installed by `intern_sym`;
        // keep lexenv lookup first, then use the same self-value directly.
        if is_keyword_id(sym_id) {
            return Ok(SymbolValueLookup::Bound(Value::from_kw_id(sym_id)));
        }

        let resolved = super::builtins::resolve_variable_alias_id(self, sym_id)?;

        if resolved != sym_id && is_keyword_id(resolved) {
            return Ok(SymbolValueLookup::Bound(Value::from_kw_id(resolved)));
        }

        use neovm_value::symbol::SymbolRedirect;
        if let Some(sym) = self.obarray.get_by_id(resolved) {
            match sym.redirect() {
                // GNU `find_symbol_value` switches on the symbol
                // redirect tag and only walks `local_var_alist` for
                // `SYMBOL_LOCALIZED`.
                SymbolRedirect::Localized => {
                    if let Some(buf) = self.edit.buffers.current_buffer()
                        && let Some(value) = self.obarray.read_localized_for_buffer(
                            resolved,
                            buf.id(),
                            buf.local_var_alist_value(),
                        )
                    {
                        if value.is_unbound() {
                            return Ok(SymbolValueLookup::Unbound);
                        }
                        return Ok(SymbolValueLookup::Bound(
                            self.project_quit_flag_read(resolved, value),
                        ));
                    }
                }
                SymbolRedirect::Forwarded => {
                    if let Some(lookup) = self.forwarded_buffer_obj_value(resolved, sym) {
                        return Ok(lookup);
                    }
                }
                SymbolRedirect::Plainval | SymbolRedirect::Varalias => {}
            }
        }

        // Neomacs still stores `buffer-undo-list` in SharedUndoState
        // rather than a BUFFER_OBJFWD slot. Keep that special storage
        // out of the generic symbol-read path so ordinary PLAINVAL
        // symbols do not scan `local_var_alist`.
        if resolved == buffer_undo_list_symbol()
            && is_canonical_id(resolved)
            && let Some(buf) = self.edit.buffers.current_buffer()
            && let Some(binding) = buf.get_buffer_local_binding_by_sym_id(resolved)
        {
            return Ok(match binding.as_value() {
                Some(value) => SymbolValueLookup::Bound(value),
                None => SymbolValueLookup::Unbound,
            });
        }

        // Obarray value cell. Use `find_symbol_value` (not the
        // legacy `symbol_value_id`) so FORWARDED reads land on the
        // forwarder descriptor's default rather than returning None
        // and signalling void-variable.
        if let Some(value) = self
            .obarray
            .canonical_find_value(CanonicalAccess::STORAGE, resolved)
        {
            return Ok(SymbolValueLookup::Bound(value));
        }

        // Task #36: canonical constant fallback. When `t` / `nil`
        // aren't explicitly stored in the obarray and aren't
        // specbound, they resolve to their canonical values.
        if sym_id == nil_symbol() && is_canonical_id(sym_id) {
            return Ok(SymbolValueLookup::Bound(Value::NIL));
        }
        if sym_id == t_symbol() && is_canonical_id(sym_id) {
            return Ok(SymbolValueLookup::Bound(Value::T));
        }
        if resolved == nil_symbol() && is_canonical_id(resolved) {
            return Ok(SymbolValueLookup::Bound(Value::NIL));
        }
        if resolved == t_symbol() && is_canonical_id(resolved) {
            return Ok(SymbolValueLookup::Bound(Value::T));
        }

        Ok(SymbolValueLookup::Unbound)
    }

    /// Native read of a Lisp variable, as GNU's C code reads the C variable
    /// behind a `DEFVAR`: the dynamic value, never a lexical binding. Lisp code
    /// is evaluated through `eval_symbol_with_quit`. Unlike optional internal
    /// state reads, an unbound cell constructs a pinned `void-variable` error.
    ///
    /// NO_GC/NO_LISP/NO_PARK: lookup, including BLV cache misses,
    /// aliases, typed forwarder loads and owner projections, neither collects
    /// nor runs Lisp nor enters an owner safepoint/parking transition. A BLV
    /// miss may allocate a buffer handle through `Value::make_buffer`, whose
    /// allocation contract forbids collection and capability minting. Error
    /// creation only allocates native Flow storage and an in-flight root pin.
    ///
    /// Signal delivery is outside this boundary. Callers deferring traversal
    /// roots across lookup must publish them before dispatching an error to
    /// hooks or the debugger. Future getter callbacks or safepoints must keep
    /// that publication boundary; a shared Context borrow alone is no proof.
    #[doc(hidden)]
    pub fn eval_symbol_by_id(&self, sym_id: SymId) -> EvalResult {
        match self.find_symbol_value_by_id(sym_id)? {
            SymbolValueLookup::Bound(value) => Ok(value),
            SymbolValueLookup::Unbound => Err(signal(
                LispCondition::VoidVariable,
                vec![value_from_symbol_id(sym_id)],
            )),
        }
    }

    /// GNU `eval_sub`'s symbol arm: `Fassq` over
    /// `Vinternal_interpreter_environment` (`src/eval.c:2591-2593`) and then
    /// `Fsymbol_value`. `Fassq` walks with `FOR_EACH_TAIL`, whose stepper
    /// polls quit after step 2 and after each `2^(k+1) - 2`-th step
    /// (`src/lisp.h:5886-5889`); the lexenv cache records that count, so a
    /// hit replays the same cadence without walking. `nil` is a symbol and
    /// goes through the same path.
    ///
    /// The walk still does not collect or run Lisp. A non-zero `Fassq`
    /// count comes back as `PollDue<EvalResult, PureSpan>` inside
    /// [`AfterPureLookup`]: the caller publishes roots, then `resume` runs
    /// the polls. The span is pure, so batching those polls after the
    /// lookup preserves GNU's order.
    #[doc(hidden)]
    pub(crate) fn eval_symbol_with_quit(&mut self, sym_id: SymId) -> AfterPureLookup<EvalResult> {
        let (binding, polls) = if self.lexical_binding() {
            self.lexenv_lookup_cached_with_polls(self.lexenv, sym_id)
        } else {
            (None, 0)
        };
        let result = if let Some(value) = binding {
            Ok(value)
        } else {
            match self.find_symbol_value_by_id(sym_id) {
                Ok(SymbolValueLookup::Bound(value)) => Ok(value),
                Ok(SymbolValueLookup::Unbound) => Err(signal(
                    LispCondition::VoidVariable,
                    vec![value_from_symbol_id(sym_id)],
                )),
                Err(flow) => Err(flow),
            }
        };
        AfterPureLookup::from_atom_lookup(result, polls, Some(sym_id))
    }

    /// The same lookup as [`Self::eval_symbol_with_quit`], with the poll count
    /// discarded. A continued quit already ran those polls.
    #[doc(hidden)]
    pub(crate) fn reread_symbol_after_continued_quit(&mut self, sym_id: SymId) -> EvalResult {
        let (binding, _polls) = if self.lexical_binding() {
            self.lexenv_lookup_cached_with_polls(self.lexenv, sym_id)
        } else {
            (None, 0)
        };
        let result = if let Some(value) = binding {
            Ok(value)
        } else {
            match self.find_symbol_value_by_id(sym_id) {
                Ok(SymbolValueLookup::Bound(value)) => Ok(value),
                Ok(SymbolValueLookup::Unbound) => Err(signal(
                    LispCondition::VoidVariable,
                    vec![value_from_symbol_id(sym_id)],
                )),
                Err(flow) => Err(flow),
            }
        };
        self.dispatch_signal_result_if_needed(result)
    }

    #[doc(hidden)]
    pub fn eval_symbol(&self, symbol: &str) -> EvalResult {
        self.eval_symbol_by_id(intern(symbol))
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn apply_symbol_callable(
        &mut self,
        sym_id: SymId,
        args: LispArgVec,
        rewrite_builtin_wrong_arity: bool,
    ) -> EvalResult {
        if super::builtins::is_canonical_symbol_id(sym_id) {
            let invalid_fn = if self.subr_is_special_form_id(sym_id) {
                <Value as SubrValueExt>::subr_from_sym_id(sym_id)
            } else {
                value_from_symbol_id(sym_id)
            };
            return self.apply_named_callable_by_id(
                sym_id,
                args,
                invalid_fn,
                rewrite_builtin_wrong_arity,
            );
        }

        if self.obarray.is_function_unbound_id(sym_id) {
            return Err(signal(
                LispCondition::VoidFunction,
                vec![Value::from_sym_id(sym_id)],
            ));
        }

        let Some(function) = self.obarray.symbol_function_id(sym_id) else {
            return Err(signal(
                LispCondition::VoidFunction,
                vec![Value::from_sym_id(sym_id)],
            ));
        };

        // Handle autoloads for non-canonical symbols the same as canonical
        // ones: trigger autoload-do-load before calling apply, so the raw
        // autoload cons never reaches apply_inner's Value::Cons path.
        if super::autoload::is_autoload_value(&function, self.symbol_mode()) {
            let name = resolve_sym(sym_id);
            return self.apply_named_autoload_callable(
                name,
                function,
                args,
                rewrite_builtin_wrong_arity,
            );
        }

        let callable_before = self.callable_before_call_snapshot(&function);
        let result = self.apply_untraced(function, args);
        match result.kinded_ref() {
            Err(FlowRef::Signal(sig))
                if sig.symbol == invalid_function_symbol()
                    && !sig.data.first().is_some_and(|operand| operand.is_subr())
                    && !callable_before
                        .unwrap_or_else(|| self.function_value_is_callable(&function)) =>
            {
                Err(signal(
                    LispCondition::InvalidFunction,
                    vec![Value::from_sym_id(sym_id)],
                ))
            }
            _ => result,
        }
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn apply_symbol_callable_untraced(
        &mut self,
        sym_id: SymId,
        args: LispArgVec,
        rewrite_builtin_wrong_arity: bool,
    ) -> EvalResult {
        if super::builtins::is_canonical_symbol_id(sym_id) {
            return self.apply_symbol_callable_untraced_resolved_id(
                sym_id,
                args,
                rewrite_builtin_wrong_arity,
            );
        }

        if self.obarray.is_function_unbound_id(sym_id) {
            return Err(signal(
                LispCondition::VoidFunction,
                vec![Value::from_sym_id(sym_id)],
            ));
        }

        let Some(function) = self.obarray.symbol_function_id(sym_id) else {
            return Err(signal(
                LispCondition::VoidFunction,
                vec![Value::from_sym_id(sym_id)],
            ));
        };

        if super::autoload::is_autoload_value(&function, self.symbol_mode()) {
            let name = resolve_sym(sym_id);
            return self.apply_named_autoload_callable(
                name,
                function,
                args,
                rewrite_builtin_wrong_arity,
            );
        }

        let callable_before = self.callable_before_call_snapshot(&function);
        let result = self.funcall_general_untraced(function, args);
        match result.kinded_ref() {
            Err(FlowRef::Signal(sig))
                if sig.symbol == invalid_function_symbol()
                    && !sig.data.first().is_some_and(|operand| operand.is_subr())
                    && !callable_before
                        .unwrap_or_else(|| self.function_value_is_callable(&function)) =>
            {
                Err(signal(
                    LispCondition::InvalidFunction,
                    vec![Value::from_sym_id(sym_id)],
                ))
            }
            _ => result,
        }
    }

    #[doc(hidden)]
    pub fn apply_symbol_callable_untraced_resolved_id(
        &mut self,
        sym_id: SymId,
        args: LispArgVec,
        rewrite_builtin_wrong_arity: bool,
    ) -> EvalResult {
        match self.resolve_named_call_target_by_id(sym_id) {
            NamedCallTarget::Obarray(func) => {
                if super::autoload::is_autoload_value(&func, self.symbol_mode()) {
                    return self.apply_named_autoload_callable_by_id(
                        sym_id,
                        func,
                        args,
                        rewrite_builtin_wrong_arity,
                    );
                }
                let callable_before = self.callable_before_call_snapshot(&func);
                let result = self.funcall_general_untraced(func, args);
                match result.kinded_ref() {
                    Err(FlowRef::Signal(sig))
                        if sig.symbol == invalid_function_symbol()
                            && !sig.data.first().is_some_and(|operand| operand.is_subr())
                            && !callable_before
                                .unwrap_or_else(|| self.function_value_is_callable(&func)) =>
                    {
                        Err(signal(
                            LispCondition::InvalidFunction,
                            vec![Value::from_sym_id(sym_id)],
                        ))
                    }
                    _ => result,
                }
            }
            NamedCallTarget::Subr(func) => {
                let Some((sym_id, entry)) = subr_entry_from_value(func) else {
                    return Err(signal(
                        LispCondition::InvalidFunction,
                        vec![Value::from_sym_id(sym_id)],
                    ));
                };
                if entry.dispatch_kind == SubrDispatchKind::SpecialForm {
                    return Err(signal(LispCondition::InvalidFunction, vec![func]));
                }
                self.apply_subr_object_with_entry(sym_id, func, &args, entry)
            }
            NamedCallTarget::Void => Err(signal(
                LispCondition::VoidFunction,
                vec![Value::from_sym_id(sym_id)],
            )),
        }
    }

    /// Whether `function` must be judged callable BEFORE the call is made.
    ///
    /// These three call sites rewrite an `invalid-function' signal raised by
    /// the call into one naming the symbol, but only when the callee itself
    /// was not callable -- so the answer has to describe the function value as
    /// it stood before the call, not after.
    ///
    /// For every value kind but one that answer is a pure function of the
    /// value's bits, and a `Copy` value carries those across the call
    /// unchanged, so the test can be deferred to the error path and skipped
    /// altogether on the success path. The exception is a SYMBOL, whose
    /// callability is read out of the obarray and can therefore be changed by
    /// the very call being made; that one is still decided up front.
    #[doc(hidden)]
    pub fn callable_before_call_snapshot(&self, function: &Value) -> Option<bool> {
        function
            .as_symbol_id(self.symbol_mode())
            .is_some()
            .then(|| self.function_value_is_callable(function))
    }

    // Only the callable classifier's symbol arms use this boundary.
    // Keep resolution setup out of its physical callable-kind dispatch.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn resolve_callable_snapshot_symbol(&self, symbol: SymId) -> Option<Value> {
        let resolved = if self.symbols_with_pos_enabled {
            super::builtins::symbols::resolve_indirect_symbol_by_id(self, symbol)
        } else {
            // Delegate to the current checked resolver with constant Bare,
            // including its physical NILP and capture behavior.
            super::builtins::symbols::resolve_indirect_symbol_by_id_in_obarray(
                self.obarray(),
                symbol,
            )
        };
        resolved.map(|(_, function)| function)
    }

    #[doc(hidden)]
    pub fn function_value_is_callable(&self, function: &Value) -> bool {
        // This snapshot follows function cells without running Lisp or crossing
        // a collecting safe point. Keep the current original Value for the
        // positioned nil/t rule while avoiding recursive classifier frames.
        // Dispatch physical kinds once; only the positioned-symbol arm needs
        // projection before following its function cell.
        let mut current = *function;
        loop {
            match current.kind() {
                ValueKind::Veclike(VecLikeType::Lambda)
                | ValueKind::Veclike(VecLikeType::ByteCode)
                | ValueKind::Veclike(VecLikeType::Macro)
                | ValueKind::Veclike(VecLikeType::ModuleFunction) => return true,
                ValueKind::Subr(_) | ValueKind::Veclike(VecLikeType::Subr) => {
                    return super::subr_info::subr_is_callable_function_value(&current);
                }
                ValueKind::Cons => {
                    return super::autoload::is_autoload_value(&current, self.symbol_mode())
                        || matches!(
                            cons_head_symbol_id(&current, self.symbol_mode()),
                            Some(id) if id == lambda_symbol() || id == macro_symbol()
                        );
                }
                ValueKind::Symbol(id) => {
                    let Some(resolved) = self.resolve_callable_snapshot_symbol(id) else {
                        return false;
                    };
                    current = resolved;
                }
                ValueKind::Veclike(VecLikeType::SymbolWithPos) => {
                    // The typed accessor rejects wrappers when policy is Bare.
                    // Enabled wrappers, including nil/t, follow their function
                    // cells; physical nil/t retain the constant false path.
                    let resolved = current
                        .as_symbol_id(self.symbol_mode())
                        .and_then(|id| self.resolve_callable_snapshot_symbol(id));
                    let Some(resolved) = resolved else {
                        return false;
                    };
                    current = resolved;
                }
                _ => return false,
            }
        }
    }
}

fn default_toplevel_binding(specpdl: &[SpecBinding], sym_id: SymId) -> Option<&SpecBinding> {
    specpdl.iter().find(|binding| match binding {
        SpecBinding::Let {
            sym_id: binding_sym,
            ..
        }
        | SpecBinding::LetDefault {
            sym_id: binding_sym,
            ..
        } => *binding_sym == sym_id,
        SpecBinding::NativeUnwind {
            action: NativeUnwindAction::KeyboardBinding(binding),
        } => binding.sym_id == sym_id,
        SpecBinding::LetLocal { .. }
        | SpecBinding::LexicalEnv { .. }
        | SpecBinding::GcRoot { .. }
        | SpecBinding::Backtrace { .. }
        | SpecBinding::Backtrace1 { .. }
        | SpecBinding::Backtrace2 { .. }
        | SpecBinding::BacktraceNative { .. }
        | SpecBinding::Nop
        | SpecBinding::UnwindProtect { .. }
        | SpecBinding::SaveExcursion { .. }
        | SpecBinding::SaveCurrentBuffer { .. }
        | SpecBinding::SaveRestriction { .. }
        | SpecBinding::LoadsInProgress { .. }
        | SpecBinding::NativeUnwind { .. }
        | SpecBinding::RequireStack { .. } => false,
    })
}

pub(crate) fn default_toplevel_value_in_state(
    obarray: &Obarray,
    specpdl: &[SpecBinding],
    buffer_defaults: Option<&[Value]>,
    sym_id: SymId,
) -> Option<Value> {
    match default_toplevel_binding(specpdl, sym_id) {
        Some(SpecBinding::Let { old_value, .. })
        | Some(SpecBinding::LetDefault { old_value, .. }) => old_value.get(),
        Some(SpecBinding::NativeUnwind {
            action: NativeUnwindAction::KeyboardBinding(binding),
        }) => Some(binding.old_value),
        Some(SpecBinding::LetLocal { .. })
        | Some(SpecBinding::LexicalEnv { .. })
        | Some(SpecBinding::GcRoot { .. })
        | Some(SpecBinding::Backtrace { .. })
        | Some(SpecBinding::Backtrace1 { .. })
        | Some(SpecBinding::Backtrace2 { .. })
        | Some(SpecBinding::BacktraceNative { .. })
        | Some(SpecBinding::Nop)
        | Some(SpecBinding::UnwindProtect { .. })
        | Some(SpecBinding::SaveExcursion { .. })
        | Some(SpecBinding::SaveCurrentBuffer { .. })
        | Some(SpecBinding::SaveRestriction { .. })
        | Some(SpecBinding::LoadsInProgress { .. })
        | Some(SpecBinding::NativeUnwind { .. })
        | Some(SpecBinding::RequireStack { .. }) => {
            unreachable!("non-variable bindings are excluded above")
        }
        None => super::data::default_value_in_state(obarray, buffer_defaults, sym_id),
    }
}

/// `(default-toplevel-value SYMBOL)`.
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn default_toplevel_value(ctx: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("default-toplevel-value", &args, 1)?;
    let symbol = SymId::from_value(ctx, args[0])?;
    if let Some(binding) = default_toplevel_binding(ctx.specpdl.as_slice(), symbol) {
        let value = match binding {
            SpecBinding::Let { old_value, .. } | SpecBinding::LetDefault { old_value, .. } => {
                old_value.get()
            }
            SpecBinding::NativeUnwind {
                action: NativeUnwindAction::KeyboardBinding(binding),
            } => Some(binding.old_value),
            _ => unreachable!("default_toplevel_binding returns only variable bindings"),
        };
        return value.ok_or_else(|| signal(LispCondition::VoidVariable, vec![args[0]]));
    }

    // An owner binding of a projected variable is GNU's entry too.
    if let Some(value) = ctx.owner_default_toplevel_value(symbol) {
        return value.ok_or_else(|| signal(LispCondition::VoidVariable, vec![args[0]]));
    }

    // GNU scans the specpdl by exact symbol identity before Fdefault_value
    // resolves aliases. A let through an alias records the resolved target,
    // so querying the alias itself intentionally falls back to its currently
    // visible default instead of exposing the target's saved outer value.
    super::data::default_value_1(ctx, args[0])
}

/// `(set-default-toplevel-value SYMBOL VALUE)`.
///
/// Mirrors GNU `Fset_default_toplevel_value` (`src/eval.c`): only the saved
/// value of an outer dynamic binding is eval-owned. With no such binding, the
/// complete write delegates to data.c's `set_default_internal` path.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn set_default_toplevel_value(ctx: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("set-default-toplevel-value", &args, 2)?;
    let symbol = SymId::from_value(ctx, args[0])?;
    let value = args[1];

    let resolved =
        builtins::resolve_variable_alias_id_in_obarray(&ctx.obarray, symbol).unwrap_or(symbol);
    let mark_display_dirty =
        neovm_edit::buffer::buffer::variable_affects_display_by_sym_id(resolved);

    if set_default_toplevel_value_in_state(
        ctx.specpdl.as_mut_slice(),
        symbol,
        value,
        mark_display_dirty,
    ) || ctx.set_owner_default_toplevel_value(symbol, value, mark_display_dirty)
    {
        // The visible binding has not changed yet, so GNU neither notifies
        // watchers nor publishes a runtime-variable update at this point.
        // For display-affecting variables, `display_dirty_on_unwind` on the
        // rewritten binding itself publishes the deferred permanent change
        // when that binding actually unwinds.
        ctx.note_macro_expansion_mutation();
    } else {
        super::data::set_default_internal(
            ctx,
            args[0],
            value,
            neovm_value::symbol::SetInternalBind::Set,
        )?;
    }

    Ok(Value::NIL)
}

pub(crate) fn set_default_toplevel_value_in_state(
    specpdl: &mut [SpecBinding],
    sym_id: SymId,
    value: Value,
    mark_display_dirty: bool,
) -> bool {
    for binding in specpdl.iter_mut() {
        match binding {
            SpecBinding::Let {
                display_dirty_on_unwind,
                sym_id: binding_sym,
                old_value,
            }
            | SpecBinding::LetDefault {
                display_dirty_on_unwind,
                sym_id: binding_sym,
                old_value,
                ..
            } if *binding_sym == sym_id => {
                old_value.set(Some(value));
                if mark_display_dirty {
                    *display_dirty_on_unwind = true;
                }
                return true;
            }
            SpecBinding::NativeUnwind {
                action: NativeUnwindAction::KeyboardBinding(binding),
            } if binding.sym_id == sym_id => {
                neovm_value::tagged::gc::note_root_overwrite(binding.old_value);
                binding.old_value = value;
                if mark_display_dirty {
                    binding.display_dirty_on_unwind = true;
                }
                return true;
            }
            SpecBinding::Let { .. }
            | SpecBinding::LetDefault { .. }
            | SpecBinding::LetLocal { .. }
            | SpecBinding::LexicalEnv { .. }
            | SpecBinding::GcRoot { .. }
            | SpecBinding::Backtrace { .. }
            | SpecBinding::Backtrace1 { .. }
            | SpecBinding::Backtrace2 { .. }
            | SpecBinding::BacktraceNative { .. }
            | SpecBinding::Nop
            | SpecBinding::UnwindProtect { .. }
            | SpecBinding::SaveExcursion { .. }
            | SpecBinding::SaveCurrentBuffer { .. }
            | SpecBinding::SaveRestriction { .. }
            | SpecBinding::LoadsInProgress { .. }
            | SpecBinding::NativeUnwind { .. }
            | SpecBinding::RequireStack { .. } => {}
        }
    }
    false
}

pub(crate) fn set_runtime_binding_in_state(
    ctx: &mut Context,
    sym_id: SymId,
    value: Value,
) -> Result<Option<neovm_edit::buffer::BufferId>, Flow> {
    // SAFETY: this checked, noncalling value/BLV store never changes a function
    // cell, canonical debugger descriptor or manager identity; no interior escapes.
    let locus = unsafe {
        ctx.obarray.with_legacy_value_write(|obarray| {
            set_runtime_binding(
                obarray,
                &mut ctx.edit.buffers,
                ctx.owner.slab_mut(),
                ctx.specpdl.as_slice(),
                sym_id,
                value,
            )
        })
    }?;
    // The bytecode VM (`assign_var_id`) and other raw-state
    // callers route writes through this entry point. Mark redisplay dirty for
    // display-affecting vars so byte-compiled assignment repaints exactly like
    // the tree-walk interpreter.
    let resolved =
        builtins::resolve_variable_alias_id_in_obarray(&ctx.obarray, sym_id).unwrap_or(sym_id);
    if let Some(buf_id) = locus
        && ctx.binding_write_was_buffer_local(resolved, buf_id)
    {
        ctx.mark_buffer_redisplay_dirty_if_display_var_resolved(buf_id, resolved);
    } else {
        ctx.mark_redisplay_dirty_if_display_var_resolved(resolved);
    }
    Ok(locus)
}

pub(crate) fn let_shadows_buffer_binding_p_in_state(
    specpdl: &[SpecBinding],
    buffers: &BufferManager,
    sym_id: SymId,
) -> bool {
    let current = buffers.current_buffer_id();
    specpdl.iter().rev().any(|entry| match entry {
        SpecBinding::LetDefault {
            sym_id: s,
            buffer_id,
            ..
        } => *s == sym_id && buffer_id.get() == current,
        SpecBinding::LetLocal { .. }
        | SpecBinding::Let { .. }
        | SpecBinding::LexicalEnv { .. }
        | SpecBinding::GcRoot { .. }
        | SpecBinding::Backtrace { .. }
        | SpecBinding::Backtrace1 { .. }
        | SpecBinding::Backtrace2 { .. }
        | SpecBinding::BacktraceNative { .. }
        | SpecBinding::Nop
        | SpecBinding::UnwindProtect { .. }
        | SpecBinding::SaveExcursion { .. }
        | SpecBinding::SaveCurrentBuffer { .. }
        | SpecBinding::SaveRestriction { .. }
        | SpecBinding::LoadsInProgress { .. }
        | SpecBinding::NativeUnwind { .. }
        | SpecBinding::RequireStack { .. } => false,
    })
}

/// The storage half of GNU `set_internal` (`src/data.c:1644-1830`): pick the
/// cell the assignment lands in and write it.
///
/// Takes a [`ForwardChecked`] rather than a `Value` so that the forward type's
/// rule cannot be skipped by adding another assignment path here.
pub(super) fn store_runtime_binding(
    obarray: &mut Obarray,
    buffers: &mut BufferManager,
    owner: Option<&mut owner_bindings::OwnerSlab>,
    specpdl: &[SpecBinding],
    sym_id: SymId,
    checked: ForwardChecked,
) -> Option<neovm_edit::buffer::BufferId> {
    use neovm_value::symbol::{SetInternalBind, SymbolRedirect};

    let value = checked.value();
    let symbol = obarray.get_by_id(sym_id);
    let symbol_is_interned_global = symbol.is_some_and(|s| s.is_interned_global());

    // Phase 10E: route writes for LOCALIZED symbols through the BLV
    // machinery. Mirrors GNU `set_internal` SYMBOL_LOCALIZED arm
    // (`data.c:1687-1762`) and the vm.rs assign_var_id LOCALIZED
    // path — keeps the eval.rs and vm.rs hot paths semantically
    // identical so a buffer-local visible from the bytecode VM is
    // also visible from the tree-walk interpreter and the `set`
    // builtin.
    let redirect = symbol.map(|s| s.redirect());
    if matches!(redirect, Some(SymbolRedirect::Localized))
        && let Some(buf_id) = buffers.current_buffer_id()
    {
        let (cur_val, alist) = match buffers.get(buf_id) {
            Some(buf) => (Value::make_buffer(buf.id()), buf.local_var_alist_value()),
            None => (Value::NIL, Value::NIL),
        };
        let new_alist = obarray.set_internal_localized_with(
            sym_id,
            value,
            cur_val,
            alist,
            SetInternalBind::Set,
            || let_shadows_buffer_binding_p_in_state(specpdl, buffers, sym_id),
        );
        if let Some(buf) = buffers.get_mut(buf_id) {
            buf.replace_local_var_alist(sym_id, new_alist);
        }
        return Some(buf_id);
    }

    // Phase 10D: ordinary `setq` on a FORWARDED BUFFER_OBJFWD symbol
    // mirrors GNU `set_internal` (`data.c:1774-1784`):
    //
    //   - always-local slots write the current buffer slot directly
    //   - conditional slots with an existing local flag write the
    //     current buffer slot directly
    //   - conditional slots without a local flag auto-create a local
    //     binding, unless a surrounding `let` is shadowing the buffer
    //     binding, in which case the write targets the default path
    //     (`set_default_internal`)
    //
    // The descriptor decides the arm, as GNU's `BUFFER_OBJFWDP` does: a
    // per-buffer slot's own descriptor names its slot, so no other cell
    // reads the slot table here.
    if matches!(redirect, Some(SymbolRedirect::Forwarded))
        && let Some(buf_fwd) = symbol
            .and_then(|s| s.forwarded_descriptor())
            .and_then(|fwd| fwd.as_buffer_obj_fwd())
    {
        // A thread projection's header names no slot: this owner's binding
        // takes the store, or the variable it projects.
        let Some(slot) = buf_fwd.buffer_slot() else {
            return thread_projection::store_projected_runtime_binding(
                obarray, buffers, owner, specpdl, sym_id, checked,
            );
        };
        debug_assert!(
            neovm_edit::buffer::buffer::lookup_buffer_slot_by_sym_id(sym_id).is_some_and(|info| {
                info.offset == slot && info.local_flags_idx == buf_fwd.local_flags_idx
            }),
            "a per-buffer descriptor is its slot's own"
        );
        if symbol_is_interned_global && let Some(current_id) = buffers.current_buffer_id() {
            let has_local = buffers
                .get(current_id)
                .map(|buf| buf_fwd.local_flags_idx < 0 || buf.slot_local_flag(slot))
                .unwrap_or(false);
            if has_local {
                let _ = buffers.set_buffer_local_property_by_sym_id(current_id, sym_id, value);
                return Some(current_id);
            }

            let let_shadows = let_shadows_buffer_binding_p_in_state(specpdl, buffers, sym_id);
            if let_shadows {
                if let Some(info) = neovm_edit::buffer::buffer::lookup_buffer_slot_by_sym_id(sym_id)
                {
                    buffers.set_buffer_default_slot(info, value);
                }
                return None;
            }

            let _ = buffers.set_buffer_local_property_by_sym_id(current_id, sym_id, value);
            return Some(current_id);
        }
    }

    // Non-forwarded per-buffer variables like `buffer-undo-list`
    // still live behind the generic buffer-local storage helpers.
    // Preserve the pre-Phase-10 behavior for those names: if the
    // current buffer already reports the variable as local, write the
    // current buffer binding instead of the obarray cell.
    // Non-localized globals are never in any `local_var_alist`, so skip the
    // per-buffer scan for them (slot/undo names still resolve inside the gated
    // call). `redirect` was fetched above. See `Obarray::is_localized`.
    let sym_is_localized = matches!(redirect, Some(SymbolRedirect::Localized));
    if symbol_is_interned_global
        && let Some(current_id) = buffers.current_buffer_id()
        && let Some(buf) = buffers.get(current_id)
        && buf.has_buffer_local_by_sym_id_gated(sym_id, sym_is_localized)
    {
        let _ = buffers.set_buffer_local_property_by_sym_id(current_id, sym_id, value);
        return Some(current_id);
    }

    obarray.set_canonical_value(CanonicalAccess::STORAGE, sym_id, value);
    None
}

/// Map the buffer module's typed predicate failure into GNU-compatible Lisp
/// signal data. Keeping this conversion at the evaluator boundary lets the
/// buffer storage layer remain independent of non-local control flow.
pub(crate) fn validate_buffer_slot_write(
    predicate: neovm_edit::buffer::buffer::BufferSlotPredicate,
    value: Value,
) -> Result<(), Flow> {
    use neovm_edit::buffer::buffer::BufferSlotPredicateError;

    match predicate.check(value) {
        Ok(()) => Ok(()),
        Err(BufferSlotPredicateError::WrongType(predicate_name)) => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol(predicate_name), value],
        )),
        Err(BufferSlotPredicateError::Choice(message))
        | Err(BufferSlotPredicateError::Range(message)) => Err(signal(
            LispCondition::Error,
            vec![Value::string(message), value],
        )),
    }
}

/// Map a forwarded slot's refusal onto GNU's signal data.
pub(crate) fn forward_store_signal(
    error: neovm_value::forward::ForwardStoreError,
    value: Value,
) -> Flow {
    use neovm_edit::buffer::buffer::BufferSlotPredicateError;
    use neovm_value::forward::ForwardStoreError;

    match error {
        ForwardStoreError::WrongType(predicate_name)
        | ForwardStoreError::Predicate(BufferSlotPredicateError::WrongType(predicate_name)) => {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol(predicate_name), value],
            )
        }
        // GNU `xsignal1 (Qoverflow_error, newval)` (`src/data.c:1480`).
        ForwardStoreError::Overflow => signal("overflow-error", vec![value]),
        ForwardStoreError::Predicate(
            BufferSlotPredicateError::Choice(message) | BufferSlotPredicateError::Range(message),
        ) => signal(LispCondition::Error, vec![Value::string(message), value]),
    }
}

/// A value the forward type governing an assignment has accepted, in the form
/// that assignment will store.
///
/// [`check_forwarded_store`] is the only constructor and
/// [`store_runtime_binding`] takes nothing else, so no assignment path can
/// reach a forwarded symbol's storage without the type's rule having run.
/// That is the whole point of GNU putting `store_symval_forwarding` *below*
/// `set_internal` rather than beside it (`src/data.c:1469-1530`): the rule is
/// not something `Fset`, `set_default`, `specbind` and the bytecode `varset`
/// each have to remember.
#[derive(Copy, Clone, Debug)]
pub(crate) struct ForwardChecked(Value);

impl ForwardChecked {
    /// The value to store -- which is not always the value handed in: a
    /// `Lisp_Fwd_Bool` slot coerces to `!NILP (newval)` instead of signalling.
    #[inline]
    #[doc(hidden)]
    pub fn value(self) -> Value {
        self.0
    }
}

/// The forward descriptor an assignment to `sym_id` has to satisfy, if any.
///
/// GNU reaches `store_symval_forwarding` two ways for an ordinary `setq`: the
/// SYMBOL_FORWARDED arm (`src/data.c:1766-1830`) and the SYMBOL_LOCALIZED arm
/// via `blv->fwd` (`src/data.c:1794`), which is how a `DEFVAR_INT` variable
/// that some buffer made local keeps its integer slot.  Both are covered here.
fn assignment_forwarder(obarray: &Obarray, sym_id: SymId) -> Option<neovm_value::forward::FwdRef> {
    use neovm_value::symbol::SymbolRedirect;

    match obarray.get_by_id(sym_id).map(|symbol| symbol.redirect()) {
        // Safety: `install_*fwd` leaks every descriptor it installs.
        Some(SymbolRedirect::Forwarded) => obarray.forwarder(sym_id),
        Some(SymbolRedirect::Localized) => obarray.blv(sym_id).and_then(|blv| blv.fwd),
        _ => None,
    }
}

/// Which of GNU's two stores an assignment performs.
///
/// It matters for exactly one forward variant.  A per-buffer slot that has no
/// local value in the current buffer is written by `set_default_internal`,
/// which reaches `set_per_buffer_default` WITHOUT going through
/// `store_symval_forwarding` (`src/data.c:2080-2113`), so the slot predicate
/// does not apply there; `do_specbind` routes exactly that case to it
/// (`src/eval.c:3606-3617`).  Every other variant is checked either way.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum ForwardStoreSite {
    /// An ordinary `setq` / `set`, GNU `set_internal`.
    Set,
    /// A `let` binding, GNU `do_specbind`.
    Bind,
    /// `set-default` / `setq-default`, GNU `set_default_internal`, which
    /// writes a per-buffer slot's shared default without the predicate.
    SetDefault,
}

/// Run GNU `store_symval_forwarding`'s type switch for this assignment.
pub(crate) fn check_forwarded_store_at(
    obarray: &Obarray,
    buffers: &BufferManager,
    specpdl: &[SpecBinding],
    sym_id: SymId,
    value: Value,
    site: ForwardStoreSite,
) -> Result<ForwardChecked, Flow> {
    use neovm_value::forward::LispFwdType;

    let Some(fwd) = assignment_forwarder(obarray, sym_id) else {
        return Ok(ForwardChecked(value));
    };
    if fwd.ty() == LispFwdType::BufferObj
        && let Some(projection) = fwd.thread_projection()
    {
        return check_projected_store(projection, buffers, specpdl, sym_id, value, site);
    }
    check_store_through(fwd, buffers, specpdl, sym_id, value, site)
}

/// [`check_forwarded_store_at`] once the governing forwarder FWD is known.
#[inline(always)]
fn check_store_through(
    fwd: neovm_value::forward::FwdRef,
    buffers: &BufferManager,
    specpdl: &[SpecBinding],
    sym_id: SymId,
    value: Value,
    site: ForwardStoreSite,
) -> Result<ForwardChecked, Flow> {
    use neovm_value::forward::LispFwdType;

    if fwd.ty() == LispFwdType::BufferObj {
        if site == ForwardStoreSite::SetDefault {
            return Ok(ForwardChecked(value));
        }
        let Some(current_id) = buffers.current_buffer_id() else {
            return Ok(ForwardChecked(value));
        };
        let Some(info) = neovm_edit::buffer::buffer::lookup_buffer_slot_by_sym_id(sym_id) else {
            return Ok(ForwardChecked(value));
        };
        let has_local = buffers
            .get(current_id)
            .is_some_and(|buffer| info.local_flags_idx < 0 || buffer.slot_local_flag(info.offset));
        let writes_live_slot = match site {
            ForwardStoreSite::Set => {
                has_local || !let_shadows_buffer_binding_p_in_state(specpdl, buffers, sym_id)
            }
            ForwardStoreSite::Bind => has_local,
            ForwardStoreSite::SetDefault => unreachable!("returned above"),
        };
        if !writes_live_slot {
            return Ok(ForwardChecked(value));
        }
    }
    match fwd.store(value) {
        Ok(store) => Ok(ForwardChecked(store.canonical_value())),
        Err(error) => Err(forward_store_signal(error, value)),
    }
}

/// [`check_forwarded_store_at`] for a thread-projected variable: the rule of
/// the forwarder its logical arm has (none for a plain cell, the BLV's for a
/// localized one, the builtin's own for a forwarded one).
#[cold]
#[inline(never)]
fn check_projected_store(
    projection: &neovm_value::forward::ThreadProjectionDescriptor,
    buffers: &BufferManager,
    specpdl: &[SpecBinding],
    sym_id: SymId,
    value: Value,
    site: ForwardStoreSite,
) -> Result<ForwardChecked, Flow> {
    match projection.logical_forwarder() {
        None => Ok(ForwardChecked(value)),
        Some(fwd) => check_store_through(fwd, buffers, specpdl, sym_id, value, site),
    }
}

/// [`check_forwarded_store_at`] for an ordinary assignment.
pub(crate) fn check_forwarded_store(
    obarray: &Obarray,
    buffers: &BufferManager,
    specpdl: &[SpecBinding],
    sym_id: SymId,
    value: Value,
) -> Result<ForwardChecked, Flow> {
    check_forwarded_store_at(
        obarray,
        buffers,
        specpdl,
        sym_id,
        value,
        ForwardStoreSite::Set,
    )
}

/// The Lisp-visible assignment entry point: check the forward type, then
/// store. Every `setq` spelling funnels through here.
#[doc(hidden)]
pub fn set_runtime_binding(
    obarray: &mut Obarray,
    buffers: &mut BufferManager,
    owner: Option<&mut owner_bindings::OwnerSlab>,
    specpdl: &[SpecBinding],
    sym_id: SymId,
    value: Value,
) -> Result<Option<neovm_edit::buffer::BufferId>, Flow> {
    let checked = check_forwarded_store(obarray, buffers, specpdl, sym_id, value)?;
    Ok(store_runtime_binding(
        obarray, buffers, owner, specpdl, sym_id, checked,
    ))
}

/// GNU's `set_internal` refuses `unbinding_p` for any symbol whose storage is
/// a forwarder -- `error ("Built-in variable may not be unbound : %s")` at
/// `src/data.c:1725-1728` (localized-with-forwarder) and `:1805-1807`
/// (forwarded).  There is no "unbound" bit pattern in a C slot, so the state
/// simply does not exist; the same is true of a [`neovm_value::forward::LispIntFwd`]
/// here, which is why this has to be a signal rather than a silent no-op.
pub(crate) fn check_forwarded_unbind(
    obarray: &Obarray,
    sym_id: SymId,
    reported: Value,
) -> Result<(), Flow> {
    let Some(fwd) = assignment_forwarder(obarray, sym_id) else {
        return Ok(());
    };
    if let Some(projection) = fwd.thread_projection()
        && projection.logical_forwarder().is_none()
    {
        // A projected plain or forwarder-less localized variable can be
        // unbound, as it could unprojected.
        return Ok(());
    }
    Err(signal(
        LispCondition::Error,
        vec![Value::string(format!(
            "Built-in variable may not be unbound : {}",
            neovm_value::intern::resolve_sym(reported.as_bare_symbol_id().unwrap_or(sym_id))
        ))],
    ))
}

impl Context {
    /// Call a registered subr value directly. Returns None if VALUE is not a
    /// fully registered subr.
    ///
    /// Direct internal callers pass an owned `Vec<Value>` without a Lisp
    /// caller-root frame (`bc_buf`, `NativeArgs`, `backtrace_args_stack`, or
    /// `eval_call_roots`), so root any heap arguments in `eval_temp_roots` for
    /// the duration of the dispatch.
    pub(crate) fn dispatch_subr_value(
        &mut self,
        function: Value,
        args: Vec<Value>,
    ) -> Option<EvalResult> {
        let sym_id = function.as_subr_id()?;
        let wrong_arity_callee = Value::from_sym_id(sym_id);
        let saved_roots = self.save_eval_temp_roots();
        for &arg in &args {
            if arg.is_heap_object() {
                self.push_eval_temp_root(arg);
            }
        }
        let result = self.dispatch_subr_value_internal(function, &args, wrong_arity_callee);
        self.restore_eval_temp_roots(saved_roots);
        result
    }

    /// Resolve a symbol identity to its canonical subr object and call it.
    /// Returns None if the symbol's canonical name has no registered subr.
    /// Supports uninterned symbols: falls back to canonical SymId via NameId lookup.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn dispatch_subr_id(
        &mut self,
        sym_id: SymId,
        args: Vec<Value>,
    ) -> Option<EvalResult> {
        // Try the sym_id directly first
        let resolved = if lookup_global_subr_entry(sym_id).is_some() {
            sym_id
        } else {
            // Fall back to canonical symbol for this name (handles uninterned SymIds)
            let name_id = symbol_name_id(sym_id);
            let canonical = neovm_value::intern::canonical_symbol_for_name(name_id)?;
            lookup_global_subr_entry(canonical)?;
            canonical
        };
        let function = <Value as SubrValueExt>::subr_from_sym_id(resolved);
        self.dispatch_subr_value(function, args)
    }

    pub(crate) fn dispatch_subr(&mut self, name: &str, args: Vec<Value>) -> Option<EvalResult> {
        self.dispatch_subr_id(intern(name), args)
    }

    // -----------------------------------------------------------------------

    #[doc(hidden)]
    pub fn lexenv_declares_special_cached_in(&self, lexenv: Value, sym_id: SymId) -> bool {
        let lexenv_bits = lexenv.bits();
        let cache = &self.lexenv_special_cache;
        if let Some(declared_special) = cache.find(lexenv_bits, sym_id) {
            return declared_special;
        }

        let declared_special = self.lexenv_declares_special_cache_miss(lexenv, sym_id);
        cache.push(LexenvSpecialCacheEntry {
            lexenv_bits,
            symbol: sym_id,
            declared_special,
        });
        declared_special
    }

    /// This private boundary is called only after a special-declaration cache
    /// miss. Keep the two lexical scans out of the small cache probe so the
    /// existing helper's callers can retain their ordinary compiler shape.
    #[inline(never)]
    #[doc(hidden)]
    pub fn lexenv_declares_special_cache_miss(&self, lexenv: Value, sym_id: SymId) -> bool {
        if self.symbols_with_pos_enabled {
            lexical_symbols::declares_special(lexenv, sym_id)
        } else {
            lexenv_declares_special(lexenv, sym_id)
        }
    }

    #[doc(hidden)]
    pub fn lexbound_p_in_specpdl(&self, sym_id: SymId) -> bool {
        // Mirrors GNU eval.c `lexbound_p`: scan saved
        // `internal-interpreter-environment` values on the specpdl, not the
        // current lexical environment.
        for binding in self.specpdl.iter().rev() {
            if let SpecBinding::LexicalEnv { old_lexenv } = binding
                && (if self.symbols_with_pos_enabled {
                    lexical_symbols::assq(*old_lexenv, sym_id)
                } else {
                    lexenv_assq(*old_lexenv, sym_id)
                })
                .is_some()
            {
                return true;
            }
        }
        false
    }

    /// Assign a value to a variable identified by SymId.
    /// Uses the SymId directly for lexenv/dynamic lookup, preserving
    /// uninterned symbol identity (like Emacs's EQ-based setq).
    #[doc(hidden)]
    pub fn assign_by_id(&mut self, sym_id: SymId, value: Value) {
        let _ = self.assign_by_id_with_locus(sym_id, value);
    }

    /// Mutate the lexical cell for the exact source symbol, if one exists.
    ///
    /// GNU `eval_sub`/`Fsetq` performs this EQ-based lookup before entering
    /// `Fset`, where variable aliases, watchers, and runtime storage apply.
    /// Keeping that boundary explicit prevents a `defvaralias` target from
    /// stealing reads or writes from a lexical binding of the alias itself.
    #[doc(hidden)]
    pub fn try_assign_lexical_binding_by_id(&mut self, sym_id: SymId, value: Value) -> bool {
        if self.lexical_binding()
            && let Some(cell_id) = self.lexenv_assq_cached_in(self.lexenv, sym_id)
        {
            lexenv_set(cell_id, value);
            return true;
        }
        false
    }

    #[doc(hidden)]
    pub fn assign_by_id_with_locus(
        &mut self,
        sym_id: SymId,
        value: Value,
    ) -> Result<Option<neovm_edit::buffer::BufferId>, Flow> {
        // GNU `setq` follows the same rule as `eval_sub`: if a lexical binding
        // cell exists, mutate it directly. Declared-special affects whether
        // that cell was created, not whether assignment should reuse it.
        if self.try_assign_lexical_binding_by_id(sym_id, value) {
            return Ok(None);
        }

        self.try_set_runtime_binding_by_id(sym_id, value)
    }

    /// Implement GNU `setq`'s two-stage assignment protocol.
    ///
    /// Stage 1 mutates an exact lexical binding directly. Stage 2, reached
    /// only when no such binding exists, delegates to the runtime variable
    /// model: resolve aliases, enforce constants, notify watchers, and write
    /// the global/buffer-local/forwarded storage.
    #[doc(hidden)]
    pub fn assign_setq_by_id(&mut self, sym_id: SymId, value: Value) -> EvalResult {
        if self.try_assign_lexical_binding_by_id(sym_id, value) {
            return Ok(value);
        }
        self.assign_setq_dynamic_by_id(sym_id, value)
    }

    /// Stage 2 of [`Self::assign_setq_by_id`]: SYM_ID has no lexical binding
    /// cell, so the runtime variable model takes the write.
    ///
    /// GNU `set_internal` (`src/data.c`) with `SYMBOL_UNTRAPPED_WRITE` and
    /// `SYMBOL_PLAINVAL` is one flag test and `SET_SYMBOL_VAL`. That shape is
    /// [`Self::try_set_plain_variable`]: one plain store, no alias walk, no
    /// watcher, no buffer-local lookup. Every other shape falls through.
    #[inline(always)]
    #[doc(hidden)]
    pub fn assign_setq_dynamic_by_id(&mut self, sym_id: SymId, value: Value) -> EvalResult {
        if self.try_set_plain_variable(sym_id, value) {
            return Ok(value);
        }
        let resolved_id = super::builtins::resolve_variable_alias_id(self, sym_id)?;
        if self.obarray.is_constant_id(resolved_id)
            && !self.has_local_binding_by_id(sym_id)
            && (resolved_id == sym_id || !self.has_local_binding_by_id(resolved_id))
            && let Some(result) = super::builtins::constant_set_outcome_in_obarray(
                self.obarray(),
                resolved_id,
                value_from_symbol_id(sym_id),
                value,
            )
        {
            return result;
        }

        let where_value = self.variable_watcher_where_for_set_by_id(resolved_id);
        self.run_variable_watchers_by_id_with_where(
            resolved_id,
            &value,
            &Value::NIL,
            "set",
            &where_value,
        )?;
        self.try_set_runtime_binding_by_id(resolved_id, value)?;
        Ok(value)
    }

    #[doc(hidden)]
    pub fn assign(&mut self, name: &str, value: Value) {
        self.assign_by_id(intern(name), value);
    }

    #[doc(hidden)]
    pub fn try_set_runtime_binding_by_id(
        &mut self,
        sym_id: SymId,
        value: Value,
    ) -> Result<Option<neovm_edit::buffer::BufferId>, Flow> {
        let checked = check_forwarded_store(
            &self.obarray,
            &self.edit.buffers,
            &self.specpdl,
            sym_id,
            value,
        )?;
        // A `Lisp_Fwd_Bool` slot stores `!NILP (newval)`, so every mirror of
        // this write has to see what the forwarder accepted, not what the
        // caller passed.
        let value = checked.value();
        // SAFETY: this noncalling value/BLV store leaves function cells and
        // canonical descriptor identity untouched; its manager loan cannot escape.
        // Live forwarded Boolean contents remain canonical and are read afresh.
        let locus = unsafe {
            self.obarray.with_legacy_value_write(|obarray| {
                store_runtime_binding(
                    obarray,
                    &mut self.edit.buffers,
                    self.owner.slab_mut(),
                    &self.specpdl,
                    sym_id,
                    checked,
                )
            })
        };
        let resolved =
            builtins::resolve_variable_alias_id_in_obarray(&self.obarray, sym_id).unwrap_or(sym_id);
        if let Some(buf_id) = locus
            && self.binding_write_was_buffer_local(resolved, buf_id)
        {
            self.publish_buffer_local_binding_write_by_resolved_id(buf_id, resolved, value);
        } else {
            self.publish_runtime_binding_write_by_resolved_id(resolved, value);
        }
        Ok(locus)
    }

    /// Void the plain cell SYM_ID names, without watchers: what GNU
    /// `Fmakunbound`'s alias arm (`src/data.c:779-783`) and
    /// `internal-delete-indirect-variable` leave once the alias is undone.
    /// Any other arm is voided by `set_internal`'s store,
    /// [`Self::set_internal_after_watchers`].
    #[doc(hidden)]
    pub fn makunbound_runtime_binding_by_id(&mut self, sym_id: SymId) {
        // SAFETY: this short noncalling phase voids the plain value cell through
        // Obarray's P6.1 CellWrite seam and its seqlock/SATB protocol. It cannot
        // change dispatch metadata or leak a manager or symbol reference.
        unsafe {
            self.obarray.with_legacy_value_write(|obarray| {
                obarray.makunbound_canonical(CanonicalAccess::STORAGE, sym_id)
            });
        }
        self.publish_runtime_binding_write_by_resolved_id(sym_id, Value::NIL);
    }

    /// Return whether an exact lexical or dynamic binding is active.
    ///
    /// The dynamic case matters for GNU-compatible lambda parameters named
    /// `nil` or `t`: their specpdl binding is assignable even though the
    /// corresponding global symbol is constant.
    #[doc(hidden)]
    pub fn has_local_binding_by_id(&self, sym_id: SymId) -> bool {
        self.lexenv_assq_cached_in(self.lexenv, sym_id).is_some()
            || self
                .specpdl
                .iter()
                .rev()
                .any(|entry| matches!(entry, SpecBinding::Let { sym_id: s, .. } if *s == sym_id))
    }

    #[doc(hidden)]
    /// GNU `frame_resize_pixelwise` as it stands now (a `DEFVAR_BOOL`).
    pub fn resize_grid(&self) -> crate::emacs_core::eval::data::window_state::ResizeGrid {
        use crate::emacs_core::eval::data::window_state::ResizeGrid;
        let pixelwise = self
            .visible_runtime_variable_value_by_id(intern("frame-resize-pixelwise"))
            .ok()
            .flatten()
            .is_some_and(|value| value.is_truthy());
        if pixelwise {
            ResizeGrid::Pixels
        } else {
            ResizeGrid::Characters
        }
    }

    /// The value native code sees where GNU's C code reads a `DEFVAR` global:
    /// the dynamic value in the current buffer, or nil when it is void.
    ///
    /// A lexical binding of the same name is not visible here. Only the
    /// evaluation of a symbol in Lisp code looks at the lexical environment.
    pub fn visible_variable_value_or_nil(&self, name: &str) -> Value {
        self.visible_variable_value_or_nil_by_id(intern(name))
    }

    #[doc(hidden)]
    pub fn visible_variable_value_or_nil_by_id(&self, sym_id: SymId) -> Value {
        self.visible_runtime_variable_value_by_id(sym_id)
            .ok()
            .flatten()
            .unwrap_or(Value::NIL)
    }

    /// Read one of the variables `truncate_undo_list' consults, the way GNU's
    /// C code sees it.
    ///
    /// GNU reads C globals reached through `DEFVAR_INT' / `DEFVAR_LISP'
    /// symbols, so no lexical binding of the same name can shadow them; only
    /// the dynamic value visible in the current buffer counts. Void reads back
    /// as nil, which is the "no limit" / "no function" case at
    /// `src/undo.c:352-356`.
    #[doc(hidden)]
    pub fn undo_truncation_variable(&self, name: &str) -> Value {
        self.visible_runtime_variable_value_by_id(intern(name))
            .ok()
            .flatten()
            .unwrap_or(Value::NIL)
    }
}

/// Read the truncation limits out of the bindings visible in the current
/// buffer, which is what GNU's `set_buffer_internal (b)` at the top of
/// `truncate_undo_list' (src/undo.c:296-306) arranges for.
///
/// The edit layer cannot name `Context`, so its GC compaction reads the
/// same four variables through the `EditHost` adapter in
/// `editing::undo`; this impl is the core-side bindings for callers that
/// already hold a `Context`.
impl neovm_edit::buffer::UndoLimitBindings for Context {
    fn undo_limit(&self) -> Value {
        self.undo_truncation_variable("undo-limit")
    }

    fn undo_strong_limit(&self) -> Value {
        self.undo_truncation_variable("undo-strong-limit")
    }

    fn undo_outer_limit(&self) -> Value {
        self.undo_truncation_variable("undo-outer-limit")
    }

    fn undo_outer_limit_function(&self) -> Value {
        self.undo_truncation_variable("undo-outer-limit-function")
    }
}

impl Context {
    /// What `inhibit-eol-conversion` holds right now, for the coding
    /// conversion that is about to run.
    ///
    /// GNU's `inhibit_eol_conversion` is a `DEFVAR_BOOL` C global
    /// (src/coding.c:12022), so it is read through the same dynamic value in
    /// every conversion and no lexical binding of the name can shadow it --
    /// hence `visible_runtime_variable_value_by_id` and not
    /// `visible_variable_value_or_nil`.  Void reads back as nil, which is the
    /// variable's own initial value (src/coding.c:12027).
    ///
    /// Call this at the point of CONVERSION, never at the point where a coding
    /// system is chosen: see
    /// [`EolConversion`](neovm_text::emacs_core::coding::EolConversion) for the
    /// measurement that pins the difference.
    #[doc(hidden)]
    pub fn eol_conversion(&self) -> neovm_text::emacs_core::coding::EolConversion {
        neovm_text::emacs_core::coding::EolConversion::from_lisp(
            self.visible_runtime_variable_value_by_id(INHIBIT_EOL_CONVERSION.id())
                .ok()
                .flatten()
                .unwrap_or(Value::NIL),
        )
    }

    #[doc(hidden)]
    pub fn visible_runtime_variable_value_by_id(
        &self,
        sym_id: SymId,
    ) -> Result<Option<Value>, Flow> {
        let resolved = builtins::resolve_variable_alias_id_in_obarray(&self.obarray, sym_id)?;
        Ok(self.visible_runtime_variable_value_by_id_resolved(resolved))
    }

    #[doc(hidden)]
    pub fn visible_runtime_variable_value_by_id_resolved(&self, resolved: SymId) -> Option<Value> {
        // Canonicality is only consulted by the rare fallback arms below;
        // check the (2-instruction) id compares first so the common read
        // skips the epoch-checked TLS canonical lookup entirely.
        use neovm_value::symbol::SymbolRedirect;
        if let Some(sym) = self.obarray.get_by_id(resolved) {
            match sym.redirect() {
                SymbolRedirect::Localized => {
                    if let Some(buf) = self.edit.buffers.current_buffer()
                        && let Some(value) = self.obarray.read_localized_in_buffer(resolved, buf)
                    {
                        if value.is_unbound() {
                            return None;
                        }
                        return Some(value);
                    }
                }
                SymbolRedirect::Forwarded => {
                    if sym
                        .forwarded_descriptor()
                        .is_some_and(|fwd| fwd.ty() == neovm_value::forward::LispFwdType::Int)
                        && let Some(value) = self.derived_memory_use_read(resolved)
                    {
                        return Some(value);
                    }
                    if let Some(lookup) = self.forwarded_buffer_obj_value(resolved, sym) {
                        return match lookup {
                            SymbolValueLookup::Bound(value) => Some(value),
                            SymbolValueLookup::Unbound => None,
                        };
                    }
                }
                SymbolRedirect::Plainval | SymbolRedirect::Varalias => {}
            }
        }

        if resolved == buffer_undo_list_symbol()
            && is_canonical_id(resolved)
            && let Some(buf) = self.edit.buffers.current_buffer()
            && let Some(binding) = buf.get_buffer_local_binding_by_sym_id(resolved)
        {
            return binding.as_value();
        }

        if let Some(value) = self
            .obarray
            .canonical_value(CanonicalAccess::STORAGE, resolved)
        {
            return Some(value);
        }

        if resolved == nil_symbol() && is_canonical_id(resolved) {
            return Some(Value::NIL);
        }
        if resolved == t_symbol() && is_canonical_id(resolved) {
            return Some(Value::T);
        }
        if is_keyword_id(resolved) {
            return Some(Value::from_kw_id(resolved));
        }

        None
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn run_unlet_watchers(&mut self, bindings: &[(String, Value, Value)]) -> Result<(), Flow> {
        for (name, _, restored_value) in bindings.iter().rev() {
            self.run_variable_watchers(name, restored_value, &Value::NIL, "unlet")?;
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn run_variable_watchers_by_id(
        &mut self,
        sym_id: SymId,
        new_value: &Value,
        old_value: &Value,
        operation: &str,
    ) -> Result<(), Flow> {
        self.run_variable_watchers_by_id_with_where(
            sym_id,
            new_value,
            old_value,
            operation,
            &Value::NIL,
        )
    }

    #[doc(hidden)]
    pub fn run_variable_watchers_by_id_with_where(
        &mut self,
        sym_id: SymId,
        new_value: &Value,
        old_value: &Value,
        operation: &str,
        where_value: &Value,
    ) -> Result<(), Flow> {
        if !self.watchers.has_watchers(sym_id) {
            return Ok(());
        }
        if self.active_variable_watchers.contains(&sym_id) {
            return Ok(());
        }
        let calls =
            self.watchers
                .notify_watchers(sym_id, new_value, old_value, operation, where_value);
        self.active_variable_watchers.insert(sym_id);
        // The snapshotted (callback, args) pairs live only in this Rust Vec
        // while earlier watchers run; a watcher that remove-variable-watchers
        // a later one unlinks it from the watcher table (its only root) and a
        // GC frees it before its call. Thread every snapshot Value onto one
        // heap list under a single root for the loop's span.
        let mut holder = Value::NIL;
        for (callback, args) in calls.iter().rev() {
            for value in args.iter().rev() {
                holder = Value::cons(*value, holder);
            }
            holder = Value::cons(*callback, holder);
        }
        let root_scope = self.save_specpdl_roots();
        self.push_specpdl_root(holder);
        for (callback, args) in calls {
            if let Err(err) = self.apply(callback, args) {
                self.restore_specpdl_roots(root_scope);
                self.active_variable_watchers.remove(&sym_id);
                return Err(err);
            }
        }
        self.restore_specpdl_roots(root_scope);
        self.active_variable_watchers.remove(&sym_id);
        Ok(())
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn run_variable_watchers(
        &mut self,
        name: &str,
        new_value: &Value,
        old_value: &Value,
        operation: &str,
    ) -> Result<(), Flow> {
        self.run_variable_watchers_by_id(intern(name), new_value, old_value, operation)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn run_variable_watchers_with_where(
        &mut self,
        name: &str,
        new_value: &Value,
        old_value: &Value,
        operation: &str,
        where_value: &Value,
    ) -> Result<(), Flow> {
        self.run_variable_watchers_by_id_with_where(
            intern(name),
            new_value,
            old_value,
            operation,
            where_value,
        )
    }

    #[doc(hidden)]
    pub fn variable_watcher_where_for_set_by_id(&self, sym_id: SymId) -> Value {
        use neovm_value::forward::LispFwdType;
        use neovm_value::symbol::SymbolRedirect;

        let Some(current_id) = self.edit.buffers.current_buffer_id() else {
            return Value::NIL;
        };
        if sym_id == buffer_undo_list_symbol() {
            return Value::make_buffer(current_id);
        }
        let Some(sym) = self.obarray.get_by_id(sym_id) else {
            return Value::NIL;
        };
        match sym.redirect() {
            SymbolRedirect::Localized => {
                if self.obarray.blv(sym_id).is_some_and(|blv| blv.local_if_set)
                    || self
                        .edit
                        .buffers
                        .get(current_id)
                        .is_some_and(|buf| buf.has_buffer_local_by_sym_id(sym_id))
                {
                    Value::make_buffer(current_id)
                } else {
                    Value::NIL
                }
            }
            SymbolRedirect::Forwarded => {
                if let Some(fwd) = sym.forwarded_descriptor()
                    && fwd.ty() == LispFwdType::BufferObj
                {
                    if let Some(projection) = fwd.thread_projection() {
                        return self.projected_watcher_where(sym_id, projection, current_id);
                    }
                    return Value::make_buffer(current_id);
                }
                Value::NIL
            }
            _ => Value::NIL,
        }
    }
    /// Snapshot the active GNU platform scroll-input policy for the viewport.
    ///
    /// Reads only the variables that belong to the evaluator's reference
    /// [`crate::platform_surface::PlatformSurface`] so NS-only variables
    /// (`ns-scroll-event-delta-factor`, `ns-use-mwheel-momentum`) never leak
    /// onto X11/Wayland/Windows and X11's `x-scroll-event-delta-factor` never
    /// leaks onto NS/Windows.
    pub fn scroll_input_policy(&self) -> neomacs_display_protocol::ScrollInputPolicy {
        use crate::platform_surface::{PlatformSurface, platform_surface};
        use neomacs_display_protocol::ScrollInputPolicy;
        use neovm_value::intern::WellKnown;

        match platform_surface() {
            PlatformSurface::X11 => {
                // xterm.c reads Vx_scroll_event_delta_factor from the C global
                // in the event path (xterm.c:22802); a live `let` is visible.
                let factor = self
                    .builtin_var_value(WellKnown::XScrollEventDeltaFactor.id())
                    .and_then(|value| value.as_number_f64())
                    .filter(|factor| factor.is_finite())
                    .unwrap_or(1.0);
                ScrollInputPolicy::x11(factor)
            }
            PlatformSurface::Ns => {
                // nsterm.m reads Vns_scroll_event_delta_factor (nsterm.m:7911-7915)
                // and ns_use_mwheel_momentum (nsterm.m:7803-7821) in the event path.
                let factor = self
                    .builtin_var_value_by_name("ns-scroll-event-delta-factor")
                    .and_then(|value| value.as_number_f64())
                    .filter(|factor| factor.is_finite())
                    .unwrap_or(1.0);
                let use_mwheel_momentum = self
                    .builtin_var_value_by_name("ns-use-mwheel-momentum")
                    .is_none_or(|value| value.is_truthy());
                let use_mwheel_acceleration = self
                    .builtin_var_value_by_name("ns-use-mwheel-acceleration")
                    .is_none_or(|value| value.is_truthy());
                ScrollInputPolicy::ns(factor, use_mwheel_momentum)
                    .with_ns_acceleration(use_mwheel_acceleration)
            }
            PlatformSurface::W32 => ScrollInputPolicy::generic(),
        }
    }

    /// Whether a native web view may ask its page about keys.  GNU's
    /// `keyDown:` reads `isearch-mode` in the current buffer on the thread
    /// that runs Lisp (`src/nsxwidget.m:246-248`); here the AppKit thread
    /// cannot, so the answer is published with each frame.  The buffer read
    /// is the selected window's, which is the current buffer whenever the
    /// command loop is waiting for a key.
    pub fn webview_key_policy(&self) -> neomacs_display_protocol::WebViewKeyPolicy {
        let active = self
            .frames
            .selected_window()
            .and_then(|window| window.buffer_id())
            .and_then(|buffer| {
                // `buffer-local-value` signals for a void variable; GNU's
                // `buffer_local_value` answers `Qunbound`, which is "no".
                buffer_local_value_in(
                    self,
                    Value::symbol("isearch-mode"),
                    Value::make_buffer(buffer),
                )
                .ok()
            })
            .is_some_and(|value| value.is_truthy());
        neomacs_display_protocol::WebViewKeyPolicy::from_isearch_active(active)
    }

    /// Snapshot the NS window variables, `nsterm.m`'s C globals. Off the NS
    /// surface they do not exist, so a shared init file cannot change them.
    pub fn ns_settings(&self) -> neomacs_display_protocol::NsSettings {
        use crate::platform_surface::{PlatformSurface, platform_surface};

        let defaults = neomacs_display_protocol::NsSettings::default();
        if platform_surface() != PlatformSurface::Ns {
            return defaults;
        }
        let truth = |name: &str, default: bool| {
            self.builtin_var_value_by_name(name)
                .map_or(default, |value| value.is_truthy())
        };
        neomacs_display_protocol::NsSettings {
            native_fullscreen: truth("ns-use-native-fullscreen", defaults.native_fullscreen),
            auto_hide_menu_bar: truth("ns-auto-hide-menu-bar", defaults.auto_hide_menu_bar),
            click_through: truth("ns-click-through", defaults.click_through),
            antialias_text: truth("ns-antialias-text", defaults.antialias_text),
            use_thin_smoothing: truth("ns-use-thin-smoothing", defaults.use_thin_smoothing),
        }
    }
}

#[doc(hidden)]
pub fn format_startup_value(value: Option<&Value>) -> String {
    value
        .map(super::print::format_value_for_diagnostic)
        .unwrap_or_else(|| "<unbound>".to_string())
}

/// Convert a Value cons list to the evaluator's inline argument buffer.
fn value_list_to_values(list: &Value) -> LispArgVec {
    let mut result = LispArgVec::new();
    let mut cursor = *list;
    while cursor.is_cons() {
        result.push(cursor.cons_car());
        cursor = cursor.cons_cdr();
    }
    result
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
#[cfg(any(test, feature = "test-support"))]
mod absent_layer;
pub mod bell;
pub(crate) mod boot_vars;
#[cfg(feature = "test-support")]
pub use boot_vars::xdisp::register_bootstrap_vars as register_xdisp_bootstrap_vars_for_test;
pub mod auto_save_hooks;
pub mod buffer_kill;
pub mod case_table_adapter;
pub mod case_tables;
pub(crate) mod display_event_host;
pub mod display_query_hooks;
#[doc(hidden)]
pub mod font_host;
pub mod font_shape;
#[doc(hidden)]
pub mod frame_host;

pub(crate) mod frontend_seams;
#[doc(hidden)]
pub mod image_host;
#[doc(hidden)]
pub mod popup_host;
pub use frontend_seams::{
    RedisplayCallback, RedisplayOutcome, RedisplayPassReentry, redisplay_painting,
};
#[cfg(any(test, feature = "test-support"))]
pub use frontend_seams::{
    redisplay_signature_writes_for_test, reset_redisplay_signature_writes_for_test,
};
mod gc_pacing;
pub use gc_pacing::BufferSelection;
pub use neovm_edit::buffer::BufferRecording;
mod green_select;
pub mod hooks_proof;
pub mod input_hooks;
pub mod interactive_registry;
pub mod kbd;
pub mod keymap_lookup;
pub mod kmacro_hooks;
pub mod lifecycle;
#[doc(hidden)]
pub mod main_job;
pub mod perf;
#[doc(hidden)]
pub mod platform_host;
pub mod process_hooks;
mod thread_local_roots;
#[doc(hidden)]
pub mod xwidget_host;
#[cfg(not(any(test, feature = "test-support")))]
use thread_local_roots::for_each_thread_local_root_source;
#[cfg(any(test, feature = "test-support"))]
pub use thread_local_roots::{collect_thread_local_gc_roots, for_each_thread_local_root_source};
mod hash_test_gc_inhibit;

mod attention;
mod minibuffer_window;
pub(crate) mod profiler;
mod temp_output_buffer;
#[cfg(feature = "test-support")]
pub use attention::AttentionBit;
pub(crate) use attention::AttentionMask;
pub use neovm_value::display_vocab::DisplayTerminalId;
pub use neovm_value::quit::QuitRequest;
#[doc(hidden)]
pub use neovm_value::quit::{ASYNC_ATTENTION, AsyncSource, quit_pending as tls_quit_pending};
pub use neovm_value::quit::{QuitDisposition, QuitInputSource};
#[doc(hidden)]
pub use neovm_value::value::flow_vocab::ResumeTarget;
pub use neovm_value::value::flow_vocab::ShutdownRequest;

pub(crate) mod runtime_projection;

mod pdump_reconstruct;

mod macroexpand;

mod admission;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use admission::AdmissionError;
#[doc(hidden)]
pub mod activation;
mod activation_owner;
mod global_state;
mod load_nesting;
pub(crate) use load_nesting::ConsStack;
mod green;

/// Plain copy of one main-native wait event. The scheduler log stays
/// crate-private. Recorded only under test or test-support.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MainNativeWaitObservation {
    Released,
    PhysicalBlockEntered,
    PhysicalBlockReturned,
    Reacquired,
}

pub(crate) use admission::ThreadingMode;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use green::GreenStartError;
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub use green::HostServiceTurnForTest;
#[doc(hidden)]
pub use green::switch::MainNativeHandoff;
#[doc(hidden)]
pub use green::{
    ClaimOutcome, FdKey, FdOwnerLock, FdWaitBlockGuard, ProcessSelectInterest, SelectTurn,
    WaitFdClaimReleaseGuard, WaitReadingDepthGuard, WaiterInterest, green_make_thread, green_world,
    host_service_turn_active_here,
};
mod keyboard_forwarding;
pub use keyboard_forwarding::{Kboard, SingleKboardScope};
mod owner_bindings;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use owner_bindings::{Channel, UndoTarget};
#[cfg(feature = "contract-fixtures")]
#[doc(hidden)]
pub use owner_bindings::{OwnerSlabHandle, OwnerSlabLease, OwnerSlabLeaseError};
mod owner_mirrors;
pub(crate) use owner_mirrors::ParkedOwner;
mod variable_access;
#[doc(hidden)]
pub use command_error::builtin_command_error_default_function;
pub use neovm_value::symbol::BufferlessAccess;
pub use variable_access::{VariableStore, VariableView};
#[doc(hidden)]
pub use variable_access::{
    buffer_local_value_in, builtin_buffer_local_value, builtin_buffer_local_value_2,
};
mod specpdl;
mod thread_projection;
#[doc(hidden)]
pub use specpdl::{
    CurrentBufferScope, ExcursionScope, RestrictionScope, record_specpdl_guard_drop_leak,
    specpdl_guard_drop_leak_count,
};

mod builtin_vars;
pub(crate) use builtin_vars::builtin_frontend_on;
#[cfg(test)]
pub(crate) use builtin_vars::set_builtin_frontend_for_test;
pub(crate) mod native_stack;
#[cfg(unix)]
pub use native_stack::raise_main_stack_rlimit;

mod var_fast;

mod cconv_memo;

pub use green::carrier_tls::{CarrierTlsReset, register_carrier_tls_reset};
mod cconv_shape;
mod cconv_trust;
pub(crate) use apply::{CallableRoot, RootedCallable};
pub(crate) use cconv_memo::note_function_epoch_move;
mod itu;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use cconv_memo::{CconvMemoEvent, CconvMemoMode, EffectSnapshot, HeadVerdict};
#[cfg(all(test, not(feature = "test-support")))]
pub(crate) use cconv_memo::{
    CconvMemoEvent, CconvMemoMode, parse_cconv_fast_knob, parse_cconv_memo_knob,
};
#[cfg(all(test, feature = "test-support"))]
pub(crate) use cconv_memo::{parse_cconv_fast_knob, parse_cconv_memo_knob};
pub(crate) use itu::frame_map::ItuSourceDepth;
#[cfg(any(test, feature = "test-support"))]
pub use itu::{ItuMode, ItuStats, ItuTrigger, parse_itu_knob, parse_itu_trigger_knob};

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use cconv_shape::{
    ClosureFacts, ClosureShape, EnvSummary, FactsRefusal, SHAPE_NODE_CAP, ShapeRefusal, ShapeTok,
};

#[cfg(all(test, not(feature = "test-support")))]
pub(crate) use cconv_trust::TrustRefusal;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use cconv_trust::{
    EXCLUDED_CALLEES, ExclusionReason, TRUSTED_LISP, TRUSTED_VARIABLES, TrustRefusal,
    TrustedVariableRole,
};
#[cfg(test)]
pub(crate) use var_fast::{
    VarCacheEvent, VarCacheTier, parse_var_cache_knob, reset_var_cache_events,
    set_var_cache_tiers_for_test, var_cache_census_report, var_cache_event_count,
};
#[cfg(all(feature = "vm-profile", not(test)))]
pub(crate) use var_fast::{reset_var_cache_events, var_cache_census_report};

#[cfg(all(feature = "test-support", feature = "vm-profile"))]
pub(crate) use var_fast::var_cache_carrier_reset_probe_for_test;

mod special_forms;

mod apply;
#[cfg(feature = "jit")]
pub(crate) use apply::NmjitOsrMainRun;
pub(crate) mod assoc_predicate;
mod sort_predicate;

#[doc(hidden)]
pub mod command_loop;

#[cfg(test)]
#[path = "tests/absent_fontset_generation_test.rs"]
mod absent_fontset_generation_tests;

#[cfg(test)]
#[path = "tests/derived_counters_test.rs"]
mod derived_counters_tests;

#[cfg(test)]
#[path = "tests/gc_rows_test.rs"]
mod gc_rows_tests;

#[cfg(test)]
#[path = "tests/continuable_quit_test.rs"]
mod continuable_quit_tests;

#[cfg(test)]
#[path = "tests/quit_dispatch_arch_test.rs"]
mod quit_dispatch_arch_tests;

#[doc(hidden)]
pub mod redisplay_hooks;
#[cfg(feature = "test-support")]
pub use redisplay_hooks::RedisplayMiniGeometrySource;
pub use redisplay_hooks::{
    AuxiliaryRedisplayRefusal, DisplayMaintenanceOutcome, DisplayMaintenancePublication,
    GuiBoundaryServiceActivity,
};
pub use redisplay_hooks::{
    ForceStartSavedBufferPoint, RedisplayMiniGeometryRequest, RedisplayMiniPreparationFailure,
};

mod vm_shared;

mod signal_dispatch;
#[doc(hidden)]
pub mod signal_entry;
mod signal_room;

mod allocation_flow;
#[cfg(not(feature = "test-support"))]
pub(crate) use allocation_flow::AllocationFailureContextExt;
#[cfg(feature = "test-support")]
pub use allocation_flow::AllocationFailureContextExt;
mod condition_admission;
mod construct;
mod dispatch_class;
mod form_head_cache;
mod ns_surface;
mod poll_due;
pub(crate) use poll_due::AfterPureLookup;

mod tree_walk;
use dispatch_class::FormHead;
pub(crate) use form_head_cache::FormHeadCache;

#[cfg(test)]
#[path = "tests/carrier_root_policy_test.rs"]
mod carrier_root_policy_tests;
#[cfg(test)]
#[path = "tests/saved_state_scope_test.rs"]
mod saved_state_scope_test;

// Value-4: the B8 bodies stay in neovm-value. Telemetry builds omit
// restricted_lisp, so this #[test] home is omitted with them.
#[cfg(all(test, not(feature = "gc-memory-telemetry")))]
#[path = "tests/weak_table_b8.rs"]
mod weak_table_b8;

/// The stopped major's weak sweep (E3 slice 1) and the serial stop keep the
/// same weak-table entries. Omitted in telemetry builds: `supported` refuses
/// the whole heap there, the refusal 0c0469595d pins.
#[cfg(all(test, not(feature = "gc-memory-telemetry")))]
#[path = "tests/weak_sweep_pin_test.rs"]
mod weak_sweep_pin_tests;

#[cfg(test)]
#[path = "tests/admission_header_test.rs"]
mod admission_header_tests;

#[cfg(test)]
#[path = "tests/gc_context_shutdown.rs"]
mod gc_context_shutdown_tests;

#[cfg(test)]
#[path = "tests/gc_thread_per_heap_test.rs"]
mod gc_thread_per_heap_tests;

// task3-jitcrash-diag: diagnostic repros for the pre-existing JIT
// heap-corruption crash (no fix here).
// JIT call seam slice C1: the interpreter's direct entry into armed leaves.
#[cfg(test)]
#[path = "tests/jit_leaf_slot_test.rs"]
mod jit_leaf_slot_tests;

// Baseline known-fixnum analysis must honour Float feedback (silent-miscompile regression).
#[cfg(test)]
#[path = "tests/jit_known_fixnum_float_test.rs"]
mod jit_known_fixnum_float_tests;
#[cfg(test)]
#[path = "tests/jit_mir_known_fixnum_float_test.rs"]
mod jit_mir_known_fixnum_float_tests;
// Unboxed float slots on GNU's own nbody `elb-applyforces` bytecode.
#[cfg(test)]
#[path = "tests/jit_flonum_nbody_test.rs"]
mod jit_flonum_nbody_tests;
// `setq` of a special variable: the plain-cell fast path and every shape it must refuse.
#[cfg(test)]
#[path = "tests/apply1_bytecode_test.rs"]
mod apply1_bytecode_tests;
#[cfg(test)]
#[path = "tests/apply2_bytecode_test.rs"]
mod apply2_bytecode_tests;
#[cfg(test)]
#[path = "tests/catch_quote_fast_path_test.rs"]
mod catch_quote_fast_path_tests;
#[cfg(test)]
#[path = "tests/funcall_closure_test.rs"]
mod funcall_closure_tests;
#[cfg(test)]
#[path = "tests/progn_atom_test.rs"]
mod progn_atom_tests;
#[cfg(test)]
#[path = "tests/quote_arity_test.rs"]
mod quote_arity_tests;
#[cfg(test)]
#[path = "tests/varset_plain_fast_path_test.rs"]
mod varset_plain_fast_path_tests;
// Every variable shape through bytecode read/setq/let/unbind, both engines.
#[cfg(test)]
#[path = "tests/cconv_memo_test.rs"]
mod cconv_memo_tests;
#[cfg(test)]
#[path = "tests/owner_bindings_test.rs"]
mod owner_bindings_tests;
#[cfg(test)]
#[path = "tests/projected_var_fast_read_test.rs"]
mod projected_var_fast_read_tests;
#[cfg(test)]
#[path = "tests/thread_projection_readers_test.rs"]
mod thread_projection_reader_tests;
#[cfg(test)]
#[path = "tests/thread_projection_transparency_test.rs"]
mod thread_projection_transparency_tests;
#[cfg(test)]
#[path = "tests/var_fast_test.rs"]
mod var_fast_tests;
#[cfg(test)]
#[path = "tests/watcher_redispatch_test.rs"]
mod watcher_redispatch_tests;

#[cfg(test)]
#[path = "tests/ephemeron_unwind_guard_test.rs"]
mod ephemeron_unwind_guard_tests;
#[cfg(test)]
#[path = "tests/gc_elapsed_whole_cycle_test.rs"]
mod gc_elapsed_whole_cycle_tests;
#[cfg(test)]
#[path = "tests/gc_sweep_cap_test.rs"]
mod gc_sweep_cap_tests;

#[cfg(test)]
#[path = "tests/dispatch_subr_rooting_test.rs"]
mod dispatch_subr_rooting_tests;
#[cfg(test)]
#[path = "tests/gc_root_ownership_test.rs"]
mod gc_root_ownership_tests;

#[cfg(test)]
#[path = "tests/gc_atomic_slot_test.rs"]
mod gc_atomic_slot_tests;

#[cfg(test)]
#[path = "tests/gc_tls_ownership_test.rs"]
mod gc_tls_ownership_tests;

#[cfg(test)]
#[path = "tests/green_no_thread_census_tls_test.rs"]
mod green_no_thread_census_tls_tests;

#[cfg(test)]
#[path = "tests/dormant_context_eval_test.rs"]
mod dormant_context_eval_tests;

#[cfg(test)]
#[path = "tests/file_gap_constructor_test.rs"]
mod file_gap_constructor_tests;

pub mod parked_context;
pub use parked_context::{ParkResumeError, ParkedContext};

// The debug leaf guard: GC safe points, Lisp entries and binding pushes
// refuse to run under a leaf builtin, and leaves leave state untouched.
#[cfg(all(test, debug_assertions))]
#[path = "tests/leaf_guard_test.rs"]
mod leaf_guard_tests;

#[cfg(test)]
#[path = "tests/positioned_lexenv_test.rs"]
mod positioned_lexenv_tests;

/// Allocator for [`Context::context_instance_id`].
fn next_context_instance_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// How the command loop's log treats an uncaught command signal; see
/// `Context::command_error_severity'.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum CommandErrorSeverity {
    /// What the user just did: a quit, or a condition GNU's debugger ignores
    /// (`debug-ignored-errors').  Shown in the echo area, logged at debug.
    Routine,
    /// Anything else: shown the same way, logged as an error so a bug
    /// report carries the condition and payload.
    Diagnostic,
}

/// An owned snapshot of one uncaught command signal, captured before Lisp
/// presentation code can alter the state used to classify or render it.
///
/// All text fields are sealed [`crate::emacs_core::print::DiagnosticText`]
/// values so unbounded `print_value` output cannot enter command-loop
/// diagnostics.
#[doc(hidden)]
pub struct CommandLoopDiagnostic {
    severity: CommandErrorSeverity,
    condition: crate::emacs_core::print::DiagnosticText,
    message: crate::emacs_core::print::DiagnosticText,
    signal: crate::emacs_core::print::DiagnosticText,
    backtrace: crate::emacs_core::print::DiagnosticText,
}

impl CommandLoopDiagnostic {
    /// Build one owned diagnostic snapshot at the signal-dispatch boundary.
    #[doc(hidden)]
    pub fn new(
        severity: CommandErrorSeverity,
        condition: crate::emacs_core::print::DiagnosticText,
        message: crate::emacs_core::print::DiagnosticText,
        signal: crate::emacs_core::print::DiagnosticText,
        backtrace: crate::emacs_core::print::DiagnosticText,
    ) -> Self {
        Self {
            severity,
            condition,
            message,
            signal,
            backtrace,
        }
    }

    #[doc(hidden)]
    pub fn emit(self) {
        let Self {
            severity,
            condition,
            message,
            signal,
            backtrace,
        } = self;

        // A tracing callsite's level is static metadata, so selecting a level
        // through a runtime variable would not compile.  Expanding the shared
        // fields with a literal level keeps two compile-time callsites without
        // duplicating the diagnostic schema.
        macro_rules! emit_at {
            ($level:expr) => {
                tracing::event!(
                    target: "neovm_core::emacs_core::keyboard::command_loop",
                    $level,
                    condition = %condition,
                    signal = %signal,
                    backtrace = %backtrace,
                    "Command loop condition: {message}"
                )
            };
        }

        match severity {
            CommandErrorSeverity::Routine => emit_at!(tracing::Level::DEBUG),
            CommandErrorSeverity::Diagnostic => emit_at!(tracing::Level::ERROR),
        }
    }
}

#[cfg(test)]
#[path = "tests/issue554_function_policy.rs"]
mod issue554_function_policy;

mod rows_observation;
pub use rows_observation::{RowsDependencyMetadata, RowsObservationEpoch, RowsObservationRefusal};

/// Carrier park: forget the owner's quit request. The next owner replaces it;
/// leaving it would leak a request raised against the retired owner.
pub(crate) fn park_carrier_tls() {
    neovm_value::quit::clear_quit_requested_tls();
    command_loop::clear_live_quit_poll_view();
}

/// Deferred carrier reset: clear the owner-installed subr tables, scratch GC
/// roots, and profiling counters. Clearing the native containers of `Copy`
/// `Value`s never dereferences a heap object. The next owner's
/// `install_native_tables` repopulates the tables.
pub(in crate::emacs_core::eval) fn reset_carrier_tls() {
    #[cfg(any(test, feature = "vm-profile"))]
    var_fast::reset_carrier_tls();
    cconv_memo::reset_carrier_tls();
    GLOBAL_SUBR_TABLE.with(|table| table.borrow_mut().clear());
    INLINE_SUBR_TABLE.with(|table| table.borrow_mut().clear());
    #[cfg(feature = "jit")]
    let in_native_jit = crate::emacs_core::jit::cache::native_depth() != 0
        || crate::emacs_core::jit::compile::is_inside_native_extent();
    #[cfg(not(feature = "jit"))]
    let in_native_jit = false;
    if in_native_jit {
        tracing::error!(
            "eval::reset_carrier_tls skipped SCRATCH_GC_ROOTS clear while inside a native JIT frame/extent"
        );
    } else {
        SCRATCH_GC_ROOTS.with(|roots| roots.borrow_mut().clear());
    }
}

/// Debug-only carrier TLS fingerprint for this module's classified records.
#[cfg(debug_assertions)]
pub(crate) fn carrier_tls_fingerprint(h: &mut u64) {
    cconv_memo::carrier_tls_fingerprint(h);
    neovm_value::tls_fingerprint::mix(h, GLOBAL_SUBR_TABLE.with(|slot| slot.borrow().len() as u64));
    neovm_value::tls_fingerprint::mix(h, INLINE_SUBR_TABLE.with(|slot| slot.borrow().len() as u64));
    neovm_value::quit::mix_quit_requested_tls_fingerprint(h);
    command_loop::mix_live_quit_poll_view_fingerprint(h);
    neovm_value::tls_fingerprint::mix(h, SCRATCH_GC_ROOTS.with(|slot| slot.borrow().len() as u64));
}

/// A1 test-surface row (post-split option A): the gc_stress test flag was a
/// crate-visible field; moved tests read and set it through these additive
/// accessors. The field itself is private in every arm (peer #982/#1005).
///
/// The observers below follow the same rule for the remaining `Context`
/// fields whose moved tests inspect them: every field is `pub(crate)` in
/// every arm, reads go through a read-only getter (VIS METHOD row), and
/// writes go through an AUTHORITY setter fence.
#[cfg(any(test, feature = "test-support"))]
impl Context {
    #[doc(hidden)]
    pub fn set_gc_stress_for_test(&mut self, enabled: bool) {
        self.gc_stress = enabled;
    }

    #[doc(hidden)]
    pub fn gc_stress_for_test(&self) -> bool {
        self.gc_stress
    }

    /// Copied GC collection counter (peer #1005 field remediation).
    #[doc(hidden)]
    pub fn gc_count_for_test(&self) -> u64 {
        self.gc_count
    }

    /// Copied GC inhibit-depth counter (peer #1005 field remediation).
    #[doc(hidden)]
    pub fn gc_inhibit_depth_for_test(&self) -> usize {
        self.gc_inhibit_depth
    }

    /// Copied pending-GC flag (peer #1005 field remediation).
    #[doc(hidden)]
    pub fn gc_pending_for_test(&self) -> bool {
        self.gc_pending
    }

    /// Borrowed bytecode operand stack (peer #1005 field remediation).
    #[doc(hidden)]
    pub fn bc_buf_for_test(&self) -> &Vec<Value> {
        &self.bc_buf
    }

    /// Borrowed condition stack (peer #1005 field remediation).
    #[doc(hidden)]
    pub fn condition_stack_for_test(&self) -> &Vec<ConditionFrame> {
        &self.condition_stack
    }

    /// Copied lexical environment (peer #1005 field remediation).
    #[doc(hidden)]
    pub fn lexenv_for_test(&self) -> Value {
        self.lexenv
    }

    /// Borrowed pdump-compat abbrev manager (peer #1005 field
    /// remediation).  The getter deliberately returns `&AbbrevManager`, not
    /// `&WorldSlot`: the slot exposes a raw-pointer accessor and a
    /// `DerefMut`, so the narrower type keeps every write route inside the
    /// AUTHORITY fences.
    #[doc(hidden)]
    pub fn abbrevs_for_test(&self) -> &AbbrevManager {
        &self.abbrevs
    }

    /// AUTHORITY setter fence for `Context::gc_count`.
    #[doc(hidden)]
    pub fn set_gc_count_for_test(&mut self, count: u64) {
        self.gc_count = count;
    }

    /// AUTHORITY setter fence for `Context::gc_inhibit_depth`.
    #[doc(hidden)]
    pub fn set_gc_inhibit_depth_for_test(&mut self, depth: usize) {
        self.gc_inhibit_depth = depth;
    }

    /// AUTHORITY setter fence for `Context::gc_pending`.
    #[doc(hidden)]
    pub fn set_gc_pending_for_test(&mut self, pending: bool) {
        self.gc_pending = pending;
    }
}

impl Context {
    /// R-b: attach the receiver paired with this Context's process wait
    /// backend. The publisher service is the only installer; a receiver from
    /// another context would break the pairing.
    #[doc(hidden)]
    #[inline(always)]
    pub fn attach_input_receiver(
        &mut self,
        receiver: crate::emacs_core::eval::host_input::HostInputReceiver,
    ) {
        self.publish_host_input(receiver);
    }
}

#[cfg(feature = "test-support")]
pub(crate) use green::run_a_sim_worlds_waits_never_slice_fixture;
#[cfg(feature = "test-support")]
pub(crate) use green::run_fd_readiness_wakes_a_green_select_while_a_peer_yields_fixture;

#[cfg(all(feature = "test-support", feature = "vm-profile", not(test)))]
pub(crate) use var_fast::{VarCacheEvent, var_cache_event_count};
