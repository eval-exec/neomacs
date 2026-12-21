//! Layout-input freshness records owned by the evaluator (stage-4 W2/E5).

pub mod display_table_input;
pub mod display_var_fingerprint;
pub mod face_input;
pub mod invisibility_input;
pub mod pixel_input;
pub mod string_property_input;

use neovm_edit::buffer::{BufferId, CharLen, CharRange, EmacsByteLen, EmacsByteRange};
use neovm_edit::emacs_core::word_wrap::WordWrapPolicy;
use neovm_value::symbol::SymbolPropertyRevision;

use self::display_table_input::LayoutDisplayTableInput;
pub use self::display_var_fingerprint::{
    DISPLAY_VAR_FINGERPRINT_MAX_DEPTH, DISPLAY_VAR_FINGERPRINT_MAX_NODES,
    DISPLAY_VAR_FINGERPRINT_MAX_STRING_BYTES, DisplayVarFingerprint, DisplayVarFingerprintMemo,
    DisplayVarFingerprintMemoGuard, SkipDisplayVarFingerprint, fingerprint_display_var_value,
};
#[doc(hidden)]
pub use self::invisibility_input::LayoutInvisibilityInput;
use super::window_state::{
    BodyRedisplayRevision, FrameLayoutInputState, WindowLayoutInputState, WindowLayoutValueIdentity,
};

/// Owned prefix inputs shared by redisplay skipping, geometry freshness and
/// row reuse. String contents can change without a buffer modification tick.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LayoutPrefixInputs {
    pub line: LayoutPrefixInput,
    pub wrap: LayoutPrefixInput,
}

impl LayoutPrefixInputs {
    /// Whether either `line-prefix` or `wrap-prefix` holds a non-nil value.
    pub fn is_any_active(&self) -> bool {
        self.line.is_active() || self.wrap.is_active()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub enum LayoutPrefixInput {
    #[default]
    Missing,
    String {
        content: string_property_input::StringContentInput,
        display_properties: string_property_input::StringDisplayInputs,
    },
    Space(pixel_input::SpaceInput),
    // Unsupported display specs retain the existing identity contract. This
    // snapshot does not claim to detect mutations inside arbitrary Lisp graphs.
    Other(usize),
}

impl LayoutPrefixInput {
    pub fn is_active(&self) -> bool {
        match self {
            Self::Missing => false,
            Self::Other(bits) => *bits != neovm_value::tagged::value::TaggedValue::NIL.bits(),
            Self::String { .. } | Self::Space(_) => true,
        }
    }
}

/// Buffer inputs that can change display-row positions or geometry.
///
/// The shared projection is used by redisplay skipping. Retained rows and
/// speculative attempts require the additional typed fontification identity.
/// All other fields are captured by one monomorphized collector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BufferLayoutInputState<Fontification = ()> {
    pub id: BufferId,
    pub modified_tick: i64,
    pub chars_modified_tick: i64,
    pub props_modified_tick: i64,
    pub overlay_modified_tick: i64,
    pub accessible_chars: CharRange,
    pub accessible_bytes: EmacsByteRange,
    pub total_chars: CharLen,
    pub total_emacs_bytes: EmacsByteLen,
    pub fontification_functions: Fontification,
    pub prefixes: LayoutPrefixInputs,
    pub invisibility: LayoutInvisibilityInput,
    pub display_table: LayoutDisplayTableInput,
    pub word_wrap_policy: WordWrapPolicy,
}

/// Effective callback identity, captured on this Context's mutator. The
/// numeric word owns no Lisp object and is never dereferenced from here.
/// Hook replacement must invalidate retained rows and speculative attempts;
/// mutable contents and callback visitation retain their existing conservative
/// redisplay-generation boundary. A unit-valued redisplay projection cannot be
/// substituted for this typed identity at either freshness boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct FontificationHookIdentity(pub Option<WindowLayoutValueIdentity>);

#[doc(hidden)]
pub type WindowBufferLayoutInputState = BufferLayoutInputState<FontificationHookIdentity>;

/// Opaque identity of every mutable input used to lay out one live window.
///
/// Construction and comparison live on `Context`; keeping these fields opaque
/// prevents individual snapshot consumers from inventing partial freshness
/// checks that drift apart.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowDisplaySnapshotFreshness {
    pub fontset_generation: u64,
    pub context_instance_id: u64,
    pub window_topology_generation: u64,
    pub frame: FrameLayoutInputState,
    pub window: WindowLayoutInputState,
    pub buffer: WindowBufferLayoutInputState,
    pub face_change_count: u64,
    pub display_vars: DisplayVarFingerprint,
    pub window_display_table: DisplayVarFingerprint,
    pub redisplay_generation: u64,
    /// Body-only invalidation; see [`BodyRedisplayRevision`]. Unlike
    /// `redisplay_generation` this is NOT aligned away by scroll-surface
    /// compatibility, so a forced body redisplay also refuses scroll reuse.
    pub body_redisplay: BodyRedisplayRevision,
    pub media_generation: u64,
    pub function_epoch: u64,
    pub symbol_property_revision: SymbolPropertyRevision,
    /// Every overlay in the buffer could only change faces when this token was
    /// captured. This excludes structural overlays from point-only query reuse;
    /// it does not prove that overlay modifications preserve row geometry.
    pub overlays_face_only: bool,
}

/// Compile-time proof that a `WindowDisplaySnapshot`'s recorded
/// `WindowDisplaySnapshotFreshness` pins the live buffer's identity,
/// character/property ticks, and accessible/total char bounds.
///
/// Only constructible via [`WindowDisplaySnapshotFreshness::pin_buffer_span`]
/// or [`WindowDisplaySnapshotFreshness::match_for_reuse`], borrowing the
/// recorded freshness for `'snap` so consulting
/// `WindowDisplaySnapshot::fontified_span_memo` cannot observe stale
/// `fontified` text-property state or mix proofs across snapshots.
#[derive(Clone, Copy, Debug)]
#[must_use = "proof certifies buffer-span pinning for pending-fontification checks"]
pub struct PinnedBufferSpanProof<'snap> {
    recorded: &'snap WindowDisplaySnapshotFreshness,
}

impl<'snap> PinnedBufferSpanProof<'snap> {
    #[inline]
    pub(super) const fn new(recorded: &'snap WindowDisplaySnapshotFreshness) -> Self {
        Self { recorded }
    }

    #[inline]
    pub const fn buffer_id(self) -> BufferId {
        self.recorded.buffer.id
    }

    #[inline]
    pub fn matches_freshness(self, other: &WindowDisplaySnapshotFreshness) -> bool {
        std::ptr::eq(self.recorded, other)
    }
}

/// Scope of row-geometry inputs compared when checking whether a retained or
/// cached `WindowDisplaySnapshot` matches the live window state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotReuseScope {
    /// Every field matches (including `redisplay_generation` and `window.point`).
    Exact,
    /// Every field matches except `window.point` (caller separately certifies
    /// point-independent row geometry and `overlays_face_only`).
    ExactIgnoringPoint,
    /// Viewport body rows match, ignoring only generic repaint requests
    /// (`redisplay_generation`).
    ViewportRows,
    /// Viewport body rows match while ignoring `redisplay_generation` and
    /// `window.point` (requires the caller to certify point-independent geometry).
    ViewportRowsIgnoringPoint,
    /// Position rows match while ignoring `redisplay_generation` and
    /// `window.point`, additionally requiring `overlays_face_only` on both tokens
    /// (requires the caller to certify point-independent chrome/line numbers).
    PositionRowsIgnoringPoint,
    /// Explicit row/pixel query content matches: preserves `window.point`,
    /// ignoring `window_start`, `vscroll`, `preserve_vscroll_p`, and
    /// `redisplay_generation`.
    QueryRowContent,
}

/// How `buffer.fontification_functions` participates in a snapshot freshness check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontificationHookMatch {
    /// Require identical `buffer.fontification_functions` Lisp value identity.
    RequireSameIdentity,
    /// Defer `buffer.fontification_functions` to a paired pending-fontification
    /// proof over the snapshot's covered buffer span (`src/xdisp.c:4679-4689`).
    /// Sound ONLY when paired with a verified `SnapshotFontificationStatus::Satisfied`
    /// check over the same snapshot and buffer.
    DeferredToPendingFontificationCheck,
}
