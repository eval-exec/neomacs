//! Window state records owned by the evaluator layer (stage-4 W1 E2).

use super::frame_alpha;
use super::frame_backdrop_blur;
use super::layout_input::WindowDisplaySnapshotFreshness;
use super::shown_rows::ShownRows;
use neomacs_display_protocol::PresentedWindowChromeArea;
use neomacs_display_protocol::TransitionDirection;
use neomacs_display_protocol::frame_glyphs::PresentedWindowRegions;
use neomacs_display_protocol::posn_frame_pool::PosnFramePool;
use neomacs_display_protocol::posn_object_extent::PosnPointRole as DisplayPointRole;
use neomacs_display_protocol::types::Rect as TransportRect;
use neomacs_display_protocol::{BackdropBlurParamValue, BlurRadius, FrameBackdropBlurOverride};
use neovm_edit::buffer::{
    BufferId, BufferManager, CharLen, CharPos0, EmacsByteLen, EmacsBytePos, LispCharPos1,
    MarkerRef, TextPositionAnchor,
};
use neovm_edit::emacs_core::display_metrics::GuiFrameGeometryHints;
use neovm_edit::emacs_core::display_metrics::{
    FrameColumnWidth, FrameLineHeight, TextColumns, TextLines, WindowBodyCellSize,
};
use neovm_edit::emacs_core::display_metrics::{Rect, WindowId, WindowMargins};
use neovm_edit::emacs_core::textprop::WindowBufferLookup;
use neovm_value::display_vocab::{
    ChangeStamp, DisplayTerminalId, FRAME_ID_BASE, FrameId, FrameParam, FrameQueryParam,
    FrameVisibility, GuiResizeRequestId, NeomacsFrameParam, RenderFrameVisibility,
    SourcePreloadWindowRetirementRefusal, SplitDirection, WindowHistoryState, WindowLayoutVariable,
    WindowSystemKind,
};
use neovm_value::gc_trace::GcTrace;
use neovm_value::intern::SymId;
use neovm_value::intern::resolve_sym;
use neovm_value::quit::FrameTerminals;
use neovm_value::value::HashTableTest;
use neovm_value::value::Value;
use num_enum::{IntoPrimitive, TryFromPrimitive};
use rustc_hash::FxHashMap as HashMap;
use rustc_hash::FxHashSet as HashSet;
use std::cell::Cell;
use std::hash::Hash;
use std::marker::PhantomData;
use std::num::NonZeroU64;
use std::sync::{Arc, OnceLock};
use strum::{EnumString, IntoStaticStr};

/// Redisplay-owned runtime state used to decide which GNU window hooks fire.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowHookSnapshot {
    /// Buffer currently shown in the window.
    pub buffer_id: BufferId,
    /// Last known live bounds of the window.
    pub bounds: Rect,
}

/// Per-frame redisplay record for GNU window change hook ownership.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrameWindowHookRecord {
    /// Last known live windows on the frame.
    pub windows: HashMap<WindowId, WindowHookSnapshot>,
    /// Selected window the last time window change hooks were recorded.
    pub selected_window: Option<WindowId>,
    /// Whether this frame was the selected frame at last record time.
    pub was_selected_frame: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowBufferHistoryChange {
    pub outgoing_buffer_id: BufferId,
    pub incoming_buffer_id: BufferId,
    pub outgoing_window_start: LispCharPos1,
    pub outgoing_window_point: LispCharPos1,
}

/// Transient VM-owned goal, retained across consecutive scroll commands.
/// Not a Lisp object or persisted window configuration.
#[derive(Clone, Copy, Debug)]
pub struct ScrollGoal {
    pub frame: FrameId,
    pub window: WindowId,
    pub buffer: BufferId,
    pub x: i64,
    pub y: i64,
}

/// The set of windows whose chrome must be re-generated.
#[derive(Debug, Default, Clone)]
pub struct ChromeDirty {
    /// GNU `update_mode_lines`, as a generation: every window is dirty until
    /// it acknowledges this value. Bumping it is the "all windows" mark.
    all_generation: u64,
    /// GNU `w->update_mode_line`: these windows specifically.
    windows: std::collections::HashSet<WindowId>,
    /// The `all_generation` each window last generated chrome at. A window
    /// with no entry has never generated chrome and is therefore dirty.
    acknowledged: std::collections::HashMap<WindowId, u64>,
}

impl ChromeDirty {
    /// GNU `bset_update_mode_line` (`xdisp.c:901-907`): a buffer-scoped event
    /// raises the global flag, because the buffer may be shown in windows
    /// this call cannot enumerate.
    pub fn mark_all(&mut self) {
        self.all_generation = self.all_generation.wrapping_add(1);
    }

    /// Whether an all-windows `update_mode_lines` generation is still
    /// unacknowledged for `window`.
    pub fn is_all_dirty_for(&self, window: WindowId) -> bool {
        self.acknowledged.get(&window).copied() != Some(self.all_generation)
    }

    /// GNU `wset_update_mode_line` (`xdisp.c:909-920`): a window-scoped event.
    pub fn mark_window(&mut self, window: WindowId) {
        self.windows.insert(window);
    }

    /// The current `update_mode_lines` generation.  A consumer that recorded
    /// it when it produced something can tell whether GNU's global flag was
    /// raised since (`try_cursor_movement` refuses while it is set).
    pub fn all_generation(&self) -> u64 {
        self.all_generation
    }

    /// Whether WINDOW must re-generate its chrome this redisplay.
    pub fn is_dirty(&self, window: WindowId) -> bool {
        self.windows.contains(&window)
            || self.acknowledged.get(&window) != Some(&self.all_generation)
    }

    /// Whether any window known to this set is still outstanding.
    ///
    /// "Known" is the honest qualifier: a window that has never generated
    /// chrome has no acknowledgement entry and cannot be enumerated here, so
    /// this answers the question for windows redisplay has already visited.
    /// [`Self::is_dirty`] is the per-window authority and does treat an
    /// unknown window as dirty.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn is_any_dirty(&self) -> bool {
        !self.windows.is_empty()
            || self
                .acknowledged
                .values()
                .any(|generation| *generation != self.all_generation)
    }

    /// Called by redisplay for each window whose chrome it actually
    /// generated. GNU's analogue is `mark_window_display_accurate_1` clearing
    /// `w->update_mode_line`, plus `update_mode_lines` being reset once
    /// `redisplay_internal` has made a pass.
    ///
    /// A window that SKIPPED its chrome must not be passed here — its flag has
    /// not been honored and has to survive into the next redisplay.
    pub fn note_chrome_generated(&mut self, window: WindowId) {
        self.windows.remove(&window);
        self.acknowledged.insert(window, self.all_generation);
    }
}

/// GNU's three window-argument domains, as a closed set.
///
/// Every subr that takes a WINDOW names one of GNU's decoders, and the decoder
/// fixes BOTH which windows are admitted and which predicate a rejection
/// reports.  Keeping them together is the point: the predicate used to be a
/// `&str` passed alongside a hard-coded lookup, so
/// `validate_optional_window_designator_in_state(.., WindowDomain::Live)` reported
/// `window-live-p` while still admitting internal windows -- a decoder that
/// lied about its own contract.  Here the predicate is derived from the variant
/// and the lookup is a method on it, so the two cannot drift, and adding a
/// domain is a compile error at every site rather than a silent default.
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::IntoStaticStr)]
pub enum WindowDomain {
    /// `decode_live_window` / `CHECK_LIVE_WINDOW`: a live leaf window only.
    #[strum(serialize = "window-live-p")]
    Live,
    /// `decode_valid_window` / `CHECK_VALID_WINDOW`: live OR internal.
    #[strum(serialize = "window-valid-p")]
    Valid,
    /// `decode_any_window` / `CHECK_WINDOW`: any window object, deleted included.
    #[strum(serialize = "windowp")]
    Any,
}

impl WindowDomain {
    /// The symbol a rejection reports, derived from the variant rather than
    /// carried beside it.
    pub fn predicate(self) -> &'static str {
        self.into()
    }
}

/// Marker handles have distinct roles in GNU's live-window invariant. Keeping
/// those roles as separate types prevents accidentally moving (for example)
/// `w->start` when a caller intended to move `w->pointm`.
///
/// Each handle owns both the internal chain ID and the Lisp marker value that
/// roots its `MarkerObj` for precise GC. A numeric ID alone is not ownership:
/// the buffer's intrusive marker chain is deliberately weak and GC unlinks
/// unmarked entries before sweeping them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowStartMarker {
    marker: MarkerRef,
    gc_root: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowPointMarker {
    marker: MarkerRef,
    gc_root: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowOldPointMarker {
    marker: MarkerRef,
    gc_root: Value,
}

/// The complete marker set owned by one live leaf window.
///
/// The fields are intentionally private: construction is atomic through the
/// window-marker lifecycle module, so a window cannot represent a partially
/// attached `(start, point, old-point)` marker set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttachedWindowPositionMarkers {
    start: WindowStartMarker,
    point: WindowPointMarker,
    old_point: WindowOldPointMarker,
}

/// Marker lifecycle for a leaf window.
///
/// Fresh structural nodes may be detached while their buffer is being chosen;
/// every live frame/window factory must transition them to `Attached` before
/// publishing the window.  One enum replaces three independent `Option`s and
/// makes all partial attachment states unrepresentable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowPositionMarkerState {
    #[default]
    Detached,
    Attached(AttachedWindowPositionMarkers),
}

impl WindowPositionMarkerState {
    pub const fn is_attached(self) -> bool {
        matches!(self, Self::Attached(_))
    }

    pub fn attached(self) -> Option<AttachedWindowPositionMarkers> {
        match self {
            Self::Detached => None,
            Self::Attached(markers) => Some(markers),
        }
    }

    pub fn detach(&mut self) -> Option<AttachedWindowPositionMarkers> {
        std::mem::take(self).attached()
    }

    pub fn trace_roots(self, roots: &mut Vec<Value>) {
        if let Self::Attached(markers) = self {
            markers.trace_roots(roots);
        }
    }
}

impl AttachedWindowPositionMarkers {
    pub fn new(
        start: (MarkerRef, Value),
        point: (MarkerRef, Value),
        old_point: (MarkerRef, Value),
    ) -> Self {
        Self {
            start: WindowStartMarker {
                marker: start.0,
                gc_root: start.1,
            },
            point: WindowPointMarker {
                marker: point.0,
                gc_root: point.1,
            },
            old_point: WindowOldPointMarker {
                marker: old_point.0,
                gc_root: old_point.1,
            },
        }
    }

    pub fn trace_roots(self, roots: &mut Vec<Value>) {
        roots.push(self.start.gc_root);
        roots.push(self.point.gc_root);
        roots.push(self.old_point.gc_root);
    }
}

impl WindowStartMarker {
    pub const fn raw(self) -> MarkerRef {
        self.marker
    }

    /// The rooted Lisp marker, whose `MarkerObj` carries the position.
    pub const fn root(self) -> Value {
        self.gc_root
    }
}

impl WindowPointMarker {
    pub const fn raw(self) -> MarkerRef {
        self.marker
    }

    pub const fn root(self) -> Value {
        self.gc_root
    }
}

impl WindowOldPointMarker {
    pub const fn raw(self) -> MarkerRef {
        self.marker
    }

    pub const fn root(self) -> Value {
        self.gc_root
    }
}

impl AttachedWindowPositionMarkers {
    pub const fn start(self) -> WindowStartMarker {
        self.start
    }

    pub const fn point(self) -> WindowPointMarker {
        self.point
    }

    pub const fn old_point(self) -> WindowOldPointMarker {
        self.old_point
    }
}

/// Explicit TTY device dimensions (`FrameCols`/`FrameRows` in GNU
/// `src/frame.c:1053,1088`), decoupled from the kernel PTY size whenever Lisp
/// calls `set-frame-size` / `set-frame-width` / `set-frame-height` without
/// `pretend`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TtyDeviceSize {
    pub cols: u32,
    pub rows: u32,
}

/// Text size in pixels, minibuffer included and top margin excluded, that Lisp
/// gave a frame no terminal shows (GNU `FRAME_TEXT_WIDTH`/`FRAME_TEXT_HEIGHT`
/// after `adjust_frame_size`, `src/frame.c:1094-1101`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UndisplayedTextSize {
    pub width: u32,
    pub height: u32,
}

/// Frame inputs that can change display-row geometry.
///
/// Redisplay skipping and retained-row freshness both consume this projection,
/// so a new frame layout input cannot be added to one cache policy while being
/// forgotten by the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameLayoutInputState {
    pub id: FrameId,
    pub geometry: (u32, u32, u32, u32, u32, u32),
    pub device_scale_bits: u64,
    pub visible: bool,
    pub displays_chrome: bool,
    pub has_window_system: bool,
    pub window_system_symbol: Option<SymId>,
    /// Current numeric minimum of fonts opened on this frame's graphical
    /// connection. `None` means the frame has no graphical connection, so
    /// GNU `required_matrix_height` takes its `WINDOW_TOTAL_LINES` branch
    /// instead of dividing pixels by a font height.
    pub smallest_opened_font_height: Option<u32>,
}

/// Existing evaluator-thread revision for direct character-table writes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CharTableLayoutRevision(u64);

impl CharTableLayoutRevision {
    /// Wrap one evaluator-thread char-table mutation counter value.
    pub(crate) const fn from_counter(counter: u64) -> Self {
        Self(counter)
    }

    /// Underlying monotonic counter value.
    pub(crate) const fn raw(self) -> u64 {
        self.0
    }
}

/// Window inputs that can change display-row geometry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowLayoutInputState {
    pub id: WindowId,
    pub buffer_id: BufferId,
    pub bounds: (u32, u32, u32, u32),
    pub window_start: LispCharPos1,
    pub point: LispCharPos1,
    pub hscroll: usize,
    pub vscroll: i32,
    pub preserve_vscroll_p: bool,
    pub glyph_matrix_row_scale: neomacs_display_protocol::glyph_matrix_capacity::GlyphMatrixInput,
    pub margins: WindowMargins,
    pub(crate) display_table_identity: usize,
    pub char_table_mutation_epoch: CharTableLayoutRevision,
    pub window_parameters_generation: u64,
    pub left_fringe_width: i32,
    pub right_fringe_width: i32,
    pub fringes_outside_margins: bool,
    pub(crate) left_scroll_bar_width: i64,
    pub(crate) right_scroll_bar_width: i64,
    pub(crate) horizontal_scroll_bar_height: i64,
}

/// Zero-based glyph-matrix row coordinate.
///
/// This deliberately does not accept or expose buffer positions, display
/// columns, or pixel coordinates. Those domains have separate types.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct MatrixRow0(usize);

impl MatrixRow0 {
    pub const ZERO: Self = Self(0);

    pub const fn new(row: usize) -> Self {
        Self(row)
    }

    pub const fn get(self) -> usize {
        self.0
    }
}

/// One atomically published GNU-compatible window-end record.
///
/// GNU stores both distances from buffer Z plus the matrix row that produced
/// them. Keeping the tuple together prevents partial char/byte/row updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowEndRecord {
    char_offset_from_z: CharLen,
    byte_offset_from_z: EmacsByteLen,
    matrix_row: MatrixRow0,
}

impl WindowEndRecord {
    pub fn from_anchors(
        buffer_z: TextPositionAnchor,
        end: TextPositionAnchor,
        matrix_row: MatrixRow0,
    ) -> Self {
        Self {
            char_offset_from_z: buffer_z
                .char_pos()
                .saturating_offset_from(end.char_pos().min(buffer_z.char_pos())),
            byte_offset_from_z: buffer_z
                .emacs_byte_pos()
                .saturating_offset_from(end.emacs_byte_pos().min(buffer_z.emacs_byte_pos())),
            matrix_row,
        }
    }

    pub fn from_positions(
        buffer_z_char: LispCharPos1,
        buffer_z_byte: EmacsBytePos,
        end_charpos: LispCharPos1,
        end_bytepos: EmacsBytePos,
        matrix_row: MatrixRow0,
    ) -> Self {
        Self::from_anchors(
            TextPositionAnchor::new(CharPos0::from_lisp(buffer_z_char), buffer_z_byte),
            TextPositionAnchor::new(CharPos0::from_lisp(end_charpos), end_bytepos),
            matrix_row,
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) const fn char_offset_from_z(self) -> CharLen {
        self.char_offset_from_z
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) const fn byte_offset_from_z(self) -> EmacsByteLen {
        self.byte_offset_from_z
    }

    pub const fn matrix_row(self) -> MatrixRow0 {
        self.matrix_row
    }

    /// Reindex a complete measured suffix while preserving its exact source end.
    /// This creates query geometry; it does not publish a retained window end.
    pub const fn with_matrix_row(self, matrix_row: MatrixRow0) -> Self {
        Self { matrix_row, ..self }
    }

    /// Recover GNU's Lisp-visible end position from the current buffer Z.
    pub fn charpos_from_z(self, buffer_z: LispCharPos1) -> LispCharPos1 {
        let buffer_z = buffer_z.to_one_based_usize();
        LispCharPos1::from_one_based_usize(
            buffer_z
                .saturating_sub(self.char_offset_from_z.get())
                .max(1),
        )
    }

    /// Recover the byte companion of [`Self::charpos_from_z`].
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) const fn bytepos_from_z(self, buffer_z_byte: EmacsBytePos) -> EmacsBytePos {
        buffer_z_byte.saturating_sub_len(self.byte_offset_from_z)
    }
}

/// Presentation lifecycle of a leaf window's last complete end record.
///
/// `Stale` retains GNU's `UPDATE=nil` behavior while making it impossible to
/// mark a partially populated record current.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WindowEndState {
    #[default]
    Unrecorded,
    Stale(WindowEndRecord),
    Current(WindowEndRecord),
}

impl WindowEndState {
    pub const fn record(self) -> Option<WindowEndRecord> {
        match self {
            Self::Unrecorded => None,
            Self::Stale(record) | Self::Current(record) => Some(record),
        }
    }

    pub const fn is_current(self) -> bool {
        matches!(self, Self::Current(_))
    }

    /// Recover the last recorded end, treating an unrecorded offset as GNU's
    /// zero-initialized distance from Z.
    pub fn charpos_from_z(self, buffer_z: LispCharPos1) -> LispCharPos1 {
        self.record()
            .map_or(buffer_z, |record| record.charpos_from_z(buffer_z))
    }

    /// Recover the byte companion of [`Self::charpos_from_z`].
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn bytepos_from_z(self, buffer_z_byte: EmacsBytePos) -> EmacsBytePos {
        self.record()
            .map_or(buffer_z_byte, |record| record.bytepos_from_z(buffer_z_byte))
    }

    pub fn invalidate(&mut self) {
        if let Self::Current(record) = *self {
            *self = Self::Stale(record);
        }
    }
}

// --- E5-FM data records (stage-4 W2/E5) ---

/// Stable route to one leaf within a particular window-tree generation.
///
/// Redisplay builds these routes once per frame attempt and then resolves each
/// leaf in O(tree depth). The target ID is checked at lookup, so a stale route
/// cannot alias a different window after a structural edit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowTreePath {
    pub generation: u64,
    pub target: WindowId,
    pub route: WindowTreeRoute,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum WindowTreeRoute {
    Root(Vec<usize>),
    Minibuffer,
}

#[doc(hidden)]
pub type WindowParameters = Vec<(Value, Value)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowRedisplayState {
    pub id: WindowId,
    pub buffer_id: BufferId,
    pub bounds: (u32, u32, u32, u32),
    pub window_start: LispCharPos1,
    pub window_end: WindowEndState,
    pub point: LispCharPos1,
    pub old_point: LispCharPos1,
    pub hscroll: usize,
    pub vscroll: i32,
    pub preserve_vscroll_p: bool,
}

/// Canonical effective values of the closed window-layout variable set.
///
/// Unlike redisplay mutation counters, this projection is unchanged when Lisp
/// temporarily binds a display variable and restores it before returning.
/// Persistent changes remain visible as exact tagged-value identities.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
#[doc(hidden)]
pub struct WindowLayoutValueIdentity(usize);

impl WindowLayoutValueIdentity {
    #[doc(hidden)]
    pub fn of(value: Value) -> Self {
        Self(value.bits())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct WindowLayoutVariableState {
    pub values:
        [Option<WindowLayoutValueIdentity>; <WindowLayoutVariable as strum::EnumCount>::COUNT],
}

/// Selection inputs that affect active/inactive chrome and cursor layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct WindowLayoutSelectionState {
    pub selected_frame: Option<FrameId>,
    pub frame_selected_window: WindowId,
    pub minibuffer_selected_window: Option<WindowId>,
    pub active_minibuffer_window: Option<WindowId>,
}

/// How a redisplay pass arrived at the window start it published.
///
/// GNU `redisplay_window` calls `run_window_scroll_functions`
/// (src/xdisp.c:19222) exactly at the sites where it commits a start rather
/// than reusing the one it was handed: the `w->force_start` branch
/// (src/xdisp.c:20728), the `try_scrolling` result (src/xdisp.c:19645), and
/// the recenter fallback (src/xdisp.c:21227). Everything else — the
/// optimizations and a `try_window` that simply worked from the existing start
/// — reaches none of them. Making that an enum keeps the hook from becoming an
/// opt-in each publication site has to remember.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum WindowStartCommit {
    /// Redisplay reused the start it was handed; GNU runs no scroll hook.
    Inherited,
    /// Redisplay committed a start (forced, scrolled, or recentered);
    /// GNU runs `window-scroll-functions` for it.
    Committed,
}

impl WindowStartCommit {
    /// `forced` is GNU `w->force_start` — its branch runs the hook even when
    /// the forced start equals the previous one. `moved` covers the
    /// `try_scrolling` and recenter sites, which are only reached because the
    /// start changed.
    pub const fn of(forced: bool, moved: bool) -> Self {
        if forced || moved {
            Self::Committed
        } else {
            Self::Inherited
        }
    }

    pub const fn runs_window_scroll_functions(self) -> bool {
        matches!(self, Self::Committed)
    }
}

/// Character-grid dimensions assigned by GNU's pixel-to-total pass.
/// Pixel mutations invalidate only the affected axis; until the next grid
/// assignment, callers derive its initial extent from the frame's metrics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowCellDimensions {
    pub(crate) columns: Option<i64>,
    pub(crate) lines: Option<i64>,
}

/// GNU's positive numeric line base. This is live semantic window state:
/// nested format-mode-line calls update the same value. No Lisp roots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ModeLineBase {
    position: CharPos0,
    line: std::num::NonZeroUsize,
}

static_assertions::assert_impl_all!(ModeLineBase: Send, Sync, Copy, std::fmt::Debug);
static_assertions::assert_eq_size!(ModeLineBase, Option<ModeLineBase>);

impl ModeLineBase {
    #[doc(hidden)]
    pub const fn first(position: CharPos0) -> Self {
        Self {
            position,
            line: std::num::NonZeroUsize::MIN,
        }
    }

    /// A nonpositive GNU numeric base is unusable on the next decode.
    #[doc(hidden)]
    pub fn new(position: CharPos0, line: usize) -> Option<Self> {
        std::num::NonZeroUsize::new(line).map(|line| Self { position, line })
    }

    #[doc(hidden)]
    pub const fn position(self) -> CharPos0 {
        self.position
    }

    #[doc(hidden)]
    pub const fn line_number(self) -> usize {
        self.line.get()
    }
}

// --- E5-FM data records, part b (stage-4 W2/E5) ---

/// Evaluator-owned identity of one immutable displayed geometry publication.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PresentationId(NonZeroU64);

impl PresentationId {
    pub const fn new(value: u64) -> Self {
        match Self::try_new(value) {
            Some(id) => id,
            None => panic!("presentation identity must be nonzero"),
        }
    }

    pub const fn try_new(value: u64) -> Option<Self> {
        match NonZeroU64::new(value) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// Last authoritative physical cursor kind for a window.
///
/// Mirrors GNU `enum text_cursor_kinds` for resolved physical cursor states.
/// GNU's `DEFAULT_CURSOR = -2` is intentionally absent here because
/// `phys_cursor_type` stores the cursor kind after redisplay resolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, IntoPrimitive, TryFromPrimitive)]
#[repr(i8)]
pub enum WindowCursorKind {
    NoCursor = -1,
    FilledBox = 0,
    HollowBox = 1,
    Bar = 2,
    Hbar = 3,
}

impl WindowCursorKind {
    pub fn from_gnu_code(code: i8) -> Option<Self> {
        Self::try_from(code).ok()
    }

    pub fn gnu_code(self) -> i8 {
        self.into()
    }
}

/// Cursor position within a window's text area.
///
/// Mirrors GNU's lightweight `struct cursor_pos`; physical cursor size and
/// style live separately on `WindowCursorSnapshot`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowCursorPos {
    /// X relative to the text area's left edge, in pixels.
    pub x: i64,
    /// Y relative to the text area's top edge, in pixels.
    pub y: i64,
    /// Visual row within the window's text area.
    pub row: i64,
    /// Visual column within that row.
    pub col: i64,
}

impl WindowCursorPos {
    pub fn from_snapshot(snapshot: &WindowCursorSnapshot) -> Self {
        Self {
            x: snapshot.x,
            y: snapshot.y,
            row: snapshot.row,
            col: snapshot.col,
        }
    }
}

/// Measured extent of the selected logical glyph, independent of cursor paint.
/// Zero-width glyphs remain representable; absence means no explicit extent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LogicalCursorDimensions {
    pub width: u32,
    pub height: u32,
}

/// Last authoritative physical cursor geometry for a window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowCursorSnapshot {
    /// Physical cursor kind that redisplay emitted for this window.
    pub kind: WindowCursorKind,
    /// X relative to the text area's left edge, in pixels.
    pub x: i64,
    /// Y relative to the text area's top edge, in pixels.
    pub y: i64,
    /// Cursor width in pixels.
    pub width: i64,
    /// Cursor height in pixels.
    pub height: i64,
    /// Pixels above the baseline.
    pub ascent: i64,
    /// Visual row within the window's text area.
    pub row: i64,
    /// Visual column within that row.
    pub col: i64,
}

/// One accepted window redisplay's mutually consistent output facts.
///
/// These values all come from the same immutable snapshot and presentation
/// generation. Consumers never have to combine a new end record with an old
/// visible span or cursor.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowRedisplayOutput {
    pub generation: PresentationId,
    /// GNU's post-callback accuracy, independent of the original row inputs.
    /// None retains the legacy synthetic-snapshot admission used by fixtures.
    pub gnu_accuracy: Option<GnuWindowAccuracy>,
    pub window_end: WindowEndRecord,
    pub visible_span: Option<WindowVisibleBufferSpan>,
    pub logical_cursor: Option<WindowCursorPos>,
    pub phys_cursor: Option<WindowCursorSnapshot>,
}

/// GNU `last_modified`/`last_overlay_modified` and accepted matrix restriction.
/// This admits current-matrix queries, never replay of the rows' source data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GnuWindowAccuracy {
    pub buffer_id: BufferId,
    pub modified_tick: i64,
    pub overlay_modified_tick: i64,
    pub accessible_chars: neovm_edit::buffer::CharRange,
    pub redisplay_optimizations: RedisplayOptimizationsRevision,
}

impl GnuWindowAccuracy {
    /// GNU `window_outdated` compares source ticks only. Hover and the
    /// other-window redisplay signal do not use the stronger matrix gate.
    pub fn source_is_current_for(
        self,
        buffer_id: BufferId,
        modified_tick: i64,
        overlay_modified_tick: i64,
    ) -> bool {
        self.buffer_id == buffer_id
            && self.modified_tick >= modified_tick
            && self.overlay_modified_tick >= overlay_modified_tick
    }

    pub fn is_current_for(self, current: Self) -> bool {
        self.source_is_current_for(
            current.buffer_id,
            current.modified_tick,
            current.overlay_modified_tick,
        ) && self.accessible_chars == current.accessible_chars
            && self.redisplay_optimizations == current.redisplay_optimizations
    }
}

impl WindowRedisplayOutput {
    pub const fn generation(&self) -> PresentationId {
        self.generation
    }

    pub const fn window_end(&self) -> WindowEndRecord {
        self.window_end
    }

    pub const fn visible_span(&self) -> Option<WindowVisibleBufferSpan> {
        self.visible_span
    }

    pub const fn logical_cursor(&self) -> Option<WindowCursorPos> {
        self.logical_cursor
    }

    pub fn phys_cursor(&self) -> Option<&WindowCursorSnapshot> {
        self.phys_cursor.as_ref()
    }
}

/// Per-window display settings that GNU Emacs stores on `struct window`.
///
/// # Cursor audit follow-through
///
/// neomacs now stores GNU-like cursor state directly on the live window:
///
/// - `cursor`: intended cursor position in the latest redisplay result
/// - `output_cursor`: the nominal output position last committed by redisplay
/// - `phys_cursor`: the last physical cursor geometry emitted on screen
///
/// This mirrors GNU's `struct window` ownership model closely enough for
/// `window-cursor-info` and related stateful cursor queries. The Rust
/// redisplay path now drives this state through an explicit per-window output
/// pass before frame snapshots are published. Rust layout/status-line emission
/// advances `output_cursor` through explicit output-cursor moves, while row
/// snapshots remain published artifacts for renderer handoff.
#[derive(Clone, Debug)]
pub struct WindowDisplayState {
    /// Persistent scale shared by configurations of the same logical window.
    pub glyph_matrix_row_scale:
        neomacs_display_protocol::glyph_matrix_capacity::GlyphMatrixRowScale,
    /// Window-local display table; nil means inherit from the buffer/frame.
    pub display_table: Value,
    /// Window-local cursor type; t means use the buffer-local value.
    pub cursor_type: Value,
    /// Intended cursor position in the latest redisplay result.
    pub cursor: Option<WindowCursorPos>,
    /// Last physical cursor geometry produced by redisplay for this window.
    pub phys_cursor: Option<WindowCursorSnapshot>,
    /// Last nominal output position actually committed by redisplay.
    pub output_cursor: Option<WindowCursorPos>,
    /// Last physical cursor type emitted by redisplay.
    pub phys_cursor_type: WindowCursorKind,
    /// Last accepted redisplay's related query/output facts, committed together.
    pub(crate) redisplay_output: Option<WindowRedisplayOutput>,
    /// Whether the window currently owns a live physical cursor.
    pub phys_cursor_on_p: bool,
    /// Whether the cursor is hidden without invalidating the geometry.
    pub cursor_off_p: bool,
    /// Cursor visibility state committed by the last completed redisplay.
    pub last_cursor_off_p: bool,
    /// Last visual row where redisplay placed the cursor.
    pub last_cursor_vpos: i64,
    /// Raw fringe widths; `-1` means use the frame default.
    pub left_fringe_width: i32,
    pub right_fringe_width: i32,
    pub fringes_outside_margins: bool,
    pub fringes_persistent: bool,
    /// Raw scroll bar sizes; `-1` means use the frame default.
    pub scroll_bar_width: i32,
    pub vertical_scroll_bar_type: Value,
    pub scroll_bar_height: i32,
    pub horizontal_scroll_bar_type: Value,
    pub scroll_bars_persistent: bool,
}

impl Default for WindowDisplayState {
    fn default() -> Self {
        Self {
            glyph_matrix_row_scale: Default::default(),
            display_table: Value::NIL,
            cursor_type: Value::T,
            cursor: None,
            phys_cursor: None,
            output_cursor: None,
            phys_cursor_type: WindowCursorKind::NoCursor,
            redisplay_output: None,
            phys_cursor_on_p: false,
            cursor_off_p: false,
            last_cursor_off_p: false,
            last_cursor_vpos: 0,
            left_fringe_width: -1,
            right_fringe_width: -1,
            fringes_outside_margins: false,
            fringes_persistent: false,
            scroll_bar_width: -1,
            vertical_scroll_bar_type: Value::T,
            scroll_bar_height: -1,
            horizontal_scroll_bar_type: Value::T,
            scroll_bars_persistent: false,
        }
    }
}

impl WindowDisplayState {
    pub const fn redisplay_output(&self) -> Option<&WindowRedisplayOutput> {
        self.redisplay_output.as_ref()
    }

    /// Start a new output pass for this window.
    ///
    /// The last committed output cursor remains authoritative until redisplay
    /// emits a new cursor position for this window.
    #[doc(hidden)]
    pub fn begin_output_pass(&mut self) {
        self.cursor = None;
        self.clear_physical_cursor_state();
    }

    /// Start a new output update for a window that will actively emit rows in
    /// the current redisplay pass.
    #[doc(hidden)]
    pub fn begin_window_output_update(&mut self) {
        self.begin_output_pass();
        self.clear_output_cursor_state();
    }

    #[doc(hidden)]
    pub fn clear_output_cursor_state(&mut self) {
        self.output_cursor = None;
    }

    #[doc(hidden)]
    pub fn clear_physical_cursor_state(&mut self) {
        self.phys_cursor = None;
        self.phys_cursor_type = WindowCursorKind::NoCursor;
        self.phys_cursor_on_p = false;
    }

    #[doc(hidden)]
    pub fn install_logical_cursor(&mut self, cursor: Option<WindowCursorPos>) {
        self.cursor = cursor;
    }

    /// Move the live output cursor to a new nominal output position.
    ///
    /// This mirrors GNU's `output_cursor_to` style of update more closely
    /// than the older row-start/row-finish helpers: Rust redisplay advances
    /// output by explicit output positions, while row boundaries remain local
    /// to snapshot recording in the layout/output emitter.
    #[doc(hidden)]
    pub fn output_cursor_to(&mut self, pos: WindowCursorPos) {
        self.output_cursor = Some(pos);
    }

    #[doc(hidden)]
    pub fn apply_physical_cursor_snapshot(&mut self, cursor: Option<WindowCursorSnapshot>) {
        self.phys_cursor = cursor.clone();
        self.phys_cursor_type = cursor
            .as_ref()
            .map(|c| c.kind)
            .unwrap_or(WindowCursorKind::NoCursor);
        self.phys_cursor_on_p = cursor.is_some();
    }

    #[doc(hidden)]
    pub fn commit_completed_redisplay(&mut self) {
        self.last_cursor_off_p = self.cursor_off_p;
        if let Some(cursor) = self.phys_cursor.as_ref() {
            self.last_cursor_vpos = cursor.row;
        } else if let Some(cursor) = self.cursor.as_ref() {
            self.last_cursor_vpos = cursor.row;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowVisibleBufferSpan {
    start: LispCharPos1,
    end: LispCharPos1,
}

impl WindowVisibleBufferSpan {
    pub const fn new(start: LispCharPos1, end: LispCharPos1) -> Self {
        Self { start, end }
    }

    pub const fn start(self) -> LispCharPos1 {
        self.start
    }

    pub const fn end(self) -> LispCharPos1 {
        self.end
    }
}

// --- E5-FM Window + WindowTree (stage-4 W2/E5) ---

/// A window in the window tree.
#[derive(Clone, Debug)]
// Window nodes own their complete leaf/split state and are cloned as snapshots;
// boxing the larger leaf would add indirection throughout the hot layout path.
#[allow(clippy::large_enum_variant)]
pub enum Window {
    /// Leaf window displaying a buffer.
    Leaf {
        id: WindowId,
        buffer_id: BufferId,
        /// Cleared at GNU freshness boundaries, never restored from a saved
        /// configuration or shared with a newly cloned sibling.
        mode_line_base: Option<ModeLineBase>,
        /// Pixel bounds within the frame.
        bounds: Rect,
        /// Cached byte position of the first visible character.
        ///
        /// GNU Emacs stores this as a marker (`w->start`) so that buffer
        /// edits before the start position auto-shift it.  neomacs now
        /// maintains a real marker in `position_markers` alongside this
        /// cached Lisp-visible position.  The cache is refreshed from the marker
        /// by `sync_window_positions_from_markers` after every text edit,
        /// and on every explicit position write.  All read sites continue
        /// to use this typed cache for zero-cost reads.
        window_start: LispCharPos1,
        /// Atomic ownership state for GNU's `start`, `pointm`, and
        /// `old_pointm` markers.
        position_markers: WindowPositionMarkerState,
        /// Last atomically published window-end record and its freshness.
        window_end: WindowEndState,
        /// Cached cursor (point) position in this window.
        ///
        /// GNU Emacs stores this as a marker (`w->pointm`) so that buffer
        /// insertions before the position auto-shift it.  neomacs now
        /// maintains a real marker in `position_markers` alongside this
        /// cached Lisp-visible position.  The cache is refreshed from the marker
        /// after every text edit.  For the selected window, reads should
        /// prefer `buffer.pt` directly (GNU fast path); this cached value
        /// is authoritative for non-selected windows.
        point: LispCharPos1,
        /// Cached previous point value mirrored from GNU `w->old_pointm`.
        old_point: LispCharPos1,
        /// GNU `w->old_buffer`: the buffer this window showed when its epoch was
        /// recorded.  `None` is GNU's nil.
        old_buffer: Option<BufferId>,
        /// GNU `w->change_stamp`: the window-change epoch this window was last
        /// recorded in.  `None` is GNU's 0 -- "created since the last record",
        /// which is why a brand-new window reports no old buffer.
        change_stamp: Option<ChangeStamp>,
        /// Mirror GNU `w->dedicated`: the dedication flag value.
        /// nil = not dedicated, t = strongly dedicated,
        /// side = side-window dedication (blocks display-buffer reuse but
        /// allows switch-to-buffer / set-window-buffer).
        dedicated: Value,
        /// Lisp-visible per-window parameter alist, newest entries first.
        parameters: WindowParameters,
        /// Monotonic identity for changes to `parameters`.
        parameters_generation: u64,
        /// Live-window history state mirrored from GNU `struct window`.
        history: WindowHistoryState,
        /// Desired height in lines (for fixed windows, 0 = flexible).
        fixed_height: usize,
        /// Desired width in columns (for fixed windows, 0 = flexible).
        fixed_width: usize,
        /// Horizontal scroll offset (columns).
        hscroll: usize,
        /// Lower bound for automatic horizontal scrolling (columns).
        ///
        /// Mirrors GNU `w->min_hscroll` (`src/window.h`). Set equal to the
        /// current `hscroll` by `scroll-left`/`scroll-right` when their
        /// SET-MINIMUM argument is non-nil; the auto-hscroll pass
        /// (`hscroll_window_tree`, STEP 7) never scrolls below it. Reset to
        /// 0 on buffer switch.
        min_hscroll: usize,
        /// Whether automatic horizontal scrolling is currently suspended for
        /// this window.
        ///
        /// Mirrors GNU `w->suspend_auto_hscroll` (`src/window.h`). Set true by
        /// `set-window-hscroll` and `scroll-left`/`scroll-right` so a manual
        /// hscroll sticks instead of being recomputed every redisplay; cleared
        /// by `hscroll_window_tree` STEP 4 once window point explicitly moves,
        /// and reset to false on buffer switch.
        suspend_auto_hscroll: bool,
        /// Raw GNU `w->vscroll` value in pixels: zero or negative.
        ///
        /// Lisp-visible `window-vscroll` reports `-vscroll`, either in pixels
        /// or in canonical line units depending on the call site.
        vscroll: i32,
        /// Mirrors GNU `w->preserve_vscroll_p`.
        preserve_vscroll_p: bool,
        /// Mirrors GNU `w->force_start`: the window start was set explicitly
        /// (window_scroll / set-window-start), so the next redisplay must
        /// honor it and move POINT into the window if it ended up outside,
        /// instead of recomputing the start around point. One-shot: cleared
        /// when redisplay publishes the window's positions.
        force_start: bool,
        /// Window margins in columns.
        margins: WindowMargins,
        /// Window-local display settings mirrored from GNU `struct window`.
        display: WindowDisplayState,
        /// Pending pixel size queued by `set-window-new-pixel`. GNU
        /// stores this as `w->new_pixel`
        /// (`src/window.h:283`). Cleared by `window-resize-apply`
        /// once committed. Window audit Structural 1 in
        /// `drafts/window-system-audit.md` moved this off a
        /// thread-local HashMap onto the window struct so
        /// window-configuration save/restore round-trips it
        /// automatically.
        new_pixel: Option<i64>,
        /// Pending total (line-cell) size queued by
        /// `set-window-new-total`. GNU `w->new_total`
        /// (`src/window.h:284`).
        new_total: Option<i64>,
        cell_dimensions: WindowCellDimensions,
        /// Pending normal-size fraction queued by
        /// `set-window-new-normal`. GNU `w->new_normal`
        /// (`src/window.h:285`). Stored as a `Value` to mirror
        /// GNU's Lisp_Object slot — `Value::NIL` means "unset".
        new_normal: Value,
        /// Authoritative proportional vertical size
        /// (height fraction of parent). GNU `w->normal_lines`
        /// (`src/window.h:128`). Initialized to 1.0 on the root
        /// and updated by `window-resize-apply` from
        /// `new_normal`. `(window-normal-size w nil)` returns
        /// this value. Window audit Critical 7 in
        /// `drafts/window-system-audit.md`.
        normal_lines: Value,
        /// Authoritative proportional horizontal size
        /// (width fraction of parent). GNU `w->normal_cols`
        /// (`src/window.h:129`).
        normal_cols: Value,
        /// Character-line top edge, stored separately from `bounds` (pixels).
        /// Mirrors GNU `w->top_line` (`src/window.h`). GNU maintains this in
        /// parallel with `pixel_top`; in batch a menu bar occupies 1 *line* but
        /// 0 *pixels*, so `top_line` can be nonzero while `bounds.y` is 0.
        /// Set by the resize passes (root gets `FRAME_TOP_MARGIN`).
        top_line: i64,
        /// Character-column left edge; GNU `w->left_col`. See `top_line`.
        left_col: i64,
    },

    /// Internal node: contains children split in a direction.
    Internal {
        id: WindowId,
        direction: SplitDirection,
        children: Vec<WindowId>,
        bounds: Rect,
        /// Character-line top edge; GNU `w->top_line`. See `Leaf::top_line`.
        top_line: i64,
        /// Character-column left edge; GNU `w->left_col`. See `Leaf::top_line`.
        left_col: i64,
        /// Lisp-visible per-window parameter alist, newest entries first.
        parameters: WindowParameters,
        /// Monotonic identity for changes to `parameters`.
        parameters_generation: u64,
        /// Combination limit — prevents recombination when non-nil.
        /// Mirrors GNU Emacs `w->combination_limit`.
        combination_limit: bool,
        /// Pending pixel size — see `Leaf::new_pixel`. GNU keeps
        /// the same `new_pixel` slot on every `struct window`,
        /// regardless of leaf/internal split state.
        new_pixel: Option<i64>,
        /// Pending total size — see `Leaf::new_total`.
        new_total: Option<i64>,
        cell_dimensions: WindowCellDimensions,
        /// Pending normal-size fraction — see `Leaf::new_normal`.
        new_normal: Value,
        /// Persistent normal-size fraction — see
        /// `Leaf::normal_lines`.
        normal_lines: Value,
        /// Persistent normal-size fraction — see
        /// `Leaf::normal_cols`.
        normal_cols: Value,
    },
}

/// A window tree: its nodes, and which of them is the root.
///
/// This is the ONE place that knows how a tree is stored, and the only handle
/// that can hand out a node.  Nodes live in an arena keyed by `WindowId` and
/// name their children by id, which is GNU's shape: windows there are heap
/// structs in a pointer graph (`w->parent`, `w->next`, `w->contents`), so
/// reaching one is a dereference rather than a walk from the root.
///
/// Two consequences shape every walk over a tree.  A node cannot reach its own
/// children -- only the tree can -- so a walk is written as "gather ids, then
/// visit one node at a time" ([`WindowTree::for_each_leaf_mut`],
/// [`WindowTree::for_each_node_mut`]), never as recursion through
/// `&mut Window`.  And moving a window is repointing one slot: the promotion
/// in `delete_window_in_tree` and the interposition in `split_window_in_tree`
/// each edit a child list instead of copying a subtree over another.
///
/// `Frame` is not the only owner of one.  `WindowConfigurationSnapshot` holds
/// a tree taken by `current-window-configuration` and restored later, which is
/// why the arena lives here and not on `Frame`: a detached tree has to carry
/// its own nodes.
#[derive(Debug, Clone)]
pub struct WindowTree {
    /// Every node of this tree, live or detached, keyed by its own id.
    ///
    /// GNU's windows are heap structs in a pointer graph (`w->parent`,
    /// `w->next`, `w->contents`), so reaching one is a dereference and a
    /// window that has been deleted still exists -- it just has `contents`
    /// nil.  The map is that graph: a lookup is a probe rather than a walk
    /// from the root, and a node removed from its parent's child list is
    /// still here to answer `windowp`.
    pub(crate) nodes: HashMap<WindowId, Window>,
    /// The id of the node every walk starts from.
    pub(crate) root: WindowId,
}

// --- E5-FM-3a frame records (stage-4 W2/E5) ---

use neomacs_display_protocol::GraphicalDisplayIdentity;

/// Non-graphical frames have no graphical connection. GUI frames share the
/// validated identity used to initialize their terminal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum FrameDisplayIdentity {
    #[default]
    None,
    Graphical(GraphicalDisplayIdentity),
}

impl FrameDisplayIdentity {
    #[cfg(any(test, feature = "test-support"))]
    pub fn wayland(display: impl Into<String>) -> Self {
        Self::Graphical(
            GraphicalDisplayIdentity::named(
                neomacs_display_protocol::GraphicalBackend::Wayland,
                display,
            )
            .expect("valid Wayland display name"),
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn cocoa(display: impl Into<String>) -> Self {
        Self::Graphical(
            GraphicalDisplayIdentity::named(
                neomacs_display_protocol::GraphicalBackend::Cocoa,
                display,
            )
            .expect("valid Cocoa display name"),
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn x11(display: impl Into<String>) -> Self {
        Self::Graphical(
            GraphicalDisplayIdentity::named(
                neomacs_display_protocol::GraphicalBackend::X11,
                display,
            )
            .expect("valid X11 display name"),
        )
    }

    pub fn backend(&self) -> Option<neomacs_display_protocol::GraphicalBackend> {
        match self {
            Self::None => None,
            Self::Graphical(identity) => Some(identity.backend()),
        }
    }

    pub fn native_display(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::Graphical(identity) => Some(identity.terminal_name()),
        }
    }

    pub fn x_display(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::Graphical(identity) => identity.x_display(),
        }
    }

    pub fn environment_display(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::Graphical(identity) => identity.environment_display(),
        }
    }
}

/// Presentation of the frame's requested menu/tool bars. Compact presentation
/// replaces their pixel bands without changing their Lisp frame parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuiBarPresentation {
    Separate,
    Compact,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingGuiResize {
    pub request_id: GuiResizeRequestId,
    pub width_cols: i64,
    pub total_lines: i64,
    /// Last committed `FRAME_COLS` / `FRAME_LINES` / `FRAME_TEXT_WIDTH` /
    /// `FRAME_TEXT_HEIGHT` before this unacknowledged resize was queued.
    /// GNU `Fframe_parameters` (`src/frame.c:984, 4141-4148`) and
    /// `Fframe_text_cols`/`Fframe_text_width` continue reporting these
    /// committed values until `ConfigureNotify` / `do_pending_window_change`
    /// applies the new native allocation.
    pub committed_cols: i64,
    pub committed_lines: i64,
    pub committed_text_width: u32,
    pub committed_text_height: u32,
    pub delivery: GuiResizeDelivery,
}

/// Pending delayed frame size change queued by GNU `change_frame_size(..., delay = true)`
/// (`src/dispnew.c:6697-6714`), such as TTY `set_menu_bar_lines` and
/// `set_tab_bar_lines` (`src/frame.c:244-246, 279-280`), applied by
/// `Context::do_pending_window_change` at the start of redisplay
/// (`src/xdisp.c:17485`) or interactive echo-area message (`src/xdisp.c:12681`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct PendingDelayedFrameResize {
    pub width: u32,
    pub height: u32,
}

/// Expiration bound for a dispatched GUI resize request (`Sent`).
///
/// Derived from GNU's `x-wait-for-event-timeout` at dispatch time (`nil` or
/// non-positive expires immediately; positive float expires at `now + timeout`).
/// Readers query [`Frame::active_pending_gui_resize`] so an expired `Sent`
/// request is treated as gone on every path, including when no synchronous wait
/// ran (`x-wait-for-event-timeout nil` or `!can_wait_for_live_gui_configure`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SentResizeDeadline {
    Expired,
    /// Staged while the primary native window is still opening; does not
    /// expire against `x-wait-for-event-timeout` before the window exists.
    PendingOpening,
    Until(std::time::Instant),
}

impl SentResizeDeadline {
    pub fn from_timeout(timeout: Option<std::time::Duration>) -> Self {
        match timeout {
            Some(duration) if !duration.is_zero() => {
                Self::Until(std::time::Instant::now() + duration)
            }
            _ => Self::Expired,
        }
    }

    pub fn is_expired_at(self, now: std::time::Instant) -> bool {
        match self {
            Self::Expired => true,
            Self::PendingOpening => false,
            Self::Until(deadline) => now >= deadline,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum GuiResizeDelivery {
    /// Intent not yet handed to the native layer survives native allocation.
    Queued,
    /// Dispatched request; retires on its tagged completion, its matching outer
    /// pixel size, or once `deadline` elapses.
    Sent {
        width: u32,
        height: u32,
        wait: bool,
        deadline: SentResizeDeadline,
    },
}

// --- E5-FM-3a snapshot/row records (stage-4 W2/E5) ---

/// Authoritative display geometry for a single visible buffer position.
///
/// These records are published by redisplay after layout so editor-side
/// queries like `posn-at-point` can answer from the actual rendered result.
/// A position can describe either a source glyph or a visible insertion
/// boundary such as end-of-buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayPointSnapshot {
    /// 1-based visible buffer position.
    pub buffer_pos: LispCharPos1,
    /// Whether this point is a drawn glyph or a marker column standing in for
    /// the position the walk reached there. See [`DisplayPointRole`].
    pub role: DisplayPointRole,
    /// X relative to the text area's left edge, in pixels.
    pub x: i64,
    /// Y relative to the window's top edge, in pixels.
    pub y: i64,
    /// Rendered glyph or insertion-slot width in pixels.
    pub width: i64,
    /// Rendered glyph or insertion-slot height in pixels.
    pub height: i64,
    /// Visual row number in the window (0-based).
    pub row: i64,
    /// Visual column start for this position.
    pub col: i64,
}

/// Why `start_buffer_pos` precedes the first drawn glyph on a row, when a
/// leading source range produced no glyph.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DisplayRowLeadingSkip {
    /// Row starts at its first drawn glyph (no leading hscroll or invisible skip).
    #[default]
    None,
    /// Horizontal scroll clipped characters off the left edge.
    /// `position_hidden_by_hscroll` returns `true` and `point_for_buffer_pos`
    /// returns `None` so callers re-walk for the left-of-text-area coordinate.
    Hscroll,
    /// Leading characters produced no text-area glyph without horizontal scroll
    /// (invisibility, empty display-table vector `[]`, or `zero-width`
    /// glyphless character). GNU `display_line` keeps `row->start` at the
    /// skipped prefix (`src/xdisp.c:25875`), and `pos_visible_p`
    /// (`src/xdisp.c:1808-1813`) overshoots it to the first visible glyph on
    /// the row.
    Invisible,
}

/// Result of the display `(when FORM . SPEC)` walk for a published snapshot.
///
/// Motion and position queries use this 3-state record to decide whether bare
/// point movement can reuse retained rows without re-evaluating point-dependent
/// `when` forms.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SnapshotDisplayWhenStatus {
    /// Snapshot was not produced by a settled `display_when` walk (for example,
    /// synthetic test snapshots or structural/fallback walks). Callers may only
    /// allow point-ignoring reuse if a conservative buffer source scan proves no
    /// property, overlay string, variable, or alias can supply `(when ...)`.
    #[default]
    NotWalked,
    /// The display walk settled `DisplayWhenRecord::NoSites`: no `(when ...)`
    /// display spec was reached anywhere in the walked window.
    NoSites,
    /// The display walk saw at least one `(when ...)` site (`Known`) or
    /// remained unsettled (`Unknown`). Point-ignoring reuse is ALWAYS denied; a
    /// buffer property-name scan MUST NOT override this state.
    HasSitesOrUnknown,
}

impl SnapshotDisplayWhenStatus {
    /// Combine provenance when splicing rows from multiple snapshots into a
    /// carried viewport snapshot: `NoSites` holds only when every contributing
    /// snapshot settled `NoSites`.
    #[inline]
    pub const fn combine_for_splice(self, other: Self) -> Self {
        match (self, other) {
            (Self::HasSitesOrUnknown, _) | (_, Self::HasSitesOrUnknown) => Self::HasSitesOrUnknown,
            (Self::NoSites, Self::NoSites) => Self::NoSites,
            _ => Self::NotWalked,
        }
    }
}

/// Precomputed prefix source-position bounds for one visual row in an
/// immutable [`WindowDisplaySnapshot`], enabling $O(\log R)$ lookup for
/// `FontificationSpan::PrefixThrough`.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrefixRowSpanEntry {
    pub row: i64,
    pub prefix_min: Option<LispCharPos1>,
    pub prefix_max: Option<LispCharPos1>,
    pub row_end: Option<LispCharPos1>,
    pub end_source: DisplayRowEndSource,
    pub truncated: bool,
    pub next_sourced_row_start: Option<LispCharPos1>,
}

/// Per-snapshot lock-free memo for `fontified` span checks, paired with a
/// lazily built $O(\log R)$ prefix-row index derived from immutable
/// [`WindowDisplaySnapshot::rows`].
///
/// The full-span `AtomicU8` memo may only be consulted under a
/// [`super::layout_input::PinnedBufferSpanProof`] (which pins
/// `props_modified_tick`, `chars_modified_tick`, `accessible_chars`,
/// `total_chars`, and `buffer.id`). Cloning resets both caches so spliced or
/// mutated copies never inherit stale results, and `PartialEq` ignores them.
#[doc(hidden)]
pub struct SnapshotFontifiedMemo {
    full_span: std::sync::atomic::AtomicU8,
    prefix_row_spans: std::sync::OnceLock<Box<[PrefixRowSpanEntry]>>,
}

impl SnapshotFontifiedMemo {
    const UNCOMPUTED: u8 = 0;
    const FULLY_FONTIFIED: u8 = 1;
    const HAS_UNFONTIFIED: u8 = 2;

    #[inline]
    pub const fn new() -> Self {
        Self {
            full_span: std::sync::atomic::AtomicU8::new(Self::UNCOMPUTED),
            prefix_row_spans: std::sync::OnceLock::new(),
        }
    }

    #[inline]
    pub fn get(&self) -> Option<bool> {
        match self.full_span.load(std::sync::atomic::Ordering::Acquire) {
            Self::FULLY_FONTIFIED => Some(true),
            Self::HAS_UNFONTIFIED => Some(false),
            _ => None,
        }
    }

    #[inline]
    pub fn set(&self, fully_fontified: bool) {
        self.full_span.store(
            if fully_fontified {
                Self::FULLY_FONTIFIED
            } else {
                Self::HAS_UNFONTIFIED
            },
            std::sync::atomic::Ordering::Release,
        );
    }

    /// Internal helper called only by [`WindowDisplaySnapshot::prefix_row_span`]
    /// so the cached `OnceLock` entries can never be paired with a mismatched
    /// `rows` slice.
    fn prefix_row_span(
        &self,
        rows: &[DisplayRowSnapshot],
        target_row: i64,
    ) -> Option<PrefixRowSpanEntry> {
        let entries = self
            .prefix_row_spans
            .get_or_init(|| build_prefix_row_spans(rows));
        entries
            .binary_search_by_key(&target_row, |entry| entry.row)
            .ok()
            .map(|idx| entries[idx])
    }
}

fn build_prefix_row_spans(rows: &[DisplayRowSnapshot]) -> Box<[PrefixRowSpanEntry]> {
    if rows.is_empty() {
        return Box::new([]);
    }
    let sorted_order: Option<Vec<usize>> = if rows.windows(2).all(|pair| pair[0].row <= pair[1].row)
    {
        None
    } else {
        let mut order: Vec<usize> = (0..rows.len()).collect();
        order.sort_by_key(|&idx| rows[idx].row);
        Some(order)
    };

    let mut entries: Vec<PrefixRowSpanEntry> = Vec::with_capacity(rows.len());
    let mut row_sourced_starts: Vec<Option<LispCharPos1>> = Vec::with_capacity(rows.len());
    let mut running_min: Option<LispCharPos1> = None;
    let mut running_max: Option<LispCharPos1> = None;

    for pos in 0..rows.len() {
        let row = match sorted_order.as_deref() {
            None => &rows[pos],
            Some(order) => &rows[order[pos]],
        };
        for bound in [
            row.start_buffer_pos,
            row.end_buffer_pos,
            row.truncated_end_buffer_pos,
        ]
        .into_iter()
        .flatten()
        {
            running_min = Some(running_min.map_or(bound, |cur| cur.min(bound)));
            running_max = Some(running_max.map_or(bound, |cur| cur.max(bound)));
        }
        if let Some(last) = entries.last_mut()
            && last.row == row.row
        {
            last.prefix_min = running_min;
            last.prefix_max = running_max;
            last.row_end = row.end_buffer_pos;
            last.end_source = row.end_source;
            last.truncated = row.truncated_end_buffer_pos.is_some();
            if let Some(start_slot) = row_sourced_starts.last_mut()
                && start_slot.is_none()
            {
                *start_slot = row.start_buffer_pos;
            }
        } else {
            entries.push(PrefixRowSpanEntry {
                row: row.row,
                prefix_min: running_min,
                prefix_max: running_max,
                row_end: row.end_buffer_pos,
                end_source: row.end_source,
                truncated: row.truncated_end_buffer_pos.is_some(),
                next_sourced_row_start: None,
            });
            row_sourced_starts.push(row.start_buffer_pos);
        }
    }
    let mut next_sourced_start: Option<LispCharPos1> = None;
    for i in (0..entries.len()).rev() {
        entries[i].next_sourced_row_start = next_sourced_start;
        if let Some(start) = row_sourced_starts[i] {
            next_sourced_start = Some(start);
        }
    }
    entries.into_boxed_slice()
}

impl Default for SnapshotFontifiedMemo {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for SnapshotFontifiedMemo {
    fn clone(&self) -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for SnapshotFontifiedMemo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SnapshotFontifiedMemo")
            .field(&self.get())
            .finish()
    }
}

/// How the visible part of a line that is scrolled sideways begins.
///
/// GNU's iterator places the first visible character where the line has it, so
/// it starts left of the text area when the edge cuts it. The iterator numbers
/// such a line only then, at the first visible cell
/// (`move_it_in_display_line_to`, src/xdisp.c), and goes on from the end of the
/// number and that one cell. On a terminal it so counts what follows a tab or a
/// wide character further left than the row shows it.
///
/// All members in pixels count from the left edge of the text area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrolledLineStart {
    /// The first visible character, unless it comes from a string.
    pub first_pos: Option<LispCharPos1>,
    /// Where the first visible character begins for the iterator: 0, or less
    /// when the edge cuts it.
    pub first_x: i64,
    /// Where that character ends for the iterator.
    pub first_end: i64,
    /// Where the row shows what follows that character.
    pub rest_shown_x: i64,
    /// How much further left the iterator counts that. 0 without a number.
    pub lag: i64,
}

/// What the iterator comes to at a pixel of a line with a
/// [`ScrolledLineStart`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrolledPlace {
    /// The first visible character.
    First,
    /// What the row shows at this pixel.
    ShownAt(i64),
}

impl ScrolledLineStart {
    /// `it->current_x` for what the row shows at SHOWN_X.
    pub fn iterator_x(self, shown_x: i64) -> i64 {
        if shown_x >= self.rest_shown_x {
            shown_x - self.lag
        } else {
            shown_x
        }
    }

    /// Where the iterator is when it comes to X. The number has no place of
    /// its own, so there the iterator goes on to the character behind it.
    pub fn place_at(self, x: i64) -> ScrolledPlace {
        if x < self.first_end {
            ScrolledPlace::First
        } else {
            ScrolledPlace::ShownAt((x + self.lag).max(self.rest_shown_x))
        }
    }
}

/// Per-row metrics from the last redisplay of a window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayRowSnapshot {
    /// Visual row number in the window (0-based).
    pub row: i64,
    /// Y relative to the window's top edge, in pixels.
    pub y: i64,
    /// Vertical row advance in pixels, including `extra_line_spacing`.
    pub height: i64,
    /// Extra spacing after this row, included in `height`. GNU recentering
    /// excludes the last requested row's trailing spacing when fitting bottom.
    pub extra_line_spacing: i64,
    /// X position where redisplay started emitting this row, relative to the
    /// text area's left edge.
    pub start_x: i64,
    /// Visual column where redisplay started emitting this row.
    pub start_col: i64,
    /// X position where redisplay finished emitting this row, relative to the
    /// text area's left edge.
    pub end_x: i64,
    /// Visual column where redisplay finished emitting this row.
    pub end_col: i64,
    /// First buffer position represented on this row, if any.
    pub start_buffer_pos: Option<LispCharPos1>,
    /// Last visible/source position associated with this row, if any.
    pub end_buffer_pos: Option<LispCharPos1>,
    /// Last source position skipped by right truncation, including the line
    /// terminator but never the following line. None means no truncated tail.
    /// A bounded query's final row must not implicitly own the rest of a buffer.
    pub truncated_end_buffer_pos: Option<LispCharPos1>,
    /// Whether the row ended in buffer text or in pushed display text. A
    /// newline or wrap in a display string does not consume its buffer anchor.
    pub end_source: DisplayRowEndSource,
    /// Why `start_buffer_pos` precedes the first drawn glyph on this row,
    /// if a leading source range produced no glyph.
    pub leading_skip: DisplayRowLeadingSkip,
    /// Set when the line begins left of the text area.
    pub scrolled_start: Option<ScrolledLineStart>,
    /// Fringe bitmaps redisplay laid out on this row.
    pub fringe: RowFringeBitmaps,
}

impl DisplayRowSnapshot {
    /// Last source position covered by this row, including any right-truncated
    /// line tail (`truncated_end_buffer_pos`) when present.
    #[inline]
    pub fn effective_end_buffer_pos(&self) -> Option<LispCharPos1> {
        match (self.end_buffer_pos, self.truncated_end_buffer_pos) {
            (Some(end), Some(truncated)) => Some(end.max(truncated)),
            (end, truncated) => truncated.or(end),
        }
    }

    /// Whether this row's covered source span reaches `accessible_end` (ZV),
    /// whether directly via visible glyphs or via a right-truncated tail.
    #[inline]
    pub fn reaches_accessible_end(&self, accessible_end: LispCharPos1) -> bool {
        self.effective_end_buffer_pos() == Some(accessible_end)
    }
}

/// Body-local row facts emitted directly by redisplay for semantic queries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresentedBodyRowSnapshot {
    pub output_row: i64,
    pub body_row: i64,
    pub body_y: i64,
}

/// An EOB source position does not prove that its virtual overlay tail ended.
/// Only the producer that drains all strings can publish `Complete`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EobOverlayMotionCoverage {
    #[default]
    NotObserved,
    Incomplete {
        anchor: LispCharPos1,
    },
    Complete(CompletedEobOverlayMotionExtent),
}

/// Physical distance to the end of a completely measured EOB overlay stream.
///
/// The distance is relative to the row where the first string at this anchor
/// started. It survives query-row translation and includes an empty final row
/// that the renderer need not publish. Source anchors and display-row distance
/// therefore remain separate facts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompletedEobOverlayMotionExtent {
    pub(crate) anchor: LispCharPos1,
    pub(crate) following_rows: usize,
}

/// Source consumed at a row end, independent of its visible buffer anchor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DisplayRowEndSource {
    #[default]
    Buffer,
    /// Row ended at a rendered buffer newline break (GNU `it->eol_pos`, not a
    /// wrap or a `buffer-display-table`-remapped newline drawn as a glyph).
    BufferNewline,
    DisplayStringNewline,
    DisplayStringWrap,
    OverlayBeforeString,
    OverlayAfterString,
    /// The next row starts inside a display replacement of the before-string.
    OverlayBeforeStringReplacement,
    /// The next row starts inside a display replacement of the after-string.
    OverlayAfterStringReplacement,
}

/// The fringe bitmaps one display row carried out of the last redisplay.
///
/// Mirrors exactly the three `struct glyph_row` slots that
/// `fringe-bitmaps-at-pos` reports: `left_fringe_bitmap`,
/// `right_fringe_bitmap` and `overlay_arrow_bitmap`. The arrow is a slot of
/// its own because GNU draws it *in addition to* the left bitmap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RowFringeBitmaps {
    /// Bitmap in the row's left fringe.
    pub left: Option<FringeBitmapIndex>,
    /// Bitmap in the row's right fringe.
    pub right: Option<FringeBitmapIndex>,
    /// Overlay arrow, drawn in the left fringe beside `left`.
    pub overlay_arrow: RowOverlayArrowBitmap,
}

/// Registry index of a fringe bitmap, as handed out by `define-fringe-bitmap`
/// and stored in a bitmap symbol's `fringe` property.
///
/// GNU uses a bare `int` with `0` meaning `NO_FRINGE_BITMAP`; the absent case
/// is `Option`/`RowOverlayArrowBitmap::Absent` here, so every value of this
/// type names a bitmap that really is registered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FringeBitmapIndex(pub u16);

/// The overlay-arrow fringe slot of a display row.
///
/// GNU packs three states into the signed `struct glyph_row::overlay_arrow_bitmap`
/// and `Ffringe_bitmaps_at_pos` decodes them as `0 => nil`, `< 0 => t`,
/// `> 0 => the bitmap's symbol` (src/fringe.c). Naming the three states makes
/// that decode an exhaustive match instead of a sign test.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowOverlayArrowBitmap {
    /// No overlay arrow on this row (GNU `NO_FRINGE_BITMAP`).
    #[default]
    Absent,
    /// An overlay arrow is present but its bitmap was never resolved to a
    /// registry index (GNU's negative encoding, reported as `t`).
    Unresolved,
    /// An overlay arrow drawn with this bitmap.
    Bitmap(FringeBitmapIndex),
}

/// Evaluator-owned half of GNU's `(glyph->object, glyph->charpos)` pair.
///
/// The renderer-safe presentation carries the string identity and character
/// index. The string object stays in the window snapshot so input can join the
/// two halves without re-evaluating a mode/tab/header-line format. Snapshots
/// are shared with render and input threads and retained by the layout engine
/// across frames, so the object travels as a [`SharedRoot`]: its own lease
/// keeps it alive in every copy, and only the evaluator materializes it.
///
/// [`SharedRoot`]: neovm_value::tagged::transport::SharedRoot
#[derive(Clone, Debug)]
pub struct PresentedWindowChromeString {
    pub(crate) area: PresentedWindowChromeArea,
    pub(crate) string_id: neomacs_display_protocol::glyph_matrix::GlyphStringId,
    pub(crate) object: neovm_value::tagged::transport::SharedRoot,
    /// Where the row shows the string, from left to right.
    pub(crate) glyphs: Arc<[ChromeStringGlyph]>,
}

/// One glyph that a chrome row draws for a string: the part of GNU's `struct
/// glyph` that `mode_line_string` (src/dispnew.c) reads.
///
/// A glyph belongs to its [`PresentedWindowChromeString`], so it cannot name a
/// string the snapshot does not hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChromeStringGlyph {
    /// Index of the glyph in the row.
    pub col: i64,
    /// Left edge relative to the window, in pixels.
    pub x: i64,
    pub width: i64,
    /// Index of the glyph's character in the string.
    pub charpos: u32,
}

impl ChromeStringGlyph {
    const fn contains(self, x: i64) -> bool {
        self.x <= x && x < self.x + self.width
    }
}

/// Immutable rooted chrome sources shared across redisplay snapshots.
///
/// Cloning shares one allocation and its existing heap-identified root leases.
/// The empty collection has no allocation, and no mutable slice is exposed.
/// Formatting builds an owned vector; publication freezes it after root
/// coalescing, while unchanged windows retain this collection directly.
#[repr(transparent)]
#[derive(Clone, Debug, Default)]
pub struct PresentedWindowChromeStrings(pub(crate) Option<Arc<[PresentedWindowChromeString]>>);

/// One visible glyph or embedded-newline terminator produced by a `'display`
/// string replacement, pairing its display-point coordinate with the owning
/// Lisp string index and 0-based character index (GNU `buffer_posn_from_coords`
/// `src/dispnew.c:6350-6353`, `make_lispy_position` `src/keyboard.c:6011-6057`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresentedDisplayStringGlyph {
    pub row: i64,
    pub x: i64,
    pub col: i64,
    pub buffer_pos: LispCharPos1,
    pub string_index: u32,
    pub charpos: u32,
}

/// The Lisp string behind one string source of a row's margins.
///
/// The row's own glyphs say where the margin shows the string and which
/// character each of them is, as GNU's `marginal_area_string`
/// (src/dispnew.c) reads them. This adds the object, so nothing has to follow
/// a margin glyph that moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresentedMarginString {
    pub row: i64,
    pub source: neomacs_display_protocol::glyph_matrix::GlyphStringSourceId,
    pub string_index: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct PresentedWindowDisplayStringsInner {
    pub(crate) strings: Box<[neovm_value::tagged::transport::SharedRoot]>,
    pub(crate) glyphs: Box<[PresentedDisplayStringGlyph]>,
    /// Sorted by row and source.
    pub(crate) margins: Box<[PresentedMarginString]>,
}

/// Immutable rooted `'display` string objects and sparse glyph-to-string
/// coordinates shared across redisplay snapshots.
///
/// The empty collection allocates nothing (`None`). Cloning shares one `Arc`
/// and its existing root leases, matching [`PresentedWindowChromeStrings`].
#[repr(transparent)]
#[derive(Clone, Debug, Default)]
pub struct PresentedWindowDisplayStrings(
    pub(crate) Option<Arc<PresentedWindowDisplayStringsInner>>,
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayPointRowsMode {
    Off,
    On,
    Verify,
}

/// Process-wide numeric policy published by OnceLock; readers share no cursor or Lisp state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub enum PointRowIterMode {
    Off,
    On,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PointCellRole {
    Glyph,
    OverlaidMarker,
    InsertionBoundary,
    SyntheticBoundary,
    OverlayString,
    /// Source queries only; no physical hit or goal-column stop.
    QueryAnchor,
}

/// The usual glyph/insertion slot: exactly sixteen bytes, with checked bounds.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PointCell {
    pub(crate) position_delta: u32,
    pub(crate) x: i32,
    pub(crate) col: u16,
    pub(crate) width: u16,
    pub(crate) height: u16,
    pub(crate) y_offset: i8,
    pub(crate) role: PointCellRole,
}

#[derive(Clone)]
pub(crate) enum Cells {
    Compact(Arc<[PointCell]>),
    Wide(Arc<[DisplayPointSnapshot]>),
}

#[derive(Clone)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub enum PointOrder {
    /// Emission order already satisfies the exact stable index key. This proof
    /// belongs to immutable row data and needs no allocated permutation.
    Identity {
        len: usize,
    },
    Compact(Arc<[u32]>),
    Wide(Arc<[usize]>),
}

pub(crate) struct PointRowData {
    pub(crate) cells: Cells,
    pub(crate) source_order: PointOrder,
    pub(crate) x_order: PointOrder,
    pub(crate) original_y: i64,
    pub(crate) original_base: i64,
    pub(crate) source_min: i64,
    pub(crate) source_max: i64,
    pub(crate) y_min: i64,
    pub(crate) y_max: i64,
    pub(crate) max_height: i64,
    pub(crate) min_x: Option<i64>,
    pub(crate) max_x: Option<i64>,
}

/// Placement changes clone this descriptor and share its immutable cell arrays.
#[derive(Clone)]
pub struct DisplayPointRow {
    pub(crate) row: i64,
    pub(crate) y: i64,
    pub(crate) buffer_base: i64,
    pub(crate) data: Arc<PointRowData>,
}

pub struct DisplayPointRowIter<'a> {
    pub(crate) row: &'a DisplayPointRow,
    pub(crate) order: &'a PointOrder,
    pub(crate) front: usize,
    pub(crate) back: usize,
}

/// Per-window row index. Clone copies only descriptors, never the point arrays.
#[derive(Clone, Default)]
pub struct DisplayPointRows {
    /// Sorted by visual row, with at most one descriptor per row.
    pub rows: Vec<DisplayPointRow>,
}

// --- E5-FM-3a presentation geometry (stage-4 W2/E5) ---

/// A logical-pixel coordinate or extent.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, PartialOrd)]
pub struct LogicalPx(pub f32);

/// A stored character-column coordinate, distinct from pixels.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Column(pub(crate) i64);

/// A stored character-line coordinate, distinct from pixels.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Line(pub(crate) i64);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FrameLogicalSpace;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WindowLocalSpace;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WindowBodySpace;

/// A logical-pixel point whose coordinate space is part of its type.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PixelPoint<Space> {
    pub x: LogicalPx,
    pub y: LogicalPx,
    pub space: PhantomData<Space>,
}

/// A finite, nonnegative-extent logical-pixel rectangle.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PixelRect<Space> {
    pub origin: PixelPoint<Space>,
    pub width: LogicalPx,
    pub height: LogicalPx,
}

/// Independent stored cell-grid origin for one window.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CellOrigin {
    pub(crate) column: Column,
    pub(crate) line: Line,
}

/// One immutable, presentation-owned publication of all evaluator window geometry.
#[derive(Clone, Debug, PartialEq)]
pub struct PresentationGeometry {
    pub presentation: PresentationId,
    pub frame: PresentationFrame,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PresentationFrame {
    pub id: FrameId,
    pub(crate) placement: neomacs_display_protocol::PresentedFramePlacement,
    pub(crate) windows: HashMap<WindowId, PresentationWindow>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PresentationWindow {
    pub(crate) id: WindowId,
    pub cell_origin: CellOrigin,
    pub outer: PixelRect<FrameLogicalSpace>,
    pub regions: Option<WindowRegions>,
    pub positions: PresentationPositions,
    pub cursor: Option<PresentationCursor>,
}

impl PresentationWindow {
    /// Test-support: this presentation window's window id (read).
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn id(&self) -> WindowId {
        self.id
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowRegions {
    pub outer: PixelRect<FrameLogicalSpace>,
    pub text_body: PixelRect<FrameLogicalSpace>,
    pub(crate) left_margin_columns: i64,
    pub(crate) right_margin_columns: i64,
    pub left_margin: Option<PixelRect<FrameLogicalSpace>>,
    pub right_margin: Option<PixelRect<FrameLogicalSpace>>,
    pub left_fringe: Option<PixelRect<FrameLogicalSpace>>,
    pub right_fringe: Option<PixelRect<FrameLogicalSpace>>,
    pub left_scroll_bar: Option<PixelRect<FrameLogicalSpace>>,
    pub right_scroll_bar: Option<PixelRect<FrameLogicalSpace>>,
    pub horizontal_scroll_bar: Option<PixelRect<FrameLogicalSpace>>,
    pub tab_line: Option<PixelRect<FrameLogicalSpace>>,
    pub header_line: Option<PixelRect<FrameLogicalSpace>>,
    pub mode_line: Option<PixelRect<FrameLogicalSpace>>,
    pub right_divider: Option<PixelRect<FrameLogicalSpace>>,
    pub bottom_divider: Option<PixelRect<FrameLogicalSpace>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct PresentationPosition {
    pub role: DisplayPointRole,
    pub buffer_pos: LispCharPos1,
    pub x: i64,
    pub body_y: i64,
    pub width: i64,
    pub height: i64,
    /// The line owns coordinate hits even below a shorter glyph. Keep this
    /// separate from glyph height, which position/cursor queries still need.
    pub row_height: i64,
    pub body_row: i64,
    pub col: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct PresentationCursor {
    pub x: i64,
    pub body_y: i64,
    pub width: i64,
    pub height: i64,
}

/// Result of resolving a buffer position against one immutable presentation.
///
/// GNU redisplay can advance past text hidden by invisibility or a replacing
/// `display` property.  Keep that compatibility case distinct from an exact
/// glyph match so the row-boundary rule cannot be lost in a generic fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum PresentedBufferPositionMatch<'a> {
    Exact(&'a PresentationPosition),
    HiddenOnRow { next: &'a PresentationPosition },
    NotVisible,
}

/// Owned numeric positions or a shared immutable source. Clones may be read
/// concurrently; deferred clones share a OnceLock-published complete vector.
/// Neither representation stores Lisp values, evaluator state, or live windows.
#[derive(Clone)]
#[doc(hidden)]
pub enum PresentationPositions {
    Eager(Vec<PresentationPosition>),
    Deferred(Arc<DeferredPositions>),
}

/// Immutable numeric descriptors and maps with one thread-safe vector cache.
/// Concurrent readers publish once; no Lisp state or snapshot object is retained.
pub struct DeferredPositions {
    pub(crate) rows: DisplayPointRows,
    pub(crate) body_rows: HashMap<i64, PresentedBodyRowSnapshot>,
    pub(crate) row_heights: HashMap<i64, i64>,
    pub(crate) positions: OnceLock<Vec<PresentationPosition>>,
}

// --- E5-FM-3a part geometry records (stage-4 W2/E5) ---

/// One of GNU's `enum window_part` values (src/dispextern.h:216-232).
///
/// `ON_NOTHING` is deliberately absent. GNU uses it as the "no" answer of
/// `coordinates_in_window`, and every caller compares against it before using
/// the value; here that answer is `None`, so every value of this type names a
/// region that really exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WindowPart {
    Text,
    ModeLine,
    VerticalBorder,
    HeaderLine,
    TabLine,
    LeftFringe,
    RightFringe,
    LeftMargin,
    RightMargin,
    VerticalScrollBar,
    HorizontalScrollBar,
    RightDivider,
    BottomDivider,
}

/// The three window-chrome lines, which GNU answers through `mode_line_string`
/// (src/dispnew.c:6444-6519) instead of `buffer_posn_from_coords`.
///
/// They are a type of their own because they are the only parts for which GNU
/// sets `textpos = -1` (src/keyboard.c:5900), which is what makes a chrome
/// posn's `posn-point` nil.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WindowChromeLine {
    TabLine,
    HeaderLine,
    ModeLine,
}

/// Everything a posn's AREA slot can name.
///
/// GNU fills it from two different places: `make_lispy_position`'s window
/// branch, which is [`WindowPart`], and its frame-bar special cases, which
/// replace the window with the frame entirely (src/keyboard.c:5799-5843 for
/// the GUI tab/tool bar windows, :5844-5852 for the terminal tab bar). Naming
/// both in one type is what keeps the area strings in a single table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PosnArea {
    Window(WindowPart),
    MenuBar,
    ToolBar,
    TabBar,
}

/// A coordinate a part classification has placed in a window's text area.
///
/// There is no public constructor: [`WindowPartGeometry::resolve`] is the only
/// thing that makes one, and it makes one for exactly the parts GNU lets reach
/// `buffer_posn_from_coords`. The row lookup that answers a buffer position
/// accepts nothing else, so "look the position up first and classify later" --
/// the shape ledger 205 left behind -- is not expressible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextAreaCoordinate {
    pub(crate) text_area_x: i64,
    pub(crate) window_y: i64,
    pub(crate) text_area_y: i64,
}

/// Pixels from a window's outer corner: where a chrome line, divider, scroll
/// bar, margin or fringe posn reports its X.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowPx(i64);

/// Pixels from a window's text body corner: where a text posn reports both
/// coordinates, and a margin or fringe posn reports its Y.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextAreaPx(i64);

/// Pixels from the frame's corner: the space of popup placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FramePx(i64);

macro_rules! posn_pixel {
    ($($name:ident),* $(,)?) => {$(
        impl $name {
            /// The integer this space counts. Every pixel space is an integer
            /// count of its own origin; the type is what keeps two spaces
            /// from being added together by accident.
            pub const fn get(self) -> i64 {
                self.0
            }
        }
    )*};
}

posn_pixel!(WindowPx, TextAreaPx, FramePx);

macro_rules! lisp_payload {
    ($($name:ident),* $(,)?) => {$(
        impl $name {
            /// Wrap an integer a Lisp posn cell already carries in this space.
            /// The decoder has established the space from the event's shape;
            /// this is the one place a raw integer becomes a typed pixel.
            pub const fn from_lisp_payload(value: i64) -> Self {
                Self(value)
            }
        }
    )*};
}

lisp_payload!(WindowPx, TextAreaPx);

impl FramePx {
    /// The one way a number in a publication's own units becomes a frame
    /// pixel: round to the nearest whole pixel, half away from zero.
    pub fn round(value: f32) -> Self {
        Self(if value.is_finite() {
            value.round() as i64
        } else {
            0
        })
    }

    /// This frame pixel as a count from a window's outer corner. The posn
    /// producer ([`WindowPart::posn_coordinate`]) is the only caller: a
    /// consumer cannot turn a frame pixel into a window pixel without the
    /// producer's rounding.
    pub(crate) const fn from_window(self) -> WindowPx {
        WindowPx(self.0)
    }

    /// This frame pixel as a count from a window's text body corner. As with
    /// [`Self::from_window`], the posn producer is the only caller.
    pub(crate) const fn from_text_body(self) -> TextAreaPx {
        TextAreaPx(self.0)
    }
}

/// The payload of a window posn, in the space GNU's `make_lispy_position`
/// wrote it (src/keyboard.c:5878-5975). A bare pair cannot say which space it
/// is in, which is how a window-relative posn once reached a popup as a frame
/// coordinate (GH #986).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PosnCoordinate {
    /// POSN_POSN is a buffer position: the click was in the text area.
    TextBody { x: TextAreaPx, y: TextAreaPx },
    /// POSN_POSN names a margin or a fringe. GNU reports these from the
    /// window's left edge but the text body's top (src/keyboard.c:5918-5959).
    MarginOrFringe { x: WindowPx, y: TextAreaPx },
    /// POSN_POSN names a mode, tab or header line, a divider or a scroll bar.
    Window { x: WindowPx, y: WindowPx },
}

/// The two frame-space corners a window's posn payloads count from, kept in
/// the publication's own units.
///
/// A publication may place a window at a fractional logical pixel (a
/// fractional scale). Both directions of a posn compose in those units and
/// round once, at the end: [`WindowPart::posn_coordinate`] rounds the
/// difference `click - corner`, and [`PosnCoordinate::in_frame`] rounds the
/// sum `payload + corner`. Rounding the two terms separately can move a
/// payload by a pixel (20.4 - 10.5 is 10; 20 - 11 is 9).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PosnOrigins {
    /// `WINDOW_LEFT_EDGE_X` / `WINDOW_TOP_EDGE_Y`.
    outer: (f32, f32),
    /// `window_box_left (w, TEXT_AREA)`, and `WINDOW_TOP_EDGE_Y` below the
    /// tab and header lines.
    text_body: (f32, f32),
}

impl PosnOrigins {
    /// The corners of a window exactly as a publication wrote them.
    pub fn from_points(
        outer: PixelPoint<FrameLogicalSpace>,
        text_body: PixelPoint<FrameLogicalSpace>,
    ) -> Self {
        Self {
            outer: (outer.x.get(), outer.y.get()),
            text_body: (text_body.x.get(), text_body.y.get()),
        }
    }

    /// The corners of a window whose layout is integral, as `struct window`
    /// holds them.
    pub const fn from_integral(outer: (i64, i64), text_body: (i64, i64)) -> Self {
        Self {
            outer: (outer.0 as f32, outer.1 as f32),
            text_body: (text_body.0 as f32, text_body.1 as f32),
        }
    }

    /// The corners of a window as a publication published it.
    pub fn from_regions(regions: &WindowRegions) -> Self {
        Self::from_points(regions.outer.origin, regions.text_body.origin)
    }

    /// The outer corner in the publication's own units.
    pub const fn outer(&self) -> (f32, f32) {
        self.outer
    }

    /// The text body corner in the publication's own units.
    pub const fn text_body(&self) -> (f32, f32) {
        self.text_body
    }

    /// The text body corner rounded to whole frame pixels.
    pub fn rounded_text_body(&self) -> (FramePx, FramePx) {
        (
            FramePx::round(self.text_body.0),
            FramePx::round(self.text_body.1),
        )
    }
}

impl PosnCoordinate {
    /// Raw `(X, Y)` payload written into a Lisp posn cell.
    pub const fn xy(self) -> (i64, i64) {
        match self {
            Self::TextBody { x, y } => (x.get(), y.get()),
            Self::MarginOrFringe { x, y } => (x.get(), y.get()),
            Self::Window { x, y } => (x.get(), y.get()),
        }
    }

    /// GNU `x_popup_menu_1` (src/menu.c:1239-1268): a text-area posn adds the
    /// text body's corner, every other window posn the window's own, and it
    /// adds one corner to both coordinates alike. This is the one conversion
    /// from a posn payload to frame pixels. The sum is rounded once, as the
    /// difference that produced the payload was.
    pub fn in_frame(self, origins: PosnOrigins) -> (FramePx, FramePx) {
        let (x, y) = self.xy();
        let corner = match self {
            // GNU's test is FIXNUMP (POSN_POSN) (src/menu.c:1252).
            Self::TextBody { .. } => origins.text_body,
            // GNU does not tell a margin or fringe payload from a chrome one
            // (src/menu.c:1256-1259). A margin or fringe payload counts its Y
            // from the text body's top, so its menu rises by the tab and
            // header lines above the click. Measured on the linux-gtk3
            // oracle: 34 px for a 17 px tab line over a 17 px header line.
            Self::MarginOrFringe { .. } | Self::Window { .. } => origins.outer,
        };
        (
            FramePx::round(x as f32 + corner.0),
            FramePx::round(y as f32 + corner.1),
        )
    }
}

/// A window and a posn payload in one of its pixel spaces: what an event's
/// posn and `((X Y) WINDOW)` both decode to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PosnAnchor {
    window: WindowId,
    coordinate: PosnCoordinate,
}

impl PosnAnchor {
    pub const fn new(window: WindowId, coordinate: PosnCoordinate) -> Self {
        Self { window, coordinate }
    }

    pub const fn window(self) -> WindowId {
        self.window
    }

    pub const fn coordinate(self) -> PosnCoordinate {
        self.coordinate
    }
}

/// What `make_lispy_position` does with a coordinate once it is classified.
///
/// The two arms are GNU's own and they are exclusive there: the chrome branch
/// sets `textpos = -1` (src/keyboard.c:5900) so the `if (!textpos)` block that
/// runs `buffer_posn_from_coords` (src/keyboard.c:5975) is skipped, and every
/// other part leaves `textpos` at 0 so it runs. Only [`Self::Buffer`] carries
/// a [`TextAreaCoordinate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowCoordinate {
    /// A tab, header or mode line. `window_x`/`window_y` are GNU's `wx`/`wy`,
    /// which for this branch are both the posn's reported coordinates and the
    /// input to `mode_line_string` (src/keyboard.c:5890-5905).
    ChromeLine {
        line: WindowChromeLine,
        window_x: i64,
        window_y: i64,
    },
    /// Everything else. The part still names the AREA (nil for `Text`), and the
    /// buffer position is looked up at `at`.
    Buffer {
        part: WindowPart,
        window_x: i64,
        window_y: i64,
        at: TextAreaCoordinate,
    },
}

/// The window geometry `coordinates_in_window` reads (src/window.c:1348-1489),
/// in the frame's pixel units and relative to the frame's origin.
///
/// GNU asks two separate questions about each chrome line and so does this:
/// whether the window HAS one at all (`window_wants_mode_line`,
/// src/window.c:6021-6060 -- a question about the window, its parameters and
/// its buffer's `mode-line-format`) and how TALL it is
/// (`CURRENT_MODE_LINE_HEIGHT`, src/dispextern.h:1563-1570 -- the last
/// redisplay's answer, or an estimate when there is none). This port publishes
/// one number per line, so the two collapse into "height > 0"; ledger 205's
/// residual 4 is that collapse seen from the other side, and it is why a
/// window whose `mode-line-format` was set to nil without a redisplay still
/// reports a mode line here.
///
/// Scroll bars, window dividers and fringes exist on window-system frames only;
/// [`WindowTrim`] keeps their extents together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowPartGeometry {
    /// `WINDOW_LEFT_EDGE_X` / `WINDOW_RIGHT_EDGE_X`.
    pub left_x: i64,
    pub right_x: i64,
    /// `WINDOW_TOP_EDGE_Y` / `WINDOW_BOTTOM_EDGE_Y`.
    pub top_y: i64,
    pub bottom_y: i64,
    /// `CURRENT_TAB_LINE_HEIGHT` and friends, zero when the line is absent.
    pub tab_line_height: i64,
    pub header_line_height: i64,
    pub mode_line_height: i64,
    /// `window_box_left_offset (w, TEXT_AREA)`: fringes, margins and any
    /// left-hand scroll bar between the window's left edge and its text.
    pub text_area_left_offset: i64,
    /// `window_box_width (w, TEXT_AREA)`.
    pub text_area_width: i64,
    /// `window_box_width (w, LEFT_MARGIN_AREA)` / `RIGHT_MARGIN_AREA`.
    pub left_margin_width: i64,
    pub right_margin_width: i64,
    /// `FRAME_COLUMN_WIDTH`, the width of the draggable strip GNU calls
    /// `grabbable_width`.
    pub column_width: i64,
    /// Which sides of the window touch the edge of the frame's windows.
    pub sides: WindowSides,
    /// What the frame's kind lets a window put around its text.
    pub trim: WindowTrim,
}

/// `WINDOW_LEFTMOST_P` and `WINDOW_RIGHTMOST_P`: a side that touches the edge
/// has no neighbour to share a border or a divider with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowSides {
    pub leftmost: bool,
    pub rightmost: bool,
}

/// The parts of a window that depend on the kind of its frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowTrim {
    /// A terminal draws no scroll bar, divider or fringe.
    #[default]
    Terminal,
    Graphical(GraphicalWindowTrim),
}

/// Extents of a graphical window's scroll bars, dividers and fringes, in
/// pixels; zero for one it does not have.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GraphicalWindowTrim {
    pub left_scroll_bar: i64,
    pub right_scroll_bar: i64,
    pub horizontal_scroll_bar: i64,
    pub right_divider: i64,
    pub bottom_divider: i64,
    pub fringes: FringePlacement,
}

/// Which side of the display margins the fringes are on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FringePlacement {
    /// Between the margins and the text.
    #[default]
    InsideMargins,
    /// `WINDOW_HAS_FRINGES_OUTSIDE_MARGINS`, with the widths of the fringes.
    OutsideMargins { left: i64, right: i64 },
}

impl GraphicalWindowTrim {
    pub fn of_regions(regions: &PresentedWindowRegions) -> Self {
        let width = |rect: Option<TransportRect>| rect.map_or(0, |rect| rect.width.round() as i64);
        let height =
            |rect: Option<TransportRect>| rect.map_or(0, |rect| rect.height.round() as i64);
        Self {
            left_scroll_bar: width(regions.left_scroll_bar),
            right_scroll_bar: width(regions.right_scroll_bar),
            horizontal_scroll_bar: height(regions.horizontal_scroll_bar),
            right_divider: width(regions.right_divider),
            bottom_divider: height(regions.bottom_divider),
            fringes: FringePlacement::of_regions(regions),
        }
    }

    const fn has_vertical_scroll_bar(self) -> bool {
        self.left_scroll_bar > 0 || self.right_scroll_bar > 0
    }
}

impl FringePlacement {
    pub fn of_regions(regions: &PresentedWindowRegions) -> Self {
        let left_outside = regions
            .left_fringe
            .zip(regions.left_margin)
            .is_some_and(|(fringe, margin)| fringe.x < margin.x);
        let right_outside = regions
            .right_fringe
            .zip(regions.right_margin)
            .is_some_and(|(fringe, margin)| fringe.x > margin.x);
        if left_outside || right_outside {
            let width =
                |rect: Option<TransportRect>| rect.map_or(0, |rect| rect.width.round() as i64);
            Self::OutsideMargins {
                left: width(regions.left_fringe),
                right: width(regions.right_fringe),
            }
        } else {
            Self::InsideMargins
        }
    }
}

// --- E5-FM-3a tty posn records (stage-4 W2/E5) ---

/// Which existing numeric producer GNU's current rows presently admit.
/// Copy-only state may be read concurrently through immutable Frame publication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TtyCurrentMatrixAuthority {
    AcceptedLocal,
    FramePoolPartition,
    Undrawn,
}

/// GNU desired-matrix allocation facts, not source/display-body freshness.
/// Numeric values are initialized by the exclusive Frame mutator and immutable
/// to readers; no query advances this allocation observation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TtyMatrixAllocation {
    pub window: WindowId,
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
    pub left_margin_glyphs: i64,
    pub right_margin_glyphs: i64,
}

/// Same inline Option<Arc<_>> representation as the prior pool-only owner.
/// COW copies small numeric allocation/authority records and the pool Arc,
/// never the retained pool's row/cell vectors. All writes require &mut Frame.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct TtyPosnCurrentOwner {
    pub pool: Option<Arc<PosnFramePool>>,
    pub allocation: Vec<TtyMatrixAllocation>,
    pub dimensions: (i64, i64),
    pub authority: HashMap<WindowId, TtyCurrentMatrixAuthority>,
}

/// GNU `frame_resize_pixelwise` (`src/frame.c:7623`): whether frames resize
/// by whole canonical cells or by single pixels.  It sets the WM resize
/// increments (`src/gtkutil.c:2032-2033`, `src/xterm.c:30217-30218`) and
/// NS's live-resize snapping (`src/nsterm.m:8300`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ResizeGrid {
    /// nil: whole columns and lines.
    #[default]
    Characters,
    /// Non-nil: single pixels.
    Pixels,
}

/// What GNU `set_window_buffer` installs in a window that newly shows a
/// buffer (`src/window.c:4375-4381`): its point and old point at the
/// buffer's PT, its start at the buffer's `last_window_start`.
///
/// A window showing a buffer is built from this value, so frame creation
/// cannot leave a new window at position 1 while the buffer's point is
/// elsewhere; selecting that window would otherwise move the buffer's point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FreshWindowDisplay {
    buffer_id: BufferId,
    window_start: LispCharPos1,
    point: LispCharPos1,
}

impl FreshWindowDisplay {
    /// GNU's rule for BUFFER.  The start is `set_marker_restricted`: a
    /// saved `last_window_start` outside the accessible region (the buffer
    /// shrank or was narrowed since) is clamped into it.
    pub fn of_buffer(buffer: &neovm_edit::buffer::Buffer) -> Self {
        Self {
            buffer_id: buffer.id(),
            window_start: buffer.last_window_start().clamp(
                buffer.point_min_lisp_char_pos(),
                buffer.point_max_lisp_char_pos(),
            ),
            point: buffer.point_char_pos().to_lisp(),
        }
    }

    /// A buffer that has never been displayed and whose point is at its
    /// start, where GNU's rule gives position 1 for both: fixtures, and the
    /// bootstrap frames built before any buffer text exists.
    pub const fn at_buffer_start(buffer_id: BufferId) -> Self {
        Self {
            buffer_id,
            window_start: LispCharPos1::ONE,
            point: LispCharPos1::ONE,
        }
    }

    pub const fn buffer_id(self) -> BufferId {
        self.buffer_id
    }

    pub const fn window_start(self) -> LispCharPos1 {
        self.window_start
    }

    pub const fn point(self) -> LispCharPos1 {
        self.point
    }
}

// --- E5-FM-5a Window data accessors (stage-4 W2/E5) ---

impl Window {
    /// A new leaf window showing DISPLAY's buffer at GNU's fresh-display
    /// point and start.
    pub fn new_leaf_showing(id: WindowId, display: FreshWindowDisplay, bounds: Rect) -> Self {
        let mut window = Self::new_leaf(id, display.buffer_id, bounds);
        if let Window::Leaf {
            window_start,
            point,
            old_point,
            ..
        } = &mut window
        {
            *window_start = display.window_start;
            *point = display.point;
            *old_point = display.point;
        }
        window
    }

    /// GNU `set_window_buffer` on an existing leaf during frame creation:
    /// show DISPLAY's buffer at its fresh-display point and start.
    pub fn show_fresh(&mut self, display: FreshWindowDisplay) {
        self.set_buffer(display.buffer_id);
        if let Window::Leaf {
            window_start,
            point,
            old_point,
            ..
        } = self
        {
            *window_start = display.window_start;
            *point = display.point;
            *old_point = display.point;
        }
    }

    /// Create a new leaf window.
    pub fn new_leaf(id: WindowId, buffer_id: BufferId, bounds: Rect) -> Self {
        Window::Leaf {
            id,
            buffer_id,
            mode_line_base: None,
            // GNU gives a new window change_stamp 0 and a nil old_buffer, so the
            // next record can tell it did not exist before.
            old_buffer: None,
            change_stamp: None,
            bounds,
            window_start: LispCharPos1::ONE,
            position_markers: WindowPositionMarkerState::Detached,
            window_end: WindowEndState::Unrecorded,
            point: LispCharPos1::ONE,
            old_point: LispCharPos1::ONE,
            dedicated: Value::NIL,
            parameters: Vec::new(),
            parameters_generation: 0,
            history: WindowHistoryState::default(),
            fixed_height: 0,
            fixed_width: 0,
            hscroll: 0,
            min_hscroll: 0,
            suspend_auto_hscroll: false,
            vscroll: 0,
            preserve_vscroll_p: false,
            force_start: false,
            margins: WindowMargins::ZERO,
            display: WindowDisplayState::default(),
            // GNU `make_window` initializes all five of these together
            // (`src/window.c:4607-4611`) -- `normal_lines`/`normal_cols` to
            // 1.0 and the three pending-size slots to 0, explicitly because
            // `allocate_window` has already nil'd everything and these are the
            // slots "which should not be nil".  `new_pixel`/`new_total` are
            // `Option<i64>` here and read as 0 via `unwrap_or(0)`, but
            // `new_normal` is a raw `Value` and leaked that nil to
            // `window-new-normal`.
            new_pixel: None,
            new_total: None,
            cell_dimensions: WindowCellDimensions::default(),
            new_normal: Value::fixnum(0),
            normal_lines: Value::make_float(1.0),
            normal_cols: Value::make_float(1.0),
            // GNU `make_window` leaves top_line/left_col zero; the resize passes
            // assign them (root window gets `FRAME_TOP_MARGIN`).
            top_line: 0,
            left_col: 0,
        }
    }

    /// The ids of this window's children, in layout order; empty for a leaf.
    ///
    /// A window NAMES its children rather than owning them, so this answers
    /// only who they are.  To reach one, ask the [`WindowTree`] that holds
    /// them -- `tree.find(id)` -- which is also the only handle that can hand
    /// out a node at all.
    pub fn children(&self) -> &[WindowId] {
        match self {
            Window::Leaf { .. } => &[],
            Window::Internal { children, .. } => children,
        }
    }

    /// Character-line top edge. GNU `w->top_line` (`WINDOW_TOP_EDGE_LINE`).
    pub fn top_line(&self) -> i64 {
        match self {
            Window::Leaf { top_line, .. } | Window::Internal { top_line, .. } => *top_line,
        }
    }

    /// Set the character-line top edge. GNU assigns `w->top_line` in the resize
    /// passes / config restore.
    pub fn set_top_line(&mut self, value: i64) {
        match self {
            Window::Leaf { top_line, .. } | Window::Internal { top_line, .. } => *top_line = value,
        }
    }

    /// Character-column left edge. GNU `w->left_col` (`WINDOW_LEFT_EDGE_COL`).
    pub fn left_col(&self) -> i64 {
        match self {
            Window::Leaf { left_col, .. } | Window::Internal { left_col, .. } => *left_col,
        }
    }

    /// Set the character-column left edge. GNU `w->left_col`.
    pub fn set_left_col(&mut self, value: i64) {
        match self {
            Window::Leaf { left_col, .. } | Window::Internal { left_col, .. } => *left_col = value,
        }
    }

    /// Read the pending `new_pixel` slot. GNU `w->new_pixel`.
    pub fn new_pixel(&self) -> Option<i64> {
        match self {
            Window::Leaf { new_pixel, .. } | Window::Internal { new_pixel, .. } => *new_pixel,
        }
    }

    /// Write the pending `new_pixel` slot. GNU `wset_new_pixel`.
    pub fn set_new_pixel(&mut self, value: Option<i64>) {
        match self {
            Window::Leaf { new_pixel, .. } | Window::Internal { new_pixel, .. } => {
                *new_pixel = value;
            }
        }
    }

    /// Read the pending `new_total` slot. GNU `w->new_total`.
    pub fn new_total(&self) -> Option<i64> {
        match self {
            Window::Leaf { new_total, .. } | Window::Internal { new_total, .. } => *new_total,
        }
    }

    pub fn total_lines(&self, char_height: f32) -> i64 {
        match self {
            Self::Leaf {
                cell_dimensions,
                bounds,
                ..
            }
            | Self::Internal {
                cell_dimensions,
                bounds,
                ..
            } => cell_dimensions
                .lines
                .unwrap_or((bounds.height / char_height.max(1.0)) as i64),
        }
    }

    pub fn total_columns(&self, char_width: f32) -> i64 {
        match self {
            Self::Leaf {
                cell_dimensions,
                bounds,
                ..
            }
            | Self::Internal {
                cell_dimensions,
                bounds,
                ..
            } => cell_dimensions
                .columns
                .unwrap_or((bounds.width / char_width.max(1.0)) as i64),
        }
    }

    #[doc(hidden)]
    pub fn commit_cell_total(&mut self, horizontal: bool, total: i64) {
        match self {
            Self::Leaf {
                cell_dimensions, ..
            }
            | Self::Internal {
                cell_dimensions, ..
            } => {
                if horizontal {
                    cell_dimensions.columns = Some(total);
                } else {
                    cell_dimensions.lines = Some(total);
                }
            }
        }
    }

    /// Write the pending `new_total` slot. GNU `wset_new_total`.
    pub fn set_new_total(&mut self, value: Option<i64>) {
        match self {
            Window::Leaf { new_total, .. } | Window::Internal { new_total, .. } => {
                *new_total = value;
            }
        }
    }

    /// Read the pending `new_normal` Lisp slot. GNU `w->new_normal`.
    pub fn new_normal(&self) -> Value {
        match self {
            Window::Leaf { new_normal, .. } | Window::Internal { new_normal, .. } => *new_normal,
        }
    }

    /// Write the pending `new_normal` Lisp slot.
    pub fn set_new_normal(&mut self, value: Value) {
        match self {
            Window::Leaf { new_normal, .. } | Window::Internal { new_normal, .. } => {
                *new_normal = value;
            }
        }
    }

    /// Read the persistent `normal_lines` Lisp slot. GNU
    /// `w->normal_lines`.
    pub fn normal_lines(&self) -> Value {
        match self {
            Window::Leaf { normal_lines, .. } | Window::Internal { normal_lines, .. } => {
                *normal_lines
            }
        }
    }

    /// Write the persistent `normal_lines` Lisp slot. GNU
    /// `wset_normal_lines`.
    pub fn set_normal_lines(&mut self, value: Value) {
        match self {
            Window::Leaf { normal_lines, .. } | Window::Internal { normal_lines, .. } => {
                *normal_lines = value;
            }
        }
    }

    /// Read the persistent `normal_cols` Lisp slot. GNU
    /// `w->normal_cols`.
    pub fn normal_cols(&self) -> Value {
        match self {
            Window::Leaf { normal_cols, .. } | Window::Internal { normal_cols, .. } => *normal_cols,
        }
    }

    /// Write the persistent `normal_cols` Lisp slot. GNU
    /// `wset_normal_cols`.
    pub fn set_normal_cols(&mut self, value: Value) {
        match self {
            Window::Leaf { normal_cols, .. } | Window::Internal { normal_cols, .. } => {
                *normal_cols = value;
            }
        }
    }

    /// Record this leaf as width-fixed at COLS columns.  A value of 0 clears
    /// the fixed-width constraint.
    pub fn set_fixed_width_cols(&mut self, cols: usize) {
        if let Window::Leaf { fixed_width, .. } = self {
            *fixed_width = cols;
        }
    }

    /// Record this leaf as height-fixed at LINES rows.  A value of 0 clears
    /// the fixed-height constraint.
    pub fn set_fixed_height_lines(&mut self, lines: usize) {
        if let Window::Leaf { fixed_height, .. } = self {
            *fixed_height = lines;
        }
    }

    pub fn fixed_width_cols(&self) -> usize {
        match self {
            Window::Leaf { fixed_width, .. } => *fixed_width,
            Window::Internal { .. } => 0,
        }
    }

    pub fn fixed_height_lines(&self) -> usize {
        match self {
            Window::Leaf { fixed_height, .. } => *fixed_height,
            Window::Internal { .. } => 0,
        }
    }

    /// Set the window's point from a buffer position.
    /// GNU Emacs xdisp.c:20616 syncs w->pointm from buffer PT before redisplay.
    pub fn set_point(&mut self, pos: LispCharPos1) {
        if let Window::Leaf { point, .. } = self {
            *point = pos.max(LispCharPos1::ONE);
        }
    }

    /// Horizontal scroll offset in columns (`w->hscroll`). 0 for internal
    /// nodes.
    pub fn hscroll(&self) -> usize {
        match self {
            Window::Leaf { hscroll, .. } => *hscroll,
            Window::Internal { .. } => 0,
        }
    }

    /// Lower bound for automatic horizontal scrolling (`w->min_hscroll`).
    pub fn min_hscroll(&self) -> usize {
        match self {
            Window::Leaf { min_hscroll, .. } => *min_hscroll,
            Window::Internal { .. } => 0,
        }
    }

    /// Whether automatic horizontal scrolling is currently suspended
    /// (`w->suspend_auto_hscroll`).
    pub fn suspend_auto_hscroll(&self) -> bool {
        match self {
            Window::Leaf {
                suspend_auto_hscroll,
                ..
            } => *suspend_auto_hscroll,
            Window::Internal { .. } => false,
        }
    }

    /// Set the auto-hscroll suspend flag (`w->suspend_auto_hscroll`). No-op
    /// for internal nodes.
    pub fn set_suspend_auto_hscroll(&mut self, value: bool) {
        if let Window::Leaf {
            suspend_auto_hscroll,
            ..
        } = self
        {
            *suspend_auto_hscroll = value;
        }
    }

    pub fn redisplay_state(&self) -> Option<WindowRedisplayState> {
        match self {
            Window::Leaf {
                id,
                buffer_id,
                bounds,
                window_start,
                window_end,
                point,
                old_point,
                hscroll,
                vscroll,
                preserve_vscroll_p,
                ..
            } => Some(WindowRedisplayState {
                id: *id,
                buffer_id: *buffer_id,
                bounds: (
                    redisplay_f32_bits(bounds.x),
                    redisplay_f32_bits(bounds.y),
                    redisplay_f32_bits(bounds.width),
                    redisplay_f32_bits(bounds.height),
                ),
                window_start: *window_start,
                window_end: *window_end,
                point: *point,
                old_point: *old_point,
                hscroll: *hscroll,
                vscroll: *vscroll,
                preserve_vscroll_p: *preserve_vscroll_p,
            }),
            Window::Internal { .. } => None,
        }
    }

    /// Window ID.
    pub fn id(&self) -> WindowId {
        match self {
            Window::Leaf { id, .. } | Window::Internal { id, .. } => *id,
        }
    }

    /// Pixel bounds.
    pub fn bounds(&self) -> &Rect {
        match self {
            Window::Leaf { bounds, .. } | Window::Internal { bounds, .. } => bounds,
        }
    }

    /// Mutable reference to bounds.
    pub fn bounds_mut(&mut self) -> &mut Rect {
        match self {
            Window::Leaf {
                bounds,
                cell_dimensions,
                ..
            }
            | Window::Internal {
                bounds,
                cell_dimensions,
                ..
            } => {
                *cell_dimensions = WindowCellDimensions::default();
                bounds
            }
        }
    }

    /// Set bounds.
    pub fn set_bounds(&mut self, new_bounds: Rect) {
        match self {
            Window::Leaf {
                bounds,
                cell_dimensions,
                ..
            }
            | Window::Internal {
                bounds,
                cell_dimensions,
                ..
            } => {
                if bounds.width != new_bounds.width {
                    cell_dimensions.columns = None;
                }
                if bounds.height != new_bounds.height {
                    cell_dimensions.lines = None;
                }
                *bounds = new_bounds;
            }
        }
    }

    /// Whether this is a leaf window.
    pub fn is_leaf(&self) -> bool {
        matches!(self, Window::Leaf { .. })
    }

    /// Return this leaf window's display state.
    pub fn display(&self) -> Option<&WindowDisplayState> {
        match self {
            Window::Leaf { display, .. } => Some(display),
            Window::Internal { .. } => None,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn redisplay_output(&self) -> Option<&WindowRedisplayOutput> {
        self.display()?.redisplay_output()
    }

    /// Accept every query-visible fact produced by one redisplay generation.
    ///
    /// Synchronous layout queries deliberately do not use this path: they may
    /// refresh `window-end`, but cannot masquerade as a presented redisplay.
    #[doc(hidden)]
    pub fn accept_redisplay_output(&mut self, output: WindowRedisplayOutput) {
        if let Self::Leaf {
            window_end,
            display,
            ..
        } = self
        {
            *window_end = WindowEndState::Current(output.window_end());
            display.redisplay_output = Some(output);
        }
    }

    /// GNU text hover requires a valid end and source ticks, independently of
    /// clip/prevent-optimization flags (xdisp.c:37105-37112). Unstamped legacy
    /// fixtures retain their existing caller admission; dead owners refuse.
    pub fn gnu_text_hover_is_current(&self, buffers: &BufferManager) -> Option<bool> {
        let accuracy = self.display()?.redisplay_output()?.gnu_accuracy?;
        let Some(buffer) = self.buffer_id().and_then(|id| buffers.get(id)) else {
            return Some(false);
        };
        Some(
            self.window_end_valid() == Some(true)
                && accuracy.source_is_current_for(
                    buffer.id(),
                    buffer.modified_tick(),
                    buffer.overlay_modified_tick(),
                ),
        )
    }

    /// Stamp only the output committed by this exact completed presentation.
    /// Queries, geometry-only publications and older output cannot gain it.
    #[doc(hidden)]
    pub fn set_gnu_redisplay_accuracy(
        &mut self,
        generation: PresentationId,
        accuracy: GnuWindowAccuracy,
    ) -> bool {
        let Some(buffer_id) = self.buffer_id() else {
            return false;
        };
        if buffer_id != accuracy.buffer_id {
            return false;
        }
        let Some(output) = self
            .display_mut()
            .and_then(|display| display.redisplay_output.as_mut())
        else {
            return false;
        };
        if output.generation != generation {
            return false;
        }
        output.gnu_accuracy = Some(accuracy);
        true
    }

    /// Return a mutable reference to this leaf window's display state.
    pub fn display_mut(&mut self) -> Option<&mut WindowDisplayState> {
        match self {
            Window::Leaf { display, .. } => Some(display),
            Window::Internal { .. } => None,
        }
    }

    /// Return this window's Lisp-visible parameter alist.
    pub fn parameters(&self) -> &WindowParameters {
        match self {
            Window::Leaf { parameters, .. } | Window::Internal { parameters, .. } => parameters,
        }
    }

    pub const fn parameters_generation(&self) -> u64 {
        match self {
            Window::Leaf {
                parameters_generation,
                ..
            }
            | Window::Internal {
                parameters_generation,
                ..
            } => *parameters_generation,
        }
    }

    /// Return this live window's history state.
    pub fn history(&self) -> Option<&WindowHistoryState> {
        match self {
            Window::Leaf { history, .. } => Some(history),
            Window::Internal { .. } => None,
        }
    }

    /// Return a mutable reference to this live window's history state.
    pub fn history_mut(&mut self) -> Option<&mut WindowHistoryState> {
        match self {
            Window::Leaf { history, .. } => Some(history),
            Window::Internal { .. } => None,
        }
    }

    /// Get the combination limit for an internal window.
    pub fn combination_limit(&self) -> Option<bool> {
        match self {
            Window::Internal {
                combination_limit, ..
            } => Some(*combination_limit),
            Window::Leaf { .. } => None,
        }
    }

    /// Set the combination limit for an internal window.
    pub fn set_combination_limit(&mut self, limit: bool) {
        if let Window::Internal {
            combination_limit, ..
        } = self
        {
            *combination_limit = limit;
        }
    }

    /// Start position of this window (leaf only).
    pub fn window_start(&self) -> Option<LispCharPos1> {
        match self {
            Window::Leaf { window_start, .. } => Some(*window_start),
            Window::Internal { .. } => None,
        }
    }

    /// Buffer displayed in this window (leaf only).
    /// This window's window-change epoch, or `None` when it has never been
    /// recorded -- GNU's `w->change_stamp == 0`, which marks a window created
    /// since the last run of the window change functions.
    ///
    /// Internal windows are never stamped: GNU's
    /// `window_change_record_windows` recurses past them and records only
    /// live leaves (`src/window.c`).
    pub fn old_buffer(&self) -> Option<BufferId> {
        match self {
            Window::Leaf { old_buffer, .. } => *old_buffer,
            Window::Internal { .. } => None,
        }
    }

    /// Record the buffer and epoch, as `window_change_record_windows` does.
    pub fn record_change_epoch(&mut self, stamp: ChangeStamp) {
        if let Window::Leaf {
            buffer_id,
            old_buffer,
            change_stamp,
            ..
        } = self
        {
            *old_buffer = Some(*buffer_id);
            *change_stamp = Some(stamp);
        }
    }

    pub fn change_stamp(&self) -> Option<ChangeStamp> {
        match self {
            Window::Leaf { change_stamp, .. } => *change_stamp,
            Window::Internal { .. } => None,
        }
    }

    pub fn buffer_id(&self) -> Option<BufferId> {
        match self {
            Window::Leaf { buffer_id, .. } => Some(*buffer_id),
            Window::Internal { .. } => None,
        }
    }

    #[doc(hidden)]
    pub fn mode_line_base(&self) -> Option<ModeLineBase> {
        match self {
            Self::Leaf { mode_line_base, .. } => *mode_line_base,
            Self::Internal { .. } => None,
        }
    }

    #[doc(hidden)]
    pub fn set_mode_line_base(&mut self, value: Option<ModeLineBase>) {
        if let Self::Leaf { mode_line_base, .. } = self {
            *mode_line_base = value;
        }
    }

    /// Invalidate GNU's numeric base when replacing a displayed buffer without
    /// resetting the other window fields (temporary echo/startup transitions).
    pub fn reset_mode_line_base(&mut self) {
        self.set_mode_line_base(None);
    }

    /// Set the buffer displayed in this window (leaf only).
    pub fn set_buffer(&mut self, new_id: BufferId) {
        if let Window::Leaf {
            buffer_id,
            window_start,
            position_markers,
            window_end,
            point,
            min_hscroll,
            suspend_auto_hscroll,
            mode_line_base,
            ..
        } = self
        {
            // GNU wset_buffer invalidates base_line_pos even for a numeric
            // identity round trip; do not preserve pre-switch history.
            *mode_line_base = None;
            *buffer_id = new_id;
            *window_start = LispCharPos1::ONE;
            *position_markers = WindowPositionMarkerState::Detached;
            *window_end = WindowEndState::Unrecorded;
            *point = LispCharPos1::ONE;
            // GNU resets the auto-hscroll lower bound and the suspend flag on
            // every buffer switch (`unshow_buffer`, src/window.c:4368). The
            // `hscroll` reset itself is handled by the caller's normal
            // window-start/point reinitialization path.
            *min_hscroll = 0;
            *suspend_auto_hscroll = false;
        }
    }

    /// Stored Lisp-visible `window-end` for this leaf window.
    pub fn window_end_charpos(&self, buffer_z: LispCharPos1) -> Option<LispCharPos1> {
        match self {
            Window::Leaf { window_end, .. } => Some(window_end.charpos_from_z(buffer_z)),
            Window::Internal { .. } => None,
        }
    }

    /// Stored byte-position `window-end` for this leaf window.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn window_end_bytepos(&self, buffer_z_byte: EmacsBytePos) -> Option<EmacsBytePos> {
        match self {
            Window::Leaf { window_end, .. } => Some(window_end.bytepos_from_z(buffer_z_byte)),
            Window::Internal { .. } => None,
        }
    }

    /// Typed presentation lifecycle for this leaf window.
    pub fn window_end_state(&self) -> Option<WindowEndState> {
        match self {
            Window::Leaf { window_end, .. } => Some(*window_end),
            Window::Internal { .. } => None,
        }
    }

    /// Whether the stored window-end came from a completed redisplay.
    pub fn window_end_valid(&self) -> Option<bool> {
        self.window_end_state().map(WindowEndState::is_current)
    }

    /// Mark the last complete window-end record stale without discarding it.
    ///
    /// GNU keeps the offsets available for `window-end` with `UPDATE=nil`
    /// after invalidation, while `UPDATE=t` must recompute.
    pub fn invalidate_window_end(&mut self) {
        if let Window::Leaf { window_end, .. } = self {
            window_end.invalidate();
        }
    }

    /// Publish the last redisplay's window-end state for this leaf window.
    pub fn set_window_end_from_positions(
        &mut self,
        buffer_z_char: LispCharPos1,
        buffer_z_byte: EmacsBytePos,
        end_charpos: LispCharPos1,
        end_bytepos: EmacsBytePos,
        vpos: usize,
    ) {
        self.set_window_end_record(WindowEndRecord::from_positions(
            buffer_z_char,
            buffer_z_byte,
            end_charpos,
            end_bytepos,
            MatrixRow0::new(vpos),
        ));
    }

    /// Publish a complete char/byte/row record without reopening its tuple.
    pub fn set_window_end_record(&mut self, record: WindowEndRecord) {
        if let Window::Leaf { window_end, .. } = self {
            *window_end = WindowEndState::Current(record);
        }
    }

    #[doc(hidden)]
    pub fn restore_window_end_state(&mut self, state: WindowEndState) {
        if let Window::Leaf { window_end, .. } = self {
            *window_end = state;
        }
    }

    /// Replace a displayed buffer id in all leaf windows under this node.
    ///
    /// This is used when a buffer is killed; any window still attached to the
    /// dead buffer is moved back to a replacement buffer (typically `*scratch*`).
    pub fn replace_buffer_id(&mut self, old_id: BufferId, new_id: BufferId) {
        if let Window::Leaf { buffer_id, .. } = self
            && *buffer_id == old_id
        {
            self.set_buffer(new_id);
        }
    }

    /// Invalidate redisplay-derived window-end state for this window.
    pub fn invalidate_display_state(&mut self) {
        let Window::Leaf {
            window_end,
            display,
            ..
        } = self
        else {
            return;
        };
        window_end.invalidate();
        display.clear_physical_cursor_state();
    }

    /// Drop only horizontal scroll derived from the previous geometry.
    ///
    /// GNU distinguishes auto-hscroll state from an explicit
    /// `set-window-hscroll` with `suspend_auto_hscroll`. Geometry changes
    /// invalidate the former, while the latter remains user-owned.
    #[doc(hidden)]
    pub fn invalidate_automatic_hscroll_for_geometry_change(&mut self) {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum HorizontalScrollOwnership {
            Automatic,
            Explicit,
        }

        match self {
            Window::Leaf {
                hscroll,
                min_hscroll,
                suspend_auto_hscroll,
                ..
            } => {
                let ownership = if *suspend_auto_hscroll {
                    HorizontalScrollOwnership::Explicit
                } else {
                    HorizontalScrollOwnership::Automatic
                };
                match ownership {
                    HorizontalScrollOwnership::Automatic => *hscroll = *min_hscroll,
                    HorizontalScrollOwnership::Explicit => {}
                }
            }
            Window::Internal { .. } => {}
        }
    }
}

pub(crate) fn redisplay_f32_bits(value: f32) -> u32 {
    if value == 0.0 {
        0.0f32.to_bits()
    } else {
        value.to_bits()
    }
}

// --- E5-FM-5b WindowTree accessors (stage-4 W2/E5) ---

impl WindowTree {
    /// A tree whose only node is `root`.
    ///
    /// A childless node is the only thing a tree can be seeded with: under ids
    /// a detached `Window` carries no subtree, so a tree is grown through
    /// [`WindowTree::insert`] and [`WindowTree::set_children`] rather than
    /// handed one already built.
    pub fn new(root: Window) -> Self {
        debug_assert!(
            root.children().is_empty(),
            "a tree is seeded with a childless root; its children's nodes would have nowhere to live"
        );
        let root_id = root.id();
        let mut nodes = HashMap::default();
        nodes.insert(root_id, root);
        Self {
            nodes,
            root: root_id,
        }
    }

    /// The id of this tree's root.
    pub fn root_id(&self) -> WindowId {
        self.root
    }

    /// The root window of this tree.
    pub fn root(&self) -> &Window {
        self.find(self.root)
            .expect("a tree always holds the node its root id names")
    }

    pub fn root_mut(&mut self) -> &mut Window {
        let root = self.root;
        self.find_mut(root)
            .expect("a tree always holds the node its root id names")
    }

    /// Make `id` this tree's root.  The node must already be in the tree.
    pub fn set_root(&mut self, id: WindowId) {
        debug_assert!(self.nodes.contains_key(&id), "root must name a held node");
        self.root = id;
    }

    /// Find a window anywhere in this tree, by a single probe.
    pub fn find(&self, id: WindowId) -> Option<&Window> {
        self.nodes.get(&id)
    }

    pub fn find_mut(&mut self, id: WindowId) -> Option<&mut Window> {
        self.nodes.get_mut(&id)
    }

    /// Take ownership of `window`, which may then be named as someone's child.
    pub fn insert(&mut self, window: Window) {
        self.nodes.insert(window.id(), window);
    }

    /// Drop `id`'s node from the tree entirely.
    ///
    /// Unlinking a window from its parent is NOT this: GNU keeps a deleted
    /// window's struct so `windowp` still answers for it.  This is for a node
    /// that is genuinely going away, such as one absorbed into another tree.
    pub fn remove(&mut self, id: WindowId) -> Option<Window> {
        self.nodes.remove(&id)
    }

    /// Whether this tree holds a node called `id` at all, linked or not.
    pub fn contains(&self, id: WindowId) -> bool {
        self.nodes.contains_key(&id)
    }

    /// Every node this tree holds, in no particular order, including any that
    /// no longer hang off the root.
    pub fn nodes(&self) -> impl Iterator<Item = &Window> {
        self.nodes.values()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn nodes_mut(&mut self) -> impl Iterator<Item = &mut Window> {
        self.nodes.values_mut()
    }

    /// Test-support capacity probe for the sparse node table.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn nodes_capacity_for_test(&self) -> usize {
        self.nodes.capacity()
    }

    /// Test-support capacity reservation for the sparse node table.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn reserve_nodes_for_test(&mut self, additional: usize) {
        self.nodes.reserve(additional);
    }

    /// `id`'s children, in layout order.
    pub fn child_ids(&self, id: WindowId) -> &[WindowId] {
        self.find(id).map_or(&[], Window::children)
    }

    /// Replace `id`'s children wholesale.
    pub fn set_children(&mut self, id: WindowId, children: Vec<WindowId>) {
        if let Some(Window::Internal { children: slot, .. }) = self.find_mut(id) {
            *slot = children;
        }
    }

    /// The parent of `id`, or `None` for the root and for any node not linked
    /// into it.
    pub fn parent_of(&self, id: WindowId) -> Option<WindowId> {
        self.parent_of_in(self.root, id)
    }

    #[doc(hidden)]
    pub fn parent_of_in(&self, node: WindowId, target: WindowId) -> Option<WindowId> {
        let children = self.child_ids(node);
        if children.contains(&target) {
            return Some(node);
        }
        children
            .iter()
            .find_map(|child| self.parent_of_in(*child, target))
    }

    /// The ids of the subtree rooted at `id`, parents before children.
    pub fn subtree_ids(&self, id: WindowId) -> Vec<WindowId> {
        let mut out = Vec::new();
        self.collect_subtree(id, &mut out);
        out
    }

    #[doc(hidden)]
    pub fn collect_subtree(&self, id: WindowId, out: &mut Vec<WindowId>) {
        if !self.nodes.contains_key(&id) {
            return;
        }
        out.push(id);
        for child in self.child_ids(id) {
            self.collect_subtree(*child, out);
        }
    }

    /// The leaf windows of this tree.
    pub fn leaf_ids(&self) -> Vec<WindowId> {
        self.leaf_ids_of(self.root)
    }

    /// The leaf windows of the subtree rooted at `id`.
    pub fn leaf_ids_of(&self, id: WindowId) -> Vec<WindowId> {
        let mut out = self.subtree_ids(id);
        out.retain(|candidate| self.find(*candidate).is_some_and(Window::is_leaf));
        out
    }

    pub fn leaf_count(&self) -> usize {
        self.leaf_ids().len()
    }

    /// Apply `visit` to every node linked under the root, parents first.
    ///
    /// The counterpart of [`WindowTree::for_each_leaf_mut`] for the walks that
    /// touch internal windows too, such as window parameters.
    pub fn for_each_node_mut(&mut self, mut visit: impl FnMut(&mut Window)) {
        for id in self.subtree_ids(self.root) {
            if let Some(node) = self.find_mut(id) {
                visit(node);
            }
        }
    }

    /// The leaf window whose rectangle covers `(px, py)`.
    ///
    /// Descends only into internal windows whose own rectangle contains the
    /// point, as the inline walk did: a child never sticks out of its parent,
    /// so a parent that misses rules out its whole subtree.
    pub fn window_at(&self, px: f32, py: f32) -> Option<WindowId> {
        self.window_at_in(self.root, px, py)
    }

    #[doc(hidden)]
    pub fn window_at_in(&self, id: WindowId, px: f32, py: f32) -> Option<WindowId> {
        let window = self.find(id)?;
        if !window.bounds().contains(px, py) {
            return None;
        }
        if window.is_leaf() {
            return Some(id);
        }
        window
            .children()
            .iter()
            .find_map(|child| self.window_at_in(*child, px, py))
    }

    /// How many leaves of this tree show text sharing `root_buffer`.
    pub fn buffer_window_count(&self, buffers: &BufferManager, root_buffer: BufferId) -> usize {
        let any_indirect = buffers.any_indirect_buffers();
        self.nodes
            .values()
            .filter(|window| {
                window.buffer_id().is_some_and(|buffer| {
                    buffer == root_buffer
                        || (any_indirect
                            && buffers.shared_text_root_id(buffer) == Some(root_buffer))
                })
            })
            .count()
    }

    /// Point every leaf showing `old_id` at `new_id` instead.
    pub fn replace_buffer_id(&mut self, old_id: BufferId, new_id: BufferId) {
        self.for_each_leaf_mut(|leaf| leaf.replace_buffer_id(old_id, new_id));
    }

    /// Invalidate redisplay-derived window-end state across this tree.
    pub fn invalidate_display_state(&mut self) {
        self.for_each_leaf_mut(Window::invalidate_display_state);
    }

    /// Drop hscroll derived from the previous geometry across this tree.
    pub fn invalidate_automatic_hscroll_for_geometry_change(&mut self) {
        self.for_each_leaf_mut(Window::invalidate_automatic_hscroll_for_geometry_change);
    }

    /// Apply `visit` to every leaf of this tree, one leaf at a time.
    ///
    /// The leaves are enumerated before any of them is handed out, so no two
    /// nodes are borrowed at once.  That is what lets a walk over the tree
    /// stay flat rather than recursing through `&mut Window`, and it is the
    /// shape that survives children becoming ids: a node is then reached by a
    /// lookup, and a lookup cannot be taken while a sibling is still borrowed.
    pub fn for_each_leaf_mut(&mut self, mut visit: impl FnMut(&mut Window)) {
        // Walk the tree once. `leaf_ids` built a vector of every id in the
        // subtree, looked each one up to drop the internal ones, and then this
        // looked every survivor up again -- three passes and an allocation for
        // what is usually one window, on a path every buffer edit runs
        // (`sync_window_positions_from_markers`).
        let mut pending: smallvec::SmallVec<[WindowId; 8]> = smallvec::SmallVec::new();
        pending.push(self.root);
        while let Some(id) = pending.pop() {
            let Some(node) = self.nodes.get_mut(&id) else {
                continue;
            };
            match node {
                Window::Leaf { .. } => visit(node),
                // Reversed, so popping yields the children left to right and
                // the leaves arrive in the same preorder `leaf_ids` produced
                // -- the order in which a clone attaches its markers.
                Window::Internal { children, .. } => pending.extend(children.iter().rev().copied()),
            }
        }
    }
}

// --- E5-FM-3a body redisplay revision (stage-4 W2/E5) ---

/// Monotonic body-redisplay revisions consulted when a window may reuse
/// retained body rows.
///
/// This is deliberately separate from `Context::redisplay_generation`: that
/// counter also moves for presentation-only work (mode-line/chrome/menu
/// updates) which must NOT relayout body text. Explicit body invalidation
/// (GNU `force-window-update`) moves the three scoped fields below, while
/// buffer-local display-variable writes and kills move `buffer_display_var`
/// (kept distinct so late chrome callbacks preserve already-completed body
/// rows per GNU `xdisp.c:21419-21483`):
///
/// - `all`                — every window (nil OBJECT),
/// - `window`             — one live window (and, through `buffer`, its displayed buffer),
/// - `buffer`             — every window displaying that buffer (`force-window-update`),
/// - `buffer_display_var` — buffer-local display-variable mutations for that buffer.
///
/// Equality is the reuse predicate: any move for this window/buffer pair makes
/// the retained key differ, which escalates to a full rebuild.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BodyRedisplayRevision {
    all: u64,
    window: u64,
    buffer: u64,
    /// Per-buffer display-variable mutation counter (distinct from explicit
    /// `force-window-update`). Invalidates retained matrices, queries, and
    /// compositions for this buffer, while allowing late chrome callbacks to
    /// preserve already-completed body rows (GNU xdisp.c:21419-21483).
    buffer_display_var: u64,
}

impl BodyRedisplayRevision {
    #[doc(hidden)]
    pub const fn new(all: u64, window: u64, buffer: u64) -> Self {
        Self {
            all,
            window,
            buffer,
            buffer_display_var: 0,
        }
    }

    #[doc(hidden)]
    pub const fn with_buffer_display_var(
        all: u64,
        window: u64,
        buffer: u64,
        buffer_display_var: u64,
    ) -> Self {
        Self {
            all,
            window,
            buffer,
            buffer_display_var,
        }
    }

    /// Admit buffer-local display-variable mutations across a late chrome
    /// boundary while keeping explicit `force-window-update` requests strict.
    pub const fn with_late_chrome_display_var(self, after: Self) -> Self {
        Self {
            buffer_display_var: after.buffer_display_var,
            ..self
        }
    }
}

/// Per-buffer revision of GNU's `prevent_redisplay_optimizations_p`.
///
/// GNU raises that flag from the Lisp entry points that force a chrome
/// redisplay without changing text — `set-buffer-redisplay`
/// (src/xdisp.c:929) and both `force-mode-line-update` branches
/// (src/buffer.c:1538-1545) — and clears it only when a redisplay finished
/// accurately (`mark_window_display_accurate_1`, src/xdisp.c:18295-18297).
/// The matrix-reuse predicate reads it (src/xdisp.c:20557-20565).
///
/// Neomacs records each raise as a per-buffer revision in the same map as
/// [`BodyRedisplayRevision`].  The redisplay gate refuses reuse while the
/// retained matrix predates the buffer's current revision; recording the
/// value beside the retained matrix (outside its equality key) is how an
/// accepted display consumes the raise, like GNU clearing the flag.  It is
/// deliberately NOT the body revision: chrome-only work must never relayout
/// body text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RedisplayOptimizationsRevision(u64);

impl RedisplayOptimizationsRevision {
    #[doc(hidden)]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }
}

/// Per-buffer redisplay counters kept in one map entry: explicit body
/// invalidation (`force-window-update`), buffer-local display-variable writes,
/// and the GNU prevent-optimizations revision.
#[derive(Clone, Copy, Debug, Default)]
pub struct BufferRedisplayRevisions {
    pub(crate) body: u64,
    pub(crate) display_var: u64,
    pub(crate) prevent: u64,
}

/// Which window bodies an explicit `force-window-update` invalidated.
///
/// Mirrors the three branches of GNU `Fforce_window_update`
/// (`src/window.c:4492`):
///
/// - `AllWindows` — nil OBJECT: `windows_or_buffers_changed = 29`.
/// - `Window(W)` — a live window: W is marked inaccurate and W's buffer gets
///   `prevent_redisplay_optimizations_p`, so every window showing that buffer
///   also loses reuse.
/// - `Buffer(B)` — a displayed buffer (or its name): every window displaying B
///   is forced.
///
/// The target is a closed sum type so a call site cannot smuggle an unrelated
/// boolean (or a naked counter) into a decision about *which* bodies must be
/// rebuilt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ForcedBodyRedisplay {
    AllWindows,
    Window(WindowId),
    Buffer(BufferId),
}

// --- E5-FM-3a window display snapshot (stage-4 W2/E5) ---

/// Display backend governing a layout query's geometry units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowLayoutBackend {
    TerminalCells,
    GraphicalPixels,
}

impl WindowLayoutBackend {
    pub const fn from_window_system(window_system: bool) -> Self {
        if window_system {
            Self::GraphicalPixels
        } else {
            Self::TerminalCells
        }
    }
}

/// Level of detail populated inside a geometry-only snapshot (GNU
/// `it->glyph_row == NULL`, `src/xdisp.c:10134`, `src/term.c:1631`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeometrySnapshotDetail {
    /// Retains per-character `points`/`point_rows` (used for column-targeted
    /// monospace TTY queries).
    WithPoints,
    /// Omits per-character `points`/`point_rows`, retaining exact row
    /// boundaries, heights, `line_number_cols`, `eob_overlay_motion`, and
    /// `layout_freshness`.
    RowGeometryOnly,
}

/// Describes which data a [`WindowDisplaySnapshot`] populated.
///
/// Production redisplay and presentation queries populate
/// [`Self::FullPresentation`]. Synchronous geometry queries (GNU
/// `it->glyph_row == NULL`, `src/xdisp.c:10134`, `src/term.c:1631`) omit
/// presentation-only glyph rows and bidi/pointer-run finalization via
/// [`Self::GeometryOnly`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SnapshotContentKind {
    #[default]
    FullPresentation,
    GeometryOnly {
        backend: WindowLayoutBackend,
        detail: GeometrySnapshotDetail,
    },
}

impl SnapshotContentKind {
    pub const TTY_GEOMETRY_WITH_POINTS: Self = Self::GeometryOnly {
        backend: WindowLayoutBackend::TerminalCells,
        detail: GeometrySnapshotDetail::WithPoints,
    };

    pub const TTY_ROW_GEOMETRY_ONLY: Self = Self::GeometryOnly {
        backend: WindowLayoutBackend::TerminalCells,
        detail: GeometrySnapshotDetail::RowGeometryOnly,
    };

    pub const GUI_ROW_GEOMETRY_ONLY: Self = Self::GeometryOnly {
        backend: WindowLayoutBackend::GraphicalPixels,
        detail: GeometrySnapshotDetail::RowGeometryOnly,
    };

    /// Whether this snapshot populated per-character `points`/`point_rows`.
    pub const fn has_points(self) -> bool {
        match self {
            Self::FullPresentation => true,
            Self::GeometryOnly { detail, .. } => match detail {
                GeometrySnapshotDetail::WithPoints => true,
                GeometrySnapshotDetail::RowGeometryOnly => false,
            },
        }
    }

    /// Whether this snapshot omits presentation-only `GlyphRow` cells and
    /// bidi/pointer-run finalization (GNU `it->glyph_row == NULL`).
    pub const fn omits_glyph_rows(self) -> bool {
        match self {
            Self::FullPresentation => false,
            Self::GeometryOnly { .. } => true,
        }
    }

    /// Whether `self` provides at least the level of detail required by
    /// `required`. A stronger snapshot (`FullPresentation`) satisfies weaker
    /// requirements; geometry-only snapshots only satisfy compatible details
    /// on the same backend.
    pub const fn satisfies(self, required: Self) -> bool {
        match (self, required) {
            (Self::FullPresentation, Self::FullPresentation | Self::GeometryOnly { .. }) => true,
            (Self::GeometryOnly { .. }, Self::FullPresentation) => false,
            (
                Self::GeometryOnly {
                    backend: have_backend,
                    detail: have_detail,
                },
                Self::GeometryOnly {
                    backend: need_backend,
                    detail: need_detail,
                },
            ) => {
                let same_backend = match (have_backend, need_backend) {
                    (WindowLayoutBackend::TerminalCells, WindowLayoutBackend::TerminalCells)
                    | (
                        WindowLayoutBackend::GraphicalPixels,
                        WindowLayoutBackend::GraphicalPixels,
                    ) => true,
                    (WindowLayoutBackend::TerminalCells, WindowLayoutBackend::GraphicalPixels)
                    | (WindowLayoutBackend::GraphicalPixels, WindowLayoutBackend::TerminalCells) => {
                        false
                    }
                };
                if !same_backend {
                    return false;
                }
                match (have_detail, need_detail) {
                    (
                        GeometrySnapshotDetail::WithPoints,
                        GeometrySnapshotDetail::WithPoints
                        | GeometrySnapshotDetail::RowGeometryOnly,
                    )
                    | (
                        GeometrySnapshotDetail::RowGeometryOnly,
                        GeometrySnapshotDetail::RowGeometryOnly,
                    ) => true,
                    (
                        GeometrySnapshotDetail::RowGeometryOnly,
                        GeometrySnapshotDetail::WithPoints,
                    ) => false,
                }
            }
        }
    }

    /// Weakest common content kind when splicing two snapshots together.
    pub const fn combine_for_splice(self, other: Self) -> Self {
        match (self, other) {
            (Self::FullPresentation, other) => other,
            (this, Self::FullPresentation) => this,
            (
                Self::GeometryOnly {
                    backend: left_backend,
                    detail: left_detail,
                },
                Self::GeometryOnly {
                    backend: _right_backend,
                    detail: right_detail,
                },
            ) => Self::GeometryOnly {
                backend: left_backend,
                detail: match (left_detail, right_detail) {
                    (
                        GeometrySnapshotDetail::RowGeometryOnly,
                        GeometrySnapshotDetail::RowGeometryOnly
                        | GeometrySnapshotDetail::WithPoints,
                    )
                    | (
                        GeometrySnapshotDetail::WithPoints,
                        GeometrySnapshotDetail::RowGeometryOnly,
                    ) => GeometrySnapshotDetail::RowGeometryOnly,
                    (GeometrySnapshotDetail::WithPoints, GeometrySnapshotDetail::WithPoints) => {
                        GeometrySnapshotDetail::WithPoints
                    }
                },
            },
        }
    }
}

/// The cells of a window's margins that show no string.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MarginBlanks {
    /// They have no glyph.
    #[default]
    Empty,
    /// The rows are filled to the end of the margin in the `margin` face (GNU
    /// `extend_face_to_end_of_line`, src/xdisp.c).
    Filled,
}

/// Last authoritative redisplay geometry for a live leaf window.
#[derive(Clone, Debug)]
pub struct WindowDisplaySnapshot {
    /// Window identifier this snapshot belongs to.
    pub window_id: WindowId,
    /// Which data this snapshot populated (presentation vs TTY geometry-only).
    pub content_kind: SnapshotContentKind,
    /// Character-grid origin stored independently from pixel geometry.
    pub cell_origin: CellOrigin,
    /// Immutable regions produced by the same completed redisplay.
    pub regions: PresentedWindowRegions,
    /// What the cells of the margins that no glyph covers are.
    pub margin_blanks: MarginBlanks,
    /// Whether redisplay materialized the window body and chrome in this snapshot.
    pub regions_materialized: bool,
    /// Body-local row mapping published by the producer, independent of chrome
    /// row counts retained for compatibility.
    pub body_rows: Vec<PresentedBodyRowSnapshot>,
    /// Text-area offset from the window's left edge, in pixels.
    pub text_area_left_offset: i64,
    /// Last redisplay mode-line height in pixels.
    pub mode_line_height: i64,
    /// Last redisplay header-line height in pixels.
    pub header_line_height: i64,
    /// Last redisplay tab-line height in pixels.
    pub tab_line_height: i64,
    /// Rooted displayed string objects used by window-chrome glyph rows.
    pub chrome_strings: PresentedWindowChromeStrings,
    /// Rooted `'display` replacement string objects and per-glyph character
    /// coordinates for visible text-area glyphs.
    pub display_strings: PresentedWindowDisplayStrings,
    /// Intended cursor position in the redisplay result, even when no physical
    /// cursor was emitted.
    pub logical_cursor: Option<WindowCursorPos>,
    /// Extent from the same selected glyph as the logical position. Legacy
    /// snapshots may omit it and retain canonical source-point lookup.
    pub logical_cursor_dimensions: Option<LogicalCursorDimensions>,
    /// Last redisplay physical cursor geometry for this window, if the cursor
    /// was shown.
    pub phys_cursor: Option<WindowCursorSnapshot>,
    /// Visible source-position geometry, sorted by `buffer_pos`.
    pub points: Vec<DisplayPointSnapshot>,
    /// Shared immutable per-row storage. When present this is authoritative;
    /// The flat vector is empty under `on` and `verify`; `verify` checks each
    /// frozen row's encoding roundtrip before publication.
    pub point_rows: Option<DisplayPointRows>,
    /// Visible row metrics, sorted by `row`.
    pub rows: Vec<DisplayRowSnapshot>,
    /// Completion evidence for the virtual display tail at accessible EOB.
    pub eob_overlay_motion: EobOverlayMotionCoverage,
    /// Font ascent in pixels of the last newline terminator drawn on a text
    /// row (GNU `it.ascent` carried into the trailing empty EOB row after a
    /// final newline, `src/xdisp.c:2099, 11206`).
    pub trailing_newline_ascent: Option<i64>,
    /// Number of glyph columns reserved in `TEXT_AREA` for the line-number
    /// prefix on rows that render one (GNU `maybe_produce_line_number`,
    /// `src/xdisp.c:25717-25730`).  `DisplayPointSnapshot::col` includes this
    /// prefix so `posn-actual-col-row` and `TEXT_AREA` matrix lookups match
    /// GNU `it.hpos`, while body-relative queries (`vertical-motion`,
    /// display-vector rewalk) subtract it.
    pub line_number_cols: i64,
    /// Realized pixel width of the line-number field on this window's rows
    /// (GNU `it.lnum_pixel_width`, the leading glyphs' pixel widths at
    /// src/xdisp.c:16665-16699). 0 means the producer published none; use
    /// `line_number_cols * FRAME_COLUMN_WIDTH` then.
    pub line_number_pixel_width: i64,
    pub line_number_row_capacity: i64,
    /// The displayed buffer's `modified_tick` when this snapshot was produced.
    /// The snapshot is a redisplay cache; a display primitive that reads it
    /// (e.g. `vertical-motion` with a column target) must treat it as valid
    /// only while the buffer is unchanged since that redisplay — GNU always
    /// recomputes from current buffer state. `None` disables the staleness
    /// gate (used by test fixtures that install a synthetic snapshot).
    pub buffer_modiff: Option<i64>,
    /// Complete identity of the layout inputs that produced this snapshot.
    ///
    /// Production redisplay records this token. Display primitives compare it
    /// with the evaluator's current token before consuming rows, so overlay
    /// edits, narrowing, face changes, display variables and window geometry
    /// cannot leave query-visible layout stale. `None` is reserved for
    /// synthetic test fixtures that intentionally install trusted rows.
    pub layout_freshness: Option<WindowDisplaySnapshotFreshness>,
    /// Settled `(when FORM . SPEC)` display-spec status from the walk that
    /// produced this snapshot. `NoSites` allows live reuse,
    /// `HasSitesOrUnknown` always denies it (never overridden by a buffer
    /// property scan), and `NotWalked` (default for synthetic snapshots) falls
    /// back to a conservative buffer source scan.
    pub display_when_status: SnapshotDisplayWhenStatus,
    /// Per-snapshot lock-free memo for the `fontified` span check.
    #[doc(hidden)]
    pub fontified_span_memo: SnapshotFontifiedMemo,
    /// First buffer charpos of each contiguous invisible span skipped during
    /// this walk, in walk order. GNU `it_props` (`src/xdisp.c:1012-1022`) runs
    /// `handle_fontified_prop` (`src/xdisp.c:4667-4688`) BEFORE
    /// `handle_invisible_prop` (`src/xdisp.c:5206-5244`), so
    /// `fontification-functions` is invoked at the first char of an unfontified
    /// invisible run even though the run itself emits no drawn glyphs. Empty
    /// (zero heap allocation) for walks that skip no invisible spans.
    pub invisible_entry_starts: Vec<LispCharPos1>,
    /// For a spliced scroll-carried snapshot combining geometry-only prefix
    /// rows with `FullPresentation` suffix rows, the first row index whose
    /// `points` were preserved verbatim from a `FullPresentation` source.
    /// When `content_kind.has_points()` is true, every row has points.
    pub full_points_from_row: Option<i64>,
    /// Numeric matrix facts produced with this snapshot. Only the retained
    /// accepted output is current-matrix state; a query snapshot has no
    /// publication authority. Immutable Arc data is safe for concurrent readers.
    pub posn_matrix:
        Option<std::sync::Arc<neomacs_display_protocol::posn_object_extent::PosnMatrixSnapshot>>,
    /// The glyph rows, which say where a position is shown and, in a
    /// window-system window, what a coordinate means. `None` for a
    /// measurement that drew nothing.
    pub shown_rows: Option<ShownRows>,
    /// Exact end record produced by the same row walk as this snapshot.
    pub window_end_record: Option<WindowEndRecord>,
}

// --- E5-FM-3b frame manager support records (stage-4 W2/E5) ---

/// Publication domain for one snapshot in a renderer presentation.
///
/// Most snapshots describe the live buffer owned by their window and may
/// therefore update GNU-shaped window output and retained redisplay caches.
/// Inactive echo-area redisplay is different: GNU temporarily displays an
/// echo buffer through the minibuffer window, then restores the live
/// minibuffer state. Its geometry must remain available to rendering and hit
/// testing, but it must never become evidence about the live minibuffer.
///
/// The snapshot is shared (`Arc`): a frame's publication, its presentation
/// geometry, the frame's redisplay cache and the layout engine's retained
/// matrix all hold the same one, where each used to copy every visible
/// position and row of every window on every frame.
#[derive(Clone, Debug, PartialEq)]
pub enum WindowPresentationSnapshot {
    LiveWindow(std::sync::Arc<WindowDisplaySnapshot>),
    GeometryOnly(std::sync::Arc<WindowDisplaySnapshot>),
}

impl WindowPresentationSnapshot {
    /// A snapshot of a window's live buffer.
    pub fn live(snapshot: WindowDisplaySnapshot) -> Self {
        Self::LiveWindow(std::sync::Arc::new(snapshot))
    }

    /// A snapshot kept only as renderer and interaction geometry.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn geometry_only(snapshot: WindowDisplaySnapshot) -> Self {
        Self::GeometryOnly(std::sync::Arc::new(snapshot))
    }

    pub fn window_id(&self) -> WindowId {
        self.display_snapshot().window_id
    }

    pub fn display_snapshot(&self) -> &WindowDisplaySnapshot {
        self.shared_display_snapshot()
    }

    /// The snapshot itself, to share rather than copy.
    pub fn shared_display_snapshot(&self) -> &std::sync::Arc<WindowDisplaySnapshot> {
        match self {
            Self::LiveWindow(snapshot) | Self::GeometryOnly(snapshot) => snapshot,
        }
    }

    /// Consume this presentation snapshot, moving the underlying
    /// [`WindowDisplaySnapshot`] without cloning when uniquely owned.
    pub fn into_display_snapshot(self) -> WindowDisplaySnapshot {
        match self {
            Self::LiveWindow(snapshot) | Self::GeometryOnly(snapshot) => {
                std::sync::Arc::unwrap_or_clone(snapshot)
            }
        }
    }

    /// Mutable access; copies the snapshot first if another holder shares it.
    pub fn display_snapshot_mut(&mut self) -> &mut WindowDisplaySnapshot {
        match self {
            Self::LiveWindow(snapshot) | Self::GeometryOnly(snapshot) => {
                std::sync::Arc::make_mut(snapshot)
            }
        }
    }

    /// Prevent this snapshot from becoming live redisplay evidence while
    /// retaining it as renderer and interaction geometry.
    pub fn retain_as_geometry_only(&mut self) {
        if let Self::LiveWindow(snapshot) = self {
            *self = Self::GeometryOnly(std::mem::take(snapshot));
        }
    }

    /// Snapshot evidence that is valid for the window's live buffer.
    /// Geometry-only publications deliberately cannot produce this value.
    pub fn live_window_snapshot(&self) -> Option<&WindowDisplaySnapshot> {
        self.shared_live_window_snapshot()
            .map(|snapshot| &**snapshot)
    }

    /// [`Self::live_window_snapshot`], to share rather than copy.
    pub fn shared_live_window_snapshot(&self) -> Option<&std::sync::Arc<WindowDisplaySnapshot>> {
        match self {
            Self::LiveWindow(snapshot) => Some(snapshot),
            Self::GeometryOnly(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)]
pub struct PreparedDisplayPresentation {
    pub geometry: Arc<PresentationGeometry>,
    pub publications: Vec<WindowPresentationSnapshot>,
}

#[derive(Default)]
#[doc(hidden)]
pub struct FramePresentationState {
    pub prepared: HashMap<PresentationId, PreparedDisplayPresentation>,
    pub active: Option<PreparedDisplayPresentation>,
    /// Accepted Lisp redisplay geometry outlives an unsubmitted renderer ticket.
    /// Share its allocation with the pending/active presentation, retaining only
    /// the latest completed geometry when those renderer owners release it.
    pub completed_geometry: Option<Arc<PresentationGeometry>>,
    /// Allocation high-water mark also rejects identities of discarded tickets.
    pub last_identity: Option<PresentationId>,
}

/// Native IDs stay monotone across source preload; only this printable origin
/// advances at the closed, no-live-frames construction boundary.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct WindowSequenceOrigin(pub(crate) WindowId);

impl WindowSequenceOrigin {
    #[doc(hidden)]
    pub fn sequence_number(self, window: WindowId, next: WindowId) -> WindowSequenceNumber {
        if window.0 < FIRST_WINDOW_ID.0 || window.0 >= next.0 {
            return WindowSequenceNumber::Unminted(window);
        }
        match window.0.checked_sub(self.0.0) {
            None => WindowSequenceNumber::RetiredPreload,
            Some(offset) => offset
                .checked_add(1)
                .and_then(std::num::NonZeroU64::new)
                .map_or(
                    WindowSequenceNumber::Unminted(window),
                    WindowSequenceNumber::Runtime,
                ),
        }
    }
}

/// Sequence position for GNU's generated terminal-frame names (`F1`, `F2`,
/// ...).  This is intentionally independent of `FrameId`: GNU keeps a
/// dedicated `tty_frame_count`, and pdump/internal object allocation must not
/// leak into the user-visible frame name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct TtyFrameNameOrdinal(pub(crate) std::num::NonZeroU64);

/// Manages all frames and tracks the selected frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NavigationIntentToken {
    pub generation: std::num::NonZeroU64,
    pub direction: TransitionDirection,
}

impl NavigationIntentToken {
    pub const fn direction(self) -> TransitionDirection {
        self.direction
    }
}

#[derive(Debug)]
#[doc(hidden)]
pub struct PendingIntentLedger<Scope> {
    pub(crate) by_scope: HashMap<Scope, NavigationIntentToken>,
}

#[derive(Debug, Default)]
#[doc(hidden)]
pub struct PendingContentTransitionIntents {
    pub windows: PendingIntentLedger<WindowId>,
    pub frames: PendingIntentLedger<FrameId>,
}

/// Deleted-frame and deleted-window ids armed as ephemerons for one major
/// collection (explicit STW or automatic concurrent/STW).
///
/// Manager records stay in `deleted_frames`, `deleted_windows`, and
/// `deleted_window_parameters` so Lisp accessors and `set-window-parameter`
/// keep resolving while a concurrent mark is in flight; `armed_deleted_windows`
/// suppresses ordinary root tracing of their parameters.
pub(crate) struct ArmedDeletedFrame {
    pub(crate) frame_id: FrameId,
    pub(crate) selected_window: WindowId,
    /// Windows armed in `deleted_window_ephemerons` (materialized at arm time).
    pub(crate) materialized_windows: Vec<WindowId>,
    /// Windows whose parameters were attached to `deleted_frame_ephemerons`
    /// (not materialized at arm time).
    pub(crate) unmaterialized_windows: Vec<WindowId>,
}

/// Armed deleted-frame and deleted-window ephemerons plus the armed-id summary
/// for one major collection.
pub(crate) struct DeletedFramesGcArm {
    pub(crate) frame_ephemerons: Vec<(u64, Vec<Value>)>,
    pub(crate) window_ephemerons: Vec<(u64, Vec<Value>)>,
    pub(crate) armed: Vec<ArmedDeletedFrame>,
}

/// What a deleted window remembers on the window object GNU keeps alive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeletedWindowRecord {
    /// The window's owning frame, retained even after window deletion.
    /// `None` means ownership was not recorded; it does not name another frame.
    pub owner: Option<FrameId>,
    /// The buffer the window was showing when it was deleted.
    pub old_buffer: Option<BufferId>,
    /// The window's epoch at deletion, or `None` if it was never recorded --
    /// i.e. it was created after the last time window change functions ran.
    pub change_stamp: Option<ChangeStamp>,
}

/// GNU's policy for choosing the frame selected after deleting the currently
/// selected frame (`src/frame.c:2750-2821`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameDeletionSelectionPolicy {
    MostRecentlyUsed,
    FrameListOrder,
}

/// Process-wide selection change caused by removing a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedFrameAfterDeletion {
    Unchanged,
    Replaced(FrameId),
    Cleared,
}

/// Result of a low-level frame removal.  Callers that also own buffer state
/// must handle `selected` and realign the current buffer with the surviving
/// frame's selected window, as GNU's `do_switch_frame` does before freeing the
/// deleted frame.
#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameDeletion {
    NotFound,
    Deleted {
        selected: SelectedFrameAfterDeletion,
    },
}

impl FrameDeletion {
    pub const fn was_deleted(self) -> bool {
        matches!(self, Self::Deleted { .. })
    }
}

// --- E5-FM-3b window sequence identity (stage-4 W2/E5) ---

#[doc(hidden)]
pub const FIRST_WINDOW_ID: WindowId = WindowId(1);

/// GNU's observable `window.sequence_number`, separate from native identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowSequenceNumber {
    RetiredPreload,
    Runtime(std::num::NonZeroU64),
    /// Contextual diagnostics can be asked to print an unminted test handle.
    /// It has no owner-issued sequence; preserve its native diagnostic ID.
    Unminted(WindowId),
}

impl std::fmt::Display for WindowSequenceNumber {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RetiredPreload => 0_u64.fmt(formatter),
            Self::Runtime(sequence) => sequence.fmt(formatter),
            Self::Unminted(window) => window.0.fmt(formatter),
        }
    }
}

// --- E5-FM-3b Frame + FrameManager (stage-4 W2/E5) ---

/// GNU's `after_make_frame` lifecycle is independent of native visibility.
/// Creation-time font and chrome changes must keep the requested text grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameCreationPhase {
    BeforeMakeFrame,
    Made,
}

/// Per-frame toolkit tool bar. Linux uses this for both the explicit-size
/// request and the pixels layout reserves.
///
/// GNU stores the widget height in `FRAME_TOOLBAR_HEIGHT`, which stays 0
/// until `update_frame_tool_bar` packs items (`gtkutil.c:6149-6160`), and
/// records that pack in `f->tool_bar_resized` (`gtkutil.c:6158-6160`).
/// `Unallocated { explicit_size_omitted: true }` is only the gap after an
/// explicit size left the bar out of this frame's window. Layout withholds
/// the band in that gap, so `frame-height` stays the requested row count
/// until the first item-bearing redisplay. A creation window that already
/// contains the band stays `explicit_size_omitted: false` and still reserves
/// `tool_bar_height`. `free_frame_tool_bar` (`gtkutil.c:6168-6206`) returns
/// the frame to `Unallocated { explicit_size_omitted: false }`.
/// Whether a window-system frame holds the display's input focus: GNU's
/// `FRAME_DISPLAY_INFO (f)->highlight_frame == f`.
///
/// GNU's display starts with no highlight frame (`highlight_frame` 0) and sets
/// it only from a FocusIn (`x_frame_rehighlight`, xterm.c), so a frame is
/// `Unfocused` from creation until its first native focus-in event.
/// `get_window_cursor_type` treats the selected window of an unfocused frame
/// as non-selected (xdisp.c:34670). Set only by native focus input, never
/// from the Lisp `last-focus-update` parameter, which `handle-focus-in`
/// derives from the same event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FrameDisplayFocus {
    #[default]
    Unfocused,
    Focused,
}

impl FrameDisplayFocus {
    pub const fn is_focused(self) -> bool {
        matches!(self, Self::Focused)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolkitToolBar {
    Unallocated { explicit_size_omitted: bool },
    Allocated,
}

/// Strongly-typed GNU `tool-bar-position` frame parameter (`src/frame.c:1167`,
/// `src/xfns.c:6872-6896`).
#[derive(
    Clone, Copy, Debug, Default, Eq, Hash, PartialEq, strum::EnumString, strum::IntoStaticStr,
)]
#[strum(serialize_all = "lowercase")]
pub enum ToolBarPosition {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
}

impl ToolBarPosition {
    #[must_use]
    pub fn from_symbol_name(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    #[must_use]
    pub fn from_symbol_value(value: &Value) -> Option<Self> {
        Self::from_symbol_name(value.as_bare_symbol_name()?)
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    #[must_use]
    pub fn as_symbol(self) -> Value {
        Value::symbol(self.as_str())
    }
}

/// Nonnegative thickness (in logical pixels) of client-drawn external chrome
/// bars along each edge of a frame's surface.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ExternalBarInsetsPx {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl ExternalBarInsetsPx {
    pub const ZERO: Self = Self {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };

    #[must_use]
    pub const fn horizontal(self) -> u32 {
        self.left.saturating_add(self.right)
    }

    #[must_use]
    pub const fn vertical(self) -> u32 {
        self.top.saturating_add(self.bottom)
    }

    #[must_use]
    pub const fn to_protocol_insets(self) -> neomacs_display_protocol::ExternalBarInsets {
        neomacs_display_protocol::ExternalBarInsets::from_u32(
            self.left,
            self.top,
            self.right,
            self.bottom,
        )
    }
}

/// Canonical breakdown of a frame's nested pixel boxes inside its surface
/// (`FrameSpace`), matching GNU `frame_geometry` (`src/xfns.c:6814-6900`).
///
/// Native dimensions are derived via [`Self::native_width`] and
/// [`Self::native_height`] so contradictory surface/inset/native values are
/// unrepresentable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameSurfaceRegions {
    pub surface_width: u32,
    pub surface_height: u32,
    pub external_bars: ExternalBarInsetsPx,
    pub tab_bar_height: u32,
    pub internal_border_width: u32,
}

impl FrameSurfaceRegions {
    #[must_use]
    pub const fn native_width(self) -> u32 {
        self.surface_width
            .saturating_sub(self.external_bars.horizontal())
    }

    #[must_use]
    pub const fn native_height(self) -> u32 {
        self.surface_height
            .saturating_sub(self.external_bars.vertical())
    }
}

/// Accumulated offset of a frame relative to its root frame's client surface
/// and OS-level ancestor decoration insets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChildFrameRootOffset {
    pub root_id: FrameId,
    pub surface_offset_x: i64,
    pub surface_offset_y: i64,
    pub ancestor_inset_left: i64,
    pub ancestor_inset_top: i64,
}

impl ChildFrameRootOffset {
    /// Surface-content-relative origin when the root surface starts at
    /// `root_origin`.
    pub const fn surface_origin(self, root_origin: (i64, i64)) -> (i64, i64) {
        (
            root_origin.0.saturating_add(self.surface_offset_x),
            root_origin.1.saturating_add(self.surface_offset_y),
        )
    }

    /// Display-relative origin when the root client surface starts at
    /// `root_origin` (adding ancestor OS decoration insets such as macOS
    /// titlebar/toolbar height).
    pub const fn display_origin(self, root_origin: (i64, i64)) -> (i64, i64) {
        (
            root_origin
                .0
                .saturating_add(self.surface_offset_x)
                .saturating_add(self.ancestor_inset_left),
            root_origin
                .1
                .saturating_add(self.surface_offset_y)
                .saturating_add(self.ancestor_inset_top),
        )
    }
}

/// GNU `f->pointer_invisible` (`src/frame.h:437`, `src/frame.c:6973-7008`):
/// whether the mouse pointer on a graphical frame is currently hidden while
/// typing (`make-pointer-invisible`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FramePointerVisibility {
    #[default]
    Visible,
    Invisible,
}

/// Typed `auto_fontset_alist` lookup key mirroring GNU `copy_font_spec (font)`
/// (`src/font.c:4149-4179`, `src/fontset.c:1801-1807`).
///
/// Captures the opened font's basic properties (`foundry..avgwidth`, exact
/// case/padding) plus the extras `copy_font_spec` preserves (notably
/// `:user-spec`), so two opens of the same physical font under different
/// selector spellings produce distinct keys and a half-set empty-string
/// identity is unrepresentable.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AutoFontsetKey {
    pub foundry: Option<String>,
    pub family: Option<String>,
    pub adstyle: Option<String>,
    pub registry: String,
    pub weight: Option<String>,
    pub slant: Option<String>,
    pub width: Option<String>,
    pub size: Option<i64>,
    pub dpi: Option<i64>,
    pub spacing: Option<i64>,
    pub avgwidth: Option<i64>,
    pub user_spec: Option<String>,
}

/// The automatic fontset GNU `fontset_from_font` installs for one opened frame font.
///
/// `name` and `font` are one fact: the XLFD name and the typed key of the
/// opened font that produced or kept it. A frame cannot advertise a fontset
/// whose font was never recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameFontset {
    /// `Ffont_xlfd_name` of the font spec with its registry replaced by the alias.
    pub name: String,
    /// Typed `copy_font_spec` key of the opened font.
    pub font: AutoFontsetKey,
}

/// Distinguishes whether a frame parameter entry was synthesized as an initial
/// default (readable via `Frame::parameter(...)`) or explicitly stored into
/// the Lisp parameter alist (`store_frame_param`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameParamOrigin {
    /// Synthesized default readable via `Frame::parameter(...)` without
    /// seeding `f->param_alist` ahead of later `modify-frame-parameters` calls.
    InitialDefault,
    /// Explicitly stored in the frame's Lisp parameter alist.
    Stored,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameParamEntry {
    key: Value,
    value: Value,
    origin: FrameParamOrigin,
}

/// Ordered Lisp parameter alist backing `Frame::parameters`, matching GNU
/// `struct frame::param_alist` (`src/frame.h:538`) and `store_frame_param` /
/// `store_in_alist` (`src/frame.c:4047-4052`, `src/fns.c`):
/// - Updating an existing `Stored` key mutates its value in place without moving it.
/// - Inserting a new key (or promoting an `InitialDefault` key) prepends
///   `(key . value)` to the front of the alist.
/// - Removing a key preserves the relative order of all remaining entries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrameParamAlist {
    entries: Vec<FrameParamEntry>,
}

impl FrameParamAlist {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, key: &Value) -> Option<&Value> {
        self.entries
            .iter()
            .find(|entry| entry.key == *key)
            .map(|entry| &entry.value)
    }

    pub fn contains_key(&self, key: &Value) -> bool {
        self.entries.iter().any(|entry| entry.key == *key)
    }

    /// Store `(key . value)` as an explicit `Stored` alist entry, matching GNU
    /// `store_frame_param` / `store_in_alist`.
    pub fn insert(&mut self, key: Value, value: Value) -> Option<Value> {
        if let Some(pos) = self.entries.iter().position(|entry| entry.key == key) {
            if self.entries[pos].origin == FrameParamOrigin::Stored {
                return Some(std::mem::replace(&mut self.entries[pos].value, value));
            }
            let old = self.entries.remove(pos).value;
            self.entries.insert(
                0,
                FrameParamEntry {
                    key,
                    value,
                    origin: FrameParamOrigin::Stored,
                },
            );
            return Some(old);
        }
        self.entries.insert(
            0,
            FrameParamEntry {
                key,
                value,
                origin: FrameParamOrigin::Stored,
            },
        );
        None
    }

    /// Record a synthesized initial default value without adding it to the
    /// explicit `Stored` alist order.
    pub fn insert_initial_default(&mut self, key: Value, value: Value) -> Option<Value> {
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.key == key) {
            return Some(std::mem::replace(&mut entry.value, value));
        }
        self.entries.push(FrameParamEntry {
            key,
            value,
            origin: FrameParamOrigin::InitialDefault,
        });
        None
    }

    /// Append a `Stored` entry to the back (used when copying an already-ordered
    /// alist in forward order, mirroring GNU `Fcopy_alist`).
    pub fn push_stored_back(&mut self, key: Value, value: Value) {
        self.entries.push(FrameParamEntry {
            key,
            value,
            origin: FrameParamOrigin::Stored,
        });
    }

    pub fn remove(&mut self, key: &Value) -> Option<Value> {
        self.entries
            .iter()
            .position(|entry| entry.key == *key)
            .map(|pos| self.entries.remove(pos).value)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Value, &Value)> {
        self.entries.iter().map(|entry| (&entry.key, &entry.value))
    }

    pub fn iter_stored(&self) -> impl Iterator<Item = (&Value, &Value)> {
        self.entries
            .iter()
            .filter(|entry| entry.origin == FrameParamOrigin::Stored)
            .map(|entry| (&entry.key, &entry.value))
    }

    pub fn keys(&self) -> impl Iterator<Item = &Value> {
        self.entries.iter().map(|entry| &entry.key)
    }

    pub fn values(&self) -> impl Iterator<Item = &Value> {
        self.entries.iter().map(|entry| &entry.value)
    }
}

impl<'a> IntoIterator for &'a FrameParamAlist {
    type Item = (&'a Value, &'a Value);
    type IntoIter = std::vec::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries
            .iter()
            .map(|entry| (&entry.key, &entry.value))
            .collect::<Vec<_>>()
            .into_iter()
    }
}

impl IntoIterator for FrameParamAlist {
    type Item = (Value, Value);
    type IntoIter = std::vec::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries
            .into_iter()
            .map(|entry| (entry.key, entry.value))
            .collect::<Vec<_>>()
            .into_iter()
    }
}

/// State owned exclusively by a live top-level native OS window.
///
/// Attached to [`Frame`] as `Option<NativeWindowState>` only while the frame
/// owns a live top-level native OS window; absent (`None`) on non-GUI frames,
/// detached frames, and child frames drawn inside a parent window, making
/// stale native-window decorations on child frames unrepresentable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NativeWindowState {
    insets: neovm_value::display_vocab::NativeFrameInsets,
}

impl NativeWindowState {
    /// Native OS window-manager decoration insets in logical Emacs pixels
    /// between the outer native window and the frame's content rectangle.
    pub const fn insets(self) -> neovm_value::display_vocab::NativeFrameInsets {
        self.insets
    }
}

/// Host-side reparenting progress for a GUI frame whose `parent-frame`
/// parameter changed.
///
/// Lisp commits `Frame::parent_frame` before invoking host effects. Tracking
/// the host-side state separately ensures that if teardown, re-realization, or
/// post-realize window synchronization fails or is interrupted across a parked
/// worker hop, a retry resumes from the exact last completed host step rather
/// than stranding the frame without a window or repeating completed steps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GuiFrameHostParentState {
    /// Host representation and post-transition properties match
    /// [`Frame::parent_frame`].
    #[default]
    Synced,
    /// Lisp `Frame::parent_frame` changed, and the previous host representation
    /// (native window when `previous_parent` is `None`, child overlay when
    /// `Some`) has not yet been torn down.
    NeedsTeardown { previous_parent: Option<FrameId> },
    /// The previous host representation has been torn down; installing the new
    /// representation (`Realize` for top-level or `ShowChild` for visible
    /// child) is still pending.
    Detached { previous_parent: Option<FrameId> },
    /// Top-level `Realize` succeeded; `Position`, alpha, NS chrome, and
    /// focus-redirect synchronization still need to complete.
    NeedsTopLevelSync { previous_parent: Option<FrameId> },
    /// Native window or child overlay is in place; `sync_gui_frame_focus_redirects`
    /// still needs to complete.
    NeedsFocusRedirectSync { previous_parent: Option<FrameId> },
}

/// A frame (top-level window/screen).
pub struct Frame {
    /// GNU `f->change_stamp`: the epoch bumped each time the window change
    /// functions run.  Starts at `FIRST` rather than "unset" because GNU's is
    /// already non-zero by the time any Lisp can observe it, which is what
    /// makes a window created afterwards (stamp 0) compare unequal.
    pub change_stamp: ChangeStamp,
    pub id: FrameId,
    /// GNU `struct frame.name`: a Lisp string used for resources and default
    /// title fallback.
    pub name: Value,
    /// GNU `struct frame.explicit_name`: whether the frame name came from an
    /// explicit Lisp-side parameter rather than an auto-generated `F<num>`
    /// fallback.
    pub explicit_name: bool,
    /// Bits of `LFaceAttr` the user set on this frame's default face.
    /// A value written by opening the frame font is not one of these, so a
    /// later font can replace it. The base face value is not recorded either,
    /// so an explicit `normal` stays distinct from the unset default.
    pub explicit_default_font_attrs: u32,
    /// GNU `struct frame.default_face_done_p`: whether this frame's default
    /// face has been realized once.  `realize_default_face` passes it to
    /// `set_lface_from_font` as FORCE_P, so the first realization fills only
    /// unspecified slots while every later one replaces all font-derived
    /// slots with the opened frame font's values.  `set_font_frame_param`
    /// clears it before `gui_set_font`'s recompute (src/xfaces.c:3974,6029),
    /// which makes that immediate realization non-forcing and the next
    /// redisplay realization forcing.
    pub default_face_done: bool,
    /// GNU `FRAME_FONT (f)` (`src/frame.h`): the live opened font object
    /// installed on this graphical frame by `gui_set_font` / `x_new_font`.
    /// Distinct from `(frame-parameter f 'font-parameter)`, which stores the
    /// user's font request and is cleared on face-provided font changes
    /// (`src/xfaces.c:3976-3979`, `src/frame.c:5690`).
    pub frame_font: Option<Value>,
    /// This frame's automatic fontset (`fontset_from_font`). Absent on a TTY
    /// frame and until the frame font is an opened font object.
    pub frame_fontset: Option<FrameFontset>,
    /// GNU `f->font_driver_list`: the port's registered font drivers, each on
    /// or off.  Empty on a terminal frame.
    pub font_drivers: neovm_value::font_driver::FrameFontDrivers,
    /// GNU `struct frame.icon_name`: explicit icon name, or nil.
    pub icon_name: Value,
    /// GNU `struct frame.focus_frame`: frame receiving this frame's keystrokes,
    /// or nil when focus is not redirected.
    pub focus_frame: Value,
    /// GNU `struct frame.parent_frame`: parent frame for child frames, or nil.
    pub parent_frame: Value,
    /// Host-side reparenting progress relative to [`Self::parent_frame`].
    pub host_parent_state: GuiFrameHostParentState,
    /// Monotonic generation bumped on every `parent-frame` change so an older
    /// parked worker hop cannot overwrite a newer completed transition.
    pub host_parent_epoch: u64,
    /// Terminal owner id for GNU `frame-terminal` / terminal lifecycle.
    /// Private so that every change goes through
    /// [`FrameManager::move_frame_to_terminal`], which keeps the input
    /// producers' frame-to-terminal table current.
    terminal_id: u64,
    /// GNU `FRAME_INITIAL_P`: bootstrap placeholder frame that exists before
    /// a real terminal or window-system frame is installed.
    pub initial: bool,
    pub creation_phase: FrameCreationPhase,
    /// This frame's window tree.
    ///
    /// Private: reach the root through [`Frame::root_window`] and windows
    /// through [`Frame::find_window`], so that how the tree is stored stays
    /// inside [`WindowTree`].
    pub tree: WindowTree,
    /// The selected (active) window.
    pub selected_window: WindowId,
    /// The previously-selected window. GNU stores this as
    /// `frame->old_selected_window` and returns it from
    /// `frame-old-selected-window` (`src/frame.c`). Window audit
    /// Critical 8 in `drafts/window-system-audit.md` flagged the
    /// builtin as a stub returning nil because this field did not
    /// exist; the builtin now reads it.
    ///
    /// Initialized to `None` (nil) on a fresh frame to match GNU
    /// `make_frame_without_minibuffer`, then set to whichever
    /// window was previously selected on every `select-window`,
    /// `set-frame-selected-window`, and `set-window-configuration`
    /// transition.
    pub old_selected_window: Option<WindowId>,
    /// Minibuffer window (always a leaf).
    pub minibuffer_window: Option<WindowId>,
    /// Storage for the minibuffer leaf, which is not part of the split tree.
    pub minibuffer_leaf: Option<Window>,
    /// Frame pixel dimensions.
    pub width: u32,
    pub height: u32,
    /// Physical device pixels per logical Emacs pixel for this native frame.
    /// TTY and X11 frames use 1.0; Wayland can publish fractional values.
    pub device_scale_factor: f64,
    /// Pixel/cell position of the frame on its display, or relative to its
    /// parent for child frames.
    pub left_pos: i64,
    pub top_pos: i64,
    /// State owned exclusively by this frame's live top-level native OS window.
    ///
    /// Private: managed through [`Frame::apply_host_native_frame_insets`],
    /// [`Frame::clear_native_window_insets`], [`Frame::finish_host_parent_teardown`],
    /// and [`Frame::set_window_system`] so child and detached frames cannot
    /// retain stale native-window state.
    native_window: Option<NativeWindowState>,
    /// The frame's output method: the internal kind the backend installed,
    /// never the mutable Lisp-visible `window-system` frame parameter.
    ///
    /// GNU's `Fwindow_system` derives its answer from the frame's output
    /// method alone (src/frame.c:415-436); writing the Lisp parameter does
    /// not change it. [`Frame::set_window_system`] is the only writer.
    pub window_system: Option<Value>,
    /// Native display connection plus the X display inherited by child
    /// processes. These differ for a Wayland frame running alongside
    /// Xwayland, just as GNU's PGTK backend distinguishes its GDK display from
    /// the `DISPLAY` exported to subprocesses.
    pub display_identity: FrameDisplayIdentity,
    /// Frame parameters.
    ///
    /// Window audit Medium 12 in
    /// `drafts/window-system-audit.md`: GNU's
    /// `Fset_frame_parameter` calls into the per-toolkit
    /// backend (`x_set_*`, `pgtk_set_*`, etc.) for each parameter
    /// class (position, size, fonts, fullscreen, scroll bars).
    /// neomacs writes to this HashMap unconditionally, so a
    /// `(modify-frame-parameters f '((width . 100)))` call
    /// updates the parameter alist but does not always reach the
    /// active display backend. Wiring the dispatch is tracked as
    /// audit Phase 6.
    pub parameters: FrameParamAlist,
    /// Accepted GUI opacity, independent of the raw Lisp parameter alist.
    /// GNU stores a new raw value before its handler can signal an error.
    pub background_alpha: f32,
    pub frame_alpha: [f32; 2],
    /// Accepted per-frame backdrop blur override (`backdrop-blur`, `backdrop-blur-radius`).
    pub backdrop_blur: FrameBackdropBlurOverride,
    /// Independently accepted `backdrop-blur` parameter so an invalid raw value
    /// in one parameter can never poison subsequent valid updates to the other.
    backdrop_blur_param: BackdropBlurParamValue,
    /// Independently accepted `backdrop-blur-radius` parameter.
    backdrop_blur_radius_param: Option<BlurRadius>,
    /// Whether the frame is visible, iconified, or invisible.
    pub visibility: FrameVisibility,
    /// Whether the mouse pointer on this frame is currently visible or hidden
    /// while typing (GNU `f->pointer_invisible`, `src/frame.h:437`).
    pub pointer_visibility: FramePointerVisibility,
    /// Whether the menu / tab / tool bars are actually displayed and therefore
    /// occupy rows of the window text area (mirrors GNU realizing
    /// `FRAME_MENU_BAR_LINES` into `FRAME_TOP_MARGIN` only on a shown frame).
    /// Set on interactively displayed frames; left false for non-displayed
    /// frames (e.g. `--batch`), so window-edge coordinates match GNU there.
    pub displays_chrome: bool,
    /// GNU `struct frame.title`: explicit title override, or nil.
    pub title: Value,
    /// Retained projection policy, including while this frame is unselected.
    pub gui_bar_presentation: GuiBarPresentation,
    /// Menu bar height in pixels.
    pub menu_bar_height: u32,
    /// Stored tool-bar height in pixels. Layout and Lisp geometry report
    /// [`Self::reserved_tool_bar_height`], which drops this value on Linux
    /// only while [`ToolkitToolBar::Unallocated`] records that an explicit
    /// size left the bar out of the host window.
    pub tool_bar_height: u32,
    /// Linux toolkit allocation for this frame. See [`ToolkitToolBar`].
    pub toolkit_tool_bar: ToolkitToolBar,
    /// Native input focus for a window-system frame. See [`FrameDisplayFocus`].
    pub display_focus: FrameDisplayFocus,
    /// The glyph rectangle the pointer was last seen on (GNU
    /// `dpyinfo->last_mouse_glyph` while `last_mouse_glyph_frame` is this
    /// frame) and GNU's `f->mouse_moved`.
    pub mouse_motion: crate::emacs_core::eval::data::command_loop::FrameMouseMotion,
    /// GNU `f->n_tool_bar_items` survives `free_frame_tool_bar`
    /// (`gtkutil.c:6168-6206`). A later positive line count calls
    /// `update_frame_tool_bar` immediately (`xfns.c:1902-1908`), and that
    /// update packs when the count is still non-zero (`gtkutil.c:6149-6155`).
    /// This flag is that surviving count. It starts false, so a frame that
    /// has never packed a bar stays unallocated.
    pub tool_bar_items_packed: bool,
    /// GNU `f->garbaged` (`src/frame.h:1173`, `src/xdisp.c:17971-17973`):
    /// cleared by `clear_garbaged_frames` at the start of a redisplay pass;
    /// if set again mid-pass (e.g. toolkit toolbar/scrollbar realization or
    /// frame resize), `redisplay_internal` retries from `retry:` before
    /// updating the frame or clearing `windows_or_buffers_changed`.
    pub garbaged: bool,
    /// GNU `f->redisplay` (`src/xdisp.c:879`, `src/dispnew.c:3234`,
    /// `src/xdisp.c:18054-18067`): set by `fset_redisplay` (e.g. `redraw-frame`,
    /// `redraw-display`, face/frame invalidation). If raised mid-pass during a
    /// single-window pass, `redisplay_internal` upgrades to cause 50 and retries.
    pub redisplay_requested: bool,
    /// Last realized Linux toolkit scroll-bar rectangles per non-minibuffer
    /// leaf window (`(window_id, vertical_rect, horizontal_rect)`). Mirrors
    /// GNU `XTset_vertical_scroll_bar` / `xg_update_scrollbar_pos`
    /// (`src/xterm.c:17004-17050`, `src/gtkutil.c:4766, 4871`), which calls
    /// `SET_FRAME_GARBAGED` when a toolkit scroll bar is created, moved,
    /// resized, or removed.
    pub toolkit_scroll_bars: Vec<(
        WindowId,
        Option<(i32, i32, i32, i32)>,
        Option<(i32, i32, i32, i32)>,
    )>,
    /// Compact bar height in pixels.
    pub compact_bar_height: u32,
    /// Tab bar height in pixels.
    pub tab_bar_height: u32,
    /// Default font size in pixels.
    pub font_pixel_size: f32,
    /// Default character width.
    pub char_width: f32,
    /// Default character height.
    pub char_height: f32,
    /// The default font's ascent in pixels: how far the text baseline sits
    /// below the top of a character cell.
    ///
    /// GNU's `FONT_BASE` for the frame's default face font (`FRAME_BASELINE` is
    /// `char_height`-relative, not a pixel count).  A row's height is
    /// `max (ascent) + max (descent)` over the elements on it
    /// (`move_it_in_display_line_to`, src/xdisp.c:11203-11207; the image branch
    /// is `produce_image_glyph`, src/xdisp.c:32447-32463), so a display element
    /// that rises above the baseline -- an image with `:ascent 100` -- needs
    /// this number to be measurable at all.  Without it the frame carried only
    /// the cell's *total* height and every consumer had to guess the split.
    ///
    /// Terminal frames keep the cell convention `descent = 0` that
    /// `neovm_bridge` uses for them (`font_ascent = char_height`); they display
    /// no images, so the split is unobservable there.
    pub font_ascent: f32,
    /// Logical GUI resize requested via frame parameters but not yet committed
    /// to the live host window.
    pub pending_gui_resize: Option<PendingGuiResize>,
    /// Delayed native frame resize queued by `change_frame_size(..., delay = true)`
    /// (GNU `f->new_size_p` + `(f->new_width, f->new_height)` at `src/dispnew.c:6710-6713`).
    pub pending_delayed_size_change: Option<PendingDelayedFrameResize>,
    /// Explicit TTY device grid size (`FrameCols`/`FrameRows` in GNU
    /// `src/frame.c:1053,1088`), updated by non-`pretend` `set-frame-size`,
    /// `set-frame-width`, and `set-frame-height` on a live top-level TTY
    /// frame and cleared when a physical terminal resize is applied.
    pub tty_device_size: Option<TtyDeviceSize>,
    /// The size the windows of a batch session's frame are laid out to once
    /// `set-frame-size`, `set-frame-width` or `set-frame-height` has run.
    /// `width` and `height` keep the size GNU goes on reporting for it.
    pub undisplayed_text_size: Option<UndisplayedTextSize>,
    /// Monotonic owner-local serial; clearing or rejecting intent never resets it.
    last_gui_resize_request_id: Option<GuiResizeRequestId>,
    /// Authoritative last-redisplay geometry keyed by live leaf window.
    ///
    /// Window audit Medium 10 / Medium 11 in
    /// `drafts/window-system-audit.md`: GNU keeps `change_stamp`,
    /// `use_time`, `sequence_number`, `old_pixel_width`,
    /// `old_pixel_height`, `old_body_pixel_width`,
    /// `old_body_pixel_height`, and `old_buffer` directly on
    /// `struct window`. neomacs centralizes the redisplay-time
    /// geometry inside `presentation_state` and the change-detection
    /// state inside `window_hook_record`. The fields below are the
    /// neomacs-side equivalents — adding the GNU names verbatim is
    /// tracked as future work in the audit's Phase 4 plan.
    pub presentation_state: FramePresentationState,
    /// Latest completed layout output used for incremental redisplay and GNU
    /// output bookkeeping. This cache is not renderer-active geometry.
    ///
    /// Crate-private. Other crates update it through the methods below, so a
    /// Lisp geometry reader cannot name the field. The publication guard
    /// allowlists each remaining reader as an exact item.
    pub(crate) redisplay_cache: HashMap<WindowId, std::sync::Arc<WindowDisplaySnapshot>>,
    /// Measured viewport snapshot carried forward across consecutive scrolls
    /// when no redisplay has run between them (burst / key-repeat scrolling).
    /// Never substitutes for `redisplay_cache` (retained presentation / matrix);
    /// invalidated automatically by `WindowDisplaySnapshotFreshness` and cleared
    /// whenever `redisplay_cache` is replaced or removed.
    ///
    /// Crate-private, like `redisplay_cache`. Other crates go through
    /// [`Frame::shared_scroll_carried_snapshot`], [`Frame::set_scroll_carried_snapshot`],
    /// and [`Frame::clear_scroll_carried_cache`].
    pub(crate) scroll_carried_cache: HashMap<WindowId, std::sync::Arc<WindowDisplaySnapshot>>,
    /// Exact accepted TTY frame-pool numeric cells, independent of a leaf's
    /// surviving redisplay cache. One frame mutator replaces a fully initialized
    /// Arc only at validated presentation prepare; concurrent readers retain
    /// immutable numeric views through the existing publication transport.
    /// Query-only layouts never publish new pool observations. Typed allocation
    /// adjustments update only TEXT current-row admission, preserving physical cells.
    pub tty_posn_pool: Option<Arc<TtyPosnCurrentOwner>>,
    /// GNU preserves pool-backed topology only when the accepted tree has no margins.
    pub tty_posn_pool_can_repartition: bool,
    /// Last recorded redisplay state for GNU window change hooks.
    pub window_hook_record: FrameWindowHookRecord,
    /// GNU `frame-window-state-change` flag.
    pub window_state_change: bool,
    /// Real frame-local Lisp face hash table, mirroring GNU `frame->face_hash_table`.
    pub face_hash_table: Value,
    /// Derived realization state, owned by this frame's exclusive mutator.
    pub face_realization: super::face::FrameFaceRealizationCache,
    /// Per-frame realized Lisp faces, mirroring GNU's `frame->face_hash_table`
    /// runtime surface for renderer-facing consumers.
    /// GNU `struct frame.z_order`: stacking order among sibling child frames.
    pub z_order: i32,
    /// Whether a child frame suppresses the TTY decoration border.
    pub undecorated: bool,
    /// Non-focusable frame hint.  The TTY path stores it for Lisp-visible
    /// parameter parity; input focus policy is handled elsewhere.
    pub no_accept_focus: bool,
    /// Unsplittable frame hint.
    pub no_split: bool,
    /// GNU `struct frame.buffer_list`: buffers most-recently shown in this
    /// frame, in most-recently-shown-first order.  Updated by
    /// `bury-buffer-internal` and cleaned up on buffer kill.
    pub buffer_list: Vec<BufferId>,
    /// GNU `struct frame.buried_buffer_list`: buffers buried in this frame,
    /// in most-recently-buried-first order.  Updated by
    /// `bury-buffer-internal` and cleaned up on buffer kill.
    pub buried_buffer_list: Vec<BufferId>,
}

/// Numeric geometry fields preserved on a dead `struct frame` in GNU Emacs.
///
/// GNU `delete_frame` clears `f->terminal` (src/frame.c:2940) without zeroing
/// the frame's stored dimension/border/divider slots, so `decode_any_frame`
/// accessors (`frame-char-width`, `frame-native-width`, `frame-text-cols`,
/// `frame-scroll-bar-width`, `frame-internal-border-width`, etc.) keep
/// reporting the frame's last live values after deletion.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DeletedFrameGeometry {
    pub char_height: i64,
    pub char_width: i64,
    pub native_width: i64,
    pub native_height: i64,
    pub text_cols: i64,
    pub text_lines: i64,
    pub total_cols: i64,
    pub total_lines: i64,
    pub text_width: i64,
    pub text_height: i64,
    pub scroll_bar_width: i64,
    pub scroll_bar_height: i64,
    pub fringe_width: i64,
    pub child_frame_border_width: i64,
    pub internal_border_width: i64,
    pub right_divider_width: i64,
    pub bottom_divider_width: i64,
}

impl DeletedFrameGeometry {
    fn from_frame_basic(frame: &Frame) -> Self {
        let char_height = frame.char_height.max(1.0) as i64;
        let char_width = frame.char_width.max(1.0) as i64;
        let total_cols = if frame.effective_window_system().is_some() {
            ((frame.width as f32) / frame.char_width.max(1.0))
                .floor()
                .max(1.0) as i64
        } else {
            frame.width as i64
        };
        let total_lines = if frame.effective_window_system().is_some() {
            ((frame.height as f32) / frame.char_height.max(1.0))
                .floor()
                .max(1.0) as i64
        } else {
            frame.height as i64
        };
        Self {
            char_height,
            char_width,
            native_width: if frame.effective_window_system().is_some() {
                frame.width as i64
            } else {
                total_cols
            },
            native_height: if frame.effective_window_system().is_some() {
                frame.height as i64
            } else {
                total_lines
            },
            text_cols: total_cols,
            text_lines: total_lines,
            total_cols,
            total_lines,
            text_width: if frame.effective_window_system().is_some() {
                frame.width as i64
            } else {
                total_cols
            },
            text_height: if frame.effective_window_system().is_some() {
                frame.height as i64
            } else {
                total_lines
            },
            scroll_bar_width: 0,
            scroll_bar_height: 0,
            fringe_width: frame.total_fringe_width(),
            child_frame_border_width: 0,
            internal_border_width: 0,
            right_divider_width: 0,
            bottom_divider_width: 0,
        }
    }
}

/// Immutable post-deletion state kept for a frame after it leaves the live map.
///
/// GNU `delete_frame` clears `f->terminal` (frame.c:2940) and does not
/// touch `output_method`, `selected_window`, or the frame's numeric geometry
/// slots. `Fframep` (frame.c:300-316), `Fwindow_system` (frame.c:415-447),
/// `Fwindow_list` (window.c:3056-3076), and the `decode_any_frame` geometry
/// accessors (frame.c:4345-4544) still read those fields, while `frame-live-p`
/// and `frame-parameter(s)` observe `!FRAME_LIVE_P` and return `nil`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeletedFrameTombstone {
    output: DeletedFrameOutput,
    selected_window: WindowId,
    geometry: DeletedFrameGeometry,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DeletedFrameOutput {
    Text,
    Window(WindowSystemKind),
}

impl DeletedFrameTombstone {
    /// Text tombstone for an eval-crate test that arms a deleted frame
    /// without the display frame builder.
    #[cfg(test)]
    pub(crate) fn text_for_test() -> Self {
        Self {
            output: DeletedFrameOutput::Text,
            selected_window: WindowId(0),
            geometry: DeletedFrameGeometry::default(),
        }
    }

    fn from_frame(frame: &Frame, geometry: Option<DeletedFrameGeometry>) -> Self {
        let output = match frame
            .effective_window_system()
            .and_then(|value| WindowSystemKind::from_symbol_value(&value))
        {
            Some(kind) => DeletedFrameOutput::Window(kind),
            None => DeletedFrameOutput::Text,
        };
        Self {
            output,
            selected_window: frame.selected_window,
            geometry: geometry.unwrap_or_else(|| DeletedFrameGeometry::from_frame_basic(frame)),
        }
    }

    fn lisp_value(self) -> Value {
        match self.output {
            DeletedFrameOutput::Text => Value::T,
            DeletedFrameOutput::Window(kind) => Value::symbol(kind.name()),
        }
    }

    /// GNU `Fwindow_system` (src/frame.c:438-446): `nil` for a text frame,
    /// the window-system symbol for a graphical frame.
    pub fn window_system_value(self) -> Option<Value> {
        match self.output {
            DeletedFrameOutput::Text => None,
            DeletedFrameOutput::Window(kind) => Some(Value::symbol(kind.name())),
        }
    }

    pub fn selected_window(self) -> WindowId {
        self.selected_window
    }

    pub fn geometry(self) -> DeletedFrameGeometry {
        self.geometry
    }
}

pub struct FrameManager {
    pub frames: HashMap<FrameId, Frame>,
    /// Called on each newly built Frame before it is inserted. The Lisp
    /// layer injects xfaces::init_frame_lisp_faces here (GNU calls
    /// init_frame_faces from the frame.c creation paths, not make_frame);
    /// display-side FrameManagers leave it unset.
    pub frame_init_hook: Option<fn(&mut Frame)>,
    pub selected: Option<FrameId>,
    /// GNU's `tty_display_info::top_frame`, indexed by terminal identity.
    /// A process has one globally selected frame, but every text terminal must
    /// remember which root frame owns its display while another terminal is
    /// selected.
    pub terminal_top_frames: HashMap<u64, FrameId>,
    pub next_frame_id: u64,
    pub last_tty_frame_name: Option<TtyFrameNameOrdinal>,
    pub next_window_id: u64,
    pub(crate) window_sequence_origin: WindowSequenceOrigin,
    pub old_selected_window: Option<WindowId>,
    /// Windows that were live and have been deleted, with the buffer each was
    /// showing when it went.
    ///
    /// GNU keeps the deleted window object itself and sets `w->old_buffer` from
    /// `w->contents` in `Fdelete_window_internal` (`src/window.c`), which is
    /// what lets `window-old-buffer` still answer for it.  neomacs drops the
    /// window from the tree, so the buffer has to be recorded here instead --
    /// a set of ids alone cannot answer the question.
    pub deleted_windows: HashMap<WindowId, DeletedWindowRecord>,
    /// Output method of each deleted frame, keyed by the frame id the Lisp
    /// object still carries. Live lookup does not consult this map.
    pub deleted_frames: HashMap<FrameId, DeletedFrameTombstone>,
    pub deleted_window_parameters: HashMap<WindowId, WindowParameters>,
    pub window_select_count: i64,
    pub next_navigation_intent_generation: std::num::NonZeroU64,
    pub pending_content_transition_intents: PendingContentTransitionIntents,
    /// Monotonic identity of the live window-tree topology. Structural edits
    /// are rare and pay the increment; redisplay can then reject a stale leaf
    /// plan in O(1) after arbitrary Lisp callbacks.
    pub window_topology_generation: u64,
    /// Platform logical color map populated once per graphical connection open
    /// (e.g. Win32 `Control Panel\Colors` `"System*"` entries).
    pub platform_colors: std::sync::Arc<neomacs_display_protocol::PlatformColorMap>,
    /// Which terminal each live frame is on, shared with the input
    /// producers' store-time quit check (GNU `FRAME_KBOARD`,
    /// `src/keyboard.c:3786-3811`).  Written only by [`Self::adopt_frame`],
    /// [`Self::move_frame_to_terminal`] and frame deletion.
    frame_terminals: FrameTerminals,
    /// Deleted window ids currently armed as GC ephemerons. Their entries stay
    /// in `deleted_windows` and `deleted_window_parameters` so Lisp can read
    /// and update them during concurrent mark; only armed ids are skipped by
    /// [`Self::trace_roots`].
    armed_deleted_windows: HashSet<WindowId>,
}

// --- E5-FM-6b snapshot/record impls (stage-4 W2/E5) ---

impl DisplayPointSnapshot {
    /// The column a coordinate query reports for a click that resolved here.
    ///
    /// GNU keeps counting columns once the click is past the display element
    /// its walk came to rest on. `buffer_posn_from_coords` closes with
    ///
    /// ```c
    ///   x1 = max (0, it.current_x + it.pixel_width);
    ///   if (to_x > x1)
    ///     it.hpos += (to_x - x1) / WINDOW_FRAME_COLUMN_WIDTH (w);
    ///   *x = it.hpos;
    /// ```
    ///
    /// (src/dispnew.c:6428-6432), and every click in the empty area under a
    /// short buffer is past the end of a line. Measured, GNU Emacs 31.0.90,
    /// 80x24 pty, `"abcdef\nghijkl\n"`: column 40 of row 0 reports column 40
    /// and column 79 reports 79, both for buffer position 7.
    ///
    /// Inside a wide element the same answer arrives by the other route rather
    /// than by this one: GNU's per-glyph loop does `++it->hpos` for each column
    /// a TAB or a double-width character occupies (src/xdisp.c:10635-10637), so
    /// `it.hpos` is already the clicked column and `x1` is past it. Both routes
    /// land on the click, which is why this one formula reproduces both --
    /// measured, `"ab\tcd\t\n"` column 5, inside the TAB that starts at column
    /// 2: GNU answers `(3 (5 . 0) (5 . 0))`.
    ///
    /// `it.pixel_width` is taken as zero. That is GNU's value wherever the walk
    /// rests on a line terminator, because a newline sets `it->pixel_width =
    /// it->nglyphs = 0` (src/term.c:1673-1674), and on a row that drew nothing
    /// at all. It is not GNU's value on the last line of a buffer with no final
    /// newline, where the walk stopped because `get_next_display_element`
    /// failed and the field still holds the last glyph's width; that case is
    /// ledger 205's named residual.
    pub fn column_for_click(&self, click_x: i64, column_width: i64) -> i64 {
        let past_end = click_x.saturating_sub(self.x).max(0);
        self.col.saturating_add(past_end / column_width.max(1))
    }
}

impl DisplayRowEndSource {
    pub const fn is_buffer(self) -> bool {
        matches!(self, Self::Buffer | Self::BufferNewline)
    }

    pub const fn is_display_string(self) -> bool {
        matches!(self, Self::DisplayStringNewline | Self::DisplayStringWrap)
    }

    pub const fn is_overlay_string(self) -> bool {
        self.is_overlay_before_string() || self.is_overlay_after_string()
    }

    pub const fn is_overlay_before_string(self) -> bool {
        matches!(
            self,
            Self::OverlayBeforeString | Self::OverlayBeforeStringReplacement
        )
    }

    pub const fn is_overlay_after_string(self) -> bool {
        matches!(
            self,
            Self::OverlayAfterString | Self::OverlayAfterStringReplacement
        )
    }

    pub const fn continues_overlay_replacement(self) -> bool {
        matches!(
            self,
            Self::OverlayBeforeStringReplacement | Self::OverlayAfterStringReplacement
        )
    }
}

impl CompletedEobOverlayMotionExtent {
    /// Refuse a completion before the stream's first physical row rather than
    /// turning an invalid interval into a large unsigned distance.
    pub const fn from_physical_rows(
        anchor: LispCharPos1,
        first_row: usize,
        completion_row: usize,
    ) -> Option<Self> {
        match completion_row.checked_sub(first_row) {
            Some(following_rows) => Some(Self {
                anchor,
                following_rows,
            }),
            None => None,
        }
    }

    pub const fn anchor(self) -> LispCharPos1 {
        self.anchor
    }

    pub const fn following_rows(self) -> usize {
        self.following_rows
    }
}

impl PresentedWindowChromeString {
    pub fn new(
        area: PresentedWindowChromeArea,
        string_id: neomacs_display_protocol::glyph_matrix::GlyphStringId,
        object: neovm_value::tagged::transport::SharedRoot,
    ) -> Self {
        Self {
            area,
            string_id,
            object,
            glyphs: Arc::default(),
        }
    }

    /// The same string, shown by GLYPHS.
    #[must_use]
    pub fn with_glyphs(self, glyphs: Vec<ChromeStringGlyph>) -> Self {
        Self {
            glyphs: glyphs.into(),
            ..self
        }
    }

    pub const fn area(&self) -> PresentedWindowChromeArea {
        self.area
    }

    pub const fn string_id(&self) -> neomacs_display_protocol::glyph_matrix::GlyphStringId {
        self.string_id
    }

    /// The rooted string object; the evaluator materializes it.
    pub fn object(&self) -> &neovm_value::tagged::transport::SharedRoot {
        &self.object
    }

    /// Where the row shows the string, from left to right.
    pub fn glyphs(&self) -> &[ChromeStringGlyph] {
        &self.glyphs
    }

    /// Share one private vector lease across all areas of a window snapshot.
    /// Existing handles keep every child alive during allocation, and are
    /// replaced only after successful admission. An already shared lease is
    /// reused, including whole-window chrome reused from a previous frame.
    ///
    /// # Errors
    /// A missing installed heap, or a source belonging to another evaluator.
    pub fn coalesce_roots(
        sources: &mut [Self],
        evaluator: &crate::emacs_core::Context,
    ) -> Result<(), neovm_value::tagged::transport::SharedRootError> {
        for source in sources.iter() {
            let _local = evaluator.materialize(&source.object)?;
        }
        let roots: Vec<_> = sources.iter().map(|source| &source.object).collect();
        let replacement =
            neovm_value::tagged::transport::SharedRoot::coalesce_on_current_mutator(&roots)?;
        if let Some(replacement) = replacement {
            for (source, root) in sources.iter_mut().zip(replacement) {
                source.object = root;
            }
        }
        Ok(())
    }
}

/// Snapshot equality keeps GNU `equal` on the string objects, as when the
/// field held the raw value: an evaluator comparing two snapshots treats a
/// re-formatted, equal mode line as unchanged. Off the evaluator only object
/// identity is observable.
impl PartialEq for PresentedWindowChromeString {
    fn eq(&self, other: &Self) -> bool {
        self.area == other.area
            && self.string_id == other.string_id
            && self.glyphs == other.glyphs
            && (self.object.is_same_object(&other.object)
                || self
                    .object
                    .value_on_current_mutator()
                    .zip(other.object.value_on_current_mutator())
                    .is_some_and(|(left, right)| left == right))
    }
}

impl Eq for PresentedWindowChromeString {}

impl PresentedWindowChromeStrings {
    /// Borrow the immutable sources without copying their rooted handles.
    #[inline]
    pub fn as_slice(&self) -> &[PresentedWindowChromeString] {
        self.0.as_deref().unwrap_or(&[])
    }

    /// Test-support probe for whether a source vector is shared.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn is_allocated_for_test(&self) -> bool {
        self.0.is_some()
    }
}

impl From<Vec<PresentedWindowChromeString>> for PresentedWindowChromeStrings {
    fn from(sources: Vec<PresentedWindowChromeString>) -> Self {
        if sources.is_empty() {
            Self::default()
        } else {
            Self(Some(sources.into()))
        }
    }
}

impl AsRef<[PresentedWindowChromeString]> for PresentedWindowChromeStrings {
    fn as_ref(&self) -> &[PresentedWindowChromeString] {
        self.as_slice()
    }
}

impl std::ops::Deref for PresentedWindowChromeStrings {
    type Target = [PresentedWindowChromeString];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl PartialEq for PresentedWindowChromeStrings {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(left), Some(right)) => Arc::ptr_eq(left, right) || left == right,
            (None, Some(_)) | (Some(_), None) => false,
        }
    }
}

impl Eq for PresentedWindowChromeStrings {}

impl PresentedWindowDisplayStrings {
    /// Build a canonical, compacted immutable collection.
    ///
    /// Returns `Self::default()` (no allocation) when `glyphs` or `strings` is
    /// empty, sorts glyphs by `(row, x, col, buffer_pos)` for O(log n) lookup,
    /// and retains only strings referenced by at least one glyph in first-seen
    /// order so scrolled-off strings are released and snapshot equality stays
    /// canonical across full, worker, and incremental paths.
    pub fn new(
        strings: Vec<neovm_value::tagged::transport::SharedRoot>,
        glyphs: Vec<PresentedDisplayStringGlyph>,
    ) -> Self {
        Self::with_margins(strings, glyphs, Vec::new())
    }

    /// [`Self::new`], with the strings that the margins show.
    pub fn with_margins(
        strings: Vec<neovm_value::tagged::transport::SharedRoot>,
        mut glyphs: Vec<PresentedDisplayStringGlyph>,
        mut margins: Vec<PresentedMarginString>,
    ) -> Self {
        if strings.is_empty() || (glyphs.is_empty() && margins.is_empty()) {
            return Self::default();
        }
        glyphs.sort_by_key(|glyph| (glyph.row, glyph.x, glyph.col, glyph.buffer_pos));
        margins.sort_by_key(|margin| (margin.row, margin.source.index()));
        // A row that was taken back to a checkpoint numbers its sources again
        // from there, so the last string of a source is the one shown.
        margins.dedup_by(|later, kept| {
            let same = (later.row, later.source) == (kept.row, kept.source);
            if same {
                *kept = *later;
            }
            same
        });
        let mut remap = vec![u32::MAX; strings.len()];
        let mut compact_strings: Vec<neovm_value::tagged::transport::SharedRoot> = Vec::new();
        let mut compacted = |old: u32| -> Option<u32> {
            let old = old as usize;
            let candidate = strings.get(old)?;
            if remap[old] == u32::MAX {
                let existing = compact_strings
                    .iter()
                    .position(|root| root.is_same_object(candidate));
                remap[old] = match existing {
                    Some(idx) => idx as u32,
                    None => {
                        compact_strings.push(candidate.clone());
                        (compact_strings.len() - 1) as u32
                    }
                };
            }
            Some(remap[old])
        };
        glyphs.retain_mut(|glyph| {
            compacted(glyph.string_index)
                .map(|index| glyph.string_index = index)
                .is_some()
        });
        margins.retain_mut(|margin| {
            compacted(margin.string_index)
                .map(|index| margin.string_index = index)
                .is_some()
        });
        if compact_strings.is_empty() {
            return Self::default();
        }
        Self(Some(Arc::new(PresentedWindowDisplayStringsInner {
            strings: compact_strings.into_boxed_slice(),
            glyphs: glyphs.into_boxed_slice(),
            margins: margins.into_boxed_slice(),
        })))
    }

    /// Share one private vector lease across all `'display` strings of a window
    /// snapshot, matching [`PresentedWindowChromeString::coalesce_roots`].
    pub fn coalesce_roots(
        strings: &mut [neovm_value::tagged::transport::SharedRoot],
        evaluator: &crate::emacs_core::Context,
    ) -> Result<(), neovm_value::tagged::transport::SharedRootError> {
        if strings.is_empty() {
            return Ok(());
        }
        for root in strings.iter() {
            let _local = evaluator.materialize(root)?;
        }
        let roots: Vec<_> = strings.iter().collect();
        let replacement =
            neovm_value::tagged::transport::SharedRoot::coalesce_on_current_mutator(&roots)?;
        if let Some(replacement) = replacement {
            for (slot, root) in strings.iter_mut().zip(replacement) {
                *slot = root;
            }
        }
        Ok(())
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    #[inline]
    pub fn strings(&self) -> &[neovm_value::tagged::transport::SharedRoot] {
        self.0.as_deref().map_or(&[], |inner| &inner.strings)
    }

    #[inline]
    pub fn glyphs(&self) -> &[PresentedDisplayStringGlyph] {
        self.0.as_deref().map_or(&[], |inner| &inner.glyphs)
    }

    #[inline]
    pub fn margins(&self) -> &[PresentedMarginString] {
        self.0.as_deref().map_or(&[], |inner| &inner.margins)
    }

    /// The string that ROW's string source SOURCE is in a margin.
    pub fn margin_string(
        &self,
        row: i64,
        source: neomacs_display_protocol::glyph_matrix::GlyphStringSourceId,
    ) -> Option<&neovm_value::tagged::transport::SharedRoot> {
        let inner = self.0.as_deref()?;
        let found = inner
            .margins
            .binary_search_by_key(&(row, source.index()), |margin| {
                (margin.row, margin.source.index())
            })
            .ok()?;
        inner
            .strings
            .get(usize::try_from(inner.margins[found].string_index).ok()?)
    }

    /// Look up the `(SharedRoot, charpos)` pair for a resolved text-area
    /// display point coordinate.
    pub fn lookup(
        &self,
        row: i64,
        x: i64,
        col: i64,
        buffer_pos: LispCharPos1,
    ) -> Option<(&neovm_value::tagged::transport::SharedRoot, u32)> {
        let inner = self.0.as_deref()?;
        let key = (row, x, col, buffer_pos);
        let idx = inner
            .glyphs
            .partition_point(|glyph| (glyph.row, glyph.x, glyph.col, glyph.buffer_pos) < key);
        let glyph = inner.glyphs.get(idx)?;
        if (glyph.row, glyph.x, glyph.col, glyph.buffer_pos) != key {
            return None;
        }
        let root = inner.strings.get(glyph.string_index as usize)?;
        Some((root, glyph.charpos))
    }

    /// Retain and transform glyphs (for example across scroll row remapping or
    /// buffer-position shifts), automatically compacting unreferenced strings.
    ///
    /// ROW says where a row went, or `None` when it is gone.
    pub fn map_rows(&self, row: impl FnMut(i64) -> Option<i64>) -> Self {
        self.map_rows_and_positions(row, |pos| pos)
    }

    /// [`Self::map_rows`] for rows whose buffer text moved too: POSITION says
    /// where a buffer position went.
    pub fn map_rows_and_positions(
        &self,
        mut row: impl FnMut(i64) -> Option<i64>,
        mut position: impl FnMut(LispCharPos1) -> LispCharPos1,
    ) -> Self {
        let Some(inner) = self.0.as_deref() else {
            return Self::default();
        };
        let glyphs: Vec<_> = inner
            .glyphs
            .iter()
            .filter_map(|glyph| {
                Some(PresentedDisplayStringGlyph {
                    row: row(glyph.row)?,
                    buffer_pos: position(glyph.buffer_pos),
                    ..*glyph
                })
            })
            .collect();
        let margins: Vec<_> = inner
            .margins
            .iter()
            .filter_map(|margin| {
                Some(PresentedMarginString {
                    row: row(margin.row)?,
                    ..*margin
                })
            })
            .collect();
        if glyphs.is_empty() && margins.is_empty() {
            return Self::default();
        }
        Self::with_margins(inner.strings.to_vec(), glyphs, margins)
    }

    /// The strings of rows taken from several collections: each part is a
    /// collection, one of its rows, and the row that one becomes.
    pub fn spliced(parts: &[(&Self, i64, i64)]) -> Self {
        let mut strings: Vec<neovm_value::tagged::transport::SharedRoot> = Vec::new();
        let mut glyphs = Vec::new();
        let mut margins = Vec::new();
        let mut bases: Vec<(*const PresentedWindowDisplayStringsInner, u32)> = Vec::new();
        for &(source, from, to) in parts {
            let Some(inner) = source.0.as_ref() else {
                continue;
            };
            let key = Arc::as_ptr(inner);
            let base = match bases.iter().find(|(seen, _)| *seen == key) {
                Some(&(_, base)) => base,
                None => {
                    let Ok(base) = u32::try_from(strings.len()) else {
                        continue;
                    };
                    strings.extend(inner.strings.iter().cloned());
                    bases.push((key, base));
                    base
                }
            };
            let first = inner.glyphs.partition_point(|glyph| glyph.row < from);
            glyphs.extend(
                inner.glyphs[first..]
                    .iter()
                    .take_while(|glyph| glyph.row == from)
                    .map(|glyph| PresentedDisplayStringGlyph {
                        row: to,
                        string_index: glyph.string_index.saturating_add(base),
                        ..*glyph
                    }),
            );
            let first = inner.margins.partition_point(|margin| margin.row < from);
            margins.extend(
                inner.margins[first..]
                    .iter()
                    .take_while(|margin| margin.row == from)
                    .map(|margin| PresentedMarginString {
                        row: to,
                        string_index: margin.string_index.saturating_add(base),
                        ..*margin
                    }),
            );
        }
        Self::with_margins(strings, glyphs, margins)
    }

    /// Combine two immutable collections (for example a reused prefix and a
    /// prepared suffix), compacting and canonically sorting the result.
    pub fn merge(&self, other: &Self) -> Self {
        match (&self.0, &other.0) {
            (None, None) => Self::default(),
            (Some(_), None) => self.clone(),
            (None, Some(_)) => other.clone(),
            (Some(left), Some(right)) => {
                let Ok(base) = u32::try_from(left.strings.len()) else {
                    return self.clone();
                };
                let mut strings = Vec::with_capacity(left.strings.len() + right.strings.len());
                strings.extend(left.strings.iter().cloned());
                strings.extend(right.strings.iter().cloned());
                let mut glyphs = Vec::with_capacity(left.glyphs.len() + right.glyphs.len());
                glyphs.extend(left.glyphs.iter().copied());
                glyphs.extend(right.glyphs.iter().copied().map(|mut glyph| {
                    glyph.string_index = glyph.string_index.saturating_add(base);
                    glyph
                }));
                let mut margins = left.margins.to_vec();
                margins.extend(right.margins.iter().map(|margin| PresentedMarginString {
                    string_index: margin.string_index.saturating_add(base),
                    ..*margin
                }));
                Self::with_margins(strings, glyphs, margins)
            }
        }
    }
}

impl PartialEq for PresentedWindowDisplayStrings {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(left), Some(right)) => {
                Arc::ptr_eq(left, right)
                    || (left.glyphs == right.glyphs
                        && left.margins == right.margins
                        && left.strings.len() == right.strings.len()
                        && left.strings.iter().zip(&right.strings).all(|(a, b)| {
                            a.is_same_object(b)
                                || a.value_on_current_mutator()
                                    .zip(b.value_on_current_mutator())
                                    .is_some_and(|(lv, rv)| lv == rv)
                        }))
            }
            (None, Some(_)) | (Some(_), None) => false,
        }
    }
}

impl Eq for PresentedWindowDisplayStrings {}

impl WindowDisplaySnapshotFreshness {
    /// Certify that the recorded buffer identity, character/property ticks,
    /// and accessible/total char bounds still match `current`.
    ///
    /// Returns a [`PinnedBufferSpanProof`] required to soundly consult
    /// `WindowDisplaySnapshot::fontified_span_memo`.
    pub fn pin_buffer_span<'snap>(
        &'snap self,
        current: &Self,
    ) -> Option<super::layout_input::PinnedBufferSpanProof<'snap>> {
        (self.buffer.id == current.buffer.id
            && self.buffer.props_modified_tick == current.buffer.props_modified_tick
            && self.buffer.chars_modified_tick == current.buffer.chars_modified_tick
            && self.buffer.accessible_chars == current.buffer.accessible_chars
            && self.buffer.total_chars == current.buffer.total_chars)
            .then_some(super::layout_input::PinnedBufferSpanProof::new(self))
    }

    /// Exact pixel-placement change for a query over the same source rows.
    /// Unlike scroll-surface compatibility, this preserves point, start and
    /// redisplay revisions. The consumer must separately prove row coverage.
    pub fn query_vscroll_delta(&self, current: &Self) -> Option<i64> {
        self.query_vscroll_delta_with_fontification(
            current,
            super::layout_input::FontificationHookMatch::RequireSameIdentity,
        )
    }

    /// Like [`Self::query_vscroll_delta`], parameterized by [`FontificationHookMatch`].
    pub fn query_vscroll_delta_with_fontification(
        &self,
        current: &Self,
        fontification: super::layout_input::FontificationHookMatch,
    ) -> Option<i64> {
        let mut placed = current.clone();
        placed.window.vscroll = self.window.vscroll;
        placed.window.preserve_vscroll_p = self.window.preserve_vscroll_p;
        match fontification {
            super::layout_input::FontificationHookMatch::RequireSameIdentity => {}
            super::layout_input::FontificationHookMatch::DeferredToPendingFontificationCheck => {
                placed.buffer.fontification_functions = self.buffer.fontification_functions.clone();
            }
        }
        (self == &placed)
            .then(|| i64::from(current.window.vscroll) - i64::from(self.window.vscroll))
    }

    /// Row measurements may change placement, but not the point-dependent
    /// source context. The producer must also validate its captured reads.
    pub fn same_query_row_content(&self, current: &Self) -> bool {
        self.same_query_row_content_with_fontification(
            current,
            super::layout_input::FontificationHookMatch::RequireSameIdentity,
        )
    }

    /// Like [`Self::same_query_row_content`], parameterized by [`FontificationHookMatch`].
    pub fn same_query_row_content_with_fontification(
        &self,
        current: &Self,
        fontification: super::layout_input::FontificationHookMatch,
    ) -> bool {
        self.match_for_reuse(
            current,
            super::layout_input::SnapshotReuseScope::QueryRowContent,
            fontification,
        )
        .is_some()
    }

    /// Row geometry for a position query when only point and repaint requests
    /// changed.
    ///
    /// A command moves point and then asks `posn-at-point` /
    /// `pos-visible-in-window-p` before redisplay runs. Overlay revisions must
    /// still match: even face-only overlays can change font metrics and wrapping.
    /// Every actual row input -- text, properties, accessibility, prefixes,
    /// display table, faces, fonts, geometry -- must still match, and BOTH
    /// tokens must certify that the overlays present could only change faces
    /// (an overlay with `display`/`invisible`/`category` never qualifies). The
    /// caller must separately rule out point-dependent chrome and line-number
    /// metrics: unchanged format/face definitions can still yield new geometry.
    pub fn same_position_rows_ignoring_point(&self, current: &Self) -> bool {
        self.matches_for_reuse(
            current,
            super::layout_input::SnapshotReuseScope::PositionRowsIgnoringPoint,
            super::layout_input::FontificationHookMatch::RequireSameIdentity,
        )
    }

    /// A committed scroll may move start/point and hide part of the first row.
    /// Every source, font, geometry, topology and mutation revision must still
    /// match before an existing row surface can preview that destination.
    pub fn same_scroll_content(&self, current: &Self) -> bool {
        let mut placed = current.clone();
        placed.window.window_start = self.window.window_start;
        placed.window.point = self.window.point;
        placed.window.vscroll = self.window.vscroll;
        placed.window.preserve_vscroll_p = self.window.preserve_vscroll_p;
        // A request to repaint echo/chrome is not a body-content mutation.
        // The source, face, display-variable, media and function revisions
        // below remain authoritative, as do all window and frame inputs.
        placed.redisplay_generation = self.redisplay_generation;
        self == &placed
    }

    /// Every layout input for this window's body rows matches, ignoring only
    /// generic repaint requests (`redisplay_generation`, e.g. echo-area or
    /// mode-line updates). `body_redisplay`, source ticks, fonts, faces,
    /// display variables, fontification hooks, and window/frame placement must
    /// still match.
    pub fn same_viewport_rows(&self, current: &Self) -> bool {
        self.matches_for_reuse(
            current,
            super::layout_input::SnapshotReuseScope::ViewportRows,
            super::layout_input::FontificationHookMatch::RequireSameIdentity,
        )
    }

    /// Compare layout freshness under an explicit [`SnapshotReuseScope`] and
    /// [`FontificationHookMatch`] policy, returning a [`PinnedBufferSpanProof`]
    /// certifying that the buffer span is pinned for pending-fontification checks.
    ///
    /// Using [`FontificationHookMatch::DeferredToPendingFontificationCheck`]
    /// keeps every text, property, overlay, accessibility, face, font, and
    /// display-variable field strictly checked while deferring only
    /// `buffer.fontification_functions` to a paired pending-fontification check
    /// matching GNU `handle_fontified_prop` (`src/xdisp.c:4679-4689`).
    pub fn match_for_reuse<'snap>(
        &'snap self,
        current: &Self,
        scope: super::layout_input::SnapshotReuseScope,
        fontification: super::layout_input::FontificationHookMatch,
    ) -> Option<super::layout_input::PinnedBufferSpanProof<'snap>> {
        use super::layout_input::{
            FontificationHookMatch, PinnedBufferSpanProof, SnapshotReuseScope,
        };

        if matches!(scope, SnapshotReuseScope::PositionRowsIgnoringPoint)
            && !(self.overlays_face_only && current.overlays_face_only)
        {
            return None;
        }
        let mut expected = current.clone();
        match scope {
            SnapshotReuseScope::Exact => {}
            SnapshotReuseScope::ExactIgnoringPoint => {
                expected.window.point = self.window.point;
            }
            SnapshotReuseScope::ViewportRows => {
                expected.redisplay_generation = self.redisplay_generation;
            }
            SnapshotReuseScope::ViewportRowsIgnoringPoint
            | SnapshotReuseScope::PositionRowsIgnoringPoint => {
                expected.window.point = self.window.point;
                expected.redisplay_generation = self.redisplay_generation;
            }
            SnapshotReuseScope::QueryRowContent => {
                expected.window.window_start = self.window.window_start;
                expected.window.vscroll = self.window.vscroll;
                expected.window.preserve_vscroll_p = self.window.preserve_vscroll_p;
                expected.redisplay_generation = self.redisplay_generation;
            }
        }
        match fontification {
            FontificationHookMatch::RequireSameIdentity => {}
            FontificationHookMatch::DeferredToPendingFontificationCheck => {
                expected.buffer.fontification_functions =
                    self.buffer.fontification_functions.clone();
            }
        }
        (self == &expected).then_some(PinnedBufferSpanProof::new(self))
    }

    /// Boolean convenience wrapper around [`Self::match_for_reuse`].
    pub fn matches_for_reuse(
        &self,
        current: &Self,
        scope: super::layout_input::SnapshotReuseScope,
        fontification: super::layout_input::FontificationHookMatch,
    ) -> bool {
        self.match_for_reuse(current, scope, fontification)
            .is_some()
    }

    /// Check whether every non-edit layout input matches `current` so an
    /// unchanged leading prefix strictly before `dirty_start` may be reused
    /// for `TextExtentGeometry` after a localized buffer edit.
    ///
    /// Preserves `accessible_chars.start()` (`begv`), `accessible_bytes.start()`,
    /// and the hidden-tail gap `(total - accessible.end())` in both chars and
    /// bytes so independent narrowing/widening at `zv` (which can flip whether
    /// a static `composition` span crosses `zv`) fails closed.
    pub fn matches_for_partial_dirty_prefix(&self, current: &Self) -> bool {
        let recorded_tail_chars = self
            .buffer
            .total_chars
            .get()
            .checked_sub(self.buffer.accessible_chars.end().get());
        let current_tail_chars = current
            .buffer
            .total_chars
            .get()
            .checked_sub(current.buffer.accessible_chars.end().get());
        let recorded_tail_bytes = self
            .buffer
            .total_emacs_bytes
            .get()
            .checked_sub(self.buffer.accessible_bytes.end().get());
        let current_tail_bytes = current
            .buffer
            .total_emacs_bytes
            .get()
            .checked_sub(current.buffer.accessible_bytes.end().get());
        if self.buffer.accessible_chars.start() != current.buffer.accessible_chars.start()
            || self.buffer.accessible_bytes.start() != current.buffer.accessible_bytes.start()
            || recorded_tail_chars.is_none()
            || recorded_tail_chars != current_tail_chars
            || recorded_tail_bytes.is_none()
            || recorded_tail_bytes != current_tail_bytes
        {
            return false;
        }
        let mut expected = current.clone();
        expected.window.window_start = self.window.window_start;
        expected.window.vscroll = self.window.vscroll;
        expected.window.point = self.window.point;
        expected.window.preserve_vscroll_p = self.window.preserve_vscroll_p;
        expected.redisplay_generation = self.redisplay_generation;
        expected.buffer.modified_tick = self.buffer.modified_tick;
        expected.buffer.chars_modified_tick = self.buffer.chars_modified_tick;
        expected.buffer.props_modified_tick = self.buffer.props_modified_tick;
        expected.buffer.overlay_modified_tick = self.buffer.overlay_modified_tick;
        expected.overlays_face_only = self.overlays_face_only;
        expected.buffer.accessible_chars = self.buffer.accessible_chars;
        expected.buffer.accessible_bytes = self.buffer.accessible_bytes;
        expected.buffer.total_chars = self.buffer.total_chars;
        expected.buffer.total_emacs_bytes = self.buffer.total_emacs_bytes;
        self == &expected
    }
}

/// How `body_rows` should be produced during
/// [`WindowDisplaySnapshot::translate_rows`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotBodyRowsTranslation {
    /// Translate existing `body_rows` whose `output_row` lies inside
    /// `row_range` by `(row_delta, y_delta)` (cleared when point/display
    /// geometry is omitted).
    TranslateExisting,
    /// Rebuild `body_rows` directly from the translated rows using
    /// `first_row_idx` (`body_row = new_row - first_row_idx`) and `body_top`
    /// (`body_y = new_y - body_top`).
    RebuildFromTranslatedRows { first_row_idx: i64, body_top: i64 },
}

/// How `points`, `point_rows`, `display_strings`, and existing `body_rows` are
/// handled during [`WindowDisplaySnapshot::translate_rows`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotPointTranslation {
    /// Translate points, `point_rows`, and `display_strings` unconditionally
    /// for rows in `row_range`.
    Translate,
    /// Translate them when `self.content_kind.has_points()`, otherwise clear.
    RespectContentKind,
}

/// Which `invisible_entry_starts` positions survive
/// [`WindowDisplaySnapshot::translate_rows`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvisibleEntryFilter {
    /// Keep positions `>= start` (suffix translation).
    FromInclusive(LispCharPos1),
    /// Keep positions in `[start, end)` (half-open slice).
    HalfOpen {
        start: LispCharPos1,
        end: LispCharPos1,
    },
    /// Keep positions in `[start, end]` (closed viewport span).
    Inclusive {
        start: LispCharPos1,
        end: LispCharPos1,
    },
}

impl InvisibleEntryFilter {
    #[inline]
    fn contains(self, pos: LispCharPos1) -> bool {
        match self {
            Self::FromInclusive(start) => pos >= start,
            Self::HalfOpen { start, end } => pos >= start && pos < end,
            Self::Inclusive { start, end } => pos >= start && pos <= end,
        }
    }
}

/// Whether the translated snapshot reaches the original snapshot's EOB tail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotTailPreservation {
    /// The translated slice is a complete suffix through the original end:
    /// preserve `eob_overlay_motion` and `trailing_newline_ascent`, and shift
    /// `window_end_record.matrix_row` by `row_delta` when present.
    CompleteSuffix,
    /// The translated slice stops before or differs from the original end:
    /// clear `eob_overlay_motion`, `trailing_newline_ascent`, and
    /// `window_end_record`.
    TruncatedOrViewport,
}

/// Complete, strongly-typed plan for slicing and translating an inclusive row
/// range of a [`WindowDisplaySnapshot`] by signed `(row_delta, y_delta)`.
///
/// [`WindowDisplaySnapshot::translate_rows`] destructures every field of
/// `WindowDisplaySnapshot` exhaustively, so adding a new coordinate-bearing
/// field is a compile-time error until its translation/reset policy is decided
/// once in one place.
#[derive(Clone, Debug)]
pub struct SnapshotRowTranslation {
    /// Inclusive range of source `DisplayRowSnapshot::row` indices to keep.
    pub row_range: std::ops::RangeInclusive<i64>,
    /// Signed shift added to every kept row index (`new_row = old_row + row_delta`).
    pub row_delta: i64,
    /// Signed shift added to every kept pixel `y` (`new_y = old_y + y_delta`).
    pub y_delta: i64,
    pub points: SnapshotPointTranslation,
    pub body_rows: SnapshotBodyRowsTranslation,
    pub invisible_entries: InvisibleEntryFilter,
    pub tail: SnapshotTailPreservation,
    pub layout_freshness: Option<WindowDisplaySnapshotFreshness>,
}

impl WindowDisplaySnapshot {
    /// Construct a `GUI_ROW_GEOMETRY_ONLY` snapshot for `window_id` and `rows`,
    /// exhaustively naming every field so adding a field to
    /// [`WindowDisplaySnapshot`] forces an explicit decision at compile time.
    pub fn gui_row_geometry_only(window_id: WindowId, rows: Vec<DisplayRowSnapshot>) -> Self {
        Self {
            window_id,
            content_kind: SnapshotContentKind::GUI_ROW_GEOMETRY_ONLY,
            cell_origin: Default::default(),
            regions: Default::default(),
            margin_blanks: MarginBlanks::Empty,
            regions_materialized: false,
            body_rows: Vec::new(),
            text_area_left_offset: 0,
            mode_line_height: 0,
            header_line_height: 0,
            tab_line_height: 0,
            chrome_strings: Default::default(),
            display_strings: Default::default(),
            logical_cursor: None,
            logical_cursor_dimensions: None,
            phys_cursor: None,
            points: Vec::new(),
            point_rows: None,
            rows,
            eob_overlay_motion: Default::default(),
            trailing_newline_ascent: None,
            line_number_cols: 0,
            line_number_pixel_width: 0,
            line_number_row_capacity: 0,
            buffer_modiff: None,
            layout_freshness: None,
            display_when_status: Default::default(),
            fontified_span_memo: Default::default(),
            invisible_entry_starts: Vec::new(),
            full_points_from_row: None,
            posn_matrix: None,
            shown_rows: None,
            window_end_record: None,
        }
    }

    /// Slice and translate an inclusive range of rows and all associated
    /// coordinate-bearing collections (`points`, `point_rows`, `display_strings`,
    /// `body_rows`, `invisible_entry_starts`, and optional `window_end_record`)
    /// by signed `(row_delta, y_delta)`.
    ///
    /// Exhaustively destructures every field of [`WindowDisplaySnapshot`] so
    /// adding a field forces an explicit preserve-vs-translate-vs-reset
    /// decision at compile time, preventing stale `fontified_span_memo`,
    /// `posn_matrix`, `full_points_from_row`, or cursor state from leaking
    /// through row translations.
    pub fn translate_rows(&self, plan: SnapshotRowTranslation) -> Option<Self> {
        let Self {
            window_id,
            content_kind,
            cell_origin,
            regions,
            margin_blanks,
            regions_materialized,
            body_rows,
            text_area_left_offset,
            mode_line_height,
            header_line_height,
            tab_line_height,
            chrome_strings: _,
            display_strings,
            logical_cursor: _,
            logical_cursor_dimensions: _,
            phys_cursor: _,
            points,
            point_rows,
            rows,
            eob_overlay_motion,
            trailing_newline_ascent,
            line_number_cols,
            line_number_pixel_width,
            line_number_row_capacity,
            buffer_modiff,
            layout_freshness: _,
            display_when_status,
            fontified_span_memo: _,
            invisible_entry_starts,
            full_points_from_row: _,
            posn_matrix: _,
            shown_rows,
            window_end_record,
        } = self;

        // Validate non-empty range and endpoint row shifts upfront so any row
        // inside `row_range` can add `plan.row_delta` without overflow.
        let start_row = *plan.row_range.start();
        let end_row = *plan.row_range.end();
        if start_row > end_row {
            return None;
        }
        start_row.checked_add(plan.row_delta)?;
        end_row.checked_add(plan.row_delta)?;

        let capacity_hint = end_row
            .checked_sub(start_row)
            .and_then(|span| span.checked_add(1))
            .and_then(|count| usize::try_from(count).ok())
            .map_or(rows.len(), |count| count.min(rows.len()));
        let mut translated_rows = Vec::with_capacity(capacity_hint);
        for row in rows {
            if !plan.row_range.contains(&row.row) {
                continue;
            }
            let mut r = row.clone();
            r.row = r.row.checked_add(plan.row_delta)?;
            r.y = r.y.checked_add(plan.y_delta)?;
            translated_rows.push(r);
        }

        let translate_points = match plan.points {
            SnapshotPointTranslation::Translate => true,
            SnapshotPointTranslation::RespectContentKind => content_kind.has_points(),
        };

        let (translated_points, translated_point_rows, translated_display_strings) =
            if translate_points {
                let mut next_points = Vec::with_capacity(points.len());
                for pt in points {
                    if !plan.row_range.contains(&pt.row) {
                        continue;
                    }
                    let mut p = pt.clone();
                    p.row = p.row.checked_add(plan.row_delta)?;
                    p.y = p.y.checked_add(plan.y_delta)?;
                    next_points.push(p);
                }
                let next_point_rows = match point_rows {
                    Some(pr) => {
                        let mut mapped = Vec::with_capacity(pr.rows.len());
                        for row in &pr.rows {
                            if !plan.row_range.contains(&row.row()) {
                                continue;
                            }
                            mapped.push(row.try_replaced_placement(
                                row.row().checked_add(plan.row_delta)?,
                                row.y().checked_add(plan.y_delta)?,
                                0,
                            )?);
                        }
                        Some(DisplayPointRows { rows: mapped })
                    }
                    None => None,
                };
                let next_display_strings = display_strings.map_rows(|row| {
                    plan.row_range
                        .contains(&row)
                        .then(|| row.checked_add(plan.row_delta))
                        .flatten()
                });
                (next_points, next_point_rows, next_display_strings)
            } else {
                (Vec::new(), None, Default::default())
            };

        let translated_body_rows = if !translate_points {
            Vec::new()
        } else {
            match plan.body_rows {
                SnapshotBodyRowsTranslation::RebuildFromTranslatedRows {
                    first_row_idx,
                    body_top,
                } => {
                    let mut rebuilt = Vec::with_capacity(translated_rows.len());
                    for row in &translated_rows {
                        rebuilt.push(PresentedBodyRowSnapshot {
                            output_row: row.row,
                            body_row: row.row.checked_sub(first_row_idx)?,
                            body_y: row.y.checked_sub(body_top)?,
                        });
                    }
                    rebuilt
                }
                SnapshotBodyRowsTranslation::TranslateExisting => {
                    let mut next_body = Vec::with_capacity(body_rows.len());
                    for row in body_rows {
                        if !plan.row_range.contains(&row.output_row) {
                            continue;
                        }
                        next_body.push(PresentedBodyRowSnapshot {
                            output_row: row.output_row.checked_add(plan.row_delta)?,
                            body_row: row.body_row.checked_add(plan.row_delta)?,
                            body_y: row.body_y.checked_add(plan.y_delta)?,
                        });
                    }
                    next_body
                }
            }
        };

        let translated_invisible: Vec<LispCharPos1> = invisible_entry_starts
            .iter()
            .copied()
            .filter(|&pos| plan.invisible_entries.contains(pos))
            .collect();

        let (next_eob_overlay_motion, next_trailing_newline_ascent, next_window_end_record) =
            match plan.tail {
                SnapshotTailPreservation::CompleteSuffix => {
                    let shifted_end = match *window_end_record {
                        Some(record) => {
                            let record_row = i64::try_from(record.matrix_row().get()).ok()?;
                            if !plan.row_range.contains(&record_row) {
                                return None;
                            }
                            let shifted_row = record_row
                                .checked_add(plan.row_delta)
                                .and_then(|r| usize::try_from(r).ok())?;
                            Some(record.with_matrix_row(MatrixRow0::new(shifted_row)))
                        }
                        None => None,
                    };
                    (*eob_overlay_motion, *trailing_newline_ascent, shifted_end)
                }
                SnapshotTailPreservation::TruncatedOrViewport => (Default::default(), None, None),
            };

        Some(Self {
            window_id: *window_id,
            content_kind: *content_kind,
            cell_origin: *cell_origin,
            regions: *regions,
            margin_blanks: *margin_blanks,
            regions_materialized: *regions_materialized,
            body_rows: translated_body_rows,
            text_area_left_offset: *text_area_left_offset,
            mode_line_height: *mode_line_height,
            header_line_height: *header_line_height,
            tab_line_height: *tab_line_height,
            chrome_strings: Default::default(),
            display_strings: translated_display_strings,
            logical_cursor: None,
            logical_cursor_dimensions: None,
            phys_cursor: None,
            points: translated_points,
            point_rows: translated_point_rows,
            rows: translated_rows,
            eob_overlay_motion: next_eob_overlay_motion,
            trailing_newline_ascent: next_trailing_newline_ascent,
            line_number_cols: *line_number_cols,
            line_number_pixel_width: *line_number_pixel_width,
            line_number_row_capacity: *line_number_row_capacity,
            buffer_modiff: *buffer_modiff,
            layout_freshness: plan.layout_freshness,
            display_when_status: *display_when_status,
            fontified_span_memo: Default::default(),
            invisible_entry_starts: translated_invisible,
            full_points_from_row: None,
            posn_matrix: None,
            shown_rows: shown_rows
                .as_ref()
                .and_then(|shown| shown.translated(plan.row_delta)),
            window_end_record: next_window_end_record,
        })
    }

    /// Look up the cumulative source-position span through `target_row` in
    /// $O(\log R)$ time after one lazy $O(R)$ build for this snapshot's `rows`.
    #[doc(hidden)]
    #[inline]
    pub fn prefix_row_span(&self, target_row: i64) -> Option<PrefixRowSpanEntry> {
        self.fontified_span_memo
            .prefix_row_span(&self.rows, target_row)
    }

    /// Whether this snapshot carries complete per-character display points for
    /// `row` (either because the whole snapshot has points, or because `row`
    /// belongs to a spliced `FullPresentation` suffix).
    #[inline]
    pub fn row_has_points(&self, row: i64) -> bool {
        self.content_kind.has_points()
            || self.full_points_from_row.is_some_and(|start| row >= start)
    }
    /// Iterate canonical source order without materializing shared row cells.
    pub fn iter_points(&self) -> impl ExactSizeIterator<Item = DisplayPointSnapshot> + '_ {
        super::point_rows::WindowDisplayPointIter::new(&self.points, self.point_rows.as_ref())
    }

    pub fn point_count(&self) -> usize {
        self.point_rows
            .as_ref()
            .map_or_else(|| self.points.len(), DisplayPointRows::point_count)
    }

    pub fn has_points(&self) -> bool {
        self.point_rows.as_ref().map_or_else(
            || !self.points.is_empty(),
            |rows| rows.rows.iter().any(|row| row.point_count() != 0),
        )
    }

    /// Source-order points for one row, without scanning other compact rows.
    pub fn iter_row_points(&self, row: i64) -> impl Iterator<Item = DisplayPointSnapshot> + '_ {
        let mut compact = self
            .point_rows
            .as_ref()
            .and_then(|rows| rows.row(row))
            .map(DisplayPointRow::points);
        let shared = self.point_rows.is_some();
        let mut flat = self.points.iter();
        std::iter::from_fn(move || {
            if let Some(points) = compact.as_mut() {
                return points.next();
            }
            if shared {
                return None;
            }
            flat.find(|point| point.row == row).cloned()
        })
    }

    /// Cold scratch mutation boundary: flatten once and discard row storage.
    pub fn materialize_points_mut(&mut self) -> &mut Vec<DisplayPointSnapshot> {
        if let Some(rows) = self.point_rows.take() {
            self.points = rows.iter_points().collect();
        }
        &mut self.points
    }

    /// Replace the flat points and invalidate any previous shared representation.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_points(&mut self, points: Vec<DisplayPointSnapshot>) {
        self.point_rows = None;
        self.points = points;
    }

    /// Whether `regions` carries non-empty materialized geometry rather than a
    /// zero-sized placeholder (some synthetic fixtures set
    /// `regions_materialized: true` alongside `regions: Default::default()`).
    pub fn has_materialized_regions(&self) -> bool {
        self.regions_materialized
            && self.regions.outer.width > 0.0
            && self.regions.outer.height > 0.0
    }

    /// Height of header/tab chrome above the window's text body.
    pub fn top_chrome_height(&self) -> i64 {
        self.header_line_height
            .max(0)
            .saturating_add(self.tab_line_height.max(0))
    }

    /// Number of rendered header/tab rows above the window's text body.
    pub fn top_chrome_rows(&self) -> i64 {
        i64::from(self.header_line_height > 0) + i64::from(self.tab_line_height > 0)
    }

    /// Convert a redisplay Y relative to the window top into GNU's text-area
    /// coordinate space used by text `posn` values.
    pub(crate) fn text_area_relative_y(&self, window_relative_y: i64) -> i64 {
        window_relative_y.saturating_sub(self.top_chrome_height())
    }

    /// Convert a redisplay row relative to the window top into GNU's text-area
    /// row used by text `posn` values.
    pub(crate) fn text_area_relative_row(&self, window_relative_row: i64) -> i64 {
        window_relative_row.saturating_sub(self.top_chrome_rows())
    }

    /// Resolve the published body-row entry for an output row.
    ///
    /// `body_rows` is sorted by `output_row` and deduplicated at
    /// construction (window_output.rs seals every snapshot through the same
    /// sort+dedup), so a binary search is exact. Hit-test compilation calls
    /// this once per glyph point — a linear scan here was O(points x rows)
    /// per window per frame.
    pub fn body_row_for_output_row(&self, output_row: i64) -> Option<&PresentedBodyRowSnapshot> {
        self.body_rows
            .binary_search_by_key(&output_row, |row| row.output_row)
            .ok()
            .map(|idx| &self.body_rows[idx])
    }

    /// Resolve the body-local coordinates published for an output row.
    ///
    /// New redisplay producers publish this mapping directly.  The chrome
    /// subtraction is retained only for snapshots from producers that do not
    /// yet materialize body rows (notably the synchronous TTY path).
    pub fn text_body_position(&self, output_row: i64, window_y: i64) -> (i64, i64) {
        self.body_row_for_output_row(output_row).map_or_else(
            || {
                (
                    self.text_area_relative_row(output_row),
                    self.text_area_relative_y(window_y),
                )
            },
            |row| (row.body_row, row.body_y),
        )
    }

    /// The output row that carries text-body row BODY_ROW: the inverse of
    /// [`Self::text_body_position`]'s row, and GNU's matrix VPOS for it (the
    /// tab and header rows count, `MATRIX_ROW (w->current_matrix, vpos)`).
    pub fn output_row_for_body_row(&self, body_row: i64) -> i64 {
        self.body_rows
            .iter()
            .find(|row| row.body_row == body_row)
            .map_or_else(
                || body_row.saturating_add(self.top_chrome_rows()),
                |row| row.output_row,
            )
    }

    pub fn logical_cursor_pos(&self) -> Option<WindowCursorPos> {
        self.logical_cursor.or_else(|| {
            self.phys_cursor
                .as_ref()
                .map(WindowCursorPos::from_snapshot)
        })
    }

    pub fn visible_buffer_span(&self) -> Option<WindowVisibleBufferSpan> {
        let start = self
            .rows
            .iter()
            .find_map(|row| row.start_buffer_pos)
            .or_else(|| self.iter_points().next().map(|point| point.buffer_pos))?;
        // A right-truncated last row owns the tail it skipped (GNU's
        // `row->end` lies past it, src/xdisp.c:26695,26736), so the span the
        // window can answer for extends through that tail.
        let end = self
            .rows
            .iter()
            .rev()
            .find_map(|row| row.truncated_end_buffer_pos.or(row.end_buffer_pos))
            .or_else(|| self.iter_points().last().map(|point| point.buffer_pos))?;
        Some(WindowVisibleBufferSpan::new(start, end))
    }

    /// The row whose source span holds POS: through its last drawn glyph, or
    /// through the tail a right-truncated row skipped (the line terminator, or
    /// ZV when the truncated line ends the buffer), which GNU's
    /// `pos_visible_p` still lands on that row (src/xdisp.c:11122-11146).
    #[doc(hidden)]
    pub fn row_for_buffer_pos(&self, pos: LispCharPos1) -> Option<&DisplayRowSnapshot> {
        self.rows.iter().find(|row| {
            let Some(start) = row.start_buffer_pos else {
                return false;
            };
            let Some(end) = row.truncated_end_buffer_pos.or(row.end_buffer_pos) else {
                return false;
            };
            start <= pos && pos <= end
        })
    }

    /// Whether POS is on one of this snapshot's rows but left of the first
    /// glyph that row drew: hidden by the window's hscroll.  GNU `pos_visible_p`
    /// still reports such a position, at its x left of the text area
    /// (src/xdisp.c:1772-1830 with the iterator's line-relative x), so a
    /// snapshot that has no point for it has not answered; the caller re-walks
    /// as GNU does on every call.  A row's `start_buffer_pos` is its LINE
    /// start even when hscrolled (`note_row_walk_start`), which is what
    /// bounds the hidden prefix on the left; on the right it is the first
    /// glyph the row DREW -- the left-truncation `$` is an overlaid marker
    /// standing for the glyph that straddles the boundary, and GNU reports
    /// that glyph's own position at its hidden x too (a tab at columns 2-7
    /// under hscroll 3: (-1 1), `posn-point' nil; GNU 31.1).
    pub fn position_hidden_by_hscroll(&self, pos: LispCharPos1) -> bool {
        self.rows.iter().any(|row| {
            row.leading_skip == DisplayRowLeadingSkip::Hscroll
                && row.start_buffer_pos.is_some_and(|start| start <= pos)
                && self
                    .iter_row_points(row.row)
                    .find(|point| point.role.is_position())
                    .is_some_and(|first_drawn| pos < first_drawn.buffer_pos)
        })
    }

    /// Whether POS lies in the tail ROW skipped by right truncation: after its
    /// last drawn glyph and no further than the terminator (or ZV).
    #[doc(hidden)]
    pub fn pos_in_truncated_tail(row: &DisplayRowSnapshot, pos: LispCharPos1) -> bool {
        row.end_buffer_pos.is_some_and(|end| pos > end)
            && row.truncated_end_buffer_pos.is_some_and(|tail| pos <= tail)
    }

    /// The display point GNU reports for a position in ROW's truncated tail.
    ///
    /// `pos_visible_p` (src/xdisp.c:1772-1830) runs `move_it_to` to the
    /// position; on a truncated line `move_it_in_display_line_to` stops at the
    /// truncation column with MOVE_LINE_TRUNCATED, `move_it_to` reseats past
    /// the line and, now at or past the position, returns with the iterator's
    /// x still at that column and its y still on the row (xdisp.c:11122-11146,
    /// `reached = 9` before the row advance).  So the position is visible at
    /// the truncation marker's column of its row -- the `$` slot the walk
    /// published as an overlaid marker point, whose own position (the first
    /// character the row did not draw) is what `posn-at-point` then reports
    /// as `posn-point` (GNU 31.1: 102938 for every point of a tail starting
    /// there) -- and on a frame that shows no marker glyph, at the column the
    /// row stopped drawing.
    #[doc(hidden)]
    pub fn truncated_tail_point(&self, row: &DisplayRowSnapshot) -> Option<DisplayPointSnapshot> {
        let marker = self
            .iter_row_points(row.row)
            .filter(|point| point.role == DisplayPointRole::OverlaidMarker)
            .last();
        marker.or_else(|| {
            let first_hidden = row.end_buffer_pos?.as_i64().checked_add(1)?;
            self.iter_row_points(row.row)
                .last()
                .map(|last| DisplayPointSnapshot {
                    buffer_pos: LispCharPos1::new(first_hidden),
                    role: DisplayPointRole::OverlaidMarker,
                    x: row.end_x,
                    y: last.y,
                    width: last.width,
                    height: last.height,
                    row: row.row,
                    col: row.end_col,
                })
        })
    }

    /// Fringe bitmaps of the display row containing POS.
    ///
    /// `None` means POS is not on any row of this snapshot, which is GNU's
    /// "no row containing pos" case — `fringe-bitmaps-at-pos` returns nil.
    /// A row that simply carries no bitmaps yields a default (all-absent)
    /// record, which GNU reports as `(nil nil nil)`.
    pub fn fringe_bitmaps_for_buffer_pos(&self, pos: LispCharPos1) -> Option<RowFringeBitmaps> {
        self.row_for_buffer_pos(pos).map(|row| row.fringe)
    }

    /// Return the visible point for POS, or the nearest visible neighbor when
    /// POS itself is hidden by redisplay within the visible span.
    ///
    /// Off-window positions return `None`, matching GNU Emacs `posn-at-point`
    /// and `pos-visible-in-window-p` semantics.
    pub fn point_for_buffer_pos(&self, pos: LispCharPos1) -> Option<DisplayPointSnapshot> {
        if !self.has_points() {
            return None;
        }
        let visible_span = self.visible_buffer_span()?;
        if pos < visible_span.start() || pos > visible_span.end() {
            return None;
        }
        // Drawn glyphs take precedence over marker columns across all rows.
        // Source ties retain walk order, including bidi and replacing strings.
        let exact = if let Some(rows) = &self.point_rows {
            rows.point_for_buffer_pos(pos)
        } else {
            let idx = self.points.partition_point(|point| point.buffer_pos < pos);
            let run = &self.points[idx..];
            let run = &run[..run.partition_point(|point| point.buffer_pos == pos)];
            run.iter()
                .find(|point| point.role.is_position())
                .or_else(|| run.first())
                .cloned()
        };
        if let Some(point) = exact {
            // An overlay `before-string` at `pos` precedes any buffer character
            // at `pos`. When `pos` itself drew no glyph (e.g. `\r -> []`), GNU
            // `pos_visible_p` overshoots the `before-string` and zero-glyph
            // character to the next visible glyph on the same row.
            if point.role == DisplayPointRole::OverlayString
                && let Some(next) = self
                    .iter_row_points(point.row)
                    .find(|candidate| candidate.buffer_pos > pos && candidate.role.is_position())
            {
                return Some(next);
            }
            return Some(point);
        }
        let Some(row) = self.row_for_buffer_pos(pos) else {
            // A zero-glyph character (such as `\r -> []`) skipped right before
            // a wrapped continuation row falls between two contiguous rows
            // (`prev.end_buffer_pos < pos < next.start_buffer_pos`) with
            // `prev.truncated_end_buffer_pos` absent. GNU `pos_visible_p`
            // overshoots it to the continuation row's first visible glyph.
            // Requiring contiguous `(row, y + height)` ensures a snapshot
            // missing an entire visible row still returns `None`.
            let next_row = self.rows.windows(2).find_map(|pair| {
                let prev = &pair[0];
                let next = &pair[1];
                (prev.truncated_end_buffer_pos.is_none()
                    && prev.row.saturating_add(1) == next.row
                    && prev.y.saturating_add(prev.height) == next.y
                    && prev.end_buffer_pos.is_some_and(|end| end < pos)
                    && next.start_buffer_pos.is_some_and(|start| pos < start))
                .then_some(next)
            })?;
            return self.iter_row_points(next_row.row).next();
        };
        if Self::pos_in_truncated_tail(row, pos) {
            return self.truncated_tail_point(row);
        }
        let next = self
            .iter_row_points(row.row)
            .find(|point| point.buffer_pos > pos);
        let previous = self
            .iter_row_points(row.row)
            .filter(|point| point.buffer_pos < pos)
            .last();
        match (previous, next) {
            (Some(_), Some(next)) => Some(next),
            // Leading invisible prefix (not hscroll): GNU `pos_visible_p`
            // (`src/xdisp.c:1808-1813`) overshoots the invisible run to the
            // first visible glyph on the row.
            (None, Some(next)) if row.leading_skip == DisplayRowLeadingSkip::Invisible => {
                Some(next)
            }
            _ => None,
        }
    }

    /// Which published row a window-relative Y belongs to.
    ///
    /// GNU never puts this question to a glyph matrix. `buffer_posn_from_coords`
    /// runs an ITERATOR from the window's own start
    /// (`start_display` + `move_it_to (&it, -1, 0, *y, -1, MOVE_TO_X | MOVE_TO_Y)`,
    /// src/dispnew.c:6278-6285), so a Y below every line the buffer can produce
    /// does not fall off the end of a list — it makes the walk run out of
    /// BUFFER: `move_it_in_display_line_to` breaks with `MOVE_POS_MATCH_OR_ZV`
    /// the moment `get_next_display_element` fails ("Stop when ZV reached",
    /// src/xdisp.c:10251-10258) and `move_it_to` leaves through its ZV exits
    /// (`reached = 5/7/8`, src/xdisp.c:10984/11030/11107). `*pos = it.current`
    /// is then point-max (src/dispnew.c:6353), and `it.vpos` is the row the
    /// iterator stopped on rather than the row that was asked about.
    ///
    /// A port that answers from ROWS has to name that case, because "no row
    /// contains this Y" is where its lookup ends and GNU's walk does not.
    /// Making it a variant rather than a `None` is what forces
    /// [`Self::point_at_coords`] to decide, instead of reporting GNU's ZV
    /// answer as no answer at all.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn row_at_y(&self, y: i64) -> WindowSnapshotRowAtY<'_> {
        if let Some(row) = self
            .rows
            .iter()
            .find(|row| y >= row.y && y < row.y.saturating_add(row.height.max(1)))
        {
            return WindowSnapshotRowAtY::Within(row);
        }
        // Only rows that carry buffer text can answer: the mode line, header
        // line and tab line are published here too and own no position, which
        // is also why GNU asks `window_from_coordinates` for the window PART
        // before it asks `buffer_posn_from_coords` anything
        // (src/keyboard.c:5793 and 5862-5975).
        match self
            .rows
            .iter()
            .filter(|row| {
                row.end_buffer_pos.is_some() && y >= row.y.saturating_add(row.height.max(1))
            })
            .max_by_key(|row| (row.y, row.row))
        {
            Some(row) => WindowSnapshotRowAtY::BelowLastTextRow(row),
            None => WindowSnapshotRowAtY::NoTextRow,
        }
    }

    /// The position a row ends at, with the geometry redisplay published for
    /// it — GNU's `it.current` when its walk comes to rest at ZV.
    ///
    /// Ledger 204 made every row publish a slot for its own terminator, so the
    /// end of a newline-terminated row, of the empty end-of-buffer row and of a
    /// last line with no terminator at all are all present in `points`; the
    /// constructed fallback is for a row whose end was recorded without one.
    #[doc(hidden)]
    pub fn row_end_point(&self, row: &DisplayRowSnapshot) -> Option<DisplayPointSnapshot> {
        let end = row.end_buffer_pos?;
        if let Some(point) = self
            .iter_row_points(row.row)
            .filter(|point| point.buffer_pos == end && point.role.is_hit_testable())
            .last()
        {
            return Some(point);
        }
        Some(DisplayPointSnapshot {
            role: DisplayPointRole::SyntheticBoundary,
            buffer_pos: end,
            x: row.end_x,
            y: row.y,
            width: 0,
            height: row.height.max(1),
            row: row.row,
            col: row.end_col,
        })
    }

    /// Return the visible point nearest to a classified text-area coordinate.
    ///
    /// This is GNU's `buffer_posn_from_coords` (src/dispnew.c:6261-6437) and it
    /// is reachable only from a coordinate a window-part classification has
    /// placed in the text area -- GNU asks `window_from_coordinates` for the
    /// part FIRST and only the parts that are not chrome lines reach this
    /// (src/keyboard.c:5793 and 5975-6000). [`TextAreaCoordinate`] has no other
    /// public constructor, so the mode line, header line and tab line cannot
    /// arrive here at all.
    pub fn point_at_coords(&self, at: TextAreaCoordinate) -> Option<DisplayPointSnapshot> {
        let x = at.text_area_x();
        let y = at.window_y();
        let target_row = if self.regions_materialized && !self.body_rows.is_empty() {
            let body_y = at.text_area_y();
            self.body_rows
                .iter()
                .find(|body_row| {
                    let row_height = self
                        .row_metrics(body_row.output_row)
                        .map(|row| row.height)
                        .or_else(|| {
                            self.iter_row_points(body_row.output_row)
                                .map(|point| point.height)
                                .max()
                        })
                        .unwrap_or(1)
                        .max(1);
                    body_y >= body_row.body_y && body_y < body_row.body_y.saturating_add(row_height)
                })
                .map(|body_row| body_row.output_row)
        } else {
            None
        };
        let (row_id, fallback_row) = if let Some(row_id) = target_row {
            (row_id, self.row_metrics(row_id))
        } else {
            match self.row_at_y(y) {
                WindowSnapshotRowAtY::Within(row) => (row.row, Some(row)),
                // GNU's ZV exit: the walk ran out of buffer above this Y, so the
                // answer is the last text row's own end, which is point-max.
                // When a trailing-newline EOB overlay string published a
                // sourceless insertion-boundary point on the row below the last
                // finished `DisplayRowSnapshot`, prefer that boundary row.
                WindowSnapshotRowAtY::BelowLastTextRow(row) => {
                    if let Some(virtual_eob_row) = self
                        .body_rows
                        .iter()
                        .filter(|body_row| body_row.output_row > row.row)
                        .find_map(|body_row| {
                            self.iter_row_points(body_row.output_row)
                                .find(|point| {
                                    point.role.is_hit_testable()
                                        && y >= point.y
                                        && y < point.y.saturating_add(point.height.max(1))
                                })
                                .map(|_| body_row.output_row)
                        })
                    {
                        (virtual_eob_row, None)
                    } else {
                        return self.row_end_point(row);
                    }
                }
                WindowSnapshotRowAtY::NoTextRow => return None,
            }
        };
        let compact = self.point_rows.as_ref().and_then(|rows| rows.row(row_id));
        let mut flat_points = if self.point_rows.is_none() {
            self.iter_row_points(row_id).collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        flat_points.sort_by_key(|point| (point.x, point.col, point.buffer_pos));
        let mut compact_points = compact.map(DisplayPointRow::points_x_order);
        let mut flat_points = flat_points.into_iter();
        let mut row_points = std::iter::from_fn(move || match &mut compact_points {
            Some(points) => points.next(),
            None => flat_points.next(),
        })
        .filter(|point| point.role.is_hit_testable());
        let Some(p0) = row_points.next() else {
            return fallback_row.and_then(|row| {
                row.start_buffer_pos.map(|buffer_pos| DisplayPointSnapshot {
                    role: DisplayPointRole::SyntheticBoundary,
                    buffer_pos,
                    x: row.start_x,
                    y: row.y,
                    width: 0,
                    height: row.height.max(1),
                    row: row.row,
                    col: row.start_col,
                })
            });
        };
        if x <= p0.x {
            return Some(p0);
        }
        let Some(p1) = row_points.next() else {
            return Some(p0);
        };
        // GNU `move_it_in_display_line_to` (`src/xdisp.c:10628-10638`): on an
        // hscrolled line with `display-line-numbers`, the left-truncation
        // marker sits at `x == 0` for the first visible position while the
        // first drawn position `p1` sits after the line-number gutter. GNU
        // checks `new_x > to_x` on the first glyph before `line_number_pending`
        // inserts the gutter, so `[0, p0.width)` hits `p0`, and `x >= p0.width`
        // lands past the gutter on the remainder of a multi-glyph `p1` or on
        // the following position `p2` (or stays on `p0` when the row ends at
        // `p1`, such as a newline).
        let is_hscroll_lnum = p0.role == DisplayPointRole::OverlaidMarker
            && p0.x == 0
            && p1.role.is_position()
            && p1.buffer_pos == p0.buffer_pos
            && p1.x > p0.x;
        let (mut last, first_remaining) = if is_hscroll_lnum {
            let first_glyph_w = p0.width.max(1);
            if x < first_glyph_w {
                return Some(p0);
            }
            if p1.width > first_glyph_w {
                if x < p1.x.saturating_add(p1.width) {
                    let mut shifted = p1;
                    shifted.x = shifted.x.saturating_add(first_glyph_w);
                    shifted.width = shifted.width.saturating_sub(first_glyph_w);
                    return Some(shifted);
                }
                match row_points.next() {
                    Some(p2) => (p2, None),
                    None => {
                        let mut shifted = p1;
                        shifted.x = shifted.x.saturating_add(first_glyph_w);
                        shifted.width = shifted.width.saturating_sub(first_glyph_w);
                        return Some(shifted);
                    }
                }
            } else if let Some(p2) = row_points.next() {
                if x <= p2.x {
                    return Some(p2);
                }
                (p2, None)
            } else {
                return Some(p0);
            }
        } else {
            (p0, Some(p1))
        };
        for point in first_remaining.into_iter().chain(row_points) {
            let right = last.x.saturating_add(last.width.max(1));
            if x < right {
                return Some(last);
            }
            if x < point.x {
                return Some(last);
            }
            last = point;
        }
        Some(last)
    }

    /// Row metrics for visual row ROW.
    pub fn row_metrics(&self, row: i64) -> Option<&DisplayRowSnapshot> {
        self.rows.iter().find(|metrics| metrics.row == row)
    }

    /// The row the last redisplay published for one of this window's chrome
    /// lines, if it drew one.
    ///
    /// GNU reaches the same row through `MATRIX_MODE_LINE_ROW` /
    /// `MATRIX_TAB_LINE_ROW` / `MATRIX_HEADER_LINE_ROW`
    /// (src/dispextern.h:1159-1175) and then tests `row->mode_line_p &&
    /// row->enabled_p` (src/dispnew.c:6462). A window whose matrix has been
    /// allocated but never filled fails that test and answers column 0 with
    /// zero width and height (src/dispnew.c:6497-6502); that is `None` here,
    /// and it is why an un-redisplayed window's mode line reports column 0 for
    /// every X in GNU as well.
    pub fn chrome_row(
        &self,
        line: WindowChromeLine,
        window_height: i64,
    ) -> Option<&DisplayRowSnapshot> {
        let region_band = |rect: Option<neomacs_display_protocol::Rect>| {
            rect.map(|rect| {
                let top = (rect.y - self.regions.outer.y).round() as i64;
                (top, top + rect.height.round() as i64)
            })
        };
        let (top, bottom) = if self.regions_materialized {
            let from_region = match line {
                WindowChromeLine::TabLine => region_band(self.regions.tab_line),
                WindowChromeLine::HeaderLine => region_band(self.regions.header_line),
                WindowChromeLine::ModeLine => region_band(self.regions.mode_line),
            };
            from_region.unwrap_or_else(|| match line {
                WindowChromeLine::TabLine => (0, self.tab_line_height.max(0)),
                WindowChromeLine::HeaderLine => (
                    self.tab_line_height.max(0),
                    self.tab_line_height.max(0) + self.header_line_height.max(0),
                ),
                WindowChromeLine::ModeLine => {
                    (window_height - self.mode_line_height.max(0), window_height)
                }
            })
        } else {
            match line {
                WindowChromeLine::TabLine => (0, self.tab_line_height.max(0)),
                WindowChromeLine::HeaderLine => (
                    self.tab_line_height.max(0),
                    self.tab_line_height.max(0) + self.header_line_height.max(0),
                ),
                WindowChromeLine::ModeLine => {
                    (window_height - self.mode_line_height.max(0), window_height)
                }
            }
        };
        if top >= bottom {
            return None;
        }
        self.rows
            .iter()
            .find(|row| row.y >= top && row.y < bottom && row.end_buffer_pos.is_none())
    }

    /// GNU `mode_line_string` (src/dispnew.c:6444-6519): what a click on one of
    /// this window's chrome lines reports.
    ///
    /// Unlike the text area, GNU never re-runs a walk for this -- it reads the
    /// window's CURRENT MATRIX and nothing else, which is why a window that has
    /// not been redisplayed answers column 0 and row 0 for its header line and
    /// column 0 for its mode line no matter where the click was. This port's
    /// retained snapshot is that matrix, so the same asymmetry holds: the
    /// caller must pass the RETAINED snapshot here even where it would run a
    /// fresh layout for a text coordinate.
    pub fn chrome_line_hit(
        &self,
        line: WindowChromeLine,
        window_x: i64,
        window_y: i64,
        window_height: i64,
        units: ChromeLineUnits,
    ) -> ChromeLineHit<'_> {
        // `*y = row - MATRIX_FIRST_TEXT_ROW (w->current_matrix)`
        // (src/dispnew.c:6460): the chrome row's own index in the matrix, minus
        // the number of rows the matrix reserves above the text. Both come from
        // the matrix, so a window that has never been redisplayed reserves
        // none -- which is why GNU answers row 0 for a header line cold and
        // row -1 for the same click warm.
        let row_index = match line {
            WindowChromeLine::TabLine => 0,
            WindowChromeLine::HeaderLine => i64::from(self.tab_line_height > 0),
            WindowChromeLine::ModeLine => (window_height / units.line_height) - 1,
        };
        let row = row_index - self.top_chrome_rows();
        let Some(published) = self.chrome_row(line, window_height) else {
            return ChromeLineHit {
                col: 0,
                row,
                dx: 0,
                dy: window_y,
                width: 0,
                height: 0,
                string: None,
                image: None,
            };
        };
        let row_height = published.height.max(1);
        let glyph_height = match units.glyph_height {
            ChromeGlyphHeight::None => 0,
            ChromeGlyphHeight::Row => row_height,
        };
        // "Find the glyph under X" (src/dispnew.c:6465-6470), then "Add extra
        // (default width) columns if clicked after EOL" (src/dispnew.c:6496).
        // Prefer the actual laid-out chrome `GlyphRow` in `shown_rows` so
        // variable-width faces, stretch spaces, and wide characters resolve
        // from drawn glyphs rather than fixed-width column division.
        let string = self.chrome_string_at(line.area(), window_x);
        let mut dy = window_y - published.y;
        let mut image = None;
        let (col, dx, width, height) = if let Some(shown) = self.shown_rows.as_ref()
            && let Some(glyph_row) = shown.chrome_row(line.glyph_row_role())
        {
            let hit = shown.chrome_glyph_at(glyph_row, window_x, row_height);
            let dx = hit.image.map_or(0, |image| image.dx);
            dy += hit.image.map_or(0, |image| image.dy);
            image = hit.image.map(|image| image.spec);
            (hit.col, hit.dx + dx, hit.width, hit.height)
        } else if let Some(ChromeStringHit { glyph, .. }) = string {
            (glyph.col, window_x - glyph.x, glyph.width, glyph_height)
        } else if window_x < published.end_x {
            let offset = (window_x - published.start_x).max(0);
            (
                published.start_col + offset / units.column_width,
                offset % units.column_width,
                units.column_width,
                glyph_height,
            )
        } else {
            let offset = window_x - published.end_x;
            (
                published.end_col + offset / units.column_width,
                offset,
                0,
                row_height,
            )
        };
        ChromeLineHit {
            col,
            row,
            dx,
            dy,
            width,
            height,
            string,
            image,
        }
    }

    /// The string glyph of the chrome line AREA that is drawn at X.
    fn chrome_string_at(
        &self,
        area: PresentedWindowChromeArea,
        x: i64,
    ) -> Option<ChromeStringHit<'_>> {
        self.chrome_strings
            .iter()
            .filter(|string| string.area == area)
            .find_map(|string| {
                let glyph = string.glyphs.iter().find(|glyph| glyph.contains(x))?;
                Some(ChromeStringHit {
                    string,
                    glyph: *glyph,
                })
            })
    }
}

impl PartialEq for WindowDisplaySnapshot {
    fn eq(&self, other: &Self) -> bool {
        self.window_id == other.window_id
            && self.cell_origin == other.cell_origin
            && self.regions == other.regions
            && self.margin_blanks == other.margin_blanks
            && self.regions_materialized == other.regions_materialized
            && self.body_rows == other.body_rows
            && self.text_area_left_offset == other.text_area_left_offset
            && self.mode_line_height == other.mode_line_height
            && self.header_line_height == other.header_line_height
            && self.tab_line_height == other.tab_line_height
            && self.chrome_strings == other.chrome_strings
            && self.display_strings == other.display_strings
            && self.logical_cursor == other.logical_cursor
            && self.logical_cursor_dimensions == other.logical_cursor_dimensions
            && self.phys_cursor == other.phys_cursor
            && self.rows == other.rows
            && self.eob_overlay_motion == other.eob_overlay_motion
            && self.trailing_newline_ascent == other.trailing_newline_ascent
            && self.line_number_cols == other.line_number_cols
            && self.buffer_modiff == other.buffer_modiff
            && self.layout_freshness == other.layout_freshness
            && self.display_when_status == other.display_when_status
            && self.invisible_entry_starts == other.invisible_entry_starts
            && self.full_points_from_row == other.full_points_from_row
            && self.window_end_record == other.window_end_record
            && self.content_kind == other.content_kind
            && self.posn_matrix == other.posn_matrix
            // `shown_rows` shares the rows of the presentation; the points and
            // row records above are what two layouts have in common.
            && self.iter_points().eq(other.iter_points())
    }
}

impl Default for WindowDisplaySnapshot {
    fn default() -> Self {
        Self {
            window_id: WindowId(0),
            content_kind: SnapshotContentKind::FullPresentation,
            cell_origin: CellOrigin::default(),
            regions: PresentedWindowRegions::default(),
            margin_blanks: MarginBlanks::Empty,
            regions_materialized: false,
            body_rows: Vec::new(),
            text_area_left_offset: 0,
            mode_line_height: 0,
            header_line_height: 0,
            tab_line_height: 0,
            chrome_strings: PresentedWindowChromeStrings::default(),
            display_strings: PresentedWindowDisplayStrings::default(),
            logical_cursor: None,
            logical_cursor_dimensions: None,
            phys_cursor: None,
            points: Vec::new(),
            point_rows: None,
            rows: Vec::new(),
            eob_overlay_motion: EobOverlayMotionCoverage::NotObserved,
            trailing_newline_ascent: None,
            line_number_cols: 0,
            line_number_pixel_width: 0,
            line_number_row_capacity: 0,
            buffer_modiff: None,
            layout_freshness: None,
            display_when_status: SnapshotDisplayWhenStatus::NotWalked,
            fontified_span_memo: SnapshotFontifiedMemo::new(),
            invisible_entry_starts: Vec::new(),
            full_points_from_row: None,
            posn_matrix: None,
            shown_rows: None,
            window_end_record: None,
        }
    }
}

impl PendingGuiResize {
    pub fn is_expired_at(self, now: std::time::Instant) -> bool {
        match self.delivery {
            GuiResizeDelivery::Queued => false,
            GuiResizeDelivery::Sent { deadline, .. } => deadline.is_expired_at(now),
        }
    }

    pub fn is_expired(self) -> bool {
        self.is_expired_at(std::time::Instant::now())
    }

    pub fn with_sent_deadline(mut self, new_deadline: SentResizeDeadline) -> Self {
        if let GuiResizeDelivery::Sent { deadline, wait, .. } = &mut self.delivery {
            *deadline = new_deadline;
            if matches!(new_deadline, SentResizeDeadline::Expired) {
                *wait = false;
            }
        }
        self
    }

    /// A completion terminates only the dispatched request that produced it.
    /// Queued intent has not been sent and cannot have a native completion.
    pub fn after_request_completion(self, request_id: GuiResizeRequestId) -> Option<Self> {
        if self.is_expired() {
            return None;
        }
        if self.request_id == request_id && matches!(self.delivery, GuiResizeDelivery::Sent { .. })
        {
            None
        } else {
            Some(self)
        }
    }

    pub fn is_queued(&self) -> bool {
        matches!(self.delivery, GuiResizeDelivery::Queued)
    }

    /// Geometry queries may wait once for a newly sent request.
    pub fn take_native_wait(&mut self) -> bool {
        match &mut self.delivery {
            GuiResizeDelivery::Queued => false,
            GuiResizeDelivery::Sent { wait, deadline, .. } => {
                if deadline.is_expired_at(std::time::Instant::now()) {
                    *wait = false;
                    false
                } else {
                    std::mem::take(wait)
                }
            }
        }
    }

    pub(crate) fn after_native_size_applied(
        mut self,
        applied_width: u32,
        applied_height: u32,
        committed_cols: i64,
        committed_lines: i64,
        committed_text_width: u32,
        committed_text_height: u32,
    ) -> Option<Self> {
        if self.is_expired() {
            return None;
        }
        // Retire a Sent request only on its own evidence: its tagged
        // `ResizeRequestCompleted { request_id }` or an untagged native resize
        // whose outer size matches this request's target (or once its
        // `SentResizeDeadline` elapses). A late ConfigureNotify from an earlier
        // request updates committed frame geometry without prematurely retiring
        // a newer unexpired request.
        match self.delivery {
            GuiResizeDelivery::Sent { width, height, .. }
                if width == applied_width && height == applied_height =>
            {
                None
            }
            GuiResizeDelivery::Queued | GuiResizeDelivery::Sent { .. } => {
                self.committed_cols = committed_cols;
                self.committed_lines = committed_lines;
                self.committed_text_width = committed_text_width;
                self.committed_text_height = committed_text_height;
                Some(self)
            }
        }
    }
}

#[cfg(test)]
mod gui_resize_request_tests {
    use super::*;

    fn dispatched_with_deadline(
        request_id: GuiResizeRequestId,
        deadline: SentResizeDeadline,
    ) -> PendingGuiResize {
        PendingGuiResize {
            request_id,
            width_cols: 101,
            total_lines: 40,
            committed_cols: 100,
            committed_lines: 35,
            committed_text_width: 800,
            committed_text_height: 560,
            delivery: GuiResizeDelivery::Sent {
                width: 1042,
                height: 690,
                wait: true,
                deadline,
            },
        }
    }

    fn dispatched(request_id: GuiResizeRequestId) -> PendingGuiResize {
        dispatched_with_deadline(
            request_id,
            SentResizeDeadline::Until(
                std::time::Instant::now() + std::time::Duration::from_secs(60),
            ),
        )
    }

    #[test]
    fn completion_retires_only_the_current_dispatched_request() {
        let first = GuiResizeRequestId::FIRST;
        let latest = dispatched(first.next());
        assert_eq!(latest.after_request_completion(first), Some(latest));
        assert_eq!(latest.after_request_completion(latest.request_id), None);
    }

    #[test]
    fn duplicate_targets_remain_distinct_requests() {
        let deadline = SentResizeDeadline::Until(
            std::time::Instant::now() + std::time::Duration::from_secs(60),
        );
        let first = dispatched_with_deadline(GuiResizeRequestId::FIRST, deadline);
        let duplicate = dispatched_with_deadline(first.request_id.next(), deadline);
        assert_eq!(first.delivery, duplicate.delivery);
        assert_eq!(
            duplicate.after_request_completion(first.request_id),
            Some(duplicate)
        );
        assert_eq!(
            duplicate.after_request_completion(duplicate.request_id),
            None
        );
    }

    #[test]
    fn expired_sent_request_is_treated_as_gone_by_every_transition() {
        let expired =
            dispatched_with_deadline(GuiResizeRequestId::FIRST, SentResizeDeadline::Expired);
        assert!(expired.is_expired());
        assert_eq!(
            expired.after_native_size_applied(800, 600, 91, 32, 728, 512),
            None
        );
        assert_eq!(
            expired.after_request_completion(GuiResizeRequestId::FIRST.next()),
            None
        );

        let now = std::time::Instant::now();
        let future = dispatched_with_deadline(
            GuiResizeRequestId::FIRST,
            SentResizeDeadline::Until(now + std::time::Duration::from_secs(5)),
        );
        assert!(!future.is_expired_at(now));
        assert!(future.is_expired_at(now + std::time::Duration::from_secs(5)));
    }

    #[test]
    fn completion_does_not_retire_queued_intent_even_with_the_same_id() {
        let queued = PendingGuiResize {
            delivery: GuiResizeDelivery::Queued,
            ..dispatched(GuiResizeRequestId::FIRST)
        };
        assert_eq!(
            queued.after_request_completion(queued.request_id),
            Some(queued)
        );
    }

    #[test]
    fn matching_native_size_retires_sent_intent() {
        let pending = dispatched(GuiResizeRequestId::FIRST);
        assert_eq!(
            pending.after_native_size_applied(1042, 690, 101, 40, 808, 640),
            None
        );
    }

    #[test]
    fn mismatched_native_size_keeps_sent_intent_pending_and_updates_committed_geometry() {
        let pending = dispatched(GuiResizeRequestId::FIRST.next());
        let updated = pending
            .after_native_size_applied(800, 600, 91, 32, 728, 512)
            .expect(
                "late untagged resize from an earlier request must not retire a newer Sent request",
            );
        assert_eq!(updated.request_id, pending.request_id);
        assert_eq!(updated.delivery, pending.delivery);
        assert_eq!(updated.width_cols, pending.width_cols);
        assert_eq!(updated.total_lines, pending.total_lines);
        assert_eq!(updated.committed_cols, 91);
        assert_eq!(updated.committed_lines, 32);
        assert_eq!(updated.committed_text_width, 728);
        assert_eq!(updated.committed_text_height, 512);
    }

    #[test]
    fn authoritative_native_size_preserves_unsent_queued_intent() {
        let queued = PendingGuiResize {
            delivery: GuiResizeDelivery::Queued,
            ..dispatched(GuiResizeRequestId::FIRST)
        };
        assert_eq!(
            queued.after_native_size_applied(1042, 690, 100, 35, 800, 560),
            Some(queued)
        );
    }

    #[test]
    fn request_serials_are_monotonic_and_local_to_each_frame() {
        crate::test_utils::init_test_tracing();
        let frame = |id| {
            Frame::new(
                FrameId(id),
                Value::NIL,
                1,
                800,
                600,
                Window::new_leaf(WindowId(id), BufferId(1), Rect::new(0.0, 0.0, 800.0, 584.0)),
                WindowId(id + 1),
            )
        };
        let mut first = frame(10);
        let mut other = frame(20);
        let a = first.allocate_gui_resize_request_id();
        let b = first.allocate_gui_resize_request_id();
        assert_eq!(a, GuiResizeRequestId::FIRST);
        assert_eq!(b, a.next());
        assert_eq!(other.allocate_gui_resize_request_id(), a);
        first.pending_gui_resize = None;
        assert_eq!(first.allocate_gui_resize_request_id(), b.next());
        assert!(GuiResizeRequestId::new(0).is_none());
    }
}

#[cfg(test)]
mod gui_geometry_hints_tests {
    use super::*;

    /// A GNU 31.1 `-Q` X frame's metrics on the attested linux-gtk3 oracle:
    /// a 9x20 cell, 8-pixel fringes, a 16-pixel scroll bar, a 27-pixel menu
    /// bar and a 41-pixel tool bar.
    fn gnu_x_frame(internal_border: i64, bars: bool) -> Frame {
        let mut frame = Frame::new(
            FrameId(10),
            Value::NIL,
            1,
            800,
            600,
            Window::new_leaf(WindowId(10), BufferId(1), Rect::new(0.0, 0.0, 800.0, 584.0)),
            WindowId(11),
        );
        frame.set_window_system(Some(Value::symbol("x")));
        frame.char_width = 9.0;
        frame.char_height = 20.0;
        for (param, value) in [
            (FrameParam::ScrollBarWidth, 16),
            (FrameParam::LeftFringe, 8),
            (FrameParam::RightFringe, 8),
            (FrameParam::InternalBorderWidth, internal_border),
        ] {
            frame.set_parameter(param.symbol(), Value::fixnum(value));
        }
        if bars {
            frame.menu_bar_height = 27;
            frame.tool_bar_height = 41;
            frame.toolkit_tool_bar = ToolkitToolBar::Allocated;
        }
        frame
    }

    /// `WM_NORMAL_HINTS` base size GNU's `xg_wm_set_size_hint` set, read
    /// with xprop from the attested oracle: one column and one line plus the
    /// fringes, the scroll bar, both internal borders and the bars.
    #[test]
    fn base_size_is_one_text_cell_plus_gnus_non_text_areas() {
        crate::test_utils::init_test_tracing();
        for (internal_border, bars, base) in [
            (0, true, (41, 88)),
            (7, true, (55, 102)),
            (0, false, (41, 20)),
        ] {
            let hints =
                gnu_x_frame(internal_border, bars).gui_geometry_hints(ResizeGrid::Characters);
            assert_eq!(
                (hints.base_width, hints.base_height),
                base,
                "internal-border-width {internal_border}, bars {bars}"
            );
            assert_eq!((hints.min_width, hints.min_height), base);
            assert_eq!((hints.width_inc, hints.height_inc), (9, 20));
        }
    }

    /// GNU `FRAME_TEXT_COLS_TO_PIXEL_WIDTH` and
    /// `FRAME_TEXT_LINES_TO_PIXEL_HEIGHT` add the horizontal scroll-bar area
    /// and both internal borders to the text.
    #[test]
    fn text_to_pixel_sizes_count_borders_and_the_horizontal_scroll_bar() {
        crate::test_utils::init_test_tracing();
        let mut frame = gnu_x_frame(3, false);
        assert_eq!(
            frame.text_cols_to_pixel_width(TextColumns(80)),
            80 * 9 + 16 + 16 + 6
        );
        assert_eq!(frame.text_lines_to_pixel_height(TextLines(36)), 36 * 20 + 6);
        frame.set_parameter(FrameParam::HorizontalScrollBars.symbol(), Value::T);
        frame.set_parameter(FrameParam::ScrollBarHeight.symbol(), Value::fixnum(12));
        assert_eq!(
            frame.text_lines_to_pixel_height(TextLines(36)),
            36 * 20 + 6 + 12
        );
    }

    /// Under `frame-resize-pixelwise` GNU advertises one-pixel increments
    /// (`src/gtkutil.c:2032-2033`); the base and minimum sizes do not change.
    #[test]
    fn a_pixelwise_grid_has_one_pixel_increments() {
        crate::test_utils::init_test_tracing();
        let frame = gnu_x_frame(0, true);
        let cells = frame.gui_geometry_hints(ResizeGrid::Characters);
        let pixels = frame.gui_geometry_hints(ResizeGrid::Pixels);
        assert_eq!((pixels.width_inc, pixels.height_inc), (1, 1));
        assert_eq!(
            (
                pixels.base_width,
                pixels.base_height,
                pixels.min_width,
                pixels.min_height
            ),
            (
                cells.base_width,
                cells.base_height,
                cells.min_width,
                cells.min_height
            )
        );
    }

    /// GNU's `FRAME_PIXEL_TO_TEXT_*` macros invert `FRAME_TEXT_TO_PIXEL_*`:
    /// a text size converted to native pixels and back is unchanged.
    #[test]
    fn pixel_to_text_inverts_text_to_pixel() {
        crate::test_utils::init_test_tracing();
        let mut frame = gnu_x_frame(3, true);
        frame.set_parameter(FrameParam::HorizontalScrollBars.symbol(), Value::T);
        frame.set_parameter(FrameParam::ScrollBarHeight.symbol(), Value::fixnum(12));
        frame.compact_bar_height = 24;
        for columns in [1, 80, 200] {
            let native = frame.text_cols_to_pixel_width(TextColumns(columns));
            assert_eq!(frame.pixel_to_text_width(native), columns * 9);
        }
        for lines in [1, 36, 100] {
            let native = frame.text_lines_to_pixel_height(TextLines(lines));
            assert_eq!(frame.pixel_to_text_height(native), lines * 20);
        }
        // A native size smaller than the non-text areas has no text.
        assert_eq!(frame.pixel_to_text_width(10), 0);
    }

    /// GNU `gui_set_left_fringe` takes the absolute value of the parameter, so
    /// a `-8` fringe is 8 pixels wide in the hints as it is in layout.
    #[test]
    fn a_negative_fringe_counts_its_absolute_width() {
        crate::test_utils::init_test_tracing();
        let mut frame = gnu_x_frame(0, false);
        frame.set_parameter(FrameParam::LeftFringe.symbol(), Value::fixnum(-8));
        assert_eq!(frame.default_left_fringe_width(), 8);
        assert_eq!(
            frame.gui_geometry_hints(ResizeGrid::Characters).base_width,
            41
        );
        // A value that is not a fixnum is the default 8.
        frame.set_parameter(FrameParam::RightFringe.symbol(), Value::symbol("wide"));
        assert_eq!(frame.default_right_fringe_width(), 8);
    }

    /// The hints and the resize conversion read the same non-text height, so
    /// every text size lands on the hint grid: base + k * increment.  The
    /// horizontal scroll bar and the compact bar count in both.
    #[test]
    fn every_text_size_lands_on_the_hint_grid() {
        crate::test_utils::init_test_tracing();
        let mut frame = gnu_x_frame(2, false);
        frame.set_parameter(FrameParam::HorizontalScrollBars.symbol(), Value::T);
        frame.set_parameter(FrameParam::ScrollBarHeight.symbol(), Value::fixnum(12));
        frame.compact_bar_height = 24;
        let hints = frame.gui_geometry_hints(ResizeGrid::Characters);
        assert_eq!(hints.base_height, 20 + 24 + 12 + 4);
        for lines in [1, 2, 36, 100] {
            let height = frame.text_lines_to_pixel_height(TextLines(lines));
            assert_eq!(height, frame.non_text_height() + lines * 20);
            assert_eq!((height - hints.base_height) % hints.height_inc, 0);
        }
        for columns in [1, 80, 200] {
            let width = frame.text_cols_to_pixel_width(TextColumns(columns));
            assert_eq!((width - hints.base_width) % hints.width_inc, 0);
        }
    }
}

impl TtyFrameNameOrdinal {
    #[doc(hidden)]
    pub const INITIAL: Self = Self(std::num::NonZeroU64::MIN);

    #[doc(hidden)]
    pub fn next(self) -> Self {
        let next = self
            .0
            .get()
            .checked_add(1)
            .expect("terminal frame name ordinal overflow");
        Self(std::num::NonZeroU64::new(next).expect("increment stays nonzero"))
    }

    #[doc(hidden)]
    pub fn value(self) -> Value {
        Value::string(format!("F{}", self.0))
    }
}

impl Default for FrameManager {
    fn default() -> Self {
        Self {
            frames: HashMap::default(),
            frame_init_hook: None,
            selected: None,
            terminal_top_frames: HashMap::default(),
            next_frame_id: FRAME_ID_BASE,
            last_tty_frame_name: None,
            next_window_id: FIRST_WINDOW_ID.0,
            window_sequence_origin: WindowSequenceOrigin(FIRST_WINDOW_ID),
            old_selected_window: None,
            deleted_windows: HashMap::default(),
            deleted_frames: HashMap::default(),
            deleted_window_parameters: HashMap::default(),
            window_select_count: 0,
            next_navigation_intent_generation: std::num::NonZeroU64::MIN,
            pending_content_transition_intents: PendingContentTransitionIntents::default(),
            window_topology_generation: 1,
            platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
            frame_terminals: FrameTerminals::default(),
            armed_deleted_windows: HashSet::default(),
        }
    }
}

impl GcTrace for FrameManager {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        // Deleted window parameter maps (skipping windows armed as ephemerons
        // for the in-flight major collection).
        for (wid, params) in &self.deleted_window_parameters {
            if !self.armed_deleted_windows.contains(wid) {
                for (k, v) in params {
                    roots.push(*k);
                    roots.push(*v);
                }
            }
        }
        // Frame and window tree parameters
        for frame in self.frames.values() {
            roots.push(frame.name);
            roots.push(frame.icon_name);
            roots.push(frame.focus_frame);
            roots.push(frame.parent_frame);
            roots.push(frame.title);
            if let Some(frame_font) = frame.frame_font {
                roots.push(frame_font);
            }
            if let Some(window_system) = frame.window_system {
                roots.push(window_system);
            }
            roots.extend(frame.parameters.keys().copied());
            for v in frame.parameters.values() {
                roots.push(*v);
            }
            roots.push(frame.face_hash_table);
            frame.face_realization.trace_roots(roots);
            // Chrome string objects in published snapshots are rooted by
            // their own `SharedRoot` leases.
            frame.tree.trace_roots(roots);
            if let Some(mb) = &frame.minibuffer_leaf {
                mb.trace_roots(roots);
            }
        }
    }
}

impl GcTrace for Window {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        // Proportional sizes are HEAP values (`Value::make_float` ->
        // `alloc_float`), and every window node -- internal ones included --
        // owns some.  Leaving them untraced let a collection free a live
        // window's `normal_cols`/`normal_lines`, after which a proportional
        // resize read a dangling slot and produced a different layout.  That
        // showed up as ~10% run-to-run NONDETERMINISM in the window tree for
        // identical input: reading the sizes from Lisp shifted allocation
        // enough to move the GC and hide it.  GNU's `mark_window` marks these
        // slots for the same reason.
        roots.push(self.normal_cols());
        roots.push(self.normal_lines());
        roots.push(self.new_normal());
        match self {
            Window::Leaf {
                position_markers,
                display,
                dedicated,
                ..
            } => {
                roots.push(*dedicated);
                // GNU's `mark_window` traces w->start, w->pointm, and
                // w->old_pointm. The buffer marker chain is weak, so the live
                // window itself must keep the corresponding MarkerObjs alive.
                position_markers.trace_roots(roots);
                for (key, value) in self.parameters() {
                    roots.push(*key);
                    roots.push(*value);
                }
                if let Some(history) = self.history() {
                    roots.push(history.prev_buffers);
                    roots.push(history.next_buffers);
                }
                roots.push(display.display_table);
                roots.push(display.cursor_type);
                roots.push(display.vertical_scroll_bar_type);
                roots.push(display.horizontal_scroll_bar_type);
            }
            Window::Internal { .. } => {
                for (key, value) in self.parameters() {
                    roots.push(*key);
                    roots.push(*value);
                }
            }
        }
    }
}

impl GcTrace for WindowTree {
    /// Trace EVERY node the tree holds, not just those reachable from the
    /// root.
    ///
    /// A node that has been unlinked -- mid-surgery, or on its way out of the
    /// tree -- still owns Lisp values in its window parameters and markers.
    /// Walking from the root would stop rooting them the instant they were
    /// spliced out, which is precisely when they are most likely to be read
    /// again.
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        for node in self.nodes() {
            node.trace_roots(roots);
        }
    }
}

// --- E5-FM-6b WindowSnapshotRowAtY (stage-4 W2/E5) ---

/// Where a window-relative Y falls among the rows a redisplay published.
///
/// GNU has no "nothing here" answer for a Y inside a window's text area, and
/// the reason is that it does not look in a matrix at all: `posn-at-x-y` reaches
/// `buffer_posn_from_coords`, which runs an iterator from the window's start and
/// stops it wherever the walk ends (src/dispnew.c:6278-6285). Below the last
/// line of a short buffer the walk ends by running out of BUFFER — the ZV break
/// in `move_it_in_display_line_to` (src/xdisp.c:10251-10258) — so the answer is
/// point-max, not nil.
///
/// Measured, GNU Emacs 31.0.90, 80x24 pty, buffer `"abcdef\nghijkl\n"`
/// (`scripts/below-content-audit.el`): every column of every screen row from 3
/// down answers buffer position 15, and `posn-actual-col-row` answers row **2**
/// — the row the ITERATOR stopped on, not the row that was clicked. That
/// distinguishes this shape from the other one available to a row-based port,
/// which is to emit filler rows below the buffer and let the click land on one
/// of them; those would report row 3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowSnapshotRowAtY<'a> {
    /// Y is inside this row's own vertical band.
    Within(&'a DisplayRowSnapshot),
    /// No published row reaches Y, and this is the last row above it that
    /// carries buffer text. GNU's iterator comes to rest at ZV here, so the
    /// answer is this row's own end.
    BelowLastTextRow(&'a DisplayRowSnapshot),
    /// No published row reaches Y and none carrying buffer text lies above it:
    /// there is nothing to answer from. GNU reaches the same place through
    /// `pos_visible_p`'s `FRAME_INITIAL_P` early return (src/xdisp.c:1702-1703).
    NoTextRow,
}

// --- E5-FM-6b ChromeLineHit (stage-4 W2/E5) ---

/// What GNU's `mode_line_string` (src/dispnew.c:6444-6519) answers for a click
/// on a window's tab, header or mode line.
///
/// There is no buffer position among these: GNU sets `textpos = -1` for the
/// chrome branch (src/keyboard.c:5900) and the posn's `posn-point` is nil.
#[derive(Clone, Copy, Debug)]
pub struct ChromeLineHit<'a> {
    /// The index of the glyph under X, extended past the row's last glyph by
    /// whole columns.
    pub col: i64,
    /// The chrome row's own index relative to the matrix's first TEXT row --
    /// the number of text rows for a mode line, -1 for a header line.
    pub row: i64,
    pub dx: i64,
    pub dy: i64,
    pub width: i64,
    pub height: i64,
    /// GNU's return value: the string whose glyph is under X.
    pub string: Option<ChromeStringHit<'a>>,
    /// The image under X, which `dx` and `dy` are relative to.
    pub image: Option<&'a super::image_map::ImageSpecRoot>,
}

/// A string of a chrome line and the one of its glyphs that was hit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChromeStringHit<'a> {
    string: &'a PresentedWindowChromeString,
    glyph: ChromeStringGlyph,
}

impl ChromeStringHit<'_> {
    /// `(STRING . CHARPOS)`, the object of a mouse position. EVALUATOR must
    /// be the one that displayed the string.
    pub fn posn_object(self, evaluator: &crate::emacs_core::Context) -> Option<Value> {
        let object = evaluator.materialize(&self.string.object).ok()?.value();
        Some(Value::cons(
            object,
            Value::fixnum(i64::from(self.glyph.charpos)),
        ))
    }
}

/// The cell size and the glyph height of a frame's chrome lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChromeLineUnits {
    line_height: i64,
    column_width: i64,
    glyph_height: ChromeGlyphHeight,
}

/// GNU reports `glyph->ascent + glyph->descent` as a glyph's height.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChromeGlyphHeight {
    /// `append_glyph` (src/term.c) leaves both zero on a terminal.
    None,
    /// The glyph's own height is not kept; its row's height stands for it.
    Row,
}

impl ChromeLineUnits {
    pub fn of_frame(frame: &Frame) -> Self {
        Self {
            line_height: frame.char_height.max(1.0).round() as i64,
            column_width: frame.char_width.max(1.0).round() as i64,
            glyph_height: if frame.effective_window_system().is_none() {
                ChromeGlyphHeight::None
            } else {
                ChromeGlyphHeight::Row
            },
        }
    }

    #[cfg(test)]
    pub(crate) const fn graphical(column_width: i64, line_height: i64) -> Self {
        Self {
            line_height,
            column_width,
            glyph_height: ChromeGlyphHeight::Row,
        }
    }

    #[cfg(test)]
    pub(crate) const fn terminal() -> Self {
        Self {
            line_height: 1,
            column_width: 1,
            glyph_height: ChromeGlyphHeight::None,
        }
    }
}

// --- E5-FM-6b2 part/geometry record impls (stage-4 W2/E5) ---

impl PresentationGeometry {
    #[doc(hidden)]
    pub fn new<S: std::borrow::Borrow<WindowDisplaySnapshot>>(
        frame: FrameId,
        presentation: PresentationId,
        snapshots: impl IntoIterator<Item = S>,
    ) -> Result<Self, GeometryError> {
        let mut windows = HashMap::default();
        for snapshot in snapshots {
            let window = PresentationWindow::from_snapshot(snapshot.borrow())?;
            let id = window.id;
            if windows.insert(id, window).is_some() {
                return Err(GeometryError::DuplicateWindow(id));
            }
        }
        let placement = neomacs_display_protocol::PresentedFramePlacement::new(
            neomacs_display_protocol::DisplayFrameId::new(frame.0),
            neomacs_display_protocol::PresentationId::new(presentation.get()),
            None,
            neomacs_display_protocol::ParentFrameRect::new(0.0, 0.0, 0.0, 0.0)
                .expect("zero root extent is valid for compatibility construction"),
            0,
        );
        Ok(Self {
            presentation,
            frame: PresentationFrame {
                id: frame,
                placement,
                windows,
            },
        })
    }

    #[allow(clippy::too_many_arguments)] // constructor receives the complete immutable frame placement
    #[doc(hidden)]
    pub fn new_with_frame_placement<S: std::borrow::Borrow<WindowDisplaySnapshot>>(
        frame: FrameId,
        presentation: PresentationId,
        parent: Option<FrameId>,
        left: i64,
        top: i64,
        width: u32,
        height: u32,
        external_bar_insets: ExternalBarInsetsPx,
        z_order: i32,
        snapshots: impl IntoIterator<Item = S>,
    ) -> Result<Self, GeometryError> {
        let mut geometry = Self::new(frame, presentation, snapshots)?;
        let (left, top) = if parent.is_some() {
            (left as f32, top as f32)
        } else {
            (0.0, 0.0)
        };
        geometry.frame.placement = neomacs_display_protocol::PresentedFramePlacement::new(
            neomacs_display_protocol::DisplayFrameId::new(frame.0),
            neomacs_display_protocol::PresentationId::new(presentation.get()),
            parent.map(|parent| neomacs_display_protocol::DisplayFrameId::new(parent.0)),
            neomacs_display_protocol::ParentFrameRect::new(left, top, width as f32, height as f32)
                .map_err(|_| GeometryError::InvalidExtent)?,
            z_order,
        )
        .with_external_bar_insets(external_bar_insets.to_protocol_insets());
        Ok(geometry)
    }

    pub const fn frame_placement(&self) -> neomacs_display_protocol::PresentedFramePlacement {
        self.frame.placement
    }

    pub const fn presentation(&self) -> PresentationId {
        self.presentation
    }

    /// Logical source extent captured by this immutable presentation.
    ///
    /// Compatibility publications built by [`Self::new`] predate explicit
    /// frame placement and carry a zero extent.  `None` preserves that unknown
    /// state instead of conflating it with empty content.
    pub fn content_extent(
        &self,
    ) -> Option<neomacs_display_protocol::GeometrySize<neomacs_display_protocol::LogicalPixels>>
    {
        let outer = self.frame.placement.outer_in_parent();
        (outer.width() > 0.0 && outer.height() > 0.0).then_some(*outer.size())
    }

    #[doc(hidden)]
    pub fn window(&self, window: WindowId) -> Option<&PresentationWindow> {
        self.frame.windows.get(&window)
    }
}

impl PresentationWindow {
    #[inline]
    #[doc(hidden)]
    pub fn from_snapshot(snapshot: &WindowDisplaySnapshot) -> Result<Self, GeometryError> {
        Self::from_snapshot_with_mode(snapshot, geometry_positions_mode())
    }

    /// Build one presentation without forcing deferred positions. Cursor paint
    /// wins over explicit logical extent, then legacy canonical lookup is used.
    #[inline]
    #[doc(hidden)]
    pub fn from_snapshot_with_mode(
        snapshot: &WindowDisplaySnapshot,
        mode: GeometryPositionsMode,
    ) -> Result<Self, GeometryError> {
        let outer = PixelRect::from_transport(&snapshot.regions.outer)?;
        let regions = snapshot
            .regions_materialized
            .then(|| WindowRegions::from_transport(&snapshot.regions))
            .transpose()?;
        let mut body_rows =
            HashMap::with_capacity_and_hasher(snapshot.body_rows.len(), Default::default());
        for row in &snapshot.body_rows {
            if body_rows.insert(row.output_row, *row).is_some() {
                return Err(GeometryError::DuplicateBodyRow {
                    window: snapshot.window_id,
                    output_row: row.output_row,
                });
            }
        }
        let mut row_heights =
            HashMap::with_capacity_and_hasher(snapshot.rows.len(), Default::default());
        for row in &snapshot.rows {
            row_heights.insert(row.row, row.height);
        }
        let positions =
            PresentationPositions::from_snapshot(snapshot, body_rows, row_heights, mode)?;
        let cursor = snapshot.logical_cursor_pos().and_then(|cursor| {
            // Paint takes precedence; hidden cursors retain the selected glyph's
            // extent without guessing identity from potentially colliding columns.
            let (width, height) = snapshot
                .phys_cursor
                .as_ref()
                .map(|physical| (physical.width, physical.height))
                .or_else(|| {
                    snapshot
                        .logical_cursor_dimensions
                        .map(|extent| (i64::from(extent.width), i64::from(extent.height)))
                })
                .or_else(|| positions.cursor_dimensions(cursor.row, cursor.col, None))?;
            Some(PresentationCursor {
                x: cursor.x,
                body_y: cursor.y,
                width,
                height,
            })
        });
        Ok(Self {
            id: snapshot.window_id,
            cell_origin: snapshot.cell_origin,
            outer,
            regions,
            positions,
            cursor,
        })
    }
}

impl WindowRegions {
    #[doc(hidden)]
    pub fn from_transport(regions: &PresentedWindowRegions) -> Result<Self, GeometryError> {
        let optional = |rect: Option<TransportRect>| {
            rect.map(|rect| PixelRect::from_transport(&rect))
                .transpose()
        };
        Ok(Self {
            outer: PixelRect::from_transport(&regions.outer)?,
            text_body: PixelRect::from_transport(&regions.text_body)?,
            left_margin_columns: regions.left_margin_columns,
            right_margin_columns: regions.right_margin_columns,
            left_margin: optional(regions.left_margin)?,
            right_margin: optional(regions.right_margin)?,
            left_fringe: optional(regions.left_fringe)?,
            right_fringe: optional(regions.right_fringe)?,
            left_scroll_bar: optional(regions.left_scroll_bar)?,
            right_scroll_bar: optional(regions.right_scroll_bar)?,
            horizontal_scroll_bar: optional(regions.horizontal_scroll_bar)?,
            tab_line: optional(regions.tab_line)?,
            header_line: optional(regions.header_line)?,
            mode_line: optional(regions.mode_line)?,
            right_divider: optional(regions.right_divider)?,
            bottom_divider: optional(regions.bottom_divider)?,
        })
    }

    pub const fn outer(self) -> PixelRect<FrameLogicalSpace> {
        self.outer
    }
    pub const fn text_body(self) -> PixelRect<FrameLogicalSpace> {
        self.text_body
    }
    pub const fn left_margin_columns(self) -> i64 {
        self.left_margin_columns
    }
    pub const fn right_margin_columns(self) -> i64 {
        self.right_margin_columns
    }
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn matches_transport(self, regions: &PresentedWindowRegions) -> bool {
        Self::from_transport(regions).is_ok_and(|other| other == self)
    }
    pub const fn left_margin(self) -> Option<PixelRect<FrameLogicalSpace>> {
        self.left_margin
    }
    pub const fn right_margin(self) -> Option<PixelRect<FrameLogicalSpace>> {
        self.right_margin
    }
    pub const fn left_fringe(self) -> Option<PixelRect<FrameLogicalSpace>> {
        self.left_fringe
    }
    pub const fn right_fringe(self) -> Option<PixelRect<FrameLogicalSpace>> {
        self.right_fringe
    }
    pub const fn left_scroll_bar(self) -> Option<PixelRect<FrameLogicalSpace>> {
        self.left_scroll_bar
    }
    pub const fn right_scroll_bar(self) -> Option<PixelRect<FrameLogicalSpace>> {
        self.right_scroll_bar
    }
    pub const fn horizontal_scroll_bar(self) -> Option<PixelRect<FrameLogicalSpace>> {
        self.horizontal_scroll_bar
    }
    pub const fn tab_line(self) -> Option<PixelRect<FrameLogicalSpace>> {
        self.tab_line
    }
    pub const fn header_line(self) -> Option<PixelRect<FrameLogicalSpace>> {
        self.header_line
    }
    pub const fn mode_line(self) -> Option<PixelRect<FrameLogicalSpace>> {
        self.mode_line
    }
    pub const fn right_divider(self) -> Option<PixelRect<FrameLogicalSpace>> {
        self.right_divider
    }
    pub const fn bottom_divider(self) -> Option<PixelRect<FrameLogicalSpace>> {
        self.bottom_divider
    }
}

impl LogicalPx {
    pub const fn get(self) -> f32 {
        self.0
    }

    #[doc(hidden)]
    pub fn from_i64(value: i64) -> Self {
        Self(value as f32)
    }
}

impl Column {
    pub const fn new(value: i64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> i64 {
        self.0
    }
}

impl Line {
    pub const fn new(value: i64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> i64 {
        self.0
    }
}

impl CellOrigin {
    pub const fn new(column: i64, line: i64) -> Self {
        Self {
            column: Column::new(column),
            line: Line::new(line),
        }
    }

    pub const fn column(self) -> Column {
        self.column
    }

    pub const fn line(self) -> Line {
        self.line
    }
}

impl WindowChromeLine {
    /// The name redisplay publishes this line's strings under.
    pub const fn area(self) -> PresentedWindowChromeArea {
        match self {
            Self::TabLine => PresentedWindowChromeArea::TabLine,
            Self::HeaderLine => PresentedWindowChromeArea::HeaderLine,
            Self::ModeLine => PresentedWindowChromeArea::ModeLine,
        }
    }

    pub const fn part(self) -> WindowPart {
        match self {
            Self::TabLine => WindowPart::TabLine,
            Self::HeaderLine => WindowPart::HeaderLine,
            Self::ModeLine => WindowPart::ModeLine,
        }
    }

    /// The chrome line that PART is.
    pub const fn of_part(part: WindowPart) -> Option<Self> {
        match part {
            WindowPart::TabLine => Some(Self::TabLine),
            WindowPart::HeaderLine => Some(Self::HeaderLine),
            WindowPart::ModeLine => Some(Self::ModeLine),
            WindowPart::Text
            | WindowPart::VerticalBorder
            | WindowPart::LeftFringe
            | WindowPart::RightFringe
            | WindowPart::LeftMargin
            | WindowPart::RightMargin
            | WindowPart::VerticalScrollBar
            | WindowPart::HorizontalScrollBar
            | WindowPart::RightDivider
            | WindowPart::BottomDivider => None,
        }
    }

    /// The [`GlyphRowRole`] of this chrome line inside [`ShownRows`].
    pub const fn glyph_row_role(self) -> neomacs_display_protocol::frame_glyphs::GlyphRowRole {
        match self {
            Self::TabLine => neomacs_display_protocol::frame_glyphs::GlyphRowRole::TabLine,
            Self::HeaderLine => neomacs_display_protocol::frame_glyphs::GlyphRowRole::HeaderLine,
            Self::ModeLine => neomacs_display_protocol::frame_glyphs::GlyphRowRole::ModeLine,
        }
    }
}

impl WindowPart {
    /// The posn payload `make_lispy_position` writes for a click on this part
    /// at frame point `click` (src/keyboard.c:5878-5975). `click` and the
    /// corners stay in the publication's own units; the difference is rounded
    /// once, after it is composed, so a fractional-scale corner cannot move
    /// the payload by a pixel.
    pub fn posn_coordinate(self, click: (f32, f32), origins: PosnOrigins) -> PosnCoordinate {
        let (x, y) = click;
        let ((outer_x, outer_y), (body_x, body_y)) = (origins.outer, origins.text_body);
        match self {
            Self::Text => PosnCoordinate::TextBody {
                x: FramePx::round(x - body_x).from_text_body(),
                y: FramePx::round(y - body_y).from_text_body(),
            },
            Self::LeftMargin | Self::RightMargin | Self::LeftFringe | Self::RightFringe => {
                PosnCoordinate::MarginOrFringe {
                    x: FramePx::round(x - outer_x).from_window(),
                    y: FramePx::round(y - body_y).from_text_body(),
                }
            }
            Self::ModeLine
            | Self::VerticalBorder
            | Self::HeaderLine
            | Self::TabLine
            | Self::VerticalScrollBar
            | Self::HorizontalScrollBar
            | Self::RightDivider
            | Self::BottomDivider => PosnCoordinate::Window {
                x: FramePx::round(x - outer_x).from_window(),
                y: FramePx::round(y - outer_y).from_window(),
            },
        }
    }
    /// The chrome line this part is, if it is one.
    pub(crate) const fn chrome_line(self) -> Option<WindowChromeLine> {
        match self {
            Self::TabLine => Some(WindowChromeLine::TabLine),
            Self::HeaderLine => Some(WindowChromeLine::HeaderLine),
            Self::ModeLine => Some(WindowChromeLine::ModeLine),
            _ => None,
        }
    }

    /// Where the buffer walk looks for a click on this part: GNU's `x2` and
    /// `y2` (src/keyboard.c:5985-5992).
    ///
    /// `x2` is relative to the text area for the text and for what lies to the
    /// right of it, and zero for the rest, which carries no column of its own.
    /// `y2` is `wy` in every case.
    pub const fn walk_coordinate(
        self,
        window_x: i64,
        window_y: i64,
        text_area_left_offset: i64,
        top_chrome_height: i64,
    ) -> TextAreaCoordinate {
        let from_text = window_x - text_area_left_offset;
        let text_area_x = match self {
            Self::Text | Self::RightFringe | Self::RightMargin => from_text,
            // A scroll bar on the left counts as the left.
            Self::VerticalScrollBar if from_text > 0 => from_text,
            Self::VerticalScrollBar
            | Self::ModeLine
            | Self::VerticalBorder
            | Self::HeaderLine
            | Self::TabLine
            | Self::LeftFringe
            | Self::LeftMargin
            | Self::HorizontalScrollBar
            | Self::RightDivider
            | Self::BottomDivider => 0,
        };
        TextAreaCoordinate::new(text_area_x, window_y, top_chrome_height)
    }

    /// The text-area coordinate of a window-relative click on this part, for a
    /// caller whose region was resolved by something other than
    /// [`WindowPartGeometry::classify`].
    ///
    /// `None` for every part but [`Self::Text`], which is what keeps the
    /// guarantee: the presented-geometry hit test and test fixtures can make a
    /// witness, but only by holding a classification that says "text area",
    /// so no route reaches the buffer-position lookup with a mode-line or
    /// header-line coordinate.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) const fn text_area_coordinate(
        self,
        text_area_x: i64,
        window_y: i64,
        top_chrome_height: i64,
    ) -> Option<TextAreaCoordinate> {
        match self {
            Self::Text => Some(TextAreaCoordinate::new(
                text_area_x,
                window_y,
                top_chrome_height,
            )),
            _ => None,
        }
    }

    /// The symbol `make_lispy_position` puts in the posn's AREA slot for this
    /// part (src/keyboard.c:5862-5975).
    ///
    /// `None` for the text area, where GNU puts the buffer POSITION instead --
    /// `posn = make_fixnum (textpos)` at src/keyboard.c:6024 runs only while
    /// `posn` is still nil.
    pub const fn area_symbol(self) -> Option<&'static str> {
        match self {
            Self::Text => None,
            Self::ModeLine => Some("mode-line"),
            Self::VerticalBorder => Some("vertical-line"),
            Self::HeaderLine => Some("header-line"),
            Self::TabLine => Some("tab-line"),
            Self::LeftFringe => Some("left-fringe"),
            Self::RightFringe => Some("right-fringe"),
            Self::LeftMargin => Some("left-margin"),
            Self::RightMargin => Some("right-margin"),
            Self::VerticalScrollBar => Some("vertical-scroll-bar"),
            Self::HorizontalScrollBar => Some("horizontal-scroll-bar"),
            Self::RightDivider => Some("right-divider"),
            Self::BottomDivider => Some("bottom-divider"),
        }
    }
}

impl PosnArea {
    pub const fn symbol_name(self) -> Option<&'static str> {
        match self {
            Self::Window(part) => part.area_symbol(),
            Self::MenuBar => Some("menu-bar"),
            Self::ToolBar => Some("tool-bar"),
            Self::TabBar => Some("tab-bar"),
        }
    }
}

impl TextAreaCoordinate {
    /// X relative to the text area's left edge -- GNU's `xret = mx -
    /// window_box_left (w, TEXT_AREA)` (src/keyboard.c:5882), which is also the
    /// `x2` it hands to `buffer_posn_from_coords` (src/keyboard.c:5985-5991).
    pub const fn text_area_x(self) -> i64 {
        self.text_area_x
    }

    /// Y relative to the WINDOW's top edge, tab and header lines included.
    /// GNU passes `y2 = wy` (src/keyboard.c:5992), not the text-area-relative
    /// value it reports in the posn.
    pub const fn window_y(self) -> i64 {
        self.window_y
    }

    /// Y relative to the top of the text area -- GNU's `yret = wy -
    /// WINDOW_TAB_LINE_HEIGHT (w) - WINDOW_HEADER_LINE_HEIGHT (w)`
    /// (src/keyboard.c:5883), which is the value that reaches the posn and
    /// that `posn-col-row` divides the character cell out of.
    pub const fn text_area_y(self) -> i64 {
        self.text_area_y
    }

    #[doc(hidden)]
    pub const fn new(text_area_x: i64, window_y: i64, top_chrome_height: i64) -> Self {
        Self {
            text_area_x,
            window_y,
            text_area_y: window_y - top_chrome_height,
        }
    }
}

impl WindowCoordinate {
    pub const fn part(self) -> WindowPart {
        match self {
            Self::ChromeLine { line, .. } => line.part(),
            Self::Buffer { part, .. } => part,
        }
    }
}

impl WindowPartGeometry {
    /// Build the classifier's inputs from a window's frame-relative bounds and
    /// the chrome geometry the last redisplay published for it.
    ///
    /// `text_area_left_offset` and `text_area_width` describe the horizontal
    /// box; passing the window's whole width for the latter is the terminal
    /// case, where a window has no fringes and by default no margins.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        bounds: Rect,
        tab_line_height: i64,
        header_line_height: i64,
        mode_line_height: i64,
        text_area_left_offset: i64,
        text_area_width: i64,
        left_margin_width: i64,
        right_margin_width: i64,
        column_width: i64,
        sides: WindowSides,
    ) -> Self {
        let left_x = bounds.x.round() as i64;
        let top_y = bounds.y.round() as i64;
        Self {
            left_x,
            right_x: left_x + bounds.width.round() as i64,
            top_y,
            bottom_y: top_y + bounds.height.round() as i64,
            tab_line_height: tab_line_height.max(0),
            header_line_height: header_line_height.max(0),
            mode_line_height: mode_line_height.max(0),
            text_area_left_offset: text_area_left_offset.max(0),
            text_area_width: text_area_width.max(0),
            left_margin_width: left_margin_width.max(0),
            right_margin_width: right_margin_width.max(0),
            column_width: column_width.max(1),
            sides,
            trim: WindowTrim::Terminal,
        }
    }

    #[must_use]
    pub const fn with_trim(self, trim: WindowTrim) -> Self {
        Self { trim, ..self }
    }

    /// Height of the tab and header lines together -- the offset between a
    /// window-relative Y and a text-area-relative one.
    pub const fn top_chrome_height(self) -> i64 {
        self.tab_line_height + self.header_line_height
    }

    /// The corners a posn payload counts from, as `coordinates_in_window`
    /// reads them (src/window.c:1348-1489). `struct window` holds integral
    /// frame pixels, so these corners are exact.
    pub const fn posn_origins(self) -> PosnOrigins {
        PosnOrigins::from_integral(
            (self.left_x, self.top_y),
            (
                self.left_x + self.text_area_left_offset,
                self.top_y + self.top_chrome_height(),
            ),
        )
    }

    /// GNU `coordinates_in_window` (src/window.c:1348-1489). X and Y are
    /// frame-relative pixels; `None` is `ON_NOTHING`.
    ///
    /// The branch order is GNU's, and it is load-bearing: the mode line is
    /// tested before the text area, so the bottom row of a window is never a
    /// text coordinate, and the tab and header lines are tested before it too,
    /// so Y = 0 in a window with a header line IS the header line. GNU's own
    /// `posn-at-x-y` doc string says as much -- "the text area includes the
    /// header-line and the tab-line of the window".
    pub fn classify(self, x: i64, y: i64) -> Option<WindowPart> {
        // "Outside any interesting row or column?" (src/window.c:1360-1362)
        if y < self.top_y || y >= self.bottom_y || x < self.left_x || x >= self.right_x {
            return None;
        }
        // On a terminal every extent below is zero.
        let trim = match self.trim {
            WindowTrim::Terminal => GraphicalWindowTrim::default(),
            WindowTrim::Graphical(trim) => trim,
        };

        // The dividers and the horizontal scroll bar, src/window.c:1364-1388.
        let mode_line_bottom = self.bottom_y - trim.bottom_divider;
        let mode_line_top = mode_line_bottom - self.mode_line_height;
        if y >= mode_line_bottom {
            return Some(WindowPart::BottomDivider);
        }
        if !self.sides.rightmost && trim.right_divider > 0 && x >= self.right_x - trim.right_divider
        {
            return Some(WindowPart::RightDivider);
        }
        // GNU includes the first pixel row below the bar.
        if trim.horizontal_scroll_bar > 0
            && y >= mode_line_top - trim.horizontal_scroll_bar
            && y <= mode_line_top
        {
            return Some(WindowPart::HorizontalScrollBar);
        }

        // The mode/tab/header line test, src/window.c:1389-1421. GNU's own
        // `||` chain: whichever matches first wins, and the mode line is first.
        let chrome_line = if self.mode_line_height > 0 && y >= mode_line_top {
            Some(WindowPart::ModeLine)
        } else if self.tab_line_height > 0 && y < self.top_y + self.tab_line_height {
            Some(WindowPart::TabLine)
        } else if self.header_line_height > 0 && y < self.top_y + self.top_chrome_height() {
            Some(WindowPart::HeaderLine)
        } else {
            None
        };
        if let Some(line) = chrome_line {
            // "If it's under/over the scroll bar portion of the mode/header
            // line, say it's on the vertical line."  No terminal X is within
            // less than one column of `right_x`.
            let on_border = trim.right_divider == 0
                && if trim.left_scroll_bar > 0 {
                    !self.sides.leftmost && x - self.left_x < self.column_width
                } else {
                    !self.sides.rightmost && self.right_x - x < self.column_width
                };
            return Some(if on_border {
                WindowPart::VerticalBorder
            } else {
                line
            });
        }

        // `WINDOW_BOX_LEFT_EDGE_X` and `WINDOW_BOX_RIGHT_EDGE_X`.
        let box_left = self.left_x + trim.left_scroll_bar;
        let box_right = self.right_x - trim.right_divider - trim.right_scroll_bar - 1;
        if x < box_left || x > box_right {
            return Some(WindowPart::VerticalScrollBar);
        }

        // "Need to say x > right_x rather than >=, since on character
        // terminals, the vertical line's x coordinate is right_x."
        // (src/window.c:1455-1462)
        if !self.sides.rightmost
            && trim.right_divider == 0
            && !trim.has_vertical_scroll_bar()
            && x > box_right - self.column_width
        {
            return Some(WindowPart::VerticalBorder);
        }

        let text_left = self.left_x + self.text_area_left_offset;
        let text_right = text_left + self.text_area_width;
        if x < text_left {
            let in_margin = match trim.fringes {
                FringePlacement::InsideMargins => x < box_left + self.left_margin_width,
                FringePlacement::OutsideMargins { left, .. } => x >= box_left + left,
            };
            return Some(if self.left_margin_width > 0 && in_margin {
                WindowPart::LeftMargin
            } else {
                WindowPart::LeftFringe
            });
        }
        if x >= text_right {
            let in_margin = match trim.fringes {
                FringePlacement::InsideMargins => x >= box_right - self.right_margin_width,
                FringePlacement::OutsideMargins { right, .. } => x < box_right - right,
            };
            return Some(if self.right_margin_width > 0 && in_margin {
                WindowPart::RightMargin
            } else {
                WindowPart::RightFringe
            });
        }

        // "Everything special ruled out - must be on text area"
        Some(WindowPart::Text)
    }

    /// Classify a frame-relative coordinate and carry it into the branch
    /// `make_lispy_position` takes for that part (src/keyboard.c:5862-6000).
    pub fn resolve(self, x: i64, y: i64) -> Option<WindowCoordinate> {
        let part = self.classify(x, y)?;
        let window_x = x - self.left_x;
        let window_y = y - self.top_y;
        if let Some(line) = part.chrome_line() {
            return Some(WindowCoordinate::ChromeLine {
                line,
                window_x,
                window_y,
            });
        }
        Some(WindowCoordinate::Buffer {
            part,
            window_x,
            window_y,
            at: part.walk_coordinate(
                window_x,
                window_y,
                self.text_area_left_offset,
                self.top_chrome_height(),
            ),
        })
    }
}

impl PresentationPositions {
    #[inline]
    #[doc(hidden)]
    pub fn from_snapshot(
        snapshot: &WindowDisplaySnapshot,
        body_rows: HashMap<i64, PresentedBodyRowSnapshot>,
        row_heights: HashMap<i64, i64>,
        mode: GeometryPositionsMode,
    ) -> Result<Self, GeometryError> {
        if mode == GeometryPositionsMode::On {
            if let Some(rows) = snapshot.point_rows.as_ref() {
                // The merge ranks equal source positions by descriptor Vec
                // index, not visual row id. Ignore empty descriptors, exactly
                // as iter_points does, and report its first missing mapping.
                let first_missing = rows
                    .rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| !body_rows.contains_key(&row.row()))
                    .filter_map(|(index, row)| {
                        row.min_buffer_position()
                            .map(|position| ((position, index), row.row()))
                    })
                    .min_by_key(|(rank, _)| *rank);
                if let Some((_, output_row)) = first_missing {
                    return Err(GeometryError::MissingBodyRow {
                        window: snapshot.window_id,
                        output_row,
                    });
                }
                return Ok(Self::Deferred(Arc::new(DeferredPositions {
                    rows: rows.clone(),
                    body_rows,
                    row_heights,
                    positions: OnceLock::new(),
                })));
            }
        }
        // Legacy flat snapshots and the OFF arm preserve their exact original
        // traversal and eager error order, including unsorted compatibility data.
        snapshot
            .iter_points()
            .map(|point| {
                let body_row = body_rows
                    .get(&point.row)
                    .ok_or(GeometryError::MissingBodyRow {
                        window: snapshot.window_id,
                        output_row: point.row,
                    })?;
                Ok(project_point(point, body_row, &row_heights))
            })
            .collect::<Result<Vec<_>, GeometryError>>()
            .map(Self::Eager)
    }

    #[inline]
    #[doc(hidden)]
    pub fn as_slice(&self) -> &[PresentationPosition] {
        match self {
            Self::Eager(points) => points,
            Self::Deferred(source) => source.positions.get_or_init(|| {
                source
                    .rows
                    .iter_points()
                    .map(|point| {
                        let body_row = &source.body_rows[&point.row];
                        project_point(point, body_row, &source.row_heights)
                    })
                    .collect()
            }),
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn cursor_dimensions(
        &self,
        body_row: i64,
        col: i64,
        physical: Option<&WindowCursorSnapshot>,
    ) -> Option<(i64, i64)> {
        match self {
            Self::Eager(points) => {
                let point = points
                    .iter()
                    .find(|point| point.body_row == body_row && point.col == col);
                let width = physical
                    .map(|cursor| cursor.width)
                    .or_else(|| point.map(|p| p.width))?;
                let height = physical
                    .map(|cursor| cursor.height)
                    .or_else(|| point.map(|p| p.height))?;
                Some((width, height))
            }
            Self::Deferred(source) => {
                if let Some(cursor) = physical {
                    return Some((cursor.width, cursor.height));
                }
                // Preserve first canonical source match, including markers and
                // several output rows mapped to the same body row. No glyph
                // preference or visual-row sort is allowed here.
                source
                    .rows
                    .rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| {
                        source
                            .body_rows
                            .get(&row.row())
                            .is_some_and(|mapped| mapped.body_row == body_row)
                    })
                    .filter_map(|(row_index, row)| {
                        row.points()
                            .enumerate()
                            .find(|(_, point)| point.col == col)
                            .map(|(source_index, point)| {
                                (
                                    (point.buffer_pos, row_index, source_index),
                                    (point.width, point.height),
                                )
                            })
                    })
                    .min_by_key(|(rank, _)| *rank)
                    .map(|(_, dimensions)| dimensions)
            }
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    #[doc(hidden)]
    pub fn is_materialized(&self) -> bool {
        match self {
            Self::Eager(_) => true,
            Self::Deferred(source) => source.positions.get().is_some(),
        }
    }
}

impl PartialEq for PresentationPositions {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for PresentationPositions {}

impl std::fmt::Debug for PresentationPositions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_slice().fmt(f)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GeometryError {
    SnapshotWindowMismatch,
    DuplicateWindow(WindowId),
    MissingBodyRow { window: WindowId, output_row: i64 },
    DuplicateBodyRow { window: WindowId, output_row: i64 },
    NonFiniteCoordinate,
    InvalidExtent,
}

/// Numeric process-wide mode published by OnceLock; safe to copy across threads.
/// Contains no Lisp values, live window references, or mutable evaluator state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub enum GeometryPositionsMode {
    Off,
    On,
}

impl GeometryPositionsMode {
    #[inline]
    #[doc(hidden)]
    pub fn from_setting(setting: Option<&str>) -> Self {
        if setting.is_none()
            || setting.is_some_and(|value| {
                let value = value.trim();
                ["on", "1", "true", "yes"]
                    .iter()
                    .any(|enabled| value.eq_ignore_ascii_case(enabled))
            })
        {
            Self::On
        } else {
            Self::Off
        }
    }
}

#[inline]
pub(crate) fn geometry_positions_mode() -> GeometryPositionsMode {
    static MODE: OnceLock<GeometryPositionsMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        GeometryPositionsMode::from_setting(
            std::env::var("NEOMACS_PRESENT_GEOMETRY_LAZY")
                .ok()
                .as_deref(),
        )
    })
}

// --- E5-FM-6b2 project_point (stage-4 W2/E5) ---

#[inline]
pub(crate) fn project_point(
    point: DisplayPointSnapshot,
    body_row: &PresentedBodyRowSnapshot,
    row_heights: &HashMap<i64, i64>,
) -> PresentationPosition {
    PresentationPosition {
        role: point.role,
        buffer_pos: point.buffer_pos,
        x: point.x,
        body_y: body_row.body_y,
        width: point.width,
        height: point.height,
        // Compatibility snapshots can contain only points. Real publications
        // retain canonical mixed-font, raised-text and line-spacing extents.
        row_height: row_heights.get(&point.row).copied().unwrap_or(point.height),
        body_row: body_row.body_row,
        col: point.col,
    }
}

// --- E5-K2 data accessors (stage-4 W2/E5) ---

impl Frame {
    /// The terminal this frame is on (GNU `FRAME_TERMINAL`).
    pub fn terminal_id(&self) -> u64 {
        self.terminal_id
    }
    pub fn host_title_lisp_string(&self) -> neovm_value::heap_types::LispString {
        self.title
            .as_lisp_string()
            .filter(|ls| !ls.as_bytes().is_empty())
            .or_else(|| {
                self.name
                    .as_lisp_string()
                    .filter(|ls| !ls.as_bytes().is_empty())
            })
            .cloned()
            .unwrap_or_else(|| neovm_value::heap_types::LispString::from_utf8("Neomacs"))
    }

    /// Return the frame's output method symbol.
    ///
    /// GNU separates the backend output method (`FRAME_WINDOW_P`) from the
    /// Lisp `window-system` frame parameter, and `Fwindow_system` reads only
    /// the output method (src/frame.c:415-436). The internal kind installed
    /// by [`Frame::set_window_system`] is therefore the sole source; a Lisp
    /// `window-system` parameter write never turns a termcap frame into a
    /// window-system frame. Frames no backend created use
    /// [`Frame::install_backend_less_gui_kind`] (fixtures) to install a GUI
    /// output method.
    pub fn effective_window_system(&self) -> Option<Value> {
        self.window_system.filter(|value| value.is_truthy())
    }

    pub fn known_parameter(&self, key: FrameParam) -> Option<Value> {
        self.parameters.get(&key.symbol()).copied()
    }

    /// GNU `FRAME_COLUMN_WIDTH`.
    pub fn column_width(&self) -> FrameColumnWidth {
        FrameColumnWidth::from_char_width(self.char_width)
    }

    /// GNU `FRAME_LINE_HEIGHT`.
    pub fn line_height(&self) -> FrameLineHeight {
        FrameLineHeight::from_cell_size(WindowBodyCellSize::new(self.char_width, self.char_height))
    }

    /// GNU `FRAME_TEXT_TO_PIXEL_WIDTH (f, 0)` (`src/frame.h:1790-1794`): the
    /// vertical scroll-bar area, both fringes and both internal borders.  The
    /// one owner of the frame's non-text width: the WM hints and every
    /// text-to-native resize conversion read it.
    pub fn non_text_width(&self) -> u32 {
        saturating_pixels(
            self.horizontal_non_text_width()
                .saturating_add(self.internal_border_width().saturating_mul(2)),
        )
    }

    /// GNU `FRAME_TEXT_TO_PIXEL_HEIGHT (f, 0)` (`src/frame.h:1796-1800`) plus
    /// the GTK menu and tool bars (`src/gtkutil.c:2040-2041`): every bar above
    /// the text, the horizontal scroll-bar area and both internal borders.
    /// Neomacs draws the menu, tool, compact and tab bars inside the frame's
    /// surface, so all of them count, as GNU's outer widget does.
    pub fn non_text_height(&self) -> u32 {
        saturating_pixels(
            i64::from(self.chrome_top_height_px())
                .saturating_add(self.horizontal_scroll_bar_area_height())
                .saturating_add(self.internal_border_width().saturating_mul(2)),
        )
    }

    /// GNU `FRAME_PIXEL_TO_TEXT_WIDTH (f, width)` (`src/frame.h:1804-1808`):
    /// the text width of a NATIVE pixel width, the inverse of
    /// [`Frame::non_text_width`].
    pub fn pixel_to_text_width(&self, native: u32) -> u32 {
        native.saturating_sub(self.non_text_width())
    }

    /// GNU `FRAME_PIXEL_TO_TEXT_HEIGHT (f, height)` (`src/frame.h:1810-1814`),
    /// with the in-surface bars as in [`Frame::non_text_height`].
    pub fn pixel_to_text_height(&self, native: u32) -> u32 {
        native.saturating_sub(self.non_text_height())
    }

    /// GNU `FRAME_TEXT_COLS_TO_PIXEL_WIDTH (f, cols)` (`src/frame.h:1742-1746`).
    pub fn text_cols_to_pixel_width(&self, columns: TextColumns) -> u32 {
        saturating_pixels(
            self.column_width()
                .span(columns)
                .saturating_add(i64::from(self.non_text_width())),
        )
    }

    /// GNU `FRAME_TEXT_LINES_TO_PIXEL_HEIGHT (f, lines)` plus the outer bars
    /// (see [`Frame::non_text_height`]).
    pub fn text_lines_to_pixel_height(&self, lines: TextLines) -> u32 {
        saturating_pixels(
            self.line_height()
                .span(lines)
                .saturating_add(i64::from(self.non_text_height())),
        )
    }

    /// GNU `xg_wm_set_size_hint` (`src/gtkutil.c:2032-2046`): the resize
    /// increments are the canonical cell, or one pixel when GRID says the
    /// frame resizes pixelwise, and the base and minimum sizes are the frame
    /// with one text column and one text line, "so base_height/width does not
    /// become zero".
    pub fn gui_geometry_hints(&self, grid: ResizeGrid) -> GuiFrameGeometryHints {
        let base_width = self.text_cols_to_pixel_width(TextColumns(1));
        let base_height = self.text_lines_to_pixel_height(TextLines(1));
        GuiFrameGeometryHints {
            base_width,
            base_height,
            min_width: base_width,
            min_height: base_height,
            width_inc: match grid {
                ResizeGrid::Characters => saturating_pixels(self.column_width().px()),
                ResizeGrid::Pixels => 1,
            },
            height_inc: match grid {
                ResizeGrid::Characters => saturating_pixels(self.line_height().px()),
                ResizeGrid::Pixels => 1,
            },
        }
    }

    /// Find a window by ID.
    pub fn find_window(&self, id: WindowId) -> Option<&Window> {
        if let Some(window) = self.tree.find(id) {
            return Some(window);
        }
        self.minibuffer_leaf.as_ref().and_then(|window| {
            if window.id() == id {
                Some(window)
            } else {
                None
            }
        })
    }

    pub fn active_presentation(&self) -> Option<PresentationId> {
        match &self.presentation_state.active {
            Some(active) => Some(active.geometry.presentation()),
            _ => None,
        }
    }

    /// Geometry for the presentation currently used by renderer drawing and
    /// hit testing. Prepared geometry is deliberately inaccessible here.
    pub fn active_presentation_geometry(&self) -> Option<&PresentationGeometry> {
        match &self.presentation_state.active {
            Some(active) => Some(active.geometry.as_ref()),
            None => None,
        }
    }

    /// Typed publication for WINDOW in the renderer-active presentation.
    ///
    /// Rectangles are available through either variant, but callers that want
    /// semantic evidence about the live buffer must explicitly match
    /// [`WindowPresentationSnapshot::LiveWindow`]. Keeping the domain attached
    /// to the snapshot prevents a hit and an unrelated boolean from drifting
    /// apart as they pass through interaction code.
    pub fn active_window_presentation(
        &self,
        window: WindowId,
    ) -> Option<&WindowPresentationSnapshot> {
        self.presentation_state
            .active
            .as_ref()?
            .publications
            .iter()
            .find(|publication| publication.window_id() == window)
    }

    /// Latest completed redisplay output for WINDOW-ID, independent of which
    /// presentation is renderer-active.
    pub fn redisplay_snapshot(&self, id: WindowId) -> Option<&WindowDisplaySnapshot> {
        self.redisplay_cache.get(&id).map(|snapshot| &**snapshot)
    }

    /// Shared handle to the latest completed redisplay output for WINDOW-ID.
    pub fn shared_redisplay_snapshot(&self, id: WindowId) -> Option<Arc<WindowDisplaySnapshot>> {
        self.redisplay_cache.get(&id).cloned()
    }

    /// Keep only the cache entries `keep` accepts. Does not touch the
    /// scroll-carried cache; the caller clears that when the presentation
    /// changes.
    pub fn retain_redisplay_cache(
        &mut self,
        f: impl FnMut(&WindowId, &mut Arc<WindowDisplaySnapshot>) -> bool,
    ) {
        self.redisplay_cache.retain(f);
    }

    /// Append completed snapshots. Does not clear the scroll-carried cache.
    pub fn extend_redisplay_cache(
        &mut self,
        entries: impl IntoIterator<Item = (WindowId, Arc<WindowDisplaySnapshot>)>,
    ) {
        self.redisplay_cache.extend(entries);
    }

    /// Drop one window's completed snapshot. The scroll-carried entry is
    /// separate and stays until the caller removes it.
    pub fn remove_redisplay_cache_entry(
        &mut self,
        id: WindowId,
    ) -> Option<Arc<WindowDisplaySnapshot>> {
        self.redisplay_cache.remove(&id)
    }

    /// Replace the completed-snapshot map and drop scroll-carried entries,
    /// which are only valid for the map they were measured against.
    pub fn replace_redisplay_cache(
        &mut self,
        entries: impl IntoIterator<Item = (WindowId, Arc<WindowDisplaySnapshot>)>,
    ) {
        self.redisplay_cache.clear();
        self.redisplay_cache.extend(entries);
        self.scroll_carried_cache.clear();
    }

    /// Insert one completed snapshot without clearing the rest of the map.
    pub fn insert_redisplay_cache_entry(
        &mut self,
        id: WindowId,
        snapshot: Arc<WindowDisplaySnapshot>,
    ) {
        self.redisplay_cache.insert(id, snapshot);
    }

    /// Shared handle to the latest scroll-carried viewport snapshot for WINDOW-ID.
    pub fn shared_scroll_carried_snapshot(
        &self,
        id: WindowId,
    ) -> Option<Arc<WindowDisplaySnapshot>> {
        self.scroll_carried_cache.get(&id).cloned()
    }

    /// Update or clear the scroll-carried viewport snapshot for WINDOW-ID.
    pub fn set_scroll_carried_snapshot(
        &mut self,
        id: WindowId,
        snapshot: Option<Arc<WindowDisplaySnapshot>>,
    ) {
        match snapshot {
            Some(snapshot) => {
                self.scroll_carried_cache.insert(id, snapshot);
            }
            None => {
                self.scroll_carried_cache.remove(&id);
            }
        }
    }

    /// Drop every scroll-carried viewport snapshot on this frame.
    pub fn clear_scroll_carried_cache(&mut self) {
        self.scroll_carried_cache.clear();
    }

    /// GNU `window_from_coordinates` (src/window.c:1686-1750): the first window
    /// of this frame whose `coordinates_in_window` is not `ON_NOTHING`, with
    /// the part it landed on.
    ///
    /// The order is GNU's `foreach_window`: the root window's leaves in tree
    /// order, then the minibuffer window, which is the root's `next` sibling in
    /// GNU's tree (`make_frame` links them, src/frame.c) and so is visited by
    /// the same walk. That is why a Y one row below a window with no mode line
    /// answers the MINIBUFFER's position rather than nothing.
    pub(crate) fn coordinate_hit(&self, x: i64, y: i64) -> Option<FrameCoordinateHit> {
        self.coordinate_hit_with(x, y, None)
    }
}

impl FrameManager {
    /// The only conversion from native identity to GNU's printable sequence.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn window_sequence_number(&self, window: WindowId) -> WindowSequenceNumber {
        self.window_sequence_origin
            .sequence_number(window, WindowId(self.next_window_id))
    }

    /// `framep` of a deleted frame. Live frames are not stored here.
    pub fn deleted_frame_output(&self, id: FrameId) -> Option<Value> {
        self.deleted_frames
            .get(&id)
            .map(|tombstone| tombstone.lisp_value())
    }

    /// Tombstone for a deleted frame still reachable from Lisp.
    pub fn deleted_frame(&self, id: FrameId) -> Option<DeletedFrameTombstone> {
        self.deleted_frames.get(&id).copied()
    }

    /// Get a frame by ID.
    pub fn get(&self, id: FrameId) -> Option<&Frame> {
        self.frames.get(&id)
    }

    /// Get a mutable frame by ID.
    pub fn get_mut(&mut self, id: FrameId) -> Option<&mut Frame> {
        self.frames.get_mut(&id)
    }

    pub fn frames(&self) -> impl Iterator<Item = &Frame> {
        self.frames.values()
    }

    pub fn frames_mut(&mut self) -> impl Iterator<Item = &mut Frame> {
        self.frames.values_mut()
    }

    /// Get the selected frame.
    pub fn selected_frame(&self) -> Option<&Frame> {
        self.selected.and_then(|id| self.frames.get(&id))
    }

    /// Borrow the selected window from the current frame/window storage.
    ///
    /// A fresh one-frame, one-window context needs no hashed ID probes. Only
    /// small singleton tables use iteration: a table reduced after frame or
    /// window churn can retain a large allocation and must use keyed lookup.
    /// Exact keys are still checked, including the separate minibuffer leaf.
    /// Nothing is cached across mutations; the owning mutator's borrow keeps
    /// the selection and displayed buffer stable for this read.
    #[inline(always)]
    pub fn selected_window(&self) -> Option<&Window> {
        let selected = self.selected?;
        let frame = if self.frames.len() == 1 && self.frames.capacity() <= 7 {
            self.frames
                .iter()
                .next()
                .filter(|(id, _)| **id == selected)
                .map(|(_, frame)| frame)?
        } else {
            self.frames.get(&selected)?
        };
        if frame.tree.nodes.len() == 1 && frame.tree.nodes.capacity() <= 7 {
            frame
                .tree
                .nodes
                .iter()
                .next()
                .filter(|(id, _)| **id == frame.selected_window)
                .map(|(_, window)| window)
                .or_else(|| {
                    frame
                        .minibuffer_leaf
                        .as_ref()
                        .filter(|window| window.id() == frame.selected_window)
                })
        } else {
            frame.selected_window()
        }
    }

    /// List live frames newest first, matching GNU's prepend-only frame list.
    pub fn frame_list(&self) -> Vec<FrameId> {
        // IDs are assigned monotonically and never reused, so their reverse
        // order is creation order without a parallel mutable order ledger.
        let mut frames: Vec<_> = self.frames.keys().copied().collect();
        frames.sort_unstable_by_key(|id| std::cmp::Reverse(id.0));
        frames
    }

    /// Return the frame containing a live window ID, if any.
    pub fn find_window_frame_id(&self, window_id: WindowId) -> Option<FrameId> {
        self.frames.iter().find_map(|(frame_id, frame)| {
            frame.find_window(window_id)?.is_leaf().then_some(*frame_id)
        })
    }
}

// --- E5-K2 FrameCoordinateHit (stage-4 W2/E5) ---

/// The window and part a frame-relative coordinate resolved to.
///
/// GNU returns the window from `window_from_coordinates` and the part through
/// an out-parameter; bundling them means a caller cannot use one without the
/// other, and cannot pair a part with a window that was not the one classified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameCoordinateHit {
    pub window: WindowId,
    pub geometry: WindowPartGeometry,
    pub coordinate: WindowCoordinate,
}

// --- E5-K2 data accessors (stage-4 W2/E5) ---

impl Frame {
    pub fn name_runtime_string_owned(&self) -> String {
        self.name
            .as_lisp_string()
            .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
            .unwrap_or_default()
    }

    pub fn recalculate_minibuffer_bounds(&mut self) {
        self.reposition_minibuffer_below_root();
    }

    /// Get the selected window.
    pub fn selected_window(&self) -> Option<&Window> {
        self.find_window(self.selected_window)
    }

    pub fn layout_inputs(&self) -> FrameLayoutInputState {
        let window_system = self.effective_window_system();
        FrameLayoutInputState {
            id: self.id,
            geometry: (
                self.width,
                self.height,
                redisplay_f32_bits(self.char_width),
                redisplay_f32_bits(self.char_height),
                redisplay_f32_bits(self.font_pixel_size),
                redisplay_f32_bits(self.font_ascent),
            ),
            device_scale_bits: self.device_scale_factor.to_bits(),
            visible: self.visibility.is_visible(),
            displays_chrome: self.displays_chrome,
            has_window_system: window_system.is_some(),
            window_system_symbol: window_system.and_then(Value::as_bare_symbol_id),
            smallest_opened_font_height: match self.display_identity() {
                FrameDisplayIdentity::None => None,
                FrameDisplayIdentity::Graphical(identity) => {
                    Some(identity.smallest_opened_font_height())
                }
            },
        }
    }

    /// Update the frame's internal window-system kind and keep the Lisp-visible
    /// frame parameter in sync.
    ///
    /// The field is the backend kind; the parameter is its Lisp projection.
    /// This is the only path that can retract the kind (pass `None`).
    pub fn set_window_system(&mut self, window_system: Option<Value>) {
        if window_system.is_some() {
            // Activate before GUI configurations can clone these logical
            // windows. Batch/TTY construction remains allocation-free.
            self.tree.for_each_leaf_mut(|window| {
                if let Some(display) = window.display_mut() {
                    display.glyph_matrix_row_scale.activate();
                }
            });
            if let Some(display) = self.minibuffer_leaf.as_mut().and_then(Window::display_mut) {
                display.glyph_matrix_row_scale.activate();
            }
        }
        self.window_system = window_system;
        match window_system {
            Some(value) => {
                self.set_parameter(FrameQueryParam::WindowSystem.symbol(), value);
                if self.owns_live_native_window() {
                    self.native_window.get_or_insert_default();
                } else {
                    self.native_window = None;
                }
            }
            None => {
                self.native_window = None;
                self.remove_parameter(FrameQueryParam::WindowSystem.symbol());
            }
        }
    }

    /// Fixture constructor for a frame no native backend created: install the
    /// output method a backend would have set through
    /// [`Frame::set_window_system`].
    ///
    /// GNU's Lisp `window-system` frame parameter never changes a frame's
    /// output method (src/frame.c:415-436), so tests and batch fixtures that
    /// model a GUI frame use this Rust-side path instead of writing the
    /// parameter. Production frames get their kind from the backend; the
    /// method is in-crate (`pub(crate)`) and widens to `pub` only in a
    /// `test-support` build, the signed B3 class.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn install_backend_less_gui_kind(&mut self, kind: WindowSystemKind) {
        self.set_window_system(Some(Value::symbol(kind.name())));
    }

    pub fn fixed_parameter(&self, key: FrameQueryParam) -> Option<Value> {
        self.parameter_key(key.into())
    }

    /// The frame's native display identity (X display / Wayland / none).
    ///
    /// Pure read of the eval-owned field; the writers stay in the display
    /// layer's `DisplayFrameExt::set_display_identity`, which also maintains
    /// the `display` frame parameter.
    pub fn display_identity(&self) -> &FrameDisplayIdentity {
        &self.display_identity
    }

    pub fn horizontal_non_text_width(&self) -> i64 {
        if self.effective_window_system().is_none() {
            return 0;
        }

        let left_fringe = self.default_left_fringe_width();
        let right_fringe = self.default_right_fringe_width();
        let scroll_bar_width = self.vertical_scroll_bar_area_width();

        left_fringe
            .saturating_add(right_fringe)
            .saturating_add(scroll_bar_width)
    }

    /// Select a window by ID.
    pub fn select_window(&mut self, id: WindowId) -> bool {
        if self.find_window(id).is_some() {
            // GNU `Fselect_window` does NOT touch
            // `frame->old_selected_window`. That field is only
            // updated by `window_change_record`, which runs from
            // `run_window_change_functions` at redisplay time
            // (`src/window.c:3954-3990`). neomacs's analog lives
            // in `builtins/hooks.rs::frame_window_hook_record_from_live_state`
            // — it stores the new "old" inside `window_hook_record`
            // and propagates it back to `Frame::old_selected_window`
            // there. Window audit Critical 8 in
            // `drafts/window-system-audit.md`.
            self.selected_window = id;
            true
        } else {
            false
        }
    }

    /// Find a mutable window by ID.
    /// The root of this frame's window tree.
    pub fn root_window(&self) -> &Window {
        self.tree.root()
    }

    /// Which sides of a window with these bounds have no neighbour.
    ///
    /// GNU compares with the root window. The frame is wider by its internal
    /// borders.
    pub fn sides_of(&self, bounds: &Rect) -> WindowSides {
        let root = self.root_window().bounds();
        WindowSides {
            leftmost: bounds.x < root.x + 1.0,
            rightmost: bounds.right() > root.right() - 1.0,
        }
    }

    /// This frame's window tree.
    ///
    /// Prefer this over [`Frame::root_window`] for anything that walks or
    /// edits more than one node: the tree is what owns the nodes, and is the
    /// only handle that can hand out one node at a time.
    pub fn tree(&self) -> &WindowTree {
        &self.tree
    }

    /// Mutable counterpart of [`Frame::tree`].
    pub fn tree_mut(&mut self) -> &mut WindowTree {
        &mut self.tree
    }

    pub fn find_window_mut(&mut self, id: WindowId) -> Option<&mut Window> {
        // `self.tree` rather than `self.root_window_mut()`: the accessor
        // borrows all of `self`, which would keep the tree borrow alive across
        // the `minibuffer_leaf` arm below.  Naming the field lets the borrow
        // checker split the two, exactly as the old direct field access did.
        if let Some(window) = self.tree.find_mut(id) {
            return Some(window);
        }
        self.minibuffer_leaf.as_mut().and_then(|window| {
            if window.id() == id {
                Some(window)
            } else {
                None
            }
        })
    }

    /// All leaf window IDs.
    pub fn window_list(&self) -> Vec<WindowId> {
        self.tree.leaf_ids()
    }

    /// Columns (based on default char width).
    pub fn columns(&self) -> u32 {
        (self.width as f32 / self.char_width) as u32
    }

    /// Lines (based on default char height).
    pub fn lines(&self) -> u32 {
        (self.height as f32 / self.char_height) as u32
    }

    /// Activate a renderer-confirmed presentation and return the identity it
    /// replaced. Re-activating the current presentation is idempotent.
    pub fn activate_display_presentation(
        &mut self,
        presentation: PresentationId,
    ) -> Result<Option<PresentationId>, PresentationActivateError> {
        if self
            .presentation_state
            .active
            .as_ref()
            .is_some_and(|active| active.geometry.presentation() == presentation)
        {
            return Ok(None);
        }
        let prepared = self
            .presentation_state
            .prepared
            .remove(&presentation)
            .ok_or(PresentationActivateError::UnknownPresentation(presentation))?;
        let replaced = self
            .presentation_state
            .active
            .replace(prepared)
            .map(|active| active.geometry.presentation());
        Ok(replaced)
    }

    /// Discard a presentation that never became renderer-visible.
    /// Its accepted window output and completed geometry remain Lisp redisplay
    /// evidence until another completed layout replaces them.
    pub fn discard_display_presentation(&mut self, presentation: PresentationId) -> bool {
        self.presentation_state
            .prepared
            .remove(&presentation)
            .is_some()
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn retire_display_presentation(&mut self, presentation: PresentationId) -> bool {
        if self
            .presentation_state
            .active
            .as_ref()
            .is_some_and(|active| active.geometry.presentation() == presentation)
        {
            self.presentation_state.active = None;
            true
        } else {
            false
        }
    }

    /// [`Self::coordinate_hit`] with one window's geometry taken from a
    /// snapshot the caller has just produced rather than from the retained one.
    pub fn coordinate_hit_with(
        &self,
        x: i64,
        y: i64,
        recomputed: Option<(WindowId, &WindowDisplaySnapshot)>,
    ) -> Option<FrameCoordinateHit> {
        for id in self.live_window_ids_with_minibuffer() {
            let snapshot = match recomputed {
                Some((recomputed_id, snapshot)) if recomputed_id == id => Some(snapshot),
                _ => self.redisplay_snapshot(id),
            };
            let Some(geometry) = self.window_part_geometry_from(id, snapshot) else {
                continue;
            };
            if let Some(coordinate) = geometry.resolve(x, y) {
                return Some(FrameCoordinateHit {
                    window: id,
                    geometry,
                    coordinate,
                });
            }
        }
        None
    }

    /// Plan an absolute content-height resize without changing live geometry.
    ///
    /// GNU `resize_mini_window` compares measured pixels, rounding down to a
    /// line multiple only when content exceeds the maximum (xdisp.c:13361).
    /// A missing plan means the achievable allocation already matches. Do not
    /// turn pixels into row deltas: stale font sizes and fractional rows lose
    /// information in that conversion and can request endless no-op retries.
    pub fn plan_mini_window_resize(
        &self,
        content_height_px: f32,
        max_lines: f32,
    ) -> Option<MiniWindowResize> {
        let mini = self.minibuffer_leaf.as_ref()?;
        if !content_height_px.is_finite() {
            return None;
        }
        let unit = self.char_height.max(1.0);
        let inner_height = self
            .window_area_bounds_with_chrome(self.displays_chrome)
            .height;
        let maximum = (max_lines * unit).max(unit).min(inner_height);
        let requested = content_height_px.max(unit);
        let height = if requested > maximum {
            mini_window_rows(maximum, unit).max(1) as f32 * unit
        } else {
            requested
        }
        .min(inner_height);
        let previous_height = mini.bounds().height;
        (height != previous_height).then_some(MiniWindowResize {
            frame: self.id,
            window: mini.id(),
            previous_height,
            height,
        })
    }

    /// Canonical projection of every live-window input that can affect rows.
    ///
    /// Keeping effective margins, fringes, and scroll-bar partitions here
    /// makes redisplay skipping and retained-row freshness share one source of
    /// truth, including frame-default values inherited by a window.
    pub fn window_layout_inputs(&self, window_id: WindowId) -> Option<WindowLayoutInputState> {
        let window = self.find_window(window_id)?;
        let state = window.redisplay_state()?;
        let Window::Leaf {
            margins, display, ..
        } = window
        else {
            return None;
        };
        let is_window_system = self.effective_window_system().is_some();
        let left_fringe_width = if is_window_system {
            if display.left_fringe_width >= 0 {
                display.left_fringe_width
            } else {
                frame_default_left_fringe_width(self)
            }
        } else {
            0
        };
        let right_fringe_width = if is_window_system {
            if display.right_fringe_width >= 0 {
                display.right_fringe_width
            } else {
                frame_default_right_fringe_width(self)
            }
        } else {
            0
        };
        let is_minibuffer = self.minibuffer_window == Some(window_id);
        let scroll_bars = resolve_window_scroll_bar_geometry(self, display, is_minibuffer);

        Some(WindowLayoutInputState {
            id: state.id,
            buffer_id: state.buffer_id,
            bounds: state.bounds,
            window_start: state.window_start,
            point: state.point,
            hscroll: state.hscroll,
            vscroll: state.vscroll,
            preserve_vscroll_p: state.preserve_vscroll_p,
            glyph_matrix_row_scale: display.glyph_matrix_row_scale.snapshot(),
            margins: *margins,
            display_table_identity: display.display_table.bits(),
            char_table_mutation_epoch: current_char_table_layout_revision(),
            window_parameters_generation: window.parameters_generation(),
            left_fringe_width,
            right_fringe_width,
            fringes_outside_margins: display.fringes_outside_margins,
            left_scroll_bar_width: scroll_bars.left_area_width,
            right_scroll_bar_width: scroll_bars.right_area_width,
            horizontal_scroll_bar_height: scroll_bars.horizontal_area_height,
        })
    }
}

impl FrameManager {
    /// Retire source-preload sequence numbers after its last frame is gone.
    ///
    /// GNU dumps old windows as distinct dead objects with zero sequence numbers
    /// (`pdumper.c:2996-3002`) and recreates the initial root at sequence one
    /// (`window.c:9143-9178`). Keep native IDs and deleted-window records intact:
    /// an escaped preload handle must never alias the runtime's new root.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn retire_source_preload_window_sequences(
        &mut self,
    ) -> Result<(), SourcePreloadWindowRetirementRefusal> {
        if !self.frames.is_empty() {
            return Err(SourcePreloadWindowRetirementRefusal::LiveFramesRemain);
        }
        self.window_sequence_origin = WindowSequenceOrigin(WindowId(self.next_window_id));
        Ok(())
    }

    /// Number of live windows displaying BUFFER or one of its indirect
    /// buffers, matching GNU's `buffer_window_count` (`buffer.h`).
    pub fn buffer_window_count(&self, buffers: &BufferManager, buffer: BufferId) -> usize {
        let any_indirect = buffers.any_indirect_buffers();
        let root_buffer = if any_indirect {
            let Some(root) = buffers.shared_text_root_id(buffer) else {
                return 0;
            };
            root
        } else {
            buffer
        };

        let count: usize = self
            .frames
            .values()
            .map(|frame| {
                frame.tree().buffer_window_count(buffers, root_buffer)
                    + frame.minibuffer_leaf.as_ref().map_or(0, |window| {
                        usize::from(window.buffer_id().is_some_and(|shown| {
                            shown == root_buffer
                                || (any_indirect
                                    && buffers.shared_text_root_id(shown) == Some(root_buffer))
                        }))
                    })
            })
            .sum();
        if count > 0 && !any_indirect && buffers.get(buffer).is_none() {
            return 0;
        }
        count
    }

    /// Get a mutable reference to the selected frame.
    pub fn selected_frame_mut(&mut self) -> Option<&mut Frame> {
        self.selected.and_then(|id| self.frames.get_mut(&id))
    }

    /// The root frame currently displayed on TERMINAL, independently of the
    /// process-wide selected frame (GNU `tty_display_info::top_frame`).
    /// Insert a newly built frame, recording its terminal.
    pub fn adopt_frame(&mut self, frame: Frame) {
        self.frame_terminals
            .assign(frame.id, DisplayTerminalId::new(frame.terminal_id));
        self.frames.insert(frame.id, frame);
    }

    /// Put frame ID on terminal TERMINAL_ID.  GNU opens the terminal first
    /// and makes the frame on it (`Fmake_terminal_frame`, `src/frame.c:1811`
    /// `init_tty`, then :1819 `make_terminal_frame`); Neomacs makes the
    /// frame first and moves it to the terminal it then opens.
    pub fn move_frame_to_terminal(&mut self, id: FrameId, terminal_id: u64) {
        if let Some(frame) = self.frames.get_mut(&id) {
            frame.terminal_id = terminal_id;
            self.frame_terminals
                .assign(id, DisplayTerminalId::new(terminal_id));
        }
    }

    /// The table the input producers read frames' terminals from.
    pub fn frame_terminals(&self) -> &FrameTerminals {
        &self.frame_terminals
    }

    pub fn top_frame_on_terminal(&self, terminal_id: u64) -> Option<FrameId> {
        self.terminal_top_frames
            .get(&terminal_id)
            .copied()
            .filter(|frame_id| {
                self.frames
                    .get(frame_id)
                    .is_some_and(|frame| frame.terminal_id == terminal_id)
            })
    }

    /// Resolve the frame that owns raw keyboard input arriving from `terminal_id`,
    /// matching GNU `tty_read_avail_input` (`src/keyboard.c:8317-8323`): if the
    /// selected frame belongs to `terminal_id`, use it; otherwise use
    /// `top_frame_on_terminal(terminal_id)`.
    pub fn tty_input_frame_for_terminal(&self, terminal_id: u64) -> Option<FrameId> {
        self.selected_frame()
            .filter(|frame| frame.terminal_id == terminal_id)
            .map(|frame| frame.id)
            .or_else(|| self.top_frame_on_terminal(terminal_id))
    }

    /// GNU `frame_redisplay_p` (`src/frame.c:452-491`):
    /// - Non-TTY frames (graphical frames and `output_initial` frames, since
    ///   GNU `is_tty_frame` at `src/dispnew.c:3491-3494` is false for
    ///   `FRAME_INITIAL_P`) are eligible whenever `visibility.is_visible()`.
    /// - TTY frames (including TTY child frames) are eligible only when the
    ///   frame and every ancestor up to its root are visible and that root is
    ///   `top_frame_on_terminal(frame.terminal_id)`.
    pub fn frame_redisplay_p(&self, frame_id: FrameId) -> bool {
        let Some(frame) = self.frames.get(&frame_id) else {
            return false;
        };
        if frame.initial || frame.effective_window_system().is_some() {
            return frame.visibility.is_visible();
        }
        let terminal = frame.terminal_id;
        let mut current = frame_id;
        let mut seen = std::collections::HashSet::new();
        loop {
            if !seen.insert(current) {
                return false;
            }
            let Some(target) = self.frames.get(&current) else {
                return false;
            };
            if !target.visibility.is_visible() {
                return false;
            }
            if let Some(parent) = self.frame_parent_id(current) {
                current = parent;
            } else {
                return self.top_frame_on_terminal(terminal) == Some(current);
            }
        }
    }

    /// Select a frame.
    pub fn select_frame(&mut self, id: FrameId) -> bool {
        self.select_frame_with_focus_tracking(id, FrameFocusTracking::FollowSelection)
    }

    /// Delete a frame and report whether process-wide frame selection changed.
    pub fn delete_frame(&mut self, id: FrameId) -> FrameDeletion {
        self.delete_frame_with_geometry(id, None)
    }

    /// Delete a frame with a precomputed immutable geometry snapshot (for
    /// display-layer callers) and report whether process-wide frame selection
    /// changed.
    pub fn delete_frame_with_geometry(
        &mut self,
        id: FrameId,
        geometry: Option<DeletedFrameGeometry>,
    ) -> FrameDeletion {
        let selected_replacement = (self.selected == Some(id))
            .then(|| {
                self.replacement_frame_for_deletion(
                    id,
                    FrameDeletionSelectionPolicy::FrameListOrder,
                )
            })
            .flatten();
        if let Some(frame) = self.frames.remove(&id) {
            self.frame_terminals.forget(id);
            self.deleted_frames
                .insert(id, DeletedFrameTombstone::from_frame(&frame, geometry));
            let terminal_id = frame.terminal_id;
            self.pending_content_transition_intents.frames.remove(id);
            // GNU `delete_frame` (`src/frame.c:2892`) calls
            // `delete_all_child_windows (f->root_window)` (`src/window.c:8126`),
            // marking every window in the frame's tree — both internal
            // combination windows and leaves — as deleted. Recording the full
            // subtree ensures materialized internal parent windows remain
            // recognized as deleted windows, preserve their `window-parameter`
            // values while reachable, keep their owning deleted frame alive
            // across GC, and are armed as `deleted_window_ephemerons` rather
            // than pinning `window_registry` forever once dropped.
            for wid in frame.tree().subtree_ids(frame.tree().root_id()) {
                self.pending_content_transition_intents.windows.remove(wid);
                // GNU `Fdelete_window_internal` stores a leaf window's buffer in
                // `old_buffer` before clearing its contents (`src/window.c`),
                // which is what lets `window-old-buffer` still answer for a
                // window that no longer exists.
                self.deleted_windows
                    .insert(wid, Self::deletion_record(Some(id), frame.find_window(wid)));
                if let Some(window) = frame.find_window(wid) {
                    self.deleted_window_parameters
                        .insert(wid, window.parameters().clone());
                }
            }
            if let Some(minibuffer_leaf) = frame.minibuffer_leaf.as_ref() {
                let minibuffer_wid = minibuffer_leaf.id();
                self.deleted_windows.insert(
                    minibuffer_wid,
                    Self::deletion_record(Some(id), Some(minibuffer_leaf)),
                );
                self.deleted_window_parameters
                    .insert(minibuffer_wid, minibuffer_leaf.parameters().clone());
            }
            let selected = if self.selected == Some(id) {
                self.selected = selected_replacement;
                self.selected.map_or(
                    SelectedFrameAfterDeletion::Cleared,
                    SelectedFrameAfterDeletion::Replaced,
                )
            } else {
                SelectedFrameAfterDeletion::Unchanged
            };
            if self.terminal_top_frames.get(&terminal_id).copied() == Some(id) {
                let replacement = self
                    .frames
                    .values()
                    .filter(|candidate| {
                        candidate.terminal_id == terminal_id
                            && candidate.parent_frame.as_frame_id().is_none()
                    })
                    .max_by_key(|candidate| candidate.id.0)
                    .or_else(|| {
                        self.frames
                            .values()
                            .filter(|candidate| candidate.terminal_id == terminal_id)
                            .max_by_key(|candidate| candidate.id.0)
                    })
                    .map(|candidate| candidate.id);
                if let Some(replacement) = replacement {
                    self.terminal_top_frames.insert(terminal_id, replacement);
                } else {
                    self.terminal_top_frames.remove(&terminal_id);
                }
            }
            self.mark_window_topology_changed();
            FrameDeletion::Deleted { selected }
        } else {
            FrameDeletion::NotFound
        }
    }

    /// Return the root frame reached by following parent-frame links.
    pub fn root_frame_id(&self, id: FrameId) -> Option<FrameId> {
        if !self.frames.contains_key(&id) {
            return None;
        }
        let mut current = id;
        // Frame parent chains are a handful of links; keep the cycle guard
        // inline so the common case does not allocate a hash set per call.
        let mut seen: smallvec::SmallVec<[FrameId; 8]> = smallvec::SmallVec::new();
        while !seen.contains(&current) {
            seen.push(current);
            let Some(parent) = self.frame_parent_id(current) else {
                return Some(current);
            };
            current = parent;
        }
        Some(current)
    }

    /// Whether any live frame lists `id` as its direct parent frame.
    pub fn has_child_frames(&self, id: FrameId) -> bool {
        self.frames
            .values()
            .any(|frame| frame.parent_frame.as_frame_id() == Some(id.0))
    }

    /// Classify a coordinate `(mx, my)` on a TTY root frame that lands on the
    /// 1-cell decoration border immediately outside a decorated TTY child frame
    /// with `drag-internal-border` non-nil.
    ///
    /// Mirrors GNU `make_lispy_tty_position` (`src/keyboard.c:5713-5775`) and
    /// its call guard (`src/keyboard.c:5856-5861`).
    pub fn tty_child_frame_border_position(
        &self,
        frame_id: FrameId,
        mx: i64,
        my: i64,
    ) -> Option<(FrameId, InternalBorderPart)> {
        let frame = self.frames.get(&frame_id)?;
        if frame.effective_window_system().is_some() {
            return None;
        }
        let root_id = self.root_frame_id(frame_id)?;
        let has_tty_child_context = frame.is_tty_child_frame()
            || self
                .frames_in_reverse_z_order(root_id, RenderFrameVisibility::VisibleOnly)
                .len()
                > 1;
        if !has_tty_child_context {
            return None;
        }
        for candidate_id in self.frame_list() {
            if candidate_id == root_id || self.root_frame_id(candidate_id) != Some(root_id) {
                continue;
            }
            let Some(child) = self.frames.get(&candidate_id) else {
                continue;
            };
            if child.effective_window_system().is_some()
                || child.is_undecorated()
                || !child.drag_internal_border()
            {
                continue;
            }
            let left = i64::from(child.left_pos);
            let top = i64::from(child.top_pos);
            let right = left + i64::from(child.width);
            let bottom = top + i64::from(child.height);
            let border_coords = if left == mx + 1 && my >= top && my <= bottom {
                Some((-1, my - top + 1))
            } else if right == mx && my >= top && my <= bottom {
                Some((i64::from(child.width), my - top + 1))
            } else if top == my + 1 && mx >= left && mx <= right {
                Some((mx - left + 1, -1))
            } else if bottom == my && mx >= left && mx <= right {
                Some((mx - left + 1, i64::from(child.height)))
            } else {
                None
            };
            if let Some((ix, iy)) = border_coords {
                return Some((candidate_id, child.internal_border_part(ix, iy)));
            }
        }
        None
    }

    /// Return frames with the same root as FRAME, sorted bottom-to-top.
    ///
    /// The root frame is first.  Children and descendants follow according to
    /// GNU's TTY z-order rules, where ancestors sort below descendants.
    pub fn frames_in_reverse_z_order(
        &self,
        frame: FrameId,
        visibility: RenderFrameVisibility,
    ) -> Vec<FrameId> {
        let Some(root) = self.root_frame_id(frame) else {
            return Vec::new();
        };
        let mut frames: Vec<FrameId> = self
            .frames
            .keys()
            .copied()
            .filter(|frame_id| self.root_frame_id(*frame_id) == Some(root))
            .filter(|frame_id| {
                visibility.includes_invisible() || self.frame_ancestors_visible_p(*frame_id)
            })
            .collect();
        frames.sort_by(|a, b| self.frame_z_order_cmp(*a, *b));
        frames
    }

    /// Buffer displayed by WINDOW_ID, if it is a live leaf window.
    ///
    /// Mirrors reading `XWINDOW (w)->contents`: GNU's `Fforce_window_update`
    /// uses it to mark the displayed buffer (`prevent_redisplay_optimizations_p`)
    /// in addition to the window itself.
    pub fn window_buffer_id(&self, window_id: WindowId) -> Option<BufferId> {
        self.frames
            .values()
            .find_map(|frame| frame.find_window(window_id).and_then(Window::buffer_id))
    }

    /// Return true if WINDOW_ID is the minibuffer window of any live frame.
    /// (Structural replacement for the old `id >= MINIBUFFER_WINDOW_ID_BASE`
    /// magic-range check.)
    pub fn is_minibuffer_window_id(&self, window_id: WindowId) -> bool {
        self.frames
            .values()
            .any(|frame| frame.minibuffer_window == Some(window_id))
    }

    /// Look up a window by id across every live frame, returning a
    /// mutable reference.
    pub fn lookup_window_mut(&mut self, window_id: WindowId) -> Option<&mut Window> {
        for frame in self.frames.values_mut() {
            if let Some(w) = frame.find_window_mut(window_id) {
                return Some(w);
            }
        }
        None
    }

    /// Commit the global selected-window history at GNU's window-change
    /// recording boundary. Selection itself must not advance this history:
    /// callers can observe the previous window until the next redisplay.
    pub(crate) fn record_selected_window_after_redisplay(&mut self) -> Option<WindowId> {
        let selected = self.selected_frame().map(|frame| frame.selected_window);
        self.old_selected_window = selected;
        selected
    }
}

// --- E5-K2 mini-window/presentation records (stage-4 W2/E5) ---

/// A nonempty geometry change tied to one live minibuffer allocation.
#[derive(Debug, PartialEq)]
#[must_use = "a resize plan must be applied or explicitly discarded"]
pub struct MiniWindowResize {
    pub frame: FrameId,
    pub window: WindowId,
    pub previous_height: f32,
    pub height: f32,
}

impl MiniWindowResize {
    pub fn previous_height_px(&self) -> f32 {
        self.previous_height
    }
    pub fn height_px(&self) -> f32 {
        self.height
    }
    pub fn is_growth(&self) -> bool {
        self.height > self.previous_height
    }
}

/// Whole rows of `unit` pixels that a mini-window `height` pixels tall holds.
///
/// GNU works in integer pixels; here a whole-row `f32` height can divide
/// to `k - 1e-7`. Compare the reconstructed row boundary in pixels so an
/// exactly representable allocation keeps its last row, without forgiving
/// real sub-pixel shortfalls. This is only for row-based requests and caps;
/// redisplay compares measured content directly in pixels.
#[doc(hidden)]
pub fn mini_window_rows(height: f32, unit: f32) -> usize {
    let unit = unit.max(1.0);
    let rows = height / unit;
    let nearest = rows.round();
    if nearest * unit <= height {
        nearest.max(0.0) as usize
    } else {
        rows.floor().max(0.0) as usize
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PresentationActivateError {
    UnknownPresentation(PresentationId),
}

/// GNU `gui_set_left_fringe` / `gui_set_right_fringe` (`src/frame.c:5805-5806`,
/// `:5829-5830`): `RANGED_FIXNUMP (-INT_MAX, new_value, INT_MAX) ? eabs (n) : 8`.
fn gui_fringe_side_width(value: Option<Value>) -> i32 {
    match value.and_then(|v| v.as_fixnum()) {
        Some(n) if (-i64::from(i32::MAX)..=i64::from(i32::MAX)).contains(&n) => {
            n.unsigned_abs() as i32
        }
        _ => 8,
    }
}

#[doc(hidden)]
pub fn frame_default_left_fringe_width(frame: &Frame) -> i32 {
    gui_fringe_side_width(frame.known_parameter(FrameParam::LeftFringe))
}

#[doc(hidden)]
pub fn frame_default_right_fringe_width(frame: &Frame) -> i32 {
    gui_fringe_side_width(frame.known_parameter(FrameParam::RightFringe))
}

// --- E5-K2 scroll-bar/char-table/focus records (stage-4 W2/E5) ---

pub fn resolve_window_scroll_bar_geometry(
    frame: &Frame,
    display: &WindowDisplayState,
    is_minibuffer: bool,
) -> WindowScrollBarGeometry {
    let vertical_type = effective_vertical_scroll_bar_type(frame, display);
    let vertical_area_width = if vertical_type.is_some() {
        vertical_scroll_bar_area_width(frame, display)
    } else {
        0
    };
    let horizontal_area_height = horizontal_scroll_bar_area_height(frame, display, is_minibuffer);

    WindowScrollBarGeometry {
        vertical_type,
        left_area_width: if matches!(
            vertical_type.and_then(|value| VerticalScrollBarType::from_symbol_value(&value)),
            Some(VerticalScrollBarType::Left)
        ) {
            vertical_area_width
        } else {
            0
        },
        right_area_width: if matches!(
            vertical_type.and_then(|value| VerticalScrollBarType::from_symbol_value(&value)),
            Some(VerticalScrollBarType::Right)
        ) {
            vertical_area_width
        } else {
            0
        },
        horizontal_area_height,
    }
}

/// Existing evaluator-thread char-table invalidation shared by freshness
/// validation and retained-row reuse. This is not a per-table revision.
pub fn current_char_table_layout_revision() -> CharTableLayoutRevision {
    CharTableLayoutRevision::from_counter(CHAR_TABLE_LAYOUT_MUTATION_EPOCH.with(Cell::get))
}

/// Whether a logical frame selection may retarget existing focus redirections.
/// GNU `do_switch_frame` tracks explicit selections, but not input events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameFocusTracking {
    FollowSelection,
    Preserve,
}

// --- E5-K2 display world-state/scroll-bar cluster (stage-4 W2/E5) ---

thread_local! {
    /// Mutation generation for retained-layout inputs that contain char tables.
    ///
    /// Char tables are mutable heap objects, so their tagged `Value` identity
    /// does not change when a display table is edited in place. Keeping the
    /// epoch local to the evaluator thread avoids unrelated parallel contexts
    /// invalidating one another while making every in-thread mutation visible.
    static CHAR_TABLE_LAYOUT_MUTATION_EPOCH: Cell<u64> = const { Cell::new(0) };

    /// Unique identities for window-parameter states created on this
    /// evaluator thread.  Window trees are cloned for saved configurations,
    /// so a counter stored on the window itself can fork and later collide.
    static WINDOW_PARAMETERS_LAYOUT_GENERATION: Cell<u64> = const { Cell::new(0) };
}

#[doc(hidden)]
pub fn note_char_table_layout_mutation() {
    CHAR_TABLE_LAYOUT_MUTATION_EPOCH.with(|epoch| epoch.set(epoch.get().wrapping_add(1)));
}

#[doc(hidden)]
pub fn next_window_parameters_generation() -> u64 {
    WINDOW_PARAMETERS_LAYOUT_GENERATION.with(|generation| {
        let next = generation
            .get()
            .checked_add(1)
            .expect("window parameter layout generation exhausted");
        generation.set(next);
        next
    })
}

/// Round 3w (plan-3w.md section 7, C1): this World state lives in a
/// thread-local while its World's Baton holder runs, and in the World while
/// it is parked; the Green runtime moves it at each park and resume, so
/// every Lisp thread sees one value, as in GNU. (N-mutator mode needs shared
/// storage instead: a recorded obligation.)
#[cold]
#[doc(hidden)]
pub fn world_state_placeholder() -> Box<dyn std::any::Any> {
    Box::new((0_u64, 0_u64))
}

#[cold]
#[doc(hidden)]
pub fn swap_world_state(slot: &mut dyn std::any::Any) {
    let slot = slot
        .downcast_mut::<(u64, u64)>()
        .expect("carried World state");
    CHAR_TABLE_LAYOUT_MUTATION_EPOCH.with(|cell| slot.0 = cell.replace(slot.0));
    WINDOW_PARAMETERS_LAYOUT_GENERATION.with(|cell| slot.1 = cell.replace(slot.1));
}

/// Effective scroll-bar geometry for one live window.
///
/// GNU keeps raw scroll-bar settings on the window, resolves `t` through
/// frame defaults, and then exposes area macros such as
/// `WINDOW_SCROLL_BAR_AREA_WIDTH`.  Keep that resolution in core so layout,
/// Lisp-visible queries, and later input hit-testing cannot drift apart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowScrollBarGeometry {
    /// Effective vertical type after frame inheritance (`left`/`right`/nil).
    pub vertical_type: Option<Value>,
    pub left_area_width: i64,
    pub right_area_width: i64,
    pub horizontal_area_height: i64,
}

#[doc(hidden)]
pub fn effective_vertical_scroll_bar_type(
    frame: &Frame,
    display: &WindowDisplayState,
) -> Option<Value> {
    match VerticalScrollBarType::from_symbol_value(&display.vertical_scroll_bar_type) {
        Some(side) => Some(side.symbol()),
        _ if display.vertical_scroll_bar_type.is_nil() => None,
        _ if display.vertical_scroll_bar_type.is_truthy() => frame_vertical_scroll_bar_side(frame),
        _ => None,
    }
}

#[doc(hidden)]
pub fn vertical_scroll_bar_area_width(frame: &Frame, display: &WindowDisplayState) -> i64 {
    if effective_vertical_scroll_bar_type(frame, display).is_some() {
        i64::from(if display.scroll_bar_width >= 0 {
            display.scroll_bar_width
        } else {
            frame_config_scroll_bar_width(frame)
        })
    } else {
        0
    }
}

#[doc(hidden)]
pub fn horizontal_scroll_bar_area_height(
    frame: &Frame,
    display: &WindowDisplayState,
    is_minibuffer: bool,
) -> i64 {
    if effective_horizontal_scroll_bar_enabled(frame, display, is_minibuffer) {
        i64::from(if display.scroll_bar_height >= 0 {
            display.scroll_bar_height
        } else {
            frame_config_scroll_bar_height(frame)
        })
    } else {
        0
    }
}

#[doc(hidden)]
pub fn horizontal_scroll_bar_lines(
    frame: &Frame,
    display: &WindowDisplayState,
    is_minibuffer: bool,
) -> i64 {
    let height = horizontal_scroll_bar_area_height(frame, display, is_minibuffer);
    if height == 0 {
        0
    } else {
        (height + frame.char_height.max(1.0).round() as i64 - 1)
            / frame.char_height.max(1.0).round() as i64
    }
}

#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    strum::EnumString,
    strum::IntoStaticStr,
    IntoPrimitive,
    TryFromPrimitive,
)]
#[repr(u8)]
#[strum(serialize_all = "kebab-case")]
pub enum VerticalScrollBarType {
    Left = 1,
    Right = 2,
}

impl VerticalScrollBarType {
    pub fn from_gnu_code(code: u8) -> Option<Self> {
        Self::try_from(code).ok()
    }

    pub fn gnu_code(self) -> u8 {
        self.into()
    }

    pub fn from_symbol_name(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    pub fn from_symbol_value(value: &Value) -> Option<Self> {
        Self::from_symbol_name(value.as_bare_symbol_name()?)
    }

    pub fn name(self) -> &'static str {
        self.into()
    }

    pub fn symbol(self) -> Value {
        Value::symbol(self.name())
    }
}

/// GNU horizontal scroll-bar type symbols accepted by window code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum HorizontalScrollBarType {
    Bottom,
}

impl HorizontalScrollBarType {
    pub fn from_symbol_name(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    pub fn from_symbol_value(value: &Value) -> Option<Self> {
        Self::from_symbol_name(value.as_bare_symbol_name()?)
    }

    pub fn name(self) -> &'static str {
        self.into()
    }

    pub fn symbol(self) -> Value {
        Value::symbol(self.name())
    }
}

#[doc(hidden)]
pub fn frame_vertical_scroll_bar_side(frame: &Frame) -> Option<Value> {
    // GNU gates the scroll-bar type on FRAME_WINDOW_P /
    // FRAME_HAS_VERTICAL_SCROLL_BARS (src/window.c), so a terminal frame has
    // no scroll bar no matter what its parameter alist says:
    // `set-frame-parameter' on a tty is a no-op and every query stays zero.
    // Trusting the stored parameter here reserved a column the TTY backend
    // never paints and shrank window-body-width 80 -> 79.
    if frame.effective_window_system().is_none() {
        return None;
    }
    let raw = frame
        .known_parameter(FrameParam::VerticalScrollBars)
        .unwrap_or_else(|| Value::symbol("right"));
    match VerticalScrollBarType::from_symbol_value(&raw) {
        Some(side) => Some(side.symbol()),
        _ if raw.is_nil() => None,
        _ if raw.is_truthy() => Some(Value::symbol("right")),
        _ => None,
    }
}

// --- E5-K2 scroll-bar config helpers (stage-4 W2/E5) ---

#[doc(hidden)]
pub fn frame_config_scroll_bar_width(frame: &Frame) -> i32 {
    frame
        .known_parameter(FrameParam::ScrollBarWidth)
        .and_then(|v| v.as_int())
        .and_then(|value| i32::try_from(value).ok())
        .filter(|value| *value > 0)
        .unwrap_or_else(|| frame_default_scroll_bar_width_px(frame) as i32)
}

#[doc(hidden)]
pub fn effective_horizontal_scroll_bar_enabled(
    frame: &Frame,
    display: &WindowDisplayState,
    is_minibuffer: bool,
) -> bool {
    match HorizontalScrollBarType::from_symbol_value(&display.horizontal_scroll_bar_type) {
        Some(_) => true,
        _ if display.horizontal_scroll_bar_type.is_nil() => false,
        _ if is_minibuffer => false,
        _ if display.horizontal_scroll_bar_type.is_truthy() => {
            frame_has_horizontal_scroll_bar(frame)
        }
        _ => false,
    }
}

// --- E5-K2 scroll-bar config helpers 2 (stage-4 W2/E5) ---

#[doc(hidden)]
pub fn frame_config_scroll_bar_height(frame: &Frame) -> i32 {
    frame
        .known_parameter(FrameParam::ScrollBarHeight)
        .and_then(|v| v.as_int())
        .and_then(|value| i32::try_from(value).ok())
        .filter(|value| *value > 0)
        .unwrap_or_else(|| frame_default_scroll_bar_width_px(frame) as i32)
}

#[doc(hidden)]
pub fn frame_has_horizontal_scroll_bar(frame: &Frame) -> bool {
    // Same FRAME_WINDOW_P gate as the vertical resolver: a tty frame has no
    // scroll bar, so its horizontal parameter is inert.
    if frame.effective_window_system().is_none() {
        return false;
    }
    let raw = frame
        .known_parameter(FrameParam::HorizontalScrollBars)
        .unwrap_or(Value::NIL);
    HorizontalScrollBarType::from_symbol_value(&raw).is_some() || raw.is_truthy()
}

/// Pixel thickness of a GUI frame's scroll bar when the frame names none.
///
/// GNU does not derive this from the character cell.  `x_set_scroll_bar_default_width`
/// and `x_set_scroll_bar_default_height` (src/xfns.c:2393-2438) take the
/// toolkit default: the GTK theme's `scrollbar-width`/`scrollbar-height`, or
/// the constant 16 in a build without a toolkit.  The Adwaita theme the
/// oracle runs under answers 16 as well, so a fresh GUI frame reserves a
/// 16-pixel band on each side (COLUMNS = (16 + char width - 1) / char width,
/// `x_set_scroll_bar_default_width`'s rounding at :2403).
///
/// Neomacs paints its own scroll bars, so its analogue of the toolkit default
/// is GNU's toolkit-independent constant, not `char_width`: the two differ on
/// every font whose cell is not 16 pixels wide.
///
/// Every place that reserves the default band must use THIS constant.  The
/// initial GUI frame's size request (`startup_dimensions`, crates/neomacs)
/// used to reserve one character cell, so with any other cell width the
/// native window was a fraction of a column too narrow and the first frame
/// came up one column short of the requested grid.
pub const GUI_SCROLL_BAR_DEFAULT_WIDTH_PX: u32 = 16;

/// Effective default scroll-bar thickness in pixels for a GUI frame that does
/// not specify an explicit `scroll-bar-width` / `scroll-bar-height`, reading
/// the native toolkit width recorded on the frame's display connection (e.g.
/// macOS AppKit `[NSScroller scrollerWidthForControlSize:scrollerStyle:]`,
/// GNU `src/nsterm.m:10586-10608` and `src/nsfns.m:2526-2542`) before falling
/// back to [`GUI_SCROLL_BAR_DEFAULT_WIDTH_PX`].
pub fn frame_default_scroll_bar_width_px(frame: &Frame) -> u32 {
    match frame.display_identity() {
        FrameDisplayIdentity::Graphical(display) => display
            .default_scroll_bar_width_px()
            .unwrap_or(GUI_SCROLL_BAR_DEFAULT_WIDTH_PX),
        FrameDisplayIdentity::None => GUI_SCROLL_BAR_DEFAULT_WIDTH_PX,
    }
}

// --- E5-K2 data accessors (stage-4 W2/E5) ---

impl Frame {
    /// Allocate within this frame, independently of other frames or processes.
    pub fn allocate_gui_resize_request_id(&mut self) -> GuiResizeRequestId {
        let request_id = self
            .last_gui_resize_request_id
            .map_or(GuiResizeRequestId::FIRST, GuiResizeRequestId::next);
        self.last_gui_resize_request_id = Some(request_id);
        request_id
    }

    pub fn new(
        id: FrameId,
        name: Value,
        terminal_id: u64,
        width: u32,
        height: u32,
        mut root_window: Window,
        minibuffer_window_id: WindowId,
    ) -> Self {
        // The minibuffer window id is allocated from the shared window sequence
        // counter by the caller (right after the root), so it gets #2 like GNU.
        let minibuffer_window = minibuffer_window_id;
        let minibuffer_buffer_id = root_window.buffer_id().unwrap_or(BufferId(0));
        let minibuffer_height = 16.0_f32.min(height as f32);
        let root_bounds = Rect::new(
            root_window.bounds().x,
            root_window.bounds().y,
            width as f32,
            (height as f32 - minibuffer_height).max(0.0),
        );
        root_window.set_bounds(root_bounds);
        let mut minibuffer_leaf = Window::new_leaf(
            minibuffer_window,
            minibuffer_buffer_id,
            Rect::new(
                root_bounds.x,
                root_bounds.y + root_bounds.height,
                width as f32,
                minibuffer_height,
            ),
        );
        if let Window::Leaf {
            window_start,
            point,
            ..
        } = &mut minibuffer_leaf
        {
            *window_start = LispCharPos1::ONE;
            *point = LispCharPos1::ONE;
        }
        let selected = root_window.id();
        Self {
            id,
            change_stamp: ChangeStamp::FIRST,
            name,
            explicit_name: false,
            explicit_default_font_attrs: 0,
            default_face_done: false,
            frame_font: None,
            frame_fontset: None,
            font_drivers: neovm_value::font_driver::FrameFontDrivers::default(),
            icon_name: Value::NIL,
            focus_frame: Value::NIL,
            parent_frame: Value::NIL,
            host_parent_state: GuiFrameHostParentState::Synced,
            host_parent_epoch: 0,
            terminal_id,
            initial: false,
            // Logical/TTY creation is complete here (GNU frame.c:1472).
            // The GUI constructor explicitly re-enters its configuration phase.
            creation_phase: FrameCreationPhase::Made,
            tree: WindowTree::new(root_window),
            selected_window: selected,
            // GNU `make_frame_without_minibuffer` leaves
            // `old_selected_window` as Qnil. The first
            // `select-window` records the outgoing selection.
            old_selected_window: None,
            minibuffer_window: Some(minibuffer_window),
            minibuffer_leaf: Some(minibuffer_leaf),
            width,
            height,
            left_pos: 0,
            top_pos: 0,
            native_window: None,
            window_system: None,
            display_identity: FrameDisplayIdentity::default(),
            // GNU terminal frames expose the terminal's default colors as
            // string sentinel values, not concrete RGB colors.  `term.c`
            // initializes FRAME_FOREGROUND_PIXEL / FRAME_BACKGROUND_PIXEL to
            // FACE_TTY_DEFAULT_FG_COLOR / FACE_TTY_DEFAULT_BG_COLOR, and
            // `xfaces.c::tty_color_name` exposes those as "unspecified-fg" /
            // "unspecified-bg".  GUI frame creation overwrites these with
            // concrete black/white defaults after it installs a window system.
            parameters: {
                let mut params = FrameParamAlist::new();
                params.insert(Value::symbol("minibuffer"), Value::T);
                params.insert_initial_default(
                    FrameParam::ForegroundColor.symbol(),
                    Value::string("unspecified-fg"),
                );
                params.insert_initial_default(
                    FrameParam::BackgroundColor.symbol(),
                    Value::string("unspecified-bg"),
                );
                params.insert_initial_default(
                    FrameParam::CursorColor.symbol(),
                    Value::string("white"),
                );
                // GNU terminal frames expose a numeric tab-bar-lines frame
                // parameter even when the tab bar is disabled. Lisp window
                // deletion code compares it with `>`, so nil is not compatible.
                params.insert_initial_default(FrameParam::TabBarLines.symbol(), Value::fixnum(0));
                params
            },
            background_alpha: 1.0,
            frame_alpha: [-1.0; 2],
            backdrop_blur: FrameBackdropBlurOverride::Inherit,
            backdrop_blur_param: BackdropBlurParamValue::Inherit,
            backdrop_blur_radius_param: None,
            visibility: FrameVisibility::Visible,
            pointer_visibility: FramePointerVisibility::Visible,
            // Set true only once an interactive frontend displays this frame.
            displays_chrome: false,
            title: Value::NIL,
            gui_bar_presentation: GuiBarPresentation::Separate,
            menu_bar_height: 0,
            tool_bar_height: 0,
            toolkit_tool_bar: ToolkitToolBar::Unallocated {
                explicit_size_omitted: false,
            },
            display_focus: FrameDisplayFocus::Unfocused,
            mouse_motion: Default::default(),
            tool_bar_items_packed: false,
            garbaged: false,
            redisplay_requested: false,
            toolkit_scroll_bars: Vec::new(),
            compact_bar_height: 0,
            tab_bar_height: 0,
            font_pixel_size: 16.0,
            char_width: 8.0,
            char_height: 16.0,
            // The cell convention for a frame whose font has not been probed:
            // the whole cell is above the baseline, so `ascent + descent` stays
            // equal to `char_height` for every consumer (see `font_ascent`).
            font_ascent: 16.0,
            device_scale_factor: 1.0,
            pending_gui_resize: None,
            pending_delayed_size_change: None,
            tty_device_size: None,
            undisplayed_text_size: None,
            last_gui_resize_request_id: None,
            presentation_state: FramePresentationState::default(),
            redisplay_cache: HashMap::default(),
            scroll_carried_cache: HashMap::default(),
            tty_posn_pool: None,
            tty_posn_pool_can_repartition: false,
            window_hook_record: FrameWindowHookRecord::default(),
            window_state_change: false,
            face_hash_table: Value::hash_table(HashTableTest::Eq),
            face_realization: Default::default(),
            z_order: 0,
            undecorated: false,
            no_accept_focus: false,
            no_split: false,
            buffer_list: Vec::new(),
            buried_buffer_list: Vec::new(),
        }
    }

    /// Whether this frame currently owns a live top-level native OS window.
    ///
    /// Child frames (`parent_frame` non-nil) and frames whose native window is
    /// being torn down or detached do not own a native OS window. Once a
    /// replacement top-level window is realized (`NeedsTopLevelSync`,
    /// `NeedsFocusRedirectSync`, or `Synced`), host inset updates belong to
    /// that live window.
    pub fn owns_live_native_window(&self) -> bool {
        self.effective_window_system().is_some()
            && self.parent_frame.as_frame_id().is_none()
            && matches!(
                self.host_parent_state,
                GuiFrameHostParentState::Synced
                    | GuiFrameHostParentState::NeedsTopLevelSync { .. }
                    | GuiFrameHostParentState::NeedsFocusRedirectSync { .. }
            )
    }

    /// Current native-window state, if this frame owns a live top-level native
    /// OS window.
    pub fn native_window(&self) -> Option<NativeWindowState> {
        if self.owns_live_native_window() {
            self.native_window
        } else {
            None
        }
    }

    /// Native OS window insets effective for geometry queries on this frame.
    ///
    /// Child frames are drawn inside their root frame's window and never own
    /// native OS window decorations of their own.
    pub fn effective_native_frame_insets(&self) -> neovm_value::display_vocab::NativeFrameInsets {
        if self.parent_frame.as_frame_id().is_some() {
            neovm_value::display_vocab::NativeFrameInsets::ZERO
        } else {
            self.native_window.map_or(
                neovm_value::display_vocab::NativeFrameInsets::ZERO,
                NativeWindowState::insets,
            )
        }
    }

    /// Apply a host-published `WindowFrameInsetsChanged` update only while
    /// this frame owns a live top-level native OS window. Late events queued
    /// from a destroyed window after reparenting to a child frame are ignored.
    pub fn apply_host_native_frame_insets(
        &mut self,
        insets: neovm_value::display_vocab::NativeFrameInsets,
    ) -> bool {
        if self.owns_live_native_window() {
            self.native_window.get_or_insert_default().insets = insets;
            true
        } else {
            self.native_window = None;
            false
        }
    }

    /// Drop stored native-window state when this frame's native window is
    /// destroyed or detached.
    pub fn clear_native_window_insets(&mut self) {
        self.native_window = None;
    }

    /// Complete a `NeedsTeardown` host hop if `epoch` still owns this frame's
    /// `parent-frame` transition.
    ///
    /// Clears stored native-window insets only when `previous_parent.is_none()`
    /// (a native window was destroyed) AND `self.host_parent_epoch == epoch`,
    /// so a superseded parked `Destroy` cannot overwrite fresh insets reported
    /// by a replacement top-level window.
    pub fn finish_host_parent_teardown(
        &mut self,
        epoch: u64,
        previous_parent: Option<FrameId>,
    ) -> bool {
        if self.effective_window_system().is_none() || self.host_parent_epoch != epoch {
            return false;
        }
        if previous_parent.is_none() {
            self.clear_native_window_insets();
        }
        self.host_parent_state = GuiFrameHostParentState::Detached { previous_parent };
        true
    }

    pub fn parameter_key(&self, key: FrameParamKey) -> Option<Value> {
        self.parameters.get(&key.symbol()).copied()
    }

    /// GNU `FRAME_TOTAL_FRINGE_WIDTH` (`src/frame.h:1606-1609`,
    /// `src/frame.c:4503-4508`): 0 on TTY/batch frames; sum of left and right
    /// fringe pixel widths on graphical frames.
    pub fn total_fringe_width(&self) -> i64 {
        if self.effective_window_system().is_some() {
            i64::from(frame_default_left_fringe_width(self))
                + i64::from(frame_default_right_fringe_width(self))
        } else {
            0
        }
    }

    pub fn neomacs_parameter(&self, key: NeomacsFrameParam) -> Option<Value> {
        self.parameters.get(&key.symbol()).copied()
    }

    pub fn set_neomacs_parameter(&mut self, key: NeomacsFrameParam, value: Value) -> Option<Value> {
        self.set_parameter(key.symbol(), value)
    }

    fn update_backdrop_blur_param(&mut self, param: NeomacsFrameParam, value: Option<Value>) {
        match (param, value) {
            (NeomacsFrameParam::BackdropBlur, Some(v)) => {
                if let Ok(parsed) = frame_backdrop_blur::parse_backdrop_blur(v) {
                    self.backdrop_blur_param = parsed;
                }
            }
            (NeomacsFrameParam::BackdropBlur, None) => {
                self.backdrop_blur_param = BackdropBlurParamValue::Inherit;
            }
            (NeomacsFrameParam::BackdropBlurRadius, Some(v)) => {
                if let Ok(parsed) = frame_backdrop_blur::parse_backdrop_blur_radius(v) {
                    self.backdrop_blur_radius_param = parsed;
                }
            }
            (NeomacsFrameParam::BackdropBlurRadius, None) => {
                self.backdrop_blur_radius_param = None;
            }
        }
        self.backdrop_blur = FrameBackdropBlurOverride::compose(
            self.backdrop_blur_param,
            self.backdrop_blur_radius_param,
        );
    }

    pub fn set_initial_default_parameter(&mut self, key: Value, value: Value) -> Option<Value> {
        self.parameters.insert_initial_default(key, value)
    }

    /// Record where the frame is, in `left_pos`, `top_pos` and the `left` and
    /// `top` parameters.  `None` leaves that coordinate alone.
    ///
    /// GNU `gui_report_frame_params` (`src/frame.c`) reports a position off
    /// the left or top edge as `(+ N)`, because a bare negative number means
    /// an offset from the opposite edge when it is given back.
    pub fn record_position(&mut self, left: Option<i64>, top: Option<i64>) {
        let graphical = self.effective_window_system().is_some();
        let parameter = |position: i64| {
            if graphical && position < 0 {
                Value::list(vec![Value::symbol("+"), Value::fixnum(position)])
            } else {
                Value::fixnum(position)
            }
        };
        if let Some(left) = left {
            self.left_pos = left;
            self.set_parameter(Value::symbol("left"), parameter(left));
        }
        if let Some(top) = top {
            self.top_pos = top;
            self.set_parameter(Value::symbol("top"), parameter(top));
        }
    }

    pub fn set_parameter(&mut self, key: Value, value: Value) -> Option<Value> {
        // Only successful decoding changes the backend state. The raw value
        // remains observable even when the GUI parameter handler later errors.
        match key.as_bare_symbol_id().and_then(FrameParam::from_symbol_id) {
            Some(FrameParam::Alpha) => {
                if let Ok(alpha) = frame_alpha::pair(value) {
                    self.frame_alpha = alpha;
                }
            }
            Some(FrameParam::AlphaBackground) => {
                if let Ok(alpha) = frame_alpha::component(value, 1.0) {
                    self.background_alpha = alpha;
                }
            }
            _ => {}
        }
        let previous = self.parameters.insert(key, value);
        if let Some(neomacs_param) = key
            .as_bare_symbol_id()
            .and_then(NeomacsFrameParam::from_symbol_id)
        {
            self.update_backdrop_blur_param(neomacs_param, Some(value));
        }
        previous
    }

    /// Remove one Lisp-visible frame parameter.
    ///
    /// Removing `window-system` is observationally inert for the frame's
    /// output method: only [`Frame::set_window_system`] can change it, which
    /// matches GNU, where deleting the parameter cannot change
    /// `FRAME_WINDOW_P`.
    pub fn remove_parameter(&mut self, key: Value) -> Option<Value> {
        let removed = self.parameters.remove(&key);
        if let Some(neomacs_param) = key
            .as_bare_symbol_id()
            .and_then(NeomacsFrameParam::from_symbol_id)
        {
            self.update_backdrop_blur_param(neomacs_param, None);
        }
        removed
    }

    pub(crate) fn default_left_fringe_width(&self) -> i64 {
        gnu_fringe_width(self.known_parameter(FrameParam::LeftFringe))
    }

    pub(crate) fn default_right_fringe_width(&self) -> i64 {
        gnu_fringe_width(self.known_parameter(FrameParam::RightFringe))
    }

    pub fn vertical_scroll_bar_area_width(&self) -> i64 {
        if self.effective_window_system().is_some()
            && self.default_vertical_scroll_bar_side().is_some()
        {
            self.default_vertical_scroll_bar_width()
        } else {
            0
        }
    }

    /// GNU `FRAME_SCROLL_BAR_AREA_HEIGHT` (src/frame.h:1342-1345): the
    /// configured horizontal scroll-bar height only while the frame enables
    /// horizontal scroll bars, zero otherwise.  This is what
    /// `frame-scroll-bar-height` returns (src/frame.c:4496-4501); the
    /// `scroll-bar-height` frame *parameter* keeps reporting the configured
    /// height even with the bars turned off (src/frame.c:5437-5456).
    pub fn horizontal_scroll_bar_area_height(&self) -> i64 {
        if self.effective_window_system().is_some() && frame_has_horizontal_scroll_bar(self) {
            i64::from(frame_config_scroll_bar_height(self))
        } else {
            0
        }
    }

    pub fn window_area_bounds_for_size(
        &self,
        width: u32,
        height: u32,
        reserve_chrome: bool,
    ) -> Rect {
        let frame_w = width as f32;
        let frame_h = height as f32;
        // The menu / tab / tool bars reduce the window text area only when they
        // are actually displayed.  GNU realizes `FRAME_MENU_BAR_LINES` (and the
        // tab/tool bars) into the frame's top margin only on a frame that is
        // being shown; a non-displayed frame (e.g. `--batch`, where the oracle
        // checks `window-edges`) keeps `frame-total-lines == frame-text-lines`
        // and the root window at line 0 even though `menu-bar-lines` is 1.
        // `displays_chrome` mirrors that: it is set on interactively displayed
        // frames and left false otherwise, so window-edge coordinates match GNU
        // in batch while interactive frames place windows below the chrome.
        let chrome_top = if reserve_chrome {
            self.chrome_top_height().min(frame_h)
        } else {
            0.0
        };
        let border = self.internal_border_width().max(0) as f32;
        let horizontal_border = border.min(frame_w / 2.0);
        let available_height = (frame_h - chrome_top).max(0.0);
        let vertical_border = border.min(available_height / 2.0);
        let content_height = (available_height - 2.0 * vertical_border).max(0.0);
        Rect::new(
            horizontal_border,
            chrome_top + vertical_border,
            (frame_w - 2.0 * horizontal_border).max(0.0),
            content_height,
        )
    }

    pub fn window_area_bounds_with_chrome(&self, reserve_chrome: bool) -> Rect {
        match self.undisplayed_text_size {
            // The resize that set this size also realized the top margin.
            Some(text) if !self.displays_chrome => Rect::new(
                0.0,
                self.chrome_top_height(),
                text.width as f32,
                text.height as f32,
            ),
            Some(_) | None => {
                self.window_area_bounds_for_size(self.width, self.height, reserve_chrome)
            }
        }
    }

    /// Return this frame's pending GUI resize if it is still active (`Queued`,
    /// or `Sent` whose `SentResizeDeadline` has not elapsed). Every reader of
    /// `pending_gui_resize` goes through this accessor so an expired `Sent`
    /// request is treated as gone consistently across font, chrome, and
    /// geometry paths.
    pub fn active_pending_gui_resize(&self) -> Option<PendingGuiResize> {
        self.pending_gui_resize
            .filter(|pending| !pending.is_expired())
    }

    /// Queue a delayed frame size change (GNU `change_frame_size_1(..., delay = true)`,
    /// `src/dispnew.c:6710-6713`).
    pub fn queue_delayed_size_change(&mut self, width: u32, height: u32) {
        self.pending_delayed_size_change = Some(PendingDelayedFrameResize { width, height });
    }

    /// Clear any pending delayed frame size change (GNU `change_frame_size_1(..., delay = false)`,
    /// `src/dispnew.c:6720-6722`).
    pub fn clear_pending_delayed_size_change(&mut self) {
        self.pending_delayed_size_change = None;
    }

    /// Committed logical/pixel text dimensions derived from the frame's
    /// current native pixel allocation and chrome heights.
    pub fn committed_text_geometry_snapshot(&self) -> (i64, i64, u32, u32) {
        let committed_text_width = self.pixel_to_text_width(self.width).max(1);
        let committed_text_height = self.pixel_to_text_height(self.height).max(1);
        let cw = self.char_width.max(1.0);
        let ch = self.char_height.max(1.0);
        let committed_cols = ((committed_text_width as f32) / cw).floor().max(1.0) as i64;
        let committed_lines = ((committed_text_height as f32) / ch).floor().max(1.0) as i64;
        (
            committed_cols,
            committed_lines,
            committed_text_width,
            committed_text_height,
        )
    }

    pub fn invalidate_display_state(&mut self) {
        if let Some(mini) = self.minibuffer_leaf.as_mut() {
            mini.invalidate_display_state();
        }
        self.tree.invalidate_display_state();
        self.redisplay_cache.clear();
        self.scroll_carried_cache.clear();
    }

    pub fn reposition_minibuffer_below_root(&mut self) {
        let root_bounds = *self.root_window().bounds();
        // The minibuffer's character row follows its PIXEL row here.
        //
        // GNU's `m->top_line = r->top_line + r->total_lines` is NOT this
        // function's job: GNU applies that sum in exactly three places --
        // `Fwindow_resize_apply_total` (`src/window.c:5030`),
        // `resize_frame_windows` (`:5131`) and `resize_mini_window_apply`
        // (`:5874`) -- and nowhere else.  It is a resize-time assignment, not
        // an invariant maintained on every tree mutation.
        //
        // Putting the sum here instead was measurably wrong: this runs after
        // every split and delete, and GNU leaves the minibuffer's row alone
        // across those.  Creating a side window moves GNU's root to `top_line`
        // 1 while its minibuffer stays at 24, so a sum applied here reported
        // 25 where GNU says 24.  `builtin_window_resize_apply_total` carries
        // the sum, as GNU does.
        let root_left_col = self.root_window().left_col();
        let char_h = self.char_height.max(1.0);
        let mini_top_line = ((root_bounds.y + root_bounds.height) / char_h).round() as i64;
        if let Some(mini) = self.minibuffer_leaf.as_mut() {
            // The minibuffer keeps its own height.  This used to also clamp it
            // to what was left of the frame below the root, which reads as a
            // safety net and is really a divergence: GNU lets a window tree be
            // laid out larger than its terminal -- `(set-frame-size f 100 40)`
            // on an 80x25 batch frame gives a 39-line root and STILL a 1-line
            // minibuffer -- and under that clamp the minibuffer silently
            // collapsed to zero height.  GNU's own paths size the root to
            // leave room, so the clamp never fired for them either.
            let mini_h = mini.bounds().height.max(0.0);
            mini.set_bounds(Rect::new(
                root_bounds.x,
                root_bounds.y + root_bounds.height,
                root_bounds.width,
                mini_h,
            ));
            mini.set_top_line(mini_top_line);
            mini.set_left_col(root_left_col);
        }

        self.invalidate_display_state();
    }

    pub fn live_window_ids_with_minibuffer(&self) -> Vec<WindowId> {
        let mut ids = self.window_list();
        if let Some(minibuffer_leaf) = self.minibuffer_leaf.as_ref() {
            ids.push(minibuffer_leaf.id());
        }
        ids
    }

    /// [`Self::window_part_geometry`] against a snapshot the caller supplies.
    ///
    /// Ledger 201 gave this port an on-demand row producer for the case GNU
    /// covers by running an iterator inside `buffer_posn_from_coords`: a window
    /// redisplay has not drawn yet. The classification has to see the SAME
    /// window that answers -- a header line the recomputation drew but the
    /// retained matrix has not got would otherwise shift every text
    /// coordinate below it by one row.
    pub fn window_part_geometry_from(
        &self,
        id: WindowId,
        snapshot: Option<&WindowDisplaySnapshot>,
    ) -> Option<WindowPartGeometry> {
        let window = self.find_window(id)?;
        let (
            bounds,
            tab_line_height,
            header_line_height,
            mode_line_height,
            text_area_left_offset,
            text_area_width,
        ) = match snapshot {
            Some(snapshot) if snapshot.has_materialized_regions() => {
                let outer = snapshot.regions.outer;
                let bounds = Rect::new(outer.x, outer.y, outer.width, outer.height);
                let text_body = snapshot.regions.text_body;
                let tab_h = snapshot
                    .regions
                    .tab_line
                    .map_or(0, |r| r.height.round() as i64);
                let explicit_header_h = snapshot
                    .regions
                    .header_line
                    .map_or(0, |r| r.height.round() as i64);
                let top_offset = (text_body.y - outer.y).round().max(0.0) as i64;
                let header_h = if explicit_header_h > 0 || tab_h > 0 {
                    explicit_header_h
                } else {
                    top_offset
                };
                let mode_h = snapshot
                    .regions
                    .mode_line
                    .map_or(0, |r| r.height.round() as i64);
                let left_offset = (text_body.x - outer.x).round().max(0.0) as i64;
                let body_width = text_body.width.round().max(0.0) as i64;
                (bounds, tab_h, header_h, mode_h, left_offset, body_width)
            }
            _ => {
                let bounds = *window.bounds();
                let (tab_h, header_h, mode_h, left_offset) =
                    snapshot.map_or((0, 0, 0, 0), |snapshot| {
                        (
                            snapshot.tab_line_height,
                            snapshot.header_line_height,
                            snapshot.mode_line_height,
                            snapshot.text_area_left_offset,
                        )
                    });
                let body_width = (bounds.width.round() as i64 - left_offset).max(0);
                (bounds, tab_h, header_h, mode_h, left_offset, body_width)
            }
        };
        // GNU `coordinates_in_window` (src/window.c:1455-1489) classifies a
        // margin from `WINDOW_LEFT_MARGIN_COLS (w) * FRAME_COLUMN_WIDTH`
        // on every frame that has a window system. A published margin
        // rectangle is the same extent; a window-system frame without one
        // has no margins.
        let margin_width = |columns: i64, published: Option<neomacs_display_protocol::Rect>| {
            published
                .map_or(0, |rect| rect.width.round().max(0.0) as i64)
                .max(if self.effective_window_system().is_some() {
                    columns.max(0) * self.char_width.max(1.0).round() as i64
                } else {
                    0
                })
        };
        let terminal = self.effective_window_system().is_none();
        let left_margin = if terminal {
            text_area_left_offset
        } else {
            margin_width(
                snapshot.map_or(0, |snapshot| snapshot.regions.left_margin_columns),
                snapshot.and_then(|snapshot| snapshot.regions.left_margin),
            )
        };
        let right_margin = margin_width(
            snapshot.map_or(0, |snapshot| snapshot.regions.right_margin_columns),
            snapshot.and_then(|snapshot| snapshot.regions.right_margin),
        );
        let trim = if terminal {
            WindowTrim::Terminal
        } else {
            WindowTrim::Graphical(
                snapshot
                    .filter(|snapshot| snapshot.has_materialized_regions())
                    .map_or_else(GraphicalWindowTrim::default, |snapshot| {
                        GraphicalWindowTrim::of_regions(&snapshot.regions)
                    }),
            )
        };
        Some(
            WindowPartGeometry::new(
                bounds,
                tab_line_height,
                header_line_height,
                mode_line_height,
                text_area_left_offset,
                text_area_width,
                left_margin,
                right_margin,
                self.char_width.max(1.0).round() as i64,
                self.sides_of(window.bounds()),
            )
            .with_trim(trim),
        )
    }
}

impl FrameManager {
    /// Notify retained layout that window identities/parentage changed.
    pub fn mark_window_topology_changed(&mut self) {
        self.window_topology_generation = self
            .window_topology_generation
            .checked_add(1)
            .expect("window topology generation overflow");
    }

    pub fn select_frame_with_focus_tracking(
        &mut self,
        id: FrameId,
        tracking: FrameFocusTracking,
    ) -> bool {
        if let Some(terminal_id) = self.frames.get(&id).map(|frame| frame.terminal_id) {
            let terminal_top = self.root_frame_id(id).unwrap_or(id);
            let previous = self.selected;
            self.selected = Some(id);
            self.terminal_top_frames.insert(terminal_id, terminal_top);
            match tracking {
                FrameFocusTracking::Preserve => {}
                FrameFocusTracking::FollowSelection => {
                    if let Some(previous) = previous {
                        let previous_value = Value::make_frame(previous.0);
                        let redirected_value = Value::make_frame(id.0);
                        for frame in self.frames.values_mut() {
                            if frame.focus_frame == previous_value {
                                frame.focus_frame = redirected_value;
                            }
                        }
                    }
                }
            }
            true
        } else {
            false
        }
    }

    /// Select GNU's successor for a selected frame that is about to be
    /// deleted.  Same-terminal visible frames win; only when there is no such
    /// frame do we fall back to another live frame.
    pub fn replacement_frame_for_deletion(
        &self,
        id: FrameId,
        policy: FrameDeletionSelectionPolicy,
    ) -> Option<FrameId> {
        let deleting = self.frames.get(&id)?;
        let terminal_id = deleting.terminal_id;
        let same_terminal = self
            .frames
            .values()
            .filter(|candidate| {
                candidate.id != id
                    && candidate.terminal_id == terminal_id
                    && candidate.visibility.is_visible()
            })
            .max_by_key(|candidate| {
                let frame_list_order = candidate.id.0;
                match policy {
                    FrameDeletionSelectionPolicy::MostRecentlyUsed => {
                        let use_time = candidate
                            .window_list()
                            .into_iter()
                            .map(|window| self.window_use_time(window))
                            .max()
                            .unwrap_or(0);
                        (use_time, frame_list_order)
                    }
                    FrameDeletionSelectionPolicy::FrameListOrder => (0, frame_list_order),
                }
            })
            .map(|frame| frame.id);
        same_terminal.or_else(|| {
            self.frames
                .values()
                .filter(|candidate| candidate.id != id)
                .max_by_key(|candidate| candidate.id.0)
                .map(
                    |candidate| match self.top_frame_on_terminal(candidate.terminal_id) {
                        Some(top_frame) if top_frame != id => top_frame,
                        _ => candidate.id,
                    },
                )
        })
    }

    /// Return FRAME's parent frame id, when FRAME is a child frame.
    pub fn frame_parent_id(&self, id: FrameId) -> Option<FrameId> {
        self.frames
            .get(&id)
            .and_then(|frame| frame.parent_frame.as_frame_id())
            .map(FrameId)
            .filter(|parent| self.frames.contains_key(parent))
    }

    /// Resolve a frame's accumulated offset from its root frame in both
    /// root-surface coordinates (`surface_offset_*`) and display coordinates
    /// (`ancestor_inset_*` for OS-level titlebar/toolbar insets above the
    /// client surface).
    ///
    /// Returns `None` if `id` is missing or its parent chain contains a cycle.
    pub fn frame_child_offset_in_root(&self, id: FrameId) -> Option<ChildFrameRootOffset> {
        if !self.frames.contains_key(&id) {
            return None;
        }
        let mut surface_offset_x = 0_i64;
        let mut surface_offset_y = 0_i64;
        let mut ancestor_inset_left = 0_i64;
        let mut ancestor_inset_top = 0_i64;
        let mut current = id;
        let mut seen = HashSet::default();
        loop {
            if !seen.insert(current) {
                return None;
            }
            let frame = self.frames.get(&current)?;
            let Some(parent_id) = self.frame_parent_id(current) else {
                return Some(ChildFrameRootOffset {
                    root_id: current,
                    surface_offset_x,
                    surface_offset_y,
                    ancestor_inset_left,
                    ancestor_inset_top,
                });
            };
            let parent = self.frames.get(&parent_id)?;
            let parent_insets = parent.external_bar_insets_px();
            surface_offset_x = surface_offset_x
                .saturating_add(frame.left_pos)
                .saturating_add(i64::from(parent_insets.left));
            surface_offset_y = surface_offset_y
                .saturating_add(frame.top_pos)
                .saturating_add(i64::from(parent_insets.top));
            let parent_native_insets = parent.effective_native_frame_insets();
            ancestor_inset_left =
                ancestor_inset_left.saturating_add(i64::from(parent_native_insets.left));
            ancestor_inset_top =
                ancestor_inset_top.saturating_add(i64::from(parent_native_insets.top));
            current = parent_id;
        }
    }

    /// Display-relative `(left, top)` origin derived solely from stored frame
    /// positions, ancestor native origins, and ancestor OS frame insets.
    pub fn frame_display_origin(&self, id: FrameId) -> Option<(i64, i64)> {
        let offset = self.frame_child_offset_in_root(id)?;
        let root = self.frames.get(&offset.root_id)?;
        Some(offset.display_origin((root.left_pos, root.top_pos)))
    }

    pub fn frame_ancestors_visible_p(&self, id: FrameId) -> bool {
        let mut current = Some(id);
        let mut seen = HashSet::default();
        while let Some(frame_id) = current {
            if !seen.insert(frame_id) {
                return false;
            }
            let Some(frame) = self.frames.get(&frame_id) else {
                return false;
            };
            if !frame.visibility.is_visible() {
                return false;
            }
            current = self.frame_parent_id(frame_id);
        }
        true
    }

    pub fn frame_z_order_cmp(&self, a: FrameId, b: FrameId) -> std::cmp::Ordering {
        if a == b {
            return std::cmp::Ordering::Equal;
        }
        if self.frame_ancestor_p(a, b) {
            return std::cmp::Ordering::Less;
        }
        if self.frame_ancestor_p(b, a) {
            return std::cmp::Ordering::Greater;
        }

        let a_z = self.frames.get(&a).map(|frame| frame.z_order).unwrap_or(0);
        let b_z = self.frames.get(&b).map(|frame| frame.z_order).unwrap_or(0);
        a_z.cmp(&b_z).then_with(|| a.0.cmp(&b.0))
    }

    /// Arm dead-frame and dead-frame-window records as ephemerons for one major
    /// collection (explicit STW or automatic concurrent/STW).
    ///
    /// Records stay in `deleted_frames`, `deleted_windows`, and
    /// `deleted_window_parameters` so Lisp accessors and `set-window-parameter`
    /// keep resolving during an in-flight concurrent mark; armed window ids are
    /// recorded in `self.armed_deleted_windows` so [`Self::trace_roots`] skips
    /// their parameters while the ephemeron fixpoint decides reachability.
    ///
    /// The set of frames is the tombstone map. Grouping `deleted_windows` by
    /// owner would skip a deleted frame that has no window record, and that
    /// frame would stay an unconditional registry root. A tombstone is armed
    /// with whatever fields it has, including an empty list.
    ///
    /// Materialized window objects owned by a deleted frame are armed as
    /// `deleted_window_ephemerons` rather than pinning `window_registry`
    /// unconditionally:
    /// - Reaching a deleted window marks its owning deleted frame (`w->frame`,
    ///   mirroring GNU `mark_window`) and its `deleted_window_parameters`.
    /// - Reaching a deleted frame marks its materialized `selected_window`
    ///   (mirroring GNU `mark_frame`), so `(window-list DEAD)` preserves GNU
    ///   `eq` object identity across GC while `DEAD` is reachable.
    /// - When neither the deleted frame nor any of its windows is reachable,
    ///   both the frame and all of its materialized windows are reclaimed.
    ///
    /// Windows deleted from a frame that is still live stay in the traced maps.
    pub(crate) fn arm_deleted_frames_for_gc(
        &mut self,
        frame_value: impl Fn(u64) -> Option<Value>,
        window_value: impl Fn(u64) -> Option<Value>,
    ) -> DeletedFramesGcArm {
        debug_assert!(
            self.armed_deleted_windows.is_empty(),
            "previous deleted-window ephemeron arm must be settled before re-arming"
        );
        let old_selected = self.old_selected_window;
        let frame_ids: Vec<FrameId> = self.deleted_frames.keys().copied().collect();
        let mut frame_ephemerons = Vec::new();
        let mut window_ephemerons = Vec::new();
        let mut armed = Vec::new();
        for frame_id in frame_ids {
            if self.frames.contains_key(&frame_id) {
                continue;
            }
            let tombstone = self.deleted_frames[&frame_id];
            let frame_obj = frame_value(frame_id.0);
            let windows: Vec<WindowId> = self
                .deleted_windows
                .iter()
                .filter_map(|(wid, record)| (record.owner == Some(frame_id)).then_some(*wid))
                .collect();
            let selected_wid = tombstone.selected_window();
            // GNU `staticpro(&Vold_selected_window)` pins `old_selected_window`
            // (and transitively its `w->frame`) as a GC root. `FrameManager`
            // stores only a bare `Option<WindowId>`, so skip arming any deleted
            // frame that owns `old_selected_window` until `old_selected_window`
            // moves on: both the window and its owning frame stay ordinary roots.
            if old_selected
                .is_some_and(|old_wid| old_wid == selected_wid || windows.contains(&old_wid))
            {
                continue;
            }
            let mut frame_fields = Vec::new();
            let mut materialized_windows = Vec::new();
            let mut unmaterialized_windows = Vec::new();
            let mut armed_selected = false;
            if selected_wid.0 != 0
                && let Some(selected_val) = window_value(selected_wid.0)
            {
                // GNU `mark_frame` marks `f->selected_window`; keep the
                // materialized selected window alive while its dead frame is
                // reachable so `(window-list DEAD)` preserves `eq` across GC.
                // Note: only `selected_window` is modelled here (not
                // `minibuffer_window` or `old_selected_window`); no observable
                // dead-frame primitive exposes those edges after deletion.
                frame_fields.push(selected_val);
            }
            for wid in windows {
                self.armed_deleted_windows.insert(wid);
                let parameters = self.deleted_window_parameters.get(&wid);
                if window_value(wid.0).is_some() {
                    let mut win_fields = Vec::new();
                    if let Some(fval) = frame_obj {
                        // GNU `mark_window` marks `w->frame`.
                        win_fields.push(fval);
                    }
                    if let Some(params) = parameters {
                        for (key, value) in params {
                            win_fields.push(*key);
                            win_fields.push(*value);
                        }
                    }
                    window_ephemerons.push((wid.0, win_fields));
                    materialized_windows.push(wid);
                    if wid == selected_wid {
                        armed_selected = true;
                    }
                } else {
                    if let Some(params) = parameters {
                        for (key, value) in params {
                            frame_fields.push(*key);
                            frame_fields.push(*value);
                        }
                    }
                    unmaterialized_windows.push(wid);
                }
            }
            if !armed_selected && selected_wid.0 != 0 && window_value(selected_wid.0).is_some() {
                self.armed_deleted_windows.insert(selected_wid);
                let mut win_fields = Vec::new();
                if let Some(fval) = frame_obj {
                    win_fields.push(fval);
                }
                if let Some(params) = self.deleted_window_parameters.get(&selected_wid) {
                    for (key, value) in params {
                        win_fields.push(*key);
                        win_fields.push(*value);
                    }
                }
                window_ephemerons.push((selected_wid.0, win_fields));
                materialized_windows.push(selected_wid);
            }
            frame_ephemerons.push((frame_id.0, frame_fields));
            armed.push(ArmedDeletedFrame {
                frame_id,
                selected_window: selected_wid,
                materialized_windows,
                unmaterialized_windows,
            });
        }
        DeletedFramesGcArm {
            frame_ephemerons,
            window_ephemerons,
            armed,
        }
    }

    /// Re-snapshot current fields for one armed deleted frame and its windows
    /// before a concurrent mark terminates, covering any `set-window-parameter`
    /// mutation or `selected_window` materialization that ran while Lisp
    /// executed during the mark window.
    pub(crate) fn refresh_armed_deleted_frame_fields(
        &self,
        armed: &ArmedDeletedFrame,
        frame_value: impl Fn(u64) -> Option<Value>,
        window_value: impl Fn(u64) -> Option<Value>,
    ) -> (Vec<Value>, Vec<(u64, Vec<Value>)>) {
        let frame_obj = frame_value(armed.frame_id.0);
        let mut frame_fields = Vec::new();
        if armed.selected_window.0 != 0
            && let Some(selected_val) = window_value(armed.selected_window.0)
        {
            frame_fields.push(selected_val);
        }
        for &wid in &armed.unmaterialized_windows {
            if let Some(params) = self.deleted_window_parameters.get(&wid) {
                for (key, value) in params {
                    frame_fields.push(*key);
                    frame_fields.push(*value);
                }
            }
        }
        let mut window_updates = Vec::with_capacity(armed.materialized_windows.len());
        for &wid in &armed.materialized_windows {
            let mut win_fields = Vec::new();
            if let Some(fval) = frame_obj {
                win_fields.push(fval);
            }
            if let Some(params) = self.deleted_window_parameters.get(&wid) {
                for (key, value) in params {
                    win_fields.push(*key);
                    win_fields.push(*value);
                }
            }
            window_updates.push((wid.0, win_fields));
        }
        (frame_fields, window_updates)
    }

    /// Disarm without reclaiming: an abandoned or unwinding collection leaves
    /// every deleted-frame and deleted-window record in place and restores
    /// ordinary root tracing on the next cycle.
    pub(crate) fn abandon_armed_deleted_frames(&mut self) {
        self.armed_deleted_windows.clear();
    }

    /// Drop the output-method tombstone for a frame whose heap object this
    /// collection reclaimed. `framep` then has nothing to answer with.
    pub(crate) fn forget_reclaimed_frame(&mut self, frame_id: FrameId) {
        self.deleted_frames.remove(&frame_id);
    }

    /// Apply one collection's reclaimed frame and window ids and disarm all
    /// armed deleted-window ids.
    ///
    /// Reached frames drop only their reclaimed window records. Reclaimed
    /// frames drop their tombstones and all of their window records except any
    /// window still registered in `window_registry` (defensive backstop; by
    /// fixpoint invariant any surviving window marked its frame).
    pub(crate) fn commit_reclaimed_deleted_frames(
        &mut self,
        armed: Vec<ArmedDeletedFrame>,
        reclaimed_frames: &[u64],
        reclaimed_windows: &[u64],
        window_still_registered: impl Fn(u64) -> bool,
    ) {
        self.armed_deleted_windows.clear();
        let reclaimed_frames: HashSet<u64> = reclaimed_frames.iter().copied().collect();
        let reclaimed_windows: HashSet<u64> = reclaimed_windows.iter().copied().collect();
        for frame in armed {
            let all_windows = frame
                .materialized_windows
                .into_iter()
                .chain(frame.unmaterialized_windows);
            if reclaimed_frames.contains(&frame.frame_id.0) {
                self.forget_reclaimed_frame(frame.frame_id);
                for wid in all_windows {
                    if !window_still_registered(wid.0) {
                        self.deleted_windows.remove(&wid);
                        self.deleted_window_parameters.remove(&wid);
                    }
                }
            } else {
                for wid in all_windows {
                    if reclaimed_windows.contains(&wid.0) {
                        self.deleted_windows.remove(&wid);
                        self.deleted_window_parameters.remove(&wid);
                    }
                }
            }
        }
    }

    /// What a window should remember once it is deleted.
    ///
    /// Mirrors GNU's `wset_old_buffer (w, w->contents)` in
    /// `Fdelete_window_internal`: a live leaf remembers the buffer it was
    /// showing, an internal window has none to remember.
    pub fn deletion_record(owner: Option<FrameId>, window: Option<&Window>) -> DeletedWindowRecord {
        DeletedWindowRecord {
            owner,
            old_buffer: window.and_then(Window::buffer_id),
            change_stamp: window.and_then(Window::change_stamp),
        }
    }
}

// --- E5-K2 FrameParamKey (stage-4 W2/E5) ---

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrameParamKey {
    Known(FrameParam),
    Unknown(SymId),
}

impl FrameParamKey {
    pub fn from_symbol_id(symbol: SymId) -> Self {
        FrameParam::from_symbol_id(symbol)
            .map(Self::Known)
            .unwrap_or(Self::Unknown(symbol))
    }

    pub fn from_symbol_value(value: Value) -> Option<Self> {
        value.as_bare_symbol_id().map(Self::from_symbol_id)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Known(param) => param.name(),
            Self::Unknown(symbol) => resolve_sym(symbol),
        }
    }

    pub fn symbol(self) -> Value {
        match self {
            Self::Known(param) => param.symbol(),
            Self::Unknown(symbol) => Value::from_sym_id(symbol),
        }
    }
}

// --- E5-K2 intent ledger impls (stage-4 W2/E5) ---

impl<Scope> Default for PendingIntentLedger<Scope> {
    fn default() -> Self {
        Self {
            by_scope: HashMap::default(),
        }
    }
}

impl<Scope> PendingIntentLedger<Scope>
where
    Scope: Copy + Eq + Hash,
{
    #[doc(hidden)]
    pub fn record(&mut self, scope: Scope, intent: NavigationIntentToken) {
        self.by_scope.insert(scope, intent);
    }

    #[doc(hidden)]
    pub fn pending(&self, scope: Scope) -> Option<NavigationIntentToken> {
        self.by_scope.get(&scope).copied()
    }

    #[doc(hidden)]
    pub fn acknowledge(&mut self, scope: Scope, observed: NavigationIntentToken) {
        if self.pending(scope) == Some(observed) {
            self.by_scope.remove(&scope);
        }
    }

    #[doc(hidden)]
    pub fn remove(&mut self, scope: Scope) {
        self.by_scope.remove(&scope);
    }
}

/// Part of a frame's internal border under a frame-relative coordinate.
///
/// Mirrors GNU Emacs `enum internal_border_part` (`src/frame.h:168-179`) and
/// `internal_border_parts[]` (`src/keyboard.c:5647-5653`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InternalBorderPart {
    None,
    LeftEdge,
    TopLeftCorner,
    TopEdge,
    TopRightCorner,
    RightEdge,
    BottomRightCorner,
    BottomEdge,
    BottomLeftCorner,
}

impl InternalBorderPart {
    pub const fn area_symbol(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::LeftEdge => Some("left-edge"),
            Self::TopLeftCorner => Some("top-left-corner"),
            Self::TopEdge => Some("top-edge"),
            Self::TopRightCorner => Some("top-right-corner"),
            Self::RightEdge => Some("right-edge"),
            Self::BottomRightCorner => Some("bottom-right-corner"),
            Self::BottomEdge => Some("bottom-edge"),
            Self::BottomLeftCorner => Some("bottom-left-corner"),
        }
    }
}

// --- E5-K2 data accessors (stage-4 W2/E5) ---

impl Frame {
    pub fn internal_border_width(&self) -> i64 {
        if self.effective_window_system().is_none() {
            return 0;
        }
        if self.parent_frame.as_frame_id().is_some()
            && let Some(width) = self.child_frame_border_width_raw()
        {
            return width;
        }
        self.nonnegative_frame_parameter_int(FrameParam::InternalBorderWidth)
            .unwrap_or(0)
    }

    pub fn drag_internal_border(&self) -> bool {
        self.parameter_key(FrameParamKey::Unknown(neovm_value::intern::intern(
            "drag-internal-border",
        )))
        .is_some_and(|value| value.is_truthy())
    }

    pub fn is_tty_child_frame(&self) -> bool {
        self.effective_window_system().is_none() && self.parent_frame.as_frame_id().is_some()
    }

    pub fn is_undecorated(&self) -> bool {
        self.known_parameter(FrameParam::Undecorated)
            .is_some_and(|value| value.is_truthy())
    }

    /// Classify `(x, y)` relative to this frame into an internal border edge or
    /// corner, matching GNU `frame_internal_border_part` (`src/frame.c:3192-3266`).
    pub fn internal_border_part(&self, x: i64, y: i64) -> InternalBorderPart {
        let ibw = self.internal_border_width();
        let border = if ibw > 0 {
            ibw
        } else if self.is_tty_child_frame() && !self.is_undecorated() {
            1
        } else {
            0
        };
        if border <= 0 {
            return InternalBorderPart::None;
        }
        let regions = self.displayed_surface_regions();
        let x = x - i64::from(regions.external_bars.left);
        let y = y - i64::from(regions.external_bars.top);
        let width = i64::from(regions.native_width());
        let height = i64::from(regions.native_height());
        let offset = (self.char_height.max(1.0).round() as i64).max(border);

        if offset < x && x < width - offset {
            if 0 <= y && y <= border {
                InternalBorderPart::TopEdge
            } else if height - border <= y && y <= height {
                InternalBorderPart::BottomEdge
            } else {
                InternalBorderPart::None
            }
        } else if offset < y && y < height - offset {
            if 0 <= x && x <= border {
                InternalBorderPart::LeftEdge
            } else if width - border <= x && x <= width {
                InternalBorderPart::RightEdge
            } else {
                InternalBorderPart::None
            }
        } else {
            let half_width = width / 2;
            let half_height = height / 2;
            if 0 <= x && x <= border {
                if 0 <= y && y <= half_height {
                    InternalBorderPart::TopLeftCorner
                } else if half_height < y && y <= height {
                    InternalBorderPart::BottomLeftCorner
                } else {
                    InternalBorderPart::None
                }
            } else if width - border <= x && x <= width {
                if 0 <= y && y <= half_height {
                    InternalBorderPart::TopRightCorner
                } else if half_height < y && y <= height {
                    InternalBorderPart::BottomRightCorner
                } else {
                    InternalBorderPart::None
                }
            } else if 0 <= y && y <= border {
                if 0 <= x && x <= half_width {
                    InternalBorderPart::TopLeftCorner
                } else if half_width < x && x <= width {
                    InternalBorderPart::TopRightCorner
                } else {
                    InternalBorderPart::None
                }
            } else if height - border <= y && y <= height {
                if 0 <= x && x <= half_width {
                    InternalBorderPart::BottomLeftCorner
                } else if half_width < x && x <= width {
                    InternalBorderPart::BottomRightCorner
                } else {
                    InternalBorderPart::None
                }
            } else {
                InternalBorderPart::None
            }
        }
    }

    /// Internal-border area symbol for GNU `make_lispy_position`'s frame branch
    /// (`src/keyboard.c:6066-6075`).
    pub fn frame_posn_internal_border_area(&self, x: i64, y: i64) -> Option<&'static str> {
        if self.internal_border_width() > 0 && self.drag_internal_border() {
            self.internal_border_part(x, y).area_symbol()
        } else {
            None
        }
    }

    /// Tool-bar pixels layout, native height, and `tool-bar-size` reserve.
    ///
    /// The stored [`Self::tool_bar_height`] stays put so a later allocation
    /// can grow by it. Linux reports 0 only while an explicit size has left
    /// that band out of the window, matching `FRAME_TOOLBAR_HEIGHT` == 0
    /// before the first item-bearing update (`gtkutil.c:1181-1182`).
    pub fn reserved_tool_bar_height(&self) -> u32 {
        #[cfg(target_os = "linux")]
        if matches!(
            self.toolkit_tool_bar,
            ToolkitToolBar::Unallocated {
                explicit_size_omitted: true
            }
        ) {
            return 0;
        }
        self.tool_bar_height
    }

    /// Whether this frame uses macOS's global screen menu bar (`[NSApp setMainMenu:]`)
    /// rather than an in-window GPU menu bar.
    ///
    /// Mirrors GNU Emacs 31.1 `macos-ns` (`src/nsfns.m:3604-3605`, `src/nsmenu.m:140`):
    /// top-level macOS GUI frames reserve zero in-window rows/pixels for the menu bar
    /// and report `(menu-bar-external . nil)` and `(menu-bar-size 0 . 0)` even while
    /// `(frame-parameter f 'menu-bar-lines)` is `1`.
    /// True when this frame uses macOS's global screen menu bar (`[NSApp setMainMenu:]`)
    /// rather than an in-window menu bar band. Matches GNU Emacs 31.1 `src/nsfns.m:599-623,
    /// 3604-3605`, where every macOS GUI frame (including child frames) reports
    /// `FRAME_MENU_BAR_LINES = 0`, `(menu-bar-external . nil)`, and `(menu-bar-size 0 . 0)`.
    pub fn uses_global_macos_menu_bar(&self) -> bool {
        cfg!(target_os = "macos") && self.effective_window_system().is_some()
    }

    /// True when this frame uses macOS's external `NSToolbar` model rather than
    /// an in-window GPU tool bar band.
    ///
    /// Mirrors GNU Emacs 31.1 `macos-ns` (`src/nsfns.m:723-771, 1451, 3554-3614`,
    /// `src/nsmenu.m:1095-1411`, `src/nsterm.m:9838-9870`): every macOS GUI frame
    /// (including child frames) reserves zero in-window rows/pixels for the tool
    /// bar and sets `FRAME_EXTERNAL_TOOL_BAR` whenever `tool-bar-lines > 0`
    /// without checking `parent-frame`. Top-level decorated frames attach an
    /// `NSToolbar` to their `NSWindow`; child frames (rendered as GPU overlays
    /// without a separate `NSWindow`) report `tool-bar-external = t` and
    /// `tool-bar-size = (0 . 0)` (matching `title-bar-size = (0 . 0)`).
    pub fn uses_native_macos_tool_bar(&self) -> bool {
        cfg!(target_os = "macos") && self.effective_window_system().is_some()
    }

    /// Mirrors GNU `FRAME_MINIBUF_ONLY_P (f)` (`src/frame.h:839`): true when
    /// the frame's root window is itself the minibuffer window.
    pub fn is_minibuffer_only(&self) -> bool {
        self.minibuffer_window == Some(self.root_window().id())
    }

    /// Mirrors GNU `FRAME_EXTERNAL_TOOL_BAR (f)` on macOS NS (`src/nsfns.m:734-752, 3606-3607`):
    /// true when a macOS GUI frame is not minibuffer-only, has positive
    /// `tool-bar-lines`, and is not in Neomacs compact-bar mode (with no
    /// `parent-frame` check). Note that an undecorated or child macOS frame
    /// with `tool-bar-lines = 1` still reports `tool-bar-external = t` and
    /// `tool-bar-size = (0 . 0)` in Neomacs.
    pub fn has_external_macos_tool_bar(&self) -> bool {
        if !self.uses_native_macos_tool_bar()
            || self.compact_bar_height > 0
            || self.is_minibuffer_only()
        {
            return false;
        }
        self.known_parameter(FrameParam::ToolBarLines)
            .and_then(|value| value.as_fixnum())
            .is_some_and(|lines| lines > 0)
    }

    pub fn chrome_top_height(&self) -> f32 {
        self.chrome_top_height_px() as f32
    }

    /// Every bar Neomacs draws above the text: menu, reserved tool, compact
    /// and tab bars.
    pub fn chrome_top_height_px(&self) -> u32 {
        self.menu_bar_height
            .saturating_add(self.reserved_tool_bar_height())
            .saturating_add(self.compact_bar_height)
            .saturating_add(self.tab_bar_height)
    }

    /// Height of the menu and tool bar band Neomacs paints at the top of its
    /// window, in pixels.
    ///
    /// GNU's Gtk+ and NS builds keep the menu bar and tool bar outside the
    /// native frame (`Fframe_native_height`'s doc in src/frame.c:4401-4418:
    /// the native height "does not include the tool bar or menu bar"), so
    /// `frame-pixel-height` must not count them.  The tab bar stays inside
    /// the native frame: `frame-inner-height` subtracts it separately
    /// (lisp/frame.el:1913).  `compact_bar_height` is Neomacs' exclusive
    /// replacement for the menu/tool band, so it belongs to the same group.
    pub fn external_bar_height(&self) -> u32 {
        self.menu_bar_height
            .saturating_add(self.reserved_tool_bar_height())
            .saturating_add(self.compact_bar_height)
    }

    /// Strongly-typed `tool-bar-position` parameter (defaults to `Top`).
    pub fn tool_bar_position(&self) -> ToolBarPosition {
        self.known_parameter(FrameParam::ToolBarPosition)
            .and_then(|value| ToolBarPosition::from_symbol_value(&value))
            .unwrap_or_default()
    }

    /// Client-drawn external bar insets along each edge of this frame's surface.
    pub fn external_bar_insets_px(&self) -> ExternalBarInsetsPx {
        ExternalBarInsetsPx {
            left: 0,
            top: self.external_bar_height().min(self.height),
            right: 0,
            bottom: 0,
        }
    }

    /// Canonical nested pixel boxes of this frame's surface using its realized
    /// bar heights (used by GUI `frame-edges`, `frame-geometry`, and layout
    /// chrome placement).
    pub fn surface_regions(&self) -> FrameSurfaceRegions {
        self.surface_regions_with_external_bars(self.external_bar_insets_px())
    }

    /// Canonical nested pixel boxes gated on `self.displays_chrome` (used by
    /// `frame-native-height`, `window-pixel-top`, and internal-border hit tests
    /// so non-displayed batch frames keep zero chrome offsets).
    pub fn displayed_surface_regions(&self) -> FrameSurfaceRegions {
        let external_bars = if self.displays_chrome {
            self.external_bar_insets_px()
        } else {
            ExternalBarInsetsPx::ZERO
        };
        self.surface_regions_with_external_bars(external_bars)
    }

    fn surface_regions_with_external_bars(
        &self,
        external_bars: ExternalBarInsetsPx,
    ) -> FrameSurfaceRegions {
        FrameSurfaceRegions {
            surface_width: self.width,
            surface_height: self.height,
            external_bars,
            tab_bar_height: self.tab_bar_height,
            internal_border_width: u32::try_from(self.internal_border_width().max(0))
                .unwrap_or(u32::MAX),
        }
    }

    /// Vertical origin of child frames' `(left . top)` coordinate system inside
    /// this frame's surface, in logical pixels.
    ///
    /// GNU Emacs positions child frames relative to their parent's native frame
    /// (`x_calc_absolute_position`, `src/xterm.c:27528-27649`; `frame_geometry`,
    /// `src/xfns.c:6814-6900`): below external menu/tool/compact bars, and
    /// above the tab bar and internal border.
    pub fn child_frame_native_origin_px(&self) -> u32 {
        self.external_bar_insets_px().top
    }

    /// Width of this frame's native area in logical pixels (excluding
    /// client-drawn external left/right bars), matching GNU `FRAME_PIXEL_WIDTH`
    /// on Gtk+/NS.
    pub fn native_width_px(&self) -> u32 {
        self.surface_regions().native_width()
    }

    /// Height of this frame's native area in logical pixels (excluding
    /// client-drawn external menu/tool/compact bars, keeping tab bar and
    /// internal border), matching GNU `FRAME_PIXEL_HEIGHT` on Gtk+/NS
    /// (`src/frame.c:4401-4428`).
    pub fn native_height_px(&self) -> u32 {
        self.surface_regions().native_height()
    }

    pub(crate) fn default_vertical_scroll_bar_side(&self) -> Option<&'static str> {
        let raw = self
            .known_parameter(FrameParam::VerticalScrollBars)
            .unwrap_or_else(|| {
                if self.effective_window_system().is_some() {
                    Value::symbol("right")
                } else {
                    Value::NIL
                }
            });
        match VerticalScrollBarType::from_symbol_value(&raw) {
            Some(side) => Some(side.name()),
            _ if raw.is_nil() => None,
            _ if raw.is_truthy() => Some("right"),
            _ => None,
        }
    }

    pub(crate) fn default_vertical_scroll_bar_width(&self) -> i64 {
        i64::from(frame_config_scroll_bar_width(self))
    }
}

/// What frame deletion does with one child frame of the frame being deleted
/// (GNU `delete_frame`, `src/frame.c:2646-2672`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildFrameDisposal {
    /// Delete the child first.
    Delete,
    /// The child owns the parent's minibuffer window: make it a top-level
    /// frame instead, so deleting it cannot strand the parent.
    Unparent,
}

// GNU's surrogate minibuffer relation: which frame's minibuffer window a
// frame uses (`FRAME_MINIBUF_WINDOW`).
impl FrameManager {
    /// The frame that FID's minibuffer window lives on:
    /// `WINDOW_FRAME (XWINDOW (FRAME_MINIBUF_WINDOW (f)))`.
    pub fn minibuffer_window_frame(&self, fid: FrameId) -> Option<FrameId> {
        self.get(fid)?
            .minibuffer_window
            .and_then(|window| self.find_window_frame_id(window))
    }

    /// GNU `FRAME_HAS_MINIBUF_P`: FID's minibuffer window is its own.
    pub fn has_own_minibuffer(&self, fid: FrameId) -> bool {
        self.minibuffer_window_frame(fid) == Some(fid)
    }

    /// GNU `frame_subsumes_p (ancestor, frame)`: FRAME is ANCESTOR or one of
    /// its descendants.
    pub fn frame_subsumes(&self, ancestor: FrameId, frame: FrameId) -> bool {
        frame == ancestor || self.frame_ancestor_p(ancestor, frame)
    }

    /// The live frames other than FID whose minibuffer window is on FID:
    /// FID is their surrogate minibuffer frame.
    pub fn minibuffer_dependents(&self, fid: FrameId) -> Vec<FrameId> {
        self.frame_list()
            .into_iter()
            .filter(|&other| other != fid && self.minibuffer_window_frame(other) == Some(fid))
            .collect()
    }

    /// Whether deleting the tty frame FID would take away a minibuffer
    /// window that a frame outside FID's subtree uses
    /// (`src/frame.c:2633-2644`).
    pub fn subtree_strands_a_minibuffer(&self, fid: FrameId) -> bool {
        self.frame_list().into_iter().any(|other| {
            self.minibuffer_window_frame(other)
                .is_some_and(|owner| self.frame_subsumes(fid, owner))
                && !self.frame_subsumes(fid, other)
        })
    }

    /// GNU's choice for CHILD when its parent PARENT is deleted.
    pub fn child_frame_disposal(&self, parent: FrameId, child: FrameId) -> ChildFrameDisposal {
        let minibuffer_window = |fid| self.get(fid).and_then(|frame| frame.minibuffer_window);
        if self.has_own_minibuffer(child)
            && !self.has_own_minibuffer(parent)
            && minibuffer_window(parent) == minibuffer_window(child)
        {
            ChildFrameDisposal::Unparent
        } else {
            ChildFrameDisposal::Delete
        }
    }
}

impl FrameManager {
    /// Return true when ANCESTOR is in DESCENDANT's parent-frame chain.
    pub fn frame_ancestor_p(&self, ancestor: FrameId, descendant: FrameId) -> bool {
        let mut current = descendant;
        let mut seen: smallvec::SmallVec<[FrameId; 8]> = smallvec::SmallVec::new();
        while !seen.contains(&current) {
            seen.push(current);
            let Some(parent) = self.frame_parent_id(current) else {
                return false;
            };
            if parent == ancestor {
                return true;
            }
            current = parent;
        }
        false
    }

    /// Return the use-time for WINDOW-ID.
    pub fn window_use_time(&self, window_id: WindowId) -> i64 {
        self.live_window_history(window_id)
            .map(|history| history.use_time)
            .unwrap_or(0)
    }
}

// --- E5-K2 data accessors (stage-4 W2/E5) ---

impl Frame {
    pub fn nonnegative_frame_parameter_int(&self, key: FrameParam) -> Option<i64> {
        self.known_frame_parameter_int(key)
            .map(|value| value.max(0))
    }

    pub fn child_frame_border_width_raw(&self) -> Option<i64> {
        self.nonnegative_frame_parameter_int(FrameParam::ChildFrameBorderWidth)
    }
}

impl FrameManager {
    pub fn new() -> Self {
        Self {
            frames: HashMap::default(),
            frame_init_hook: None,
            selected: None,
            terminal_top_frames: HashMap::default(),
            next_frame_id: FRAME_ID_BASE,
            last_tty_frame_name: None,
            next_window_id: FIRST_WINDOW_ID.0,
            window_sequence_origin: WindowSequenceOrigin(FIRST_WINDOW_ID),
            old_selected_window: None,
            deleted_windows: HashMap::default(),
            deleted_frames: HashMap::default(),
            deleted_window_parameters: HashMap::default(),
            window_select_count: 0,
            next_navigation_intent_generation: std::num::NonZeroU64::MIN,
            pending_content_transition_intents: PendingContentTransitionIntents::default(),
            window_topology_generation: 1,
            platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
            frame_terminals: FrameTerminals::default(),
            armed_deleted_windows: HashSet::default(),
        }
    }

    pub fn live_window_history(&self, window_id: WindowId) -> Option<&WindowHistoryState> {
        self.frames
            .values()
            .find_map(|frame| frame.find_window(window_id).and_then(Window::history))
    }
}

// --- E5-K2 data accessors (stage-4 W2/E5) ---

impl Frame {
    pub fn known_frame_parameter_int(&self, key: FrameParam) -> Option<i64> {
        self.known_parameter(key).and_then(|v| v.as_int())
    }
}

impl FrameManager {
    /// Install the hook run on every newly created frame.
    pub(crate) fn set_frame_init_hook(&mut self, hook: fn(&mut Frame)) {
        self.frame_init_hook = Some(hook);
    }
}

// --- E5-K2 data accessors (stage-4 W2/E5) ---

impl Frame {}

impl FrameManager {}

// --- E5-K2 char-property window lookup (stage-4 W2/E5) ---

/// The edit layer's char-property WINDOW lookup for a caller that owns frames.
pub fn char_property_window_lookup(
    frames: Option<&FrameManager>,
) -> impl Fn(WindowId) -> WindowBufferLookup + '_ {
    move |window| match frames {
        Some(frames) => char_property_window_buffer(frames, window),
        None => WindowBufferLookup::NotAvailable,
    }
}

/// Resolve a char-property WINDOW designator to its buffer for the edit layer.
///
/// GNU resolves a WINDOW object through `XWINDOW(object)->contents` and reports
/// a dead or unknown window as `window-live-p`. The edit layer owns no display
/// state, so its caller supplies this lookup.
#[doc(hidden)]
pub fn char_property_window_buffer(
    frames: &FrameManager,
    window: WindowId,
) -> neovm_edit::emacs_core::textprop::WindowBufferLookup {
    match frames.lookup_window(window) {
        Some(Window::Leaf { buffer_id, .. }) => {
            neovm_edit::emacs_core::textprop::WindowBufferLookup::Buffer(*buffer_id)
        }
        Some(Window::Internal { children, .. }) => match children.first().copied() {
            Some(child) => neovm_edit::emacs_core::textprop::WindowBufferLookup::Internal(child),
            None => neovm_edit::emacs_core::textprop::WindowBufferLookup::Missing,
        },
        None => neovm_edit::emacs_core::textprop::WindowBufferLookup::Missing,
    }
}

// --- E5-K2 data accessors (stage-4 W2/E5) ---

impl Frame {}

impl FrameManager {
    /// Look up a window by id across every live frame, returning a
    /// shared reference. Mirrors GNU's `decode_window` plus tree
    /// walk.
    pub fn lookup_window(&self, window_id: WindowId) -> Option<&Window> {
        for frame in self.frames.values() {
            if let Some(w) = frame.find_window(window_id) {
                return Some(w);
            }
        }
        None
    }
}

/// Result of a prepared minibuffer resize under one exclusive Context borrow.
/// The copied outcome owns no Lisp values or cross-mutator state; an unchanged
/// result is distinct from a committed geometry update and from a Flow error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use = "the caller must distinguish a committed resize from no change"]
pub enum PreparedMiniResizeOutcome {
    Unchanged,
    Committed,
}

static_assertions::assert_impl_all!(PreparedMiniResizeOutcome: Copy, Send, Sync);
const _: () = assert!(std::mem::size_of::<PreparedMiniResizeOutcome>() == 1);

// --- Moved down from the upper window layer (stage-4 W5/E13): the
// coordinate records are evaluator-owned; the conversions bind only
// lower items (display-protocol Rect, LogicalPx, GeometryError).

impl<Space> PixelPoint<Space> {
    #[doc(hidden)]
    pub fn new(x: f32, y: f32) -> Result<Self, GeometryError> {
        if !x.is_finite() || !y.is_finite() {
            return Err(GeometryError::NonFiniteCoordinate);
        }
        Ok(Self {
            x: LogicalPx(x),
            y: LogicalPx(y),
            space: PhantomData,
        })
    }

    #[doc(hidden)]
    pub const fn x(self) -> LogicalPx {
        self.x
    }

    #[doc(hidden)]
    pub const fn y(self) -> LogicalPx {
        self.y
    }
}

impl<Space> PixelRect<Space> {
    #[doc(hidden)]
    pub fn from_transport(rect: &TransportRect) -> Result<Self, GeometryError> {
        if rect.x < 0.0
            || rect.y < 0.0
            || !rect.width.is_finite()
            || !rect.height.is_finite()
            || rect.width < 0.0
            || rect.height < 0.0
        {
            return Err(GeometryError::InvalidExtent);
        }
        Ok(Self {
            origin: PixelPoint::new(rect.x, rect.y)?,
            width: LogicalPx(rect.width),
            height: LogicalPx(rect.height),
        })
    }

    #[doc(hidden)]
    pub const fn origin(self) -> PixelPoint<Space> {
        self.origin
    }

    #[doc(hidden)]
    pub const fn width(self) -> LogicalPx {
        self.width
    }

    #[doc(hidden)]
    pub const fn height(self) -> LogicalPx {
        self.height
    }
}

// --- Moved down from core's frame-parameter layer (stage-4 W5/E13): the key
// type is evaluator-owned, so these foreign-trait impls belong here.

impl From<FrameQueryParam> for FrameParamKey {
    fn from(value: FrameQueryParam) -> Self {
        Self::Unknown(value.well_known().id())
    }
}

impl From<FrameParam> for FrameParamKey {
    fn from(value: FrameParam) -> Self {
        Self::Known(value)
    }
}

/// A non-negative pixel count as `u32`, saturating at both ends.
fn saturating_pixels(px: i64) -> u32 {
    u32::try_from(px.max(0)).unwrap_or(u32::MAX)
}

/// GNU `gui_set_left_fringe` / `gui_set_right_fringe` (`src/frame.c:5805-5806`,
/// `:5829-5830`): the absolute value of a fixnum in `-INT_MAX..=INT_MAX`,
/// else the default 8.
fn gnu_fringe_width(value: Option<Value>) -> i64 {
    const INT_MAX: i64 = i32::MAX as i64;
    value
        .and_then(|value| value.as_fixnum())
        .filter(|width| (-INT_MAX..=INT_MAX).contains(width))
        .map_or(8, i64::abs)
}
