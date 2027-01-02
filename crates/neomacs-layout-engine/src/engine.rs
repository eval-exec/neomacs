//! The Rust layout engine — Phase 1+2: Monospace layout with face resolution.
//!
//! Reads buffer text and display state from neovm-core, resolves faces per
//! character position, computes line breaks, positions glyphs on a fixed-width
//! grid, and publishes `FrameDisplayState` snapshots for render backends.

use neovm_core::emacs_core::emacs_char::EmacsChar;
use neovm_core::emacs_core::image::ImageContextExt;
use neovm_core::emacs_core::neo::scroll::ScrollContextExt;
use neovm_core::emacs_core::xdisp::XdispContextExt;
use neovm_core::window::display::WindowDisplayContextExt;
mod cursor_geometry_log;
mod diagnostic_knobs;
mod direct_text_extent;
mod leaf_cursor_checkpoint;
mod window_input_ownership;
use neovm_core::window::DisplayFrameExt;
use neovm_core::window::DisplayFrameManagerExt;
use window_input_ownership::{
    pending_sync_images_for_walk, resolve_window_display_source_params,
    resolve_window_display_source_params_legacy,
};

mod mini_eob_scroll;
mod mini_source_start;
mod mini_source_stop;
mod posn_object_extent;
mod prepared_viewports;

mod position_chrome;
mod query_cache;
mod retained_face_gather;
#[cfg(test)]
#[path = "engine/tests/retained_face_gather_support.rs"]
pub(crate) mod retained_face_gather_test_support;
mod retained_rows_query;
mod rows_face_services;
use rows_face_services::{BoundFaceServices, FaceServiceFactory};
mod rows_fontification;
mod rows_lifetime;
mod rows_query_policy;
mod shown_rows;
pub use rows_query_policy::{RowsQueryAdmission, RowsQueryPolicy};
mod auxiliary_coverage;
pub use auxiliary_coverage::{
    AuxiliaryPreparation, AuxiliaryPublicationRefusal, PreparedAuxiliaryScrollCoverage,
};
mod scroll_coverage;
pub use scroll_coverage::ScrollCoverageProgress;
mod scroll_preview;
use prepared_viewports::PreparedViewports;

#[cfg(test)]
use super::display_status_line::eval_status_line_format;
use super::display_status_line::{
    BuiltTabBar, ChromeRowRenderServices, FrameTabBarDisplayRowRender,
    FrameTabBarDisplayRowRequest, ResizeMiniWindowsMode, ScratchGcRootScope, TabBarBuild,
    TabBarPresentedPointerPlan, build_tab_bar_display, gnu_tab_bar_pointer_appearance_style,
    max_mini_window_lines_from_value, tab_bar_effective_mouse_faces, tab_bar_image_relief_styles,
    tab_bar_pointer_slot_plan, tab_bar_presented_pointer_plan,
};
use super::gui_chrome::{
    BarItemCaches, layout_gui_compact_bar_content, layout_gui_menu_bar_content,
    layout_gui_tool_bar_content,
};
use super::types::*;
#[cfg(test)]
use super::window_output::RowMetricsSnapshot;
use crate::buffer_source::render_attempt::{QueryRowCoverage, WindowPositionPublication};
use crate::buffer_source::window_geometry::BufferWindowGeometryRequest;
use crate::buffer_source::window_render::{
    BufferSourceRenderAttemptContext, BufferSourceRenderAttemptOutcome, BufferWindowRenderRequest,
};
use crate::buffer_source::window_source::{BufferWindowSourceRequest, ResolvedWindowStart};
#[cfg(test)]
use crate::display_cursor::CapturedCursorVisualState;
#[cfg(test)]
use crate::display_cursor::CursorCaptureState;
#[cfg(test)]
use crate::display_cursor::CursorSlotWidthPolicy;
#[cfg(test)]
use crate::display_cursor::resolve_cursor_vertical_metrics;
#[cfg(test)]
use crate::display_cursor::{CapturedCursorInfo, CapturedCursorPlacement, CapturedCursorSlotWidth};
#[cfg(test)]
use crate::display_cursor::{CursorSlotWidthRequest, VisualCursorGeometryContext};
use crate::display_frame_output::{
    FrameContentTransitionHintRenderRequest, FrameOutputIdentity, FrameOutputOwner,
    FrameOutputStateRenderRequest, MainAreaEdges, NavigationIntentObservation,
    WindowContentTransitionMode, WindowFrameDecorationsRenderRequest, WindowFrameGeometry,
    WindowFrameGeometryRequest, WindowFrameInfoEffectsRenderRequest, WindowFrameInfoRenderRequest,
    WindowFrameMetadata,
};
use crate::display_mock_frame::layout_mock_frame_content;
use crate::display_origin::DisplayOrigin;
use crate::display_rendered_row_output_install::frame_chrome_display_row;
use crate::display_row::face_state::{DisplayRowFaceRealizer, DisplayRowMeasurementMode};
#[cfg(test)]
use crate::display_row::geometry::{DisplayRowMarker, DisplayRowStartMarker};
#[cfg(test)]
use crate::display_row::lisp_string::DisplayRowPrefixRequest;
use crate::display_row::metrics::DisplayRowFallbackMetrics;
#[cfg(test)]
use crate::display_row::overlay_string::OverlayStringRenderSource;
#[cfg(test)]
use crate::display_row::walk_state::FaceScanCheckpoint;
#[cfg(test)]
use crate::display_row::walk_state::WordWrapBreakCandidate;
#[cfg(test)]
use crate::display_row::walk_state::{
    BoxFaceRowState, DisplayRowSourceStart, InvisibleTextScanCheckpoint, LineHscroll,
    LineNumberRenderState, TrailingWhitespaceRenderState, WordWrapRenderState,
};
use crate::display_status_line::{max_mini_window_lines, max_mini_window_lines_for_buffer};
use crate::font::frame_fonts::{FontServiceSlot, SlotTransition};
use crate::font::frame_metrics::FrameFontDomain;
use crate::font::metrics::{FontMetricsService, FrameCellGeometry};
use crate::font::sizing::FontSizing;
use crate::frame_face_arena::{
    FaceEpoch, FrameFaceArena, FrameFaceAttempt, FrameFaceGeneration, FrameFaceReuseError,
};
use crate::frame_layout_transaction::{FrameLayoutCoordinator, FrameRelayoutRequest};
use crate::frame_visual_history::{FrameVisualHistories, FrameVisualHistory};
use crate::incremental_layout::{
    CursorOnlyReplay, EditDamage, LayoutClass, LayoutStats, MatrixValidity, RetainedWindowKey,
    RetainedWindowMatrix, ReusedMatrixRows, RowDamage, ScrollReplay, VerbatimBodyReplayKind,
};
use crate::layout_effect::{LayoutEffect, WindowScrollHookSite};
use crate::redisplay_fontification::VisibleFontificationCoverage;
use crate::row_directions::{RowDirections, WindowTextOrigin};
use crate::viewport_resolution::{
    ContinuationStartMeasurement, ContinuationStartOutcome, ContinuationStartTrigger,
    ForwardViewportMeasurement, ModifiedBeforeStartGate, ViewportDecision,
};
use crate::window_layout::{
    PendingImageSettlement, ResolvePass, SizedChromeMetrics, UnsizableImage, WindowChromeMetrics,
    WindowDividerLayout, WindowLayoutBox, WindowLayoutOutcome,
};
use neomacs_display_protocol::frame_chrome::{
    ChromeBandRequest, FrameChromeContent, FrameChromeKind as ProtocolFrameChromeKind,
};
#[cfg(test)]
use neomacs_display_protocol::frame_glyphs::CursorStyle;
use neomacs_display_protocol::frame_glyphs::LineNumberFieldWidth;
use neomacs_display_protocol::frame_glyphs::PhysCursor;
use neomacs_display_protocol::frame_glyphs::WindowInfo;
use neomacs_display_protocol::terminal_attributes::CellAttrs;
use neomacs_display_protocol::types::Color;
use neomacs_display_protocol::types::DisplayWindowId;
use neomacs_display_protocol::types::Rect;
use neomacs_display_protocol::types::{FaceId, Px};
use neomacs_display_protocol::{MenuBarItem, ToolBarItem};
use neovm_core::emacs_core::Value;
use neovm_core::window::{
    FrameParam, WindowDisplaySnapshot, WindowPresentationSnapshot, WindowTreePath,
};

/// Bound redisplay convergence work when point begins outside the visible span.
const MAX_WINDOW_VISIBILITY_RETRIES: usize = 128;

/// Test-only probe counting nested `layout_window_rust` invocations.
///
/// The viewport retry budget must consume *iterations*, not Rust stack.
/// Production builds never reference this module.
#[cfg(test)]
#[path = "engine/tests/viewport_retry_depth_probe_test.rs"]
mod viewport_retry_depth_probe;

/// Bound intrinsic chrome convergence so oscillating status-line Lisp can
/// never publish mismatched geometry or spin forever.
const MAX_FRAME_LAYOUT_RETRIES: usize = 12;

/// GNU `lookup_image` sizes a cold image before the row that displays it is
/// kept. A walk cannot block while it borrows Lisp values, so redisplay and
/// a synchronous query record `Pending` and retry after
/// `image_host_resolve_sync`. Eight passes is the query loop's cap.
const MAX_SYNC_IMAGE_RESOLVE_PASSES: usize = 8;

/// One frame waits at most this long for every cold image together.
/// GNU blocks inside `lookup_image` once per cache miss. A load that misses
/// this deadline is remembered and probed with a zero wait next frame.
const SYNC_IMAGE_FRAME_DEADLINE: std::time::Duration = std::time::Duration::from_secs(1);

/// Quit is polled between slices of [`SYNC_IMAGE_FRAME_DEADLINE`].
const SYNC_IMAGE_QUIT_POLL: std::time::Duration = std::time::Duration::from_millis(50);

/// Text properties that can change row structure across a localized edit.
///
/// This is a closed enum rather than a string slice so adding a new structural
/// property necessarily participates in the pre-interned symbol table below.
/// `VariantArray` and `EnumCount` keep that table exhaustive at compile time.
#[repr(usize)]
#[derive(Clone, Copy, Debug, strum::EnumCount, strum::IntoStaticStr, strum::VariantArray)]
#[strum(serialize_all = "kebab-case")]
enum EditReplayStructureProperty {
    Display,
    Invisible,
    Composition,
    LinePrefix,
    WrapPrefix,
}

/// A preencoded symbol identity used only for text-property comparisons.
///
/// Symbol IDs are append-only and never reused. This stores their bits without
/// owning a Lisp object or relying on canonicality to keep a symbol rooted.
#[derive(Clone, Copy, Debug)]
#[repr(transparent)]
struct SymbolComparisonKey(usize);

static_assertions::assert_impl_all!(SymbolComparisonKey: Send, Sync, Copy, std::fmt::Debug);
static_assertions::assert_eq_size!(SymbolComparisonKey, usize);
static_assertions::assert_eq_align!(SymbolComparisonKey, usize);
static_assertions::assert_eq_size!(Value, usize);
static_assertions::assert_eq_align!(Value, usize);

impl SymbolComparisonKey {
    fn new(id: neovm_core::emacs_core::intern::SymId) -> Self {
        Self(Value::from_sym_id(id).bits())
    }

    fn local_comparison_key(self) -> Value {
        // SAFETY: `new` stores only bits of a valid symbol ID, whose append-only
        // process identity is never reused. Value is transparently one usize
        // (pinned in neovm-core). This local copy is used by the two callers
        // below only for identity comparison, never for symbol-cell access or
        // as a GC root; no unrooted Lisp object crosses threads.
        unsafe { std::mem::transmute::<usize, Value>(self.0) }
    }
}

impl EditReplayStructureProperty {
    /// The property identities, converted to local comparison keys.
    ///
    /// The cache holds preencoded append-only SymId identity bits, even after
    /// uninterning. Both callers use these keys only for the bounded
    /// text-property scan: its presence index and plist lookup compare identity
    /// bits without reading a symbol cell. The cache owns no Lisp object or GC
    /// root; values in live interval plists supply their own roots.
    fn symbols() -> [Value; <Self as strum::EnumCount>::COUNT] {
        use neovm_core::emacs_core::intern::intern;
        use std::sync::OnceLock;
        use strum::VariantArray;

        const N: usize = <EditReplayStructureProperty as strum::EnumCount>::COUNT;
        static SYMBOLS: OnceLock<[SymbolComparisonKey; N]> = OnceLock::new();
        SYMBOLS
            .get_or_init(|| {
                std::array::from_fn(|index| {
                    SymbolComparisonKey::new(intern(
                        EditReplayStructureProperty::VARIANTS[index].into(),
                    ))
                })
            })
            .map(SymbolComparisonKey::local_comparison_key)
    }
}

/// Why layout is running.
///
/// This is deliberately a closed set: callers cannot accidentally combine a
/// logical query with renderer publication or input consumption.  A
/// synchronous query still uses the canonical window row producer, but targets
/// one window and retires its speculative output before the presentation
/// boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LayoutPurpose {
    Redisplay,
    Snapshot,
    MiniPreparation {
        window_id: neovm_core::window::WindowId,
    },
    SynchronousQuery {
        window_id: neovm_core::window::WindowId,
        scope: neovm_core::window::WindowLayoutQueryScope,
    },
}

impl LayoutPurpose {
    const fn query_window(self) -> Option<neovm_core::window::WindowId> {
        match self {
            Self::Redisplay | Self::Snapshot => None,
            Self::SynchronousQuery { window_id, .. } | Self::MiniPreparation { window_id } => {
                Some(window_id)
            }
        }
    }

    const fn presentation_mode(self) -> FramePresentationMode {
        match self {
            Self::Redisplay | Self::Snapshot => FramePresentationMode::LiveFrame,
            Self::MiniPreparation { window_id } => {
                FramePresentationMode::InertMiniMeasurement { window_id }
            }
            Self::SynchronousQuery { window_id, .. } => {
                FramePresentationMode::InertQuery { window_id }
            }
        }
    }
}

/// How a frame layout attempt interacts with retained renderer presentation state.
///
/// Full-frame `Redisplay`/`Snapshot` walks maintain visual histories,
/// incremental `RetainedWindowKey`s, frame borders/alpha identity, and
/// post-window decorations. Single-window `SynchronousQuery` and
/// `MiniPreparation` walks retire their speculative frame output on exit and
/// never commit retained state, so encoding that boundary as a closed enum
/// eliminates discarded presentation work by construction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FramePresentationMode {
    LiveFrame,
    InertMiniMeasurement {
        window_id: neovm_core::window::WindowId,
    },
    InertQuery {
        window_id: neovm_core::window::WindowId,
    },
}

impl FramePresentationMode {
    const fn query_window(self) -> Option<neovm_core::window::WindowId> {
        match self {
            Self::LiveFrame => None,
            Self::InertMiniMeasurement { window_id } | Self::InertQuery { window_id } => {
                Some(window_id)
            }
        }
    }

    const fn tracks_retained_keys(self) -> bool {
        matches!(self, Self::LiveFrame)
    }

    const fn needs_frame_identity(self) -> bool {
        matches!(self, Self::LiveFrame)
    }

    const fn needs_pre_fontify_dirty_spans(self) -> bool {
        matches!(self, Self::LiveFrame)
    }

    const fn publishes_window_output_effects(self) -> bool {
        matches!(self, Self::LiveFrame)
    }
}

/// Per-attempt visual/navigation state owned by `LiveFrame` passes, keeping
/// `InertQuery` / `InertMiniMeasurement` passes allocation-free and proving
/// `previous_visual_history` presence at compile time without `.expect()`.
enum FramePresentationState {
    Live {
        previous_visual_history: FrameVisualHistory,
        pending_frame_navigation: Option<neovm_core::window::NavigationIntentToken>,
    },
    Inert {
        target: neovm_core::window::WindowId,
        records_mini_measurement_height: bool,
    },
}

/// Exhaustive result of one renderer-facing frame attempt.
// Built and consumed once per layout attempt on the frame hot path; boxing
// the large variant would add a heap allocation per attempt.
#[allow(clippy::large_enum_variant)]
#[must_use = "a frame attempt must be prepared or discarded"]
pub enum FrameLayoutAttempt {
    Prepared(neomacs_display_protocol::SealedFramePresentation),
    Aborted,
}

/// Chrome metrics already accepted by a publication.
///
/// The inner map is private, stores only sealed [`SizedChromeMetrics`], and
/// the only mutation is [`Self::insert`]. Raw `WindowChromeMetrics` therefore
/// cannot be admitted anywhere by name; a walk's measured chrome reaches this
/// map only through `window_layout`'s private `publish`/`exhaustion` seam.
#[derive(Clone, Default, PartialEq)]
struct AcceptedWindowChromeMetrics(rustc_hash::FxHashMap<DisplayWindowId, SizedChromeMetrics>);

impl AcceptedWindowChromeMetrics {
    fn insert(&mut self, window: DisplayWindowId, chrome: SizedChromeMetrics) {
        self.0.insert(window, chrome);
    }

    fn get(&self, window: &DisplayWindowId) -> Option<SizedChromeMetrics> {
        self.0.get(window).copied()
    }

    fn retain_windows(&self, windows: impl IntoIterator<Item = DisplayWindowId>) -> Self {
        let map = windows
            .into_iter()
            .filter_map(|window| self.0.get(&window).copied().map(|chrome| (window, chrome)))
            .collect();
        Self(map)
    }

    fn clear(&mut self) {
        self.0.clear();
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Attempt-local chrome metrics view.
///
/// Full-frame passes clone the frame's accepted map and may commit an updated
/// map after sealing. Inert single-window queries inspect and update at most
/// one target window without cloning the frame-wide `FxHashMap`.
enum WindowChromeMetricsScope {
    Full(AcceptedWindowChromeMetrics),
    Single {
        window: DisplayWindowId,
        metrics: Option<SizedChromeMetrics>,
    },
}

impl WindowChromeMetricsScope {
    fn for_mode(mode: FramePresentationMode, accepted: &AcceptedWindowChromeMetrics) -> Self {
        match mode.query_window() {
            None => Self::Full(accepted.clone()),
            Some(target) => {
                let window = DisplayWindowId::new(target.0 as i64);
                Self::Single {
                    window,
                    metrics: accepted.get(&window),
                }
            }
        }
    }

    fn get(&self, window: &DisplayWindowId) -> Option<SizedChromeMetrics> {
        match self {
            Self::Full(map) => map.get(window),
            Self::Single {
                window: target,
                metrics,
            } => (target == window).then_some(*metrics).flatten(),
        }
    }

    fn insert(&mut self, window: DisplayWindowId, chrome: SizedChromeMetrics) {
        match self {
            Self::Full(map) => map.insert(window, chrome),
            Self::Single {
                window: target,
                metrics,
            } => {
                if *target == window {
                    *metrics = Some(chrome);
                }
            }
        }
    }

    fn retain_windows(
        &self,
        windows: impl IntoIterator<Item = DisplayWindowId>,
    ) -> AcceptedWindowChromeMetrics {
        match self {
            Self::Full(map) => map.retain_windows(windows),
            Self::Single { .. } => AcceptedWindowChromeMetrics::default(),
        }
    }
}

/// Per-window retention policy passed across retries of [`LayoutEngine::layout_window_rust`].
///
/// Full-frame passes carry an optional Phase-A [`RetainedWindowKey`] consumed on
/// the first attempt (recomputed on any subsequent retry). Inert queries carry
/// [`Self::InertQuery`] across all attempts and never call
/// [`RetainedWindowKey::from_params`].
enum WindowRetentionPolicy {
    Retained(Option<RetainedWindowKey>),
    InertQuery,
}

impl WindowRetentionPolicy {
    fn take_for_attempt(&mut self) -> Self {
        match self {
            Self::Retained(key) => Self::Retained(key.take()),
            Self::InertQuery => Self::InertQuery,
        }
    }
}

/// Checked leaf window routes for the current frame attempt.
///
/// Full-frame walks index every live leaf; single-window queries capture only
/// their target leaf route without enumerating sibling windows or allocating a
/// map.
enum FrameWindowPaths {
    All(rustc_hash::FxHashMap<neovm_core::window::WindowId, WindowTreePath>),
    Single {
        target: neovm_core::window::WindowId,
        path: WindowTreePath,
    },
}

impl FrameWindowPaths {
    fn get(&self, window_id: &neovm_core::window::WindowId) -> Option<&WindowTreePath> {
        match self {
            Self::All(map) => map.get(window_id),
            Self::Single { target, path } => (target == window_id).then_some(path),
        }
    }
}

/// Per-frame memory of cold image loads that missed [`SYNC_IMAGE_FRAME_DEADLINE`].
///
/// Stores both the exact load tokens (for `RetryAfterTimeout` zero-wait probes
/// on the next redisplay) and an indexed `ImageId` set rebuilt once per resolve
/// batch so [`LayoutEngine::window_must_probe_timed_out_image`] never allocates
/// a set or scans glyphs per window per redisplay.
#[derive(Clone, Default)]
struct FrameTimedOutImages {
    loads: rustc_hash::FxHashSet<neomacs_display_protocol::ImageLoadToken>,
    image_ids: rustc_hash::FxHashSet<neomacs_display_protocol::ImageId>,
}

impl FrameTimedOutImages {
    fn is_empty(&self) -> bool {
        self.loads.is_empty()
    }

    fn contains_load(&self, load: &neomacs_display_protocol::ImageLoadToken) -> bool {
        self.loads.contains(load)
    }

    fn insert_load(&mut self, load: neomacs_display_protocol::ImageLoadToken) {
        self.loads.insert(load);
    }

    fn remove_load(&mut self, load: &neomacs_display_protocol::ImageLoadToken) {
        self.loads.remove(load);
    }

    fn retain_loads(&mut self, f: impl FnMut(&neomacs_display_protocol::ImageLoadToken) -> bool) {
        self.loads.retain(f);
        self.rebuild_image_ids();
    }

    fn rebuild_image_ids(&mut self) {
        self.image_ids.clear();
        self.image_ids
            .extend(self.loads.iter().map(|load| load.image()));
    }

    fn contains_any_image_id(&self, ids: &[neomacs_display_protocol::ImageId]) -> bool {
        ids.iter().any(|id| self.image_ids.contains(id))
    }
}

/// Accepted presentation inputs needed by a renderer-inert display query.
///
/// The fields stay private so query clients cannot forge or inspect retained
/// renderer state; only a presentation engine can produce this seed.
#[derive(Clone)]
pub struct WindowLayoutQuerySeed {
    retained_window_chrome_metrics: AcceptedWindowChromeMetrics,
}

/// Canonical row producer for GNU stack-local display queries.
///
/// This type deliberately exposes no redisplay, snapshot, presentation, or
/// retained-matrix API. Rust therefore prevents a nested `window-end` call
/// from mutating or preparing the renderer transaction that invoked Lisp.
pub struct WindowLayoutQueryEngine {
    inner: LayoutEngine,
}

impl Default for WindowLayoutQueryEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowLayoutQueryEngine {
    pub fn new_without_font_metrics() -> Self {
        Self {
            inner: LayoutEngine::new_without_font_metrics(),
        }
    }

    pub fn new() -> Self {
        Self {
            inner: LayoutEngine::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test_catalog() -> Self {
        Self {
            inner: crate::font::metrics::test_catalog::layout_engine(),
        }
    }

    pub fn set_display_identity(
        &mut self,
        identity: neomacs_display_protocol::GraphicalDisplayIdentity,
    ) {
        self.inner.set_display_identity(identity);
    }

    pub fn enable_cosmic_metrics(&mut self) {
        self.inner.enable_cosmic_metrics();
    }

    /// Release retained layout/query/scroll caches holding `CollectionReads`
    /// observation certificates without discarding this query engine's
    /// pre-warmed font metrics database (`Step 11 P3 M1`).
    pub fn release_observation_certificates(&mut self) {
        self.inner.release_observation_certificates();
    }

    pub fn disable_cosmic_metrics(&mut self) {
        self.inner.disable_cosmic_metrics();
    }

    pub fn set_font_sizing(&mut self, font_sizing: FontSizing) {
        self.inner.set_font_sizing(font_sizing);
    }

    pub fn synchronize(&mut self, seed: WindowLayoutQuerySeed) {
        self.inner.synchronize_window_layout_query_seed(seed);
    }

    pub fn query_window_layout(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
        window_id: neovm_core::window::WindowId,
        scope: neovm_core::window::WindowLayoutQueryScope,
    ) -> Result<neovm_core::window::WindowLayoutQuery, neovm_core::window::WindowLayoutQueryFailure>
    {
        self.inner
            .query_window_layout(evaluator, frame_id, window_id, scope)
    }
}

fn resize_mini_windows_mode_for_buffer(
    evaluator: &neovm_core::emacs_core::Context,
    buffer_id: neovm_core::buffer::BufferId,
) -> ResizeMiniWindowsMode {
    // GNU `resize_mini_window` reads Vresize_mini_windows from the C global
    // with the mini window's buffer current (xdisp.c:13308-13407).
    let value = crate::neovm_bridge::visible_display_value(
        evaluator,
        buffer_id,
        crate::fixed_symbols::RESIZE_MINI_WINDOWS.id(),
    );
    ResizeMiniWindowsMode::from_lisp_value(value.as_ref())
}

fn uses_adhoc_minibuffer_resize_scroll(
    evaluator: &neovm_core::emacs_core::Context,
    buffer_id: neovm_core::buffer::BufferId,
) -> bool {
    crate::neovm_bridge::visible_display_value(
        evaluator,
        buffer_id,
        crate::fixed_symbols::REDISPLAY_ADHOC_SCROLL_IN_RESIZE_MINI_WINDOWS.id(),
    )
    .is_none_or(|value| !value.is_nil())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowLayoutWalkPurpose {
    Redisplay,
    /// GNU renderer-inert snapshot. This numeric purpose belongs to one
    /// exclusively borrowed engine/Context; independent mutators share no
    /// Lisp values or mutable cache through it.
    Snapshot,
    MiniPreparation,
    SynchronousQuery(neovm_core::window::WindowLayoutQueryScope),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowDisplaySource {
    LiveWindow,
    InactiveEchoArea,
}

struct ResolvedWindowDisplaySource {
    params: WindowParams,
    source: WindowDisplaySource,
}

fn window_position_publication(
    evaluator: &neovm_core::emacs_core::Context,
    params: &WindowParams,
    purpose: WindowLayoutWalkPurpose,
    source: WindowDisplaySource,
) -> WindowPositionPublication {
    if matches!(
        purpose,
        WindowLayoutWalkPurpose::SynchronousQuery(_) | WindowLayoutWalkPurpose::MiniPreparation
    ) {
        // `pos-visible-in-window-p`/`posn-at-point` answer from freshly measured
        // chrome (GNU `pos_visible_p`, src/xdisp.c:1732-1770); the other logical
        // queries preserve the accepted partition.
        return match purpose {
            WindowLayoutWalkPurpose::SynchronousQuery(
                neovm_core::window::WindowLayoutQueryScope::Position { .. },
            ) => WindowPositionPublication::SynchronousQueryPosition,
            WindowLayoutWalkPurpose::SynchronousQuery(
                neovm_core::window::WindowLayoutQueryScope::TextExtent { .. }
                | neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry { .. },
            ) => WindowPositionPublication::SynchronousQueryTextExtent,
            _ => WindowPositionPublication::SynchronousQueryEnd,
        };
    }
    if source == WindowDisplaySource::InactiveEchoArea {
        return WindowPositionPublication::InactiveEchoArea;
    }
    if purpose == WindowLayoutWalkPurpose::Snapshot {
        return WindowPositionPublication::Snapshot;
    }
    // A real GNU transaction already performed the pre-hook resize walk.
    // Its presentation now enters redisplay_window. Standalone engine calls
    // retain the measurement route.
    if evaluator.gnu_redisplay_transaction_active() {
        return WindowPositionPublication::Redisplay;
    }
    if params.is_minibuffer() {
        let buffer_id = neovm_core::buffer::BufferId(params.buffer_id);
        if resize_mini_windows_mode_for_buffer(evaluator, buffer_id).should_grow()
            && uses_adhoc_minibuffer_resize_scroll(evaluator, buffer_id)
        {
            return WindowPositionPublication::RedisplayMinibufferMeasurement;
        }
    }
    WindowPositionPublication::Redisplay
}

/// The retained KEY with the window start the MATRIX was laid out from.
///
/// A key is taken from a window's inputs before its layout. When the layout
/// itself moves the start -- point left the window, GNU's `try_scrolling` or
/// recentering inside `redisplay_window` -- it resolves the new start within
/// the same attempt, so the key still names the old one while the matrix
/// shows the new. The next frame's inputs then carry the new start, the keys
/// differ, and that frame is laid out in full: after `M->` from a distant
/// point the first keystroke evaluated the mode line where GNU's optimization
/// 1 keeps it (GNU's `w->start` is the start it displayed), and a forced idle
/// redisplay that would have settled the key was skipped under
/// `NEOMACS_REDISPLAY_IDLE_SKIP` (the mode-line oracle's `typenofl` case).
///
/// The start is corrected only when the live window's start (LIVE_START) is
/// where the matrix's first text row begins; otherwise the key is kept, and
/// the next frame is laid out in full as before.
pub(crate) fn key_with_displayed_window_start(
    key: &RetainedWindowKey,
    matrix: &neomacs_display_protocol::glyph_matrix::GlyphMatrix,
    live_start: Option<i64>,
) -> RetainedWindowKey {
    let mut key = key.clone();
    let Some(live_start) = live_start else {
        return key;
    };
    if live_start == key.window_start {
        return key;
    }
    let first_text_row_start = matrix
        .rows
        .iter()
        .find(|row| {
            row.enabled && row.displays_text && !RetainedWindowMatrix::is_chrome_role(row.role)
        })
        .map(|row| row.start_charpos as i64);
    if first_text_row_start == Some(live_start) {
        key.window_start = live_start;
    }
    key
}

/// Select the semantic viewport start before the leaf can enter Lisp.
///
/// GNU decides its start, commits `w->start`, and runs
/// `window-scroll-functions` before `try_window` starts producing body or
/// chrome rows.  Neomacs used to hide the scrolling policy inside the source
/// read, which let rows begin hundreds of characters away from the live
/// marker and made any hook observe the wrong transaction.  Return a typed
/// resolved value so the render walk can replay this exact decision instead of
/// resolving it a second time.
enum BackwardDisplayScrollOutcome {
    /// Display-row motion computed a new window start.
    Adjusted(ResolvedWindowStart),
    /// Point sits at or below `scroll_margin_pos` (or already at `BEGV`); no
    /// backward scroll is needed, so forward-scroll resolution may proceed.
    NotAboveTopMargin,
    /// Display-row motion could not run; use the raw-line fallback.
    Unavailable,
}

fn resolve_backward_display_scroll(
    evaluator: &mut neovm_core::emacs_core::Context,
    buffer_id: neovm_core::buffer::BufferId,
    window_id: neovm_core::window::WindowId,
    plan: crate::buffer_source::window_source::BackwardDisplayScrollPlan,
) -> BackwardDisplayScrollOutcome {
    let margin = crate::scroll_policy::top_margin(plan.max_rows, plan.scroll_margin);
    let window_start_pos = neovm_core::buffer::CharPos0::new(plan.window_start.max(0) as usize);
    let point_pos = neovm_core::buffer::CharPos0::new(plan.point_charpos.max(0) as usize);

    // 1. GNU `scroll_margin_pos` (`src/xdisp.c:19560-19576`):
    //    `margin` display rows forward from `window_start`.
    let scroll_margin_pos = if margin > 0 {
        let Some(pos) =
            evaluator.redisplay_display_row_offset(buffer_id, window_id, window_start_pos, margin)
        else {
            return BackwardDisplayScrollOutcome::Unavailable;
        };
        pos
    } else {
        window_start_pos
    };

    // Point at or below `scroll_margin_pos` is not above the top margin.
    if point_pos >= scroll_margin_pos {
        return BackwardDisplayScrollOutcome::NotAboveTopMargin;
    }

    // Cannot scroll above BEGV when point is already at/after window_start.
    if plan.point_charpos >= plan.window_start && plan.window_start <= plan.accessible_start {
        return BackwardDisplayScrollOutcome::NotAboveTopMargin;
    }

    // 2. Measure visible display rows from `point` forward to
    //    `scroll_margin_pos`, bounded by `scroll_policy.search_limit_lines()`
    //    (GNU `move_it_to`, `src/xdisp.c:19570-19585`).
    let limit = plan.scroll_policy.search_limit_lines();
    let Some(distance) = evaluator.redisplay_display_rows_between_bounded(
        buffer_id,
        window_id,
        point_pos,
        scroll_margin_pos,
        limit,
    ) else {
        return BackwardDisplayScrollOutcome::Unavailable;
    };
    let (lines_back, bounded) = match distance {
        neovm_core::emacs_core::indent::DisplayRowDistance::Within(rows) => (rows, true),
        neovm_core::emacs_core::indent::DisplayRowDistance::ExceedsLimit => {
            (limit.saturating_add(1), false)
        }
    };

    // 3. Apply `ScrollPolicy::backward_scroll` (GNU `try_scrolling` ->
    //    `amount_to_scroll` or `recenter:`).
    let lines_above_point =
        plan.scroll_policy
            .backward_scroll(lines_back, bounded, plan.max_rows, plan.scroll_margin);

    // 4. Move backward from `point` by `lines_above_point` visible display
    //    rows (GNU `move_it_vertically_backward`, `src/xdisp.c:19615, 21191-21212`).
    let Some(resolved) = evaluator.redisplay_start_before_point_by_display_rows(
        buffer_id,
        window_id,
        point_pos,
        lines_above_point,
    ) else {
        return BackwardDisplayScrollOutcome::Unavailable;
    };
    BackwardDisplayScrollOutcome::Adjusted(ResolvedWindowStart::from_layout_charpos(
        (resolved.get() as i64).max(plan.accessible_start),
    ))
}

fn resolve_leaf_window_start(
    evaluator: &mut neovm_core::emacs_core::Context,
    params: &WindowParams,
    frame_params: &FrameParams,
    layout_box: &WindowLayoutBox,
    position_publication: WindowPositionPublication,
    incremental_partial_walk: bool,
    allow_display_motion: bool,
) -> ResolvedWindowStart {
    let buffer_id = neovm_core::buffer::BufferId(params.buffer_id);
    let request_max_rows = |buffer: &neovm_core::buffer::Buffer| {
        let frame_rows = frame_params.height / params.char_height.max(1.0);
        let max_mini_window_rows = if params.is_minibuffer() {
            max_mini_window_lines_for_buffer(evaluator, buffer, frame_rows)
        } else {
            max_mini_window_lines(evaluator, frame_rows)
        }
        .ceil()
        .max(1.0) as usize;
        BufferWindowGeometryRequest::new(params, layout_box, params.char_width, params.char_height)
            .with_max_mini_window_rows(max_mini_window_rows)
            .into_geometry(crate::display_row::walk_state::LineNumberFieldLayout::new(
                0,
                params.char_width,
            ))
            .max_rows
    };

    let request = evaluator
        .buffer_manager()
        .get(buffer_id)
        .map(|buffer| {
            BufferWindowSourceRequest::from_window_params(params, request_max_rows(buffer))
        })
        .unwrap_or_else(|| BufferWindowSourceRequest::from_window_params(params, 1));

    if incremental_partial_walk
        || position_publication.uses_exact_window_start()
        || params.force_start
    {
        return request.resolve_exact();
    }

    let plan = {
        let Some(buffer) = evaluator.buffer_manager().get(buffer_id) else {
            return request.resolve_exact();
        };
        request.resolve_plan(&crate::neovm_bridge::RustBufferAccess::new(buffer))
    };

    match plan {
        crate::buffer_source::window_source::WindowStartPlan::Resolved(start) => start,
        crate::buffer_source::window_source::WindowStartPlan::BackwardByDisplayRows(plan) => {
            if !allow_display_motion {
                return plan.fallback;
            }
            let window_id = neovm_core::window::WindowId(params.window_id as u64);
            match resolve_backward_display_scroll(evaluator, buffer_id, window_id, plan) {
                BackwardDisplayScrollOutcome::Adjusted(adjusted) => {
                    tracing::debug!(
                        "layout_window_rust: display-row backward-adjusted window_start {} -> {} (point={})",
                        params.window_start,
                        adjusted.get(),
                        params.point,
                    );
                    adjusted
                }
                BackwardDisplayScrollOutcome::NotAboveTopMargin => {
                    let Some(buffer) = evaluator.buffer_manager().get(buffer_id) else {
                        return ResolvedWindowStart::from_layout_charpos(plan.window_start);
                    };
                    request.resolve_forward_only(
                        plan.window_start,
                        &crate::neovm_bridge::RustBufferAccess::new(buffer),
                    )
                }
                BackwardDisplayScrollOutcome::Unavailable => plan.fallback,
            }
        }
    }
}

#[cfg(test)]
#[inline]
fn cursor_point_columns(text: &[u8], byte_idx: usize, col: i32, params: &WindowParams) -> usize {
    CursorSlotWidthRequest::from_window_params(
        CursorStyle::FilledBox,
        crate::unicode::EmacsTextSlice::multibyte(text),
        byte_idx,
        col,
        params,
    )
    .point_columns()
}

#[cfg(test)]
#[inline]
fn cursor_width_for_style(
    style: CursorStyle,
    text: &[u8],
    byte_idx: usize,
    col: i32,
    params: &WindowParams,
    face_char_w: f32,
) -> f32 {
    CursorSlotWidthRequest::from_window_params(
        style,
        crate::unicode::EmacsTextSlice::multibyte(text),
        byte_idx,
        col,
        params,
    )
    .width_px(face_char_w)
}

/// What an inactive mini-window's layout must render.
///
/// GNU's `with_echo_area_buffer` (xdisp.c:12961, :13038) temporarily installs
/// the echo-area buffer in the mini-window **while a message is displayed**
/// and restores `w->contents` on unwind; with no message up, the window
/// renders its own buffer, which GNU keeps pointing at the
/// permanently-inactive minibuffer `" *Minibuf-0*"` (minibuf.c:1281-1284,
/// set at startup and re-installed by `minibuffer_unwind` after every
/// minibuffer exit).  Package code such as `minibuffer-line' (GNU ELPA)
/// relies on that idle state: it writes status text into `" *Minibuf-0*"`
/// and the mini-window must show it whenever no message is up.
pub(crate) enum InactiveMiniWindowSource {
    /// A message is up (`current_message` non-nil) and this is the mini-window
    /// of the selected frame: render the transient echo buffer the message
    /// text is mirrored into.
    EchoMessage,
    /// No message here: render the window's own buffer (`" *Minibuf-0*"`).
    OwnBuffer,
}

impl InactiveMiniWindowSource {
    fn for_window(
        evaluator: &neovm_core::emacs_core::Context,
        window: neovm_core::window::WindowId,
    ) -> Self {
        if evaluator.has_current_message() && evaluator.echo_area_window() == Some(window) {
            Self::EchoMessage
        } else {
            Self::OwnBuffer
        }
    }
}

fn position_query_span_may_have_invisible(
    evaluator: &neovm_core::emacs_core::Context,
    buf_id: neovm_core::buffer::BufferId,
    from: neovm_core::buffer::CharPos0,
    to: neovm_core::buffer::CharPos0,
) -> bool {
    use crate::neovm_bridge::LayoutBufferView;
    // If `buffer-invisibility-spec` is nil, no `invisible` property hides text.
    let spec_non_nil = crate::neovm_bridge::visible_display_value(
        evaluator,
        buf_id,
        neovm_core::emacs_core::intern::WellKnown::BufferInvisibilitySpec.id(),
    )
    .is_none_or(|value| !value.is_nil());
    if !spec_non_nil {
        return false;
    }
    let Some(buffer) = evaluator.buffer_manager().get(buf_id) else {
        return true;
    };
    let invisible_id = neovm_core::emacs_core::intern::WellKnown::Invisible.id();
    let invisible_key = neovm_core::emacs_core::value::Value::from_sym_id(invisible_id);
    if buffer.text_props_property_name_presence(invisible_key)
        != neovm_core::buffer::text_props::PropertyNamePresence::DefinitelyAbsent
        || buffer.overlays().may_contain_property(invisible_key)
    {
        return true;
    }
    // GNU `lookup_char_property` (`src/intervals.c:1733-1743`, `#840` W3 F4):
    // also honor `char-property-alias-alist` entries for `invisible` and
    // `default-text-properties` supplying `invisible`.
    if let Some(mut alist) = crate::neovm_bridge::visible_display_value(
        evaluator,
        buf_id,
        crate::neovm_bridge::LayoutVar::CharPropertyAliasAlist.sym_id(),
    ) {
        while alist.is_cons() {
            let entry = alist.cons_car();
            alist = alist.cons_cdr();
            if entry.is_cons() && entry.cons_car().bits() == invisible_key.bits() {
                let mut aliases = entry.cons_cdr();
                while aliases.is_cons() {
                    let alias = aliases.cons_car();
                    aliases = aliases.cons_cdr();
                    if buffer.text_props_property_name_presence(alias)
                        != neovm_core::buffer::text_props::PropertyNamePresence::DefinitelyAbsent
                        || buffer.overlays().may_contain_property(alias)
                    {
                        return true;
                    }
                }
                break;
            }
        }
    }
    if let Some(mut defaults) = crate::neovm_bridge::visible_display_value(
        evaluator,
        buf_id,
        crate::neovm_bridge::LayoutVar::DefaultTextProperties.sym_id(),
    ) {
        while defaults.is_cons() {
            let prop = defaults.cons_car();
            let rest = defaults.cons_cdr();
            if !rest.is_cons() {
                break;
            }
            let val = rest.cons_car();
            defaults = rest.cons_cdr();
            if prop.bits() == invisible_key.bits() && !val.is_nil() {
                return true;
            }
        }
    }
    // Narrow `category`: ordinary button/link categories (such as
    // `make-text-button`'s `default-button`) do not supply `invisible` on their
    // symbol plist and should not disable speculative prepass.
    let category_key = neovm_core::emacs_core::value::Value::from_sym_id(
        neovm_core::emacs_core::intern::WellKnown::Category.id(),
    );
    let category_supplies_invisible = |cat: neovm_core::emacs_core::value::Value| -> bool {
        cat.as_symbol_id(evaluator.symbol_mode())
            .is_some_and(|sym_id| {
                evaluator
                    .obarray()
                    .get_property_id(sym_id, invisible_id)
                    .is_some_and(|val| !val.is_nil())
            })
    };
    let accessible_end = buffer.layout_point_max_char_pos();
    let scan_start = from.min(accessible_end);
    let scan_end = to.min(accessible_end);
    if buffer.text_props_property_name_presence(category_key)
        != neovm_core::buffer::text_props::PropertyNamePresence::DefinitelyAbsent
    {
        let mut pos = scan_start;
        while pos < scan_end {
            let bytepos = buffer.layout_char_pos_to_emacs_byte_pos(pos);
            if buffer
                .layout_text_prop_at_emacs_byte_pos(bytepos, category_key)
                .is_some_and(category_supplies_invisible)
            {
                return true;
            }
            let next =
                buffer.next_watched_property_change_at_char_pos(pos, scan_end, &[category_key]);
            if next <= pos {
                break;
            }
            pos = next;
        }
    }
    if buffer.overlays().may_contain_property(category_key) {
        let overlays = buffer.overlays();
        let from_byte = buffer.layout_char_pos_to_emacs_byte_pos(scan_start);
        let to_byte = buffer.layout_char_pos_to_emacs_byte_pos(scan_end);
        for overlay in overlays.overlays_in_emacs_byte_range(
            neovm_core::buffer::EmacsByteRange::new(from_byte, to_byte),
        ) {
            if overlays
                .overlay_get_named(overlay, category_key)
                .is_some_and(category_supplies_invisible)
            {
                return true;
            }
        }
    }
    false
}

/// Canonical live inputs for one leaf at a Lisp-visible layout boundary.
///
/// Phase A is an optimization snapshot. Earlier siblings and the current
/// window's scroll hook may run arbitrary Lisp before this leaf is walked, so
/// the accepted layout must be rebuilt from live state at the boundary instead
/// of patching selected fields in an old `WindowParams` value.
struct LiveWindowLayoutInputs {
    frame: FrameParams,
    window: WindowParams,
    source: WindowDisplaySource,
    main_area: MainAreaEdges,
    divider_corner: super::neovm_bridge::DividerCornerPolicy,
}

fn live_window_frame_metadata(
    evaluator: &neovm_core::emacs_core::Context,
    buffer_id: neovm_core::buffer::BufferId,
) -> WindowFrameMetadata {
    let buffer = evaluator.buffer_manager().get(buffer_id);
    WindowFrameMetadata {
        buffer_name: buffer
            .map(|buffer| buffer.name_runtime_string_owned())
            .unwrap_or_default(),
        buffer_file_name: buffer
            .and_then(|buffer| buffer.file_name_runtime_string_owned())
            .unwrap_or_default(),
        modified: buffer.is_some_and(|buffer| buffer.is_modified()),
    }
}

struct FrameFontInputs {
    bootstrap: FrameParams,
    window_system: Option<String>,
}

/// Identity of a frame's committed GUI `:distant-foreground` verdict cache for
/// [`PreparedGuiFrameFontsKey`].
///
/// Before a frame has sealed a `FrameFaceArena`, `committed_gui_distant_cache`
/// yields an empty cache; representing empty caches as a dedicated variant
/// avoids missing the prepared-font cache due to fresh empty `Arc` allocations.
#[derive(Clone)]
enum GuiDistantCacheIdentity {
    Empty,
    Shared(std::sync::Arc<crate::neovm_bridge::GuiDistantPaintCache>),
}

impl GuiDistantCacheIdentity {
    fn from_arc(cache: &std::sync::Arc<crate::neovm_bridge::GuiDistantPaintCache>) -> Self {
        if cache.is_empty() {
            Self::Empty
        } else {
            Self::Shared(std::sync::Arc::clone(cache))
        }
    }

    fn matches(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Empty, Self::Empty) => true,
            (Self::Shared(left), Self::Shared(right)) => std::sync::Arc::ptr_eq(left, right),
            _ => false,
        }
    }
}

/// Exact invalidation key for a parked GUI [`PreparedFrameFonts`] realization.
struct PreparedGuiFrameFontsKey {
    frame_id: neovm_core::window::FrameId,
    face_epoch: crate::frame_face_arena::FaceEpoch,
    background: u32,
    font_pixel_size_bits: u32,
    face_near_same_color_threshold: i64,
    window_system: String,
    font_sizing: FontSizing,
    gui_distant_cache: GuiDistantCacheIdentity,
    font_resolution_stamp: (
        neomacs_display_protocol::font::FontCatalogGeneration,
        Option<neomacs_display_protocol::DesktopFontRenderOptions>,
        u64,
        u32,
        u64,
    ),
    rescale_rules: std::sync::Arc<neovm_core::emacs_core::fontset::FontRescaleRules>,
}

impl PreparedGuiFrameFontsKey {
    fn matches(&self, other: &Self) -> bool {
        self.frame_id == other.frame_id
            && self.face_epoch == other.face_epoch
            && self.background == other.background
            && self.font_pixel_size_bits == other.font_pixel_size_bits
            && self.face_near_same_color_threshold == other.face_near_same_color_threshold
            && self.window_system == other.window_system
            && self.font_sizing == other.font_sizing
            && self.gui_distant_cache.matches(&other.gui_distant_cache)
            && self.font_resolution_stamp == other.font_resolution_stamp
            && (std::sync::Arc::ptr_eq(&self.rescale_rules, &other.rescale_rules)
                || self.rescale_rules.bit_eq(&other.rescale_rules))
    }
}

/// Metadata required to park a GUI [`FaceResolver`] back into [`LayoutEngine`]
/// once its layout pass completes, gated by `engine_epoch` so mid-pass
/// invalidations can never re-park stale font state.
struct PreparedGuiFrameFontsParkSlot {
    key: PreparedGuiFrameFontsKey,
    default_geometry: FrameCellGeometry,
    engine_epoch: u64,
}

/// Parked GUI [`FaceResolver`] and opened default cell geometry retained across
/// steady-state redisplays and synchronous queries (GNU `FRAME_FACE_CACHE(f)`
/// analogue, `src/xfaces.c:3098-3105, 5950`).
///
/// GC safety invariant:
/// - Always GUI-only (`resolver.is_parkable_gui_resolver()` holds: no
///   `BoundTtyFaceSource`).
/// - The resolver roots its own face definitions, so Lisp that changes a face
///   during the pass and collects cannot free what the resolver reads.
/// - Transient window parameters (`Vec<(Value, Value)>`), `current_window_id`,
///   and `invalid_face_references` are cleared before parking.
/// - `resolver` is only ever taken on hit when `resolver.same_face_table(live)`
///   is true; on mismatch the parked entry is dropped without reading any Lisp
///   `Value` inside it.
struct ParkedGuiFrameFonts {
    key: PreparedGuiFrameFontsKey,
    resolver: super::neovm_bridge::FaceResolver,
    default_geometry: FrameCellGeometry,
}

struct PreparedFrameFonts {
    resolver: super::neovm_bridge::FaceResolver,
    default_metrics: Option<crate::font::metrics::FontMetrics>,
    face_epoch: crate::frame_face_arena::FaceEpoch,
    park_slot: Option<PreparedGuiFrameFontsParkSlot>,
}

#[allow(clippy::too_many_arguments)]
fn collect_live_window_layout_inputs(
    evaluator: &mut neovm_core::emacs_core::Context,
    frame_id: neovm_core::window::FrameId,
    window_id: neovm_core::window::WindowId,
    window_path: &WindowTreePath,
    default_font_ascent: Option<f32>,
    font_sizing: FontSizing,
    accepted_chrome: &WindowChromeMetricsScope,
    position_chrome: Option<position_chrome::PositionChromeMetrics>,
    purpose: WindowLayoutWalkPurpose,
    resolver_source: super::neovm_bridge::WindowParamsFaceResolver<'_>,
    precomputed_frame_params: Option<&FrameParams>,
    pending_sync_images: Option<&crate::types::PendingSyncImageQueue>,
) -> Option<LiveWindowLayoutInputs> {
    // Recollect only the target leaf. A checked path costs O(tree depth), while
    // repeating a full-frame bridge walk would cost O(windows) per leaf. The
    // root window's canonical bounds supply the same main-area bottom as the
    // maximum of its partitioned leaves.
    let (frame, mut window, main_area, divider_corner) = {
        let (live_frame, live_window) = evaluator
            .frame_manager()
            .frame_and_window_at_path(frame_id, window_path)?;
        if live_window.id() != window_id {
            return None;
        }
        let (buffer_id, params_scope) = match purpose {
            WindowLayoutWalkPurpose::SynchronousQuery(
                neovm_core::window::WindowLayoutQueryScope::TextExtent { buffer, .. }
                | neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry { buffer, .. },
            ) => (
                buffer,
                super::neovm_bridge::WindowParamsScope::TextExtentOnly,
            ),
            _ => (
                live_window.buffer_id()?,
                super::neovm_bridge::WindowParamsScope::FullWindow,
            ),
        };
        let buffer = evaluator.buffer_manager().get(buffer_id)?;
        let frame_is_selected = evaluator
            .frame_manager()
            .selected_frame()
            .is_some_and(|selected| selected.id == frame_id);
        let is_selected = frame_is_selected && live_frame.selected_window == window_id;
        let cursor_role = match purpose {
            WindowLayoutWalkPurpose::Redisplay | WindowLayoutWalkPurpose::Snapshot => {
                super::neovm_bridge::redisplay_cursor_target(evaluator, frame_id)
                    .role_for(window_id)
            }
            WindowLayoutWalkPurpose::SynchronousQuery(_)
            | WindowLayoutWalkPurpose::MiniPreparation => {
                WindowCursorRole::from_active(is_selected)
            }
        };
        let mode_line_active = frame_is_selected
            && (is_selected || evaluator.minibuffer_selected_window_id() == Some(window_id));
        let is_minibuffer = live_frame.minibuffer_window == Some(window_id);
        let cursor_type = live_window
            .display()
            .map_or(Value::T, |display| display.cursor_type);
        let cursor_effect =
            super::neovm_bridge::window_parameter_by_name(live_window, "neomacs-cursor-effect")
                .unwrap_or(Value::NIL);
        let window = super::neovm_bridge::window_params_from_neovm_with_font_sizing_and_resolver(
            live_window,
            buffer,
            live_frame,
            evaluator.variables(),
            evaluator.face_table(),
            default_font_ascent,
            super::neovm_bridge::WindowDisplayRole {
                is_selected,
                cursor_role,
                mode_line_active,
                is_minibuffer,
            },
            cursor_type,
            cursor_effect,
            // x_set_cursor_color reads Vx_cursor_fore_pixel in the command
            // context (xfns.c:1482-1490); resolve the visible value there.
            super::neovm_bridge::visible_value(
                evaluator,
                crate::fixed_symbols::X_CURSOR_FORE_PIXEL.id(),
            ),
            font_sizing,
            resolver_source,
            params_scope,
        )?;
        let root_bounds = live_frame.root_window().bounds();
        let frame_params = match precomputed_frame_params {
            Some(precomputed) => {
                let mut synced = precomputed.clone();
                synced.char_width = live_frame.char_width;
                synced.char_height = live_frame.char_height;
                synced.font_pixel_size = live_frame.font_pixel_size;
                synced
            }
            None => super::neovm_bridge::frame_params_from_neovm(
                live_frame,
                evaluator.face_table(),
                evaluator.variables(),
            ),
        };
        (
            frame_params,
            window,
            MainAreaEdges::of(root_bounds),
            super::neovm_bridge::divider_corner_at_path(live_frame, window_path)?,
        )
    };
    let display_wid = DisplayWindowId::new(window.window_id);
    if let Some(metrics) = position_chrome
        .filter(|chrome| chrome.display_window() == display_wid)
        .map(position_chrome::PositionChromeMetrics::metrics)
        .or_else(|| {
            accepted_chrome
                .get(&display_wid)
                .map(SizedChromeMetrics::metrics)
        })
    {
        metrics.seed_params(&mut window);
    }
    let source = match window_input_ownership::mode() {
        window_input_ownership::WindowInputOwnership::InPlace => {
            resolve_window_display_source_params(
                evaluator,
                &mut window,
                purpose,
                pending_sync_images,
            )
        }
        window_input_ownership::WindowInputOwnership::LegacyCopies => {
            let resolved = resolve_window_display_source_params_legacy(
                evaluator,
                &window,
                purpose,
                pending_sync_images,
            );
            window = resolved.params;
            resolved.source
        }
    };
    Some(LiveWindowLayoutInputs {
        frame,
        window,
        source,
        main_area,
        divider_corner,
    })
}

fn max_mini_window_lines_for_window(
    evaluator: &neovm_core::emacs_core::Context,
    params: &WindowParams,
    frame_rows: f32,
) -> f32 {
    // GNU reads the limit in the buffer the mini-window shows
    // (`resize_mini_window`, src/xdisp.c). The caller resolved that buffer.
    let buf_id = neovm_core::buffer::BufferId(params.buffer_id);
    let raw = crate::neovm_bridge::visible_display_value(
        evaluator,
        buf_id,
        crate::fixed_symbols::MAX_MINI_WINDOW_HEIGHT.id(),
    )
    .unwrap_or_else(|| Value::make_float(0.25));
    max_mini_window_lines_from_value(raw, frame_rows)
}

fn tab_bar_button_relief_geometry(evaluator: &neovm_core::emacs_core::Context) -> (f32, f32, f32) {
    // Global defcustoms (no make-local in GNU lisp); the C global read sees a
    // live `let`.
    let margin = crate::neovm_bridge::visible_value(
        evaluator,
        crate::fixed_symbols::TAB_BAR_BUTTON_MARGIN.id(),
    )
    .unwrap_or_else(|| Value::fixnum(1));
    let (horizontal_margin, vertical_margin) = if let Some(value) = margin.as_int() {
        let value = value.max(0) as f32;
        (value, value)
    } else if margin.is_cons() {
        (
            margin.cons_car().as_int().unwrap_or(1).max(0) as f32,
            margin.cons_cdr().as_int().unwrap_or(1).max(0) as f32,
        )
    } else {
        (1.0, 1.0)
    };
    let configured_thickness = crate::neovm_bridge::visible_value(
        evaluator,
        crate::fixed_symbols::TAB_BAR_BUTTON_RELIEF.id(),
    )
    .and_then(Value::as_int)
    .unwrap_or(1);
    let thickness = if configured_thickness < 0 {
        1.0
    } else {
        configured_thickness.min(1_000_000) as f32
    };
    (horizontal_margin, vertical_margin, thickness)
}

/// One frame's layout pass with exactly the fonts that frame may use.
///
/// Opening the scope withholds the engine's font service from a terminal
/// frame (or reveals it again for a window-system frame laid out inside a
/// terminal frame's pass); dropping it restores the enclosing state, on every
/// return and on unwind.  Per-frame work runs through the scope, which derefs
/// to the engine.
pub(crate) struct FrameFontScope<'e> {
    engine: &'e mut LayoutEngine,
    transition: SlotTransition,
}

/// Evidence that the caller runs inside a [`FrameFontScope`].  Only the scope
/// mints it, so the per-frame bodies that require it cannot be reached with
/// another frame's font access.
pub(crate) struct InFrameFontScope(());

impl FrameFontScope<'_> {
    fn proof(&self) -> InFrameFontScope {
        InFrameFontScope(())
    }
}

impl std::ops::Deref for FrameFontScope<'_> {
    type Target = LayoutEngine;

    fn deref(&self) -> &LayoutEngine {
        self.engine
    }
}

impl std::ops::DerefMut for FrameFontScope<'_> {
    fn deref_mut(&mut self) -> &mut LayoutEngine {
        self.engine
    }
}

impl Drop for FrameFontScope<'_> {
    fn drop(&mut self) {
        self.engine.fonts.leave(self.transition);
    }
}

/// The main Rust layout engine.
///
/// Called on the Emacs thread during redisplay. Reads buffer/state from
/// neovm-core, resolves faces, computes layout, and publishes immutable
/// display snapshots for the render thread and TTY backend.
pub struct LayoutEngine {
    /// Reusable text buffer to avoid allocation per frame
    text_buf: Vec<u8>,
    /// Hit-test data being built for current frame
    /// Authoritative visible glyph geometry published back into core state.
    /// Presentation geometry paired with its live-publication domain.
    ///
    /// Keeping both in one enum prevents temporary sources such as GNU's
    /// inactive echo area from being detached from their cache policy while
    /// the frame converges.
    window_snapshots: Vec<WindowPresentationSnapshot>,
    query_translation_proof: crate::buffer_source::render_attempt::QueryTranslationProof,
    query_row_coverage: QueryRowCoverage,
    query_target_prefix_policy: bool,
    /// One renderer-inert full mini measurement. Owned numeric attempt result;
    /// never shared with other Context mutators or retained presentations.
    mini_preparation_height: Option<f32>,
    /// Granted only by the canonical walk's semantic reuse barrier. Geometry
    /// queries with evaluated Lisp conditions must never skip that walk.
    query_body_cache_state: QueryBodyCacheState,
    query_cache: query_cache::QueryCache,
    /// Reusable scratch output builder for `MeasuredPositionChrome::measure`,
    /// avoiding repeated per-query buffer allocations on `posn-at-point`.
    chrome_measure_builder: crate::output::builder::DisplayOutputBuilder,
    /// Cold `Pending` images recorded by the current walk. Redisplay sizes
    /// the queue once after the walk returns, before the row is kept.
    pending_sync_images: crate::types::PendingSyncImageQueue,
    /// Loads that missed [`SYNC_IMAGE_FRAME_DEADLINE`], keyed by the frame
    /// that owns the pending geometry. The next redisplay of THAT frame walks
    /// again and probes them with a zero wait; a child frame's redisplay
    /// neither clears nor re-waits another frame's stalled load. An entry is
    /// dropped when a walk no longer meets the load and with the frame itself.
    timed_out_image_loads: rustc_hash::FxHashMap<neovm_core::window::FrameId, FrameTimedOutImages>,
    /// The cosmic-text font metrics service, and whether the frame being laid
    /// out may use it.
    ///
    /// Installed by `enable_cosmic_metrics()` at GUI startup and absent in a
    /// terminal-only process.  A GUI-capable process still lays out terminal
    /// frames (a daemon's `neomacsclient -nw` clients); a [`FrameFontScope`]
    /// withholds the service for those, so layout code only ever receives the
    /// [`FrameFonts`] its frame is entitled to.
    fonts: FontServiceSlot,
    /// Connection binding survives disabling or lazily recreating font metrics.
    display_identity: Option<neomacs_display_protocol::GraphicalDisplayIdentity>,
    /// Converts Emacs face height units into layout pixels for this display.
    font_sizing: FontSizing,
    /// Last accepted visual history, isolated by logical frame like GNU's
    /// per-frame current/desired matrices.
    frame_visual_histories: FrameVisualHistories,
    /// Authoritative frame output owner for the current frame layout pass.
    frame_output: FrameOutputOwner,
    /// Source-addressed tab-bar pointer plan awaiting canonical glyph indices.
    pending_tab_bar_pointer: Option<TabBarPresentedPointerPlan>,
    /// The last completed `FrameDisplayState`, produced by `layout_frame_rust()`.
    /// Used by the TTY redisplay path to drive `TtyRif` on the evaluator thread.
    pub last_frame_display_state: Option<neomacs_display_protocol::SealedFramePresentation>,
    /// Certified semantic rows survive full-frame transfer and renewal-only
    /// publications, independently of the renderer's retained paint surface.
    scroll_preview_coverage: scroll_preview::ScrollPreviewCoverage,
    /// Compact base presentation template retained for auxiliary coverage
    /// eligibility and evaluator-side surface materialization (R3/R7).
    auxiliary_base: Option<auxiliary_coverage::AuxiliaryCoverageBase>,
    /// Last sealed face namespace for each logical frame.
    ///
    /// A speculative layout gets a fresh [`FrameFaceAttempt`] from this arena;
    /// retries discard that attempt, and only a sealed presentation replaces
    /// the committed arena.
    frame_face_arenas: rustc_hash::FxHashMap<neovm_core::window::FrameId, FrameFaceArena>,
    /// The previous frame layout's composed-source cache and the face table
    /// snapshot it was folded against.
    ///
    /// A [`super::neovm_bridge::FaceResolver`] lives for one redisplay
    /// transaction; without this pin, every transaction refolded every named
    /// face from the table and rebuilt its composed sources from scratch.
    /// GNU keeps a frame's face cache across redisplays and frees it only when
    /// a face definition changes (`face_change`, src/xfaces.c:349 and
    /// src/xfaces.c:3098-3105) — the pinned snapshot plays that role here.
    face_composed_sources: Option<super::neovm_bridge::ComposedSourcePin>,
    /// The live face definitions with the lease that roots them, kept while
    /// the live table is the same snapshot. A redisplay that changes no face
    /// then roots nothing again.
    rooted_face_table: Option<super::neovm_bridge::RootedFaceTable>,
    /// The previous frame layout's realized terminal faces, valid while the
    /// binding stamp and table snapshot recorded with them still hold. This is
    /// GNU's per-frame realized-face reuse (src/xfaces.c:3098-3105) carried
    /// across the per-transaction resolver boundary.
    face_tty_realization: Option<super::neovm_bridge::TtyRealizationPin>,
    /// Parked GUI `FaceResolver` + opened default cell geometry retained across
    /// steady-state redisplays and synchronous queries so short queries such as
    /// `buffer-text-pixel-size` and `posn-at-point` do not rebuild
    /// `FaceResolver` or re-realize all `BasicFace` entries per call.
    cached_prepared_gui_fonts: Option<ParkedGuiFrameFonts>,
    /// Monotonic invalidation epoch for [`Self::cached_prepared_gui_fonts`].
    /// Bumped on every font/service/display invalidation so a resolver taken
    /// before a mid-pass invalidation is never parked back afterwards.
    prepared_gui_fonts_epoch: u64,
    #[cfg(test)]
    prepared_gui_fonts_hits: usize,
    #[cfg(test)]
    prepared_gui_fonts_misses: usize,
    #[cfg(test)]
    direct_text_extent_hits: usize,
    /// Last accepted layout per window, used by cursor, scroll, and edit
    /// replay. Speculative attempts never replace this state.
    retained_window_matrices: rustc_hash::FxHashMap<DisplayWindowId, RetainedWindowMatrix>,
    /// Resolved automatic-composition widths for the current frame's windows,
    /// parked and loaded with `retained_window_matrices`.
    retained_composition_advances:
        rustc_hash::FxHashMap<DisplayWindowId, RetainedCompositionAdvances>,
    /// Count of automatic-composition spans that missed `seeded` and ran
    /// `find_composition_internal`.
    #[cfg(test)]
    composition_resolve_misses: usize,
    /// Count of window layout attempts that ran automatic-composition advance
    /// resolution.
    #[cfg(test)]
    composition_resolve_calls: usize,
    /// Per-window `layout_window_rust` attempt count during the most recent
    /// frame layout pass (used by regression tests to verify single-pass vs
    /// retry behavior).
    #[cfg(test)]
    last_frame_window_layout_attempts: rustc_hash::FxHashMap<neovm_core::window::WindowId, usize>,
    prepared_viewports: PreparedViewports,
    scroll_coverage: scroll_coverage::ScrollCoverage,
    /// Every OTHER frame's retained state, parked while this one is laid out.
    ///
    /// One `LayoutEngine` serves every visible frame -- `RedisplayRuntime` owns
    /// exactly one (`redisplay.rs:106`) and the drivers lay out the root frame
    /// and then each visible child through it. The two maps above are keyed by
    /// WINDOW alone, so replacing them wholesale at the accepted break used to
    /// discard every window of every other frame: with a corfu or
    /// vertico-posframe popup, a tooltip, lsp-ui-doc or a second top-level
    /// frame visible, every window lost its retained matrix on each cycle and
    /// all three fast paths died.
    ///
    /// The fix that reads as an invariant rather than as bookkeeping: the two
    /// maps above hold exactly ONE frame's windows -- the frame named by
    /// `retained_frame` -- and everything else waits here. Wholesale
    /// replacement is then correct by construction, and it still prunes that
    /// frame's own deleted windows, which is what it was always for.
    retained_by_frame: rustc_hash::FxHashMap<neovm_core::window::FrameId, RetainedFrameState>,
    /// Which frame [`Self::retained_window_matrices`] currently belongs to.
    retained_frame: Option<neovm_core::window::FrameId>,
    /// Accepted intrinsic chrome metrics, the Rust equivalent of GNU's
    /// current-matrix tab/header/mode-line heights.  They seed the next
    /// speculative layout and are replaced only by a sealed frame.
    retained_window_chrome_metrics: AcceptedWindowChromeMetrics,
    /// Monotonic counter minting distinct `body_content_id`s for newly laid-out
    /// text-window bodies so `retained_frame_body_fonts` can verify body reuse.
    next_body_content_id: u64,
    /// Cached resolved body font tables across `CursorOnlyReplay` /
    /// `GnuNoRedisplaySkip` frames.
    retained_frame_body_fonts: Option<crate::font::metrics::FrameBodyFontCache>,
    /// Windows whose body rows were replayed verbatim this frame (either
    /// cursor-only or off-screen below-viewport edit reuse). Populated as each
    /// window is laid out, read by the commit path to attribute rows to
    /// `reused_rows` and record the matching `LayoutClass`. Reset per frame.
    verbatim_body_replays: rustc_hash::FxHashMap<DisplayWindowId, VerbatimBodyReplayKind>,
    /// Windows skipped verbatim under GNU's `needs_no_redisplay` gate
    /// (`src/xdisp.c:14213-14231`, `:20479-20496`). Excluded from
    /// `acked_buffer_ids`, `note_gnu_frame_display_accepted`, and
    /// `set_gnu_redisplay_accuracy` so their previous accuracy and live
    /// body-change accounting stay intact. Reset per frame.
    gnu_skipped_window_ids: rustc_hash::FxHashSet<DisplayWindowId>,
    prepared_window_ids: rustc_hash::FxHashSet<DisplayWindowId>,
    /// Windows that took the Phase 2 pure-scroll fast path this frame, mapped to
    /// `(exact_reused_rows, dvpos)`. Read by the commit path to attribute
    /// rows + classify `Scroll` + emit `RowDamage::ReusedShifted`.
    scroll_window_ids: rustc_hash::FxHashMap<DisplayWindowId, (ReusedMatrixRows, f32)>,
    /// Windows that took the Phase 3 localized-edit fast path this frame, mapped
    /// to the exact matrix rows reused verbatim on either side of the relaid
    /// span. Read by the commit path to attribute rows + classify `Edit`.
    edit_window_ids: rustc_hash::FxHashMap<DisplayWindowId, ReusedMatrixRows>,
    /// Per-buffer dirty span snapshotted BEFORE this frame's fontification
    /// pass (GNU: the this_line decision reads BEG/END_UNCHANGED before
    /// fontification fires). Phase A edit classification consumes this so the
    /// span is the keystroke's damage, not the jit-lock chunk the
    /// fontification pass is about to rewrite. Keyed by buffer id.
    pre_fontify_dirty_spans: rustc_hash::FxHashMap<u64, Option<(i64, i64)>>,
    /// GNU `BEG_UNCHANGED` per dirty buffer, snapshotted with
    /// [`Self::pre_fontify_dirty_spans`]: the same prefix, but with property
    /// changes counted one char early (textprop.c:87). Only the mode-line
    /// gate (`NEOMACS_MODE_LINE_GATE=gnu`) reads it.
    pre_fontify_gnu_beg_unchanged: rustc_hash::FxHashMap<u64, i64>,
    /// GNU `consider_all_windows_p` as `bset_redisplay` raises it across all
    /// frames: a buffer changed that a non-selected window shows, or that two
    /// windows show (xdisp.c:886-898). Computed before fontification in Phase A.
    frame_other_windows_changed: bool,
    /// Phase 3 below-reuse switch (default true). The localized edit fast path
    /// reuses the rows BELOW the dirty span too (charpos-shifted, same pixel_y),
    /// relaying ONLY the edited line — but ONLY for a simple insert that provably
    /// keeps the edited line one row (the ASCII gate in `build_edit_replay` + the
    /// width gate in `edit_replay`); a newline/tab/wide/wrapping insert or a
    /// delete falls back to above-only. Settable for tests.
    allow_below_reuse: bool,
    /// Instrumentation from the most recent `layout_frame_rust` pass: the
    /// relaid-row-count gate metric (spec §7). Reset per frame.
    layout_stats: LayoutStats,
    /// Test-only override for the overlay source mode (`Captured` vs `Live`),
    /// avoiding process-global or thread-local test state.
    #[cfg(test)]
    overlay_source_override: Option<super::neovm_bridge::OverlaySourceMode>,
    #[cfg(test)]
    before_sync_image_retry_hook: Option<
        Box<
            dyn FnMut(
                &mut neovm_core::emacs_core::Context,
                &crate::display_status_line::CapturedChromeOutputs,
            ),
        >,
    >,
    /// Replaces `image_host_resolve_sync_within` for one redisplay image.
    /// Local main cannot produce a host `Flow`; tests use this to return
    /// quit, a non-quit fault, or a timeout without sleeping.
    #[cfg(test)]
    sync_image_resolve_override: Option<
        Box<
            dyn FnMut(
                    &mut neovm_core::emacs_core::Context,
                    &neovm_core::emacs_core::image_catalog::ImageResolveRequest,
                ) -> Result<
                    neovm_core::emacs_core::image_catalog::ImageSyncResolution,
                    neovm_core::Flow,
                > + Send,
        >,
    >,
    /// Semantic per-pass records (chrome generation and row fingerprints).
    /// Owned by the whole-pass lease; reset at pass start and read at commit.
    pass_records: crate::pass_records::PassRecords,
    /// World-scoped bar-item caches (menu, tool). They persist across passes
    /// and owners and key on World/frame identity, so a later pass retains
    /// the items an earlier pass collected instead of re-running `:enable`
    /// forms (C4b-redisplay R2, audit §3a).
    bar_item_caches: BarItemCaches,
    /// Cached shaped GUI/TTY menu-bar content for steady-state frames where
    /// items, dimensions, face styling, and font-resolution stamps are unchanged.
    cached_gui_menu_bar: Option<(
        CachedGuiMenuBarKey,
        neomacs_display_protocol::frame_chrome::MenuBarContent,
    )>,
    /// Cached shaped GUI compact-bar content (menu headings + tool items) for
    /// steady-state frames when `compact-bar-mode` is active.
    cached_gui_compact_bar: Option<(
        CachedGuiCompactBarKey,
        neomacs_display_protocol::frame_chrome::CompactBarContent,
    )>,
}

#[derive(Clone, PartialEq, Eq)]
struct CachedGuiCompactBarKey {
    menu_items: Vec<neomacs_display_protocol::MenuBarItem>,
    tool_items: Vec<neomacs_display_protocol::ToolBarItem>,
    width_bits: u32,
    height_bits: u32,
    menu_fg_pixel: u32,
    menu_bg_pixel: u32,
    tool_fg_pixel: u32,
    tool_bg_pixel: u32,
    char_width_bits: u32,
    font_family: String,
    font_foundry: Option<String>,
    font_fontset: Option<String>,
    font_weight: u16,
    font_slant: neovm_core::face::FontSlant,
    font_width: neovm_core::face::FontWidth,
    font_size_bits: u32,
    font_stamp: Option<(
        neomacs_display_protocol::font::FontCatalogGeneration,
        Option<neomacs_display_protocol::DesktopFontRenderOptions>,
        u64,
        u32,
        u64,
    )>,
}

#[derive(Clone, PartialEq, Eq)]
struct CachedGuiMenuBarKey {
    items: Vec<neomacs_display_protocol::MenuBarItem>,
    width_bits: u32,
    height_bits: u32,
    h_padding_bits: u32,
    fg_pixel: u32,
    bg_pixel: u32,
    terminal_style: CellAttrs,
    window_system: bool,
    char_width_bits: u32,
    font_family: String,
    font_foundry: Option<String>,
    font_fontset: Option<String>,
    font_weight: u16,
    font_slant: neovm_core::face::FontSlant,
    font_width: neovm_core::face::FontWidth,
    font_size_bits: u32,
    font_stamp: Option<(
        neomacs_display_protocol::font::FontCatalogGeneration,
        Option<neomacs_display_protocol::DesktopFontRenderOptions>,
        u64,
        u32,
        u64,
    )>,
}

/// Ownership of the numeric body observation's read journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QueryBodyCacheState {
    Disabled,
    Produced,
    Reused,
}

fn log_invalid_face_references(evaluator: &mut neovm_core::emacs_core::Context, names: &[String]) {
    for name in names {
        evaluator.add_to_log(&format!("Invalid face reference: {name}"));
    }
}

/// One window's incremental-layout decision, gathered before the frame admits
/// any retained face IDs or allocates any fresh ones.
///
/// Keeping the alternatives in one type makes the face namespace a property of
/// the frame plan, rather than an ordering side effect of whichever window
/// happens to render first.
struct IncrementalWindowPlan {
    prepared_faces: Option<crate::frame_face_arena::PreparedFaceSnapshot>,
    gnu_skip: Option<crate::incremental_layout::GnuNoRedisplaySkip>,
    cursor_only: Option<CursorOnlyReplay>,
    scroll: Option<ScrollReplay>,
    is_edit: bool,
    /// Whether only point moved since the retained matrix was built (GNU
    /// `try_cursor_movement` -> `temp_scroll_step`, `src/xdisp.c:20116`).
    tall_point_row_temp_scroll_step: bool,
    /// Sorted union of edit replay and continuation-row faces admitted in
    /// Phase A, captured for a bounded retry that may reclassify the edit into
    /// a scroll. Retry subset checks rely on this ordering for binary search.
    retry_admitted_faces: Option<Vec<FaceId>>,
    /// Every enabled retained row for plans without a replay or with an edit
    /// replay. Either can discover a new viewport while measuring and continue
    /// as a scroll. Phase A must admit these faces before the leaf allocates
    /// fresh IDs; the continuation cannot admit retained IDs afterward.
    scroll_continuation_faces: Option<(
        FrameFaceGeneration,
        Vec<neomacs_display_protocol::glyph_matrix::MatrixRow>,
    )>,
}

/// Lisp-derived GUI chrome semantics prepared before any window rows.
///
/// GNU's `prepare_menu_bars` updates menu, tab, then tool bars before
/// `redisplay_windows`. Keeping the evaluated semantics here lets physical
/// layout retries reuse one logical callback result while post-leaf code
/// remains pure positioning and emission.
struct PreparedGuiChromeSemantics {
    menu_items: Vec<MenuBarItem>,
    built_tab_bar: Option<TabBarBuild>,
    tool_items: Vec<ToolBarItem>,
}

impl PreparedGuiChromeSemantics {
    fn collect(
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
        gc_roots: &ScratchGcRootScope,
        bar_item_caches: &mut BarItemCaches,
    ) -> Option<Self> {
        let is_root_frame = evaluator
            .frame_manager()
            .get(frame_id)
            .is_some_and(|frame| frame.parent_frame.as_frame_id().unwrap_or(0) == 0);
        if !is_root_frame {
            return None;
        }
        let needs_menu_items = evaluator
            .frame_manager()
            .get(frame_id)
            .is_some_and(|frame| {
                frame.menu_bar_height > 0
                    || (frame.compact_bar_height > 0
                        && frame
                            .known_frame_parameter_int(FrameParam::MenuBarLines)
                            .is_some_and(|lines| lines > 0))
            });
        let menu_items = if needs_menu_items {
            bar_item_caches.gui_menu_bar_items_for_frame(evaluator, frame_id)
        } else {
            Default::default()
        };
        let needs_tab_bar = evaluator
            .frame_manager()
            .get(frame_id)
            .is_some_and(|frame| frame.tab_bar_height > 0);
        let built_tab_bar = needs_tab_bar
            .then(|| build_tab_bar_display(evaluator, frame_id.0, gc_roots))
            .flatten();
        // Tab-bar Lisp may change `tool-bar-lines`. GNU computes the tool-bar
        // update predicate only after `update_tab_bar` returns, so re-read the
        // live frame instead of using a gate captured before entering Lisp.
        let needs_tool_items = evaluator
            .frame_manager()
            .get(frame_id)
            .is_some_and(|frame| {
                frame.tool_bar_height > 0
                    || frame
                        .known_frame_parameter_int(FrameParam::ToolBarLines)
                        .is_some_and(|lines| lines > 0)
            });
        let tool_items = if needs_tool_items {
            bar_item_caches.gui_tool_bar_items_for_frame(evaluator, frame_id)
        } else {
            Default::default()
        };
        Some(Self {
            menu_items,
            built_tab_bar,
            tool_items,
        })
    }
}

/// Result of one leaf attempt before the frame coordinator classifies it.
///
/// `Effect` is affine work: the row producer cannot proceed until the caller
/// executes it and recollects the leaf's complete live input projection.
// Built and consumed once per layout attempt on the frame hot path; boxing
// the large variant would add a heap allocation per attempt.
#[allow(clippy::large_enum_variant)]
/// Frame layout pass mode inside `'frame_layout`.
///
/// Ordinary attempts run in `Converging` mode with callbacks enabled. When a
/// `LayoutPurpose::Redisplay` frame exhausts its bounded retry budget without
/// a pending non-local `Flow` and while the frame is still live, the coordinator
/// switches to ONE callback-inhibited `ExhaustionSnapshot` pass so the frame
/// publishes coherently (mirroring GNU's fall-through to `update_frame` at
/// retry exhaustion, `src/xdisp.c:17926-17973, 18054-18091`) instead of leaving
/// windows permanently blank.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameAttemptMode {
    Converging,
    ExhaustionSnapshot,
}

/// Typed outcome of one internal frame layout invocation.
///
/// Replaces re-entrant boolean flags on `LayoutEngine` so nested synchronous
/// queries cannot clobber a redisplay attempt's NoSafe settlement decision.
enum FrameLayoutInnerOutcome {
    Prepared(Option<neovm_core::window::WindowLayoutQuery>),
    Aborted { settle_no_safe: bool },
}

impl FrameLayoutInnerOutcome {
    fn into_query(self) -> Option<neovm_core::window::WindowLayoutQuery> {
        match self {
            Self::Prepared(query) => query,
            Self::Aborted { .. } => None,
        }
    }
}

/// Action returned by `decide_frame_relayout` when a speculative pass requests
/// a whole-frame retry.
enum RelayoutDecision {
    Retry,
    EnterExhaustionSnapshot,
    Abort { settle_no_safe: bool },
}

/// What to do with a frame attempt that walked a still-unsized image.
enum PendingImageDecodeRetry {
    /// No cold image left to size. Keep this attempt.
    NotNeeded,
    /// A batch was attempted. Walk once more so the skipped gates run
    /// before the row is kept, whether or not the decode finished.
    Retry { pass: u8 },
    /// Quit, or `maybe_quit`, interrupted the wait. Do not publish.
    Abort,
}

enum RedisplayImageWait {
    /// The host returned a resolution, an unhosted owner, or a host `Flow`.
    Resolved(
        Result<
            Option<(
                neovm_core::emacs_core::image_catalog::ImageSyncResolution,
                Vec<String>,
            )>,
            neovm_core::Flow,
        >,
    ),
    /// `maybe_quit` raised. Always deferred; never stored as a host fault.
    Interrupt(neovm_core::Flow),
}

/// Whether this frame has already waited for a cold load and lost.
///
/// A load that missed a frame's deadline is probed with a zero wait on the
/// next frame, so a decoder that is still slow cannot consume the frame
/// budget again.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ImageWaitProbe {
    /// First attempt in this frame: slice the frame budget and poll quit.
    Fresh,
    /// The token carried a TimedOut receipt from an earlier frame.
    RetryAfterTimeout,
}

fn redisplay_image_flow_is_quit(
    evaluator: &neovm_core::emacs_core::Context,
    flow: &neovm_core::Flow,
) -> bool {
    match flow.kind() {
        neovm_core::FlowRef::Signal(sig) => evaluator.signal_is_quit(sig),
        neovm_core::FlowRef::Throw(_)
        | neovm_core::FlowRef::ThreadBlocked(_)
        | neovm_core::FlowRef::Shutdown(_) => false,
    }
}

fn note_sync_image_resolution(
    lisp_ledger: &mut RedisplayLispLedger,
    still_timed_out: &mut FrameTimedOutImages,
    load: neomacs_display_protocol::ImageLoadToken,
    resolution: neovm_core::emacs_core::image_catalog::ImageSyncResolution,
) {
    use neovm_core::emacs_core::image_catalog::ImageSyncResolution;
    match resolution {
        ImageSyncResolution::Ready(_) | ImageSyncResolution::LoadFailed(_) => {
            lisp_ledger.resolved_sync_images.insert(load);
        }
        ImageSyncResolution::TimedOut { .. } => {
            lisp_ledger
                .unsizable_sync_images
                .insert(load, UnsizableImage::TimedOut);
            still_timed_out.insert_load(load);
        }
        ImageSyncResolution::Unsupported => {
            lisp_ledger
                .unsizable_sync_images
                .insert(load, UnsizableImage::Unsupported);
        }
    }
}

/// Bounded leaf-local recollection state after pre-walk Lisp (`Prepass`
/// fontification or pre-walk `display (when ...)`). Transitions strictly
/// forward at most once per leaf per pass so it can never loop.
enum PrepassRecollectState {
    /// Initial leaf pass: run Prepass fontification and pre-walk `display (when ...)`.
    Fresh,
    /// Already recollected once after Prepass fontification mutated inputs.
    /// Skip Prepass fontification; run pre-walk `display (when ...)` on fresh inputs.
    AfterFontification {
        outcome: neovm_core::emacs_core::xdisp::RedisplayFontificationOutcome,
        fontify_end: i64,
    },
    /// Already recollected once after pre-walk `display (when ...)` mutated inputs.
    /// Skip both Prepass fontification and pre-walk `display (when ...)`; walk immediately.
    AfterDisplayWhen {
        outcome: neovm_core::emacs_core::xdisp::RedisplayFontificationOutcome,
        fontify_end: i64,
        display_when: crate::display_when::DisplayWhenConditions,
    },
}

enum LeafLayoutAttempt {
    Completed {
        outcome: WindowLayoutOutcome,
        window_end_attempt: Option<neovm_core::window::WindowEndAttempt>,
        /// Attempt-owned geometry; retries cannot publish a candidate.
        snapshot: Option<WindowPresentationSnapshot>,
        produced_key: Option<RetainedWindowKey>,
        /// Carried body `FaceId` list when a `CursorOnlyReplay` ran unchanged.
        reused_body_face_ids: Option<std::sync::Arc<[FaceId]>>,
    },
    Effect(LayoutEffect),
    /// A Lisp callback inside the leaf (e.g. `fontification-functions`) exited
    /// non-locally and deferred its `Flow` via `defer_redisplay_hook_flow`.
    /// Abort the frame walk immediately without visiting later stops or windows.
    AbortedByFlow,
    /// `force_start` clamped point and `pre-redisplay-function` dirtied buffer
    /// or window inputs. Re-collect live inputs with `force_start` cleared and
    /// retry this window once (GNU `src/xdisp.c:20891-20903`).
    ForceStartHookDirtied,
    /// `force_start` clamped point and `pre-redisplay-function` mutated face
    /// definitions (`face_change_count` changed). Unwind to a whole-frame
    /// relayout and re-realize frame faces/arena before laying out earlier
    /// windows again, without disturbing mode-line `(clear-face-cache)` retries
    /// whose arena epoch stays on the pre-mode-line value.
    ForceStartFaceInputsChanged {
        before: u64,
        after: u64,
    },
    /// The attempt unwound and asks the window loop to re-enter with these
    /// inputs instead of nesting another `layout_window_rust` frame.  The
    /// visibility retry budget must consume *iterations*, never Rust stack:
    /// each `layout_window_rust` frame is large (image parsing, font
    /// resolution, row walks), and a bounded retry chain of nested frames
    /// still overflows a profiling evaluator's stack well before the
    /// numeric budget is spent.
    Retry(Box<WindowLayoutRetry>),
    /// The overlay view could not certify the attempt (a window-range view
    /// exhausted/underflowed, or a live view went stale after a callback
    /// mutated overlays). The attempt is discarded; the window loop retries
    /// with the whole-buffer view or a fresh live view (falling back to
    /// captured after one stale retry).
    OverlayViewUnusable(crate::neovm_bridge::OverlayViewUnusable),
    /// The row walk painted an automatic composition whose shaped-gstring
    /// width the visible-range resolution pass did not reach, so the row
    /// would have measured the raw text instead of GNU's gstring width. The
    /// attempt is discarded; the loop retries with the resolution range
    /// widened to `resolve_from..resolve_through`, then (if that still
    /// misses) to every span the snapshot captured.
    AutomaticCompositionUnresolved {
        resolve_from: usize,
        resolve_through: usize,
    },
    /// Pre-walk Lisp (`Prepass` fontification or pre-walk `display (when ...)`)
    /// mutated source inputs while window topology and face definitions stayed
    /// unchanged. Recollect live inputs for this leaf once and walk immediately
    /// without burning a frame retry.
    PrepassInputsChanged(Box<PrepassRecollectState>),
    LogicalInputsChanged,
    ChromeInputsChanged,
    PostWalkDisplayWhenInputsChanged,
    MatrixCapacityUnavailable,
    /// A `when` clause the walk took by the structural rule evaluated nil
    /// after the walk: relayout the frame once with the evaluated answers,
    /// which the ledger carries (`display_when::settle_display_when_visits`).
    DisplayWhenReplay,
}

/// Iterative continuation of `layout_window_rust` for one visibility retry.
struct WindowLayoutRetry {
    params: WindowParams,
    remaining_visibility_retries: usize,
    viewport_resolution: ViewportResolutionPhase,
    tall_point_row_settled: bool,
}

/// Whether this leaf is choosing, measuring, or committing its viewport.
///
/// A measurement start drives the display iterator but is never Lisp-visible.
/// A committed start has already been selected from measured rows and bypasses
/// the preflight estimator on its final rendering pass.
#[derive(Clone, Debug)]
enum ViewportResolutionPhase {
    Resolve,
    Measure(ForwardViewportMeasurement),
    ContinuationSnap(ContinuationStartMeasurement),
    Commit(ResolvedWindowStart),
}

/// Affine live-window publications accumulated by one speculative frame walk.
///
/// Status-line Lisp must see each body's just-produced window end, but those
/// values become accepted viewport evidence only when the whole frame
/// converges. A later sibling or minibuffer retry therefore rejects every
/// staged leaf in reverse publication order.
#[derive(Default)]
#[must_use = "a frame's speculative window ends must be accepted or rejected"]
struct FrameWindowEndAttempts {
    pending: Vec<neovm_core::window::WindowEndAttempt>,
}

impl FrameWindowEndAttempts {
    fn stage(&mut self, attempt: Option<neovm_core::window::WindowEndAttempt>) {
        if let Some(attempt) = attempt {
            self.pending.push(attempt);
        }
    }

    fn reject_all(&mut self, evaluator: &mut neovm_core::emacs_core::Context) {
        for attempt in self.pending.drain(..).rev() {
            evaluator.reject_redisplay_window_end_attempt(attempt);
        }
    }

    fn accept_all(&mut self) {
        for attempt in self.pending.drain(..) {
            attempt.accept();
        }
    }
}

/// Owner and physical inputs of one completed body, retained only until this
/// frame attempt has crossed every sibling's Lisp callback boundary.
struct CompletedBodyIdentity {
    source_buffer: neovm_core::buffer::BufferId,
    inputs: neovm_core::window::WindowLayoutAttemptFreshness,
}

/// Callback acknowledgements and producer artifacts of one logical frame attempt.
/// Chrome/minibuffer retries must not replay its acknowledged Lisp callbacks.
#[derive(Default)]
struct RedisplayLispLedger {
    rows_fontification: rows_fontification::RowsFontificationDemand,
    acknowledged_scroll_hooks: rustc_hash::FxHashSet<WindowScrollHookSite>,
    exact_hook_resumes: rustc_hash::FxHashMap<neovm_core::window::WindowId, ResolvedWindowStart>,
    mini_eob_scroll: mini_eob_scroll::MiniEobScrollLedger,
    /// `when` answers evaluated after a walk, carried to its one replay.
    display_when: crate::display_when::DisplayWhenReplayLedger,
    /// Original authority selected with a historical/prepared row plan.
    replay_sources: rustc_hash::FxHashMap<
        DisplayWindowId,
        crate::cursor_source_dependencies::CursorSourceDependencies,
    >,
    /// Cleared on physical frame retry; completed siblings retain their owner
    /// identities until final whole-frame admission, independently of source freshness.
    completed_body_inputs: rustc_hash::FxHashMap<DisplayWindowId, CompletedBodyIdentity>,
    /// Attempt-wide source-only retry request: the first window that requested
    /// a source-only retry (for diagnostics) paired with a combined fingerprint
    /// folding every requesting window's `(window_id, visible_unfontified_spans)`
    /// in this attempt. Progress on any sibling changes the combined fingerprint
    /// so a repeating declining hook on an earlier sibling cannot truncate a
    /// later sibling that is still converging.
    source_only_retry: Option<(DisplayWindowId, u64)>,
    /// Original source observations commit only with the accepted matrices.
    cursor_sources: rustc_hash::FxHashMap<
        DisplayWindowId,
        crate::cursor_source_dependencies::CursorSourceDependencies,
    >,
    /// Most recent non-flow chrome outputs evaluated for each `(window, kind)`
    /// during this frame or synchronous query's retry attempts. Each entry
    /// owns its `OwnedRoots` lease directly for this ledger's lifetime,
    /// independent of any nested `ScratchGcRootScope`.
    captured_chrome_outputs: crate::display_status_line::CapturedChromeOutputs,
    /// Number of post-prepass freshness rechecks executed during this frame.
    prepass_freshness_rechecks: usize,
    /// Pending image load tokens already handed to `Context::image_host_resolve_sync`
    /// in an earlier pass of this frame or synchronous layout query.
    attempted_sync_images: rustc_hash::FxHashSet<neomacs_display_protocol::ImageLoadToken>,
    /// Redisplay and snapshot passes that already waited for a cold image.
    /// The synchronous-query loop keeps its own pass counter.
    sync_image_resolve_passes: u8,
    /// One wait budget for the WHOLE frame attempt, across every resolve pass;
    /// `None` until the first cold image asks for it. A per-pass budget let a
    /// frame multiply the deadline by `MAX_SYNC_IMAGE_RESOLVE_PASSES`.
    sync_image_frame_budget: Option<std::time::Duration>,
    /// Pending image load tokens whose `Context::image_host_resolve_sync` call
    /// returned a terminal decoded/failed layout geometry (`Ready` or `LoadFailed`).
    /// `AsyncImageCatalog` keeps decoded-but-not-yet-uploaded images as `Pending`
    /// with their true layout extent, so only tokens NOT in this set carry a
    /// placeholder extent that must inhibit `query_cache` admission.
    resolved_sync_images: rustc_hash::FxHashSet<neomacs_display_protocol::ImageLoadToken>,
    /// Loads that cannot be sized on this frame. A published chrome height
    /// may include them only because the receipt names the placeholder.
    unsizable_sync_images:
        rustc_hash::FxHashMap<neomacs_display_protocol::ImageLoadToken, UnsizableImage>,
    /// Whether this frame or synchronous query still has an image-resolve
    /// retry left. A walk that records an unattempted `Pending` image is
    /// discarded and retried after host resolution while `RetryAllowed`.
    sync_image_resolve_pass: ResolvePass,
}

/// A rejected body-source projection cannot retain its speculative end.
fn reject_changed_cursor_sources(
    evaluator: &mut neovm_core::emacs_core::Context,
    window_end_attempt: &mut Option<neovm_core::window::WindowEndAttempt>,
    changed: bool,
) -> bool {
    if changed && let Some(attempt) = window_end_attempt.take() {
        evaluator.reject_redisplay_window_end_attempt(attempt);
    }
    changed
}

impl RedisplayLispLedger {
    /// Whether every queued load is decoded or carries a typed receipt.
    ///
    /// This is the ONE settled-queue predicate: `SizedChromeMetrics::publish`
    /// and [`Self::query_pass_will_retry_for_pending_images`] both derive from
    /// it, so the gate that skips the post-walk passes and the gate that
    /// admits the height cannot disagree.
    fn pending_image_settlement(
        &self,
        pending: &crate::types::PendingSyncImageQueue,
    ) -> PendingImageSettlement {
        let all_settled = pending.load_tokens().into_iter().all(|load| {
            self.resolved_sync_images.contains(&load)
                || self.unsizable_sync_images.contains_key(&load)
        });
        if all_settled {
            PendingImageSettlement::Settled
        } else {
            PendingImageSettlement::Unsettled
        }
    }

    fn query_pass_will_retry_for_pending_images(
        &self,
        pending: &crate::types::PendingSyncImageQueue,
    ) -> bool {
        matches!(
            (
                self.sync_image_resolve_pass,
                self.pending_image_settlement(pending)
            ),
            (ResolvePass::RetryAllowed, PendingImageSettlement::Unsettled)
        )
    }

    fn publication_for_site(
        &self,
        publication: WindowPositionPublication,
        site: WindowScrollHookSite,
    ) -> WindowPositionPublication {
        if matches!(publication, WindowPositionPublication::Redisplay)
            && self.acknowledged_scroll_hooks.contains(&site)
        {
            WindowPositionPublication::RedisplayResumedScrollHook
        } else {
            publication
        }
    }

    fn acknowledge_scroll_hook(&mut self, effect: &LayoutEffect) {
        let site = effect.scroll_hook_site();
        self.acknowledged_scroll_hooks.insert(site);
        self.mini_eob_scroll.acknowledge(site);
    }

    /// GNU resumes the same callback site from the start after Lisp has had a
    /// chance to rewrite `w->start`; that immediate continuation is not a new
    /// scroll decision. Record the reread start as part of the acknowledgement
    /// while leaving later visibility/recenter decisions distinct.
    fn acknowledge_hook_resume(
        &mut self,
        window_id: neovm_core::window::WindowId,
        window_start: ResolvedWindowStart,
    ) {
        self.acknowledged_scroll_hooks
            .insert(WindowScrollHookSite::new(window_id, window_start));
        self.exact_hook_resumes.insert(window_id, window_start);
    }

    /// Capture GNU's immediate post-hook `w->start` reread by live identity.
    ///
    /// This must happen before reacting to a topology mutation: the old tree
    /// path is already stale, but the hook target may still be live in the new
    /// tree and its explicitly chosen start remains authoritative for the
    /// resumed redisplay.
    fn acknowledge_live_hook_resume(
        &mut self,
        evaluator: &neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
        window_id: neovm_core::window::WindowId,
    ) {
        let Some(window_start) = evaluator
            .frame_manager()
            .get(frame_id)
            .and_then(|frame| frame.find_window(window_id))
            .and_then(neovm_core::window::Window::window_start)
        else {
            return;
        };
        self.acknowledge_hook_resume(
            window_id,
            ResolvedWindowStart::from_layout_charpos(crate::coords::lisp_char_pos_to_layout_i64(
                window_start,
            )),
        );
        tracing::debug!(
            window = window_id.0,
            post_hook_start = window_start.as_i64(),
            "captured post-scroll-hook window start"
        );
    }

    fn exact_hook_resume(
        &mut self,
        window_id: neovm_core::window::WindowId,
        live_window_start: ResolvedWindowStart,
    ) -> Option<ResolvedWindowStart> {
        let resume = self.exact_hook_resumes.get(&window_id).copied()?;
        tracing::debug!(
            window = window_id.0,
            live_start = live_window_start.get(),
            resume_start = resume.get(),
            "checking exact scroll-hook continuation"
        );
        if resume == live_window_start {
            Some(resume)
        } else {
            // Lisp after the hook (fontification, body display properties, or
            // chrome) installed a newer canonical start. The continuation is
            // valid only for the exact start reread immediately after its
            // callback; it must never overwrite later Lisp state on a retry.
            self.exact_hook_resumes.remove(&window_id);
            None
        }
    }

    fn finish_hook_resume(&mut self, window_id: neovm_core::window::WindowId) {
        self.exact_hook_resumes.remove(&window_id);
    }
}

impl IncrementalWindowPlan {
    fn retained_face_generation(&self) -> Option<FrameFaceGeneration> {
        self.gnu_skip
            .as_ref()
            .map(|skip| skip.face_generation)
            .or_else(|| {
                self.cursor_only
                    .as_ref()
                    .map(|replay| replay.face_generation)
            })
            .or_else(|| self.scroll.as_ref().map(|replay| replay.face_generation))
            .or_else(|| {
                self.scroll_continuation_faces
                    .as_ref()
                    .map(|(generation, _)| *generation)
            })
    }

    #[inline]
    fn extend_retained_face_ids(&self, ids: &mut std::collections::BTreeSet<FaceId>) {
        if let Some(skip) = &self.gnu_skip {
            skip.extend_retained_face_ids(ids);
        } else if let Some(replay) = &self.cursor_only {
            replay.extend_retained_face_ids(ids);
        } else if let Some(replay) = &self.scroll {
            replay.extend_retained_face_ids(ids);
        } else if let Some((_, rows)) = &self.scroll_continuation_faces {
            crate::incremental_layout::extend_rows_face_ids(rows, ids);
        }
    }

    fn retained_face_ids(&self) -> Vec<FaceId> {
        self.gnu_skip
            .as_ref()
            .map(crate::incremental_layout::GnuNoRedisplaySkip::retained_face_ids)
            .or_else(|| {
                self.cursor_only
                    .as_ref()
                    .map(CursorOnlyReplay::retained_face_ids)
            })
            .or_else(|| self.scroll.as_ref().map(ScrollReplay::retained_face_ids))
            .or_else(|| {
                self.scroll_continuation_faces
                    .as_ref()
                    .map(|(_, rows)| crate::incremental_layout::candidate_face_ids(rows))
            })
            .unwrap_or_default()
    }

    fn disable_reuse(&mut self) {
        self.prepared_faces = None;
        self.gnu_skip = None;
        self.cursor_only = None;
        self.scroll = None;
        self.is_edit = false;
        self.retry_admitted_faces = None;
        self.scroll_continuation_faces = None;
    }
}

/// The current-frame facts a chrome reuse decision compares against.
fn chrome_reuse_context(
    frame_id: neovm_core::window::FrameId,
    params: &WindowParams,
    evaluator: &neovm_core::emacs_core::Context,
    prev: &RetainedWindowMatrix,
) -> crate::incremental_layout::ChromeReuseContext {
    let buffer_id = neovm_core::buffer::BufferId(params.buffer_id);
    let window_id = neovm_core::window::WindowId(params.window_id as u64);
    // GNU `redisplay_window` (`src/xdisp.c:20479-20496`) includes
    // `buffer->prevent_redisplay_optimizations_p` (raised by
    // `set-buffer-redisplay`, `xdisp.c:929`) and `update_mode_lines`
    // (promoted from `windows_or_buffers_changed` at `xdisp.c:17565-17570`)
    // in per-window mode-line updates, without dirtying frame-level
    // tool-bar/menu-bar caches.
    let prevent_optimizations = prev.gnu_accuracy.as_ref().is_some_and(|accuracy| {
        accuracy.redisplay_optimizations
            != evaluator.prevent_redisplay_optimizations_revision(buffer_id)
    });
    let gnu_mode_line_due = evaluator.gnu_window_needs_mode_line_update(frame_id, window_id);
    crate::incremental_layout::ChromeReuseContext {
        chrome_dirty: prevent_optimizations
            || gnu_mode_line_due
            || evaluator.chrome_dirty().is_dirty(window_id),
        buffer_modified: evaluator
            .buffer_manager()
            .get(buffer_id)
            .is_some_and(|buffer| buffer.is_modified()),
    }
}

/// How a `CursorOnlyReplay` attempt handles the pre-walk `display (when ...)`
/// scan and preserves the window's settled [`crate::display_when::DisplayWhenRecord`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplayWhenPrewalkReuse {
    /// Run the normal pre-walk `display (when ...)` scan and evaluation.
    None,
    /// Previous accepted frame proved `DisplayWhenRecord::NoSites` and neither
    /// text properties, overlays, buffer bounds, window start, nor display vars
    /// changed; skip scanning and preserve `DisplayWhenRecord::NoSites`.
    NoSitesUnchanged,
    /// Previous accepted frame evaluated `DisplayWhenRecord::Known` sites and
    /// GNU `try_cursor_movement` reuse holds; skip evaluation and preserve
    /// `DisplayWhenRecord::Known`.
    KnownSitesReused,
}

/// Phase-A reuse strategy selected for a non-minibuffer window.
enum WindowReuseChoice {
    /// GNU `needs_no_redisplay(w)` (`src/xdisp.c:20479-20480`): preserve the
    /// prior matrix and chrome verbatim without evaluating body, chrome, or
    /// `display (when ...)` Lisp.
    GnuNoRedisplaySkip(crate::incremental_layout::GnuNoRedisplaySkip),
    /// Reuse the retained body matrix (and chrome when clean) while keeping
    /// `layout_freshness` current for auxiliary scroll coverage.
    CursorOnly(CursorOnlyReplay),
    /// Fall through to prepared-viewport / scroll / edit / full-walk planning.
    Walk,
}

/// One frame's retained layout state, parked while another frame is laid out.
///
/// Matrices, chrome metrics, and certified semantic scroll rows travel together
/// because they belong to the same accepted frame. Parking all three preserves
/// renewal-only publications when redisplay switches from one frame to another.
#[derive(Default)]
struct RetainedFrameState {
    matrices: rustc_hash::FxHashMap<DisplayWindowId, RetainedWindowMatrix>,
    chrome_metrics: AcceptedWindowChromeMetrics,
    scroll_preview_coverage: scroll_preview::ScrollPreviewCoverage,
    auxiliary_base: Option<auxiliary_coverage::AuxiliaryCoverageBase>,
    composition_advances: rustc_hash::FxHashMap<DisplayWindowId, RetainedCompositionAdvances>,
}

/// Shaped automatic-composition widths retained for one window.
///
/// GNU's display reuses a matrix row without re-shaping its compositions; the
/// equivalent here is to keep each resolved span's `composition_gstring_width`
/// while the inputs that decide it are unchanged.  The advances map is rebuilt
/// for the spans of one layout, so it stays bounded by the snapshot's captured
/// span list.
struct RetainedCompositionAdvances {
    buffer_id: neovm_core::buffer::BufferId,
    buffer_modiff: i64,
    overlay_modified_tick: i64,
    face_change_count: u64,
    display_vars: neovm_core::window::DisplayVarFingerprint,
    window_display_table: neovm_core::window::DisplayVarFingerprint,
    body_redisplay: neovm_core::window::BodyRedisplayRevision,
    fontset_generation: u64,
    window_parameters_generation: u64,
    function_epoch: u64,
    char_width_bits: u32,
    advances:
        rustc_hash::FxHashMap<(usize, usize), crate::neovm_bridge::AutomaticCompositionResolution>,
}

impl RetainedCompositionAdvances {
    /// Whether these advances still describe the same composition inputs.
    ///
    /// This is deliberately the logical-input subset of
    /// [`neovm_core::window::WindowDisplaySnapshotFreshness`], not the whole
    /// token: the cache mirrors GNU's matrix-row reuse, which legitimately
    /// survives point, vscroll and repaint-only (`redisplay_generation`)
    /// moves, so comparing the full token would defeat the cache on every
    /// cursor move.  The fields below are the ones that decide the shaped
    /// width:
    ///
    /// - text/property changes move `buffer_modiff`;
    /// - overlay changes move `overlay_modified_tick`;
    /// - face definitions and fontsets move their generations;
    /// - a per-window face parameter moves the window parameter generation,
    ///   and `char_width_bits` catches a window font-size change that only
    ///   the layout parameters record;
    /// - `display_vars` is the per-buffer fail-closed structural fingerprint
    ///   of body-affecting display variables — catching both `face-remap-add-relative`
    ///   and in-place `setcar`/`setcdr` on `face-remapping-alist`, without
    ///   evicting unrelated windows' shaped compositions;
    /// - `body_redisplay` moves on `force-window-update`, which must re-derive
    ///   the body even when no buffer/face/font tick moved
    ///   (src/window.c:4492);
    /// - `function_epoch` moves whenever a symbol's function cell changes
    ///   (`fset`/`defun`/`advice-add`), so redefining a named
    ///   `auto-composition-function` invalidates retained acceptances and
    ///   rejections.
    #[allow(clippy::too_many_arguments)]
    fn is_current_for(
        &self,
        buffer_id: neovm_core::buffer::BufferId,
        buffer_modiff: i64,
        overlay_modified_tick: i64,
        face_change_count: u64,
        display_vars: neovm_core::window::DisplayVarFingerprint,
        window_display_table: neovm_core::window::DisplayVarFingerprint,
        body_redisplay: neovm_core::window::BodyRedisplayRevision,
        fontset_generation: u64,
        window_parameters_generation: u64,
        function_epoch: u64,
        char_width_bits: u32,
    ) -> bool {
        self.buffer_id == buffer_id
            && self.buffer_modiff == buffer_modiff
            && self.overlay_modified_tick == overlay_modified_tick
            && self.face_change_count == face_change_count
            && self.display_vars == display_vars
            && self.window_display_table == window_display_table
            && self.body_redisplay == body_redisplay
            && self.fontset_generation == fontset_generation
            && self.window_parameters_generation == window_parameters_generation
            && self.function_epoch == function_epoch
            && self.char_width_bits == char_width_bits
    }
}

/// The advances one layout publishes for its window.
///
/// Every span the current snapshot captured keeps this layout's resolved
/// width, or the validated previous layout's width for spans this pass did not
/// resolve (a replay frame's narrow band must not erase the widths a
/// full-screen pass resolved).  Resolutions for spans the snapshot no longer
/// has are dropped, so the map stays bounded by the snapshot.
fn retained_composition_advances_for_spans(
    spans: impl Iterator<Item = (usize, usize)>,
    resolved: &rustc_hash::FxHashMap<
        (usize, usize),
        crate::neovm_bridge::AutomaticCompositionResolution,
    >,
    seeded: &rustc_hash::FxHashMap<
        (usize, usize),
        crate::neovm_bridge::AutomaticCompositionResolution,
    >,
) -> rustc_hash::FxHashMap<(usize, usize), crate::neovm_bridge::AutomaticCompositionResolution> {
    let mut retained = rustc_hash::FxHashMap::default();
    for (&span, &outcome) in resolved {
        retained.insert(span, outcome);
    }
    for (start, end) in spans {
        if retained.contains_key(&(start, end)) {
            continue;
        }
        if let Some(&outcome) = seeded.get(&(start, end)) {
            retained.insert((start, end), outcome);
        }
    }
    retained
}

const MAX_TRANSIENT_QUERY_RETAINED_COMPOSITION_ADVANCES: usize = 4096;
const TRANSIENT_QUERY_EVICT_TARGET: usize =
    MAX_TRANSIENT_QUERY_RETAINED_COMPOSITION_ADVANCES * 3 / 4;

fn evict_farthest_composition_advances(
    retained: &mut rustc_hash::FxHashMap<
        (usize, usize),
        crate::neovm_bridge::AutomaticCompositionResolution,
    >,
    viewport_anchor: usize,
    target_len: usize,
) {
    if retained.len() <= target_len {
        return;
    }
    let mut by_distance: Vec<((usize, usize), usize)> = retained
        .keys()
        .map(|&span| (span, span.0.abs_diff(viewport_anchor)))
        .collect();
    let keep = target_len.min(by_distance.len());
    by_distance.select_nth_unstable_by_key(keep, |&(_, dist)| dist);
    for &(span, _) in &by_distance[keep..] {
        retained.remove(&span);
    }
}

/// Merge newly resolved automatic-composition outcomes from a transient
/// synchronous query (`vertical-motion`, `window-end`, `posn-at-point`, etc.)
/// into the displayed viewport's already-validated map in place without
/// cloning or evicting cached viewport spans. When at capacity, evicts the
/// entries farthest from `viewport_anchor` down to `TRANSIENT_QUERY_EVICT_TARGET`
/// so later query spans are never starved.
fn merge_query_composition_advances_in_place(
    retained: &mut rustc_hash::FxHashMap<
        (usize, usize),
        crate::neovm_bridge::AutomaticCompositionResolution,
    >,
    resolved: &rustc_hash::FxHashMap<
        (usize, usize),
        crate::neovm_bridge::AutomaticCompositionResolution,
    >,
    viewport_anchor: usize,
) {
    for (&span, &outcome) in resolved {
        if retained.len() >= MAX_TRANSIENT_QUERY_RETAINED_COMPOSITION_ADVANCES
            && !retained.contains_key(&span)
        {
            evict_farthest_composition_advances(
                retained,
                viewport_anchor,
                TRANSIENT_QUERY_EVICT_TARGET,
            );
        }
        retained.insert(span, outcome);
    }
}

/// Drop parked advances for windows the accepted frame no longer has.
///
/// The per-window caches are inserted while a layout attempt runs, so an
/// attempt that retried, or a frame switch that removed a window, can leave an
/// entry behind.  The accepted break owns this cleanup.
fn prune_retained_composition_advances(
    caches: &mut rustc_hash::FxHashMap<DisplayWindowId, RetainedCompositionAdvances>,
    accepted: impl Fn(&DisplayWindowId) -> bool,
) {
    caches.retain(|window, _| accepted(window));
}

/// An upper bound on the characters a window can display, as
/// `(first_char, budget)`.
///
/// Deliberately generous. The automatic-composition scan may look at MORE
/// text than a window shows with no consequence beyond time, but looking at
/// less drops a composition, which is a wrong glyph. `window_start` is in
/// 0-based char coordinates (`WindowParams::window_start`), and the budget is
/// four screenfuls of cells so that soft-wrapped lines, a scroll that lands
/// past the start, and narrow glyphs all stay inside it -- while still being
/// proportional to the WINDOW rather than to the buffer, which is the entire
/// point.
fn visible_char_bound(params: &WindowParams) -> (usize, usize) {
    let cols = (params.text_bounds.width / params.char_width.max(1.0)).ceil() as usize;
    let rows = params.source_interpretation_rows();
    let screenful = rows.saturating_mul(cols).max(1);
    let first = params.window_start.max(0) as usize;
    (
        first.saturating_sub(screenful),
        screenful.saturating_mul(4).max(8192),
    )
}

/// The span-start range of automatic compositions the row walk painted but
/// the visible-range resolver did not cover, or `None` when the resolved
/// range is sufficient.
///
/// `starts` are the snapshot's captured automatic-composition span starts in
/// ascending order; the walk paints elements from `walk_start` up to (not
/// including) `walk_end`, so a start in that half-open interval could have
/// been painted and must lie in `resolve`.  Starts before `walk_start` are
/// never painted by this walk (the snapshot's scan is deliberately wider than
/// the window) and must not trigger a retry.  The returned range is the union
/// of the missed starts, used to widen the resolver on the retry
/// (`LeafLayoutAttempt::AutomaticCompositionUnresolved`).  This is the
/// coverage proof behind "never measure the raw text as a fallback for a
/// painted composition" (N-orphan A3).
pub(crate) fn uncovered_automatic_composition_span_range(
    starts: impl Iterator<Item = usize>,
    walk_start: usize,
    walk_end: usize,
    resolve: &std::ops::Range<usize>,
) -> Option<std::ops::Range<usize>> {
    let mut missed: Option<std::ops::Range<usize>> = None;
    for start in starts {
        if start < walk_start
            || start >= walk_end
            || (start >= resolve.start && start < resolve.end)
        {
            continue;
        }
        missed = Some(match missed {
            None => start..start.saturating_add(1),
            Some(range) => range.start.min(start)..range.end.max(start.saturating_add(1)),
        });
    }
    missed
}

fn admit_retained_frame_faces(
    plans: &mut [IncrementalWindowPlan],
    face_attempt: &mut FrameFaceAttempt,
    committed_arena: &FrameFaceArena,
) -> Result<(), FrameFaceReuseError> {
    let current_generation = committed_arena.generation();
    let gather_directly = retained_face_gather::enabled();
    let mut face_ids = std::collections::BTreeSet::new();
    for plan in plans.iter_mut() {
        if let Some(source) = &plan.prepared_faces {
            face_attempt.admit_prepared(
                plan.retained_face_ids()
                    .into_iter()
                    .filter(|id| *id != FaceId::new(0)),
                source,
                committed_arena,
            )?;
            continue;
        }
        let Some(retained_generation) = plan.retained_face_generation() else {
            continue;
        };
        if retained_generation != current_generation {
            return Err(FrameFaceReuseError::StaleGeneration {
                retained: retained_generation,
                current: current_generation,
            });
        }
        if plan.is_edit && plan.prepared_faces.is_none() {
            // Keep the sorted union of edit replay and continuation faces:
            // a retry may only reuse identities admitted in Phase A.
            let mut admitted = std::collections::BTreeSet::new();
            plan.extend_retained_face_ids(&mut admitted);
            if let Some((_, rows)) = &plan.scroll_continuation_faces {
                crate::incremental_layout::extend_rows_face_ids(rows, &mut admitted);
            }
            face_ids.extend(admitted.iter().copied());
            plan.retry_admitted_faces = Some(admitted.into_iter().collect());
        } else if gather_directly {
            plan.extend_retained_face_ids(&mut face_ids);
        } else {
            face_ids.extend(
                plan.retained_face_ids()
                    .into_iter()
                    .filter(|face_id| *face_id != FaceId::new(0)),
            );
        }
    }
    face_attempt.admit_retained(current_generation, face_ids, committed_arena)
}

impl Default for LayoutEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl LayoutEngine {
    /// Open FRAME's font scope ([`FrameFontScope`]).  An unknown frame
    /// changes nothing; the per-frame entry point reports it.
    fn frame_font_scope(
        &mut self,
        evaluator: &neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
    ) -> FrameFontScope<'_> {
        let transition = match evaluator
            .frame_manager()
            .get(frame_id)
            .map(DisplayRowMeasurementMode::of_frame)
        {
            Some(access) => self.fonts.enter(access),
            None => SlotTransition::Unchanged,
        };
        FrameFontScope {
            engine: self,
            transition,
        }
    }

    /// The process's font service, for configuration and font queries that
    /// do not lay out a frame.
    pub fn font_metrics_service(&self) -> Option<&FontMetricsService> {
        self.fonts.owned()
    }

    pub fn font_metrics_service_mut(&mut self) -> Option<&mut FontMetricsService> {
        self.fonts.owned_mut()
    }

    /// The fonts layout currently sees, for tests that drive row rendering
    /// below the frame entry points.
    #[cfg(test)]
    pub(crate) fn test_frame_fonts(&mut self) -> crate::font::frame_fonts::FrameFonts<'_> {
        self.fonts.frame_fonts()
    }

    /// Install SERVICE as this engine's font service (tests and tools that
    /// build their own catalog).
    pub fn install_font_metrics(&mut self, service: FontMetricsService) {
        self.query_cache.clear();
        self.invalidate_prepared_gui_fonts();
        self.fonts.install(service);
    }

    fn invalidate_prepared_gui_fonts(&mut self) {
        self.cached_prepared_gui_fonts = None;
        self.prepared_gui_fonts_epoch = self.prepared_gui_fonts_epoch.wrapping_add(1);
    }

    /// Re-stamp a `park_slot` created for the new `frame_face_epoch` and
    /// re-pin `face_composed_sources` after retiring the previous epoch's
    /// `frame_face_arenas` entry via `invalidate_for_font_selection_change`.
    fn adopt_prepared_gui_fonts_epoch_after_arena_rollover(
        &mut self,
        face_resolver: &mut super::neovm_bridge::FaceResolver,
        park_slot: &mut Option<PreparedGuiFrameFontsParkSlot>,
    ) {
        self.bind_face_composed_sources(face_resolver);
        if let Some(slot) = park_slot.as_mut() {
            slot.engine_epoch = self.prepared_gui_fonts_epoch;
        }
    }

    fn park_prepared_gui_fonts(
        &mut self,
        resolver: super::neovm_bridge::FaceResolver,
        park_slot: Option<PreparedGuiFrameFontsParkSlot>,
    ) {
        let Some(slot) = park_slot else {
            return;
        };
        if slot.engine_epoch != self.prepared_gui_fonts_epoch
            || !resolver.is_parkable_gui_resolver()
        {
            return;
        }
        resolver.reset_transient_window_state();
        self.cached_prepared_gui_fonts = Some(ParkedGuiFrameFonts {
            key: slot.key,
            resolver,
            default_geometry: slot.default_geometry,
        });
    }

    fn committed_gui_distant_cache(
        &self,
        frame_id: neovm_core::window::FrameId,
        face_epoch: crate::frame_face_arena::FaceEpoch,
    ) -> std::sync::Arc<crate::neovm_bridge::GuiDistantPaintCache> {
        self.frame_face_arenas
            .get(&frame_id)
            .filter(|arena| arena.face_epoch() == face_epoch)
            .map(crate::frame_face_arena::FrameFaceArena::gui_distant_cache)
            .unwrap_or_default()
    }

    /// The live face definitions for a resolver that stays in use while
    /// redisplay runs Lisp.
    fn rooted_face_definitions(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
    ) -> super::neovm_bridge::FaceDefinitions {
        let rooted = match self.rooted_face_table.take() {
            Some(rooted) if rooted.same_snapshot(evaluator.face_table()) => rooted,
            _ => super::neovm_bridge::RootedFaceTable::of_live_table(evaluator, frame_id)
                .expect("layout runs on the thread whose heap holds the evaluator's faces"),
        };
        self.rooted_face_table = Some(rooted.clone());
        super::neovm_bridge::FaceDefinitions::Rooted(rooted)
    }

    /// Attach the previous transaction's composed-source cache to this
    /// transaction's resolver when the face table snapshot still matches, and
    /// re-pin the result for the next transaction.
    fn bind_face_composed_sources(
        &mut self,
        face_resolver: &mut super::neovm_bridge::FaceResolver,
    ) {
        if let Some(pin) = self.face_composed_sources.take() {
            pin.apply_to(face_resolver);
        }
        self.face_composed_sources = Some(face_resolver.composed_source_pin());
    }

    /// Bind the resolver's terminal realization, adopting the previous
    /// transaction's realized faces when their stamp and snapshot still hold,
    /// and re-pinning the result for the next transaction.
    fn prepare_face_resolver_tty(
        &mut self,
        face_resolver: &mut super::neovm_bridge::FaceResolver,
        frame_id: neovm_core::window::FrameId,
        evaluator: &mut neovm_core::emacs_core::Context,
    ) {
        let previous = self.face_tty_realization.take();
        face_resolver.prepare_tty_realization(frame_id, evaluator, previous);
        self.face_tty_realization = face_resolver.tty_realization_pin();
    }

    /// Invalidate every retained value whose geometry or identity was derived
    /// from old font-selection inputs. This is deliberately one exhaustive
    /// owner rather than a list of clears spread across redisplay fast paths.
    fn invalidate_for_font_selection_change(&mut self) {
        self.query_cache.clear();
        self.frame_visual_histories = FrameVisualHistories::default();
        self.frame_face_arenas.clear();
        self.face_composed_sources = None;
        self.face_tty_realization = None;
        self.invalidate_prepared_gui_fonts();
        self.retained_window_matrices.clear();
        self.retained_composition_advances.clear();
        self.prepared_viewports = PreparedViewports::default();
        self.scroll_coverage.cancel();
        self.retained_window_chrome_metrics.clear();
        self.last_frame_display_state = None;
        self.retained_frame_body_fonts = None;
        self.cached_gui_menu_bar = None;
        self.cached_gui_compact_bar = None;
        self.scroll_preview_coverage.clear();
        self.auxiliary_base = None;
        for retained in self.retained_by_frame.values_mut() {
            retained.scroll_preview_coverage.clear();
            retained.auxiliary_base = None;
        }
        self.reset_frame_attempt_state();
    }

    /// Discard every value owned by one speculative frame-layout attempt.
    ///
    /// A retry must not inherit output or fast-path classifications from the
    /// rejected attempt. Retained matrices and accepted chrome metrics live
    /// outside this boundary and are updated only after sealing.
    fn reset_frame_attempt_state(&mut self) {
        self.frame_output.reset();
        self.pending_tab_bar_pointer = None;
        self.window_snapshots.clear();
        self.query_translation_proof =
            crate::buffer_source::render_attempt::QueryTranslationProof::Inexact;
        self.mini_preparation_height = None;
        self.verbatim_body_replays.clear();
        self.gnu_skipped_window_ids.clear();
        self.prepared_window_ids.clear();
        self.scroll_window_ids.clear();
        self.edit_window_ids.clear();
    }

    fn decide_frame_relayout(
        &mut self,
        coordinator: &mut FrameLayoutCoordinator,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
        purpose: LayoutPurpose,
        attempt_mode: FrameAttemptMode,
        window_end_attempts: &mut FrameWindowEndAttempts,
        presentation_id: u64,
        request: FrameRelayoutRequest,
    ) -> RelayoutDecision {
        if evaluator.has_mode_line_display_flow() || evaluator.redisplay_hook_flow_pending() {
            window_end_attempts.reject_all(evaluator);
            evaluator.retire_interaction_presentation(presentation_id);
            self.last_frame_display_state = None;
            self.reset_frame_attempt_state();
            return RelayoutDecision::Abort {
                settle_no_safe: false,
            };
        }
        if evaluator.frame_manager().get(frame_id).is_none() {
            window_end_attempts.reject_all(evaluator);
            evaluator.retire_interaction_presentation(presentation_id);
            self.last_frame_display_state = None;
            self.reset_frame_attempt_state();
            return RelayoutDecision::Abort {
                settle_no_safe: purpose == LayoutPurpose::Redisplay,
            };
        }
        match attempt_mode {
            FrameAttemptMode::Converging => match coordinator.request_retry(request) {
                Ok(()) => RelayoutDecision::Retry,
                Err(error) => {
                    if matches!(
                        purpose,
                        LayoutPurpose::Redisplay | LayoutPurpose::SynchronousQuery { .. }
                    ) {
                        tracing::warn!(
                            presentation = presentation_id,
                            ?purpose,
                            ?error,
                            "layout retry budget exhausted; publishing callback-inhibited exhaustion snapshot"
                        );
                        RelayoutDecision::EnterExhaustionSnapshot
                    } else {
                        tracing::error!(
                            presentation = presentation_id,
                            ?error,
                            "rejecting frame whose layout failed to converge"
                        );
                        window_end_attempts.reject_all(evaluator);
                        evaluator.retire_interaction_presentation(presentation_id);
                        RelayoutDecision::Abort {
                            settle_no_safe: false,
                        }
                    }
                }
            },
            FrameAttemptMode::ExhaustionSnapshot => {
                tracing::error!(
                    presentation = presentation_id,
                    ?request,
                    "rejecting frame after callback-inhibited exhaustion snapshot could not complete"
                );
                window_end_attempts.reject_all(evaluator);
                evaluator.retire_interaction_presentation(presentation_id);
                self.last_frame_display_state = None;
                self.reset_frame_attempt_state();
                RelayoutDecision::Abort {
                    settle_no_safe: purpose == LayoutPurpose::Redisplay,
                }
            }
        }
    }

    /// Size every cold image once, after the frame's walks have returned.
    ///
    /// GNU `lookup_image` (`src/image.c`) loads a cache miss before
    /// `display_line` keeps the row, and `image_error` does not abort
    /// redisplay. The walk only records `Pending`. Any newly attempted batch
    /// forces one more walk so the gates that were skipped run before the
    /// row is kept. A non-quit host `Flow` is logged: parking it in
    /// `layout_flow` would make `frame_layout_attempt` drop the frame.
    fn resolve_pending_redisplay_images(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
        lisp_ledger: &mut RedisplayLispLedger,
        purpose: LayoutPurpose,
        attempt_mode: FrameAttemptMode,
    ) -> PendingImageDecodeRetry {
        if !matches!(purpose, LayoutPurpose::Redisplay | LayoutPurpose::Snapshot)
            || attempt_mode != FrameAttemptMode::Converging
            || lisp_ledger.sync_image_resolve_pass != ResolvePass::RetryAllowed
        {
            return PendingImageDecodeRetry::NotNeeded;
        }
        if !self
            .pending_sync_images
            .has_any_unattempted(&lisp_ledger.attempted_sync_images)
        {
            // This frame's redisplay has settled: retain only timed-out loads
            // that this frame's walks actually encountered (`attempted_sync_images`).
            // Loads that left the screen (or resolved to Ready) are pruned so
            // they do not inhibit fast replay forever, while loads that timed
            // out in an earlier pass of THIS frame remain remembered for the
            // next redisplay's zero-wait probe.
            if purpose == LayoutPurpose::Redisplay {
                if lisp_ledger.attempted_sync_images.is_empty() {
                    self.timed_out_image_loads.remove(&frame_id);
                } else if let Some(entry) = self.timed_out_image_loads.get_mut(&frame_id) {
                    entry.retain_loads(|load| lisp_ledger.attempted_sync_images.contains(load));
                    if entry.is_empty() {
                        self.timed_out_image_loads.remove(&frame_id);
                    }
                }
            }
            return PendingImageDecodeRetry::NotNeeded;
        }
        let batch: Vec<_> = self
            .pending_sync_images
            .take()
            .into_iter()
            .filter(|(load, _, _)| lisp_ledger.attempted_sync_images.insert(*load))
            .collect();
        if batch.is_empty() {
            return PendingImageDecodeRetry::NotNeeded;
        }
        // ONE budget for the whole frame attempt: it survives every resolve
        // pass of this ledger, so the pass cap cannot multiply the deadline.
        let mut frame_budget = lisp_ledger
            .sync_image_frame_budget
            .unwrap_or(SYNC_IMAGE_FRAME_DEADLINE);
        // Carry this frame's remembered timeouts across resolve passes and
        // redisplays. Seeding from the frame's existing memory ensures pass 2's
        // batch for load B never forgets pass 1's timed-out load A; each load
        // this batch genuinely answers is removed below (and re-inserted if it
        // times out again).
        let mut still_timed_out = self
            .timed_out_image_loads
            .remove(&frame_id)
            .unwrap_or_default();
        for (load, request, limit) in batch {
            let probe = if still_timed_out.contains_load(&load) {
                ImageWaitProbe::RetryAfterTimeout
            } else {
                ImageWaitProbe::Fresh
            };
            match self.wait_for_redisplay_image(
                evaluator,
                &request,
                limit,
                &mut frame_budget,
                probe,
            ) {
                RedisplayImageWait::Interrupt(flow) => {
                    still_timed_out.rebuild_image_ids();
                    if !still_timed_out.is_empty() {
                        self.timed_out_image_loads.insert(frame_id, still_timed_out);
                    }
                    evaluator.defer_redisplay_hook_flow(flow);
                    return PendingImageDecodeRetry::Abort;
                }
                RedisplayImageWait::Resolved(Ok(Some((resolution, diagnostics)))) => {
                    evaluator.log_image_diagnostics(diagnostics);
                    still_timed_out.remove_load(&load);
                    note_sync_image_resolution(lisp_ledger, &mut still_timed_out, load, resolution);
                }
                RedisplayImageWait::Resolved(Ok(None)) => {
                    still_timed_out.remove_load(&load);
                    lisp_ledger
                        .unsizable_sync_images
                        .insert(load, UnsizableImage::Unhosted);
                }
                RedisplayImageWait::Resolved(Err(flow)) => {
                    if redisplay_image_flow_is_quit(evaluator, &flow) {
                        still_timed_out.rebuild_image_ids();
                        if !still_timed_out.is_empty() {
                            self.timed_out_image_loads.insert(frame_id, still_timed_out);
                        }
                        evaluator.defer_redisplay_hook_flow(flow);
                        return PendingImageDecodeRetry::Abort;
                    }
                    tracing::warn!(
                        "image host fault during redisplay; keeping the placeholder extent"
                    );
                    still_timed_out.remove_load(&load);
                    lisp_ledger
                        .unsizable_sync_images
                        .insert(load, UnsizableImage::HostFault);
                }
            }
        }
        // Carry the remaining budget into this frame's next resolve pass.
        lisp_ledger.sync_image_frame_budget = Some(frame_budget);
        still_timed_out.rebuild_image_ids();
        if still_timed_out.is_empty() {
            self.timed_out_image_loads.remove(&frame_id);
        } else {
            self.timed_out_image_loads.insert(frame_id, still_timed_out);
        }
        lisp_ledger.sync_image_resolve_passes =
            lisp_ledger.sync_image_resolve_passes.saturating_add(1);
        PendingImageDecodeRetry::Retry {
            pass: lisp_ledger.sync_image_resolve_passes,
        }
    }

    /// Wait for one cold image, polling quit between short slices.
    ///
    /// A load that already missed the deadline is probed with a zero wait.
    /// The test override is one terminal answer, so a unit test does not
    /// spin for [`SYNC_IMAGE_FRAME_DEADLINE`].
    fn wait_for_redisplay_image(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        request: &neovm_core::emacs_core::image_catalog::ImageResolveRequest,
        limit: neomacs_display_protocol::ImageSizeLimit,
        frame_budget: &mut std::time::Duration,
        probe: ImageWaitProbe,
    ) -> RedisplayImageWait {
        #[cfg(test)]
        if self.sync_image_resolve_override.is_some() {
            let mut hook = self
                .sync_image_resolve_override
                .take()
                .expect("override checked above");
            let result = hook(evaluator, request);
            self.sync_image_resolve_override = Some(hook);
            return RedisplayImageWait::Resolved(
                result.map(|resolution| Some((resolution, Vec::new()))),
            );
        }
        if let Err(flow) = evaluator.maybe_quit() {
            return RedisplayImageWait::Interrupt(flow);
        }
        match probe {
            ImageWaitProbe::RetryAfterTimeout => {
                return RedisplayImageWait::Resolved(evaluator.image_host_resolve_sync_within(
                    request,
                    limit,
                    std::time::Duration::ZERO,
                ));
            }
            ImageWaitProbe::Fresh => {}
        }
        loop {
            let slice = std::cmp::min(*frame_budget, SYNC_IMAGE_QUIT_POLL);
            if slice.is_zero() {
                return RedisplayImageWait::Resolved(evaluator.image_host_resolve_sync_within(
                    request,
                    limit,
                    std::time::Duration::ZERO,
                ));
            }
            *frame_budget = frame_budget.saturating_sub(slice);
            match evaluator.image_host_resolve_sync_within(request, limit, slice) {
                Ok(Some((
                    neovm_core::emacs_core::image_catalog::ImageSyncResolution::TimedOut { .. },
                    _,
                ))) if !frame_budget.is_zero() => {
                    if let Err(flow) = evaluator.maybe_quit() {
                        return RedisplayImageWait::Interrupt(flow);
                    }
                }
                other => return RedisplayImageWait::Resolved(other),
            }
        }
    }

    /// Whether `window_id`'s retained rows still show a load whose decode
    /// timed out in this frame.
    ///
    /// Only such a window must lose its cursor-only/GNU-skip replay so the
    /// next walk looks the image up again; every other window keeps them.
    fn window_must_probe_timed_out_image(
        &self,
        frame_id: neovm_core::window::FrameId,
        window_id: DisplayWindowId,
    ) -> bool {
        let Some(timed_out) = self.timed_out_image_loads.get(&frame_id) else {
            return false;
        };
        if timed_out.is_empty() {
            return false;
        }
        self.retained_window_matrices
            .get(&window_id)
            .is_some_and(|retained| timed_out.contains_any_image_id(retained.image_ids()))
    }

    fn latest_output_window_info(&self, window_id: i64) -> Option<WindowInfo> {
        self.frame_output.latest_window_info(window_id)
    }

    fn output_window_automatic_mini_height_px(
        &self,
        params: &WindowParams,
        fallback_row_height: Px,
    ) -> Option<Px> {
        let height = if params.window_system {
            // Preserve legacy GUI sizing; the automatic-tail correction is TTY-only.
            self.frame_output
                .window_content_height_px(params.window_id, fallback_row_height.get())
        } else {
            self.frame_output
                .mini_measurement_height_px(params.window_id, fallback_row_height.get())
        };
        height.map(Px)
    }

    /// Keep inactive echo-area geometry renderer-visible without admitting it
    /// to the live minibuffer's retained display cache.
    ///
    /// GNU temporarily swaps w->contents while displaying the echo area and
    /// restores the live minibuffer afterward. The frame still needs the
    /// temporary geometry, but window-end/posn/vertical-motion must never
    /// mistake those rows for evidence about the minibuffer's real buffer.
    fn mark_inactive_echo_snapshot_geometry_only(
        snapshot: &mut Option<WindowPresentationSnapshot>,
        publication: WindowPositionPublication,
    ) {
        if publication == WindowPositionPublication::InactiveEchoArea
            && let Some(snapshot) = snapshot
        {
            snapshot.retain_as_geometry_only();
        }
    }

    fn finish_frame_output(
        &mut self,
        frame_id: neovm_core::window::FrameId,
        face_epoch: crate::frame_face_arena::FaceEpoch,
        frame_params: &FrameParams,
        table: crate::frame_face_arena::FrameFaceTableAttempt,
    ) -> Result<
        (
            neomacs_display_protocol::glyph_matrix::FrameDisplayState,
            crate::frame_face_arena::FrameFaceSeal,
            rustc_hash::FxHashMap<DisplayWindowId, u64>,
        ),
        crate::display_frame_output::FrameOutputFinishError,
    > {
        let (mut state, seal) = self.frame_output.finish(frame_params, table)?;
        let mut window_body_id_map = rustc_hash::FxHashMap::default();
        let mut window_bodies = Vec::new();
        for entry in &state.window_matrices {
            // Only cache multi-row text bodies (the retainable window set);
            // <=1-row windows such as the minibuffer are not retained in
            // `retained_window_matrices` and would mint a fresh ID each frame
            // while costing ~0 glyphs to scan on the non-cached pass.
            let text_row_count = entry
                .matrix
                .rows
                .iter()
                .filter(|row| {
                    row.enabled
                        && row.role == neomacs_display_protocol::frame_glyphs::GlyphRowRole::Text
                })
                .count();
            if text_row_count < 2 {
                continue;
            }
            let body_id = if self.verbatim_body_replays.contains_key(&entry.window_id)
                && let Some(prev) = self.retained_window_matrices.get(&entry.window_id)
                && prev.body_content_id != 0
            {
                prev.body_content_id
            } else {
                self.next_body_content_id = self.next_body_content_id.wrapping_add(1).max(1);
                self.next_body_content_id
            };
            window_body_id_map.insert(entry.window_id, body_id);
            window_bodies.push((entry.window_id, body_id));
        }
        window_bodies.sort_unstable_by_key(|(wid, _)| *wid);
        // Publish exact resolved font identities for every realized face so
        // the render thread rasterizes the same fonts layout measured with
        // (font realization / render boundary design, Phase 1).
        crate::font::metrics::realize_frame_fonts_with_body_cache(
            &mut state,
            self.fonts.frame_fonts(),
            frame_id,
            face_epoch,
            &window_bodies,
            &mut self.retained_frame_body_fonts,
        );
        Ok((state, seal, window_body_id_map))
    }

    #[allow(clippy::too_many_arguments)]
    fn render_window_output_decorations(
        &mut self,
        params: &WindowParams,
        frame_params: &FrameParams,
        window_geometry: crate::display_frame_output::WindowFrameGeometry,
        info: &WindowInfo,
        divider_paint: crate::window_layout::WindowDividerPaint,
        blank_faces: Option<&crate::display_face_policy::WindowBlankFaces>,
        face_resolver: &super::neovm_bridge::FaceResolver,
        face_attempt: &FrameFaceAttempt,
    ) {
        let mut decoration_face_ids = face_attempt.clone();
        let font_metrics = self.fonts.frame_fonts();
        self.frame_output.render_window_decorations(
            WindowFrameDecorationsRenderRequest::new(
                params,
                frame_params,
                window_geometry,
                info,
                divider_paint,
                blank_faces,
            ),
            // Decorations emit native border/marker items. Their services
            // carry neither a display host nor a Lisp face realizer.
            ChromeRowRenderServices::new(
                font_metrics,
                face_resolver,
                &mut decoration_face_ids,
                crate::string_property_snapshot::StringSourceRootScope::CallbackFree,
                params.overline_margin,
            ),
        );
    }

    fn render_latest_window_output_info_effects(
        &mut self,
        previous: &FrameVisualHistory,
        curr_window_infos: &mut rustc_hash::FxHashMap<DisplayWindowId, WindowInfo>,
        transition_mode: WindowContentTransitionMode,
    ) -> NavigationIntentObservation {
        self.frame_output.render_latest_window_info_effects(
            WindowFrameInfoEffectsRenderRequest::new(previous.window_infos(), transition_mode),
            curr_window_infos,
        )
    }

    fn render_frame_output_hints(
        &mut self,
        previous: &FrameVisualHistory,
        curr_window_infos: &rustc_hash::FxHashMap<DisplayWindowId, WindowInfo>,
        frame_navigation: Option<neomacs_display_protocol::TransitionDirection>,
    ) -> NavigationIntentObservation {
        let prev_window_infos = previous.window_infos();
        self.frame_output.render_frame_content_transition_hint(
            FrameContentTransitionHintRenderRequest::new(
                prev_window_infos,
                curr_window_infos,
                frame_navigation,
            ),
        )
    }

    /// Create a new layout engine with cosmic-text font metrics.
    ///
    /// Initializes the `FontMetricsService` eagerly (~500ms font
    /// database scan). Used by GUI mode and tests that need pixel-
    /// accurate font measurement. TTY binaries should use
    /// `new_without_font_metrics()` to skip the scan.
    pub fn new() -> Self {
        let mut engine = Self {
            text_buf: Vec::with_capacity(64 * 1024), // 64KB initial
            window_snapshots: Vec::new(),
            query_translation_proof:
                crate::buffer_source::render_attempt::QueryTranslationProof::Inexact,
            query_row_coverage: QueryRowCoverage::Complete,
            query_target_prefix_policy: false,
            mini_preparation_height: None,
            query_body_cache_state: QueryBodyCacheState::Disabled,
            query_cache: Default::default(),
            chrome_measure_builder: crate::output::builder::DisplayOutputBuilder::new(),
            pending_sync_images: crate::types::PendingSyncImageQueue::new(),
            timed_out_image_loads: rustc_hash::FxHashMap::default(),
            fonts: FontServiceSlot::active(FontMetricsService::new()),
            display_identity: None,
            font_sizing: FontSizing::native_gui(),
            frame_visual_histories: FrameVisualHistories::default(),
            frame_output: FrameOutputOwner::new(),
            pending_tab_bar_pointer: None,
            last_frame_display_state: None,
            scroll_preview_coverage: scroll_preview::ScrollPreviewCoverage::default(),
            auxiliary_base: None,
            frame_face_arenas: rustc_hash::FxHashMap::default(),
            face_composed_sources: None,
            rooted_face_table: None,
            face_tty_realization: None,
            cached_prepared_gui_fonts: None,
            prepared_gui_fonts_epoch: 0,
            #[cfg(test)]
            prepared_gui_fonts_hits: 0,
            #[cfg(test)]
            prepared_gui_fonts_misses: 0,
            #[cfg(test)]
            direct_text_extent_hits: 0,
            retained_window_matrices: rustc_hash::FxHashMap::default(),
            retained_composition_advances: rustc_hash::FxHashMap::default(),
            #[cfg(test)]
            composition_resolve_misses: 0,
            #[cfg(test)]
            composition_resolve_calls: 0,
            #[cfg(test)]
            last_frame_window_layout_attempts: rustc_hash::FxHashMap::default(),
            prepared_viewports: PreparedViewports::default(),
            scroll_coverage: scroll_coverage::ScrollCoverage::default(),
            retained_by_frame: rustc_hash::FxHashMap::default(),
            retained_frame: None,
            retained_window_chrome_metrics: AcceptedWindowChromeMetrics::default(),
            next_body_content_id: 0,
            retained_frame_body_fonts: None,
            verbatim_body_replays: rustc_hash::FxHashMap::default(),
            gnu_skipped_window_ids: rustc_hash::FxHashSet::default(),
            prepared_window_ids: rustc_hash::FxHashSet::default(),
            scroll_window_ids: rustc_hash::FxHashMap::default(),
            edit_window_ids: rustc_hash::FxHashMap::default(),
            pre_fontify_dirty_spans: rustc_hash::FxHashMap::default(),
            pre_fontify_gnu_beg_unchanged: rustc_hash::FxHashMap::default(),
            frame_other_windows_changed: false,
            allow_below_reuse: true,
            layout_stats: LayoutStats::default(),
            #[cfg(test)]
            overlay_source_override: None,
            #[cfg(test)]
            before_sync_image_retry_hook: None,
            #[cfg(test)]
            sync_image_resolve_override: None,
            pass_records: crate::pass_records::PassRecords::default(),
            bar_item_caches: BarItemCaches::default(),
            cached_gui_menu_bar: None,
            cached_gui_compact_bar: None,
        };
        // The service is built before any redisplay. A float `:size` needs
        // this frame's dpi on that first open; integer pixels do not.
        let sizing = engine.font_sizing;
        engine.set_font_sizing(sizing);
        engine
    }

    /// Drop every retained layout, viewport, query, and scroll cache that holds
    /// `CollectionReads` observation certificates (or `OwnedRoots`) before a
    /// parallel-era heap transfer or teardown (`Step 11 P3`), so
    /// `detach_source_observations()` sees `CertificateAvailability::Idle`.
    ///
    /// Preserves font metrics, display identity, font sizing, face arenas,
    /// accepted chrome metrics, and the last presented `FrameDisplayState` so
    /// the next redisplay simply re-layouts cleanly without reloading fonts.
    pub fn release_observation_certificates(&mut self) {
        self.window_snapshots.clear();
        self.query_translation_proof =
            crate::buffer_source::render_attempt::QueryTranslationProof::Inexact;
        self.query_row_coverage = QueryRowCoverage::Complete;
        self.query_body_cache_state = QueryBodyCacheState::Disabled;
        self.query_cache = query_cache::QueryCache::default();
        self.frame_visual_histories = FrameVisualHistories::default();
        self.scroll_preview_coverage = scroll_preview::ScrollPreviewCoverage::default();
        self.auxiliary_base = None;
        self.face_composed_sources = None;
        self.face_tty_realization = None;
        self.invalidate_prepared_gui_fonts();
        self.retained_window_matrices.clear();
        self.retained_composition_advances.clear();
        self.prepared_viewports = PreparedViewports::default();
        self.scroll_coverage = scroll_coverage::ScrollCoverage::default();
        self.retained_by_frame.clear();
        self.retained_frame = None;
        self.retained_frame_body_fonts = None;
    }

    /// Create a layout engine without font metrics (TTY mode).
    ///
    /// Skips the ~500ms cosmic-text font database scan. All
    /// measurements fall back to the character-cell grid (1x1 for
    /// TTY, matching GNU Emacs frame.c:1184-1185). GUI binaries
    /// should use `new()` instead.
    pub fn new_without_font_metrics() -> Self {
        Self {
            text_buf: Vec::with_capacity(64 * 1024),
            window_snapshots: Vec::new(),
            query_translation_proof:
                crate::buffer_source::render_attempt::QueryTranslationProof::Inexact,
            query_row_coverage: QueryRowCoverage::Complete,
            query_target_prefix_policy: false,
            mini_preparation_height: None,
            query_body_cache_state: QueryBodyCacheState::Disabled,
            query_cache: Default::default(),
            chrome_measure_builder: crate::output::builder::DisplayOutputBuilder::new(),
            pending_sync_images: crate::types::PendingSyncImageQueue::new(),
            timed_out_image_loads: rustc_hash::FxHashMap::default(),
            fonts: FontServiceSlot::Absent,
            display_identity: None,
            font_sizing: FontSizing::native_gui(),
            frame_visual_histories: FrameVisualHistories::default(),
            frame_output: FrameOutputOwner::new(),
            pending_tab_bar_pointer: None,
            last_frame_display_state: None,
            scroll_preview_coverage: scroll_preview::ScrollPreviewCoverage::default(),
            auxiliary_base: None,
            frame_face_arenas: rustc_hash::FxHashMap::default(),
            face_composed_sources: None,
            rooted_face_table: None,
            face_tty_realization: None,
            cached_prepared_gui_fonts: None,
            prepared_gui_fonts_epoch: 0,
            #[cfg(test)]
            prepared_gui_fonts_hits: 0,
            #[cfg(test)]
            prepared_gui_fonts_misses: 0,
            #[cfg(test)]
            direct_text_extent_hits: 0,
            retained_window_matrices: rustc_hash::FxHashMap::default(),
            retained_composition_advances: rustc_hash::FxHashMap::default(),
            #[cfg(test)]
            composition_resolve_misses: 0,
            #[cfg(test)]
            composition_resolve_calls: 0,
            #[cfg(test)]
            last_frame_window_layout_attempts: rustc_hash::FxHashMap::default(),
            prepared_viewports: PreparedViewports::default(),
            scroll_coverage: scroll_coverage::ScrollCoverage::default(),
            retained_by_frame: rustc_hash::FxHashMap::default(),
            retained_frame: None,
            retained_window_chrome_metrics: AcceptedWindowChromeMetrics::default(),
            next_body_content_id: 0,
            retained_frame_body_fonts: None,
            verbatim_body_replays: rustc_hash::FxHashMap::default(),
            gnu_skipped_window_ids: rustc_hash::FxHashSet::default(),
            prepared_window_ids: rustc_hash::FxHashSet::default(),
            scroll_window_ids: rustc_hash::FxHashMap::default(),
            edit_window_ids: rustc_hash::FxHashMap::default(),
            pre_fontify_dirty_spans: rustc_hash::FxHashMap::default(),
            pre_fontify_gnu_beg_unchanged: rustc_hash::FxHashMap::default(),
            frame_other_windows_changed: false,
            allow_below_reuse: true,
            layout_stats: LayoutStats::default(),
            #[cfg(test)]
            overlay_source_override: None,
            #[cfg(test)]
            before_sync_image_retry_hook: None,
            #[cfg(test)]
            sync_image_resolve_override: None,
            pass_records: crate::pass_records::PassRecords::default(),
            bar_item_caches: BarItemCaches::default(),
            cached_gui_menu_bar: None,
            cached_gui_compact_bar: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn set_sync_image_resolve_override_for_test(
        &mut self,
        hook: impl FnMut(
            &mut neovm_core::emacs_core::Context,
            &neovm_core::emacs_core::image_catalog::ImageResolveRequest,
        ) -> Result<
            neovm_core::emacs_core::image_catalog::ImageSyncResolution,
            neovm_core::Flow,
        > + Send
        + 'static,
    ) {
        self.sync_image_resolve_override = Some(Box::new(hook));
    }

    #[cfg(test)]
    pub(crate) fn set_before_sync_image_retry_hook_for_test(
        &mut self,
        hook: impl FnMut(
            &mut neovm_core::emacs_core::Context,
            &crate::display_status_line::CapturedChromeOutputs,
        ) + 'static,
    ) {
        self.before_sync_image_retry_hook = Some(Box::new(hook));
    }

    #[cfg(test)]
    pub(crate) fn set_overlay_source_mode_for_test(
        &mut self,
        mode: super::neovm_bridge::OverlaySourceMode,
    ) {
        self.overlay_source_override = Some(mode);
    }

    #[inline]
    fn effective_overlay_source_mode(
        &self,
        force_captured: bool,
    ) -> super::neovm_bridge::OverlaySourceMode {
        if force_captured {
            return super::neovm_bridge::OverlaySourceMode::Captured;
        }
        #[cfg(test)]
        if let Some(mode) = self.overlay_source_override {
            return mode;
        }
        super::neovm_bridge::overlay_source_mode()
    }

    /// Disable cosmic-text font measurement (TTY mode).
    ///
    /// Drops the `FontMetricsService` so all measurements fall back
    /// to the character-cell grid. Called once at TTY startup from
    /// the binary that constructs the layout engine.
    pub fn disable_cosmic_metrics(&mut self) {
        self.query_cache.clear();
        self.invalidate_prepared_gui_fonts();
        self.fonts.clear();
    }

    /// Enable cosmic-text font measurement for GUI rendering.
    ///
    /// Constructs the `FontMetricsService` if it hasn't already been
    /// constructed. Called once at GUI startup from the binary that
    /// sets up the layout engine. TTY mode skips this call and
    /// leaves `font_metrics` as `None`, so all measurements fall
    /// back to the character-cell grid (GNU Emacs frame.c:1184-1185:
    /// TTY frames have column_width=1 and line_height=1).
    ///
    /// This replaces the previous `use_cosmic_metrics: bool` runtime
    /// flag. The decision of which measurement strategy to use is
    /// now made once at startup by which binary constructs the
    /// engine, matching GNU's per-frame redisplay_interface vtable
    /// dispatch.
    pub fn set_display_identity(
        &mut self,
        identity: neomacs_display_protocol::GraphicalDisplayIdentity,
    ) {
        self.query_cache.clear();
        self.invalidate_prepared_gui_fonts();
        if let Some(service) = self.fonts.owned_mut() {
            service.set_display_identity(identity.clone());
        }
        self.display_identity = Some(identity);
    }

    pub fn enable_cosmic_metrics(&mut self) {
        self.query_cache.clear();
        self.invalidate_prepared_gui_fonts();
        if self.fonts.is_absent() {
            let mut service = FontMetricsService::new();
            if let Some(identity) = self.display_identity.as_ref() {
                service.set_display_identity(identity.clone());
            }
            self.fonts.install(service);
        }
        if let Some(service) = self.fonts.owned_mut() {
            service.set_point_dpi(self.font_sizing.layout_dpi());
        }
    }

    pub fn set_font_sizing(&mut self, font_sizing: FontSizing) {
        self.query_cache.clear();
        self.invalidate_prepared_gui_fonts();
        self.font_sizing = font_sizing;
        if let Some(service) = self.fonts.owned_mut() {
            service.set_point_dpi(font_sizing.layout_dpi());
        }
    }

    /// Snapshot only the accepted geometry a stack-local query must inherit.
    pub fn window_layout_query_seed(&self) -> WindowLayoutQuerySeed {
        WindowLayoutQuerySeed {
            retained_window_chrome_metrics: self.retained_window_chrome_metrics.clone(),
        }
    }

    pub fn synchronize_window_layout_query_seed(&mut self, seed: WindowLayoutQuerySeed) {
        if self.retained_window_chrome_metrics != seed.retained_window_chrome_metrics {
            self.query_cache.clear();
        }
        self.retained_window_chrome_metrics = seed.retained_window_chrome_metrics;
    }

    /// Instrumentation from the most recent `layout_frame_rust` pass.
    ///
    /// THE gate metric for the incremental-layout phases: a phase ships only
    /// when its bench cases prove the win on relaid-row-count, not wall-time
    /// alone (spec §7). Phase 0a always reports a full rebuild (every body row
    /// relaid, zero reused, all windows `Full`).
    /// Lend the World's retained bar items to an out-of-pass collector (the
    /// GUI publish path). Pair with [`Self::restore_bar_item_caches`]; while
    /// lent, this engine's own collection starts from empty caches (a miss,
    /// never a stale hit).
    pub fn take_bar_item_caches(&mut self) -> BarItemCaches {
        std::mem::take(&mut self.bar_item_caches)
    }

    /// Return the caches lent by [`Self::take_bar_item_caches`].
    pub fn restore_bar_item_caches(&mut self, caches: BarItemCaches) {
        self.bar_item_caches = caches;
    }

    pub fn last_layout_stats(&self) -> &LayoutStats {
        &self.layout_stats
    }

    /// Test-only convenience for frame fixtures.
    #[cfg(test)]
    pub fn layout_frame_rust(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
    ) {
        match self.redisplay_frame_attempt(evaluator, frame_id) {
            FrameLayoutAttempt::Prepared(state) => self.last_frame_display_state = Some(state),
            FrameLayoutAttempt::Aborted => {}
        }
    }

    /// Whether `window` generated chrome (mode-line / header-line / tab-line)
    /// during the most recent frame layout pass.
    pub fn last_pass_generated_chrome_for(&self, window: neovm_core::window::WindowId) -> bool {
        self.pass_records.generated_chrome_for(window.0 as i64)
    }

    #[cfg(test)]
    pub(crate) fn last_frame_window_layout_attempts(
        &self,
        window: neovm_core::window::WindowId,
    ) -> usize {
        self.last_frame_window_layout_attempts
            .get(&window)
            .copied()
            .unwrap_or(0)
    }

    /// Run one renderer-facing redisplay attempt.
    pub fn redisplay_frame_attempt(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
    ) -> FrameLayoutAttempt {
        self.frame_layout_attempt(evaluator, frame_id, LayoutPurpose::Redisplay)
    }

    /// The face id redisplay sealed for one buffer position, and the arena
    /// epoch that keys that face's fallback order.
    ///
    /// GNU `font_at` reads the frame face cache (`src/font.c` `font_at` and
    /// `FACE_FOR_CHAR` at a360712c9d). This lookup uses that same arena. It
    /// does not poll the font catalog and does not install a new fontset
    /// context: either of those can clear or re-key the order font-at is
    /// trying to see. A face this arena never sealed returns `None`, so the
    /// caller keeps the implicit fontset instead of inventing an id.
    pub fn realized_fontset_for_lisp_pos(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
        window_id: neovm_core::window::WindowId,
        lisp_pos: i64,
    ) -> Option<neovm_core::emacs_core::eval::font_shape::RealizedFaceRef> {
        let arena_epoch = self.frame_face_arenas.get(&frame_id)?.face_epoch();
        let (bootstrap, window_system) = {
            let frame = evaluator.frame_manager().get(frame_id)?;
            if frame.find_window(window_id).is_none() {
                return None;
            }
            let bootstrap = crate::neovm_bridge::frame_params_from_neovm(
                frame,
                evaluator.face_table(),
                evaluator.variables(),
            );
            let window_system = frame
                .effective_window_system()
                .and_then(|value| value.as_bare_symbol_name().map(str::to_owned));
            (bootstrap, window_system)
        };
        let font_sizing = self.font_sizing;
        let definitions = self.rooted_face_definitions(evaluator, frame_id);
        let mut resolver = crate::neovm_bridge::FaceResolver::with_definitions(
            definitions,
            0x00FFFFFF,
            bootstrap.background,
            bootstrap.font_pixel_size,
            window_system,
            font_sizing,
            bootstrap.face_near_same_color_threshold,
        );
        resolver.attach_gui_distant_cache(self.committed_gui_distant_cache(frame_id, arena_epoch));
        resolver.set_font_encoding_charset_alist_from_vars(evaluator.variables());
        if resolver.is_window_system()
            && let Some(opened) =
                crate::font::frame_metrics::GraphicFontSizePx::new(bootstrap.font_pixel_size)
        {
            resolver.retain_opened_default_font_size(opened);
        }
        self.bind_face_composed_sources(&mut resolver);
        self.prepare_face_resolver_tty(&mut resolver, frame_id, evaluator);
        resolver.set_current_window_parameters(
            evaluator.frame_manager().window_parameters_pairs(window_id),
        );
        resolver.set_current_window_id(Some(window_id.0));
        let buffer_id = evaluator
            .frame_manager()
            .get(frame_id)?
            .find_window(window_id)?
            .buffer_id()?;
        let mut resolved = {
            let buffer = evaluator.buffer_manager().get(buffer_id)?;
            let beg = buffer.point_min_lisp_char_pos().as_i64();
            let end = buffer.point_max_lisp_char_pos().as_i64();
            if !(beg <= lisp_pos && lisp_pos < end) {
                return None;
            }
            let origin = crate::display_origin::DisplayOrigin::BufferText {
                charpos: neovm_core::buffer::LispCharPos1::new(lisp_pos).to_char_pos(),
            };
            let mut next_check = 0usize;
            resolver.default_base_face_for_origin(Some(buffer), &origin, &mut next_check)
        };
        resolver.realize_for_display(&mut resolved, evaluator);
        // The sealed face tells `font-at` whether its font is FRAME_FONT.
        resolved.frame_font = resolver.uses_frame_font(&resolved);
        let face_id = self
            .frame_face_arenas
            .get(&frame_id)?
            .begin_attempt()
            .lookup_face_id_for_resolved(&resolved)?;
        Some(neovm_core::emacs_core::eval::font_shape::RealizedFaceRef {
            face_id: face_id.get(),
            epoch: arena_epoch.get(),
            frame_font: resolved.frame_font,
        })
    }

    /// Run one renderer-facing snapshot attempt.
    pub fn snapshot_frame_attempt(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
    ) -> FrameLayoutAttempt {
        self.frame_layout_attempt(evaluator, frame_id, LayoutPurpose::Snapshot)
    }

    fn frame_layout_attempt(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
        purpose: LayoutPurpose,
    ) -> FrameLayoutAttempt {
        debug_assert!(purpose.query_window().is_none());
        self.retire_removed_frame_owners(evaluator);
        if evaluator.redisplay_hook_flow_pending() {
            return FrameLayoutAttempt::Aborted;
        }
        let outcome = self.layout_frame_rust_with_face_services(
            evaluator,
            frame_id,
            purpose,
            None,
            #[cfg(test)]
            None,
            &rows_face_services::NoopFaceServiceFactory,
            None,
            None,
            None,
        );
        self.retire_removed_frame_owners(evaluator);
        if evaluator.has_mode_line_display_flow() || evaluator.redisplay_hook_flow_pending() {
            self.last_frame_display_state = None;
            return FrameLayoutAttempt::Aborted;
        }
        self.report_image_failures(evaluator);
        match (outcome, self.last_frame_display_state.take()) {
            (FrameLayoutInnerOutcome::Prepared(_), Some(state)) => {
                FrameLayoutAttempt::Prepared(state)
            }
            (FrameLayoutInnerOutcome::Aborted { settle_no_safe }, _) => {
                if settle_no_safe && purpose == LayoutPurpose::Redisplay {
                    evaluator.note_no_safe_handled_frame(frame_id);
                }
                FrameLayoutAttempt::Aborted
            }
            (FrameLayoutInnerOutcome::Prepared(_), None) => FrameLayoutAttempt::Aborted,
        }
    }

    /// Report every image failure this pass observed.
    ///
    /// One point, after the pass that performed the lookups, because that is
    /// where GNU reports too: `lookup_image` runs from the display iterator and
    /// its `image_error` lands in the same redisplay. Putting it here rather
    /// than at each of this engine's exits is what makes it unmissable — a new
    /// early return cannot skip it.
    fn report_image_failures(&self, evaluator: &mut neovm_core::emacs_core::Context) {
        evaluator.log_pending_image_diagnostics();
    }

    fn prepare_frame_font_inputs(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
    ) -> Option<FrameFontInputs> {
        let (bootstrap, window_system, device_scale) = {
            let Some(frame) = evaluator.frame_manager().get(frame_id) else {
                tracing::error!("layout_frame_rust: frame {:?} not found", frame_id);
                return None;
            };
            let bootstrap = super::neovm_bridge::frame_params_from_neovm(
                frame,
                evaluator.face_table(),
                evaluator.variables(),
            );
            let ws = frame
                .effective_window_system()
                .and_then(|v| v.as_bare_symbol_name().map(|s| s.to_string()));
            (
                bootstrap,
                ws,
                neomacs_display_protocol::geometry::DeviceScale::new(
                    frame.device_scale_factor as f32,
                )
                .unwrap_or(neomacs_display_protocol::geometry::DeviceScale::ONE),
            )
        };
        let font_selection_changed =
            if let Some(font_metrics) = self.fonts.frame_fonts().into_service() {
                font_metrics.set_device_scale(device_scale);
                let font_catalog_changed = font_metrics.synchronize_font_catalog().changed();
                let use_primary_font = crate::neovm_bridge::visible_value(
                    evaluator,
                    crate::fixed_symbols::USE_DEFAULT_FONT_FOR_SYMBOLS.id(),
                )
                .is_none_or(|value| !value.is_nil());
                let char_script_table = crate::neovm_bridge::visible_value(
                    evaluator,
                    crate::fixed_symbols::CHAR_SCRIPT_TABLE.id(),
                );
                // GNU reads `face-font-rescale-alist` at every font open. The
                // engine cannot evaluate it, so capture the caller's live binding
                // here, at the evaluator-side boundary every frame layout passes
                // through, and bind this pass's opens to it.
                // Offer the pass's previous capture so a steady alist keeps its `Arc`.
                let rescale_rules =
                    neovm_core::emacs_core::fontset::capture_face_font_rescale_rules_arc(
                        evaluator,
                        Some(font_metrics.face_font_rescale_rules()),
                    );
                font_metrics.set_face_font_rescale_rules(rescale_rules);
                let iso639_changed =
                    neovm_core::emacs_core::fontset::refresh_current_iso639_language(evaluator);
                let symbol_policy_changed = font_metrics
                    .synchronize_symbol_font_policy(use_primary_font, char_script_table)
                    .changed();
                font_catalog_changed || symbol_policy_changed || iso639_changed
            } else {
                false
            };
        if font_selection_changed {
            self.invalidate_for_font_selection_change();
        }
        Some(FrameFontInputs {
            bootstrap,
            window_system,
        })
    }

    fn realize_frame_fonts(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
        inputs: &FrameFontInputs,
    ) -> PreparedFrameFonts {
        // One read for this realization. Position queries and the layout loop
        // both enter here, and a later bump must not re-key this attempt.
        let face_epoch = crate::frame_face_arena::FaceEpoch::new(evaluator.face_change_count());
        let committed_distant = self.committed_gui_distant_cache(frame_id, face_epoch);
        let gui_cache_key = if let Some(window_system) = inputs.window_system.as_deref()
            && let Some(service) = self.fonts.frame_fonts().into_service()
        {
            service.set_realized_fontset_context(frame_id.0, face_epoch.get());
            Some(PreparedGuiFrameFontsKey {
                frame_id,
                face_epoch,
                background: inputs.bootstrap.background,
                font_pixel_size_bits: inputs.bootstrap.font_pixel_size.to_bits(),
                face_near_same_color_threshold: inputs.bootstrap.face_near_same_color_threshold,
                window_system: window_system.to_string(),
                font_sizing: self.font_sizing,
                gui_distant_cache: GuiDistantCacheIdentity::from_arc(&committed_distant),
                font_resolution_stamp: service.font_resolution_stamp(),
                rescale_rules: std::sync::Arc::clone(service.face_font_rescale_rules()),
            })
        } else {
            if let Some(service) = self.fonts.frame_fonts().into_service() {
                service.set_realized_fontset_context(frame_id.0, face_epoch.get());
            }
            None
        };

        if let Some(expected_key) = gui_cache_key.as_ref()
            && let Some(parked) = self.cached_prepared_gui_fonts.take()
        {
            if parked.key.matches(expected_key)
                && parked.resolver.same_face_table(evaluator.face_table())
                && parked
                    .resolver
                    .matches_font_encoding_charset_alist_vars(evaluator.variables())
            {
                let default_metrics = match parked.default_geometry {
                    FrameCellGeometry::Graphic(geometry) => {
                        if let Some(frame) = evaluator.frame_manager_mut().get_mut(frame_id) {
                            frame.char_width = geometry.metrics.char_width;
                            frame.char_height = geometry.metrics.line_height;
                            frame.font_pixel_size = geometry.font_size.get();
                            frame.font_ascent = geometry.metrics.ascent;
                        }
                        Some(geometry.metrics)
                    }
                    FrameCellGeometry::TerminalCell => None,
                };
                #[cfg(test)]
                {
                    self.prepared_gui_fonts_hits += 1;
                }
                return PreparedFrameFonts {
                    resolver: parked.resolver,
                    default_metrics,
                    face_epoch,
                    park_slot: Some(PreparedGuiFrameFontsParkSlot {
                        key: parked.key,
                        default_geometry: parked.default_geometry,
                        engine_epoch: self.prepared_gui_fonts_epoch,
                    }),
                };
            }
            // Mismatched parked entry is dropped immediately without reading
            // any Lisp `Value` inside its `FaceTable`.
        }

        #[cfg(test)]
        if gui_cache_key.is_some() {
            self.prepared_gui_fonts_misses += 1;
        }

        // Realize the default face before collecting window params so frame and
        // window geometry use the same default metrics GNU Emacs redisplay does.
        let definitions = self.rooted_face_definitions(evaluator, frame_id);
        let mut face_resolver = super::neovm_bridge::FaceResolver::with_definitions(
            definitions,
            0x00FFFFFF,
            inputs.bootstrap.background,
            inputs.bootstrap.font_pixel_size,
            inputs.window_system.clone(),
            self.font_sizing,
            inputs.bootstrap.face_near_same_color_threshold,
        );
        face_resolver.attach_gui_distant_cache(committed_distant);
        face_resolver.set_font_encoding_charset_alist_from_vars(evaluator.variables());
        self.bind_face_composed_sources(&mut face_resolver);
        self.prepare_face_resolver_tty(&mut face_resolver, frame_id, evaluator);
        let default_resolved = face_resolver.default_face();
        let frame_font_domain = FrameFontDomain::for_frame(
            inputs.window_system.is_some(),
            inputs.bootstrap.font_pixel_size,
        );
        let default_geometry = if inputs.window_system.is_some() {
            self.fonts.frame_fonts().into_service().map(|svc| {
                svc.frame_cell_geometry_for_selection(
                    default_resolved.font_selection(),
                    default_resolved.font_size,
                    frame_font_domain,
                )
            })
        } else {
            Some(FrameCellGeometry::TerminalCell)
        };
        let default_metrics = match default_geometry {
            Some(FrameCellGeometry::Graphic(geometry)) => Some(geometry.metrics),
            Some(FrameCellGeometry::TerminalCell) | None => None,
        };

        match default_geometry {
            Some(FrameCellGeometry::Graphic(geometry)) => {
                face_resolver.retain_opened_default_font_size(geometry.font_size);
                if let Some(frame) = evaluator.frame_manager_mut().get_mut(frame_id) {
                    frame.char_width = geometry.metrics.char_width;
                    frame.char_height = geometry.metrics.line_height;
                    frame.font_pixel_size = geometry.font_size.get();
                    // The same metrics object already decides the ascent every
                    // image row is laid out against (`default_metrics.ascent`
                    // below); publishing it on the frame keeps a non-rendering
                    // measurement (`window-text-pixel-size`) from having to
                    // guess the baseline split of the cell it reports.
                    frame.font_ascent = geometry.metrics.ascent;
                }
            }
            Some(FrameCellGeometry::TerminalCell) => {
                // GNU Emacs terminal frames are an explicit 1x1-cell domain
                // (frame.c:1182-1183), not a small graphic font. Preserve an
                // already configured logical-cell scale (used by alternate
                // terminal hosts and deterministic layout fixtures), while
                // guaranteeing that an uninitialized axis becomes one cell.
                if let Some(frame) = evaluator.frame_manager_mut().get_mut(frame_id) {
                    if frame.char_width < 1.0 {
                        frame.char_width = 1.0;
                    }
                    if frame.char_height < 1.0 {
                        frame.char_height = 1.0;
                    }
                    // No font object on a terminal frame: the whole cell sits
                    // above the baseline, which is the same choice
                    // `neovm_bridge::window_params_from_neovm` makes for
                    // terminal `WindowParams`.
                    frame.font_ascent = frame.char_height;
                }
            }
            // A graphic layout engine without font services retains the last
            // coherent frame geometry instead of publishing a partial update.
            None => {}
        }

        let mut basic_faces_realized = false;
        if matches!(default_geometry, Some(FrameCellGeometry::Graphic(_)))
            && let Some(service) = self.fonts.frame_fonts().into_service()
        {
            use neovm_core::face::BasicFace;
            use strum::IntoEnumIterator;

            let default_face = face_resolver.default_face();
            if service
                .resolved_font_for_face_selection(default_face.font_selection())
                .is_some()
            {
                // GNU xfaces.c:5950 realizes every basic GUI face after the
                // default font opens, including hidden chrome, before desired
                // matrices use the minimum. Bypass buffer face remapping.
                let table = evaluator.face_table();
                let default =
                    table.resolve_fixed_symbol(&neovm_core::emacs_core::intern::WellKnown::Default);
                for basic in BasicFace::iter().filter(|basic| !matches!(basic, BasicFace::Default))
                {
                    // Merge relative point heights before pixel conversion, as
                    // GNU merge_face_heights does; opened default pixels may
                    // have already rounded to a different size.
                    let attributes = default.merge(&table.resolve(basic.name()));
                    let face = face_resolver.realize_face(&attributes);
                    let _ = service.resolved_font_for_face_selection(face.font_selection());
                }
                basic_faces_realized = true;
            }
        }

        let park_slot = if basic_faces_realized
            && face_resolver.is_parkable_gui_resolver()
            && let (Some(mut key), Some(geometry @ FrameCellGeometry::Graphic(graphic))) =
                (gui_cache_key, default_geometry)
            && let Some(service) = self.fonts.frame_fonts().into_service()
        {
            // Refresh the font resolution stamp and opened default font size
            // after the BasicFace sweep so the immediately following pass hits
            // the parked entry even if opening rounded the frame's pixel size.
            key.font_pixel_size_bits = graphic.font_size.get().to_bits();
            key.font_resolution_stamp = service.font_resolution_stamp();
            Some(PreparedGuiFrameFontsParkSlot {
                key,
                default_geometry: geometry,
                engine_epoch: self.prepared_gui_fonts_epoch,
            })
        } else {
            None
        };

        PreparedFrameFonts {
            resolver: face_resolver,
            default_metrics,
            face_epoch,
            park_slot,
        }
    }

    fn layout_frame_rust_for_purpose_inner(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
        purpose: LayoutPurpose,
        rows_lifetime: Option<&mut rows_lifetime::Producer>,
        #[cfg(test)] rows_fontification_sink: Option<
            &mut dyn FnMut(neovm_core::emacs_core::xdisp::RedisplayFontificationWitness),
        >,
    ) -> Option<neovm_core::window::WindowLayoutQuery> {
        self.layout_frame_rust_with_face_services(
            evaluator,
            frame_id,
            purpose,
            rows_lifetime,
            #[cfg(test)]
            rows_fontification_sink,
            &rows_face_services::NoopFaceServiceFactory,
            None,
            None,
            None,
        )
        .into_query()
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_frame_rust_with_face_services<F: FaceServiceFactory>(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
        purpose: LayoutPurpose,
        rows_lifetime: Option<&mut rows_lifetime::Producer>,
        #[cfg(test)] rows_fontification_sink: Option<
            &mut dyn FnMut(neovm_core::emacs_core::xdisp::RedisplayFontificationWitness),
        >,
        face_services: &F,
        position_chrome: Option<&position_chrome::MeasuredPositionChrome>,
        external_lisp_ledger: Option<&mut RedisplayLispLedger>,
        capture_retry_reset: Option<
            &mut neovm_core::tagged::collection_reads::CaptureRetryReset<'_>,
        >,
    ) -> FrameLayoutInnerOutcome {
        let mut font_scope = self.frame_font_scope(evaluator, frame_id);
        let in_scope = font_scope.proof();
        font_scope.layout_frame_rust_with_face_services_in_font_access(
            in_scope,
            evaluator,
            frame_id,
            purpose,
            rows_lifetime,
            #[cfg(test)]
            rows_fontification_sink,
            face_services,
            position_chrome,
            external_lisp_ledger,
            capture_retry_reset,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_frame_rust_with_face_services_in_font_access<F: FaceServiceFactory>(
        &mut self,
        _in_scope: InFrameFontScope,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
        purpose: LayoutPurpose,
        mut rows_lifetime: Option<&mut rows_lifetime::Producer>,
        #[cfg(test)] mut rows_fontification_sink: Option<
            &mut dyn FnMut(neovm_core::emacs_core::xdisp::RedisplayFontificationWitness),
        >,
        face_services: &F,
        position_chrome: Option<&position_chrome::MeasuredPositionChrome>,
        mut external_lisp_ledger: Option<&mut RedisplayLispLedger>,
        mut capture_retry_reset: Option<
            &mut neovm_core::tagged::collection_reads::CaptureRetryReset<'_>,
        >,
    ) -> FrameLayoutInnerOutcome {
        // Anything recorded since the last pass that no pass has reported yet.
        // The drain below covers what this pass observes; this one covers
        // whatever a path outside layout observed -- a `:channel0` image spec
        // resolved from Lisp, say -- so a failure cannot sit unlogged just
        // because it happened between frames.
        self.report_image_failures(evaluator);
        let selected_buffer = evaluator
            .frame_manager()
            .get(frame_id)
            .and_then(|frame| frame.find_window(frame.selected_window))
            .and_then(|window| window.buffer_id());
        evaluator.sync_image_file_path_environment_for_buffer(selected_buffer);
        // A frame that no longer exists cannot owe another probe; its
        // stalled-load memory is dropped here so the map is frame-lifetime.
        self.timed_out_image_loads
            .retain(|owner, _| evaluator.frame_manager().get(*owner).is_some());
        #[cfg(test)]
        self.last_frame_window_layout_attempts.clear();
        let presentation_mode = purpose.presentation_mode();
        let query_window = presentation_mode.query_window();
        // Layout Lisp can enter a nested command reader. Capture completion
        // before gathering pixels, never from commands that finish mid-layout.
        let input_checkpoint = evaluator.input_progress.checkpoint();
        self.load_retained_frame(frame_id);
        let arrow_buffer = purpose
            .query_window()
            .and_then(|window_id| {
                evaluator
                    .frame_manager()
                    .get(frame_id)?
                    .find_window(window_id)
            })
            .and_then(|window| window.buffer_id());
        if !scroll_coverage::inactive_overlay_arrows(evaluator, arrow_buffer) {
            self.scroll_coverage.cancel();
            self.prepared_viewports = PreparedViewports::default();
        } else if query_window.is_none() {
            let _ = self.scroll_coverage.drain(&mut self.prepared_viewports);
        }
        // Incremental-layout instrumentation (Phase 0a): start each frame from
        // a clean slate; populated as the accepted frame is committed below.
        if query_window.is_none() {
            self.layout_stats = LayoutStats::default();
        }
        // The font service can exist on the engine even while laying out a
        // terminal frame in tests. Match GNU's redisplay split: window-system
        // frames use realized font pixels, terminal frames stay on cell
        // metrics.

        // Reset the per-redisplay mode-line eval counter. Each chrome row is
        // laid out (and thus its `*-format` evaluated) exactly once per window
        // per frame; the single-eval invariant test asserts this stays at 1.
        if query_window.is_none() {
            crate::display_status_line::reset_mode_line_eval_count();
            self.pass_records.reset_chrome_generation();
        }

        // GNU `prepare_menu_bars` runs menu, tab, then tool-bar Lisp before
        // `redisplay_windows` starts filling display lines. Evaluate all three
        // once at the logical redisplay boundary, before taking any
        // face/window/topology snapshot. Physical chrome/minibuffer retries
        // reuse the typed result below. Keep its Lisp values rooted until the
        // accepted presentation has consumed them.
        let gui_chrome_gc_roots = ScratchGcRootScope::new();
        let prepared_gui_chrome = query_window
            .is_none()
            .then(|| {
                PreparedGuiChromeSemantics::collect(
                    evaluator,
                    frame_id,
                    &gui_chrome_gc_roots,
                    &mut self.bar_item_caches,
                )
            })
            .flatten();

        // Queries normalize faces inside their dependency observation before
        // entering the row producer; redisplay normalizes after chrome Lisp.
        if query_window.is_none() {
            evaluator.sync_runtime_faces_for_frame(frame_id);
        }

        let Some(font_inputs) = self.prepare_frame_font_inputs(evaluator, frame_id) else {
            return FrameLayoutInnerOutcome::Aborted {
                settle_no_safe: purpose == LayoutPurpose::Redisplay,
            };
        };
        let window_system = font_inputs.window_system.clone();
        let presentation_id = evaluator.begin_interaction_presentation();
        let presentation_state = match presentation_mode {
            FramePresentationMode::LiveFrame => FramePresentationState::Live {
                previous_visual_history: self.frame_visual_histories.snapshot(frame_id),
                pending_frame_navigation: evaluator
                    .frame_manager()
                    .pending_frame_navigation_intent(frame_id),
            },
            FramePresentationMode::InertMiniMeasurement { window_id } => {
                FramePresentationState::Inert {
                    target: window_id,
                    records_mini_measurement_height: true,
                }
            }
            FramePresentationMode::InertQuery { window_id } => FramePresentationState::Inert {
                target: window_id,
                records_mini_measurement_height: false,
            },
        };

        let PreparedFrameFonts {
            resolver: mut face_resolver,
            mut default_metrics,
            face_epoch,
            park_slot: mut face_resolver_park_slot,
        } = self.realize_frame_fonts(evaluator, frame_id, &font_inputs);
        let mut resolver_face_change_count = face_epoch.get();
        enum FaceResolverRefresh {
            Current,
            Required,
        }
        let mut resolver_refresh = FaceResolverRefresh::Current;

        // --- Frame layout convergence loop (GNU xdisp.c redisplay retries) ---
        //
        // After laying out all windows we check whether the minibuffer
        // used more (or fewer) display rows than its allocated height.
        // If so we call grow_mini_window / shrink_mini_window and
        // A typed coordinator gives frame chrome, leaf chrome, and minibuffer
        // allocation one bounded retry policy. Every retry discards the whole
        // speculative output. A source-only retry is the exception at
        // exhaustion: that completed attempt reaches sealing below.
        let mut layout_coordinator = FrameLayoutCoordinator::new(MAX_FRAME_LAYOUT_RETRIES);
        let mut attempt_mode = FrameAttemptMode::Converging;
        // Transient `when` sites recorded by a single walk stay rooted for the
        // duration of this frame layout call; cross-pass values retained by
        // `RedisplayLispLedger` (`captured_chrome_outputs` and `display_when`
        // answers) own their own `OwnedRoots` leases directly on the ledger so
        // inner `ScratchGcRootScope` drops never unroot them.
        let _display_when_gc_roots = ScratchGcRootScope::new();
        let mut local_lisp_ledger = external_lisp_ledger.is_none().then(|| RedisplayLispLedger {
            rows_fontification: rows_fontification::RowsFontificationDemand::for_purpose(
                evaluator, frame_id, purpose,
            ),
            ..RedisplayLispLedger::default()
        });
        let lisp_ledger: &mut RedisplayLispLedger = match external_lisp_ledger.as_deref_mut() {
            Some(ledger) => ledger,
            None => local_lisp_ledger
                .as_mut()
                .expect("local RedisplayLispLedger initialized when external is None"),
        };
        let mut window_chrome_metrics = WindowChromeMetricsScope::for_mode(
            presentation_mode,
            &self.retained_window_chrome_metrics,
        );
        let position_chrome_override =
            position_chrome.map(position_chrome::MeasuredPositionChrome::position_metrics);
        // GNU retires every realized face when `face_change` is set
        // (`free_realized_faces`, src/xfaces.c:4889-4954, driven by
        // `face_change_count`, src/xfaces.c:3098-3105). Do the same at the
        // frame boundary: the arena keeps its owner lineage, but its faces,
        // identity memo and generation are replaced, so retained rows minted
        // under the old definitions fail admission with a typed
        // `StaleGeneration` instead of colliding on a recycled basic id.
        let mut frame_face_epoch = FaceEpoch::new(evaluator.face_change_count());
        if let Some(service) = self.fonts.frame_fonts().into_service() {
            // Bind the arena epoch once. Lisp inside the retry loop can bump
            // the live counter; re-reading it would key this arena's face ids
            // under the next epoch.
            service.set_realized_fontset_context(frame_id.0, frame_face_epoch.get());
        }
        let mut committed_face_arena = match self.frame_face_arenas.get(&frame_id) {
            Some(arena) if arena.face_epoch() == frame_face_epoch => arena.clone(),
            Some(arena) => {
                let invalidated = arena.invalidate_for_face_definition_change(frame_face_epoch);
                // GNU's `face_change` retires everything derived from the old
                // definitions, not only the realized face array: retained
                // matrices and their chrome/scroll side tables carry face ids
                // too (xfaces.c:3098-3105 -> redisplay_internal's full
                // redisplay). Clearing them here means no stale row can reach
                // a path that forgot an admission check; the arena lineage is
                // re-inserted with a fresh generation so a retained handle
                // that still exists elsewhere fails with `StaleGeneration`.
                self.invalidate_for_font_selection_change();
                self.adopt_prepared_gui_fonts_epoch_after_arena_rollover(
                    &mut face_resolver,
                    &mut face_resolver_park_slot,
                );
                self.frame_face_arenas.insert(frame_id, invalidated.clone());
                invalidated
            }
            None => FrameFaceArena::default(),
        };
        let mut frame_window_end_attempts = FrameWindowEndAttempts::default();
        let mut category_capture_retries = 0usize;
        let layout_walk_purpose = match purpose {
            LayoutPurpose::MiniPreparation { .. } => WindowLayoutWalkPurpose::MiniPreparation,
            LayoutPurpose::SynchronousQuery { scope, .. } => {
                WindowLayoutWalkPurpose::SynchronousQuery(scope)
            }
            LayoutPurpose::Snapshot => WindowLayoutWalkPurpose::Snapshot,
            LayoutPurpose::Redisplay => WindowLayoutWalkPurpose::Redisplay,
        };
        let mut minibuffer_measurement_needs_begv = query_window.is_none()
            && layout_walk_purpose != WindowLayoutWalkPurpose::Snapshot
            && !evaluator.gnu_redisplay_transaction_active();

        // Position normalization measured once before body observation. Every
        // physical retry consumes the same numeric partition without Lisp.
        let mut chrome_remeasured_next_round: std::collections::HashSet<DisplayWindowId> =
            std::collections::HashSet::new();
        macro_rules! request_frame_relayout {
            ($label:lifetime, $request:expr) => {
                match self.decide_frame_relayout(
                    &mut layout_coordinator,
                    evaluator,
                    frame_id,
                    purpose,
                    attempt_mode,
                    &mut frame_window_end_attempts,
                    presentation_id,
                    $request,
                ) {
                    RelayoutDecision::Retry => {
                        if let Some(retry_reset) = capture_retry_reset.as_deref_mut() {
                            // The entire speculative attempt is discarded on
                            // retry; restart the query's CollectionReads
                            // capture so pre-fontification watched ticks and
                            // reads do not self-invalidate the final converged
                            // attempt's cache certificate.
                            retry_reset.reset_for_retry();
                            evaluator.sync_runtime_faces_for_frame(frame_id);
                        }
                        continue $label;
                    }
                    RelayoutDecision::EnterExhaustionSnapshot => {
                        attempt_mode = FrameAttemptMode::ExhaustionSnapshot;
                        continue $label;
                    }
                    RelayoutDecision::Abort { settle_no_safe } => {
                        return FrameLayoutInnerOutcome::Aborted { settle_no_safe };
                    }
                }
            };
        }
        let (
            frame_params,
            curr_window_infos,
            retained_keys,
            mut carried_body_face_ids,
            window_body_content_ids,
            accepted_window_chrome_metrics,
            accepted_window_params,
            mut frame_display_state,
            face_seal,
            accepted_window_navigation_intents,
            accepted_frame_navigation_intent,
        ) = 'frame_layout: loop {
            lisp_ledger.completed_body_inputs.clear();
            lisp_ledger.source_only_retry = None;
            if matches!(purpose, LayoutPurpose::Redisplay | LayoutPurpose::Snapshot) {
                // Record only the loads this attempt walks. Tokens already
                // handed to `image_host_resolve_sync` stay on the ledger.
                self.pending_sync_images.clear();
                lisp_ledger.sync_image_resolve_pass = ResolvePass::for_completed_passes(
                    usize::from(lisp_ledger.sync_image_resolve_passes),
                    MAX_SYNC_IMAGE_RESOLVE_PASSES,
                );
            }
            let chrome_remeasured = std::mem::take(&mut chrome_remeasured_next_round);
            // Re-entering this loop means the preceding physical frame walk
            // was rejected. Restore every leaf publication before collecting
            // the next attempt's canonical previous-viewport evidence.
            frame_window_end_attempts.reject_all(evaluator);
            if attempt_mode == FrameAttemptMode::ExhaustionSnapshot {
                // Converging callbacks (e.g. a face-mutating header-line) may
                // have updated the live face table and bumped face_change_count.
                // Refresh face resolver, metrics, epoch, and arena once before
                // the callback-inhibited pass so the published snapshot seals
                // against the latest live face definitions.
                evaluator.sync_runtime_faces_for_frame(frame_id);
                let live_face_epoch = FaceEpoch::new(evaluator.face_change_count());
                if live_face_epoch != frame_face_epoch
                    || resolver_face_change_count != live_face_epoch.get()
                    || matches!(resolver_refresh, FaceResolverRefresh::Required)
                {
                    let Some(fresh_font_inputs) =
                        self.prepare_frame_font_inputs(evaluator, frame_id)
                    else {
                        evaluator.retire_interaction_presentation(presentation_id);
                        self.last_frame_display_state = None;
                        self.reset_frame_attempt_state();
                        return FrameLayoutInnerOutcome::Aborted {
                            settle_no_safe: purpose == LayoutPurpose::Redisplay,
                        };
                    };
                    let PreparedFrameFonts {
                        resolver,
                        default_metrics: fresh_metrics,
                        face_epoch,
                        park_slot,
                    } = self.realize_frame_fonts(evaluator, frame_id, &fresh_font_inputs);
                    face_resolver = resolver;
                    face_resolver_park_slot = park_slot;
                    default_metrics = fresh_metrics;
                    resolver_face_change_count = face_epoch.get();
                    resolver_refresh = FaceResolverRefresh::Current;
                    frame_face_epoch = FaceEpoch::new(evaluator.face_change_count());
                    if let Some(service) = self.fonts.frame_fonts().into_service() {
                        service.set_realized_fontset_context(frame_id.0, frame_face_epoch.get());
                    }
                    committed_face_arena = match self.frame_face_arenas.get(&frame_id) {
                        Some(arena) if arena.face_epoch() == frame_face_epoch => arena.clone(),
                        Some(arena) => {
                            let invalidated =
                                arena.invalidate_for_face_definition_change(frame_face_epoch);
                            self.invalidate_for_font_selection_change();
                            self.adopt_prepared_gui_fonts_epoch_after_arena_rollover(
                                &mut face_resolver,
                                &mut face_resolver_park_slot,
                            );
                            self.frame_face_arenas.insert(frame_id, invalidated.clone());
                            invalidated
                        }
                        None => FrameFaceArena::default(),
                    };
                }
            } else if face_resolver.has_tty_realization() {
                // A color callback may mutate face definitions while a prior
                // leaf is being rendered. Recollect the immutable resolver at
                // the transaction restart, before any cached row is admitted.
                let before_sync = evaluator.face_change_count();
                let refreshed = evaluator.sync_runtime_faces_for_frame(frame_id);
                let after_sync = evaluator.face_change_count();
                if matches!(resolver_refresh, FaceResolverRefresh::Required)
                    || refreshed
                    || resolver_face_change_count != after_sync
                {
                    let Some(frame) = evaluator.frame_manager().get(frame_id) else {
                        evaluator.retire_interaction_presentation(presentation_id);
                        return FrameLayoutInnerOutcome::Aborted {
                            settle_no_safe: purpose == LayoutPurpose::Redisplay,
                        };
                    };
                    let bootstrap = super::neovm_bridge::frame_params_from_neovm(
                        frame,
                        evaluator.face_table(),
                        evaluator.variables(),
                    );
                    let font_pixel_size = frame.font_pixel_size;
                    let definitions = self.rooted_face_definitions(evaluator, frame_id);
                    face_resolver = super::neovm_bridge::FaceResolver::with_definitions(
                        definitions,
                        0x00FFFFFF,
                        bootstrap.background,
                        font_pixel_size,
                        None,
                        self.font_sizing,
                        bootstrap.face_near_same_color_threshold,
                    );
                    face_resolver_park_slot = None;
                    face_resolver.set_font_encoding_charset_alist_from_vars(evaluator.variables());
                    self.bind_face_composed_sources(&mut face_resolver);
                    self.prepare_face_resolver_tty(&mut face_resolver, frame_id, evaluator);
                    resolver_face_change_count = after_sync;
                    resolver_refresh = FaceResolverRefresh::Current;
                }
                if before_sync != after_sync {
                    let request = FrameRelayoutRequest::FaceRealizationInputsChanged {
                        before: before_sync,
                        after: after_sync,
                    };
                    request_frame_relayout!('frame_layout, request);
                }
            } else if matches!(resolver_refresh, FaceResolverRefresh::Required) {
                // Only refresh the GUI face resolver, metrics, epoch, and arena
                // when an explicit whole-frame face invalidation requested it
                // (e.g. `pre-redisplay-function` mutating faces during a
                // `force_start` clamp: GNU's face redefinition calls
                // `fset_redisplay`, src/xfaces.c:3102-3105, and redisplay
                // retries the frame, src/xdisp.c:17950-17962). Mode-line
                // `(clear-face-cache)` retries (`ChromeInputsChanged`) do not
                // set `FaceResolverRefresh::Required`, preserving the sealed
                // pre-mode-line arena epoch invariant (`fontset_context_test`).
                evaluator.sync_runtime_faces_for_frame(frame_id);
                let Some(fresh_font_inputs) = self.prepare_frame_font_inputs(evaluator, frame_id)
                else {
                    evaluator.retire_interaction_presentation(presentation_id);
                    self.last_frame_display_state = None;
                    self.reset_frame_attempt_state();
                    return FrameLayoutInnerOutcome::Aborted {
                        settle_no_safe: purpose == LayoutPurpose::Redisplay,
                    };
                };
                let PreparedFrameFonts {
                    resolver,
                    default_metrics: fresh_metrics,
                    face_epoch,
                    park_slot,
                } = self.realize_frame_fonts(evaluator, frame_id, &fresh_font_inputs);
                face_resolver = resolver;
                face_resolver_park_slot = park_slot;
                default_metrics = fresh_metrics;
                resolver_face_change_count = face_epoch.get();
                resolver_refresh = FaceResolverRefresh::Current;
                frame_face_epoch = FaceEpoch::new(evaluator.face_change_count());
                if let Some(service) = self.fonts.frame_fonts().into_service() {
                    service.set_realized_fontset_context(frame_id.0, frame_face_epoch.get());
                }
                committed_face_arena = match self.frame_face_arenas.get(&frame_id) {
                    Some(arena) if arena.face_epoch() == frame_face_epoch => arena.clone(),
                    Some(arena) => {
                        let invalidated =
                            arena.invalidate_for_face_definition_change(frame_face_epoch);
                        self.invalidate_for_font_selection_change();
                        self.adopt_prepared_gui_fonts_epoch_after_arena_rollover(
                            &mut face_resolver,
                            &mut face_resolver_park_slot,
                        );
                        self.frame_face_arenas.insert(frame_id, invalidated.clone());
                        invalidated
                    }
                    None => FrameFaceArena::default(),
                };
            }
            // Layout retries are speculative. GNU logs invalid face references
            // observed by the accepted redisplay, not once per discarded
            // geometry attempt.
            face_resolver.clear_diagnostics();
            // P3.5 E2: the fingerprints committed with a window's chrome must
            // be the ones its ACCEPTED rows were rendered from, so the record
            // is per attempt (the generation record above is per frame). A
            // nested synchronous query renders no chrome and keeps it.
            if query_window.is_none() {
                self.pass_records.reset_attempt_records();
            }
            if query_window.is_none() {
                let pending = evaluator
                    .frame_manager()
                    .get(frame_id)
                    .is_some_and(|frame| {
                        // Only a graphical connection adjusts the pixel-division
                        // allocation; identity-less frames keep it dormant.
                        frame
                            .layout_inputs()
                            .smallest_opened_font_height
                            .is_some_and(|min_height| {
                                frame
                                    .live_window_ids_with_minibuffer()
                                    .into_iter()
                                    .any(|id| {
                                        frame
                                            .find_window(id)
                                            .and_then(|window| window.display())
                                            .is_some_and(|display| {
                                                display
                                                    .glyph_matrix_row_scale
                                                    .needs_adjustment(min_height)
                                            })
                                    })
                            })
                    });
                if pending {
                    neovm_core::emacs_core::window_cmds::adjust_frame_glyph_matrices(
                        evaluator, frame_id,
                    );
                }
            }
            let attempt_topology_generation =
                evaluator.frame_manager().window_topology_generation();
            let Some(attempt_smallest_font_height) = evaluator
                .frame_manager()
                .get(frame_id)
                .map(|frame| frame.layout_inputs().smallest_opened_font_height)
            else {
                frame_window_end_attempts.reject_all(evaluator);
                evaluator.retire_interaction_presentation(presentation_id);
                self.last_frame_display_state = None;
                self.reset_frame_attempt_state();
                return FrameLayoutInnerOutcome::Aborted {
                    settle_no_safe: purpose == LayoutPurpose::Redisplay,
                };
            };

            let window_paths = if let Some(target) = query_window {
                let Some(path) = evaluator.frame_manager().leaf_window_path(frame_id, target)
                else {
                    evaluator.retire_interaction_presentation(presentation_id);
                    self.reset_frame_attempt_state();
                    return FrameLayoutInnerOutcome::Aborted {
                        settle_no_safe: false,
                    };
                };
                FrameWindowPaths::Single { target, path }
            } else {
                FrameWindowPaths::All(
                    evaluator
                        .frame_manager()
                        .leaf_window_paths(frame_id)
                        .map(|paths| paths.into_iter().collect())
                        .unwrap_or_default(),
                )
            };

            // A synchronous GNU-style display query is a one-leaf walk. Do
            // not build every sibling's expensive Lisp/layout projection only
            // to discard it below. Normal redisplay snapshots the whole frame
            // once, then uses these paths for O(depth) leaf recollection after
            // Lisp boundaries.
            let (
                frame_params,
                mut window_params_list,
                query_main_area_extent,
                query_divider_corner,
            ) = if let Some(target) = query_window {
                let target = neovm_core::window::WindowId(target.0);
                let Some(path) = window_paths.get(&target) else {
                    evaluator.retire_interaction_presentation(presentation_id);
                    self.reset_frame_attempt_state();
                    return FrameLayoutInnerOutcome::Aborted {
                        settle_no_safe: false,
                    };
                };
                let precomputed_frame =
                    (layout_coordinator.retry_count() == 0).then_some(&font_inputs.bootstrap);
                let resolver_source = if layout_coordinator.retry_count() == 0 {
                    super::neovm_bridge::WindowParamsFaceResolver::PreparedFrame(&face_resolver)
                } else {
                    super::neovm_bridge::WindowParamsFaceResolver::VerifyShared(&face_resolver)
                };
                let Some(inputs) = collect_live_window_layout_inputs(
                    evaluator,
                    frame_id,
                    target,
                    path,
                    default_metrics.map(|metrics| metrics.ascent),
                    self.font_sizing,
                    &window_chrome_metrics,
                    position_chrome_override,
                    layout_walk_purpose,
                    resolver_source,
                    precomputed_frame,
                    Some(&self.pending_sync_images),
                ) else {
                    evaluator.retire_interaction_presentation(presentation_id);
                    self.reset_frame_attempt_state();
                    return FrameLayoutInnerOutcome::Aborted {
                        settle_no_safe: false,
                    };
                };
                (
                    inputs.frame,
                    vec![inputs.window],
                    Some(inputs.main_area),
                    Some(inputs.divider_corner),
                )
            } else {
                let resolver_source = if layout_coordinator.retry_count() == 0 {
                    super::neovm_bridge::WindowParamsFaceResolver::PreparedFrame(&face_resolver)
                } else {
                    super::neovm_bridge::WindowParamsFaceResolver::VerifyShared(&face_resolver)
                };
                match super::neovm_bridge::collect_layout_params_with_font_sizing_and_resolver(
                    evaluator,
                    frame_id,
                    default_metrics.map(|metrics| metrics.ascent),
                    self.font_sizing,
                    resolver_source,
                ) {
                    Some((frame, windows)) => (frame, windows, None, None),
                    None => {
                        tracing::error!("layout_frame_rust: frame {:?} not found", frame_id);
                        evaluator.retire_interaction_presentation(presentation_id);
                        return FrameLayoutInnerOutcome::Aborted {
                            settle_no_safe: purpose == LayoutPurpose::Redisplay,
                        };
                    }
                }
            };

            // Capture sibling ownership once per frame attempt. Synchronous
            // queries already captured only their target through its checked path.
            let divider_corners = if let Some(corner) = query_divider_corner {
                let Some(params) = window_params_list.first() else {
                    return FrameLayoutInnerOutcome::Aborted {
                        settle_no_safe: false,
                    };
                };
                let mut corners = rustc_hash::FxHashMap::default();
                corners.insert(
                    neovm_core::window::WindowId(params.window_id as u64),
                    corner,
                );
                corners
            } else {
                let corners = evaluator
                    .frame_manager()
                    .get(frame_id)
                    .and_then(super::neovm_bridge::divider_corner_policies);
                let Some(corners) = corners else {
                    evaluator.retire_interaction_presentation(presentation_id);
                    self.reset_frame_attempt_state();
                    return FrameLayoutInnerOutcome::Aborted {
                        settle_no_safe: purpose == LayoutPurpose::Redisplay,
                    };
                };
                corners
            };

            // GNU seeds desired-window layout from the current matrix's
            // accepted chrome heights, falling back to a face estimate when a
            // row is new.  Apply the same single authority before cache
            // classification, body allocation, and chrome shaping.
            for params in &mut window_params_list {
                let display_wid = DisplayWindowId::new(params.window_id);
                if let Some(metrics) = position_chrome_override
                    .filter(|chrome| chrome.display_window() == display_wid)
                    .map(position_chrome::PositionChromeMetrics::metrics)
                    .or_else(|| {
                        window_chrome_metrics
                            .get(&display_wid)
                            .map(SizedChromeMetrics::metrics)
                    })
                {
                    metrics.seed_params(params);
                }
            }

            let window_sources: Vec<_> = match window_input_ownership::mode() {
                window_input_ownership::WindowInputOwnership::InPlace => window_params_list
                    .iter_mut()
                    .map(|params| {
                        resolve_window_display_source_params(
                            evaluator,
                            params,
                            layout_walk_purpose,
                            Some(&self.pending_sync_images),
                        )
                    })
                    .collect(),
                window_input_ownership::WindowInputOwnership::LegacyCopies => {
                    let resolved_window_sources: Vec<_> = window_params_list
                        .iter()
                        .map(|params| {
                            resolve_window_display_source_params_legacy(
                                evaluator,
                                params,
                                layout_walk_purpose,
                                Some(&self.pending_sync_images),
                            )
                        })
                        .collect();
                    let sources = resolved_window_sources
                        .iter()
                        .map(|resolved| resolved.source)
                        .collect();
                    window_params_list = resolved_window_sources
                        .into_iter()
                        .map(|resolved| resolved.params)
                        .collect();
                    sources
                }
            };
            if minibuffer_measurement_needs_begv
                && let Some(mini_params) = window_params_list
                    .iter_mut()
                    .find(|params| params.is_minibuffer())
            {
                let buffer_id = neovm_core::buffer::BufferId(mini_params.buffer_id);
                if resize_mini_windows_mode_for_buffer(evaluator, buffer_id).should_grow()
                    && uses_adhoc_minibuffer_resize_scroll(evaluator, buffer_id)
                {
                    // GNU resize_mini_window starts its measurement at BEGV.
                    // If all content fits, this remains the accepted start; if
                    // it overflows, the visibility convergence below chooses
                    // the tail start once and subsequent frame retries keep it.
                    mini_params.window_start = mini_params.buffer_begv;
                    mini_params.previous_visible_end = None;
                    mini_params.force_start = false;
                }
            }
            let main_area = query_main_area_extent
                .unwrap_or_else(|| MainAreaEdges::covering(&window_params_list));

            // --- Pre-fontification dirty-span snapshot ---
            // GNU's this_line/try_window_id decision reads BEG/END_UNCHANGED
            // BEFORE fontification runs (fontification fires inside
            // display_line via handle_fontified_prop, after the decision), so
            // the keystroke's damage is the edited line — not the jit-lock
            // chunk font-lock is about to unfontify+refontify. Snapshot each
            // buffer's accumulated span now; Phase A classification consumes
            // this snapshot. The fontification pass's own property damage is
            // acked at the accepted break exactly like GNU's
            // mark_window_display_accurate; a contextual face change beyond
            // the span repaints via jit-lock's deferred contextual pass
            // (jit-lock-context-timer), same as GNU.
            if presentation_mode.needs_pre_fontify_dirty_spans() {
                self.pre_fontify_dirty_spans.clear();
                self.pre_fontify_gnu_beg_unchanged.clear();
                for params in &window_params_list {
                    let buf_id = neovm_core::buffer::BufferId(params.buffer_id);
                    if let Some(buffer) = evaluator.buffer_manager().get(buf_id) {
                        self.pre_fontify_dirty_spans
                            .entry(params.buffer_id)
                            .or_insert_with(|| buffer.changed_char_range());
                        if let Some(beg) = buffer.gnu_beg_unchanged() {
                            self.pre_fontify_gnu_beg_unchanged
                                .insert(params.buffer_id, beg);
                        }
                    }
                }
                // `bset_redisplay` (xdisp.c:886-898) turns any change to a buffer
                // shown in a non-selected window, or in two windows, into
                // `windows_or_buffers_changed`, which disables GNU's one-line
                // optimization for the whole redisplay. The mini-window is left
                // out: echo-area text reaches it through `echo_area_display`.
                self.frame_other_windows_changed = evaluator
                    .frame_manager()
                    .other_window_buffer_changed(evaluator.buffer_manager());
            } else {
                self.frame_other_windows_changed = false;
            }

            self.reset_frame_attempt_state();
            // A relayout pass must not inherit `when` records settled by the
            // rejected pass. The replay budget in the same ledger is per
            // logical attempt, not per pass, so it stays.
            lisp_ledger.display_when.begin_frame_pass();
            let face_table = committed_face_arena.begin_table_attempt();
            let mut face_attempt = face_table.handle();
            self.frame_output.set_face_attempt(face_attempt.clone());
            self.frame_output.set_presentation_id(presentation_id);
            let mut curr_window_infos: rustc_hash::FxHashMap<DisplayWindowId, WindowInfo> =
                rustc_hash::FxHashMap::default();
            let mut observed_window_navigation_intents = Vec::new();
            let default_resolved = face_resolver.default_face();

            // Set up frame dimensions in the builder. Inert queries discard
            // `frame_output` on exit and never publish borders or frame alpha.
            let frame_identity = if presentation_mode.needs_frame_identity()
                && let Some(frame) = evaluator.frame_manager().get(frame_id)
            {
                let child_frame_border = face_resolver.resolve_fixed_face(
                    neovm_core::emacs_core::intern::WellKnown::ChildFrameBorder,
                );
                let parent_id = frame.parent_frame.as_frame_id().unwrap_or(0);
                let (parent_x, parent_y) = if parent_id == 0 {
                    (0.0, 0.0)
                } else {
                    (frame.left_pos as f32, frame.top_pos as f32)
                };
                let external_bar_insets = frame.external_bar_insets_px().to_protocol_insets();
                Some(FrameOutputIdentity {
                    frame_id: frame.id.0,
                    parent_id,
                    parent_x,
                    parent_y,
                    external_bar_insets,
                    z_order: frame.z_order,
                    undecorated: frame.undecorated,
                    border_width: frame.internal_border_width() as f32,
                    border_color: Color::from_pixel(child_frame_border.bg),
                    outer_border_width: frame.outer_border_width() as f32,
                    outer_border_color: {
                        let platform_colors = evaluator.live_platform_colors_arc();
                        frame
                            .known_parameter(FrameParam::BorderColor)
                            .and_then(|value| value.as_utf8_str())
                            .and_then(|spec| {
                                neovm_core::face::Color::parse_with_platform(spec, &platform_colors)
                            })
                            .map(|color| Color::from_pixel(color.to_pixel()))
                            .unwrap_or(Color::BLACK)
                    },
                    background_alpha: frame.background_alpha,
                    backdrop_blur: frame.backdrop_blur,
                    frame_alpha: {
                        let mut alpha = frame.frame_alpha;
                        let limit = neovm_core::window::frame_alpha::lower_limit(
                            crate::neovm_bridge::visible_value(
                                evaluator,
                                crate::fixed_symbols::FRAME_ALPHA_LOWER_LIMIT.id(),
                            )
                            .unwrap_or(Value::fixnum(20)),
                        );
                        for value in &mut alpha {
                            if *value >= 0.0 && (0.0..=1.0).contains(&limit) {
                                *value = value.max(limit);
                            }
                        }
                        alpha
                    },
                    no_accept_focus: frame.no_accept_focus,
                })
            } else {
                None
            };
            self.frame_output
                .render_frame_state(FrameOutputStateRenderRequest::new(
                    frame_identity,
                    Color::from_pixel(frame_params.background),
                    frame_params.font_pixel_size,
                    default_resolved,
                    default_metrics,
                ));

            // Tab-bar Lisp was evaluated once by the logical GUI-chrome
            // preflight above. Clone only the rooted semantic payload here;
            // shaping remains physical so a measured-height retry can converge
            // without re-entering Lisp or changing GNU callback order.
            let tab_bar_height = frame_params.tab_bar_height;
            let built_tab_bar = prepared_gui_chrome
                .as_ref()
                .and_then(|chrome| chrome.built_tab_bar.clone());

            let Some(window_layout_inputs): Option<Vec<(WindowFrameGeometry, WindowLayoutBox)>> =
                window_params_list
                    .iter()
                    .map(|params| {
                        let corner = *divider_corners
                            .get(&neovm_core::window::WindowId(params.window_id as u64))?;
                        let geometry = WindowFrameGeometryRequest::new(
                            params,
                            &frame_params,
                            main_area,
                            corner,
                        )
                        .resolve();
                        let layout_box = WindowLayoutBox::resolve(
                            params,
                            WindowChromeMetrics::from_params(params),
                            WindowDividerLayout::resolve(params, &frame_params, geometry),
                        );
                        Some((geometry, layout_box))
                    })
                    .collect()
            else {
                evaluator.retire_interaction_presentation(presentation_id);
                self.reset_frame_attempt_state();
                return FrameLayoutInnerOutcome::Aborted {
                    settle_no_safe: purpose == LayoutPurpose::Redisplay,
                };
            };

            // Snapshot the exact accepted partition along with the other
            // incremental-layout inputs. A retry discards this vector, so only
            // signatures derived from a converged WindowLayoutBox are retained.
            // Inert queries never retain matrices or run incremental reuse, so
            // they skip `RetainedWindowKey::from_params` by construction.
            let mut retained_keys: Vec<(
                DisplayWindowId,
                crate::buffer_source::render_attempt::WindowRetentionKey,
            )> = window_params_list
                .iter()
                .zip(&window_layout_inputs)
                .map(|(params, (_, layout_box))| {
                    let key = if presentation_mode.tracks_retained_keys() {
                        crate::buffer_source::render_attempt::WindowRetentionKey::Retained(
                            RetainedWindowKey::from_params(params, *layout_box, evaluator),
                        )
                    } else {
                        crate::buffer_source::render_attempt::WindowRetentionKey::InertQuery
                    };
                    (DisplayWindowId::new(params.window_id), key)
                })
                .collect();
            let mut carried_body_face_ids: rustc_hash::FxHashMap<
                DisplayWindowId,
                std::sync::Arc<[FaceId]>,
            > = rustc_hash::FxHashMap::default();

            // --- Phase A (single-threaded gather, spec §4.5) ---
            //
            // Classify every incremental fast path before ANY dynamic face is
            // allocated for this attempt. This is both the multi-window
            // same-buffer ordering guarantee and the ownership boundary for the
            // frame-wide face namespace below.
            lisp_ledger.replay_sources.clear();
            let mut window_plans: Vec<IncrementalWindowPlan> =
                Vec::with_capacity(window_params_list.len());
            for ((params, (window_geometry, layout_box)), (_, key)) in window_params_list
                .iter()
                .zip(&window_layout_inputs)
                .zip(&retained_keys)
            {
                let crate::buffer_source::render_attempt::WindowRetentionKey::Retained(key) = key
                else {
                    // Inert queries always rebuild cleanly without fast-path reuse.
                    window_plans.push(IncrementalWindowPlan {
                        prepared_faces: None,
                        gnu_skip: None,
                        cursor_only: None,
                        scroll: None,
                        is_edit: false,
                        tall_point_row_temp_scroll_step: false,
                        retry_admitted_faces: None,
                        scroll_continuation_faces: None,
                    });
                    continue;
                };
                if layout_walk_purpose == WindowLayoutWalkPurpose::Snapshot
                    || attempt_mode == FrameAttemptMode::ExhaustionSnapshot
                {
                    // Snapshot/query rows must start at the live marker;
                    // ExhaustionSnapshot rebuilds cleanly without fast-path reuse.
                    window_plans.push(IncrementalWindowPlan {
                        prepared_faces: None,
                        gnu_skip: None,
                        cursor_only: None,
                        scroll: None,
                        is_edit: false,
                        tall_point_row_temp_scroll_step: false,
                        retry_admitted_faces: None,
                        scroll_continuation_faces: None,
                    });
                    continue;
                }
                if self.window_must_probe_timed_out_image(
                    frame_id,
                    DisplayWindowId::new(params.window_id),
                ) {
                    // This window's retained rows still show a load that is
                    // Pending. Cursor-only and GNU skip would install the
                    // placeholder row and never look it up, so the next
                    // redisplay could not probe it. Other windows keep their
                    // fast paths.
                    window_plans.push(IncrementalWindowPlan {
                        prepared_faces: None,
                        gnu_skip: None,
                        cursor_only: None,
                        scroll: None,
                        is_edit: false,
                        tall_point_row_temp_scroll_step: false,
                        retry_admitted_faces: None,
                        scroll_continuation_faces: None,
                    });
                    continue;
                }
                // The mini-window is probe-excluded from retention: its
                // layout runs `resize_mini_window` measurement passes whose
                // results must not become a reusable matrix, and it is one
                // or two rows tall, so the scroll and edit paths buy
                // nothing.  It is re-walked every frame (the phase tests
                // assert exactly this by counting the content window's
                // classification) -- unless NEOMACS_LAYOUT_MINI_STILL lets
                // it stand still: GNU's `redisplay_window` leaves an echo
                // area it "already displayed" alone, and a retained key
                // equal in every field (the displayed echo or minibuffer
                // buffer and its ticks, point, cursor role, geometry
                // including the resize measurement's start) is exactly
                // that, so the cursor-only replay reuses every row.
                if params.is_minibuffer() {
                    let cursor_only = if crate::incremental_layout::mini_window_still_enabled() {
                        self.build_cursor_only_replay(frame_id, params, key, evaluator)
                    } else {
                        None
                    };
                    window_plans.push(IncrementalWindowPlan {
                        prepared_faces: None,
                        gnu_skip: None,
                        cursor_only,
                        scroll: None,
                        is_edit: false,
                        tall_point_row_temp_scroll_step: false,
                        retry_admitted_faces: None,
                        scroll_continuation_faces: None,
                    });
                    continue;
                }
                let cursor_only = self.build_cursor_only_replay(frame_id, params, key, evaluator);
                let wid = DisplayWindowId::new(params.window_id);
                let core_wid = neovm_core::window::WindowId(params.window_id as u64);
                let buf_id = neovm_core::buffer::BufferId(params.buffer_id);
                // Prefer `CursorOnly` only when it evaluates zero Lisp (all
                // chrome is preserved AND the window either has no `display
                // (when ...)` sites or can reuse them without evaluation).
                // Otherwise — including whenever an untouched window carries
                // `display (when ...)` sites and GNU `needs_no_redisplay(w)`
                // holds — prefer `GnuNoRedisplaySkip` so body, chrome, and
                // `display (when ...)` Lisp are all skipped verbatim.
                let window_has_display_when_sites = self
                    .frame_visual_histories
                    .get(frame_id)
                    .and_then(|history| history.display_when_for(wid))
                    .is_some_and(|retention| {
                        retention.record != crate::display_when::DisplayWhenRecord::NoSites
                    });
                let cursor_only_is_lisp_free = cursor_only.as_ref().is_some_and(|replay| {
                    let preserves_all_chrome = replay.chrome.is_some()
                        || (params.mode_line_height <= 0.0
                            && params.header_line_height <= 0.0
                            && params.tab_line_height <= 0.0);
                    preserves_all_chrome
                        && (!window_has_display_when_sites
                            || (!evaluator.gnu_window_needs_no_redisplay(frame_id, core_wid)
                                && self.can_reuse_display_when_without_eval(
                                    frame_id, core_wid, buf_id, params, evaluator,
                                )))
                });
                let reuse_choice = if cursor_only_is_lisp_free {
                    match cursor_only {
                        Some(replay) => WindowReuseChoice::CursorOnly(replay),
                        None => WindowReuseChoice::Walk,
                    }
                } else if purpose == LayoutPurpose::Redisplay
                    && !params.force_start
                    && evaluator.gnu_window_needs_no_redisplay(frame_id, core_wid)
                    && let Some(prev) = self.retained_window_matrices.get(&wid)
                    && prev.face_generation == committed_face_arena.generation()
                    && prev.gnu_accuracy.as_ref().is_some_and(|accuracy| {
                        accuracy.redisplay_optimizations
                            == evaluator.prevent_redisplay_optimizations_revision(buf_id)
                    })
                    && evaluator
                        .buffer_manager()
                        .get(buf_id)
                        .is_some_and(|buffer| buffer.is_modified() == prev.chrome_modified_flag)
                    && RetainedWindowKey::gnu_no_redisplay_eligible(&prev.key, key)
                    && self
                        .retained_frame
                        .and_then(|frame| self.frame_visual_histories.get(frame))
                        .and_then(|history| history.cursor_sources_for(wid))
                        .is_some_and(|sources| sources.can_replay() && sources.unchanged())
                    && let Some(retained_chrome) = self.retained_window_chrome_metrics.get(&wid)
                    && let Some(skip) = prev.gnu_no_redisplay_skip(retained_chrome)
                    && WindowLayoutBox::resolve(
                        params,
                        skip.retained_chrome_metrics.metrics(),
                        WindowDividerLayout::resolve(params, &frame_params, *window_geometry),
                    )
                    .regions()
                        == skip.display_snapshot.regions
                {
                    WindowReuseChoice::GnuNoRedisplaySkip(skip)
                } else if let Some(replay) = cursor_only {
                    WindowReuseChoice::CursorOnly(replay)
                } else {
                    WindowReuseChoice::Walk
                };
                let mut cursor_only = match reuse_choice {
                    WindowReuseChoice::GnuNoRedisplaySkip(skip) => {
                        window_plans.push(IncrementalWindowPlan {
                            prepared_faces: None,
                            gnu_skip: Some(skip),
                            cursor_only: None,
                            scroll: None,
                            is_edit: false,
                            tall_point_row_temp_scroll_step: false,
                            retry_admitted_faces: None,
                            scroll_continuation_faces: None,
                        });
                        continue;
                    }
                    WindowReuseChoice::CursorOnly(replay) => Some(replay),
                    WindowReuseChoice::Walk => None,
                };
                let body_is_unchanged = cursor_only.is_some();
                let mut prepared_faces = None;
                if cursor_only.is_none() {
                    if let Some((replay, faces, sources)) = self.prepared_viewports.replay(
                        frame_id,
                        DisplayWindowId::new(params.window_id),
                        key,
                        params.force_start,
                    ) {
                        if let Some(sources) = sources {
                            lisp_ledger
                                .replay_sources
                                .insert(DisplayWindowId::new(params.window_id), sources);
                        }
                        cursor_only = Some(replay);
                        prepared_faces = Some(faces);
                    }
                }

                if cursor_only.is_none() {
                    if let Some(offscreen_edit) =
                        self.build_offscreen_below_edit_replay(frame_id, params, key, evaluator)
                    {
                        cursor_only = Some(offscreen_edit);
                    }
                }
                let mut is_edit = false;
                let mut scroll = if cursor_only.is_none() {
                    if let Some(scroll) = self.build_scroll_replay(params, key, evaluator) {
                        Some(scroll)
                    } else if let Some(edit) =
                        self.build_edit_replay(frame_id, params, key, evaluator)
                    {
                        is_edit = true;
                        Some(edit)
                    } else {
                        None
                    }
                } else {
                    None
                };
                // With no partial walk, the leaf may resolve a different
                // semantic start before producing rows. History keys name
                // that displayed start. Preserve ordinary scroll/edit plans,
                // which consume the input start exactly, but prefer a full
                // historical viewport over shifting a subset of that page.
                if cursor_only.is_none() && scroll.is_none() {
                    let resolved_start = resolve_leaf_window_start(
                        evaluator,
                        params,
                        &frame_params,
                        layout_box,
                        WindowPositionPublication::Redisplay,
                        false,
                        attempt_mode != FrameAttemptMode::ExhaustionSnapshot,
                    );
                    if resolved_start.get() != key.window_start {
                        let mut prepared_key = key.clone();
                        prepared_key.window_start = resolved_start.get();
                        if let Some((replay, faces, sources)) = self.prepared_viewports.replay(
                            frame_id,
                            DisplayWindowId::new(params.window_id),
                            &prepared_key,
                            params.force_start,
                        ) {
                            if let Some(sources) = sources {
                                lisp_ledger
                                    .replay_sources
                                    .insert(DisplayWindowId::new(params.window_id), sources);
                            }
                            cursor_only = Some(replay);
                            prepared_faces = Some(faces);
                        }
                    }
                }
                // A cached page supplies content, not a new viewport
                // decision. Point motion alone must still run recentering.
                // Prefer an existing backward synchronization plan over
                // shifting an older page with less predictable overlap.
                if cursor_only.is_none()
                    && scroll.as_ref().is_none_or(|replay| replay.sync.is_none())
                    && params.selected
                    && self
                        .retained_window_matrices
                        .get(&DisplayWindowId::new(params.window_id))
                        .is_some_and(|previous| {
                            RetainedWindowKey::scroll_eligible(&previous.key, key)
                        })
                {
                    let reused = scroll.as_ref().map_or(0, |replay| replay.reused_rows.len());
                    let live_buffer = evaluator
                        .buffer_manager()
                        .get(neovm_core::buffer::BufferId(params.buffer_id));
                    if let Some((replay, faces, sources)) =
                        self.prepared_viewports.scroll_replay_with_buffer(
                            frame_id,
                            DisplayWindowId::new(params.window_id),
                            key,
                            reused,
                            params.force_start,
                            live_buffer,
                        )
                    {
                        if let Some(sources) = sources {
                            lisp_ledger
                                .replay_sources
                                .insert(DisplayWindowId::new(params.window_id), sources);
                        }
                        scroll = Some(replay);
                        prepared_faces = Some(faces);
                        is_edit = false;
                    }
                }
                if cursor_only.is_none()
                    && !is_edit
                    && !params.is_minibuffer()
                    && self
                        .prepared_viewports
                        .has_computed(frame_id, DisplayWindowId::new(params.window_id))
                    && params.display_line_numbers == crate::types::DisplayLineNumbersMode::Off
                {
                    let mut geometry = BufferWindowGeometryRequest::new(
                        params,
                        layout_box,
                        params.char_width,
                        params.char_height,
                    )
                    .into_geometry(
                        crate::display_row::walk_state::LineNumberFieldLayout::new(
                            0,
                            params.char_width,
                        ),
                    );
                    let projected = scroll
                        .is_none()
                        .then(|| {
                            self.retained_window_matrices
                                .get(&DisplayWindowId::new(params.window_id))
                                .and_then(|previous| {
                                    previous.prepared_projection_prefix(
                                        key,
                                        geometry.row_origin_y() - params.bounds.y,
                                    )
                                })
                        })
                        .flatten();
                    let prefix_sources = lisp_ledger
                        .replay_sources
                        .get(&DisplayWindowId::new(params.window_id))
                        .cloned()
                        .or_else(|| {
                            self.frame_visual_histories
                                .get(frame_id)
                                .and_then(|history| {
                                    history
                                        .cursor_sources_for(DisplayWindowId::new(params.window_id))
                                })
                        });
                    if let Some(prefix) = scroll.as_ref().or(projected.as_ref())
                        && let Some(prefix_sources) = prefix_sources
                    {
                        if params.window_system
                            && params.measurement_rows.is_none()
                            && params.measurement_pixels.is_none()
                            && params.source_extent == crate::types::WindowSourceExtent::Viewport
                            && let Some(buffer) = evaluator
                                .buffer_manager()
                                .get(neovm_core::buffer::BufferId(params.buffer_id))
                            && let Some(metrics) = self.fonts.frame_fonts().into_service()
                        {
                            let start =
                                neovm_core::buffer::CharPos0::new(key.window_start.max(0) as usize);
                            let view =
                                crate::neovm_bridge::BorrowedLayoutBuffer::for_window_with_symbols(
                                    buffer,
                                    evaluator.variables(),
                                    start,
                                    1,
                                    crate::display_property::DisplayPropertyTarget::Graphical,
                                    evaluator.symbol_mode(),
                                )
                                .with_window_display_table(
                                    evaluator.frame_manager().window_display_table(
                                        neovm_core::window::WindowId(params.window_id as u64),
                                    ),
                                );
                            if let Some(face_line) =
                                crate::buffer_source::window_render::shorter_face_line_at_window_start(
                                    &view,
                                    params.window_id as u64,
                                    start,
                                    default_resolved,
                                    self.font_sizing,
                                    metrics,
                                )
                            {
                                geometry.widen_body_for_shorter_face(face_line);
                            }
                        }
                        if let Some((replay, faces, sources)) =
                            self.prepared_viewports.complete_forward_scroll(
                                frame_id,
                                DisplayWindowId::new(params.window_id),
                                key,
                                prefix,
                                geometry,
                                &committed_face_arena,
                                params.force_start,
                                prefix_sources,
                            )
                        {
                            if let Some(sources) = sources {
                                lisp_ledger
                                    .replay_sources
                                    .insert(DisplayWindowId::new(params.window_id), sources);
                            }
                            cursor_only = Some(replay);
                            prepared_faces = Some(faces);
                            scroll = None;
                        }
                    }
                }
                // An edit above a row, or another window start, can turn the
                // paragraph of a row whose own text is the same.
                if !body_is_unchanged {
                    let origin = WindowTextOrigin::of_params(params);
                    let page_holds = cursor_only.as_ref().is_none_or(|replay| {
                        let start = usize::try_from(replay.window_start).unwrap_or(0);
                        RowDirections::begin(
                            evaluator,
                            WindowTextOrigin {
                                start: neovm_core::buffer::CharPos0::new(start),
                                ..origin
                            },
                        )
                        .hold_for(evaluator, replay.body_rows.iter().map(|(_, row)| &**row))
                    });
                    let scroll_holds = scroll.as_ref().is_none_or(|replay| {
                        RowDirections::hold_for_scroll(evaluator, params, replay)
                    });
                    if !page_holds || !scroll_holds {
                        cursor_only = None;
                        scroll = None;
                        is_edit = false;
                        if prepared_faces.take().is_some() {
                            lisp_ledger
                                .replay_sources
                                .remove(&DisplayWindowId::new(params.window_id));
                        }
                    }
                }
                // A cursor-only decline or edit can discover a new viewport
                // while measuring. Admit all retained row faces in Phase A
                // so a later scroll continuation can reuse any of those rows
                // -- but only while a continuation could reuse them at all:
                // after a face/font/display change their IDs name stale
                // realizations of faces the fresh walk re-realizes.
                let scroll_continuation_faces = (cursor_only.is_none()
                    && (scroll.is_none() || is_edit))
                    .then(|| {
                        self.retained_window_matrices
                            .get(&DisplayWindowId::new(params.window_id))
                    })
                    .flatten()
                    .and_then(|previous| {
                        previous
                            .continuation_candidate_rows(key)
                            .map(|rows| (previous.face_generation, rows))
                    });
                let tall_point_row_temp_scroll_step = !is_edit
                    && !params.force_start
                    && self
                        .retained_window_matrices
                        .get(&DisplayWindowId::new(params.window_id))
                        .is_some_and(|previous| previous.is_cursor_movement_eligible(key));
                window_plans.push(IncrementalWindowPlan {
                    prepared_faces,
                    gnu_skip: None,
                    cursor_only,
                    scroll,
                    is_edit,
                    tall_point_row_temp_scroll_step,
                    retry_admitted_faces: None,
                    scroll_continuation_faces,
                });
            }

            // Admit all prior-frame face identities as one atomic batch before
            // the tab bar or any window can mint fresh IDs. A stale retained
            // generation invalidates every fast path for this attempt.
            if let Err(error) = admit_retained_frame_faces(
                &mut window_plans,
                &mut face_attempt,
                &committed_face_arena,
            ) {
                tracing::warn!(
                    ?error,
                    "discarding incremental frame plans with stale retained faces"
                );
                for plan in &mut window_plans {
                    plan.disable_reuse();
                }
            }

            // GNU calls `redisplay_tab_bar` from inside `redisplay_window`
            // (`src/xdisp.c:21530`) after `set_buffer_internal_1` (`:20555`),
            // so `overline-margin` reflects the frame's selected window buffer.
            let selected_window_id = evaluator
                .frame_manager()
                .get(frame_id)
                .and_then(|frame| frame.selected_window())
                .map(|win| win.id().0 as i64);
            let tab_bar_overline_margin = selected_window_id
                .and_then(|win_id| {
                    window_params_list
                        .iter()
                        .find(|params| params.window_id == win_id)
                })
                .or_else(|| window_params_list.iter().find(|params| params.selected))
                .map(|params| params.overline_margin)
                .unwrap_or(frame_params.overline_margin);
            let mut tab_bar_band_emitted = false;
            let tab_bar_render = built_tab_bar.and_then(|tab_bar| match tab_bar {
                TabBarBuild::NoItems => Some(TabBarRender::Empty),
                TabBarBuild::Items(tab_bar) => self.render_frame_tab_bar_rust(
                    evaluator,
                    &face_resolver,
                    &frame_params,
                    tab_bar_overline_margin,
                    tab_bar_height,
                    presentation_id,
                    tab_bar,
                    &face_attempt,
                    pending_sync_images_for_walk(
                        layout_walk_purpose,
                        Some(&self.pending_sync_images),
                    ),
                ),
            });
            // GNU `redisplay_tab_bar` (xdisp.c:15020-15069) measures the
            // desired tab-bar string; an empty one (`tab-bar-format` nil)
            // measures 0 px, and unless `auto-resize-tab-bars` is `grow-only`
            // the GUI hook shrinks the bar to it (`x_change_tab_bar_height`,
            // xfns.c, also stores `tab-bar-lines` 0). A TTY frame keeps its
            // reserved row; see the empty-band painter below.
            let measured_tab_bar_height = match tab_bar_render {
                Some(TabBarRender::Measured(height)) => {
                    tab_bar_band_emitted = true;
                    Some(height)
                }
                Some(TabBarRender::Empty)
                    if window_system.is_some() && !auto_resize_tab_bars_grow_only(evaluator) =>
                {
                    Some(0.0)
                }
                Some(TabBarRender::Empty) | None => None,
            };
            if window_system.is_some()
                && let Some(actual_tab_bar_height) = measured_tab_bar_height
            {
                if actual_tab_bar_height != tab_bar_height
                    && attempt_mode == FrameAttemptMode::Converging
                {
                    let request = FrameRelayoutRequest::FrameTabBar {
                        assumed_height: tab_bar_height,
                        measured_height: actual_tab_bar_height,
                    };
                    match self.decide_frame_relayout(
                        &mut layout_coordinator,
                        evaluator,
                        frame_id,
                        purpose,
                        attempt_mode,
                        &mut frame_window_end_attempts,
                        presentation_id,
                        request,
                    ) {
                        RelayoutDecision::Retry => {
                            let chrome_changed = evaluator
                                .frame_manager_mut()
                                .get_mut(frame_id)
                                .is_some_and(|frame| {
                                    apply_measured_tab_bar_height(frame, actual_tab_bar_height)
                                        && frame.effective_window_system().is_some()
                                });
                            if chrome_changed {
                                evaluator.note_gui_chrome_height_changed();
                            }
                            continue 'frame_layout;
                        }
                        RelayoutDecision::EnterExhaustionSnapshot => {
                            let chrome_changed = evaluator
                                .frame_manager_mut()
                                .get_mut(frame_id)
                                .is_some_and(|frame| {
                                    apply_measured_tab_bar_height(frame, actual_tab_bar_height)
                                        && frame.effective_window_system().is_some()
                                });
                            if chrome_changed {
                                evaluator.note_gui_chrome_height_changed();
                            }
                            attempt_mode = FrameAttemptMode::ExhaustionSnapshot;
                            continue 'frame_layout;
                        }
                        RelayoutDecision::Abort { settle_no_safe } => {
                            return FrameLayoutInnerOutcome::Aborted { settle_no_safe };
                        }
                    }
                }
            }
            // GNU `display_tab_bar` (`src/xdisp.c:21546-21547,14671-14761`):
            // on a TTY frame (`!FRAME_WINDOW_P (f)`), a reserved tab-bar row
            // (`FRAME_TAB_BAR_LINES (f) > 0`) is always painted with
            // `TAB_BAR_FACE_ID` across `0..FRAME_COLS (f)`, even when
            // `tab-bar-format` is nil or renders no glyphs. GUI frames keep
            // their separate `redisplay_tab_bar` path.
            if !tab_bar_band_emitted
                && prepared_gui_chrome.is_some()
                && window_system.is_none()
                && tab_bar_height > 0.0
            {
                self.render_empty_tty_tab_bar_rust(
                    evaluator,
                    &face_resolver,
                    &frame_params,
                    tab_bar_overline_margin,
                    tab_bar_height,
                    &face_attempt,
                );
            }

            tracing::debug!(
                "layout_frame_rust: {}x{} char={}x{} windows={}",
                frame_params.width,
                frame_params.height,
                frame_params.char_width,
                frame_params.char_height,
                window_params_list.len()
            );

            let tab_bar_ran = tab_bar_render.is_some();
            // --- Phase B (per-window layout; single-threaded today) ---
            for (window_index, (planned_params, mut plan)) in
                window_params_list.iter().zip(window_plans).enumerate()
            {
                let window_id = neovm_core::window::WindowId(planned_params.window_id as u64);
                let Some(window_path) = window_paths.get(&window_id) else {
                    let request = FrameRelayoutRequest::LogicalInputsChanged {
                        window_id: DisplayWindowId::new(planned_params.window_id),
                    };
                    request_frame_relayout!('frame_layout, request);
                };
                let mut live_inputs = LiveWindowLayoutInputs {
                    frame: frame_params.clone(),
                    window: planned_params.clone(),
                    source: window_sources[window_index],
                    main_area,
                    divider_corner: window_layout_inputs[window_index].0.divider_corner,
                };

                // Earlier leaves may have evaluated arbitrary mode/header-line
                // Lisp. Recollect before this leaf and retain the Phase-A plan
                // only if its complete typed key still matches. This target-
                // only projection is O(tree depth); a full-frame bridge walk
                // here would be O(windows) per leaf. Synchronous queries have
                // no earlier leaves and retain their exact-start projection.
                // When window 0 runs with no tab-bar Lisp having executed since
                // Phase A, its Phase-A projection and `RetainedWindowKey` are
                // already live.
                let mut live_key_from_phase_a = false;
                if query_window.is_none() {
                    if window_index == 0 && !tab_bar_ran {
                        if minibuffer_measurement_needs_begv
                            && matches!(
                                window_position_publication(
                                    evaluator,
                                    &live_inputs.window,
                                    layout_walk_purpose,
                                    live_inputs.source,
                                ),
                                WindowPositionPublication::RedisplayMinibufferMeasurement
                            )
                        {
                            live_inputs.window.window_start = live_inputs.window.buffer_begv;
                            live_inputs.window.previous_visible_end = None;
                            live_inputs.window.force_start = false;
                        } else {
                            live_key_from_phase_a = true;
                        }
                    } else {
                        let Some(current) = collect_live_window_layout_inputs(
                            evaluator,
                            frame_id,
                            window_id,
                            window_path,
                            default_metrics.map(|metrics| metrics.ascent),
                            self.font_sizing,
                            &window_chrome_metrics,
                            position_chrome_override,
                            layout_walk_purpose,
                            super::neovm_bridge::WindowParamsFaceResolver::VerifyShared(
                                &face_resolver,
                            ),
                            None,
                            Some(&self.pending_sync_images),
                        ) else {
                            let request = FrameRelayoutRequest::LogicalInputsChanged {
                                window_id: DisplayWindowId::new(planned_params.window_id),
                            };
                            request_frame_relayout!('frame_layout, request);
                        };
                        live_inputs = current;
                        // GNU's preliminary resize-mini-window walk intentionally
                        // measures from BEGV. Reapply that typed projection only
                        // after classifying the freshly recollected leaf, so Lisp
                        // from an earlier sibling can turn measurement on or off.
                        if minibuffer_measurement_needs_begv
                            && matches!(
                                window_position_publication(
                                    evaluator,
                                    &live_inputs.window,
                                    layout_walk_purpose,
                                    live_inputs.source,
                                ),
                                WindowPositionPublication::RedisplayMinibufferMeasurement
                            )
                        {
                            live_inputs.window.window_start = live_inputs.window.buffer_begv;
                            live_inputs.window.previous_visible_end = None;
                            live_inputs.window.force_start = false;
                        }
                    }
                }
                let mut position_publication = window_position_publication(
                    evaluator,
                    &live_inputs.window,
                    layout_walk_purpose,
                    live_inputs.source,
                );
                let mut window_geometry = WindowFrameGeometryRequest::new(
                    &live_inputs.window,
                    &live_inputs.frame,
                    live_inputs.main_area,
                    live_inputs.divider_corner,
                )
                .resolve();
                let mut layout_box = WindowLayoutBox::resolve(
                    &live_inputs.window,
                    WindowChromeMetrics::from_params(&live_inputs.window),
                    WindowDividerLayout::resolve(
                        &live_inputs.window,
                        &live_inputs.frame,
                        window_geometry,
                    ),
                );
                if let Some(measured) = position_chrome
                    && measured
                        .validate_owner(frame_id, &live_inputs.window)
                        .is_err()
                {
                    evaluator.retire_interaction_presentation(presentation_id);
                    self.reset_frame_attempt_state();
                    return FrameLayoutInnerOutcome::Aborted {
                        settle_no_safe: false,
                    };
                }
                let live_key = if !presentation_mode.tracks_retained_keys() {
                    crate::buffer_source::render_attempt::WindowRetentionKey::InertQuery
                } else if live_key_from_phase_a {
                    #[cfg(debug_assertions)]
                    {
                        if let crate::buffer_source::render_attempt::WindowRetentionKey::Retained(
                            ref phase_a_key,
                        ) = retained_keys[window_index].1
                        {
                            let fresh_key = RetainedWindowKey::from_params_uncounted(
                                &live_inputs.window,
                                layout_box,
                                evaluator,
                            );
                            debug_assert!(
                                phase_a_key.same_inputs_for_debug_assert(&fresh_key),
                                "window-0 Phase-A retained key diverged from live inputs:\n  phase_a={:?}\n  fresh={:?}",
                                phase_a_key,
                                fresh_key,
                            );
                        }
                    }
                    retained_keys[window_index].1.clone()
                } else {
                    crate::buffer_source::render_attempt::WindowRetentionKey::Retained(
                        RetainedWindowKey::from_params(&live_inputs.window, layout_box, evaluator),
                    )
                };
                if let Some(skip) = plan.gnu_skip.take() {
                    let live_buf_id = neovm_core::buffer::BufferId(live_inputs.window.buffer_id);
                    let retained_chrome = skip.retained_chrome_metrics.metrics();
                    let retained_layout_box = WindowLayoutBox::resolve(
                        &live_inputs.window,
                        retained_chrome,
                        WindowDividerLayout::resolve(
                            &live_inputs.window,
                            &live_inputs.frame,
                            window_geometry,
                        ),
                    );
                    let skip_still_valid = matches!(
                        &live_key,
                        crate::buffer_source::render_attempt::WindowRetentionKey::Retained(key)
                            if RetainedWindowKey::gnu_no_redisplay_eligible(&skip.retained_key, key)
                    ) && !live_inputs.window.force_start
                        && evaluator.gnu_window_needs_no_redisplay(frame_id, window_id)
                        && skip.retained_accuracy.redisplay_optimizations
                            == evaluator.prevent_redisplay_optimizations_revision(live_buf_id)
                        && evaluator
                            .buffer_manager()
                            .get(live_buf_id)
                            .is_some_and(|buf| buf.is_modified() == skip.chrome_modified_flag)
                        && retained_layout_box.regions() == skip.display_snapshot.regions;
                    if skip_still_valid {
                        let mut retained_params = live_inputs.window.clone();
                        retained_params.tab_line_height = retained_chrome.tab_line_height;
                        retained_params.header_line_height = retained_chrome.header_line_height;
                        retained_params.mode_line_height = retained_chrome.mode_line_height;
                        let wid = DisplayWindowId::new(retained_params.window_id);
                        let _window_face_scope =
                            face_resolver.enter_window_scope(Vec::new(), Some(window_id.0));
                        let (blank_faces, line_number_field) = {
                            let sources =
                                evaluator.buffer_manager().get(live_buf_id).map(|buffer| {
                                    let view =
                                        crate::neovm_bridge::BorrowedLayoutBuffer::for_window_with_symbols(
                                            buffer,
                                            evaluator.variables(),
                                            neovm_core::buffer::CharPos0::new(0),
                                            0,
                                            if retained_params.window_system {
                                                crate::display_property::DisplayPropertyTarget::Graphical
                                            } else {
                                                crate::display_property::DisplayPropertyTarget::Terminal
                                            },
                                            evaluator.symbol_mode(),
                                        )
                                        .with_window_display_table(
                                            evaluator.frame_manager().window_display_table(window_id),
                                        );
                                    let text =
                                        crate::display_row::face_environment::FrameFaces::new(
                                            &face_resolver,
                                        )
                                        .for_window(&view)
                                        .resolve_fixed_face(
                                            neovm_core::emacs_core::intern::WellKnown::Default,
                                        );
                                    let margin =
                                        crate::display_face_policy::WindowMarginFaceSource::of_window(
                                            &face_resolver,
                                            &view,
                                            &retained_params,
                                        );
                                    (text, margin)
                                });
                            let blank_faces = sources.map(|(text, margin)| {
                                use crate::neovm_bridge::FaceServices as _;
                                let text = face_resolver.realized_for_display(text, evaluator);
                                let text =
                                    crate::display_face_policy::EffectiveWindowDefaultFace::resolve(
                                        &face_resolver,
                                        &text,
                                        &mut face_attempt,
                                    );
                                crate::display_face_policy::WindowBlankFaces::realize(
                                    text,
                                    margin,
                                    &face_resolver,
                                    evaluator,
                                    &mut face_attempt,
                                )
                            });
                            let line_number_field = (skip.display_snapshot.line_number_cols > 0)
                                .then(|| {
                                    LineNumberFieldWidth::measured(
                                        skip.display_snapshot.line_number_cols as f32
                                            * retained_params.char_width,
                                    )
                                })
                                .flatten();
                            (blank_faces, line_number_field)
                        };
                        crate::window_output::begin_text_window_output(
                            self.frame_output.text_window_output_target(),
                            crate::window_output::TextWindowOutputBegin {
                                window_id: retained_params.window_id as u64,
                                rows: skip.matrix_nrows,
                                cols: skip.matrix_ncols,
                                bounds: retained_params.bounds,
                                text_bounds: retained_params.text_bounds,
                                text_clip_bounds: retained_layout_box.body(),
                                selected: retained_params.selected,
                                row_capacity:
                                    crate::output::window_request::OutputWindowRowCapacity::Fixed,
                                bidi_paragraph_directions: skip
                                    .retained_key
                                    .bidi_paragraph_directions,
                                text_geometry_units: if retained_params.window_system {
                                    neomacs_display_protocol::glyph_matrix::TextGeometryUnits::Pixels
                                } else {
                                    neomacs_display_protocol::glyph_matrix::TextGeometryUnits::TerminalCells
                                },
                                terminal_border:
                                    crate::output::window_request::TerminalBorderColumn::for_window(
                                        window_geometry.reserve_terminal_right_border_col,
                                    ),
                                content_kind: skip.display_snapshot.content_kind,
                            },
                        );
                        if let Some(eff) = blank_faces.as_ref().map(|faces| faces.text())
                            && eff.face_id() != FaceId::new(0)
                            && retained_layout_box.body().height > 0.0
                        {
                            let mut output = self.frame_output.text_window_output_target();
                            let bound = output
                                .builder()
                                .bind_resolved_face(eff.face_id(), eff.face());
                            output.install_resolved_face(&bound, None);
                            output.builder().add_output_face_fill(
                                neomacs_display_protocol::glyph_matrix::FaceFillItem {
                                    window_id: wid,
                                    row_role:
                                        neomacs_display_protocol::frame_glyphs::GlyphRowRole::Text,
                                    clip_rect: Some(retained_params.bounds),
                                    bounds: Rect::new(
                                        retained_params.bounds.x,
                                        retained_layout_box.body().y,
                                        retained_params.bounds.width,
                                        retained_layout_box.body().height,
                                    ),
                                    face_id: eff.face_id(),
                                },
                            );
                        }
                        if let Some(faces) = blank_faces.as_ref() {
                            faces.margin().publish(
                                &mut self.frame_output.text_window_output_target(),
                                &retained_params,
                                &retained_layout_box,
                            );
                        }
                        let mut reused_chrome_rows = 0usize;
                        for (idx, row) in skip.rows {
                            if RetainedWindowMatrix::is_chrome_role(row.role) {
                                reused_chrome_rows += 1;
                            }
                            self.frame_output
                                .text_window_output_target()
                                .builder()
                                .install_finalized_output_row(idx, row);
                        }
                        if reused_chrome_rows > 0 {
                            crate::neovm_bridge::CHROME_ROWS_REUSED.fetch_add(
                                reused_chrome_rows,
                                std::sync::atomic::Ordering::Relaxed,
                            );
                        }
                        let window_start_lisp = crate::coords::layout_i64_char_pos_to_lisp_char_pos(
                            skip.retained_key.window_start,
                        );
                        let buffer_z_lisp = crate::coords::layout_i64_char_pos_to_lisp_char_pos(
                            skip.retained_key.buffer_size,
                        );
                        let window_end_lisp = skip
                            .display_snapshot
                            .window_end_record
                            .map(|record| record.charpos_from_z(buffer_z_lisp))
                            .unwrap_or(window_start_lisp);
                        crate::window_output::record_text_window_display_range(
                            self.frame_output.text_window_output_target(),
                            crate::window_output::TextWindowDisplayRange {
                                window_id: retained_params.window_id as u64,
                                window_start: window_start_lisp,
                                window_end: window_end_lisp,
                            },
                        );
                        if let Some(cursor) = skip.presented_cursor {
                            crate::window_output::install_retained_window_cursor(
                                self.frame_output.text_window_output_target(),
                                cursor,
                                retained_params.cursor_role,
                            );
                        }
                        crate::window_output::close_text_window_output(
                            self.frame_output.text_window_output_target(),
                        );
                        self.frame_output
                            .render_window_info(WindowFrameInfoRenderRequest::new(
                                &retained_params,
                                live_window_frame_metadata(evaluator, live_buf_id),
                                line_number_field,
                            ));
                        if let Some(buffer) = evaluator.buffer_manager().get(live_buf_id) {
                            let view =
                                crate::neovm_bridge::BorrowedLayoutBuffer::for_window_with_symbols(
                                    buffer,
                                    evaluator.variables(),
                                    neovm_core::buffer::CharPos0::new(0),
                                    0,
                                    if retained_params.window_system {
                                        crate::display_property::DisplayPropertyTarget::Graphical
                                    } else {
                                        crate::display_property::DisplayPropertyTarget::Terminal
                                    },
                                    evaluator.symbol_mode(),
                                )
                                .with_window_display_table(
                                    evaluator.frame_manager().window_display_table(window_id),
                                );
                            self.publish_window_fringe_backgrounds(
                                &view,
                                &face_resolver,
                                &retained_layout_box,
                            );
                        }
                        self.window_snapshots
                            .push(WindowPresentationSnapshot::LiveWindow(
                                skip.display_snapshot,
                            ));
                        self.verbatim_body_replays
                            .insert(wid, VerbatimBodyReplayKind::CursorOnly);
                        self.gnu_skipped_window_ids.insert(wid);
                        window_chrome_metrics.insert(wid, skip.retained_chrome_metrics);
                        retained_keys[window_index] = (
                            wid,
                            crate::buffer_source::render_attempt::WindowRetentionKey::Retained(
                                skip.retained_key,
                            ),
                        );
                        if let Some(snapshot) = self
                            .window_snapshots
                            .iter()
                            .map(WindowPresentationSnapshot::display_snapshot)
                            .find(|snapshot| {
                                snapshot.window_id.0 as i64 == retained_params.window_id
                            })
                        {
                            debug_assert_eq!(
                                snapshot.cell_origin.column().get(),
                                retained_params.left_col
                            );
                            debug_assert_eq!(
                                snapshot.cell_origin.line().get(),
                                retained_params.top_line
                            );
                            if snapshot.regions_materialized {
                                debug_assert_eq!(snapshot.regions, retained_layout_box.regions());
                            }
                            self.frame_output.publish_window_geometry(
                                retained_params.window_id,
                                retained_params.left_col,
                                retained_params.top_line,
                                &snapshot.regions,
                                snapshot.regions_materialized,
                            );
                        }
                        if let FramePresentationState::Live {
                            previous_visual_history,
                            pending_frame_navigation,
                        } = &presentation_state
                        {
                            let pending_window_navigation = evaluator
                                .frame_manager()
                                .pending_window_navigation_intent(window_id);
                            let transition_mode = if pending_frame_navigation.is_some() {
                                WindowContentTransitionMode::SuppressedByFrameNavigation {
                                    superseded_navigation: pending_window_navigation
                                        .map(|intent| intent.direction()),
                                }
                            } else {
                                WindowContentTransitionMode::PerWindow {
                                    navigation: pending_window_navigation
                                        .map(|intent| intent.direction()),
                                }
                            };
                            let navigation_observation = self
                                .render_latest_window_output_info_effects(
                                    previous_visual_history,
                                    &mut curr_window_infos,
                                    transition_mode,
                                );
                            if let Some(direction) =
                                navigation_observation.direction_to_acknowledge()
                                && let Some(intent) = pending_window_navigation
                            {
                                debug_assert_eq!(direction, intent.direction());
                                observed_window_navigation_intents.push((window_id, intent));
                            }
                        }
                        if let Some(info) =
                            self.latest_output_window_info(retained_params.window_id)
                        {
                            self.render_window_output_decorations(
                                &retained_params,
                                &live_inputs.frame,
                                window_geometry,
                                &info,
                                retained_layout_box.divider_paint(),
                                blank_faces.as_ref(),
                                &face_resolver,
                                &face_attempt,
                            );
                        }
                        continue;
                    }
                    // Sibling Lisp woke this window during Phase B; rebuild normally.
                    plan.disable_reuse();
                } else if retained_keys[window_index].1 != live_key {
                    plan.disable_reuse();
                }
                let mut consumed_force_start = live_inputs.window.force_start;
                let params = &live_inputs.window;
                tracing::debug!(
                    "layout window: id={} buf={} bounds=({:.0},{:.0},{:.0},{:.0}) mini={} selected={} mode_line_h={:.0}",
                    params.window_id,
                    params.buffer_id,
                    params.bounds.x,
                    params.bounds.y,
                    params.bounds.width,
                    params.bounds.height,
                    params.is_minibuffer(),
                    params.selected,
                    params.mode_line_height,
                );

                if plan.prepared_faces.is_some() {
                    self.prepared_window_ids
                        .insert(DisplayWindowId::new(params.window_id));
                }
                // A point move or face-overlay edit can discover a new viewport
                // while measuring. A later scroll continuation may only reuse
                // faces already admitted by Phase A; fresh face IDs have been
                // allocated by now, so never admit more retained IDs here.
                let retry_retained_faces = plan.retry_admitted_faces.take().map(|faces| {
                    debug_assert!(faces.is_sorted());
                    (plan.retained_face_generation(), faces)
                });
                // Phase A already admitted these rows' faces. Only the generation
                // is needed to validate a continuation; release the rows now.
                let retry_continuation_generation = plan
                    .scroll_continuation_faces
                    .take()
                    .map(|(generation, _)| generation);
                let mut cursor_only_replay = plan.cursor_only.take();
                let mut scroll_replay = plan.scroll.take();
                let mut is_edit = plan.is_edit;
                let mut precomputed_leaf_key = match live_key {
                    crate::buffer_source::render_attempt::WindowRetentionKey::Retained(key) => {
                        WindowRetentionPolicy::Retained(Some(key))
                    }
                    crate::buffer_source::render_attempt::WindowRetentionKey::InertQuery => {
                        WindowRetentionPolicy::InertQuery
                    }
                };
                let mut tall_point_row_temp_scroll_step = plan.tall_point_row_temp_scroll_step;
                let mut tall_point_row_settled = false;
                let mut tall_point_row_initial_extra: i64 = 0;
                let mut visibility_retry_budget = if query_window.is_some()
                    || layout_walk_purpose == WindowLayoutWalkPurpose::Snapshot
                {
                    0
                } else {
                    MAX_WINDOW_VISIBILITY_RETRIES
                };
                let mut viewport_retry_phase = if let Some(measurement) = self
                    .maybe_begin_continuation_window_start_snap(
                        evaluator,
                        &live_inputs.window,
                        purpose,
                        attempt_mode,
                    ) {
                    // GNU `src/xdisp.c:20585`: `current_matrix_up_to_date_p = false`
                    // when snapping a continuation-line window start.
                    cursor_only_replay = None;
                    scroll_replay = None;
                    is_edit = false;
                    ViewportResolutionPhase::ContinuationSnap(measurement)
                } else {
                    ViewportResolutionPhase::Resolve
                };
                let mut overlay_view_full = false;
                let mut overlay_view_stale_retries: u8 = 0;
                let mut overlay_view_force_captured = false;
                // Automatic-composition resolution range widened by the
                // previous attempt's post-walk coverage check, if any
                // (`None` = the normal visible-range pass). `(0, usize::MAX)`
                // resolves every span the snapshot captured.
                let mut automatic_composition_resolve: Option<(usize, usize)> = None;
                let mut prepass_recollect = PrepassRecollectState::Fresh;
                let allow_prepass_recollect = purpose == LayoutPurpose::Redisplay
                    && attempt_mode == FrameAttemptMode::Converging;
                let capture_chrome_for_exhaustion = attempt_mode == FrameAttemptMode::Converging
                    && layout_coordinator.retry_count() > 0;
                enum WindowLoopExit {
                    Completed {
                        outcome: WindowLayoutOutcome,
                        produced_key: Option<RetainedWindowKey>,
                        reused_body_face_ids: Option<std::sync::Arc<[FaceId]>>,
                    },
                    Aborted(FrameLayoutInnerOutcome),
                    Relayout(FrameRelayoutRequest),
                    /// Whole-frame face invalidation. The only producer is
                    /// `LeafLayoutAttempt::ForceStartFaceInputsChanged`, and it is
                    /// the only exit that sets `FaceResolverRefresh::Required`, so
                    /// the GUI resolver/arena refresh has exactly one entry point.
                    /// TTY face relayouts use `Relayout` and rebuild their resolver
                    /// from the count mismatch without needing `Required`.
                    FaceRelayout {
                        before: u64,
                        after: u64,
                    },
                }
                let mut saved_force_start_point: Option<
                    neovm_core::emacs_core::eval::ForceStartSavedBufferPoint,
                > = None;
                // Run the per-window retry loop inside a closure returning
                // `WindowLoopExit` so it is structurally impossible for a
                // `return` or `?` inside the loop to bypass restoring
                // `saved_force_start_point` immediately afterward.
                let window_loop_exit: WindowLoopExit = (|| loop {
                    // A leaf hook/visibility continuation can re-enter this
                    // loop without visiting the outer transaction restart.
                    // Reject before rendering any stale logical face sources.
                    let current_face_change_count = evaluator.face_change_count();
                    if attempt_mode == FrameAttemptMode::Converging
                        && face_resolver.has_tty_realization()
                        && current_face_change_count != resolver_face_change_count
                    {
                        let request = FrameRelayoutRequest::FaceRealizationInputsChanged {
                            before: resolver_face_change_count,
                            after: current_face_change_count,
                        };
                        break WindowLoopExit::Relayout(request);
                    }
                    let bound_faces = face_services.bind(&face_resolver);
                    let output_checkpoint =
                        self.frame_output
                            .capture_leaf_attempt_checkpoint(DisplayWindowId::new(
                                live_inputs.window.window_id,
                            ));
                    let cursor_checkpoint = leaf_cursor_checkpoint::LeafCursorCheckpoint::capture(
                        evaluator, frame_id, window_id,
                    );
                    let attempt = self.layout_window_rust(
                        evaluator,
                        frame_id,
                        &live_inputs.window,
                        &live_inputs.frame,
                        &layout_box,
                        bound_faces.services(),
                        window_geometry.reserve_terminal_right_border_col,
                        visibility_retry_budget,
                        viewport_retry_phase.clone(),
                        overlay_view_full,
                        overlay_view_force_captured,
                        automatic_composition_resolve,
                        cursor_only_replay.take(),
                        scroll_replay.take(),
                        retry_retained_faces.as_ref(),
                        retry_continuation_generation,
                        is_edit,
                        tall_point_row_temp_scroll_step,
                        tall_point_row_settled,
                        tall_point_row_initial_extra,
                        position_publication,
                        position_chrome.is_none()
                            && !chrome_remeasured
                                .contains(&DisplayWindowId::new(live_inputs.window.window_id)),
                        lisp_ledger,
                        attempt_topology_generation,
                        &face_attempt,
                        attempt_mode,
                        allow_prepass_recollect,
                        capture_chrome_for_exhaustion,
                        &mut prepass_recollect,
                        precomputed_leaf_key.take_for_attempt(),
                        &mut saved_force_start_point,
                    );
                    // Every in-leaf continuation passes this boundary, including
                    // implicit loop re-entry after Retry/Effect. The closed row
                    // grid and paint/cursor artifacts remain speculative until
                    // the post-walk checks accept this attempt.
                    if !matches!(&attempt, LeafLayoutAttempt::Completed { .. }) {
                        self.frame_output
                            .restore_leaf_attempt_checkpoint(output_checkpoint);
                    }
                    let accepted = matches!(
                        &attempt,
                        LeafLayoutAttempt::Completed {
                            outcome: WindowLayoutOutcome::Stable { .. }
                                | WindowLayoutOutcome::Skipped,
                            ..
                        }
                    );
                    if !accepted && let Some(checkpoint) = cursor_checkpoint {
                        checkpoint.restore(evaluator, frame_id, window_id);
                    }
                    match attempt {
                        LeafLayoutAttempt::Completed {
                            outcome,
                            window_end_attempt,
                            snapshot,
                            produced_key,
                            reused_body_face_ids,
                        } => {
                            if accepted {
                                self.window_snapshots.extend(snapshot);
                            }
                            frame_window_end_attempts.stage(window_end_attempt);
                            break WindowLoopExit::Completed {
                                outcome,
                                produced_key,
                                reused_body_face_ids,
                            };
                        }
                        LeafLayoutAttempt::Retry(retry) => {
                            // Same-inputs continuation: the attempt committed a
                            // new window start (or point) and asks for one more
                            // bounded attempt.  Do not re-collect live inputs —
                            // the retry carries the exact params the recursive
                            // call site used to build. Reclassify a committed
                            // scroll against those inputs only when its faces
                            // are a subset of the original admitted plan.
                            // Same-start failures still retry without reuse.
                            if matches!(
                                retry.viewport_resolution,
                                ViewportResolutionPhase::Commit(_)
                            ) && retry.params.window_start != live_inputs.window.window_start
                                && let Some(replay) = {
                                    let retry_key = RetainedWindowKey::from_params(
                                        &retry.params,
                                        layout_box,
                                        evaluator,
                                    );
                                    self.build_scroll_replay(&retry.params, &retry_key, evaluator)
                                        .filter(|replay| {
                                            RowDirections::hold_for_scroll(
                                                evaluator,
                                                &retry.params,
                                                replay,
                                            )
                                        })
                                }
                            {
                                // Edit retries must stay within their Phase A
                                // admission union. Other continuations reuse the
                                // matrix whose enabled rows were all admitted,
                                // so matching its generation is sufficient.
                                if Self::scroll_replay_faces_admitted(
                                    &replay,
                                    retry_retained_faces.as_ref(),
                                    retry_continuation_generation,
                                ) {
                                    scroll_replay = Some(replay);
                                }
                            }
                            if retry.params.window_start != live_inputs.window.window_start {
                                tall_point_row_temp_scroll_step = false;
                                if !retry.tall_point_row_settled
                                    && !matches!(
                                        viewport_retry_phase,
                                        ViewportResolutionPhase::ContinuationSnap(_)
                                    )
                                {
                                    tall_point_row_initial_extra = 1;
                                }
                            }
                            tall_point_row_settled |= retry.tall_point_row_settled;
                            consumed_force_start |= retry.params.force_start;
                            live_inputs.window = retry.params;
                            visibility_retry_budget = retry.remaining_visibility_retries;
                            viewport_retry_phase = retry.viewport_resolution;
                            is_edit = false;
                        }
                        LeafLayoutAttempt::ForceStartFaceInputsChanged { before, after } => {
                            if evaluator.has_mode_line_display_flow()
                                || evaluator.redisplay_hook_flow_pending()
                            {
                                frame_window_end_attempts.reject_all(evaluator);
                                evaluator.retire_interaction_presentation(presentation_id);
                                break WindowLoopExit::Aborted(FrameLayoutInnerOutcome::Aborted {
                                    settle_no_safe: false,
                                });
                            }
                            break WindowLoopExit::FaceRelayout { before, after };
                        }
                        LeafLayoutAttempt::ForceStartHookDirtied => {
                            if evaluator.has_mode_line_display_flow()
                                || evaluator.redisplay_hook_flow_pending()
                            {
                                frame_window_end_attempts.reject_all(evaluator);
                                evaluator.retire_interaction_presentation(presentation_id);
                                break WindowLoopExit::Aborted(FrameLayoutInnerOutcome::Aborted {
                                    settle_no_safe: false,
                                });
                            }
                            let current_topology_generation =
                                evaluator.frame_manager().window_topology_generation();
                            if current_topology_generation != attempt_topology_generation {
                                let request = FrameRelayoutRequest::WindowTopologyChanged {
                                    before: attempt_topology_generation,
                                    after: current_topology_generation,
                                };
                                break WindowLoopExit::Relayout(request);
                            }
                            let Some(mut current) = collect_live_window_layout_inputs(
                                evaluator,
                                frame_id,
                                window_id,
                                window_path,
                                default_metrics.map(|metrics| metrics.ascent),
                                self.font_sizing,
                                &window_chrome_metrics,
                                position_chrome_override,
                                layout_walk_purpose,
                                super::neovm_bridge::WindowParamsFaceResolver::VerifyShared(
                                    &face_resolver,
                                ),
                                None,
                                Some(&self.pending_sync_images),
                            ) else {
                                let request = FrameRelayoutRequest::LogicalInputsChanged {
                                    window_id: DisplayWindowId::new(live_inputs.window.window_id),
                                };
                                break WindowLoopExit::Relayout(request);
                            };
                            // `force_start` has been consumed by this clamp
                            // (GNU `w->force_start = false`, src/xdisp.c:20725).
                            consumed_force_start = false;
                            current.window.force_start = false;
                            live_inputs = current;
                            window_geometry = WindowFrameGeometryRequest::new(
                                &live_inputs.window,
                                &live_inputs.frame,
                                live_inputs.main_area,
                                live_inputs.divider_corner,
                            )
                            .resolve();
                            layout_box = WindowLayoutBox::resolve(
                                &live_inputs.window,
                                WindowChromeMetrics::from_params(&live_inputs.window),
                                WindowDividerLayout::resolve(
                                    &live_inputs.window,
                                    &live_inputs.frame,
                                    window_geometry,
                                ),
                            );
                            position_publication = window_position_publication(
                                evaluator,
                                &live_inputs.window,
                                layout_walk_purpose,
                                live_inputs.source,
                            );
                            self.prepared_window_ids
                                .remove(&DisplayWindowId::new(live_inputs.window.window_id));
                            cursor_only_replay = None;
                            scroll_replay = None;
                            is_edit = false;
                            // Reset prepass state so a dirtying hook that edited
                            // the buffer after an earlier prepass gets a fresh
                            // prepass on the retry.
                            prepass_recollect = PrepassRecollectState::Fresh;
                            visibility_retry_budget = visibility_retry_budget.saturating_sub(1);
                            viewport_retry_phase = ViewportResolutionPhase::Resolve;
                            tall_point_row_settled = true;
                        }
                        LeafLayoutAttempt::OverlayViewUnusable(reason) => match reason {
                            crate::neovm_bridge::OverlayViewUnusable::Exhausted
                            | crate::neovm_bridge::OverlayViewUnusable::Underflow
                            | crate::neovm_bridge::OverlayViewUnusable::CategoryCaptureMissed => {
                                // The attempt read a subset of the buffer's
                                // overlays or bounded category plists outside
                                // its captured span. Discard it and retry once
                                // with the whole-buffer span, which cannot miss.
                                debug_assert!(
                                    !overlay_view_full,
                                    "whole-buffer overlay view reported exhaustion/underflow/category-miss"
                                );
                                if matches!(
                                    reason,
                                    crate::neovm_bridge::OverlayViewUnusable::CategoryCaptureMissed
                                ) {
                                    category_capture_retries += 1;
                                }
                                cursor_only_replay = None;
                                overlay_view_full = true;
                                continue;
                            }
                            crate::neovm_bridge::OverlayViewUnusable::Stale => {
                                // A Lisp callback mutated overlays while a live
                                // overlay view was active. Discard the attempt,
                                // refresh live inputs, retry once with a fresh
                                // live view, and fall back to a captured
                                // whole-buffer snapshot on a second stale hit
                                // so a mutating callback can never loop.
                                if evaluator.has_mode_line_display_flow() {
                                    frame_window_end_attempts.reject_all(evaluator);
                                    evaluator.retire_interaction_presentation(presentation_id);
                                    break WindowLoopExit::Aborted(
                                        FrameLayoutInnerOutcome::Aborted {
                                            settle_no_safe: false,
                                        },
                                    );
                                }
                                let current_topology_generation =
                                    evaluator.frame_manager().window_topology_generation();
                                if current_topology_generation != attempt_topology_generation {
                                    let request = FrameRelayoutRequest::WindowTopologyChanged {
                                        before: attempt_topology_generation,
                                        after: current_topology_generation,
                                    };
                                    break WindowLoopExit::Relayout(request);
                                }
                                let Some(mut current) = collect_live_window_layout_inputs(
                                    evaluator,
                                    frame_id,
                                    window_id,
                                    window_path,
                                    default_metrics.map(|metrics| metrics.ascent),
                                    self.font_sizing,
                                    &window_chrome_metrics,
                                    position_chrome_override,
                                    layout_walk_purpose,
                                    super::neovm_bridge::WindowParamsFaceResolver::VerifyShared(
                                        &face_resolver,
                                    ),
                                    None,
                                    Some(&self.pending_sync_images),
                                ) else {
                                    let request = FrameRelayoutRequest::LogicalInputsChanged {
                                        window_id: DisplayWindowId::new(
                                            live_inputs.window.window_id,
                                        ),
                                    };
                                    break WindowLoopExit::Relayout(request);
                                };
                                current.window.force_start |= consumed_force_start;
                                live_inputs = current;
                                window_geometry = WindowFrameGeometryRequest::new(
                                    &live_inputs.window,
                                    &live_inputs.frame,
                                    live_inputs.main_area,
                                    live_inputs.divider_corner,
                                )
                                .resolve();
                                layout_box = WindowLayoutBox::resolve(
                                    &live_inputs.window,
                                    WindowChromeMetrics::from_params(&live_inputs.window),
                                    WindowDividerLayout::resolve(
                                        &live_inputs.window,
                                        &live_inputs.frame,
                                        window_geometry,
                                    ),
                                );
                                position_publication = window_position_publication(
                                    evaluator,
                                    &live_inputs.window,
                                    layout_walk_purpose,
                                    live_inputs.source,
                                );
                                is_edit = false;
                                prepass_recollect = PrepassRecollectState::Fresh;
                                if overlay_view_stale_retries == 0 {
                                    overlay_view_stale_retries = 1;
                                } else {
                                    overlay_view_force_captured = true;
                                    overlay_view_full = true;
                                }
                                continue;
                            }
                        },
                        LeafLayoutAttempt::AutomaticCompositionUnresolved {
                            resolve_from,
                            resolve_through,
                        } => {
                            // The walk painted a composition the visible-range
                            // pass did not resolve. Discard the attempt and
                            // retry with the range widened to cover it; if that
                            // second pass still misses (a rule may change the
                            // walk's own extent), resolve every span the
                            // snapshot captured, which cannot miss.
                            automatic_composition_resolve =
                                Some(match automatic_composition_resolve {
                                    Some(_) => (0, usize::MAX),
                                    None => (resolve_from, resolve_through),
                                });
                            continue;
                        }
                        LeafLayoutAttempt::AbortedByFlow => {
                            frame_window_end_attempts.reject_all(evaluator);
                            evaluator.retire_interaction_presentation(presentation_id);
                            self.last_frame_display_state = None;
                            self.reset_frame_attempt_state();
                            break WindowLoopExit::Aborted(FrameLayoutInnerOutcome::Aborted {
                                settle_no_safe: false,
                            });
                        }
                        LeafLayoutAttempt::Effect(effect) => {
                            lisp_ledger.acknowledge_scroll_hook(&effect);
                            if let Err(flow) = effect.execute_inline(evaluator) {
                                evaluator.defer_redisplay_hook_flow(flow);
                                frame_window_end_attempts.reject_all(evaluator);
                                evaluator.retire_interaction_presentation(presentation_id);
                                self.last_frame_display_state = None;
                                self.reset_frame_attempt_state();
                                break WindowLoopExit::Aborted(FrameLayoutInnerOutcome::Aborted {
                                    settle_no_safe: false,
                                });
                            }
                            lisp_ledger
                                .acknowledge_live_hook_resume(evaluator, frame_id, window_id);
                            let current_topology_generation =
                                evaluator.frame_manager().window_topology_generation();
                            if current_topology_generation != attempt_topology_generation {
                                let request = FrameRelayoutRequest::WindowTopologyChanged {
                                    before: attempt_topology_generation,
                                    after: current_topology_generation,
                                };
                                break WindowLoopExit::Relayout(request);
                            }
                            let Some(mut current) = collect_live_window_layout_inputs(
                                evaluator,
                                frame_id,
                                window_id,
                                window_path,
                                default_metrics.map(|metrics| metrics.ascent),
                                self.font_sizing,
                                &window_chrome_metrics,
                                position_chrome_override,
                                layout_walk_purpose,
                                super::neovm_bridge::WindowParamsFaceResolver::VerifyShared(
                                    &face_resolver,
                                ),
                                None,
                                Some(&self.pending_sync_images),
                            ) else {
                                let request = FrameRelayoutRequest::LogicalInputsChanged {
                                    window_id: DisplayWindowId::new(live_inputs.window.window_id),
                                };
                                break WindowLoopExit::Relayout(request);
                            };
                            current.window.force_start |= consumed_force_start;
                            live_inputs = current;
                            window_geometry = WindowFrameGeometryRequest::new(
                                &live_inputs.window,
                                &live_inputs.frame,
                                live_inputs.main_area,
                                live_inputs.divider_corner,
                            )
                            .resolve();
                            layout_box = WindowLayoutBox::resolve(
                                &live_inputs.window,
                                WindowChromeMetrics::from_params(&live_inputs.window),
                                WindowDividerLayout::resolve(
                                    &live_inputs.window,
                                    &live_inputs.frame,
                                    window_geometry,
                                ),
                            );
                            position_publication = window_position_publication(
                                evaluator,
                                &live_inputs.window,
                                layout_walk_purpose,
                                live_inputs.source,
                            );
                            is_edit = false;
                            prepass_recollect = PrepassRecollectState::Fresh;
                            // A hook effect re-enters this leaf from its live
                            // inputs, which is the same fresh attempt the old
                            // recursion performed by unwinding to this loop.
                            visibility_retry_budget = if query_window.is_some()
                                || layout_walk_purpose == WindowLayoutWalkPurpose::Snapshot
                            {
                                0
                            } else {
                                MAX_WINDOW_VISIBILITY_RETRIES
                            };
                            viewport_retry_phase = ViewportResolutionPhase::Resolve;
                        }
                        LeafLayoutAttempt::MatrixCapacityUnavailable => {
                            frame_window_end_attempts.reject_all(evaluator);
                            evaluator.retire_interaction_presentation(presentation_id);
                            self.last_frame_display_state = None;
                            self.reset_frame_attempt_state();
                            break WindowLoopExit::Aborted(FrameLayoutInnerOutcome::Aborted {
                                settle_no_safe: purpose == LayoutPurpose::Redisplay,
                            });
                        }
                        LeafLayoutAttempt::PrepassInputsChanged(next_recollect) => {
                            let Some(mut current) = collect_live_window_layout_inputs(
                                evaluator,
                                frame_id,
                                window_id,
                                window_path,
                                default_metrics.map(|metrics| metrics.ascent),
                                self.font_sizing,
                                &window_chrome_metrics,
                                position_chrome_override,
                                layout_walk_purpose,
                                super::neovm_bridge::WindowParamsFaceResolver::VerifyShared(
                                    &face_resolver,
                                ),
                                None,
                                Some(&self.pending_sync_images),
                            ) else {
                                let request = FrameRelayoutRequest::LogicalInputsChanged {
                                    window_id: DisplayWindowId::new(live_inputs.window.window_id),
                                };
                                break WindowLoopExit::Relayout(request);
                            };
                            if minibuffer_measurement_needs_begv
                                && matches!(
                                    window_position_publication(
                                        evaluator,
                                        &current.window,
                                        layout_walk_purpose,
                                        current.source,
                                    ),
                                    WindowPositionPublication::RedisplayMinibufferMeasurement
                                )
                            {
                                current.window.window_start = current.window.buffer_begv;
                                current.window.previous_visible_end = None;
                                current.window.force_start = false;
                            }
                            current.window.force_start |= consumed_force_start;
                            live_inputs = current;
                            window_geometry = WindowFrameGeometryRequest::new(
                                &live_inputs.window,
                                &live_inputs.frame,
                                live_inputs.main_area,
                                live_inputs.divider_corner,
                            )
                            .resolve();
                            layout_box = WindowLayoutBox::resolve(
                                &live_inputs.window,
                                WindowChromeMetrics::from_params(&live_inputs.window),
                                WindowDividerLayout::resolve(
                                    &live_inputs.window,
                                    &live_inputs.frame,
                                    window_geometry,
                                ),
                            );
                            position_publication = window_position_publication(
                                evaluator,
                                &live_inputs.window,
                                layout_walk_purpose,
                                live_inputs.source,
                            );
                            if presentation_mode.tracks_retained_keys() {
                                let live_key = RetainedWindowKey::from_params(
                                    &live_inputs.window,
                                    layout_box,
                                    evaluator,
                                );
                                precomputed_leaf_key =
                                    WindowRetentionPolicy::Retained(Some(live_key.clone()));
                                retained_keys[window_index] = (
                                    DisplayWindowId::new(live_inputs.window.window_id),
                                    crate::buffer_source::render_attempt::WindowRetentionKey::Retained(
                                        live_key,
                                    ),
                                );
                            }
                            self.prepared_window_ids
                                .remove(&DisplayWindowId::new(live_inputs.window.window_id));
                            cursor_only_replay = None;
                            scroll_replay = None;
                            is_edit = false;
                            prepass_recollect = *next_recollect;
                        }
                        LeafLayoutAttempt::LogicalInputsChanged => {
                            if evaluator.has_mode_line_display_flow() {
                                frame_window_end_attempts.reject_all(evaluator);
                                evaluator.retire_interaction_presentation(presentation_id);
                                break WindowLoopExit::Aborted(FrameLayoutInnerOutcome::Aborted {
                                    settle_no_safe: false,
                                });
                            }
                            let request = FrameRelayoutRequest::LogicalInputsChanged {
                                window_id: DisplayWindowId::new(live_inputs.window.window_id),
                            };
                            break WindowLoopExit::Relayout(request);
                        }
                        LeafLayoutAttempt::ChromeInputsChanged => {
                            if evaluator.has_mode_line_display_flow() {
                                frame_window_end_attempts.reject_all(evaluator);
                                evaluator.retire_interaction_presentation(presentation_id);
                                break WindowLoopExit::Aborted(FrameLayoutInnerOutcome::Aborted {
                                    settle_no_safe: false,
                                });
                            }
                            let request = FrameRelayoutRequest::WindowChromeInputsChanged {
                                window_id: DisplayWindowId::new(live_inputs.window.window_id),
                            };
                            break WindowLoopExit::Relayout(request);
                        }
                        LeafLayoutAttempt::PostWalkDisplayWhenInputsChanged => {
                            if evaluator.has_mode_line_display_flow() {
                                frame_window_end_attempts.reject_all(evaluator);
                                evaluator.retire_interaction_presentation(presentation_id);
                                break WindowLoopExit::Aborted(FrameLayoutInnerOutcome::Aborted {
                                    settle_no_safe: false,
                                });
                            }
                            let request = FrameRelayoutRequest::PostWalkDisplayWhenInputsChanged {
                                window_id: DisplayWindowId::new(live_inputs.window.window_id),
                            };
                            break WindowLoopExit::Relayout(request);
                        }
                        LeafLayoutAttempt::DisplayWhenReplay => {
                            if evaluator.has_mode_line_display_flow() {
                                frame_window_end_attempts.reject_all(evaluator);
                                evaluator.retire_interaction_presentation(presentation_id);
                                break WindowLoopExit::Aborted(FrameLayoutInnerOutcome::Aborted {
                                    settle_no_safe: false,
                                });
                            }
                            let request = FrameRelayoutRequest::DisplayWhenAnswerChanged {
                                window_id: DisplayWindowId::new(live_inputs.window.window_id),
                            };
                            break WindowLoopExit::Relayout(request);
                        }
                    }
                })();
                // Restore any temporary `PT` held for this window's `force_start`
                // clamp unconditionally on every exit from this window's
                // redisplay loop (`GNU src/xdisp.c:21607-21622`).
                if let Some(saved) = saved_force_start_point.take() {
                    evaluator.gnu_restore_force_start_buffer_point(saved);
                }
                let (window_layout, completed_row_key, completed_body_face_ids) =
                    match window_loop_exit {
                        WindowLoopExit::Completed {
                            outcome,
                            produced_key,
                            reused_body_face_ids,
                        } => (outcome, produced_key, reused_body_face_ids),
                        WindowLoopExit::Aborted(outcome) => return outcome,
                        WindowLoopExit::Relayout(request) => {
                            request_frame_relayout!('frame_layout, request);
                        }
                        WindowLoopExit::FaceRelayout { before, after } => {
                            resolver_refresh = FaceResolverRefresh::Required;
                            let request = FrameRelayoutRequest::FaceRealizationInputsChanged {
                                before,
                                after,
                            };
                            request_frame_relayout!('frame_layout, request);
                        }
                    };
                lisp_ledger.finish_hook_resume(window_id);
                let params = &live_inputs.window;
                let (accepted_layout_box, blank_faces) = match window_layout {
                    WindowLayoutOutcome::Stable {
                        layout_box,
                        blank_faces,
                        chrome,
                    } => {
                        window_chrome_metrics
                            .insert(DisplayWindowId::new(params.window_id), chrome);
                        (layout_box, Some(blank_faces))
                    }
                    WindowLayoutOutcome::Skipped => (layout_box, None),
                    // The placeholder height is not inserted. Later windows
                    // still walk; the frame retries once after the loop.
                    WindowLayoutOutcome::ProvisionalImageExtent => continue,
                    WindowLayoutOutcome::NeedsRelayout { assumed, measured } => {
                        let request = FrameRelayoutRequest::WindowChrome {
                            window_id: DisplayWindowId::new(params.window_id),
                            assumed,
                            measured: measured.metrics(),
                        };
                        match self.decide_frame_relayout(
                            &mut layout_coordinator,
                            evaluator,
                            frame_id,
                            purpose,
                            attempt_mode,
                            &mut frame_window_end_attempts,
                            presentation_id,
                            request,
                        ) {
                            RelayoutDecision::Retry => {
                                window_chrome_metrics
                                    .insert(DisplayWindowId::new(params.window_id), measured);
                                chrome_remeasured_next_round
                                    .insert(DisplayWindowId::new(params.window_id));
                                continue 'frame_layout;
                            }
                            RelayoutDecision::EnterExhaustionSnapshot => {
                                window_chrome_metrics
                                    .insert(DisplayWindowId::new(params.window_id), measured);
                                attempt_mode = FrameAttemptMode::ExhaustionSnapshot;
                                continue 'frame_layout;
                            }
                            RelayoutDecision::Abort { settle_no_safe } => {
                                return FrameLayoutInnerOutcome::Aborted { settle_no_safe };
                            }
                        }
                    }
                };
                if params.is_minibuffer() {
                    minibuffer_measurement_needs_begv = false;
                }

                if presentation_mode.tracks_retained_keys() {
                    retained_keys[window_index] = (
                        DisplayWindowId::new(params.window_id),
                        crate::buffer_source::render_attempt::WindowRetentionKey::Retained(
                            completed_row_key.unwrap_or_else(|| {
                                RetainedWindowKey::from_params(
                                    params,
                                    accepted_layout_box,
                                    evaluator,
                                )
                            }),
                        ),
                    );
                }
                if let Some(body_face_ids) = completed_body_face_ids {
                    carried_body_face_ids
                        .insert(DisplayWindowId::new(params.window_id), body_face_ids);
                }

                if presentation_mode.publishes_window_output_effects() {
                    if let Some(snapshot) = self
                        .window_snapshots
                        .iter()
                        .map(WindowPresentationSnapshot::display_snapshot)
                        .find(|snapshot| snapshot.window_id.0 as i64 == params.window_id)
                    {
                        debug_assert_eq!(snapshot.cell_origin.column().get(), params.left_col);
                        debug_assert_eq!(snapshot.cell_origin.line().get(), params.top_line);
                        if snapshot.regions_materialized {
                            debug_assert_eq!(snapshot.regions, accepted_layout_box.regions());
                        }
                        self.frame_output.publish_window_geometry(
                            params.window_id,
                            params.left_col,
                            params.top_line,
                            &snapshot.regions,
                            snapshot.regions_materialized,
                        );
                    }

                    if let FramePresentationState::Live {
                        previous_visual_history,
                        pending_frame_navigation,
                    } = &presentation_state
                    {
                        let window_id = neovm_core::window::WindowId(params.window_id as u64);
                        let pending_window_navigation = evaluator
                            .frame_manager()
                            .pending_window_navigation_intent(window_id);
                        let transition_mode = if pending_frame_navigation.is_some() {
                            WindowContentTransitionMode::SuppressedByFrameNavigation {
                                superseded_navigation: pending_window_navigation
                                    .map(|intent| intent.direction()),
                            }
                        } else {
                            WindowContentTransitionMode::PerWindow {
                                navigation: pending_window_navigation
                                    .map(|intent| intent.direction()),
                            }
                        };
                        let navigation_observation = self.render_latest_window_output_info_effects(
                            previous_visual_history,
                            &mut curr_window_infos,
                            transition_mode,
                        );
                        if let Some(direction) = navigation_observation.direction_to_acknowledge()
                            && let Some(intent) = pending_window_navigation
                        {
                            debug_assert_eq!(direction, intent.direction());
                            observed_window_navigation_intents.push((window_id, intent));
                        }
                    }

                    if let Some(info) = self.latest_output_window_info(params.window_id) {
                        self.render_window_output_decorations(
                            params,
                            &live_inputs.frame,
                            window_geometry,
                            &info,
                            accepted_layout_box.divider_paint(),
                            blank_faces.as_ref(),
                            &face_resolver,
                            &face_attempt,
                        );
                    }
                }
            }

            // One resolve for every window and the tab bar. A retry walks
            // the frame again; image-free windows that already published
            // stable chrome keep that insert because the map lives outside
            // this loop.
            let image_window_id = window_params_list.first().map_or_else(
                || DisplayWindowId::new(0),
                |params| DisplayWindowId::new(params.window_id),
            );
            match self.resolve_pending_redisplay_images(
                evaluator,
                frame_id,
                lisp_ledger,
                purpose,
                attempt_mode,
            ) {
                PendingImageDecodeRetry::NotNeeded => {}
                PendingImageDecodeRetry::Abort => {
                    frame_window_end_attempts.reject_all(evaluator);
                    evaluator.retire_interaction_presentation(presentation_id);
                    self.last_frame_display_state = None;
                    self.reset_frame_attempt_state();
                    return FrameLayoutInnerOutcome::Aborted {
                        settle_no_safe: false,
                    };
                }
                PendingImageDecodeRetry::Retry { pass } => {
                    let request = FrameRelayoutRequest::PendingImageGeometry {
                        window_id: image_window_id,
                        pass,
                    };
                    match self.decide_frame_relayout(
                        &mut layout_coordinator,
                        evaluator,
                        frame_id,
                        purpose,
                        attempt_mode,
                        &mut frame_window_end_attempts,
                        presentation_id,
                        request,
                    ) {
                        RelayoutDecision::Retry => continue 'frame_layout,
                        RelayoutDecision::EnterExhaustionSnapshot => {
                            attempt_mode = FrameAttemptMode::ExhaustionSnapshot;
                            continue 'frame_layout;
                        }
                        RelayoutDecision::Abort { settle_no_safe } => {
                            return FrameLayoutInnerOutcome::Aborted { settle_no_safe };
                        }
                    }
                }
            }

            if evaluator.has_mode_line_display_flow() || evaluator.redisplay_hook_flow_pending() {
                frame_window_end_attempts.reject_all(evaluator);
                evaluator.retire_interaction_presentation(presentation_id);
                self.last_frame_display_state = None;
                self.reset_frame_attempt_state();
                return FrameLayoutInnerOutcome::Aborted {
                    settle_no_safe: false,
                };
            }

            let (previous_visual_history, pending_frame_navigation) = match &presentation_state {
                FramePresentationState::Inert {
                    target,
                    records_mini_measurement_height,
                } => {
                    let target = *target;
                    let records_mini_measurement_height = *records_mini_measurement_height;
                    // A synchronous query owns its answer exactly as GNU
                    // `Fwindow_end` owns its stack-local display iterator: this
                    // physical attempt computed both fields, but publishes neither
                    // into retained redisplay state.  Reading the live window here
                    // would therefore return the last presentation's stale end.
                    // Drain the attempt snapshots so the target snapshot moves out
                    // without deep-cloning its rows/points vectors.
                    let mut geometry = self
                        .window_snapshots
                        .drain(..)
                        .find(|snapshot| snapshot.window_id() == target)
                        .map(WindowPresentationSnapshot::into_display_snapshot);
                    if let Some(snapshot) = &mut geometry {
                        // A measurement without glyph cells shows nothing.
                        snapshot.shown_rows = self
                            .frame_output
                            .window_rows(target.0 as i64)
                            .filter(|_| !snapshot.content_kind.omits_glyph_rows())
                            .map(|rows| {
                                let params = window_params_list
                                    .iter()
                                    .find(|params| params.window_id == target.0 as i64);
                                shown_rows::of_window(rows, &frame_params, params)
                            });
                    }
                    let end = geometry
                        .as_ref()
                        .and_then(|snapshot| snapshot.window_end_record)
                        .and_then(|record| {
                            let params = window_params_list
                                .iter()
                                .find(|params| params.window_id == target.0 as i64)?;
                            let buffer_z = crate::coords::layout_i64_char_pos_to_lisp_char_pos(
                                params.accessible_end_charpos().get(),
                            );
                            Some(record.charpos_from_z(buffer_z))
                        })
                        .unwrap_or_else(|| {
                            // A zero-area leaf has no matrix row to carry an end
                            // record. GNU's stack-local iterator still has a
                            // coherent answer: the exact live start it was asked
                            // to walk from.
                            window_params_list.first().map_or(
                                neovm_core::buffer::LispCharPos1::ONE,
                                |params| {
                                    let start = params.window_start.clamp(
                                        params.accessible_start_charpos().get(),
                                        params.walk_end_charpos().get(),
                                    );
                                    crate::coords::layout_i64_char_pos_to_lisp_char_pos(start)
                                },
                            )
                        });
                    // GNU's `pos_visible_p` and `buffer_posn_from_coords` use the
                    // same on-demand walk from `w->start`; return that walk's
                    // geometry rather than inventing a second approximation.
                    if let LayoutPurpose::SynchronousQuery {
                        scope:
                            neovm_core::window::WindowLayoutQueryScope::Pixels { height, .. }
                            | neovm_core::window::WindowLayoutQueryScope::PixelsUntil { height, .. }
                            | neovm_core::window::WindowLayoutQueryScope::PixelsGeometry {
                                height, ..
                            }
                            | neovm_core::window::WindowLayoutQueryScope::PixelsGeometryUntil {
                                height,
                                ..
                            },
                        ..
                    } = purpose
                        && let Some(snapshot) = &mut geometry
                        && let Some(first) = snapshot.rows.first()
                    {
                        // An inserted string can stage the next row before the
                        // source loop observes its pixel stop. It is outside this
                        // observation and may not yet contain the complete row.
                        let bottom = first
                            .y
                            .saturating_add(i64::try_from(height.get()).unwrap_or(i64::MAX));
                        snapshot.rows.retain(|row| row.y < bottom);
                        let last = snapshot.rows.last().map(|row| row.row);
                        if let Some(points) = &mut snapshot.point_rows {
                            points.rows.retain(|row| Some(row.row()) <= last);
                        }
                        snapshot.points.retain(|point| Some(point.row) <= last);
                        snapshot
                            .body_rows
                            .retain(|row| Some(row.output_row) <= last);
                    }
                    let invalid_face_references = face_resolver.take_invalid_face_references();
                    face_services.note_invalid_face_references(&invalid_face_references);
                    if !invalid_face_references.is_empty() {
                        // GNU walks the text for every query and logs an
                        // invalid face each time.  A cached answer would log
                        // nothing.
                        self.query_body_cache_state = QueryBodyCacheState::Disabled;
                    }
                    log_invalid_face_references(evaluator, &invalid_face_references);
                    frame_window_end_attempts.reject_all(evaluator);
                    evaluator.retire_interaction_presentation(presentation_id);
                    let mut query_translation_proof =
                        std::mem::take(&mut self.query_translation_proof);
                    query_translation_proof.retain_restart_rows(|(anchor, index)| {
                        geometry.as_ref().is_some_and(|snapshot| {
                            snapshot.rows.iter().any(|row| {
                                row.row == *index && row.start_buffer_pos == Some(*anchor)
                            })
                        })
                    });
                    let mini_height = if records_mini_measurement_height {
                        self.frame_output.mini_measurement_height_px(
                            target.0 as i64,
                            window_params_list
                                .first()
                                .map_or(1.0, |params| params.char_height.max(1.0)),
                        )
                    } else {
                        None
                    };
                    self.park_prepared_gui_fonts(face_resolver, face_resolver_park_slot);
                    self.reset_frame_attempt_state();
                    self.mini_preparation_height = mini_height;
                    // The completed query owns these small certificates until
                    // `query_window_layout` transfers them into its cache entry.
                    self.query_translation_proof = query_translation_proof;
                    let final_pass = !lisp_ledger
                        .query_pass_will_retry_for_pending_images(&self.pending_sync_images);
                    let witness = lisp_ledger.rows_fontification.finish_if_final(
                        evaluator,
                        geometry.as_ref(),
                        final_pass,
                    );
                    if let Some(producer) = rows_lifetime.as_deref_mut() {
                        producer.note_fontification(witness.as_ref());
                    }
                    #[cfg(test)]
                    if let (Some(witness), Some(sink)) =
                        (witness, rows_fontification_sink.as_deref_mut())
                    {
                        sink(witness);
                    }
                    #[cfg(not(test))]
                    let _ = witness;
                    if attempt_mode == FrameAttemptMode::ExhaustionSnapshot {
                        // Never admit a callback-inhibited exhaustion measurement
                        // into `query_cache` or `rows_lifetime`, so the next normal
                        // query measures fresh live inputs (issue #1144).
                        self.query_body_cache_state = QueryBodyCacheState::Disabled;
                    }
                    self.layout_stats.exhaustion_snapshot_passes =
                        usize::from(attempt_mode == FrameAttemptMode::ExhaustionSnapshot);
                    return FrameLayoutInnerOutcome::Prepared(Some(
                        neovm_core::window::WindowLayoutQuery::new(end, geometry),
                    ));
                }
                FramePresentationState::Live {
                    previous_visual_history,
                    pending_frame_navigation,
                } => (previous_visual_history, *pending_frame_navigation),
            };

            // GNU `resize_mini_window` compares measured content pixels with
            // the live allocation. Plan an achievable change before rejecting
            // this speculative frame, then apply it and retry within the
            // shared convergence budget. Resize policy controls which planned
            // growth or shrink is permitted; the frame owns its geometry.
            if attempt_mode == FrameAttemptMode::Converging
                && !evaluator.gnu_redisplay_transaction_active()
                && let Some(mini_params) = window_params_list.last()
                && mini_params.is_minibuffer()
                && evaluator.redisplay_resizes_mini_window(neovm_core::window::WindowId(
                    mini_params.window_id as u64,
                ))
                && let Some(mini_content_height_px) = self.output_window_automatic_mini_height_px(
                    mini_params,
                    Px(frame_params.char_height.max(1.0)),
                )
            {
                let char_h = frame_params.char_height.max(1.0);
                let frame_rows = frame_params.height / char_h;
                let max_mini_lines =
                    max_mini_window_lines_for_window(evaluator, mini_params, frame_rows);
                // GNU `resize_mini_window` reads `Vresize_mini_windows`
                // after `set_buffer_internal (XBUFFER (w->contents))`
                // (xdisp.c:13296,13318), so a buffer-local binding in the
                // mini-window's buffer takes effect. Read buffer-local-
                // then-global from that buffer, not the raw global.
                let resize_mode = resize_mini_windows_mode_for_buffer(
                    evaluator,
                    neovm_core::buffer::BufferId(mini_params.buffer_id),
                );

                // GNU `resize_mini_window` measures the mini-window's
                // CONTENT height via `move_it_to (ZV)` (xdisp.c:13340) and
                // shrinks a grow-only window when `height < old_height &&
                // (exact_p || BEGV == ZV)` (xdisp.c:13395). Empty accessible
                // source permits shrinking; overlay strings still contribute
                // their actual measured display height.
                //
                // The source was resolved before incremental classification,
                // so this height and emptiness check refer to the same buffer
                // that produced the current glyph rows.  This makes emitted
                // pixel geometry (including images, overlays, font height and
                // line spacing) authoritative, like GNU's display iterator.
                let buf_id = neovm_core::buffer::BufferId(mini_params.buffer_id);
                let visible_region_empty = evaluator
                    .buffer_manager()
                    .get(buf_id)
                    .map(|b| b.accessible_emacs_byte_range().is_empty())
                    .unwrap_or(true);

                let resize = evaluator
                    .frame_manager()
                    .get(frame_id)
                    .and_then(|frame| {
                        frame.plan_mini_window_resize(mini_content_height_px.get(), max_mini_lines)
                    })
                    .filter(|resize| {
                        if resize.is_growth() {
                            resize_mode.should_grow()
                        } else {
                            resize_mode.should_shrink(
                                evaluator.echo_area_resize_exact_pending(),
                                visible_region_empty,
                            )
                        }
                    });
                if let Some(resize) = resize {
                    // The native frame plan knows the mini's requested size,
                    // but only window.el knows what its root tree can yield.
                    // Reuse GNU's staged resize/commit rather than shrinking
                    // every child proportionally below its own minimum.
                    // This late sizing call may enter arbitrary Lisp. Keep
                    // the existing complete per-window witnesses local to
                    // this call, including the no-op/refused-resize case.
                    let before_sizing: Vec<_> = window_params_list
                        .iter()
                        .map(|params| {
                            let window = neovm_core::window::WindowId(params.window_id as u64);
                            let buffer = neovm_core::buffer::BufferId(params.buffer_id);
                            (
                                window,
                                buffer,
                                evaluator.window_layout_attempt_freshness(frame_id, window, buffer),
                            )
                        })
                        .collect();
                    let resize_outcome = match evaluator.apply_prepared_minibuffer_resize(
                        frame_id,
                        neovm_core::window::WindowId(mini_params.window_id as u64),
                        neomacs_display_protocol::types::Px(resize.height_px()),
                    ) {
                        Ok(outcome) => outcome,
                        Err(flow) => {
                            evaluator.defer_redisplay_hook_flow(flow);
                            frame_window_end_attempts.reject_all(evaluator);
                            evaluator.retire_interaction_presentation(presentation_id);
                            self.last_frame_display_state = None;
                            self.reset_frame_attempt_state();
                            return FrameLayoutInnerOutcome::Aborted {
                                settle_no_safe: false,
                            };
                        }
                    };
                    match resize_outcome {
                        neovm_core::window::PreparedMiniResizeOutcome::Unchanged => {
                            let changed =
                                before_sizing.iter().find_map(|(window, buffer, before)| {
                                    let after = evaluator.window_layout_attempt_freshness(
                                        frame_id, *window, *buffer,
                                    );
                                    (before.is_none() || *before != after).then_some(*window)
                                });
                            if let Some(window) = changed {
                                let request = FrameRelayoutRequest::LogicalInputsChanged {
                                    window_id: DisplayWindowId::new(window.0 as i64),
                                };
                                request_frame_relayout!('frame_layout, request);
                            }
                        }
                        neovm_core::window::PreparedMiniResizeOutcome::Committed => {
                            let required_height_px = evaluator
                                .frame_manager()
                                .get(frame_id)
                                .and_then(|frame| {
                                    frame.find_window(neovm_core::window::WindowId(
                                        mini_params.window_id as u64,
                                    ))
                                })
                                .map_or(resize.height_px(), |window| window.bounds().height);
                            let request = FrameRelayoutRequest::Minibuffer {
                                window_id: DisplayWindowId::new(mini_params.window_id),
                                allocated_height_px: resize.previous_height_px(),
                                required_height_px,
                            };
                            request_frame_relayout!('frame_layout, request);
                        }
                    }
                }
            }

            let frame_navigation_observation = self.render_frame_output_hints(
                previous_visual_history,
                &curr_window_infos,
                pending_frame_navigation.map(|intent| intent.direction()),
            );
            let observed_frame_navigation = frame_navigation_observation
                .direction_to_acknowledge()
                .and_then(|direction| {
                    pending_frame_navigation.filter(|intent| intent.direction() == direction)
                });

            // Color advice may signal after a row has already produced fallback
            // paint. Preserve the original pending flow and reject speculative
            // rows before they can seal matrices, faces, or unchanged regions.
            if evaluator.has_mode_line_display_flow() || evaluator.redisplay_hook_flow_pending() {
                frame_window_end_attempts.reject_all(evaluator);
                evaluator.retire_interaction_presentation(presentation_id);
                self.last_frame_display_state = None;
                self.reset_frame_attempt_state();
                return FrameLayoutInnerOutcome::Aborted {
                    settle_no_safe: false,
                };
            }

            if attempt_mode == FrameAttemptMode::Converging && face_resolver.has_tty_realization() {
                let refreshed = evaluator.sync_runtime_faces_for_frame(frame_id);
                let after = evaluator.face_change_count();
                if refreshed || after != resolver_face_change_count {
                    resolver_refresh = FaceResolverRefresh::Required;
                    let request = FrameRelayoutRequest::FaceRealizationInputsChanged {
                        before: resolver_face_change_count,
                        after,
                    };
                    request_frame_relayout!('frame_layout, request);
                }
            }

            let current_topology_generation =
                evaluator.frame_manager().window_topology_generation();
            if current_topology_generation != attempt_topology_generation {
                let request = FrameRelayoutRequest::WindowTopologyChanged {
                    before: attempt_topology_generation,
                    after: current_topology_generation,
                };
                request_frame_relayout!('frame_layout, request);
            }

            // Later sibling chrome may change an earlier window's buffer
            // without changing topology. Sources may become stale, but a
            // completed body cannot be published for a different owner or
            // physical allocation. Validate every original body identity now.
            if attempt_mode == FrameAttemptMode::Converging
                && let Some(window_id) = curr_window_infos.keys().copied().find(|window| {
                    lisp_ledger
                        .completed_body_inputs
                        .get(window)
                        .is_some_and(|body| {
                            evaluator
                                .window_layout_attempt_freshness(
                                    frame_id,
                                    neovm_core::window::WindowId(window.get() as u64),
                                    body.source_buffer,
                                )
                                .is_none_or(|after| {
                                    !body.inputs.remains_valid_across(
                                        &after,
                                        neovm_core::window::WindowLayoutLispBoundary::WindowChrome,
                                    )
                                })
                        })
                })
            {
                request_frame_relayout!('frame_layout, FrameRelayoutRequest::LogicalInputsChanged { window_id });
            }

            let Some(current_smallest_font_height) = evaluator
                .frame_manager()
                .get(frame_id)
                .map(|frame| frame.layout_inputs().smallest_opened_font_height)
            else {
                frame_window_end_attempts.reject_all(evaluator);
                evaluator.retire_interaction_presentation(presentation_id);
                self.last_frame_display_state = None;
                self.reset_frame_attempt_state();
                return FrameLayoutInnerOutcome::Aborted {
                    settle_no_safe: purpose == LayoutPurpose::Redisplay,
                };
            };
            // `None` (no graphical connection) never changes during an
            // attempt, so a difference here always carries real heights; the
            // sentinel 1 only reports a pre-open graphical minimum.
            if attempt_mode == FrameAttemptMode::Converging
                && current_smallest_font_height != attempt_smallest_font_height
            {
                request_frame_relayout!('frame_layout, FrameRelayoutRequest::FontCapacityInputsChanged {
                    before: attempt_smallest_font_height.unwrap_or(1),
                    after: current_smallest_font_height.unwrap_or(1),
                });
            }

            let accepted_window_chrome_metrics = window_chrome_metrics.retain_windows(
                window_params_list
                    .iter()
                    .map(|params| DisplayWindowId::new(params.window_id)),
            );
            // Frame chrome (menu / tool / tab bar) is not a window, so no
            // `(:window …)` `:filtered` predicate may match here. Clear the
            // per-window parameters left over from the window loop above (GNU
            // evaluates chrome faces with no window ⇒ such filters fail).
            face_resolver.set_current_window_parameters(Vec::new());
            face_resolver.set_current_window_id(None);

            // Position the already-evaluated GUI chrome before publishing the
            // frame. FrameChrome is the single owner of band ordering and absolute
            // placement; this phase is deliberately Lisp-free.
            // Keep the logical Lisp result available if a successful native
            // font open below requires another physical frame attempt.
            if let Some(PreparedGuiChromeSemantics {
                menu_items,
                tool_items,
                ..
            }) = prepared_gui_chrome.as_ref()
            {
                let pixel_to_color = |pixel: u32| -> Color {
                    Color::rgb(
                        ((pixel >> 16) & 0xFF) as f32 / 255.0,
                        ((pixel >> 8) & 0xFF) as f32 / 255.0,
                        (pixel & 0xFF) as f32 / 255.0,
                    )
                };
                if frame_params.compact_bar_height > 0.0 {
                    let menu_face = face_resolver.resolve_named_face_without_inverse_video("menu");
                    let tool_face = face_resolver
                        .resolve_fixed_face(neovm_core::emacs_core::intern::WellKnown::ToolBar);
                    let cache_key = CachedGuiCompactBarKey {
                        menu_items: menu_items.clone(),
                        tool_items: tool_items.clone(),
                        width_bits: frame_params.width.to_bits(),
                        height_bits: frame_params.compact_bar_height.to_bits(),
                        menu_fg_pixel: menu_face.fg,
                        menu_bg_pixel: menu_face.bg,
                        tool_fg_pixel: tool_face.fg,
                        tool_bg_pixel: tool_face.bg,
                        char_width_bits: frame_params.char_width.to_bits(),
                        font_family: menu_face.font_family.as_ref().to_string(),
                        font_foundry: menu_face.font_foundry.as_deref().map(str::to_string),
                        font_fontset: menu_face.font_fontset.as_deref().map(str::to_string),
                        font_weight: menu_face.font_weight,
                        font_slant: menu_face.font_slant,
                        font_width: menu_face.font_width,
                        font_size_bits: menu_face.font_size.to_bits(),
                        font_stamp: self
                            .fonts
                            .visible()
                            .map(FontMetricsService::font_resolution_stamp),
                    };
                    let content = if let Some((cached_key, cached_content)) =
                        self.cached_gui_compact_bar.as_ref()
                        && *cached_key == cache_key
                    {
                        cached_content.clone()
                    } else {
                        let mut metrics = match self.fonts.frame_fonts().into_service() {
                            Some(service) => crate::gui_chrome::MenuHeadingMetrics::Pixels {
                                service,
                                face: &menu_face,
                            },
                            None => crate::gui_chrome::MenuHeadingMetrics::Cells(
                                frame_params.char_width,
                            ),
                        };
                        let built = layout_gui_compact_bar_content(
                            menu_items.clone(),
                            tool_items.clone(),
                            frame_params.width,
                            frame_params.compact_bar_height,
                            &mut metrics,
                            pixel_to_color(menu_face.fg),
                            pixel_to_color(menu_face.bg),
                            pixel_to_color(tool_face.fg),
                            pixel_to_color(tool_face.bg),
                        );
                        self.cached_gui_compact_bar = Some((cache_key, built.clone()));
                        built
                    };
                    self.frame_output
                        .add_frame_chrome_band(ChromeBandRequest::new(
                            ProtocolFrameChromeKind::CompactBar,
                            frame_params.compact_bar_height,
                            FrameChromeContent::CompactBar(content),
                        ));
                } else {
                    if frame_params.menu_bar_height > 0.0 {
                        let face = face_resolver.resolve_named_face_without_inverse_video("menu");
                        let terminal_face = face_resolver
                            .resolve_fixed_face(neovm_core::emacs_core::intern::WellKnown::Menu);
                        // GNU's non-toolkit `display_menu_bar` uses a SCHARS + 1
                        // field. Preserve that terminal cell policy. GUI headings
                        // follow GTK's font-measured labels instead; an ASCII cell
                        // width cannot determine either their text or hit rectangles.
                        let menu_h_padding = if window_system.is_some() {
                            crate::gui_chrome::GUI_CHROME_HORIZONTAL_PADDING
                        } else {
                            frame_params.char_width * 0.5
                        };
                        let terminal_style = terminal_face.terminal_attrs();
                        let cache_key = CachedGuiMenuBarKey {
                            items: menu_items.clone(),
                            width_bits: frame_params.width.to_bits(),
                            height_bits: frame_params.menu_bar_height.to_bits(),
                            h_padding_bits: menu_h_padding.to_bits(),
                            fg_pixel: face.fg,
                            bg_pixel: face.bg,
                            terminal_style,
                            window_system: window_system.is_some(),
                            char_width_bits: frame_params.char_width.to_bits(),
                            font_family: face.font_family.as_ref().to_string(),
                            font_foundry: face.font_foundry.as_deref().map(str::to_string),
                            font_fontset: face.font_fontset.as_deref().map(str::to_string),
                            font_weight: face.font_weight,
                            font_slant: face.font_slant,
                            font_width: face.font_width,
                            font_size_bits: face.font_size.to_bits(),
                            font_stamp: self
                                .fonts
                                .visible()
                                .map(FontMetricsService::font_resolution_stamp),
                        };
                        let content = if let Some((cached_key, cached_content)) =
                            self.cached_gui_menu_bar.as_ref()
                            && *cached_key == cache_key
                        {
                            cached_content.clone()
                        } else {
                            let mut metrics = match (
                                window_system.is_some(),
                                self.fonts.frame_fonts().into_service(),
                            ) {
                                (true, Some(service)) => {
                                    crate::gui_chrome::MenuHeadingMetrics::Pixels {
                                        service,
                                        face: &face,
                                    }
                                }
                                _ => crate::gui_chrome::MenuHeadingMetrics::Cells(
                                    frame_params.char_width,
                                ),
                            };
                            let built = layout_gui_menu_bar_content(
                                menu_items.clone(),
                                frame_params.width,
                                frame_params.menu_bar_height,
                                &mut metrics,
                                menu_h_padding,
                                pixel_to_color(face.fg),
                                pixel_to_color(face.bg),
                            )
                            .with_terminal_style(terminal_style);
                            self.cached_gui_menu_bar = Some((cache_key, built.clone()));
                            built
                        };
                        self.frame_output
                            .add_frame_chrome_band(ChromeBandRequest::new(
                                ProtocolFrameChromeKind::MenuBar,
                                frame_params.menu_bar_height,
                                FrameChromeContent::MenuBar(content),
                            ));
                    }
                    if frame_params.tool_bar_height > 0.0 {
                        let face = face_resolver
                            .resolve_fixed_face(neovm_core::emacs_core::intern::WellKnown::ToolBar);
                        let content = layout_gui_tool_bar_content(
                            tool_items.clone(),
                            frame_params.width,
                            frame_params.tool_bar_height,
                            pixel_to_color(face.fg),
                            pixel_to_color(face.bg),
                        );
                        self.frame_output
                            .add_frame_chrome_band(ChromeBandRequest::new(
                                ProtocolFrameChromeKind::ToolBar,
                                frame_params.tool_bar_height,
                                FrameChromeContent::ToolBar(content),
                            ));
                    }
                }
            }

            // Publication requires the exclusive table owner. The output
            // builder drops its own handle; release the last producer here.
            drop(face_attempt);
            let (frame_display_state, face_seal, window_body_content_ids) = match self
                .finish_frame_output(frame_id, frame_face_epoch, &frame_params, face_table)
            {
                Ok(output) => output,
                Err(error) => {
                    tracing::error!(%error, "rejecting invalid frame chrome snapshot");
                    frame_window_end_attempts.reject_all(evaluator);
                    evaluator.retire_interaction_presentation(presentation_id);
                    return FrameLayoutInnerOutcome::Aborted {
                        settle_no_safe: purpose == LayoutPurpose::Redisplay,
                    };
                }
            };
            let Some(current_smallest_font_height) = evaluator
                .frame_manager()
                .get(frame_id)
                .map(|frame| frame.layout_inputs().smallest_opened_font_height)
            else {
                frame_window_end_attempts.reject_all(evaluator);
                evaluator.retire_interaction_presentation(presentation_id);
                self.last_frame_display_state = None;
                self.reset_frame_attempt_state();
                return FrameLayoutInnerOutcome::Aborted {
                    settle_no_safe: purpose == LayoutPurpose::Redisplay,
                };
            };
            // `None` (no graphical connection) never changes during an
            // attempt, so a difference here always carries real heights; the
            // sentinel 1 only reports a pre-open graphical minimum.
            if attempt_mode == FrameAttemptMode::Converging
                && current_smallest_font_height != attempt_smallest_font_height
            {
                request_frame_relayout!('frame_layout, FrameRelayoutRequest::FontCapacityInputsChanged {
                    before: attempt_smallest_font_height.unwrap_or(1),
                    after: current_smallest_font_height.unwrap_or(1),
                });
            }

            // The body rows are already certified. A source-only fontifier
            // disagreement retries the whole frame while the budget remains.
            // Spending the budget must not retire this presentation: the
            // ordinary tail below publishes the attempt just assembled.
            if attempt_mode == FrameAttemptMode::Converging
                && let Some((window_id, stops_fingerprint)) = lisp_ledger.source_only_retry.take()
            {
                let request = FrameRelayoutRequest::SourceOnlyRetry {
                    window_id,
                    stops_fingerprint,
                };
                if layout_coordinator.request_retry(request).is_ok() {
                    continue 'frame_layout;
                }
            }

            if attempt_mode == FrameAttemptMode::ExhaustionSnapshot {
                // Runtime guard (N3): every known Lisp seam is skipped during
                // ExhaustionSnapshot, except TTY face realization advice under
                // `realization.rs:777`. If unexpected Lisp mutated face definitions
                // or window topology during the snapshot pass, refuse to publish
                // a half-mutated frame and settle NoSafe cleanly.
                let face_epoch_moved = evaluator.face_change_count() != frame_face_epoch.get();
                let topology_moved = evaluator.frame_manager().window_topology_generation()
                    != attempt_topology_generation;
                if face_epoch_moved
                    || topology_moved
                    || evaluator.has_mode_line_display_flow()
                    || evaluator.redisplay_hook_flow_pending()
                {
                    tracing::error!(
                        presentation = presentation_id,
                        face_epoch_moved,
                        topology_moved,
                        "rejecting exhaustion snapshot after unexpected state mutation"
                    );
                    frame_window_end_attempts.reject_all(evaluator);
                    evaluator.retire_interaction_presentation(presentation_id);
                    self.last_frame_display_state = None;
                    self.reset_frame_attempt_state();
                    let flow_pending = evaluator.has_mode_line_display_flow()
                        || evaluator.redisplay_hook_flow_pending();
                    return FrameLayoutInnerOutcome::Aborted {
                        settle_no_safe: !flow_pending && purpose == LayoutPurpose::Redisplay,
                    };
                }
            }

            break (
                frame_params,
                curr_window_infos,
                retained_keys,
                carried_body_face_ids,
                window_body_content_ids,
                accepted_window_chrome_metrics,
                window_params_list,
                frame_display_state,
                face_seal,
                observed_window_navigation_intents,
                observed_frame_navigation,
            );
        };

        frame_display_state.scroll_input_policy = evaluator.scroll_input_policy();
        let ns_snapshot =
            neomacs_display_protocol::NsSettingsSnapshot::capture(evaluator.ns_settings());
        frame_display_state.ns_settings = ns_snapshot.settings;
        frame_display_state.ns_settings_revision = ns_snapshot.revision;
        frame_display_state.webview_key_policy = evaluator.webview_key_policy();
        let sealed_face_arena = match face_seal.seal(&frame_display_state.faces, frame_face_epoch) {
            Ok(arena) => arena,
            Err(error) => {
                tracing::error!(?error, "rejecting incoherent frame face namespace");
                frame_window_end_attempts.reject_all(evaluator);
                evaluator.retire_interaction_presentation(presentation_id);
                return FrameLayoutInnerOutcome::Aborted {
                    settle_no_safe: purpose == LayoutPurpose::Redisplay,
                };
            }
        };

        // Embed the user-defined fringe bitmaps once per frame so the renderer
        // can expand any `GlyphRow::left_fringe_bitmap` reference (magit section
        // heading fold arrows). GC-safe: copied out as plain `u16`/`u8` data.
        for (index, bitmap) in evaluator.fringe_bitmap_registry().iter_indexed() {
            if index > u32::from(u16::MAX) {
                continue;
            }
            frame_display_state.fringe_bitmaps.insert(
                index as u16,
                neomacs_display_protocol::frame_glyphs::FringeBitmapData {
                    bits: bitmap.bits.clone(),
                    width: bitmap.width,
                    height: bitmap.height,
                    period: bitmap.period,
                    align: bitmap.align.as_u8(),
                },
            );
        }

        if window_system.is_none() {
            posn_object_extent::capture_terminal_object_extents(
                &frame_display_state,
                &mut self.window_snapshots,
            );
        }
        shown_rows::publish(
            &frame_display_state,
            &frame_params,
            &accepted_window_params,
            &mut self.window_snapshots,
        );

        // NOTE: GlyphMatrix vs FrameGlyphBuffer character count validation removed.
        // FrameGlyphBuffer no longer receives glyph output; the DisplayOutputBuilder
        // is now the sole output path.

        // --- Incremental-layout commit (Phase 0a) ---
        //
        // Populate the relaid-row-count gate metric and retain each accepted
        // window's matrix. We are past the accepted `break`, so this never runs
        // on a resize-retry `continue`. Phase 0a always full-rebuilds: every
        // enabled row is `relaid`, every window is classified `Full`, and the
        // retained matrices are written but NOT read (no fast path exists yet).
        let (mut next_layout_stats, next_retained_window_matrices, acked_buffer_ids) = {
            let key_map: rustc_hash::FxHashMap<DisplayWindowId, RetainedWindowKey> = retained_keys
                .into_iter()
                .filter_map(|(wid, key)| key.into_retained().map(|key| (wid, key)))
                .collect();
            let frame_state = &mut frame_display_state;
            let mut next_layout_stats = LayoutStats {
                exhaustion_snapshot_passes: usize::from(
                    attempt_mode == FrameAttemptMode::ExhaustionSnapshot,
                ),
                prepass_freshness_rechecks: lisp_ledger.prepass_freshness_rechecks,
                chrome_exhaustion_captures: lisp_ledger.captured_chrome_outputs.captures(),
                ..LayoutStats::default()
            };
            let mut retained: rustc_hash::FxHashMap<DisplayWindowId, RetainedWindowMatrix> =
                rustc_hash::FxHashMap::default();
            let presented_cursors: rustc_hash::FxHashMap<DisplayWindowId, PhysCursor> = frame_state
                .window_matrices
                .iter()
                .filter_map(|entry| {
                    frame_state
                        .presented_cursor_for_window(entry.window_id)
                        .map(|cursor| (entry.window_id, cursor))
                })
                .collect();
            // What each window's chrome generation established this layout.
            // Windows absent from this map SKIPPED their chrome, which is
            // exactly the distinction the dirty-flag acknowledgement below and
            // the `chrome_uses_column` carry-forward both turn on.
            let chrome_generation: rustc_hash::FxHashMap<i64, _> =
                self.pass_records.chrome_generation().into_iter().collect();
            let mini_windows_stand_still = crate::incremental_layout::mini_window_still_enabled();
            let mini_windows: rustc_hash::FxHashSet<DisplayWindowId> = frame_state
                .window_infos
                .iter()
                .filter(|info| info.is_minibuffer)
                .map(|info| info.window_id)
                .collect();
            for entry in &mut frame_state.window_matrices {
                let window_id = entry.window_id;
                let verbatim_replay = self.verbatim_body_replays.get(&window_id).copied();
                let scroll_reused = self.scroll_window_ids.get(&window_id).cloned();
                let edit_reused = self.edit_window_ids.get(&window_id).cloned();
                // Fast paths classify body vs chrome by ROLE (they reuse the
                // buffer-text `Text` rows and re-walk all chrome roles); a full
                // rebuild counts by the `mode_line` flag (the Phase 0a baseline).
                let role_based =
                    verbatim_replay.is_some() || scroll_reused.is_some() || edit_reused.is_some();
                let mut enabled_body = 0usize;
                let mut enabled_chrome = 0usize;
                for row in &entry.matrix.rows {
                    if !row.enabled {
                        continue;
                    }
                    let is_chrome = if role_based {
                        RetainedWindowMatrix::is_chrome_role(row.role)
                    } else {
                        row.mode_line
                    };
                    if is_chrome {
                        enabled_chrome += 1;
                    } else {
                        enabled_body += 1;
                    }
                }
                next_layout_stats.relaid_chrome_rows += enabled_chrome;
                let is_mini_window = mini_windows.contains(&window_id);
                if is_mini_window
                    && matches!(verbatim_replay, Some(VerbatimBodyReplayKind::CursorOnly))
                {
                    // A mini-window standing still is its own class (the
                    // content windows' class counts keep meaning what they
                    // did); its row is reused like any other.
                    next_layout_stats.mini_window_still += 1;
                    next_layout_stats.reused_rows += enabled_body;
                } else if let Some(replay_kind) = verbatim_replay {
                    // Body rows were reused verbatim (0 relaid); chrome re-walked.
                    next_layout_stats.reused_rows += enabled_body;
                    match replay_kind {
                        VerbatimBodyReplayKind::CursorOnly => {
                            if self.prepared_window_ids.contains(&window_id) {
                                next_layout_stats.prepared_windows += 1;
                            }
                            next_layout_stats
                                .record_window_class(window_id, LayoutClass::CursorOnly);
                        }
                        VerbatimBodyReplayKind::OffscreenBelowEdit => {
                            next_layout_stats.record_window_class(window_id, LayoutClass::Edit);
                        }
                    }
                } else if let Some((ref reused, _dvpos)) = scroll_reused {
                    // Overlapping rows reused shifted; the rest were newly exposed
                    // and walked.
                    let reused = reused.len().min(enabled_body);
                    next_layout_stats.reused_shifted_rows += reused;
                    next_layout_stats.relaid_body_rows += enabled_body - reused;
                    if self.prepared_window_ids.contains(&window_id) {
                        next_layout_stats.prepared_windows += 1;
                    }
                    next_layout_stats.record_window_class(window_id, LayoutClass::Scroll);
                } else if let Some(ref reused) = edit_reused {
                    // Rows outside the regenerated edit span reused verbatim;
                    // under the edit sync the rows below a span that changed
                    // height are reused shifted.
                    let shifted = reused.shifted_len();
                    let reused = reused.len().min(enabled_body);
                    next_layout_stats.reused_rows += reused.saturating_sub(shifted);
                    next_layout_stats.reused_shifted_rows += shifted.min(reused);
                    next_layout_stats.relaid_body_rows += enabled_body - reused;
                    next_layout_stats.record_window_class(window_id, LayoutClass::Edit);
                } else {
                    next_layout_stats.relaid_body_rows += enabled_body;
                    next_layout_stats.record_window_class(window_id, LayoutClass::Full);
                }

                // Phase 5 (#44) per-row provenance. The fast paths reuse the
                // exact reused matrix-row identities; chrome + disabled +
                // relaid body rows are `New`.
                {
                    for idx in 0..entry.matrix.rows.len() {
                        let row = &entry.matrix.rows[idx];
                        let is_chrome = if role_based {
                            RetainedWindowMatrix::is_chrome_role(row.role)
                        } else {
                            row.mode_line
                        };
                        // Prepared coverage may come from an older viewport,
                        // not the consumer's immediately preceding matrix.
                        // Its rows save layout work, but their old provenance
                        // cannot authorize skipping paint in the current scene.
                        if !row.enabled
                            || is_chrome
                            || self.prepared_window_ids.contains(&window_id)
                        {
                            entry.matrix.set_row_damage(idx, RowDamage::New);
                            continue;
                        }
                        let d = if verbatim_replay.is_some() {
                            RowDamage::Reused
                        } else if let Some((ref reused, dvpos)) = scroll_reused {
                            if reused.contains(idx) {
                                // A backward scroll records its shift with
                                // the rows (P3.5 G3); a forward one plans it.
                                RowDamage::ReusedShifted {
                                    dvpos: Px(reused.shift_of(idx).unwrap_or(dvpos)),
                                }
                            } else {
                                RowDamage::New
                            }
                        } else if let Some(ref reused) = edit_reused {
                            if !reused.contains(idx) {
                                RowDamage::New
                            } else if let Some(dy) = reused.shift_of(idx) {
                                RowDamage::ReusedShifted { dvpos: Px(dy) }
                            } else {
                                RowDamage::Reused
                            }
                        } else {
                            RowDamage::New
                        };
                        entry.matrix.set_row_damage(idx, d);
                    }
                }

                // Do not retain degraded matrices from a callback-inhibited
                // ExhaustionSnapshot pass: the next real redisplay must rebuild
                // cleanly with callbacks enabled instead of reusing degraded rows
                // or chrome_memo fingerprints.
                if attempt_mode == FrameAttemptMode::ExhaustionSnapshot {
                    continue;
                }
                // A window that laid out zero enabled rows cannot be replayed
                // or skipped. 1-row mini-windows are retained only when
                // `mini_windows_stand_still` is enabled (multi-row minis keep
                // their prior retention behavior even with `MINI_STILL=off`).
                // Regular 1-row windows (empty or 1-line chrome-free buffers,
                // or 1-row-tall windows) MUST be retained so
                // `GnuNoRedisplaySkip` matches GNU `needs_no_redisplay`
                // (`src/xdisp.c:14220`); the degenerate 1-row-tall scroll-off
                // hazard is guarded in `window_source.rs`/`window_render.rs`
                // (`max_rows <= 1`), and `RetainedWindowKey` rejects reuse
                // whenever geometry grows.
                if enabled_body + enabled_chrome == 0
                    || (is_mini_window
                        && enabled_body + enabled_chrome <= 1
                        && !mini_windows_stand_still)
                {
                    continue;
                }
                if let Some(key) = key_map.get(&window_id) {
                    // The window's display snapshot (point-independent body rows
                    // + per-span display points) is needed to replay this window
                    // on a later cursor-only pass. A retained window without one
                    // cannot be reused, so skip retention if it is missing.
                    let Some(display_snapshot) = self
                        .window_snapshots
                        .iter()
                        .map(WindowPresentationSnapshot::shared_display_snapshot)
                        .find(|snapshot| snapshot.window_id.0 as i64 == entry.window_id.get())
                        .cloned()
                    else {
                        continue;
                    };
                    let gnu_skipped = self.gnu_skipped_window_ids.contains(&window_id);
                    let displayed_key = if gnu_skipped {
                        key.clone()
                    } else {
                        key_with_displayed_window_start(
                            key,
                            &entry.matrix,
                            evaluator
                                .frame_manager()
                                .get(frame_id)
                                .and_then(|frame| {
                                    frame.find_window(neovm_core::window::WindowId(
                                        window_id.get() as u64
                                    ))
                                })
                                .and_then(neovm_core::window::Window::window_start)
                                .map(crate::coords::lisp_char_pos_to_layout_i64),
                        )
                    };
                    let carried_gnu_accuracy = if gnu_skipped {
                        self.retained_window_matrices
                            .get(&window_id)
                            .and_then(|prev| prev.gnu_accuracy.clone())
                    } else {
                        None
                    };
                    let carried_body_faces = if gnu_skipped {
                        self.retained_window_matrices
                            .get(&window_id)
                            .and_then(|prev| prev.cached_body_face_ids.get().cloned())
                    } else {
                        carried_body_face_ids.remove(&window_id)
                    };
                    let cached_body_face_ids = std::sync::OnceLock::new();
                    if let Some(ids) = carried_body_faces {
                        let _ = cached_body_face_ids.set(ids);
                    }
                    let cached_all_face_ids = std::sync::OnceLock::new();
                    if gnu_skipped
                        && let Some(ids) = self
                            .retained_window_matrices
                            .get(&window_id)
                            .and_then(|prev| prev.cached_all_face_ids.get().cloned())
                    {
                        let _ = cached_all_face_ids.set(ids);
                    }
                    let cached_image_ids = std::sync::OnceLock::new();
                    if gnu_skipped
                        && let Some(ids) = self
                            .retained_window_matrices
                            .get(&window_id)
                            .and_then(|prev| prev.cached_image_ids.get().cloned())
                    {
                        let _ = cached_image_ids.set(ids);
                    }
                    let displayed_window_start = displayed_key.window_start;
                    let displayed_buffer_id = displayed_key.buffer_id;
                    let displayed_overlay_modified_tick = displayed_key.overlay_modified_tick;
                    retained.insert(
                        window_id,
                        RetainedWindowMatrix {
                            matrix: entry.matrix.clone(),
                            key: displayed_key,
                            // Filled from the same accepted post-callback stamp
                            // as the window's normal redisplay output below, or
                            // carried forward verbatim for GNU-skipped windows.
                            gnu_accuracy: carried_gnu_accuracy,
                            // Every enabled body row now carries real
                            // MATRIX_ROW_START/END_CHARPOS values (empty lines
                            // hold their line's position; the EOB placeholder
                            // holds ZV), so both the scroll and edit fast paths
                            // commit a canonical matrix that first_dirty/reuse
                            // reads without the old (0, 0)-sentinel confusion.
                            // A committed matrix is therefore always reusable.
                            validity: MatrixValidity::Valid,
                            display_snapshot,
                            presented_cursor: presented_cursors.get(&window_id).cloned(),
                            face_generation: sealed_face_arena.generation(),
                            // Carry the previous text-property mutation tick
                            // whenever body rows were skipped, replayed
                            // verbatim, or scrolled from retained rows so an
                            // unwalked internal property write is never stamped
                            // as verified against the live buffer. Prepared
                            // viewport replays originate from an older capture
                            // rather than `retained_window_matrices`, so leave
                            // their tick unset (`None`) to fail closed.
                            text_props_mutation_tick: if self
                                .prepared_window_ids
                                .contains(&window_id)
                            {
                                None
                            } else if gnu_skipped
                                || self.verbatim_body_replays.contains_key(&window_id)
                                || self.scroll_window_ids.contains_key(&window_id)
                            {
                                self.retained_window_matrices
                                    .get(&window_id)
                                    .filter(|prev| prev.key.buffer_id == displayed_buffer_id)
                                    .and_then(|prev| prev.text_props_mutation_tick)
                            } else {
                                evaluator
                                    .buffer_manager()
                                    .get(neovm_core::buffer::BufferId(displayed_buffer_id))
                                    .map(neovm_core::buffer::Buffer::text_props_mutation_tick)
                            },
                            unchanged_modified_tick: None,
                            recorded_overlay_start_bound: if self
                                .prepared_window_ids
                                .contains(&window_id)
                            {
                                crate::incremental_layout::RecordedOverlayStartBound::Unknown
                            } else if gnu_skipped
                                || self.verbatim_body_replays.contains_key(&window_id)
                            {
                                self.retained_window_matrices
                                    .get(&window_id)
                                    .filter(|prev| {
                                        prev.key.buffer_id == displayed_buffer_id
                                            && prev.key.overlay_modified_tick
                                                == displayed_overlay_modified_tick
                                    })
                                    .map_or(
                                        crate::incremental_layout::RecordedOverlayStartBound::Unknown,
                                        |prev| prev.recorded_overlay_start_bound,
                                    )
                            } else if self.scroll_window_ids.contains_key(&window_id) {
                                self.retained_window_matrices
                                    .get(&window_id)
                                    .filter(|prev| prev.key.buffer_id == displayed_buffer_id)
                                    .map_or(
                                        crate::incremental_layout::RecordedOverlayStartBound::Unknown,
                                        |prev| {
                                            if prev.key.overlay_modified_tick
                                                == displayed_overlay_modified_tick
                                            {
                                                prev.recorded_overlay_start_bound
                                            } else {
                                                // Face-overlay scroll replay remeasured
                                                // overlay-affected rows while carrying
                                                // unchanged rows from `prev`; combine both
                                                // generations conservatively so a newly
                                                // introduced overlay cannot be hidden if
                                                // deleted before the next redisplay.
                                                let live_bound = evaluator
                                                    .buffer_manager()
                                                    .get(neovm_core::buffer::BufferId(
                                                        displayed_buffer_id,
                                                    ))
                                                    .map_or(
                                                        crate::incremental_layout::RecordedOverlayStartBound::Unknown,
                                                        crate::incremental_layout::RecordedOverlayStartBound::capture,
                                                    );
                                                prev.recorded_overlay_start_bound
                                                    .combine_conservative(live_bound)
                                            }
                                        },
                                    )
                            } else {
                                evaluator
                                    .buffer_manager()
                                    .get(neovm_core::buffer::BufferId(displayed_buffer_id))
                                    .map_or(
                                        crate::incremental_layout::RecordedOverlayStartBound::Unknown,
                                        crate::incremental_layout::RecordedOverlayStartBound::capture,
                                    )
                            },
                            // A window that SKIPPED its chrome this frame has
                            // no generation record, and its retained chrome is
                            // the same chrome as last frame — so carry the
                            // previous answer forward rather than defaulting to
                            // "no column", which would let a `%c` format start
                            // being reused after one skip.
                            chrome_uses_column: chrome_generation
                                .get(&window_id.get())
                                .map(|record| record.uses_column)
                                .unwrap_or_else(|| {
                                    self.retained_window_matrices
                                        .get(&window_id)
                                        .is_some_and(|prev| prev.chrome_uses_column)
                                }),
                            // GNU `w->last_had_star`. Read fresh rather than
                            // carried forward: a window that skipped chrome
                            // kept the flag its chrome was generated with, and
                            // that is exactly what this records, because the
                            // skip required the two to be equal.
                            chrome_modified_flag: evaluator
                                .buffer_manager()
                                .get(neovm_core::buffer::BufferId(key.buffer_id))
                                .is_some_and(|buffer| buffer.is_modified()),
                            // P3.5 E2: what this chrome was rendered from. A
                            // window that skipped its chrome keeps the rows,
                            // so it keeps their fingerprints too.
                            chrome_fingerprints: if chrome_generation.contains_key(&window_id.get())
                            {
                                crate::incremental_layout::chrome_memo::chrome_memo_mode()
                                    .enabled()
                                    .then(|| {
                                        self.pass_records.recorded_fingerprints(window_id.get())
                                    })
                                    .flatten()
                            } else {
                                self.retained_window_matrices
                                    .get(&window_id)
                                    .and_then(|prev| prev.chrome_fingerprints.clone())
                            },
                            start_at_line_beg: if gnu_skipped {
                                self.retained_window_matrices
                                    .get(&window_id)
                                    .is_none_or(|prev| prev.start_at_line_beg)
                            } else {
                                evaluator
                                    .buffer_manager()
                                    .get(neovm_core::buffer::BufferId(displayed_buffer_id))
                                    .is_none_or(|buffer| {
                                        let begv = buffer.point_min_char_pos();
                                        let zv = buffer.point_max_char_pos();
                                        let start_pos = neovm_core::buffer::CharPos0::new(
                                            displayed_window_start.max(0) as usize,
                                        )
                                        .clamp(begv, zv);
                                        if start_pos <= begv {
                                            return true;
                                        }
                                        let start_byte =
                                            buffer.char_pos_to_emacs_byte_pos_clamped(start_pos);
                                        let begv_byte = buffer.point_min_emacs_byte_pos();
                                        start_byte <= begv_byte
                                            || buffer.emacs_byte_at_pos(
                                                neovm_core::buffer::EmacsBytePos::new(
                                                    start_byte.get().saturating_sub(1),
                                                ),
                                            ) == Some(b'\n')
                                    })
                            },
                            cached_body_face_ids,
                            cached_all_face_ids,
                            cached_image_ids,
                            body_content_id: window_body_content_ids
                                .get(&window_id)
                                .copied()
                                .unwrap_or(0),
                        },
                    );
                }
            }
            // Phase 3 redisplay ACK: reset each laid-out buffer's unchanged-region
            // accumulator at the committed (accepted) break — NEVER on a
            // retry/`continue` (which would under-invalidate, spec §6). From here
            // the accumulated dirty span is the edits the NEXT frame must relay.
            let acked_buffer_ids: rustc_hash::FxHashSet<u64> = key_map
                .iter()
                .filter(|(window_id, _)| !self.gnu_skipped_window_ids.contains(window_id))
                .map(|(_, key)| key.buffer_id)
                .collect();
            (next_layout_stats, retained, acked_buffer_ids)
        };

        // Read at the moment of sealing, so the stamp describes the
        // presentation actually being published: whether the user's hand is
        // currently placing this geometry is what decides whether the
        // compositor may animate toward it.
        frame_display_state.origin = evaluator.presentation_origin();
        frame_display_state.input_checkpoint = input_checkpoint;
        self.prepared_viewports.export(
            frame_id,
            &next_retained_window_matrices,
            &mut next_layout_stats,
            evaluator
                .frame_manager()
                .get(frame_id)
                .and_then(|frame| frame.active_presentation())
                .map(|id| neomacs_display_protocol::PresentationId::new(id.get())),
            &mut frame_display_state,
            &sealed_face_arena,
            self.fonts.frame_fonts(),
            |window| {
                let window = neovm_core::window::WindowId(window.get() as u64);
                (
                    evaluator.compositor_scrolling_enabled(window),
                    evaluator.permits_compositor_pixel_scroll(window),
                )
            },
        );
        for coverage in &frame_display_state.scroll_coverage {
            let window = neovm_core::window::WindowId(coverage.content.window_id.get() as u64);
            tracing::debug!(target: "neomacs_layout_engine::scroll_coverage",
                predict_pixels = coverage.predict_pixels, window = window.0,
                epoch = coverage.epoch, anchor_row = coverage.anchor_row, origin = coverage.origin,
                source_first = ?coverage.content.matrix.rows.first().map(|row| row.start_charpos),
                source_last = ?coverage.content.matrix.rows.last().map(|row| row.end_charpos),
                text_bounds = ?coverage.content.text_clip_bounds,
                "exported compositor coverage");
        }
        let resolved = match crate::frame_presentation::ResolvedFrame::new(frame_display_state) {
            Ok(resolved) => resolved,
            Err(error) => {
                tracing::error!(?error, "rejecting incoherent resolved frame");
                frame_window_end_attempts.reject_all(evaluator);
                evaluator.retire_interaction_presentation(presentation_id);
                return FrameLayoutInnerOutcome::Aborted {
                    settle_no_safe: purpose == LayoutPurpose::Redisplay,
                };
            }
        };
        let presentation_inputs = crate::frame_presentation::PresentationInputs::new(
            &self.window_snapshots,
            frame_params.zero_width_vertical_border_edge,
        )
        .with_tab_bar_pointer(self.pending_tab_bar_pointer.take());
        let sealed = match crate::frame_presentation::PresentationComposer::compose(
            resolved,
            presentation_inputs,
        ) {
            Ok(sealed) => sealed,
            Err(error) => {
                tracing::error!(?error, "rejecting invalid frame presentation");
                frame_window_end_attempts.reject_all(evaluator);
                evaluator.retire_interaction_presentation(presentation_id);
                return FrameLayoutInnerOutcome::Aborted {
                    settle_no_safe: purpose == LayoutPurpose::Redisplay,
                };
            }
        };
        debug_assert_eq!(sealed.presentation(), sealed.state().presentation_id);

        // Commit retained state only after the visual, spatial, and revision
        // invariants have sealed. A rejected presentation cannot acknowledge
        // buffer edits or replace the GNU "current matrix" analogue.
        if self.retained_window_chrome_metrics != accepted_window_chrome_metrics {
            self.query_cache.clear();
        }
        self.retained_window_chrome_metrics = accepted_window_chrome_metrics;
        self.layout_stats = next_layout_stats;
        // Admitted work: what the frame SPENT to decide, not what it emitted.
        let (snapshots, composition_bytes, reused_chrome) =
            crate::neovm_bridge::take_snapshot_work();
        self.layout_stats.buffer_snapshots_built = snapshots;
        self.layout_stats.category_capture_retries = category_capture_retries;
        self.layout_stats.composition_bytes_scanned = composition_bytes;
        self.layout_stats.buffer_text_cow_copies =
            neovm_core::buffer::text_snapshot::take_buffer_text_cow_copies();
        self.layout_stats.buffer_text_props_cow_copies =
            neovm_core::buffer::text_snapshot::take_buffer_text_props_cow_copies();
        self.layout_stats.reused_chrome_rows = reused_chrome;
        self.layout_stats.chrome_memo_hits =
            crate::incremental_layout::chrome_memo::take_chrome_memo_hits();
        // `relaid_chrome_rows` accumulated EVERY enabled chrome row above,
        // reused or not. Reused rows were never walked, so take them back out.
        self.layout_stats.relaid_chrome_rows = self
            .layout_stats
            .relaid_chrome_rows
            .saturating_sub(reused_chrome);
        // Per-frame incremental-layout observability: append one line per
        // accepted frame when NEOMACS_LAYOUT_STATS_FILE names a path. This is
        // the only consumer-facing view of LayoutStats; the TTY typing
        // harness uses it to verify which fast path actually engaged.
        if let Some(stats_path) = diagnostic_knobs::layout_stats_path() {
            use std::io::Write as _;
            let s = &self.layout_stats;
            #[expect(
                clippy::disallowed_methods,
                reason = "per-frame layout-stats diagnostic appended only when NEOMACS_LAYOUT_STATS_FILE names a path; not published content."
            )]
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(stats_path)
            {
                let overlay_stats = neovm_core::buffer::overlay::take_overlay_layout_stats();
                let _ = writeln!(
                    f,
                    "full={} cursor_only={} scroll={} edit={} relaid_body={} relaid_chrome={} reused={} reused_shifted={} reused_chrome={} snapshots={} compose_bytes={} text_cow_copies={} mini_still={} chrome_memo={} prepared={} {}",
                    s.full_windows,
                    s.cursor_only_windows,
                    s.scroll_windows,
                    s.edit_windows,
                    s.relaid_body_rows,
                    s.relaid_chrome_rows,
                    s.reused_rows,
                    s.reused_shifted_rows,
                    s.reused_chrome_rows,
                    s.buffer_snapshots_built,
                    s.composition_bytes_scanned,
                    s.buffer_text_cow_copies,
                    s.mini_window_still,
                    s.chrome_memo_hits,
                    s.prepared_windows,
                    neovm_core::buffer::overlay::format_overlay_layout_stats(overlay_stats),
                );
            }
        }
        // Row-route coverage telemetry (NEOMACS_ROW_ROUTE_STATS_FILE): one
        // CUMULATIVE counters line per accepted frame; aggregation takes the
        // last line per pid.
        crate::buffer_source::row_route::route_stats_append_report();
        cursor_geometry_log::log_layout_stage(
            frame_id.0,
            sealed.state(),
            || evaluator.input_latency_viewport(frame_id.0),
            |window| self.layout_stats.window_classes.get(&window).copied(),
        );
        // Wholesale, and correct because these maps hold exactly this frame's
        // windows -- `load_retained_frame` saw to that. Windows this frame
        // deleted are pruned by the replacement, which is what it is for.
        self.prepared_viewports.accept(
            frame_id,
            std::mem::take(&mut self.retained_window_matrices),
            &next_retained_window_matrices,
            self.frame_face_arenas.get(&frame_id),
            self.frame_visual_histories.get(frame_id),
        );
        self.retained_window_matrices = next_retained_window_matrices;
        // Composition advances are inserted per window while the attempt
        // runs, including attempts that later retry and windows a frame
        // switch removed. The accepted matrices are exactly this frame's
        // windows, so prune to them here: a deleted window must not leave its
        // shaped widths (and its buffer's roots) behind.
        prune_retained_composition_advances(&mut self.retained_composition_advances, |window| {
            self.retained_window_matrices.contains_key(window)
        });
        self.frame_face_arenas.insert(frame_id, sealed_face_arena);
        for buffer_id in acked_buffer_ids {
            if let Some(buffer) = evaluator
                .buffer_manager()
                .get(neovm_core::buffer::BufferId(buffer_id))
            {
                buffer.reset_unchanged_region();
            }
        }
        // Stamp each retained window with the post-reset damage baseline so
        // damage-based replays (`build_offscreen_below_edit_replay`,
        // `build_edit_replay`) can verify that no other frame reset the
        // buffer's unchanged region in between.
        for retained in self.retained_window_matrices.values_mut() {
            retained.unchanged_modified_tick = evaluator
                .buffer_manager()
                .get(neovm_core::buffer::BufferId(retained.key.buffer_id))
                .map(neovm_core::buffer::Buffer::unchanged_modified_tick);
        }
        neomacs_display_protocol::input_latency::sealed(frame_id.0, sealed.presentation(), || {
            evaluator.input_latency_viewport(frame_id.0)
        });
        self.auxiliary_base = Some(auxiliary_coverage::AuxiliaryCoverageBase::from_sealed(
            frame_id,
            &sealed,
            evaluator.redisplay_generation(),
            window_system.is_some()
                && attempt_mode != FrameAttemptMode::ExhaustionSnapshot
                && layout_walk_purpose != WindowLayoutWalkPurpose::Snapshot,
        ));
        self.scroll_preview_coverage.refresh(&sealed);
        if self.scroll_coverage.frame == Some(frame_id) {
            self.scroll_coverage.clear_publication_pending();
        }
        self.last_frame_display_state = Some(sealed);
        // Acknowledge the chrome dirty flag for exactly the windows whose
        // chrome this layout GENERATED or confirmed empty — GNU's
        // `mark_window_display_accurate_1` (`src/xdisp.c:18371`). A blanket
        // clear (what P5.2(a) did, correct while nothing skipped) would eat
        // two kinds of outstanding flag: a window that skipped its chrome this
        // frame, and every window on a frame this layout never visited.
        for (window_id, _) in self.pass_records.chrome_generation() {
            evaluator.note_chrome_generated(neovm_core::window::WindowId(window_id as u64));
        }
        for window_id in self.pass_records.zero_chrome_acknowledged() {
            evaluator.note_chrome_generated(neovm_core::window::WindowId(window_id as u64));
        }

        // The accepted `when` dependency record per window, committed with
        // the sealed presentation exactly like the retained matrices.  The
        // chrome-dirty generation is frame-wide: one value describes every
        // window the sealed pass laid out.
        let display_when_generation = evaluator.chrome_dirty().all_generation();
        let mut accepted_display_when: rustc_hash::FxHashMap<
            DisplayWindowId,
            crate::display_when::DisplayWhenRetention,
        > = lisp_ledger
            .display_when
            .settled_entries()
            .map(|(window, record)| {
                (
                    DisplayWindowId::new(window.0 as i64),
                    crate::display_when::DisplayWhenRetention {
                        record,
                        mode_line_generation: display_when_generation,
                    },
                )
            })
            .collect();
        // Exactly the windows this sealed presentation committed (the same
        // set the retained-matrix commit writes); a window that settled but
        // did not reach the presentation is not evidence. GNU-skipped windows
        // carry forward their previously accepted display-when and cursor-source
        // records verbatim since they did not re-evaluate any body/chrome Lisp.
        let FramePresentationState::Live {
            previous_visual_history,
            ..
        } = &presentation_state
        else {
            return FrameLayoutInnerOutcome::Aborted {
                settle_no_safe: false,
            };
        };
        for &skipped_window in &self.gnu_skipped_window_ids {
            if let Some(retention) = previous_visual_history.display_when_for(skipped_window) {
                accepted_display_when
                    .entry(skipped_window)
                    .or_insert(retention);
            }
        }
        accepted_display_when.retain(|window, _| curr_window_infos.contains_key(window));
        let mut cursor_sources = std::mem::take(&mut lisp_ledger.cursor_sources);
        for &skipped_window in &self.gnu_skipped_window_ids {
            if let Some(sources) = previous_visual_history.cursor_sources_for(skipped_window) {
                cursor_sources.entry(skipped_window).or_insert(sources);
            }
        }
        cursor_sources.retain(|window, _| curr_window_infos.contains_key(window));
        self.frame_visual_histories
            .retain_live(|frame| evaluator.frame_manager().get(frame).is_some());
        self.frame_visual_histories.commit(
            frame_id,
            FrameVisualHistory::from_accepted_presentation(
                curr_window_infos,
                accepted_display_when,
            )
            .with_cursor_sources(cursor_sources),
        );
        {
            let frame_manager = evaluator.frame_manager_mut();
            for (window_id, intent) in accepted_window_navigation_intents {
                frame_manager.acknowledge_window_navigation_intent(window_id, intent);
            }
            if let Some(intent) = accepted_frame_navigation_intent {
                frame_manager.acknowledge_frame_navigation_intent(frame_id, intent);
            }
        }

        if layout_walk_purpose == WindowLayoutWalkPurpose::Snapshot {
            // Frame preparation also commits live output and window ends.
            // A renderer-inert snapshot owns only its fresh geometry.
            for snapshot in &mut self.window_snapshots {
                snapshot.retain_as_geometry_only();
            }
        }

        // Fringe bitmaps are stamped onto matrix rows after the row walk has
        // pushed their snapshot rows, so pair the two up now that both are
        // final — this is what makes `fringe-bitmaps-at-pos` readable from the
        // evaluator at all.
        if let Some(sealed) = self.last_frame_display_state.as_ref() {
            crate::fringe_snapshot::publish_row_fringe_bitmaps(
                &sealed.window_matrices,
                &mut self.window_snapshots,
            );
        }

        // The sealed producer contains final New/Reused/Shifted row operations,
        // including the final chrome adjustments. Queries never reach this seam.
        let accepted_tty_posn_pool = if window_system.is_none() {
            let previous = evaluator
                .frame_manager()
                .get(frame_id)
                .and_then(|frame| frame.tty_posn_pool());
            let captured =
                neomacs_display_protocol::posn_frame_pool::PosnFramePool::from_terminal_frame(
                    self.last_frame_display_state
                        .as_ref()
                        .expect("accepted sealed state")
                        .state(),
                    previous.map(|pool| &**pool),
                    neovm_core::encoding::char_width,
                );
            Some(
                match previous.filter(|pool| captured.retains_same_observations(pool)) {
                    Some(pool) => std::sync::Arc::clone(pool),
                    None => std::sync::Arc::new(captured),
                },
            )
        } else {
            None
        };
        // GNU marks current matrices accurate after the last callback. This
        // does not recapture the source inputs retained with the produced rows.
        let accepted_accuracy: Vec<_> = self
            .window_snapshots
            .iter()
            .filter_map(|publication| {
                let WindowPresentationSnapshot::LiveWindow(snapshot) = publication else {
                    return None;
                };
                let window = snapshot.window_id;
                if self
                    .gnu_skipped_window_ids
                    .contains(&DisplayWindowId::new(window.0 as i64))
                {
                    return None;
                }
                let buffer = lisp_ledger
                    .completed_body_inputs
                    .get(&DisplayWindowId::new(window.0 as i64))
                    .map(|body| body.source_buffer)
                    .or_else(|| {
                        evaluator
                            .frame_manager()
                            .get(frame_id)?
                            .find_window(window)?
                            .buffer_id()
                    })?;
                Some((
                    window,
                    evaluator.gnu_window_accuracy(frame_id, window, buffer)?,
                ))
            })
            .collect();
        let snapshots = std::mem::take(&mut self.window_snapshots);
        if let Some(frame) = evaluator.frame_manager_mut().get_mut(frame_id) {
            frame
                .prepare_display_presentation_with_tty_posn_pool(
                    neovm_core::window::geometry::PresentationId::new(presentation_id),
                    snapshots,
                    accepted_tty_posn_pool,
                )
                .expect("layout presentation identity is fresh");
            // Body dimensions are now authoritative before renderer activation.
            // Failed prepare and missing-frame paths cannot acknowledge output.
            // Acknowledge every laid-out (non-skipped) window from
            // `last_frame_display_state.window_infos`, including <=1-row
            // non-retained windows and minibuffer windows, so their
            // `redisplay_windows` / `mode_line_windows` marks are consumed on
            // acceptance and never stall subsequent idle fast-exits.
            let accepted_windows: Vec<_> = self
                .last_frame_display_state
                .as_ref()
                .map(|sealed| {
                    sealed
                        .state()
                        .window_infos
                        .iter()
                        .filter(|info| {
                            attempt_mode == FrameAttemptMode::ExhaustionSnapshot
                                || !self.gnu_skipped_window_ids.contains(&info.window_id)
                        })
                        .map(|info| neovm_core::window::WindowId(info.window_id.get() as u64))
                        .collect()
                })
                .unwrap_or_default();
            evaluator.note_gnu_frame_display_accepted(frame_id, accepted_windows);
        }
        for (window, accuracy) in accepted_accuracy {
            let stamped = evaluator
                .frame_manager_mut()
                .get_mut(frame_id)
                .and_then(|frame| frame.find_window_mut(window))
                .is_some_and(|window| {
                    window.set_gnu_redisplay_accuracy(
                        neovm_core::window::geometry::PresentationId::new(presentation_id),
                        accuracy,
                    )
                });
            if stamped {
                if let Some(buffer) = evaluator.buffer_manager().get(accuracy.buffer_id) {
                    buffer.acknowledge_mode_line_clip();
                }
                if let Some(retained) = self
                    .retained_window_matrices
                    .get_mut(&DisplayWindowId::new(window.0 as i64))
                {
                    retained.gnu_accuracy = Some(accuracy);
                }
            }
        }
        // Carry forward each skipped window's previously accepted accuracy onto
        // the new presentation generation without recomputing from live state
        // or acknowledging pending clip/redisplay marks.
        for &skipped_wid in &self.gnu_skipped_window_ids {
            if let Some(carried_accuracy) = self
                .retained_window_matrices
                .get(&skipped_wid)
                .and_then(|retained| retained.gnu_accuracy)
            {
                let window = neovm_core::window::WindowId(skipped_wid.get() as u64);
                let _ = evaluator
                    .frame_manager_mut()
                    .get_mut(frame_id)
                    .and_then(|frame| frame.find_window_mut(window))
                    .map(|window| {
                        window.set_gnu_redisplay_accuracy(
                            neovm_core::window::geometry::PresentationId::new(presentation_id),
                            carried_accuracy,
                        )
                    });
            }
        }
        frame_window_end_attempts.accept_all();
        log_invalid_face_references(evaluator, &face_resolver.take_invalid_face_references());
        self.park_prepared_gui_fonts(face_resolver, face_resolver_park_slot);
        FrameLayoutInnerOutcome::Prepared(None)
    }

    /// GNU resize_mini_window's full, renderer-inert BEGV-to-ZV walk. The
    /// exclusive presentation engine is idle before window-change hooks; this
    /// query retires speculative rows and never seals or paints a frame.
    pub fn prepare_minibuffer_geometry(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        request: neovm_core::emacs_core::eval::RedisplayMiniGeometryRequest,
    ) -> Result<neovm_core::emacs_core::value::Value, neovm_core::emacs_core::error::Flow> {
        use neovm_core::buffer::LispCharPos1;
        let Some(frame) = evaluator.frame_manager().get(request.frame) else {
            return Ok(Value::NIL);
        };
        let Some(_window) = frame.find_window(request.window) else {
            return Ok(Value::NIL);
        };
        if frame.minibuffer_window != Some(request.window) {
            return Ok(Value::NIL);
        }
        let mini_only = frame.root_window().id() == request.window;
        let char_height = frame.char_height.max(1.0);
        let old_height = _window.bounds().height;
        let inner_height = frame.root_window().bounds().height
            + if mini_only {
                0.0
            } else {
                _window.bounds().height
            };
        let frame_rows = inner_height / char_height;
        let begv = evaluator
            .buffer_manager()
            .get(request.buffer)
            .map(|buffer| {
                LispCharPos1::from_one_based_usize(
                    buffer.point_min_char_pos().get().saturating_add(1),
                )
            })
            .unwrap_or(LispCharPos1::ONE);
        let adhoc = uses_adhoc_minibuffer_resize_scroll(evaluator, request.buffer);
        // GNU resets the default start before the nil-policy early return.
        if adhoc {
            evaluator.gnu_set_prepared_minibuffer_start(request.frame, request.window, begv, false);
        }
        if mini_only {
            return evaluator.gnu_resize_prepared_mini_frame(request.frame);
        }
        let mode = resize_mini_windows_mode_for_buffer(evaluator, request.buffer);
        if !mode.should_grow() {
            return Ok(Value::NIL);
        }
        let raw_maximum = crate::neovm_bridge::visible_display_value(
            evaluator,
            request.buffer,
            crate::fixed_symbols::MAX_MINI_WINDOW_HEIGHT.id(),
        )
        .unwrap_or_else(|| Value::make_float(0.25));
        let max_lines = max_mini_window_lines_from_value(raw_maximum, frame_rows);
        let echo_walk_eligible = Self::echo_preparation_buffer_is_pure(evaluator, request);
        let face_change_before = evaluator.face_change_count();
        self.mini_preparation_height = None;
        self.query_body_cache_state = if echo_walk_eligible {
            QueryBodyCacheState::Produced
        } else {
            QueryBodyCacheState::Disabled
        };
        evaluator.sync_runtime_faces_for_frame(request.frame);
        let query = self.layout_frame_rust_for_purpose_inner(
            evaluator,
            request.frame,
            LayoutPurpose::MiniPreparation {
                window_id: request.window,
            },
            None,
            #[cfg(test)]
            None,
        );
        let cache_walk_pure = self.query_body_cache_state == QueryBodyCacheState::Produced;
        self.query_body_cache_state = QueryBodyCacheState::Disabled;
        self.report_image_failures(evaluator);
        // Drain any deferred non-local exit (e.g. `fontification-functions` or
        // `display (when ...)` throw during mini preparation) BEFORE mapping
        // `None` to `DidNotConverge` so the real throw propagates and cannot
        // leak into a subsequent unrelated command.
        if let Some(flow) = evaluator.take_deferred_display_flow() {
            return Err(flow);
        }
        let query = query.ok_or_else(|| {
            evaluator.failed_redisplay_mini_preparation(
                neovm_core::emacs_core::eval::RedisplayMiniPreparationFailure::DidNotConverge,
            )
        })?;
        let height = self
            .mini_preparation_height
            .take()
            .unwrap_or(char_height)
            .max(char_height);
        let empty = evaluator
            .buffer_manager()
            .get(request.buffer)
            .is_none_or(|buffer| buffer.accessible_emacs_byte_range().is_empty());
        // GNU grow-only's allowed shrink is shrink_mini_window(unit), even
        // when a nonempty shorter message requests more than one line.
        let desired_height = if mode == ResizeMiniWindowsMode::GrowOnly && height < old_height {
            if mode.should_shrink(request.exact, empty) {
                char_height
            } else {
                old_height
            }
        } else {
            height
        };
        let resize = evaluator
            .frame_manager()
            .get(request.frame)
            .and_then(|frame| frame.plan_mini_window_resize(desired_height, max_lines))
            .filter(|resize| {
                if resize.is_growth() {
                    mode.should_grow()
                } else {
                    mode.should_shrink(request.exact, empty)
                }
            });
        // The display-row producer supplies exact source anchors, including
        // overlay/display-string rows. Choose the last screenful from these
        // rows, rather than counting physical newlines or measuring a prefix.
        let max_height = (max_lines * char_height).max(char_height).min(inner_height);
        let start = if height > max_height && adhoc {
            query
                .geometry()
                .and_then(|snapshot| {
                    let target_y = snapshot
                        .rows
                        .last()?
                        .y
                        .saturating_sub((max_height - char_height).round() as i64);
                    let end = evaluator
                        .buffer_manager()
                        .get(request.buffer)
                        .map(|buffer| {
                            LispCharPos1::from_one_based_usize(
                                buffer.point_max_char_pos().get().saturating_add(1),
                            )
                        })?;
                    mini_source_start::aligned_after_string_start(snapshot, target_y, end)
                })
                .unwrap_or(begv)
        } else if height <= max_height {
            begv
        } else {
            evaluator
                .frame_manager()
                .get(request.frame)
                .and_then(|frame| frame.find_window(request.window))
                .and_then(|window| {
                    if let neovm_core::window::Window::Leaf { window_start, .. } = window {
                        Some(*window_start)
                    } else {
                        None
                    }
                })
                .unwrap_or(begv)
        };
        evaluator.gnu_set_prepared_minibuffer_start(
            request.frame,
            request.window,
            start,
            height > max_height && adhoc,
        );
        if let Some(resize) = resize {
            evaluator.gnu_apply_prepared_minibuffer_resize(
                request.frame,
                request.window,
                resize.height_px(),
            )?;
        } else if echo_walk_eligible
            && cache_walk_pure
            && start == begv
            && height <= max_height
            && evaluator.face_change_count() == face_change_before
        {
            evaluator.gnu_note_pure_echo_preparation_walk();
        }
        Ok(Value::NIL)
    }

    fn echo_preparation_buffer_is_pure(
        evaluator: &neovm_core::emacs_core::Context,
        request: neovm_core::emacs_core::eval::RedisplayMiniGeometryRequest,
    ) -> bool {
        if !request.is_echo_area() || request.exact {
            return false;
        }
        let Some(frame) = evaluator.frame_manager().get(request.frame) else {
            return false;
        };
        if frame.garbaged {
            return false;
        }
        let Some(buffer) = evaluator.buffer_manager().get(request.buffer) else {
            return false;
        };
        if !buffer.overlays().is_empty()
            || buffer.text_props_has_property_anywhere(Value::from_sym_id(
                crate::fixed_symbols::DISPLAY.id(),
            ))
            || buffer.text_props_has_property_anywhere(Value::from_sym_id(
                crate::fixed_symbols::COMPOSITION.id(),
            ))
            || buffer.text_props_has_property_anywhere(Value::from_sym_id(
                crate::fixed_symbols::LINE_PREFIX.id(),
            ))
            || buffer.text_props_has_property_anywhere(Value::from_sym_id(
                crate::fixed_symbols::WRAP_PREFIX.id(),
            ))
            || buffer.text_props_has_property_anywhere(Value::from_sym_id(
                crate::fixed_symbols::INVISIBLE.id(),
            ))
        {
            return false;
        }
        !crate::neovm_bridge::visible_display_value(
            evaluator,
            request.buffer,
            crate::fixed_symbols::FONTIFICATION_FUNCTIONS.id(),
        )
        .is_some_and(|value| value.is_truthy())
    }

    /// Answer a live window query from validated geometry or the canonical row
    /// producer, GNU's `start_display` + `move_it_to` from `w->start`.
    ///
    /// Answers both display questions the walk settles at once:
    /// GNU-compatible `window-end`, and the window's display geometry.
    pub fn query_window_layout(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
        window_id: neovm_core::window::WindowId,
        scope: neovm_core::window::WindowLayoutQueryScope,
    ) -> Result<neovm_core::window::WindowLayoutQuery, neovm_core::window::WindowLayoutQueryFailure>
    {
        self.query_window_layout_observed(
            evaluator,
            frame_id,
            window_id,
            scope,
            #[cfg(test)]
            None,
        )
    }

    /// Select native observation/admission for this engine-local query only.
    /// The policy is configuration, never evidence that geometry is reusable.
    pub fn query_window_layout_with_policy(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
        window_id: neovm_core::window::WindowId,
        scope: neovm_core::window::WindowLayoutQueryScope,
        policy: &RowsQueryPolicy,
    ) -> Result<neovm_core::window::WindowLayoutQuery, neovm_core::window::WindowLayoutQueryFailure>
    {
        self.query_window_layout_observed_with_policy(
            evaluator,
            frame_id,
            window_id,
            scope,
            policy,
            #[cfg(test)]
            None,
        )
    }

    // The test sink runs after the proof/source lease have been consumed and
    // dropped, before the original publication candidate is revalidated.
    fn query_window_layout_observed(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
        window_id: neovm_core::window::WindowId,
        scope: neovm_core::window::WindowLayoutQueryScope,
        #[cfg(test)] mut report_sink: Option<
            &mut dyn FnMut(&mut neovm_core::emacs_core::Context, rows_lifetime::Report),
        >,
    ) -> Result<neovm_core::window::WindowLayoutQuery, neovm_core::window::WindowLayoutQueryFailure>
    {
        self.query_window_layout_observed_with_policy(
            evaluator,
            frame_id,
            window_id,
            scope,
            &RowsQueryPolicy::disabled(),
            #[cfg(test)]
            report_sink.take(),
        )
    }

    fn query_window_layout_observed_with_policy(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
        window_id: neovm_core::window::WindowId,
        scope: neovm_core::window::WindowLayoutQueryScope,
        policy: &RowsQueryPolicy,
        #[cfg(test)] report_sink: Option<
            &mut dyn FnMut(&mut neovm_core::emacs_core::Context, rows_lifetime::Report),
        >,
    ) -> Result<neovm_core::window::WindowLayoutQuery, neovm_core::window::WindowLayoutQueryFailure>
    {
        let mut font_scope = self.frame_font_scope(evaluator, frame_id);
        let in_scope = font_scope.proof();
        font_scope.query_window_layout_observed_with_policy_in_font_access(
            in_scope,
            evaluator,
            frame_id,
            window_id,
            scope,
            policy,
            #[cfg(test)]
            report_sink,
        )
    }

    fn query_window_layout_observed_with_policy_in_font_access(
        &mut self,
        in_scope: InFrameFontScope,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
        window_id: neovm_core::window::WindowId,
        scope: neovm_core::window::WindowLayoutQueryScope,
        policy: &RowsQueryPolicy,
        #[cfg(test)] report_sink: Option<
            &mut dyn FnMut(&mut neovm_core::emacs_core::Context, rows_lifetime::Report),
        >,
    ) -> Result<neovm_core::window::WindowLayoutQuery, neovm_core::window::WindowLayoutQueryFailure>
    {
        self.query_window_layout_observed_with_policy_and_prefix_mode(
            in_scope,
            evaluator,
            frame_id,
            window_id,
            scope,
            policy,
            retained_rows_query::PartialDirtyTextExtentPolicy::AllowPrefixReuse,
            #[cfg(test)]
            report_sink,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn query_window_layout_observed_with_policy_and_prefix_mode(
        &mut self,
        in_scope: InFrameFontScope,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
        window_id: neovm_core::window::WindowId,
        scope: neovm_core::window::WindowLayoutQueryScope,
        policy: &RowsQueryPolicy,
        prefix_policy: retained_rows_query::PartialDirtyTextExtentPolicy,
        #[cfg(test)] mut report_sink: Option<
            &mut dyn FnMut(&mut neovm_core::emacs_core::Context, rows_lifetime::Report),
        >,
    ) -> Result<neovm_core::window::WindowLayoutQuery, neovm_core::window::WindowLayoutQueryFailure>
    {
        if let neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
            buffer,
            start,
            end,
            width,
            height,
        } = scope
            && let direct_text_extent::DirectTextExtentOutcome::Measured(query) = self
                .try_direct_text_extent_geometry(
                    evaluator,
                    direct_text_extent::DirectTextExtentRequest {
                        frame_id,
                        window_id,
                        buffer_id: buffer,
                        start,
                        end,
                        width,
                        height,
                    },
                )
        {
            return Ok(query);
        }
        let text_extent = matches!(
            scope,
            neovm_core::window::WindowLayoutQueryScope::TextExtent { .. }
                | neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry { .. }
        );
        // Position lookup occurs only after canonical chrome measurement in
        // the frame coordinator. Other scopes retain their accepted partition.
        let position_query = matches!(
            scope,
            neovm_core::window::WindowLayoutQueryScope::Position { .. }
        );
        let certified_rows = matches!(
            (policy.environment(), policy.admission(), scope),
            (
                rows_query_policy::RowsQueryEnvironment::Terminal(_),
                RowsQueryAdmission::ExactProven,
                neovm_core::window::WindowLayoutQueryScope::Rows { .. }
                    | neovm_core::window::WindowLayoutQueryScope::RowGeometry { .. }
            )
        );
        if certified_rows {
            if !self.fonts.is_visible()
                && let Some(hit) = self
                    .query_cache
                    .get_certified(evaluator, frame_id, window_id, scope)
            {
                // This success-only native move is the sole certified return.
                // No trace, sink or callback follows its final validation.
                self.query_body_cache_state = QueryBodyCacheState::Reused;
                return Ok(hit.into_query());
            }
            // An unproved selected Rows request must run the canonical walk;
            // neither a legacy observation nor a prepared viewport can answer.
        } else {
            // Position queries first measure their current chrome in the
            // normalized route below. Only its validated partition may admit
            // body reuse; other scopes keep their accepted partition.
            if !text_extent
                && !position_query
                && let Some(query) = self.query_cache.get(evaluator, frame_id, window_id, scope)
            {
                self.query_body_cache_state = QueryBodyCacheState::Reused;
                return Ok(query);
            }
            if !position_query
                && let Some(query) = self
                    .prepared_viewports
                    .measure_rows(evaluator, frame_id, window_id, scope)
            {
                self.query_body_cache_state = QueryBodyCacheState::Reused;
                return Ok(query);
            }
            if let Some(query) =
                self.query_published_gui_rows(evaluator, frame_id, window_id, scope)
            {
                self.query_body_cache_state = QueryBodyCacheState::Reused;
                return Ok(query);
            }
            if matches!(
                prefix_policy,
                retained_rows_query::PartialDirtyTextExtentPolicy::AllowPrefixReuse
            ) && let neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                buffer,
                start,
                end,
                width,
                height,
            } = scope
                && let Some(prefix) = self.query_partial_dirty_gui_text_extent_prefix(
                    evaluator, frame_id, window_id, buffer, start, end, width, height,
                )
            {
                match prefix {
                    retained_rows_query::PartialDirtyTextExtentPrefix::Complete(query) => {
                        self.query_body_cache_state = QueryBodyCacheState::Reused;
                        return Ok(query);
                    }
                    retained_rows_query::PartialDirtyTextExtentPrefix::NeedsTail(pending) => {
                        let tail = self.query_window_layout_observed_with_policy_and_prefix_mode(
                            in_scope,
                            evaluator,
                            frame_id,
                            window_id,
                            neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry {
                                buffer,
                                start: pending.tail_start(),
                                end: pending.tail_end(),
                                width,
                                height: pending.remaining_height(),
                            },
                            policy,
                            retained_rows_query::PartialDirtyTextExtentPolicy::CanonicalTailOnly,
                            #[cfg(test)]
                            None,
                        )?;
                        if let Some(spliced) = pending.splice_if_still_valid(self, evaluator, tail)
                        {
                            self.query_body_cache_state = QueryBodyCacheState::Reused;
                            return Ok(spliced);
                        }
                    }
                }
            }
            if let Some(query) = match scope {
                neovm_core::window::WindowLayoutQueryScope::Viewport => self
                    .query_published_motion_snapshot(
                        evaluator,
                        frame_id,
                        window_id,
                        retained_rows_query::PublishedMotionSnapshotScope::Viewport,
                    )
                    .or_else(|| {
                        self.query_shifted_retained_viewport_snapshot(
                            evaluator, frame_id, window_id,
                        )
                    }),
                neovm_core::window::WindowLayoutQueryScope::CoordinateY { y } => self
                    .query_published_motion_snapshot(
                        evaluator,
                        frame_id,
                        window_id,
                        retained_rows_query::PublishedMotionSnapshotScope::Viewport,
                    )
                    .or_else(|| {
                        self.query_shifted_retained_coordinate_y_snapshot(
                            evaluator, frame_id, window_id, y,
                        )
                    }),
                _ => None,
            } {
                self.query_body_cache_state = QueryBodyCacheState::Reused;
                return Ok(query);
            }
        }
        // Retained chrome outputs and display-when answers inside
        // `query_lisp_ledger` own `OwnedRoots` leases directly for the ledger's
        // lifetime, independent of any nested `ScratchGcRootScope`.
        let mut query_lisp_ledger = RedisplayLispLedger {
            rows_fontification: rows_fontification::RowsFontificationDemand::for_purpose(
                evaluator,
                frame_id,
                LayoutPurpose::SynchronousQuery { window_id, scope },
            ),
            ..RedisplayLispLedger::default()
        };
        let caches_text_extent_prefix = matches!(
            scope,
            neovm_core::window::WindowLayoutQueryScope::TextExtentGeometry { .. }
        );
        let (query, mut collections, lifetime, pending_survived) = {
            let mut pass = 0usize;
            loop {
                query_lisp_ledger.sync_image_resolve_pass =
                    ResolvePass::for_completed_passes(pass, MAX_SYNC_IMAGE_RESOLVE_PASSES);
                self.pending_sync_images.clear();
                self.query_body_cache_state = QueryBodyCacheState::Produced;
                self.query_translation_proof =
                    crate::buffer_source::render_attempt::QueryTranslationProof::Inexact;
                self.query_row_coverage = QueryRowCoverage::Complete;
                self.query_target_prefix_policy = false;
                self.mini_preparation_height = None;
                // Snapshot only actual canonical Rows misses; no ordinary frame,
                // prepared-viewport or existing cache-hit maintenance is added.
                let mut lifetime = matches!(
                    scope,
                    neovm_core::window::WindowLayoutQueryScope::Rows { .. }
                        | neovm_core::window::WindowLayoutQueryScope::RowGeometry { .. }
                )
                .then(|| {
                    (match policy.environment() {
                        rows_query_policy::RowsQueryEnvironment::Graphical => {
                            rows_lifetime::Producer::begin(
                                self, evaluator, frame_id, window_id, scope,
                            )
                        }
                        rows_query_policy::RowsQueryEnvironment::Terminal(ref host) => {
                            rows_lifetime::Producer::begin_tty(
                                self,
                                evaluator,
                                frame_id,
                                window_id,
                                scope,
                                Some(host),
                            )
                        }
                    })
                    .and_then(|producer| {
                        if certified_rows {
                            producer.for_admission(evaluator)
                        } else {
                            Ok(producer)
                        }
                    })
                });
                // Single-use backward-scroll probes (`RowsUntil` / `RowGeometryUntil`
                // and `PixelsUntil` / `PixelsGeometryUntil`) carry a fresh
                // `(start, stop_after)` on every page and are no longer retained in
                // `query_cache`, and `TextExtent` is never cached either. Skip
                // `collection_reads::capture_normalized` so these walks do not record
                // every property cons read.
                let skip_collection_capture = (text_extent && !caches_text_extent_prefix)
                    || matches!(
                        scope,
                        neovm_core::window::WindowLayoutQueryScope::RowsUntil { .. }
                            | neovm_core::window::WindowLayoutQueryScope::RowGeometryUntil { .. }
                            | neovm_core::window::WindowLayoutQueryScope::PixelsUntil { .. }
                            | neovm_core::window::WindowLayoutQueryScope::PixelsGeometryUntil { .. }
                    );
                let (query, collections) =
                    if let neovm_core::window::WindowLayoutQueryScope::Position { target } = scope {
                        let request = position_chrome::Request::new(frame_id, window_id, target);
                        position_chrome::UnmeasuredQueryRun::new(
                            self,
                            evaluator,
                            &mut query_lisp_ledger,
                            request,
                        )
                        .execute()
                    } else if matches!(
                        scope,
                        neovm_core::window::WindowLayoutQueryScope::Rows { .. }
                            | neovm_core::window::WindowLayoutQueryScope::RowGeometry { .. }
                    ) {
                        let face_services = rows_face_services::RowsFaceServiceFactory::new();
                        let captured =
                            neovm_core::tagged::collection_reads::capture_normalized_with_retry_for_memo(
                                neovm_core::tagged::collection_reads::ReleasableMemoKind::Query,
                                evaluator,
                                |evaluator| {
                                    evaluator.sync_runtime_faces_for_frame(frame_id);
                                },
                                |evaluator, retry_reset| {
                                    self.layout_frame_rust_with_face_services(
                                        evaluator,
                                        frame_id,
                                        LayoutPurpose::SynchronousQuery { window_id, scope },
                                        lifetime.as_mut().and_then(|pending| pending.as_mut().ok()),
                                        #[cfg(test)]
                                        None,
                                        &face_services,
                                        None,
                                        Some(&mut query_lisp_ledger),
                                        Some(retry_reset),
                                    )
                                    .into_query()
                                },
                            );
                        if let Some(producer) =
                            lifetime.as_mut().and_then(|pending| pending.as_mut().ok())
                        {
                            producer.note_face_entry(Some(face_services.cold_entry()));
                            producer.note_diagnostic_effects(face_services.diagnostic_effects());
                        }
                        captured
                    } else if skip_collection_capture {
                        evaluator.sync_runtime_faces_for_frame(frame_id);
                        let query = self
                            .layout_frame_rust_with_face_services(
                                evaluator,
                                frame_id,
                                LayoutPurpose::SynchronousQuery { window_id, scope },
                                lifetime.as_mut().and_then(|pending| pending.as_mut().ok()),
                                #[cfg(test)]
                                None,
                                &rows_face_services::NoopFaceServiceFactory,
                                None,
                                Some(&mut query_lisp_ledger),
                                None,
                            )
                            .into_query();
                        (query, None)
                    } else {
                        neovm_core::tagged::collection_reads::capture_normalized_with_retry_for_memo(
                            neovm_core::tagged::collection_reads::ReleasableMemoKind::Query,
                            evaluator,
                            |evaluator| {
                                evaluator.sync_runtime_faces_for_frame(frame_id);
                            },
                            |evaluator, retry_reset| {
                                self.layout_frame_rust_with_face_services(
                                    evaluator,
                                    frame_id,
                                    LayoutPurpose::SynchronousQuery { window_id, scope },
                                    lifetime.as_mut().and_then(|pending| pending.as_mut().ok()),
                                    #[cfg(test)]
                                    None,
                                    &rows_face_services::NoopFaceServiceFactory,
                                    None,
                                    Some(&mut query_lisp_ledger),
                                    Some(retry_reset),
                                )
                                .into_query()
                            },
                        )
                    };
                let raw_pending = self.pending_sync_images.take();
                let pending_survived = raw_pending
                    .iter()
                    .any(|(load, _, _)| !query_lisp_ledger.resolved_sync_images.contains(load));
                let next_batch: Vec<_> = raw_pending
                    .into_iter()
                    .filter(|(load, _, _)| query_lisp_ledger.attempted_sync_images.insert(*load))
                    .collect();
                if next_batch.is_empty() || pass + 1 >= MAX_SYNC_IMAGE_RESOLVE_PASSES {
                    if !next_batch.is_empty() {
                        tracing::warn!(
                            frame = frame_id.0,
                            window = window_id.0,
                            passes = pass + 1,
                            unresolved_pending = next_batch.len(),
                            "synchronous layout query hit sync image resolve pass cap; \
                             skipping query_cache admission"
                        );
                    }
                    break (query, collections, lifetime, pending_survived);
                }
                drop(lifetime);
                // Resolve cold pending images OUTSIDE layout while no `&Value`
                // is borrowed; `Context::image_host_resolve_sync` suspends
                // Main's QSBR participant across `DisplayHost::resolve_image_sync`.
                let mut resolve_flow_aborted = false;
                for (load, request, limit) in next_batch {
                    match evaluator.image_host_resolve_sync(request, limit) {
                        Ok(Some((resolution, diagnostics))) => {
                            evaluator.log_image_diagnostics(diagnostics);
                            // A terminal answer, or the typed receipt that says
                            // this pass cannot size the image, is what lets the
                            // next walk publish its geometry; without the
                            // receipt the second walk would stay provisional
                            // and the query would lose its snapshot.
                            note_sync_image_resolution(
                                &mut query_lisp_ledger,
                                &mut FrameTimedOutImages::default(),
                                load,
                                resolution,
                            );
                        }
                        Ok(None) => {
                            query_lisp_ledger
                                .unsizable_sync_images
                                .insert(load, UnsizableImage::Unhosted);
                        }
                        Err(flow) => {
                            evaluator.defer_redisplay_hook_flow(flow);
                            resolve_flow_aborted = true;
                            break;
                        }
                    }
                }
                if resolve_flow_aborted {
                    break (None, None, None, true);
                }
                #[cfg(test)]
                if let Some(mut hook) = self.before_sync_image_retry_hook.take() {
                    hook(evaluator, &query_lisp_ledger.captured_chrome_outputs);
                    self.before_sync_image_retry_hook = Some(hook);
                }
                pass += 1;
            }
        };
        self.report_image_failures(evaluator);
        let mut query =
            query.ok_or(neovm_core::window::WindowLayoutQueryFailure::DidNotConverge)?;
        let mut candidate = None;
        if let Some(pending) = lifetime {
            let report = if certified_rows {
                let completed = rows_lifetime::finish_for_admission(
                    pending,
                    self,
                    evaluator,
                    query,
                    collections.take(),
                );
                query = completed.canonical_query;
                candidate = completed.candidate;
                rows_lifetime::trace_report(completed.report);
                completed.report
            } else {
                rows_lifetime::finish_and_drop(
                    pending,
                    self,
                    evaluator,
                    &query,
                    collections.as_ref(),
                )
            };
            #[cfg(test)]
            if let Some(sink) = report_sink.as_deref_mut() {
                sink(evaluator, report);
            }
            #[cfg(not(test))]
            let _ = report;
        }
        let query_translation_proof = std::mem::take(&mut self.query_translation_proof);
        if !pending_survived {
            if certified_rows {
                if let Some(candidate) = candidate {
                    // All arbitrary trace/sink boundaries precede this original
                    // epoch/source/read-set revalidation and native insertion.
                    self.query_cache.remember_certified(evaluator, candidate);
                }
            } else if (!text_extent || caches_text_extent_prefix)
                && self.query_body_cache_state == QueryBodyCacheState::Produced
                && let Some(collections) = collections
            {
                self.query_cache.remember(
                    evaluator,
                    frame_id,
                    window_id,
                    scope,
                    &query,
                    collections,
                    query_translation_proof,
                    self.query_row_coverage,
                    self.query_target_prefix_policy,
                );
            }
        }
        Ok(query)
    }

    /// Simplified window layout using neovm-core data.
    ///
    /// Renders buffer text as a monospace grid with face resolution.
    /// Queries FontMetricsService for per-face character metrics when available.
    /// Note: fontification (jit-lock / font-lock) is triggered by
    /// `layout_frame_rust()` before this function is called, so text
    /// properties are already up-to-date when we read them here.
    /// Phase 1: if this window's previous-frame matrix can be reused with only
    /// the cursor re-decorated (point moved, every other layout input and the
    /// neovm-core invalidation ticks unchanged, cursor row structurally simple),
    /// return the replay bundle; else `None` (→ full rebuild). Reads the retained
    /// matrix from the *previous* frame (committed at the prior frame's accepted
    /// break; never overwritten until this frame's commit).
    /// Make [`Self::retained_window_matrices`] belong to `frame_id`.
    ///
    /// Parks whichever frame's state is loaded and loads this one. Parking
    /// rather than dropping is what lets an aborted layout keep its retained
    /// state: nothing is lost, it is merely somewhere else.
    fn load_retained_frame(&mut self, frame_id: neovm_core::window::FrameId) {
        if self.retained_frame == Some(frame_id) {
            return;
        }
        self.query_cache.clear();
        if let Some(parked) = self.retained_frame.take() {
            self.retained_by_frame.insert(
                parked,
                RetainedFrameState {
                    matrices: std::mem::take(&mut self.retained_window_matrices),
                    chrome_metrics: std::mem::take(&mut self.retained_window_chrome_metrics),
                    scroll_preview_coverage: std::mem::take(&mut self.scroll_preview_coverage),
                    auxiliary_base: self.auxiliary_base.take(),
                    composition_advances: std::mem::take(&mut self.retained_composition_advances),
                },
            );
        }
        let loaded = self.retained_by_frame.remove(&frame_id).unwrap_or_default();
        self.retained_window_matrices = loaded.matrices;
        self.retained_window_chrome_metrics = loaded.chrome_metrics;
        self.scroll_preview_coverage = loaded.scroll_preview_coverage;
        self.auxiliary_base = loaded.auxiliary_base;
        self.retained_composition_advances = loaded.composition_advances;
        self.retained_frame = Some(frame_id);
    }

    fn can_reuse_display_when_without_eval(
        &self,
        frame_id: neovm_core::window::FrameId,
        window_id: neovm_core::window::WindowId,
        buf_id: neovm_core::buffer::BufferId,
        params: &WindowParams,
        evaluator: &neovm_core::emacs_core::Context,
    ) -> bool {
        let wid = DisplayWindowId::new(params.window_id);
        let accepted_display_when = self
            .frame_visual_histories
            .get(frame_id)
            .and_then(|history| history.display_when_for(wid));
        let live_overlay_modified_tick = evaluator
            .buffer_manager()
            .get(buf_id)
            .map_or(0, |buffer| buffer.overlay_modified_tick());
        let overlay_tick_unchanged = self
            .retained_window_matrices
            .get(&wid)
            .is_some_and(|prev| prev.key.overlay_modified_tick == live_overlay_modified_tick);
        overlay_tick_unchanged
            && accepted_display_when.is_some_and(|retention| {
                retention.record == crate::display_when::DisplayWhenRecord::Known
                    && retention.mode_line_generation == evaluator.chrome_dirty().all_generation()
            })
            && !self.prepared_window_ids.contains(&wid)
            && evaluator
                .frame_manager()
                .get(frame_id)
                .and_then(|frame| frame.find_window(window_id))
                .and_then(neovm_core::window::Window::window_end_valid)
                == Some(true)
            && !evaluator.gnu_redisplay_refuses_cursor_movement()
            && !self.frame_other_windows_changed
            && !params.is_minibuffer()
            && !params.show_trailing_whitespace
            && !params.display_line_numbers.enabled()
            && scroll_coverage::inactive_overlay_arrows(evaluator, Some(buf_id))
    }

    /// Whether a `CursorOnlyReplay` window whose previous accepted frame proved
    /// [`crate::display_when::DisplayWhenRecord::NoSites`] can skip re-scanning
    /// text properties and overlays for `(when ...)` forms.
    ///
    /// `CursorOnlyReplay` already verified `RetainedWindowKey` (pinning
    /// `display_vars` including `line-prefix`/`wrap-prefix`, `begv`, `zv`, and
    /// `buffer_size`). Here we additionally pin `props_modified_tick` and
    /// `overlay_modified_tick` (which identical-overlay replay allows to
    /// advance) so any text-property or overlay change triggers a fresh scan.
    fn can_skip_no_sites_display_when_scan(
        &self,
        frame_id: neovm_core::window::FrameId,
        buf_id: neovm_core::buffer::BufferId,
        params: &WindowParams,
        evaluator: &neovm_core::emacs_core::Context,
    ) -> bool {
        let wid = DisplayWindowId::new(params.window_id);
        if self.prepared_window_ids.contains(&wid) {
            return false;
        }
        let Some(retention) = self
            .frame_visual_histories
            .get(frame_id)
            .and_then(|history| history.display_when_for(wid))
        else {
            return false;
        };
        if retention.record != crate::display_when::DisplayWhenRecord::NoSites {
            return false;
        }
        let Some(prev) = self.retained_window_matrices.get(&wid) else {
            return false;
        };
        let Some(buffer) = evaluator.buffer_manager().get(buf_id) else {
            return false;
        };
        prev.key.buffer_id == params.buffer_id
            && prev.key.window_start == params.window_start
            && prev.key.props_modified_tick == buffer.props_modified_tick()
            && prev.key.overlay_modified_tick == buffer.overlay_modified_tick()
    }

    fn build_cursor_only_replay(
        &self,
        frame_id: neovm_core::window::FrameId,
        params: &WindowParams,
        curr_key: &RetainedWindowKey,
        evaluator: &neovm_core::emacs_core::Context,
    ) -> Option<CursorOnlyReplay> {
        // The cursor-only fast path applies to ANY window. The render cursor branch
        // handles both styles (the resolved cursor is hollow for a non-selected
        // window). Phase A admits every replaying window's faces into one
        // frame-wide namespace before rendering, so a non-selected window
        // co-resident with a re-laid window cannot corrupt face resolution. The
        // dominant multi-window win: a non-selected window that did not change
        // reuses its body verbatim instead of full-rebuilding when another window
        // is edited.
        let window_id = DisplayWindowId::new(params.window_id);
        let Some(prev) = self.retained_window_matrices.get(&window_id) else {
            tracing::debug!(
                window = params.window_id,
                "cursor-only declined: no retained matrix for this window yet"
            );
            return None;
        };
        let live_buffer = if prev.key.point != curr_key.point {
            evaluator
                .buffer_manager()
                .get(neovm_core::buffer::BufferId(params.buffer_id))
        } else {
            None
        };
        // GNU `composition_break_at_point` (`src/xdisp.c:17235-17263`, `20562`):
        // moving point strictly into or out of a valid static composition
        // decomposes or recomposes the row, so cursor-only replay must decline.
        if let Some(buffer) = live_buffer
            && crate::neovm_bridge::point_breaks_static_composition(
                buffer,
                neovm_core::buffer::CharPos0::new(prev.key.point.max(0) as usize),
                neovm_core::buffer::CharPos0::new(curr_key.point.max(0) as usize),
            )
        {
            return None;
        }
        let replay = prev.cursor_only_replay_with_forced_start(curr_key, false, live_buffer);
        let mut replay = match replay {
            Ok(replay) => replay,
            Err(reason) => {
                // The edit path reports why it declined; without the same
                // report here a window that silently full-rebuilds every frame
                // is invisible, which is exactly how the LSP fixture hid two of
                // its three windows.
                tracing::debug!(
                    window = params.window_id,
                    validity = ?prev.validity,
                    ?reason,
                    differing = ?prev.key.differing_fields(curr_key),
                    "cursor-only declined by the retained matrix"
                );
                return None;
            }
        };
        // The row key cannot see interval mutations on an existing string.
        // A missing/expired producer certificate must never retain selection.
        // Validate only after the cheap matrix/key check accepts replay.
        if !self
            .retained_frame
            .and_then(|frame| self.frame_visual_histories.get(frame))
            .and_then(|history| history.cursor_sources_for(window_id))
            .is_some_and(|sources| sources.can_replay() && sources.unchanged())
        {
            return None;
        }
        if prev.chrome_reusable_after_cursor_move(
            &replay,
            chrome_reuse_context(frame_id, params, evaluator, prev),
        ) && let Some(chrome) = prev.retained_chrome()
        {
            crate::neovm_bridge::CHROME_ROWS_REUSED
                .fetch_add(chrome.rows.len(), std::sync::atomic::Ordering::Relaxed);
            replay.chrome = Some(chrome);
        } else if crate::incremental_layout::chrome_memo::chrome_memo_mode().enabled() {
            replay.chrome_memo = prev.chrome_memo();
        }
        Some(replay)
    }

    /// GNU `try_window_id` return `2` (`src/xdisp.c:22776-22814`): when an edit
    /// occurred strictly below the visible viewport and ZV is not visible in
    /// the window, reuse all retained body rows verbatim while still evaluating
    /// chrome (mode-line `%p` / `*`) freshly via `chrome_memo`.
    fn build_offscreen_below_edit_replay(
        &self,
        frame_id: neovm_core::window::FrameId,
        params: &WindowParams,
        curr_key: &RetainedWindowKey,
        evaluator: &neovm_core::emacs_core::Context,
    ) -> Option<CursorOnlyReplay> {
        if !self.allow_below_reuse
            || crate::incremental_layout::edit_sync::edit_sync_mode()
                != crate::incremental_layout::edit_sync::EditSyncMode::Sync
            || self.retained_frame != Some(frame_id)
        {
            return None;
        }
        let window_id = DisplayWindowId::new(params.window_id);
        let prev = self.retained_window_matrices.get(&window_id)?;
        if prev.key.overlay_digest != curr_key.overlay_digest {
            return None;
        }
        let history = self.frame_visual_histories.get(frame_id)?;
        // A `display (when ...)` form can inspect `(point-max)` or buffer state
        // changed by the off-screen edit; fail closed unless `NoSites` is proven.
        if history.display_when_for(window_id)?.record
            != crate::display_when::DisplayWhenRecord::NoSites
        {
            return None;
        }
        let sources_ok = self
            .retained_frame
            .and_then(|frame| self.frame_visual_histories.get(frame))
            .and_then(|history| history.cursor_sources_for(window_id))
            .is_some_and(|sources| sources.can_replay() && sources.unchanged());
        if !sources_ok {
            return None;
        }
        let buffer = evaluator
            .buffer_manager()
            .get(neovm_core::buffer::BufferId(params.buffer_id))?;
        let baseline = prev.prove_damage_baseline(buffer)?;
        let Some((pre_start, _pre_end)) = *self
            .pre_fontify_dirty_spans
            .get(&params.buffer_id)
            .unwrap_or(&None)
        else {
            return None;
        };
        let dirty_start = baseline.combined_dirty_char_start_0(
            pre_start,
            self.pre_fontify_gnu_beg_unchanged
                .get(&params.buffer_id)
                .copied(),
        );
        if prev.key.point != curr_key.point
            && crate::neovm_bridge::point_breaks_static_composition(
                buffer,
                neovm_core::buffer::CharPos0::new(prev.key.point.max(0) as usize),
                neovm_core::buffer::CharPos0::new(curr_key.point.max(0) as usize),
            )
        {
            return None;
        }
        let mut replay = prev
            .offscreen_below_edit_replay(curr_key, dirty_start, Some(buffer))
            .ok()?;
        // Never blindly reuse retained chrome after a buffer edit (`%p`, `*`,
        // or buffer size in the mode-line may change); keep `chrome: None` and
        // attach `chrome_memo` so mode-line Lisp is evaluated freshly.
        if crate::incremental_layout::chrome_memo::chrome_memo_mode().enabled() {
            replay.chrome_memo = prev.chrome_memo();
        }
        Some(replay)
    }

    fn scroll_replay_faces_admitted(
        replay: &ScrollReplay,
        retry_retained_faces: Option<&(Option<FrameFaceGeneration>, Vec<FaceId>)>,
        retry_continuation_generation: Option<FrameFaceGeneration>,
    ) -> bool {
        match (retry_retained_faces, retry_continuation_generation) {
            (Some((generation, faces)), _) => {
                *generation == Some(replay.face_generation)
                    && replay
                        .retained_face_ids()
                        .iter()
                        .filter(|id| **id != FaceId::new(0))
                        .all(|id| faces.binary_search(id).is_ok())
            }
            (None, Some(generation)) => generation == replay.face_generation,
            (None, None) => false,
        }
    }

    /// Phase 2: if this window's previous-frame matrix can be reused after a
    /// whole-row scroll (overlapping rows shifted, only newly-exposed rows
    /// walked), return the scroll replay; else `None`. Selected window only, for
    /// the same reason as [`Self::build_cursor_only_replay`].
    fn build_scroll_replay(
        &self,
        params: &WindowParams,
        curr_key: &RetainedWindowKey,
        evaluator: &neovm_core::emacs_core::Context,
    ) -> Option<ScrollReplay> {
        if !params.selected {
            return None;
        }
        let window_id = DisplayWindowId::new(params.window_id);
        let prev = self.retained_window_matrices.get(&window_id)?;
        if curr_key.window_start < prev.key.window_start
            && (!crate::incremental_layout::edit_sync::scroll_back_enabled()
                || !Self::small_backward_scroll(prev, curr_key, window_id, evaluator))
        {
            return None;
        }

        // A genuine scroll keeps walking chrome, and structurally rather than by
        // trusting a trigger: `%p` is computed from window-start/window-end, so
        // chrome whose visible region moved is stale by definition. Leaving
        // `chrome` at `None` is that decision. (GNU agrees from the other side —
        // its scroll commands all call `wset_update_mode_line`, window.c:6279,
        // 6418, 6603, 6864.)
        let live_buffer = evaluator
            .buffer_manager()
            .get(neovm_core::buffer::BufferId(params.buffer_id));
        let mut replay = prev
            .scroll_replay_with_buffer(curr_key, live_buffer)
            .or_else(|| {
                use crate::incremental_layout::edit_sync::{self, EditSyncMode};
                if !self.allow_below_reuse
                    || edit_sync::edit_sync_mode() != EditSyncMode::Sync
                    || !edit_sync::sync_layout_conditions(curr_key, params.scroll_margin)
                {
                    return None;
                }
                let _buffer = live_buffer?;
                if !crate::incremental_layout::face_overlay_aliases_supported(
                    crate::neovm_bridge::visible_display_value(
                        evaluator,
                        neovm_core::buffer::BufferId(params.buffer_id),
                        crate::neovm_bridge::LayoutVar::CharPropertyAliasAlist.sym_id(),
                    ),
                ) {
                    return None;
                }
                prev.face_overlay_scroll_replay_with_buffer(curr_key, live_buffer)
            })?;
        // P3.5 E2: the scrolled chrome is evaluated; it may still render the
        // string it showed (the `%p` of a long buffer rarely moves).
        if crate::incremental_layout::chrome_memo::chrome_memo_mode().enabled() {
            replay.chrome_memo = prev.chrome_memo();
        }
        Some(replay)
    }

    /// Choose reuse only when most rows can survive. Count logical lines
    /// through the text index, with a bounded scan fallback; this estimate
    /// controls optimization only. The canonical walk still measures every
    /// exposed row and proves the synchronization point before installing it.
    fn small_backward_scroll(
        previous: &RetainedWindowMatrix,
        current: &RetainedWindowKey,
        window_id: DisplayWindowId,
        evaluator: &neovm_core::emacs_core::Context,
    ) -> bool {
        use neovm_core::buffer::{BufferId, CharPos0, EmacsByteRange, LineIndexBuild};
        let Some(buffer) = evaluator.buffer_manager().get(BufferId(current.buffer_id)) else {
            return false;
        };
        let from_char = current.window_start.max(0) as usize;
        let to_char = previous.key.window_start.max(0) as usize;
        let from = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(from_char));
        let to = buffer.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(to_char));
        let limit = previous
            .matrix
            .rows
            .iter()
            .filter(|row| row.enabled && !RetainedWindowMatrix::is_chrome_role(row.role))
            .count()
            / 2;
        if to.get().saturating_sub(from.get()) <= 65_536 {
            let range = EmacsByteRange::new(from, to);
            // An estimate that only picks an optimization: an existing index may
            // answer it, but it must not build one (the bounded scan below is the
            // documented fallback).
            let raw_within_limit = if let Some(lines) =
                buffer.indexed_newline_count(range, LineIndexBuild::ExistingOnly)
            {
                lines <= limit
            } else {
                let mut lines = 0;
                buffer
                    .try_for_each_emacs_byte_range_chunk(range, |chunk| {
                        lines += chunk.iter().filter(|byte| **byte == b'\n').count();
                        if lines > limit { Err(()) } else { Ok(()) }
                    })
                    .is_ok()
            };
            if raw_within_limit {
                return true;
            }
        }

        // The raw newline count exceeded `limit`, which happens on a 1-line
        // backward scroll whenever a folded/hidden span contains many invisible
        // newlines (e.g. >90% invisible text or folded Org/chat blocks). Re-count
        // visible newlines by skipping hidden spans under `buffer-invisibility-spec`.
        let invis_spec = crate::neovm_bridge::visible_display_value(
            evaluator,
            BufferId(current.buffer_id),
            crate::neovm_bridge::LayoutVar::BufferInvisibilitySpec.sym_id(),
        )
        .unwrap_or(neovm_core::emacs_core::value::Value::T);
        if invis_spec.is_nil() {
            return false;
        }
        let invisible_sym = neovm_core::emacs_core::value::Value::symbol(
            neovm_core::emacs_core::intern::WellKnown::Invisible.id(),
        );
        if buffer.overlays().is_empty()
            && buffer.text_props_can_prove_name_absent_without_plist_read(invisible_sym)
        {
            return false;
        }
        let window_scope = u64::try_from(window_id.get()).ok();
        let max_spans = limit.saturating_mul(4).saturating_add(64);
        let mut visible_lines = 0usize;
        let mut visible_bytes = 0usize;
        let mut pos_byte = from;
        for _ in 0..max_spans {
            if pos_byte >= to {
                return true;
            }
            let prop = buffer
                .overlays()
                .highest_priority_overlay_property_value_at_emacs_byte_pos(
                    pos_byte,
                    invisible_sym,
                    window_scope,
                )
                .or_else(|| {
                    buffer.text_props_get_property_at_emacs_byte_pos(pos_byte, invisible_sym)
                });
            let hidden = prop.is_some_and(|value| {
                crate::neovm_bridge::invisible_property_is_hidden(value, invis_spec)
            });
            let next_text_byte = buffer
                .text_props_next_single_change_after_emacs_byte_pos_bounded(
                    pos_byte,
                    invisible_sym,
                    to,
                )
                .unwrap_or(to)
                .min(to);
            let next_overlay_byte = buffer
                .overlays()
                .next_property_boundary_after_until_emacs_byte_pos(pos_byte, to, &[invisible_sym])
                .unwrap_or(to)
                .min(to);
            let next_byte = next_text_byte.min(next_overlay_byte);
            if next_byte <= pos_byte {
                return false;
            }
            if !hidden {
                let span_bytes = next_byte.get().saturating_sub(pos_byte.get());
                visible_bytes = visible_bytes.saturating_add(span_bytes);
                if visible_bytes > 65_536 {
                    return false;
                }
                let span_range = EmacsByteRange::new(pos_byte, next_byte);
                if let Some(lines) =
                    buffer.indexed_newline_count(span_range, LineIndexBuild::ExistingOnly)
                {
                    visible_lines = visible_lines.saturating_add(lines);
                    if visible_lines > limit {
                        return false;
                    }
                } else {
                    let ok = buffer
                        .try_for_each_emacs_byte_range_chunk(span_range, |chunk| {
                            visible_lines += chunk.iter().filter(|byte| **byte == b'\n').count();
                            if visible_lines > limit {
                                Err(())
                            } else {
                                Ok(())
                            }
                        })
                        .is_ok();
                    if !ok {
                        return false;
                    }
                }
            }
            pos_byte = next_byte;
        }
        false
    }

    /// Source newlines in a dirty span, the mirror of GNU `find_newline` over
    /// a changed region (backed by the buffer's newline cache; the line delta
    /// `try_window_id` scrolls its matrix by, src/xdisp.c). An existing text
    /// index answers without touching bytes; an uncovered range falls back to
    /// a chunked `\n` count. This replaces a per-character
    /// `char_at_emacs_byte_pos` walk that cost ~77 Ir per inserted character
    /// on the first redisplay after a bulk insert — the dominant linear term
    /// of a cold redisplay over a newline-less tail.
    fn span_source_newline_count(
        buffer: &neovm_core::buffer::Buffer,
        dirty_start: i64,
        dirty_end: i64,
    ) -> usize {
        use neovm_core::buffer::{CharPos0, EmacsByteRange, LineIndexBuild};
        let start = CharPos0::new(dirty_start.max(0) as usize);
        let end = CharPos0::new(dirty_end.max(0) as usize);
        let from = buffer.char_pos_to_emacs_byte_pos_clamped(start);
        let to = buffer.char_pos_to_emacs_byte_pos_clamped(end.max(start));
        let range = EmacsByteRange::new(from, to);
        // This is a scan of the CHANGED region, so its cost is the edit's,
        // never the buffer's: an existing index may answer it, but it must
        // not build one. GNU counts the same newlines with `find_newline`
        // over the changed area (src/search.c:675), whose newline cache only
        // covers regions something scanned (src/search.c:595).
        if let Some(count) = buffer.indexed_newline_count(range, LineIndexBuild::ExistingOnly) {
            return count;
        }
        let mut count = 0;
        let _ = buffer.try_for_each_emacs_byte_range_chunk(range, |chunk| {
            count += memchr::memchr_iter(b'\n', chunk).count();
            Ok::<(), std::convert::Infallible>(())
        });
        count
    }

    /// Phase 3: if this window's previous-frame matrix can be reused after a
    /// localized (plain) edit — reuse the rows above the dirty span verbatim and
    /// re-walk only the dirty line + below — return the replay (a [`ScrollReplay`]
    /// with `dvpos = 0`); else `None`. Reads the accumulated dirty char span from
    /// the buffer. Selected window only.
    fn build_edit_replay(
        &self,
        frame_id: neovm_core::window::FrameId,
        params: &WindowParams,
        curr_key: &RetainedWindowKey,
        evaluator: &neovm_core::emacs_core::Context,
    ) -> Option<ScrollReplay> {
        use crate::incremental_layout::edit_sync::{self, BelowReuse, EditSyncMode};
        // Deliberately NOT restricted to the selected window. GNU's
        // `try_window_id` (xdisp.c:22560-22960) has no such condition -- it
        // runs for whichever window `redisplay_window` is laying out -- and the
        // restriction here dated only from the fast paths' first landing
        // (ce214316a), where it was starting scope rather than a fix for
        // anything. A non-selected window that took an edit is exactly the
        // multi-window case worth catching, as `build_cursor_only_replay` says
        // in its own comment. Selection is part of `RetainedWindowKey`
        // (`selected` and `cursor_role`), so a window that GAINS or LOSES it
        // still escalates to a full relayout rather than carrying a stale
        // cursor in from the retained matrix.
        let window_id = DisplayWindowId::new(params.window_id);
        let prev = self.retained_window_matrices.get(&window_id)?;
        let buffer = evaluator
            .buffer_manager()
            .get(neovm_core::buffer::BufferId(params.buffer_id))?;
        if prev.key.overlay_digest != curr_key.overlay_digest {
            // A face-only overlay change moves no text, so the row walker
            // re-measures every changed face and the sync frontier's y-check
            // refuses a reused row whose height moved. That is why this path
            // accepts `line-spacing` and automatic paragraph direction, which
            // an edit replay must refuse; wrapping, numbered gutters,
            // trailing whitespace, horizontal scroll and a scroll margin still
            // decline in `sync_layout_conditions`.
            //
            // Fontification callbacks are deliberately NOT a refusal here:
            // jit-lock installs buffer-local `fontification-functions` in every
            // font-locked buffer, which is exactly where hl-line, show-paren
            // and region move. A face installed this frame bumps the property
            // tick, so the leaf's post-fontification freshness revalidation
            // rejects the attempt and the retry rebuilds from the new inputs
            // rather than publishing rows this plan measured without them.
            if !self.allow_below_reuse
                // The process-wide sync switch also governs this replay.
                || edit_sync::edit_sync_mode() != EditSyncMode::Sync
                || !edit_sync::sync_layout_conditions(curr_key, params.scroll_margin)
                // An alias can give an ordinary face overlay a structural
                // meaning (for example, a display-property fallback).
                || !crate::incremental_layout::face_overlay_aliases_supported(
                    crate::neovm_bridge::visible_display_value(
                        evaluator,
                        neovm_core::buffer::BufferId(params.buffer_id),
                        crate::neovm_bridge::LayoutVar::CharPropertyAliasAlist.sym_id(),
                    ),
                )
            {
                return None;
            }
            let mut replay = prev.face_overlay_replay(curr_key)?;
            // Keep evaluating mode-line Lisp. Reuse its glyphs only when the
            // existing chrome memo proves that its freshly evaluated output
            // and rendering inputs are identical.
            if crate::incremental_layout::chrome_memo::chrome_memo_mode().enabled() {
                replay.chrome_memo = prev.chrome_memo();
            }
            return Some(replay);
        }
        // The PRE-fontification span (GNU decision order): the keystroke's own
        // damage. The fontification pass has already run by now and widened
        // the live accumulator to the whole jit-lock chunk; using the live
        // range would relay every chunk row for identical faces.
        let baseline = prev.prove_damage_baseline(buffer)?;
        let Some((dirty_start, dirty_end)) = *self
            .pre_fontify_dirty_spans
            .get(&params.buffer_id)
            .unwrap_or(&None)
        else {
            tracing::debug!(
                window = params.window_id,
                differing = ?prev.key.differing_fields(curr_key),
                "edit replay declined: no keystroke damage span this frame"
            );
            return None;
        };
        let delta = curr_key.buffer_size - prev.key.buffer_size;
        use crate::incremental_layout::{EditReplayPositions, EditReplaySourceProof};
        if RetainedWindowKey::edit_scroll_eligible(&prev.key, curr_key).is_some() {
            if prev.key.point != curr_key.point
                && crate::neovm_bridge::point_breaks_static_composition(
                    buffer,
                    neovm_core::buffer::CharPos0::new(prev.key.point.max(0) as usize),
                    neovm_core::buffer::CharPos0::new(curr_key.point.max(0) as usize),
                )
            {
                return None;
            }
            let edit_scroll_dirty_start = baseline.combined_dirty_char_start_0(
                dirty_start,
                self.pre_fontify_gnu_beg_unchanged
                    .get(&params.buffer_id)
                    .copied(),
            );
            let edit_scroll_positions =
                EditReplayPositions::new(edit_scroll_dirty_start, dirty_end, delta);
            let mut edit_scroll =
                prev.edit_scroll_replay(curr_key, edit_scroll_positions, Some(buffer))?;
            if crate::incremental_layout::chrome_memo::chrome_memo_mode().enabled() {
                edit_scroll.chrome_memo = prev.chrome_memo();
            }
            return Some(edit_scroll);
        }
        let positions = EditReplayPositions::new(dirty_start, dirty_end, delta);
        let span_newlines = Self::span_source_newline_count(buffer, dirty_start, dirty_end);
        // The one-line-one-row ASCII proof is this engine's extra safety for
        // below-reuse; GNU gets the same guarantee by re-syncing its
        // regenerated region against the old matrix after the walk and never
        // scans the changed text semantically. Bound the proof by the WINDOW,
        // not the buffer: a dirty span longer than the whole narrowed region
        // the window can display (`get_narrowed_len` = width × height,
        // src/xdisp.c:3732) is never proven. That is the O(window) cap that
        // keeps a cold first redisplay after a bulk insert from walking every
        // inserted character; the window then re-lays, the bounded cost GNU
        // pays in the same situation.
        //
        // The window-start condition is narrower than GNU `try_window_id`'s
        // GIVE_UP (15), which declines whenever the start lies anywhere in the
        // changed area (`CHARPOS (start) >= first_changed_charpos && CHARPOS
        // (start) <= last_changed_charpos`, src/xdisp.c:22816-22825) and
        // re-lays with `try_window` (:21052, :21266). This replay supports the
        // bounded case GNU's give-up rejects: edit eligibility already pins
        // the window start position (`RetainedWindowKey::edit_eligible`,
        // `!window_start_moved`; the start marker stays before text inserted
        // at it, `START_INSERTION_TYPE`), so when the span merely BEGINS at
        // the window start the retained first row is dirty, nothing above it
        // is reused, and the walk starts from that same charpos with the NEW
        // text — exactly the rows `try_window` would re-lay — while the rows
        // below reuse through the usual post-walk validation. A span that
        // CROSSES a length-changing edit over the window start is the case
        // where the position stops denoting the same source text; decline it
        // like GIVE_UP (15). Properties-only damage (delta == 0) leaves every
        // character in place, so the start stays valid even inside the span.
        // The newline count above is kept: it feeds the Sync walk's damage
        // record the way GNU feeds `find_newline` counts to its matrix
        // scroll, and costs bytes-per-span rather than chars-per-span.
        let dirty_end_old = dirty_end.saturating_sub(delta);
        let window_start_inside_changed_text = delta != 0
            && dirty_start < curr_key.window_start
            && curr_key.window_start < dirty_end_old;
        let proof_scan_allowed = self.allow_below_reuse
            && !window_start_inside_changed_text
            && (dirty_end.saturating_sub(dirty_start).max(0) as usize)
                <= params
                    .source_interpretation_rows()
                    .saturating_mul(params.narrowed_width_chars());
        let (replay, span_newlines, span_structure_safe) = if edit_sync::lazy_proof_enabled()
            && self.allow_below_reuse
            && edit_sync::edit_sync_mode() == EditSyncMode::Sync
            && !edit_sync::prove_first_enabled()
            && edit_sync::sync_allowed(curr_key, params.scroll_margin, buffer)
        {
            #[cfg(test)]
            crate::incremental_layout::lazy_proof_test_support::note_lazy_entry();
            let mut observed_newlines = None;
            let mut observed_safe = None;
            let replay = prev.edit_replay_sync_lazy(curr_key, positions, || {
                #[cfg(test)]
                crate::incremental_layout::lazy_proof_test_support::note_source_proof();
                let simple = proof_scan_allowed
                    && (dirty_start..dirty_end).all(|cp| {
                        #[cfg(test)]
                        crate::incremental_layout::lazy_proof_test_support::note_char_query();
                        let byte = buffer.char_pos_to_emacs_byte_pos_clamped(
                            neovm_core::buffer::CharPos0::new(cp as usize),
                        );
                        buffer
                            .char_after_emacs_byte_pos(byte)
                            .and_then(EmacsChar::as_rust_char)
                            .is_some_and(|c| matches!(c, '\n' | ' '..='~'))
                    });
                let structure_range = neovm_core::buffer::CharRange::new(
                    neovm_core::buffer::CharPos0::new(dirty_start.max(0) as usize),
                    neovm_core::buffer::CharPos0::new(dirty_end.max(0) as usize),
                );
                let safe = simple && {
                    #[cfg(test)]
                    crate::incremental_layout::lazy_proof_test_support::note_property_query();
                    !buffer.has_any_non_nil_property_in_char_range(
                        structure_range,
                        &EditReplayStructureProperty::symbols(),
                    )
                };
                observed_newlines = Some(span_newlines);
                observed_safe = Some(safe);
                if safe {
                    EditReplaySourceProof::Simple {
                        newlines: span_newlines,
                    }
                } else {
                    EditReplaySourceProof::Rejected
                }
            });
            (replay, observed_newlines, observed_safe)
        } else {
            // Below-reuse SAFETY GATE, part 1: every char in the dirty span is
            // printable ASCII (graphic or space) or a newline — combined with
            // edit_replay's monospace + width check this proves each span line
            // still occupies exactly one row (no wrap), which is what makes the
            // rows-below reuse (shift charpos, keep pixel_y) sound. Newlines are
            // allowed because the span relays WHOLE rows: an existing newline is
            // a row boundary inside the span (jit-lock's line region includes the
            // trailing newline), and an INSERTED newline — which does change the
            // row structure — makes the bounded walk miss its expected_walk
            // end-charpos contract and bail, the same runtime backstop deletes
            // rely on. A tab or wide char escalates to above-only (the
            // cols-times-char_width fit arithmetic would lie about them). With
            // property changes feeding the accumulator, the span covers the
            // jit-lock line region, so this also vets the line's existing content.
            // A pure delete has an empty NEW span (its old extent is the deleted
            // range) — vacuously ASCII-safe; edit_replay + the post-walk
            // validation own the delete-specific safety.
            //
            // The scan itself is window-bounded through `proof_scan_allowed`
            // above (get_narrowed_len): a span longer than the window can
            // display skips the proof and pays one bounded window re-lay, and
            // a length-changing edit crossing the window start declines like
            // GNU try_window_id's GIVE_UP (15). Newlines come from
            // `span_source_newline_count`, not this scan.
            #[cfg(test)]
            if self.allow_below_reuse {
                crate::incremental_layout::lazy_proof_test_support::note_source_proof();
            }
            let simple_span = proof_scan_allowed
                && (dirty_start..dirty_end).all(|cp| {
                    #[cfg(test)]
                    crate::incremental_layout::lazy_proof_test_support::note_char_query();
                    let byte = buffer.char_pos_to_emacs_byte_pos_clamped(
                        neovm_core::buffer::CharPos0::new(cp as usize),
                    );
                    buffer
                        .char_after_emacs_byte_pos(byte)
                        .and_then(EmacsChar::as_rust_char)
                        .is_some_and(|c| matches!(c, '\n' | ' '..='~'))
                });
            // Part 2: no structure-affecting text property may cover the span.
            // Face-class props (`face`, `font-lock-face`, `fontified`) only recolor
            // glyphs; these change what the chars BECOME (replacement, hiding,
            // prefixes, composition), which invalidates the one-line-one-row proof.
            // GNU's try_window_id needs no such scan because its regenerated region
            // re-syncs against the old matrix post-walk; here the post-walk
            // `expected_walk` validation is the backstop and this scan keeps the
            // replay from being built (and bailed) pointlessly.
            let structure_range = neovm_core::buffer::CharRange::new(
                neovm_core::buffer::CharPos0::new(dirty_start.max(0) as usize),
                neovm_core::buffer::CharPos0::new(dirty_end.max(0) as usize),
            );
            let span_structure_safe = simple_span && {
                #[cfg(test)]
                crate::incremental_layout::lazy_proof_test_support::note_property_query();
                !buffer.has_any_non_nil_property_in_char_range(
                    structure_range,
                    &EditReplayStructureProperty::symbols(),
                )
            };
            let damage = EditDamage::new(dirty_start, dirty_end, delta, span_newlines);
            // P3.5 G2: under NEOMACS_LAYOUT_EDIT_SYNC=sync the rows below the edit
            // are reused by synchronizing the walk with them (GNU try_window_id),
            // which needs none of the span proofs above; they remain the fallback
            // when no row below can be synchronized with.
            let below = if self.allow_below_reuse
                && edit_sync::edit_sync_mode() == EditSyncMode::Sync
                && edit_sync::sync_allowed(curr_key, params.scroll_margin, buffer)
            {
                BelowReuse::Sync {
                    prove_fallback: span_structure_safe,
                }
            } else if span_structure_safe {
                BelowReuse::Prove
            } else {
                BelowReuse::Off
            };
            // GNU sync remains the semantic policy. Its general producer need
            // not replace the already certified single-row producer: both are
            // sealed by the existing post-walk contracts. A prove call may also
            // return an ABOVE-ONLY replay; that is a rejected proof, never a win.
            let replay = if matches!(
                below,
                BelowReuse::Sync {
                    prove_fallback: true
                }
            ) && edit_sync::prove_first_enabled()
            {
                match prev.edit_replay_with(curr_key, damage, BelowReuse::Prove) {
                    Some(proved)
                        if proved.bound_walk
                            && proved.expected_walk.is_some()
                            && prev.prove_span_matches_sync(damage, &proved) =>
                    {
                        #[cfg(test)]
                        edit_sync::note_prove_first_for_test(true);
                        Some(proved)
                    }
                    _ => {
                        #[cfg(test)]
                        edit_sync::note_prove_first_for_test(false);
                        prev.edit_replay_with(curr_key, damage, below)
                    }
                }
            } else {
                prev.edit_replay_with(curr_key, damage, below)
            };
            (replay, Some(span_newlines), Some(span_structure_safe))
        };
        let Some(mut replay) = replay else {
            if tracing::enabled!(tracing::Level::DEBUG) {
                let body: Vec<&neomacs_display_protocol::glyph_matrix::GlyphRow> = prev
                    .matrix
                    .rows
                    .iter()
                    .filter(|row| row.enabled && !RetainedWindowMatrix::is_chrome_role(row.role))
                    .map(|row| &**row)
                    .collect();
                tracing::debug!(
                    window = params.window_id,
                    differing = ?prev.key.differing_fields(curr_key),
                    validity = ?prev.validity,
                    vscroll = ?curr_key.vscroll,
                    dirty_start,
                    dirty_end,
                    delta,
                    span_newlines = ?span_newlines,
                    span_structure_safe = ?span_structure_safe,
                    body_rows = body.len(),
                    margin_rows = body
                        .iter()
                        .filter(|row| {
                            !row.glyphs
                                [neomacs_display_protocol::glyph_matrix::GlyphArea::LeftMargin.index()]
                            .is_empty()
                        })
                        .count(),
                    continued_rows = body.iter().filter(|row| row.continued).count(),
                    truncated_rows = body.iter().filter(|row| row.truncated_left).count(),
                    text_fringe_rows = body
                        .iter()
                        .filter(|row| {
                            (row.left_fringe_bitmap.is_some() || row.right_fringe_bitmap.is_some())
                                && row.displays_text
                        })
                        .count(),
                    first_dirty = body
                        .iter()
                        .position(|row| row.end_charpos as i64 >= dirty_start),
                    "edit replay declined by the retained matrix"
                );
            }
            return None;
        };
        let keep_chrome = match crate::incremental_layout::mode_line_gate::mode_line_gate() {
            crate::incremental_layout::mode_line_gate::ModeLineGate::Legacy => prev
                .chrome_reusable_after_edit_positions(
                    &replay,
                    positions,
                    chrome_reuse_context(frame_id, params, evaluator, prev),
                    |from, to| {
                        (from.max(0)..to.max(0)).any(|cp| {
                            let byte = buffer.char_pos_to_emacs_byte_pos_clamped(
                                neovm_core::buffer::CharPos0::new(cp as usize),
                            );
                            buffer.is_at_newline(byte)
                        })
                    },
                ),
            crate::incremental_layout::mode_line_gate::ModeLineGate::Gnu => self
                .gnu_edit_chrome_decision(frame_id, prev, curr_key, &mut replay, params, evaluator),
        };
        if keep_chrome && let Some(chrome) = prev.retained_chrome() {
            crate::neovm_bridge::CHROME_ROWS_REUSED
                .fetch_add(chrome.rows.len(), std::sync::atomic::Ordering::Relaxed);
            replay.chrome = Some(chrome);
        } else {
            replay.one_line_contract = None;
        }
        // P3.5 E2: a frame that evaluates the chrome -- including one whose
        // one-line contract breaks after the walk -- may render it from the
        // memo.
        if (replay.chrome.is_none() || replay.one_line_contract.is_some())
            && crate::incremental_layout::chrome_memo::chrome_memo_mode().enabled()
        {
            replay.chrome_memo = prev.chrome_memo();
        }
        Some(replay)
    }

    /// `NEOMACS_MODE_LINE_GATE=gnu`: GNU's optimization-1 decision for an
    /// edit replay's chrome. On a keep, the replay carries the post-walk
    /// contract the render must verify before the retained chrome stands.
    #[cold]
    #[inline(never)]
    fn gnu_edit_chrome_decision(
        &self,
        frame_id: neovm_core::window::FrameId,
        prev: &RetainedWindowMatrix,
        curr_key: &RetainedWindowKey,
        replay: &mut ScrollReplay,
        params: &WindowParams,
        evaluator: &neovm_core::emacs_core::Context,
    ) -> bool {
        use crate::incremental_layout::mode_line_gate::{
            EditFrameFacts, ModeLineDecision, ModeLineEvaluateReason, decide_edit_chrome,
            line_numbers_require_mode_line,
        };
        // GNU cannot keep optimization 1 with nonvisual line numbers. This
        // refusal is independent of every other clause, so do not gather
        // buffer facts or search the retained cursor row to rediscover it.
        // Only the GNU arm calls this function; the explicit legacy path is
        // unchanged. The diagnostic names this sufficient refusal clause.
        if line_numbers_require_mode_line(curr_key.display_line_numbers) {
            let decision = ModeLineDecision::Evaluate(ModeLineEvaluateReason::LineNumbersDisplayed);
            tracing::debug!(window = params.window_id, ?decision, "mode-line gate (gnu)");
            return false;
        }
        let Some(buffer) = evaluator
            .buffer_manager()
            .get(neovm_core::buffer::BufferId(params.buffer_id))
        else {
            return false;
        };
        let Some((dirty_start, dirty_end)) = self
            .pre_fontify_dirty_spans
            .get(&params.buffer_id)
            .copied()
            .flatten()
        else {
            return false;
        };
        let beg_unchanged = self
            .pre_fontify_gnu_beg_unchanged
            .get(&params.buffer_id)
            .copied()
            .unwrap_or(dirty_start);
        let frame = EditFrameFacts {
            chrome: chrome_reuse_context(frame_id, params, evaluator, prev),
            selected: params.selected,
            shows_current_buffer: evaluator.buffer_manager().current_buffer_id()
                == Some(neovm_core::buffer::BufferId(params.buffer_id)),
            other_windows_changed: self.frame_other_windows_changed,
            beg_unchanged,
            dirty_end,
        };
        let decision = decide_edit_chrome(prev, curr_key, replay, frame, buffer);
        tracing::debug!(window = params.window_id, ?decision, "mode-line gate (gnu)");
        match decision {
            ModeLineDecision::KeepRetained(contract) => {
                replay.one_line_contract = Some(contract);
                true
            }
            ModeLineDecision::Evaluate(_) => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    /// The overlay-view character span for one window attempt.
    ///
    /// The view must cover what the walk consumes. The accepted previous
    /// window end is the measured consumed span; a full visible budget of
    /// margin covers ordinary growth. Even on the first frame (when no
    /// previous span is recorded), `minimum_end + budget` keeps the initial
    /// overlay snapshot window-sized instead of copying the entire buffer.
    /// Invisible overlays can make the walk consume far past this span; that
    /// attempt is rejected (`OverlayViewUnusable::Exhausted`) and retried with
    /// the whole-buffer view, so a range view never commits a subset answer.
    fn overlay_view_char_span_for(
        &self,
        params: &WindowParams,
        buffer: &neovm_core::buffer::Buffer,
    ) -> Option<(usize, usize)> {
        // `visible_char_bound` returns an unbounded budget when the source
        // extent is AccessibleEnd; the overlay view must stay window-sized in
        // that mode too, so derive the viewport rows from the text-area
        // geometry instead of the source-interpretation row count.
        let cols = (params.text_bounds.width / params.char_width.max(1.0)).ceil() as usize;
        let rows = (params.text_bounds.height / params.char_height.max(1.0))
            .ceil()
            .max(1.0) as usize;
        let screenful = rows.saturating_mul(cols).max(1);
        let budget = screenful.saturating_mul(4).max(8192);
        let first = (params.window_start.max(0) as usize).saturating_sub(screenful);
        let minimum_end = first.saturating_add(budget);
        let end_anchor = match self
            .retained_window_matrices
            .get(&DisplayWindowId::new(params.window_id))
            .and_then(|matrix| matrix.display_snapshot.visible_buffer_span())
        {
            Some(previous_span) => {
                let previous_start =
                    neovm_core::buffer::CharPos0::from_lisp(previous_span.start()).get();
                let previous_end = neovm_core::buffer::CharPos0::from_lisp(previous_span.end())
                    .get()
                    .saturating_add(1);
                // Carry forward `previous_end` only when the new viewport overlaps or
                // adjoins the previous one (e.g. scrolling/editing across an invisible
                // span). A large jump backward (such as `G` -> `gg` in a long log
                // buffer) must not stretch the range view from the new top all the way
                // to the old bottom and snapshot the entire buffer's overlays.
                if previous_start <= minimum_end && first <= previous_end {
                    previous_end.max(minimum_end)
                } else {
                    minimum_end
                }
            }
            None => minimum_end,
        };
        let end = end_anchor
            .saturating_add(budget)
            .min(buffer.total_char_end_pos().get());
        Some((first.min(end), end))
    }

    /// GNU `back_to_previous_visible_line_start` (`src/xdisp.c:7808-7879`):
    /// walk backward from `start_byte` to the start of the visible logical line,
    /// skipping newlines hidden by positive `selective-display` indentation,
    /// `invisible` text properties/overlays, spanning `composition` runs, or
    /// replacing `display` properties/overlays. Aborts early if the distance
    /// from `start_pos` already reaches `distance_limit`.
    fn previous_visible_line_start(
        buffer: &neovm_core::buffer::Buffer,
        window_id: u64,
        window_system: bool,
        start_pos: neovm_core::buffer::CharPos0,
        start_byte: neovm_core::buffer::EmacsBytePos,
        begv: neovm_core::buffer::CharPos0,
        begv_byte: neovm_core::buffer::EmacsBytePos,
        zv: neovm_core::buffer::CharPos0,
        zv_byte: neovm_core::buffer::EmacsBytePos,
        selective_display: i32,
        tab_width: i32,
        distance_limit: usize,
    ) -> Option<neovm_core::buffer::CharPos0> {
        use crate::neovm_bridge::LayoutBufferView;
        use neovm_core::buffer::{EmacsBytePos, EmacsByteRange};
        use neovm_core::emacs_core::value::Value;

        let text_props = crate::neovm_bridge::RustTextPropAccess::new_for_window(buffer, window_id);
        let comp_sym = Value::symbol(&crate::fixed_symbols::COMPOSITION);
        let display_lookup = crate::neovm_bridge::LayoutCharPropertyLookup::new(
            buffer,
            Value::symbol(&crate::fixed_symbols::DISPLAY),
        );
        let display_target =
            crate::display_property::DisplayPropertyTarget::for_window_system(window_system);
        let tab_w = tab_width.max(1) as usize;
        let mut cur_byte = start_byte;
        while cur_byte > begv_byte {
            // GNU `back_to_previous_line_start` (`src/xdisp.c:7573-7581`):
            // step back past the character immediately preceding `cur_byte`,
            // then search backward for the preceding newline.
            let search_end = EmacsBytePos::new(cur_byte.get().saturating_sub(1));
            let Some(nl_byte) = buffer.prev_newline_emacs_byte(search_end, begv_byte) else {
                return (start_pos.get().saturating_sub(begv.get()) < distance_limit)
                    .then_some(begv);
            };
            let cand_byte = EmacsBytePos::new(nl_byte.get().saturating_add(1));
            let cand_char = buffer.emacs_byte_pos_to_char_pos_clamped(cand_byte);
            if start_pos.get().saturating_sub(cand_char.get()) >= distance_limit {
                return None;
            }
            if selective_display > 0 && selective_display < i32::MAX {
                // GNU `indented_beyond_p` (`src/indent.c:1097-1106`): blank
                // lines inherit the preceding non-empty line's indentation,
                // and lines with `position_indentation >= selective_display`
                // are hidden.
                let mut check_byte = cand_byte;
                while check_byte > begv_byte && buffer.emacs_byte_at_pos(check_byte) == Some(b'\n')
                {
                    let prev_search = EmacsBytePos::new(check_byte.get().saturating_sub(1));
                    check_byte = buffer
                        .prev_newline_emacs_byte(prev_search, begv_byte)
                        .map_or(begv_byte, |p| EmacsBytePos::new(p.get().saturating_add(1)));
                }
                let mut col = 0usize;
                let mut scan = check_byte;
                while scan < zv_byte {
                    match buffer.emacs_byte_at_pos(scan) {
                        Some(b' ') => col += 1,
                        Some(b'\t') => col += tab_w - (col % tab_w),
                        _ => break,
                    }
                    scan = EmacsBytePos::new(scan.get().saturating_add(1));
                }
                if col >= selective_display as usize {
                    cur_byte = cand_byte;
                    continue;
                }
            }
            let nl_char = buffer.emacs_byte_pos_to_char_pos_clamped(nl_byte);
            if text_props.invisible_status_at(nl_char.get() as i64)
                != crate::neovm_bridge::InvisibleStatus::Visible
            {
                cur_byte = cand_byte;
                continue;
            }
            // GNU `src/xdisp.c:7846-7848`: if a composition spans across the
            // newline into `cand_char` (`beg < cand_char`), continue searching
            // from the start of the composition.
            if cand_char < zv
                && buffer.layout_text_prop_present_anywhere(comp_sym)
                && let Some((_, comp_start, _)) =
                    buffer.layout_single_text_prop_unclipped_char_range(cand_char, comp_sym, None)
                && comp_start < cand_char
            {
                let beg = comp_start.max(begv);
                cur_byte = buffer.char_pos_to_emacs_byte_pos_clamped(beg);
                continue;
            }
            // GNU `src/xdisp.c:7852-7867`: if the newline at `nl_char` is
            // replaced by a `display` property/overlay (`handle_display_prop`
            // returns `HANDLED_RETURN`), continue searching from the start of
            // that overlay or text-property interval.
            if let Some(source) =
                display_lookup.overlay_or_text_source_at(buffer, nl_byte, Some(window_id))
            {
                let classified = crate::display_property::classify_display_property_at(
                    source.value,
                    &crate::display_when::DisplayWhenConditions::Structural,
                    crate::display_property::DisplayPropertyObject::Buffer,
                    display_target,
                    crate::display_when::DisplayWhenLookup::buffer_at_char_pos(nl_char.get() as i64),
                );
                if classified.replacement().is_some() {
                    let beg_byte = if let Some(overlay) = source.overlay {
                        buffer
                            .layout_overlays()
                            .overlay_start_emacs_byte_pos(overlay)
                    } else {
                        display_lookup
                            .effective_text_extent_at(
                                buffer,
                                nl_byte,
                                EmacsByteRange::new(begv_byte, zv_byte),
                            )
                            .map(|range| range.start())
                    };
                    if let Some(beg_byte) = beg_byte {
                        cur_byte = beg_byte.max(begv_byte).min(nl_byte);
                        continue;
                    }
                }
            }
            return Some(cand_char);
        }
        (start_pos.get().saturating_sub(begv.get()) < distance_limit).then_some(begv)
    }

    /// GNU `compute_window_start_on_continuation_line` trigger check
    /// (`src/xdisp.c:19718-19811`, `:20575-20580`, `:20993-21022`).
    ///
    /// Returns `Some(ContinuationStartMeasurement)` only when `window_start`
    /// sits mid-logical-line (not at `BEGV` and not immediately after `\n`)
    /// AND either GNU call site triggers, with `line_start <= PT` and
    /// `start_pos - line_start < WINDOW_TOTAL_LINES(w) * WINDOW_TOTAL_COLS(w)`.
    fn maybe_begin_continuation_window_start_snap(
        &self,
        evaluator: &neovm_core::emacs_core::Context,
        params: &WindowParams,
        purpose: LayoutPurpose,
        attempt_mode: FrameAttemptMode,
    ) -> Option<ContinuationStartMeasurement> {
        use crate::types::LayoutCharPos0;
        use neovm_core::buffer::{CharPos0, EmacsBytePos};

        if purpose != LayoutPurpose::Redisplay || attempt_mode != FrameAttemptMode::Converging {
            return None;
        }

        let buf_id = neovm_core::buffer::BufferId(params.buffer_id);
        let buffer = evaluator.buffer_manager().get(buf_id)?;
        let begv_byte = buffer.point_min_emacs_byte_pos();
        let begv = buffer.emacs_byte_pos_to_char_pos_clamped(begv_byte);
        let zv_byte = buffer.point_max_emacs_byte_pos();
        let zv = buffer.point_max_char_pos();
        let start_pos = CharPos0::new(params.window_start.max(0) as usize).clamp(begv, zv);
        if start_pos <= begv {
            return None;
        }
        let start_byte = buffer.char_pos_to_emacs_byte_pos_clamped(start_pos);
        if start_byte <= begv_byte {
            return None;
        }
        let prev_byte = EmacsBytePos::new(start_byte.get().saturating_sub(1));
        if buffer.emacs_byte_at_pos(prev_byte) == Some(b'\n') {
            return None;
        }

        let point_char = CharPos0::new(params.point.max(0) as usize).clamp(begv, zv);
        let wid = DisplayWindowId::new(params.window_id);
        // GNU `set_window_buffer` resets `w->start_at_line_beg = false`; a
        // missing retained matrix or one from a different buffer starts false.
        let prev_start_at_line_beg = self
            .retained_window_matrices
            .get(&wid)
            .filter(|prev| prev.key.buffer_id == params.buffer_id)
            .is_some_and(|prev| prev.start_at_line_beg);
        let modified_gate = if !params.force_start
            && !prev_start_at_line_beg
            && !evaluator
                .builtin_var_value_by_name("track-mouse")
                .is_some_and(|v| !v.is_nil())
        {
            self.pre_fontify_dirty_spans
                .get(&params.buffer_id)
                .copied()
                .flatten()
                .map(|(dirty_start, dirty_end)| {
                    let beg_unchanged = self
                        .pre_fontify_gnu_beg_unchanged
                        .get(&params.buffer_id)
                        .copied()
                        .unwrap_or(dirty_start);
                    ModifiedBeforeStartGate {
                        beg_unchanged: LayoutCharPos0::new(beg_unchanged),
                        dirty_end: LayoutCharPos0::new(dirty_end),
                    }
                })
        } else {
            None
        };

        let start_layout = LayoutCharPos0::new(start_pos.get() as i64);
        let trigger =
            if evaluator.gnu_current_matrix_change_pending() || self.frame_other_windows_changed {
                // GNU `src/xdisp.c:20575-20580`: `windows_or_buffers_changed != 0`.
                // If `!w->force_start` and Call site 2's preconditions hold, GNU
                // also evaluates `src/xdisp.c:20993-21022` on the snapped start in
                // the same redisplay.
                ContinuationStartTrigger::WindowsOrBuffersChanged {
                    then_modified_before_start: modified_gate,
                }
            } else {
                // GNU `src/xdisp.c:20993-21022`: `!w->start_at_line_beg && NILP(track_mouse)
                // && start > BEGV && start > BEG + beg_unchanged && start <= Z - end_unchanged`.
                let gate = modified_gate?;
                if point_char < start_pos || !gate.contains(start_layout) {
                    return None;
                }
                ContinuationStartTrigger::ModifiedBeforeStart
            };

        // GNU `src/xdisp.c:19757`: `WINDOW_TOTAL_LINES (w) * WINDOW_TOTAL_COLS (w)`
        // (total window bounds including mode line, fringes, margins, dividers),
        // truncating pixel_width / char_width and pixel_height / char_height
        // just like GNU `window_resize_apply` (`src/window.c:4828, 4837`).
        let total_cols =
            ((params.bounds.width / params.char_width.max(1.0)).max(0.0) as usize).max(1);
        let total_lines =
            ((params.bounds.height / params.char_height.max(1.0)).max(0.0) as usize).max(1);
        let distance_limit = total_lines.saturating_mul(total_cols);

        let line_start = Self::previous_visible_line_start(
            buffer,
            params.window_id as u64,
            params.window_system,
            start_pos,
            start_byte,
            begv,
            begv_byte,
            zv,
            zv_byte,
            params.selective_display,
            params.tab_width,
            distance_limit,
        )?;
        if line_start > point_char {
            return None;
        }

        Some(ContinuationStartMeasurement::new(
            start_layout,
            LayoutCharPos0::new(point_char.get() as i64),
            LayoutCharPos0::new(zv.get() as i64),
            LayoutCharPos0::new(line_start.get() as i64),
            trigger,
        ))
    }

    fn layout_window_rust<FS: crate::neovm_bridge::FaceServices>(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        frame_id: neovm_core::window::FrameId,
        params: &WindowParams,
        frame_params: &FrameParams,
        layout_box: &WindowLayoutBox,
        face_services: &FS,
        reserve_right_border_col: bool,
        remaining_visibility_retries: usize,
        viewport_resolution: ViewportResolutionPhase,
        // A walk that consumed at or past a window-range overlay view must be
        // retried once with the whole-buffer view. `true` selects it.
        overlay_view_full: bool,
        // After a repeated live-view staleness hit in one window attempt,
        // fall back to a captured overlay snapshot to bound retries.
        overlay_view_force_captured: bool,
        // A previous attempt's row walk painted an automatic composition
        // outside the visible-range resolution pass (`None` = no widening).
        // `Some(from, through)` resolves at least that range; `(0,
        // usize::MAX)` resolves every span the snapshot captured.
        automatic_composition_resolve: Option<(usize, usize)>,
        // Phase A (gather) classified this window's incremental fast path against
        // the *original* params (before any echo-buffer swap below), reading the
        // same retained key the predicate was snapshotted from. Phase B (here)
        // consumes the plan inside the render path in place of the body walk.
        // `is_edit` only steers the commit-path stats classification.
        cursor_only_replay: Option<CursorOnlyReplay>,
        scroll_replay: Option<ScrollReplay>,
        retry_retained_faces: Option<&(Option<FrameFaceGeneration>, Vec<FaceId>)>,
        retry_continuation_generation: Option<FrameFaceGeneration>,
        is_edit: bool,
        tall_point_row_temp_scroll_step: bool,
        tall_point_row_settled: bool,
        tall_point_row_initial_extra: i64,
        position_publication: WindowPositionPublication,
        // Whether this attempt still needs to evaluate/measure chrome. The
        // retry after `WindowChrome` uses the already measured metrics.
        remeasure_chrome: bool,
        lisp_ledger: &mut RedisplayLispLedger,
        topology_generation: u64,
        face_attempt: &FrameFaceAttempt,
        attempt_mode: FrameAttemptMode,
        allow_prepass_recollect: bool,
        capture_chrome_for_exhaustion: bool,
        prepass_recollect: &mut PrepassRecollectState,
        precomputed_key: WindowRetentionPolicy,
        saved_force_start_point: &mut Option<
            neovm_core::emacs_core::eval::ForceStartSavedBufferPoint,
        >,
    ) -> LeafLayoutAttempt {
        #[cfg(test)]
        {
            *self
                .last_frame_window_layout_attempts
                .entry(neovm_core::window::WindowId(params.window_id as u64))
                .or_insert(0) += 1;
        }
        evaluator.sync_image_file_path_environment_for_buffer(Some(neovm_core::buffer::BufferId(
            params.buffer_id,
        )));
        // A row walk may finish before coverage, freshness or viewport checks
        // reject it. Keep its sole snapshot local until Completed transfers it
        // to the frame coordinator; all other returns drop the candidate.
        let mut window_snapshot = None;
        let mut source_capture = crate::cursor_source_dependencies::Capture::begin(evaluator);
        let source_window = DisplayWindowId::new(params.window_id);
        lisp_ledger.cursor_sources.remove(&source_window);
        let previous_sources = if cursor_only_replay.is_some() || scroll_replay.is_some() {
            lisp_ledger
                .replay_sources
                .get(&source_window)
                .cloned()
                .or_else(|| {
                    self.frame_visual_histories
                        .get(frame_id)
                        .and_then(|history| history.cursor_sources_for(source_window))
                })
        } else {
            None
        };
        let (cursor_only_replay, scroll_replay) =
            if cursor_only_replay.is_some() || scroll_replay.is_some() {
                let sources_current = previous_sources
                    .as_ref()
                    .is_some_and(|sources| sources.can_replay() && sources.unchanged());
                if sources_current {
                    (cursor_only_replay, scroll_replay)
                } else {
                    (None, None)
                }
            } else {
                (None, None)
            };
        let face_resolver = face_services.resolver();
        #[cfg(test)]
        let _viewport_retry_depth = viewport_retry_depth_probe::Guard::enter();
        tracing::debug!(
            "layout_window_rust: enter win={} start={} point={} remaining={} phase={:?}",
            params.window_id,
            params.window_start,
            params.point,
            remaining_visibility_retries,
            viewport_resolution,
        );
        let orig_params = params;
        let is_continuation_snap = matches!(
            &viewport_resolution,
            ViewportResolutionPhase::ContinuationSnap(_)
        );
        let window_id = neovm_core::window::WindowId(params.window_id as u64);
        let live_window_start = ResolvedWindowStart::from_layout_charpos(params.window_start);
        let resolved_window_start = match &viewport_resolution {
            ViewportResolutionPhase::Resolve => lisp_ledger
                .exact_hook_resume(window_id, live_window_start)
                .unwrap_or_else(|| {
                    if let Some(replay) = cursor_only_replay.as_ref() {
                        ResolvedWindowStart::from_layout_charpos(replay.window_start)
                    } else {
                        resolve_leaf_window_start(
                            evaluator,
                            params,
                            frame_params,
                            layout_box,
                            position_publication,
                            scroll_replay.is_some(),
                            attempt_mode != FrameAttemptMode::ExhaustionSnapshot,
                        )
                    }
                }),
            ViewportResolutionPhase::Measure(measurement) => {
                ResolvedWindowStart::from_layout_charpos(measurement.probe_window_start().get())
            }
            ViewportResolutionPhase::ContinuationSnap(measurement) => {
                ResolvedWindowStart::from_layout_charpos(measurement.probe_start().get())
            }
            ViewportResolutionPhase::Commit(window_start) => *window_start,
        };
        let resolved_params;
        let force_full_presentation = self.fonts.is_visible()
            && matches!(
                params.snapshot_content_kind,
                neovm_core::window::SnapshotContentKind::GeometryOnly {
                    backend: neovm_core::window::WindowLayoutBackend::TerminalCells,
                    ..
                }
            );
        let params = if resolved_window_start.get() == params.window_start
            && !force_full_presentation
            && !is_continuation_snap
        {
            params
        } else {
            resolved_params = {
                let mut resolved = params.clone();
                resolved.window_start = resolved_window_start.get();
                if let ViewportResolutionPhase::ContinuationSnap(ref measurement) =
                    viewport_resolution
                {
                    // Measurement probe only: never clamp point, stop as soon as
                    // the canonical walk crosses `probe_stop_charpos`, and skip
                    // chrome evaluation via `SynchronousQueryEnd` below.
                    resolved.force_start = false;
                    resolved.measurement_stop_after_charpos =
                        Some(measurement.probe_stop_charpos());
                }
                if force_full_presentation {
                    resolved.snapshot_content_kind =
                        neovm_core::window::SnapshotContentKind::FullPresentation;
                }
                resolved
            };
            &resolved_params
        };
        let scroll_hook_site = WindowScrollHookSite::new(window_id, resolved_window_start);
        let site_publication = if attempt_mode == FrameAttemptMode::ExhaustionSnapshot
            && matches!(position_publication, WindowPositionPublication::Redisplay)
        {
            // Commit the resolved window start without invoking
            // `window-scroll-functions` Lisp during ExhaustionSnapshot.
            WindowPositionPublication::RedisplayResumedScrollHook
        } else if params.is_minibuffer()
            && matches!(position_publication, WindowPositionPublication::Redisplay)
            && evaluator.gnu_redisplay_transaction_active()
            && lisp_ledger
                .mini_eob_scroll
                .completed(window_id, neovm_core::buffer::BufferId(params.buffer_id))
        {
            WindowPositionPublication::RedisplayMiniEobFallback
        } else {
            lisp_ledger.publication_for_site(position_publication, scroll_hook_site)
        };
        let effective_publication = if is_continuation_snap {
            // Continuation probes discard their rows and never present chrome,
            // publish `window-end`, or mutate live window state (`glyph_matrix_row_scale`).
            WindowPositionPublication::SynchronousQueryEnd
        } else {
            site_publication
        };
        if !matches!(
            &viewport_resolution,
            ViewportResolutionPhase::Measure(_) | ViewportResolutionPhase::ContinuationSnap(_)
        ) && let Some(effect) = site_publication.publish_window_start(
            evaluator,
            frame_id,
            window_id,
            resolved_window_start,
        ) {
            return LeafLayoutAttempt::Effect(effect);
        }
        // When `resolve_leaf_window_start` discovers a new `window_start`
        // before walking (for example, point stepping off the bottom of a
        // window whose last row fit without clipping), classify a `ScrollReplay`
        // in place against the Phase-A-admitted retained matrix instead of
        // walking every body row from scratch or paying for an extra leaf
        // attempt. Never bypass `force_start` (GNU keeps `force_start` after
        // clamping `startp` to BEGV/ZV, moving point into the window instead
        // of scrolling).
        let (mut scroll_replay, mut is_edit, mut tall_point_row_temp_scroll_step) =
            (scroll_replay, is_edit, tall_point_row_temp_scroll_step);
        if matches!(viewport_resolution, ViewportResolutionPhase::Resolve)
            && !orig_params.force_start
            && resolved_window_start.get() != orig_params.window_start
            && scroll_replay.is_none()
            && cursor_only_replay.is_none()
            && (retry_retained_faces.is_some() || retry_continuation_generation.is_some())
            && previous_sources
                .as_ref()
                .is_some_and(|sources| sources.can_replay() && sources.unchanged())
            && let Some(replay) = {
                let curr_key = RetainedWindowKey::from_params(params, *layout_box, evaluator);
                self.build_scroll_replay(params, &curr_key, evaluator)
                    .filter(|replay| RowDirections::hold_for_scroll(evaluator, params, replay))
            }
            && Self::scroll_replay_faces_admitted(
                &replay,
                retry_retained_faces,
                retry_continuation_generation,
            )
        {
            scroll_replay = Some(replay);
            is_edit = false;
            tall_point_row_temp_scroll_step = false;
        }
        // How much of the window this layout will actually (re)produce.  A
        // scroll replay regenerates only the newly exposed rows; the rest
        // are reused with their advances already baked in.  Record the first
        // regenerated position and the newly exposed row count so the
        // composition resolver can cover just that band.  A cursor-only
        // replay leaves `scroll_replay` None and keeps the full range.
        let replay_composition_walk = scroll_replay.as_ref().map(|replay| {
            (
                usize::try_from(replay.walk_start.get().max(0)).unwrap_or(0),
                replay.exposed_row_count,
            )
        });
        // When a reused row starts BELOW the regenerated start (an upward
        // scroll or an edit above the viewport), the regenerated band ends at
        // that row's source position; the rows below it are reused and need
        // no resolution.  `None` means the walk regenerates to the window end
        // (a downward scroll).
        let replay_first_reused_below_start =
            replay_composition_walk.and_then(|(walk_start, _)| {
                scroll_replay.as_ref().and_then(|replay| {
                    replay
                        .reused_row_snapshots
                        .iter()
                        .filter_map(|row| row.start_buffer_pos)
                        .map(|pos| neovm_core::buffer::CharPos0::from_lisp(pos).get())
                        .filter(|start| *start > walk_start)
                        .min()
                })
            });
        tracing::debug!(
            target: "neomacs_layout_engine::composition_resolver",
            replay = scroll_replay.is_some(),
            cursor_only = cursor_only_replay.is_some(),
            ?replay_composition_walk,
            ?replay_first_reused_below_start,
            "composition walk scope"
        );
        let buf_id = neovm_core::buffer::BufferId(params.buffer_id);

        // GNU reaches `handle_fontified_prop` from this leaf's display
        // iterator, after `run_window_scroll_functions` and before body/chrome
        // production. Keep fontification leaf-local so sibling windows cannot
        // run Lisp ahead of this window's scroll hook.
        evaluator.setup_thread_locals();
        let accessible_start = params.accessible_start_charpos().get();
        let walk_end = params.walk_end_charpos().get();
        let prepass_walk_end = params
            .measurement_stop_after_charpos
            .map_or(walk_end, |stop| stop.get().saturating_add(1).min(walk_end));
        let window_start = params.window_start_charpos().get().max(accessible_start);
        let max_rows = i64::try_from(params.source_interpretation_rows()).unwrap_or(i64::MAX);
        // GNU reads `w->window_end_valid` once, at the start of
        // `redisplay_window`, and it is one input of
        // `current_matrix_up_to_date_p` (src/xdisp.c:20557-20586). The walk
        // below REPUBLISHES it, so the probe gate must read this entry value,
        // not the one the completed walk leaves behind.
        let window_end_valid_at_entry = evaluator
            .frame_manager()
            .get(frame_id)
            .and_then(|frame| frame.find_window(window_id))
            .and_then(neovm_core::window::Window::window_end_valid)
            == Some(true);
        // Speculative pre-walk span.  Live redisplay lets a fontifying hook
        // (jit-lock style) mark text before the walk; synchronous queries use
        // `PrepassObserveOnly` (read-only coverage check without invoking
        // callbacks) so only text the display walk actually reaches — bounded
        // by the window bottom — is fontified via the post-walk coverage pass
        // below, matching GNU's `handle_fontified_prop` extent.
        let mut fontify_end = window_start
            .saturating_add(max_rows.saturating_mul(200))
            .min(prepass_walk_end);
        // GNU `pos_visible_p` (src/xdisp.c:1772-1774) stops at `charpos` (plus
        // completing that row in `line_bottom_y`). Do not speculatively
        // prepass-fontify rows beyond `query_target`; any unfontified tail of
        // the target row itself is still caught by the walk's coverage pass.
        // When the buffer has non-nil `buffer-invisibility-spec` and may carry
        // `invisible` text/overlay properties (or a `category` symbol whose
        // plist carries `invisible`), skip speculative prepass altogether and
        // let the visibility-aware coverage pass invoke `fontification-functions`
        // at visible stops plus the first char of each skipped invisible run
        // (GNU `it_props`, `src/xdisp.c:1012-1022`: `handle_fontified_prop`,
        // `src/xdisp.c:4667-4688`, runs BEFORE `handle_invisible_prop`,
        // `src/xdisp.c:5206-5244`).
        if let Some(target) = params.query_target {
            let target_end = target.get().saturating_add(1).min(walk_end);
            let may_have_invisible = position_query_span_may_have_invisible(
                evaluator,
                buf_id,
                neovm_core::buffer::CharPos0::new(window_start.max(0) as usize),
                neovm_core::buffer::CharPos0::new(target_end.max(0) as usize),
            );
            if may_have_invisible {
                fontify_end = window_start;
            } else {
                fontify_end = fontify_end.min(target_end);
            }
        }
        let Some(freshness_before_fontification) =
            evaluator.window_layout_attempt_freshness(frame_id, window_id, buf_id)
        else {
            return LeafLayoutAttempt::LogicalInputsChanged;
        };
        let display_target = crate::display_property::DisplayPropertyTarget::for_window_system(
            face_resolver.is_window_system(),
        );
        let freshness_mode = crate::attempt_freshness::mode();
        let (
            fontification_outcome,
            display_when,
            display_when_reuse,
            cursor_only_replay,
            scroll_replay,
            is_edit,
            full_walk_retained_chrome,
            freshness_after_fontification,
        ) = if attempt_mode == FrameAttemptMode::ExhaustionSnapshot {
            // Callback-inhibited exhaustion snapshot: skip prepass fontification,
            // pre-walk `display (when ...)` Lisp, and incremental fast-path reuse.
            (
                neovm_core::emacs_core::xdisp::RedisplayFontificationOutcome::Unchanged,
                crate::display_when::DisplayWhenConditions::Structural,
                DisplayWhenPrewalkReuse::None,
                None,
                None,
                false,
                None,
                std::borrow::Cow::Owned(freshness_before_fontification),
            )
        } else {
            let face_change_before_prepass = evaluator.face_change_count();
            let incoming_recollect =
                std::mem::replace(prepass_recollect, PrepassRecollectState::Fresh);
            let (
                fontification_outcome,
                run_prewalk_display_when,
                can_recollect_display_when,
                carried_display_when,
            ) = match incoming_recollect {
                PrepassRecollectState::Fresh => {
                    lisp_ledger.rows_fontification.begin_leaf(window_id, buf_id);
                    let prepass_request = if position_publication.is_synchronous_query() {
                        neovm_core::emacs_core::xdisp::RedisplayFontificationRequest::PrepassObserveOnly
                    } else {
                        neovm_core::emacs_core::xdisp::RedisplayFontificationRequest::Prepass
                    };
                    let outcome = lisp_ledger.rows_fontification.ensure(
                        evaluator,
                        buf_id,
                        window_start,
                        fontify_end,
                        params.point_charpos().get() as i64 + 1,
                        prepass_request,
                        neovm_core::emacs_core::xdisp::ProbeRow::None,
                    );
                    if evaluator.redisplay_hook_flow_pending() {
                        return LeafLayoutAttempt::AbortedByFlow;
                    }
                    let preserve_fast_path_replan =
                        (is_edit || scroll_replay.is_some() || cursor_only_replay.is_some())
                            && matches!(
                            outcome,
                            neovm_core::emacs_core::xdisp::RedisplayFontificationOutcome::Fontified
                        );
                    if allow_prepass_recollect
                        && outcome.entered_callbacks()
                        && !preserve_fast_path_replan
                        && !evaluator.has_mode_line_display_flow()
                        && !evaluator.redisplay_hook_flow_pending()
                        && evaluator.frame_manager().window_topology_generation()
                            == topology_generation
                        && evaluator.face_change_count() == face_change_before_prepass
                    {
                        lisp_ledger.prepass_freshness_rechecks += 1;
                        let after_prepass =
                            evaluator.window_layout_attempt_freshness(frame_id, window_id, buf_id);
                        if let Some(after_prepass) = after_prepass
                            && after_prepass != freshness_before_fontification
                        {
                            return LeafLayoutAttempt::PrepassInputsChanged(Box::new(
                                PrepassRecollectState::AfterFontification {
                                    outcome,
                                    fontify_end,
                                },
                            ));
                        }
                    }
                    (
                        outcome,
                        true,
                        allow_prepass_recollect && !preserve_fast_path_replan,
                        None,
                    )
                }
                PrepassRecollectState::AfterFontification {
                    outcome,
                    fontify_end: carried_end,
                } => {
                    fontify_end = carried_end;
                    (outcome, true, false, None)
                }
                PrepassRecollectState::AfterDisplayWhen {
                    outcome,
                    fontify_end: carried_end,
                    display_when,
                } => {
                    fontify_end = carried_end;
                    (outcome, false, false, Some(display_when))
                }
            };
            let accepted_display_when =
                self.frame_visual_histories
                    .get(frame_id)
                    .and_then(|history| {
                        history.display_when_for(DisplayWindowId::new(params.window_id))
                    });
            let display_when_reuse = if run_prewalk_display_when
                && cursor_only_replay.is_some()
                && !position_publication.is_synchronous_query()
                && !matches!(
                    &viewport_resolution,
                    ViewportResolutionPhase::Measure(_)
                        | ViewportResolutionPhase::ContinuationSnap(_)
                ) {
                if self.can_reuse_display_when_without_eval(
                    frame_id, window_id, buf_id, params, evaluator,
                ) {
                    DisplayWhenPrewalkReuse::KnownSitesReused
                } else if self
                    .can_skip_no_sites_display_when_scan(frame_id, buf_id, params, evaluator)
                {
                    DisplayWhenPrewalkReuse::NoSitesUnchanged
                } else {
                    DisplayWhenPrewalkReuse::None
                }
            } else {
                DisplayWhenPrewalkReuse::None
            };
            let query_carried_when = position_publication
                .is_synchronous_query()
                .then(|| lisp_ledger.display_when.carried(window_id))
                .flatten();
            let display_when = if let Some(carried) = carried_display_when {
                carried
            } else if display_when_reuse != DisplayWhenPrewalkReuse::None {
                crate::display_when::DisplayWhenConditions::reused_without_evaluation(
                    neovm_core::emacs_core::value::Value::make_buffer(buf_id),
                )
            } else if params.source_extent == WindowSourceExtent::AccessibleEnd {
                let scan_end = window_start
                    .saturating_add(max_rows.saturating_mul(200))
                    .min(prepass_walk_end);
                let condition_end =
                    mini_source_stop::condition_end_boundary(evaluator, params, scan_end);
                crate::display_when::evaluate_window_display_when_forms_at_end_with_carried(
                    evaluator,
                    buf_id,
                    Some(window_id.0),
                    neovm_core::buffer::CharPos0::new(window_start.max(0) as usize),
                    neovm_core::buffer::CharPos0::new(scan_end.max(0) as usize),
                    display_target,
                    condition_end,
                    query_carried_when,
                )
            } else {
                let scan_end = window_start
                    .saturating_add(max_rows.saturating_mul(200))
                    .min(prepass_walk_end);
                crate::display_when::evaluate_window_display_when_forms_with_carried(
                    evaluator,
                    buf_id,
                    Some(window_id.0),
                    neovm_core::buffer::CharPos0::new(window_start.max(0) as usize),
                    neovm_core::buffer::CharPos0::new(scan_end.max(0) as usize),
                    display_target,
                    query_carried_when,
                )
            };
            if evaluator.redisplay_hook_flow_pending() {
                return LeafLayoutAttempt::AbortedByFlow;
            }
            if position_publication.is_synchronous_query()
                && let Some(exact) = display_when.exact_answers()
            {
                let retainer = evaluator.owned_root_retainer();
                lisp_ledger
                    .display_when
                    .record_answers(window_id, exact, &retainer);
            }
            let display_when = display_when
                .with_visit_recording()
                .with_carried_answers(lisp_ledger.display_when.carried(window_id));
            if !display_when.allows_body_reuse() {
                self.query_body_cache_state = QueryBodyCacheState::Disabled;
            }
            let retained_rows_unverified = self
                .frame_visual_histories
                .get(frame_id)
                .is_some_and(|history| history.any_display_when_unverified())
                && accepted_display_when.is_some_and(|retention| {
                    retention.record == crate::display_when::DisplayWhenRecord::Unknown
                });
            let (cursor_only_replay, scroll_replay, is_edit, full_walk_retained_chrome) =
                if display_when_reuse != DisplayWhenPrewalkReuse::None {
                    (cursor_only_replay, None, false, None)
                } else if display_when.allows_body_reuse() && !retained_rows_unverified {
                    (cursor_only_replay, scroll_replay, is_edit, None)
                } else {
                    // GNU `redisplay_window` (`src/xdisp.c:21424-21441`, `:21080-21083`):
                    // when `try_window` re-walks a window whose start, point row,
                    // and mode-line flags did not move, `display_mode_lines` is
                    // skipped (even if `window_end` shifts) unless `try_to_scroll`
                    // moves `window_start`. Keep the verified retained chrome when
                    // `cursor_only_replay` is dropped solely because `display (when ...)`
                    // required a body re-walk.
                    let preserved = cursor_only_replay
                        .and_then(|mut replay| replay.chrome.take())
                        .and_then(|chrome| {
                            let prev = self
                                .retained_window_matrices
                                .get(&DisplayWindowId::new(params.window_id))?;
                            Some(crate::buffer_source::window_render::FullWalkChromeCarry {
                                chrome,
                                expected_window_start: prev.key.window_start,
                                expected_buffer_modified: prev.chrome_modified_flag,
                                expected_redisplay_optimizations: prev
                                    .gnu_accuracy
                                    .as_ref()
                                    .map(|accuracy| accuracy.redisplay_optimizations),
                            })
                        });
                    (None, None, false, preserved)
                };
            if evaluator.frame_manager().window_topology_generation() != topology_generation {
                return LeafLayoutAttempt::LogicalInputsChanged;
            }
            let freshness_after_fontification = if !run_prewalk_display_when {
                std::borrow::Cow::Owned(freshness_before_fontification)
            } else {
                let admission = crate::attempt_freshness::preparation_admission(
                    fontification_outcome,
                    &display_when,
                );
                let Some(after) = crate::attempt_freshness::after_span(
                    evaluator,
                    &freshness_before_fontification,
                    admission,
                    freshness_mode,
                ) else {
                    return LeafLayoutAttempt::LogicalInputsChanged;
                };
                if after.as_ref() != &freshness_before_fontification {
                    if can_recollect_display_when
                        && !evaluator.has_mode_line_display_flow()
                        && !evaluator.redisplay_hook_flow_pending()
                        && evaluator.face_change_count() == face_change_before_prepass
                    {
                        return LeafLayoutAttempt::PrepassInputsChanged(Box::new(
                            PrepassRecollectState::AfterDisplayWhen {
                                outcome: fontification_outcome,
                                fontify_end,
                                display_when,
                            },
                        ));
                    }
                    return LeafLayoutAttempt::LogicalInputsChanged;
                }
                after
            };
            (
                fontification_outcome,
                display_when,
                display_when_reuse,
                cursor_only_replay,
                scroll_replay,
                is_edit,
                full_walk_retained_chrome,
                freshness_after_fontification,
            )
        };

        // Sampled after fontification and before the row walk. Any face bump
        // by Lisp inside the walk (not only `pre-redisplay-function`) that ends
        // in `RetryPointIntoWindow` is credited to the force_start hook. That
        // is conservative: it costs one extra whole-frame relayout and arena
        // reseal, still bounded by the `FaceRealizationInputsChanged` retry
        // budget, and output stays correct.
        let face_change_before_leaf = evaluator.face_change_count();
        let scroll_dvpos = scroll_replay
            .as_ref()
            .map(|replay| replay.dvpos)
            .unwrap_or(0.0);
        // `params` already names the semantic display source chosen before
        // fontification and incremental classification.
        let mut layout_buffer = match evaluator.buffer_manager().get(buf_id) {
            Some(buffer) => {
                let overlay_source =
                    self.effective_overlay_source_mode(overlay_view_force_captured);
                let window_display_table =
                    evaluator.frame_manager().window_display_table(window_id);
                if cursor_only_replay.is_some() && !overlay_view_full {
                    super::neovm_bridge::LayoutBufferSnapshot::for_cursor_only_replay(
                        buffer,
                        evaluator.variables(),
                        neovm_core::buffer::CharPos0::new(
                            resolved_window_start.get().max(0) as usize
                        ),
                        display_target,
                        evaluator.symbol_mode(),
                        &evaluator.owned_root_retainer(),
                        overlay_source,
                    )
                    .with_display_when(display_when)
                    .with_window_display_table(window_display_table)
                } else {
                    let overlay_span = if overlay_view_full {
                        None
                    } else {
                        self.overlay_view_char_span_for(params, buffer)
                    };
                    super::neovm_bridge::LayoutBufferSnapshot::from_buffer_for_window_with_symbols_and_source(
                        buffer,
                        evaluator.variables(),
                        Some(visible_char_bound(params)),
                        overlay_span,
                        display_target,
                        evaluator.symbol_mode(),
                        &evaluator.owned_root_retainer(),
                        overlay_source,
                    )
                    .with_display_when(display_when)
                    .with_window_display_table(window_display_table)
                }
            }
            None => {
                tracing::debug!("layout_window_rust: buffer {} not found", params.buffer_id);
                self.frame_output
                    .render_window_info(WindowFrameInfoRenderRequest::new(
                        params,
                        live_window_frame_metadata(evaluator, buf_id),
                        // No body walk ran, so no line-number glyphs were
                        // produced and there is no field on screen to report.
                        None,
                    ));
                window_snapshot = Some(WindowPresentationSnapshot::live(WindowDisplaySnapshot {
                    window_id,
                    cell_origin: neovm_core::window::geometry::CellOrigin::new(
                        params.left_col,
                        params.top_line,
                    ),
                    regions: layout_box.regions(),
                    regions_materialized: false,
                    ..Default::default()
                }));
                return LeafLayoutAttempt::Completed {
                    outcome: WindowLayoutOutcome::Skipped,
                    window_end_attempt: None,
                    snapshot: window_snapshot,
                    produced_key: None,
                    reused_body_face_ids: None,
                };
            }
        };
        // GNU resolves an automatic composition's rule lazily while the
        // display iterator reaches it; the snapshot is immutable across the
        // row walk (and may feed a worker), so resolve the visible spans'
        // gstring widths once, here, with the evaluator in scope.
        //
        // A cache miss can enter Lisp (the matched rule's FUNC). This call
        // sits after `freshness_after_fontification` and before the buffer
        // render's own capture, so a rule that moved any logical input fails
        // the BufferBody revalidation below and retries instead of publishing
        // rows built from pre-call inputs; because the shaped gstring is then
        // cached, the retry does not enter Lisp again (GNU's `autocmp_chars`
        // skips the rule for a gstring with a non-nil ID).
        //
        // The first pass bounds the rows this layout will actually produce:
        // one screenful plus one line on a first display, or just the
        // replay's regenerated band on a scroll.  That character count is a
        // heuristic (proportional fonts fit more characters per row than
        // `text_width / char_width`), so the post-walk coverage check below
        // verifies every painted automatic span was resolved and
        // widens/retries instead of letting the row measure the raw text,
        // which is exactly the pre-fix wrong advance.
        let mut resolved_composition_range: Option<std::ops::Range<usize>> = None;
        if cursor_only_replay.is_none()
            && !crate::neovm_bridge::LayoutBufferView::layout_automatic_composition_spans(
                &layout_buffer,
            )
            .is_empty()
            && params.accessible_start_charpos() < params.walk_end_charpos()
            && matches!(
                display_target,
                crate::display_property::DisplayPropertyTarget::Graphical
            )
        {
            let rows = params.source_interpretation_rows();
            let cols = (params.text_bounds.width / params.char_width.max(1.0)).ceil() as usize;
            let screenful = rows.saturating_mul(cols).max(1);
            let visible_start = params.window_start.max(0) as usize;
            let mut resolve_start = visible_start.saturating_sub(cols);
            let mut resolve_end = visible_start.saturating_add(screenful).saturating_add(cols);
            // A scroll replay regenerates only the newly exposed rows; the
            // reused rows are not re-measured and keep their advances.  Bound
            // both ends to that regenerated band so a 4 px scroll resolves at
            // most the newly exposed line's compositions, exactly like GNU
            // shaping a composition when its iterator first reaches it.  A
            // frame that exposes no whole new row resolves only the two-line
            // band around the edge row.
            if let Some((replay_walk_start, exposed_rows)) = replay_composition_walk {
                // Keep one line of margin on each side: the iterator may
                // reseat onto a composition beginning just above the
                // regenerated start, and a wrapped/narrow line can hold more
                // characters per row than `cols`.  Zero newly exposed rows
                // still keeps two lines: the replay can re-lay the partially
                // visible edge row even when no whole row entered.
                resolve_start = resolve_start.max(replay_walk_start.saturating_sub(cols));
                let band = exposed_rows.saturating_add(2).saturating_mul(cols);
                resolve_end = resolve_end.min(replay_walk_start.saturating_add(band));
            }
            if let Some((from, through)) = automatic_composition_resolve {
                resolve_start = resolve_start.min(from);
                resolve_end = resolve_end.max(through);
            }
            // Reuse the previous layout's shaped widths when the inputs that
            // decide them did not move.  This is the GNU matrix-row reuse for
            // compositions: a scroll that keeps faces, overlays and text
            // unchanged does not re-enter `font-at` or the rule search.
            let (composition_buffer_modiff, composition_overlay_modified_tick) = evaluator
                .buffer_manager()
                .get(buf_id)
                .map(|buffer| (buffer.modified_tick(), buffer.overlay_modified_tick()))
                .unwrap_or((i64::MIN, i64::MIN));
            let composition_face_change_count = evaluator.face_change_count();
            let composition_display_vars = evaluator.buffer_display_var_fingerprint(buf_id);
            let composition_window_display_table =
                evaluator.window_display_table_fingerprint(frame_id, window_id);
            let composition_body_redisplay = evaluator.body_redisplay_revision(window_id, buf_id);
            let composition_fontset_generation =
                neovm_core::emacs_core::fontset::fontset_generation();
            let composition_window_parameters_generation = evaluator
                .frame_manager()
                .get(frame_id)
                .and_then(|frame| frame.window_layout_inputs(window_id))
                .map(|inputs| inputs.window_parameters_generation)
                .unwrap_or(0);
            let composition_function_epoch = evaluator.obarray().function_epoch();
            let composition_char_width_bits = params.char_width.to_bits();
            let composition_window = DisplayWindowId::new(params.window_id);
            // The rejection dump costs a cache lookup even when nobody is
            // listening; only build it when this target is enabled.
            if tracing::enabled!(
                target: "neomacs_layout_engine::composition_resolver",
                tracing::Level::DEBUG
            ) && let Some(previous) = self.retained_composition_advances.get(&composition_window)
            {
                tracing::debug!(
                    target: "neomacs_layout_engine::composition_resolver",
                    previous = ?(
                        previous.buffer_modiff,
                        previous.overlay_modified_tick,
                        previous.face_change_count,
                        previous.display_vars,
                        previous.window_display_table,
                        previous.fontset_generation,
                        previous.window_parameters_generation,
                        previous.char_width_bits,
                    ),
                    current = ?(
                        composition_buffer_modiff,
                        composition_overlay_modified_tick,
                        composition_face_change_count,
                        composition_display_vars,
                        composition_window_display_table,
                        composition_fontset_generation,
                        composition_window_parameters_generation,
                        composition_char_width_bits,
                    ),
                    body_unchanged = previous.body_redisplay == composition_body_redisplay,
                    "composition cache inputs"
                );
            }
            let mut existing_cache = self
                .retained_composition_advances
                .remove(&composition_window);
            let existing_is_current = existing_cache.as_ref().is_some_and(|cache| {
                cache.is_current_for(
                    buf_id,
                    composition_buffer_modiff,
                    composition_overlay_modified_tick,
                    composition_face_change_count,
                    composition_display_vars,
                    composition_window_display_table,
                    composition_body_redisplay,
                    composition_fontset_generation,
                    composition_window_parameters_generation,
                    composition_function_epoch,
                    composition_char_width_bits,
                )
            });
            let empty_seeded = rustc_hash::FxHashMap::default();
            let seeded_ref = if existing_is_current {
                existing_cache
                    .as_ref()
                    .map_or(&empty_seeded, |cache| &cache.advances)
            } else {
                &empty_seeded
            };
            let composition_resolve_started = std::time::Instant::now();
            let _composition_resolve_misses = layout_buffer.resolve_automatic_composition_advances(
                evaluator,
                window_id,
                buf_id,
                resolve_start..resolve_end,
                seeded_ref,
            );
            #[cfg(test)]
            {
                self.composition_resolve_calls += 1;
                self.composition_resolve_misses += _composition_resolve_misses;
            }
            tracing::debug!(
                target: "neomacs_layout_engine::composition_resolver",
                micros = composition_resolve_started.elapsed().as_micros() as u64,
                seeded = seeded_ref.len(),
                resolve_start,
                resolve_end,
                "composition resolve timing"
            );
            let resolved_resolutions = layout_buffer.resolved_automatic_composition_resolutions();
            let displayed_window = evaluator
                .frame_manager()
                .get(frame_id)
                .and_then(|frame| frame.find_window(window_id));
            let window_buffer_id = displayed_window.and_then(|window| window.buffer_id());
            let eviction_viewport_anchor = displayed_window
                .and_then(|window| window.window_start())
                .map(|pos| crate::coords::lisp_char_pos_to_layout_i64(pos).max(0) as usize)
                .unwrap_or_else(|| params.window_start.max(0) as usize);
            let preserve_foreign_buffer_cache = position_publication
                == WindowPositionPublication::SynchronousQueryTextExtent
                && window_buffer_id != Some(buf_id);
            if preserve_foreign_buffer_cache {
                if let Some(existing) = existing_cache {
                    self.retained_composition_advances
                        .insert(composition_window, existing);
                }
            } else if existing_is_current {
                // Both transient queries and normal redisplay scrolls share the
                // exact same validated invalidation key when `existing_is_current`
                // holds: merge newly resolved viewport spans into the bounded
                // retained map in place (farthest-from-viewport eviction at cap)
                // instead of discarding previously resolved off-snapshot spans
                // that scrolling back will revisit.
                if let Some(mut existing) = existing_cache.take() {
                    merge_query_composition_advances_in_place(
                        &mut existing.advances,
                        resolved_resolutions,
                        eviction_viewport_anchor,
                    );
                    self.retained_composition_advances
                        .insert(composition_window, existing);
                }
            } else {
                let retained_advances = retained_composition_advances_for_spans(
                    layout_buffer.automatic_composition_span_ranges(),
                    resolved_resolutions,
                    seeded_ref,
                );
                self.retained_composition_advances.insert(
                    composition_window,
                    RetainedCompositionAdvances {
                        buffer_id: buf_id,
                        buffer_modiff: composition_buffer_modiff,
                        overlay_modified_tick: composition_overlay_modified_tick,
                        face_change_count: composition_face_change_count,
                        display_vars: composition_display_vars,
                        window_display_table: composition_window_display_table,
                        body_redisplay: composition_body_redisplay,
                        fontset_generation: composition_fontset_generation,
                        window_parameters_generation: composition_window_parameters_generation,
                        function_epoch: composition_function_epoch,
                        char_width_bits: composition_char_width_bits,
                        advances: retained_advances,
                    },
                );
            }
            resolved_composition_range = Some(resolve_start..resolve_end);
        }
        // Automatic-composition rule resolution above may enter Lisp and mutate
        // overlays. Reject a stale live overlay view before starting the walk.
        if crate::neovm_bridge::LayoutBufferView::layout_overlay_view_stale(&layout_buffer) {
            return LeafLayoutAttempt::OverlayViewUnusable(
                crate::neovm_bridge::OverlayViewUnusable::Stale,
            );
        }
        let buffer = &layout_buffer;

        // Point the face resolver at this window's parameters so a
        // `(:window PARAMETER VALUE)` `:filtered` face remap — e.g. indent-bars'
        // per-window stipple-rotation remap keyed on the `indent-bars-whr`
        // window parameter — can match. GNU threads the window into
        // `evaluate_face_filter`; the frame-shared resolver reads it back via an
        // interior-mutable slot bound to this RAII scope so early returns and
        // parked GUI resolvers can never retain stale window parameters or
        // transient Lisp `Value`s.
        let _window_face_scope = face_resolver.enter_window_scope(
            evaluator.frame_manager().window_parameters_pairs(window_id),
            Some(params.window_id as u64),
        );

        let mut window_end_attempt =
            evaluator.begin_redisplay_window_end_attempt(frame_id, window_id, buf_id);
        // Pure attempt-local admission captured after conditional replay refusal.
        // No plan, snapshot or Lisp owner is retained by this numeric decision.
        let admitted_edit_sync_fontify_attempt = is_edit
            && scroll_replay
                .as_ref()
                .is_some_and(|replay| replay.edit && replay.sync.is_some());
        let render_request = BufferWindowRenderRequest::new(
            frame_id,
            window_id,
            params,
            frame_params,
            layout_box,
            buf_id,
            buffer,
            reserve_right_border_col,
            resolved_window_start,
        )
        .with_position_publication(effective_publication)
        .with_remeasure_chrome(remeasure_chrome && !is_continuation_snap)
        .with_forward_viewport_measurement(match &viewport_resolution {
            ViewportResolutionPhase::Measure(measurement) => Some(measurement.clone()),
            ViewportResolutionPhase::Resolve
            | ViewportResolutionPhase::ContinuationSnap(_)
            | ViewportResolutionPhase::Commit(_) => None,
        })
        .with_tall_point_row_scroll_mode(
            crate::display_text_window_row_lifecycle::TallPointRowScrollMode {
                temp_scroll_step: tall_point_row_temp_scroll_step && !is_edit,
                already_scrolled: tall_point_row_settled
                    || matches!(
                        viewport_resolution,
                        ViewportResolutionPhase::Measure(_)
                            | ViewportResolutionPhase::ContinuationSnap(_)
                    ),
                initial_extra_scroll_margin_lines: tall_point_row_initial_extra,
            },
        )
        .with_full_walk_retained_chrome(full_walk_retained_chrome);
        // Conditional display/face callbacks above may have changed a source
        // after Phase A admission. Validate again at consumption, not just lookup,
        // skipping validation when neither replay path is active.
        let (cursor_only_replay, scroll_replay) =
            if cursor_only_replay.is_some() || scroll_replay.is_some() {
                let sources_current = previous_sources
                    .as_ref()
                    .is_some_and(|sources| sources.can_replay() && sources.unchanged());
                if sources_current {
                    let cursor_only_replay = cursor_only_replay.map(|mut replay| {
                        replay.ordinary_cursor_source = previous_sources
                            .as_ref()
                            .and_then(|sources| sources.ordinary_cursor_source_proof());
                        replay
                    });
                    (cursor_only_replay, scroll_replay)
                } else {
                    (None, None)
                }
            } else {
                (None, None)
            };
        let canonical_source_walk = cursor_only_replay.is_none() && scroll_replay.is_none();
        let unchanged_body_replay = cursor_only_replay.is_some();
        let produced_freshness = match evaluator
            .window_display_snapshot_freshness(frame_id, window_id, buf_id)
        {
            Some(token) => {
                crate::buffer_source::render_attempt::ProducedSnapshotIdentity::Live(token)
            }
            None if position_publication == WindowPositionPublication::InactiveEchoArea => {
                crate::buffer_source::render_attempt::ProducedSnapshotIdentity::InactiveEchoArea
            }
            None if position_publication
                == WindowPositionPublication::SynchronousQueryTextExtent =>
            {
                // Only the explicit TextExtent scope admits a projected
                // query source without live-window snapshot identity.
                crate::buffer_source::render_attempt::ProducedSnapshotIdentity::ProjectedTextExtent
            }
            None => {
                if let Some(attempt) = window_end_attempt.take() {
                    evaluator.reject_redisplay_window_end_attempt(attempt);
                }
                return LeafLayoutAttempt::LogicalInputsChanged;
            }
        };
        let produced_key = match precomputed_key {
            WindowRetentionPolicy::InertQuery => {
                crate::buffer_source::render_attempt::WindowRetentionKey::InertQuery
            }
            WindowRetentionPolicy::Retained(Some(key))
                if cursor_only_replay.is_some()
                    && fontification_outcome
                        == neovm_core::emacs_core::xdisp::RedisplayFontificationOutcome::Unchanged
                    && display_when_reuse != DisplayWhenPrewalkReuse::None
                    && resolved_window_start.get() == params.window_start =>
            {
                crate::buffer_source::render_attempt::WindowRetentionKey::Retained(key)
            }
            WindowRetentionPolicy::Retained(_) => {
                crate::buffer_source::render_attempt::WindowRetentionKey::Retained(
                    RetainedWindowKey::from_params(params, *layout_box, evaluator),
                )
            }
        };
        let produced_modiff = evaluator
            .buffer_manager()
            .get(buf_id)
            .map(neovm_core::buffer::Buffer::modified_tick)
            .unwrap_or(0);
        let source_walk = if canonical_source_walk {
            crate::buffer_source::render_attempt::BodySourceWalk::Canonical
        } else if let Some(previous) = previous_sources.clone() {
            if unchanged_body_replay {
                crate::buffer_source::render_attempt::BodySourceWalk::Unchanged(previous)
            } else {
                crate::buffer_source::render_attempt::BodySourceWalk::Partial(previous)
            }
        } else {
            if let Some(attempt) = window_end_attempt.take() {
                evaluator.reject_redisplay_window_end_attempt(attempt);
            }
            return LeafLayoutAttempt::LogicalInputsChanged;
        };
        let body_completion = crate::buffer_source::render_attempt::BodyCompletionRequest::new(
            &mut source_capture,
            freshness_after_fontification.as_ref().clone(),
            produced_key,
            produced_freshness,
            produced_modiff,
            source_walk,
        );
        let chrome_eval_mode = match attempt_mode {
            FrameAttemptMode::Converging
                if position_publication.is_synchronous_query()
                    || !lisp_ledger.attempted_sync_images.is_empty() =>
            {
                // The image-geometry retry must reuse the header string the
                // first pass evaluated. A second `:eval` would be a different
                // GNU redisplay, and a regenerated SVG would be a new image.
                crate::display_status_line::WindowChromeEvalMode::ReplayOrCapture {
                    captured: &mut lisp_ledger.captured_chrome_outputs,
                }
            }
            FrameAttemptMode::Converging => {
                let count_capture = capture_chrome_for_exhaustion;
                crate::display_status_line::WindowChromeEvalMode::Converging {
                    captured: (count_capture
                        || lisp_ledger.sync_image_resolve_pass == ResolvePass::RetryAllowed)
                        .then_some(&mut lisp_ledger.captured_chrome_outputs),
                    count_capture,
                    pending_sync_images: Some(&self.pending_sync_images),
                }
            }
            FrameAttemptMode::ExhaustionSnapshot => {
                crate::display_status_line::WindowChromeEvalMode::ExhaustionSnapshot {
                    captured: &lisp_ledger.captured_chrome_outputs,
                }
            }
        };
        let verbatim_replay_kind = cursor_only_replay.as_ref().map(|replay| replay.kind);
        let candidate_cursor_only_body_face_ids = cursor_only_replay
            .as_ref()
            .map(|replay| std::sync::Arc::clone(&replay.body_face_ids));
        let render_outcome = render_request.render_into(
            BufferSourceRenderAttemptContext::from_frame_output_owner(
                &mut self.frame_output,
                evaluator,
                self.fonts.frame_fonts(),
                face_services,
                face_attempt.clone(),
                &mut window_snapshot,
                body_completion,
                chrome_eval_mode,
                saved_force_start_point,
            ),
            &mut self.text_buf,
            if is_continuation_snap {
                0
            } else {
                remaining_visibility_retries
            },
            cursor_only_replay,
            scroll_replay,
            &mut self.pass_records,
        );
        let cursor_only_replay_finished = matches!(
            &render_outcome,
            BufferSourceRenderAttemptOutcome::Finished {
                cursor_only: true,
                ..
            }
        );

        // GNU's composition width comes from the shaped gstring, never from
        // measuring the raw text. The visible-range resolution pass above is
        // a character-count heuristic, so check the walk it produced: every
        // automatic-composition span the walk could have painted must lie in
        // the range the resolver covered. Otherwise discard the attempt and
        // ask the loop for a wider pass (`usize::MAX` on the second miss
        // covers every captured span, so this terminates).
        if let (
            BufferSourceRenderAttemptOutcome::Finished {
                redisplay_positions,
                cursor_only,
                reused_matrix_rows,
                ..
            },
            Some(resolved),
        ) = (&render_outcome, resolved_composition_range.clone())
            && !*cursor_only
        {
            let semantic_walk_start =
                usize::try_from(resolved_window_start.get().max(0)).unwrap_or(0);
            // Only an attempt that really reused matrix rows walked from the
            // replay's `walk_start`; a refused replay is re-laid without it
            // and then covers the semantic range, where this check exposes any
            // span the narrow range missed.
            let walk_start = if reused_matrix_rows.is_some() {
                replay_composition_walk
                    .map(|(walk_start, _)| walk_start)
                    .unwrap_or(semantic_walk_start)
            } else {
                semantic_walk_start
            };
            let walk_end =
                neovm_core::buffer::CharPos0::from_lisp(redisplay_positions.window_end_lisp())
                    .get();
            // With reused rows the walk paints only the regenerated band:
            // it starts at `walk_start` and either runs to the window end
            // (downward scroll) or stops where the reused rows resume
            // (upward scroll / edit).  Spans in the reused part already carry
            // their advances.  A frame that exposes no whole new row keeps
            // the two-line band the resolver used: the replay may re-lay the
            // partially visible edge row.
            let coverage_end = if reused_matrix_rows.is_some() {
                match (replay_first_reused_below_start, replay_composition_walk) {
                    (Some(sync), _) => sync.min(walk_end),
                    (None, Some((walk_start, 0))) => {
                        let cols =
                            (params.text_bounds.width / params.char_width.max(1.0)).ceil() as usize;
                        walk_start
                            .saturating_add(cols.saturating_mul(2))
                            .min(walk_end)
                    }
                    (None, _) => walk_end,
                }
            } else {
                walk_end
            };
            if let Some(missed) = uncovered_automatic_composition_span_range(
                layout_buffer.automatic_composition_span_starts(),
                walk_start,
                coverage_end,
                &resolved,
            ) {
                tracing::debug!(
                    target: "neomacs_layout_engine::composition_resolver",
                    missed_start = missed.start,
                    missed_end = missed.end,
                    walk_start,
                    coverage_end,
                    resolve_start = resolved.start,
                    resolve_end = resolved.end,
                    "automatic composition coverage retry"
                );
                if let Some(attempt) = window_end_attempt.take() {
                    evaluator.reject_redisplay_window_end_attempt(attempt);
                }
                let cols = (params.text_bounds.width / params.char_width.max(1.0)).ceil() as usize;
                let resolve_from = resolved.start.min(missed.start);
                let resolve_through = resolved
                    .end
                    .max(missed.end)
                    .max(walk_end.saturating_add(cols));
                return LeafLayoutAttempt::AutomaticCompositionUnresolved {
                    resolve_from,
                    resolve_through,
                };
            }
        }

        // Body evidence was sealed before chrome. Late source mutations do
        // not discard those completed rows; ownership, physical geometry and
        // realized resources must still survive the callback boundary.
        let freshness_after_leaf = match &render_outcome {
            BufferSourceRenderAttemptOutcome::Finished {
                freshness_before_chrome,
                chrome_lisp_admission,
                ..
            }
            | BufferSourceRenderAttemptOutcome::EmptyBodyChromeMeasured {
                freshness_before_chrome,
                chrome_lisp_admission,
                ..
            } => crate::attempt_freshness::after_span(
                evaluator,
                freshness_before_chrome,
                *chrome_lisp_admission,
                freshness_mode,
            ),
            BufferSourceRenderAttemptOutcome::Skipped
            | BufferSourceRenderAttemptOutcome::LogicalInputsChanged
            | BufferSourceRenderAttemptOutcome::ChromeSourceInvalidated
            | BufferSourceRenderAttemptOutcome::OverlayViewUnusable(_)
            | BufferSourceRenderAttemptOutcome::GlyphMatrixCapacityExhausted
            | BufferSourceRenderAttemptOutcome::GnuMiniEobCursorUnavailable { .. }
            | BufferSourceRenderAttemptOutcome::Retry { .. }
            | BufferSourceRenderAttemptOutcome::ResolveViewport { .. }
            | BufferSourceRenderAttemptOutcome::RetryPointIntoWindow { .. }
            | BufferSourceRenderAttemptOutcome::ReplayMispredicted
            | BufferSourceRenderAttemptOutcome::SyncSourceHorizonExhausted { .. }
            | BufferSourceRenderAttemptOutcome::QuerySourceHorizonExhausted => evaluator
                .window_layout_attempt_freshness(frame_id, window_id, buf_id)
                .map(std::borrow::Cow::Owned),
        };
        let lisp_boundaries_remain_valid = match (&render_outcome, &freshness_after_leaf) {
            (
                BufferSourceRenderAttemptOutcome::Finished {
                    freshness_before_chrome,
                    ..
                }
                | BufferSourceRenderAttemptOutcome::EmptyBodyChromeMeasured {
                    freshness_before_chrome,
                    ..
                },
                Some(freshness_after_leaf),
            ) => freshness_before_chrome.remains_valid_across(
                freshness_after_leaf,
                neovm_core::window::WindowLayoutLispBoundary::WindowChrome,
            ),
            (BufferSourceRenderAttemptOutcome::OverlayViewUnusable(_), Some(_)) => true,
            // `RetryPointIntoWindow` intentionally updated temporary `PT` (and
            // optionally ran a dirtying `pre-redisplay-function`) for GNU's
            // `force_start` point clamp (`src/xdisp.c:20866-20903`). Admit a
            // local re-collect (`ForceStartHookDirtied`) only when every
            // frame-global input still matches; any frame-global mutation
            // (faces, fontsets, media, functions, selection, frame state) must
            // unwind to a whole-frame relayout so earlier windows refresh too.
            (
                BufferSourceRenderAttemptOutcome::RetryPointIntoWindow { .. },
                Some(freshness_after_leaf),
            ) => freshness_after_fontification.frame_global_inputs_match(freshness_after_leaf),
            (_, Some(freshness_after_leaf)) => {
                freshness_after_leaf.as_ref() == freshness_after_fontification.as_ref()
            }
            (_, None) => false,
        };
        if evaluator.frame_manager().window_topology_generation() != topology_generation
            || !lisp_boundaries_remain_valid
        {
            if let Some(attempt) = window_end_attempt.take() {
                evaluator.reject_redisplay_window_end_attempt(attempt);
            }
            if matches!(
                &render_outcome,
                BufferSourceRenderAttemptOutcome::RetryPointIntoWindow { .. }
            ) {
                if evaluator.has_mode_line_display_flow() || evaluator.redisplay_hook_flow_pending()
                {
                    return LeafLayoutAttempt::AbortedByFlow;
                }
                let after_face_change = evaluator.face_change_count();
                if after_face_change != face_change_before_leaf {
                    return LeafLayoutAttempt::ForceStartFaceInputsChanged {
                        before: face_change_before_leaf,
                        after: after_face_change,
                    };
                }
            }
            let chrome_may_have_entered = matches!(
                &render_outcome,
                BufferSourceRenderAttemptOutcome::Finished {
                    chrome_lisp_admission:
                        crate::attempt_freshness::LayoutLispAdmission::MayHaveEntered,
                    ..
                } | BufferSourceRenderAttemptOutcome::EmptyBodyChromeMeasured {
                    chrome_lisp_admission:
                        crate::attempt_freshness::LayoutLispAdmission::MayHaveEntered,
                    ..
                } | BufferSourceRenderAttemptOutcome::ChromeSourceInvalidated
            );
            return if chrome_may_have_entered {
                LeafLayoutAttempt::ChromeInputsChanged
            } else {
                LeafLayoutAttempt::LogicalInputsChanged
            };
        }

        // Two fontification requests precede this comment's pass.  The
        // speculative PREPASS above covers the budget span for hooks that MARK
        // text; a hook that declines ends that request at its first declined
        // stop.  The VISIBLE pass below starts from the completed row walk's
        // own positions, so it follows the stops GNU's iterator actually
        // displays (handle_fontified_prop, src/xdisp.c:4702-4786), including
        // GNU's one-row probe past the window end when the walk qualifies.
        // Sparse spans are fontified before retrying from a fresh snapshot.
        //
        // Convergence with a mixed hook (marks one stop, declines a later
        // one): the prepass reports Fontified, which forces a retry; that
        // retry's prepass starts on the now-fontified text and its first
        // remaining unfontified stop is declined, yielding
        // CallbacksUnchanged; the visible pass then restarts from the window
        // start and covers the declined stops.
        //
        // GNU's reuse decision, not Neo's: `partial_line_height` is skipped
        // only when `current_matrix_up_to_date_p` held at entry AND the walk
        // actually took a reuse path.  Neo's own reuse of rows under a stale
        // window end is an optimization and must not hide the probe-row hook
        // calls GNU makes.  The three per-buffer/per-window inputs of the
        // predicate are read from the retained matrix of the last accepted
        // display, the state GNU keeps in `w->current_matrix` plus
        // `w->last_modified`/`last_overlay_modified`.
        let retained_matrix = self
            .retained_window_matrices
            .get(&DisplayWindowId::new(params.window_id));
        let buffer_state = evaluator.buffer_manager().get(buf_id);
        // GNU `window_outdated` compares `w->last_modified` with `BUF_MODIFF`
        // and `w->last_overlay_modified` with `BUF_OVERLAY_MODIFF`
        // (src/window.c:231-236).  `modified_tick` is MODIFF, which also moves
        // for `restore-buffer-modified-p` (src/buffer.c:1630-1631) and for
        // text-property changes, so it is the faithful half; the retained
        // matrix records it at acceptance, after redisplay's own fontification.
        let window_outdated = match (retained_matrix, buffer_state) {
            (Some(retained), Some(buffer)) => {
                retained.gnu_accuracy.as_ref().is_none_or(|accuracy| {
                    buffer.modified_tick() != accuracy.modified_tick
                        || buffer.overlay_modified_tick() != accuracy.overlay_modified_tick
                })
            }
            _ => false,
        };
        // GNU `prevent_redisplay_optimizations_p` has its own per-buffer
        // witness (raised by set-buffer-redisplay and force-mode-line-update).
        // A moved body revision -- GNU `force-window-update` -- refuses too.
        let prevent_redisplay_optimizations = retained_matrix.is_some_and(|retained| {
            retained.key.body_redisplay != evaluator.body_redisplay_revision(window_id, buf_id)
                || retained.gnu_accuracy.as_ref().is_none_or(|accuracy| {
                    accuracy.redisplay_optimizations
                        != evaluator.prevent_redisplay_optimizations_revision(buf_id)
                })
        });
        // GNU reads `clip_changed` only after `reconsider_clip_changes (w)`
        // (src/xdisp.c:20486), which clears it when the window's current
        // matrix already matches the buffer and its restriction
        // (src/xdisp.c:17271-17277).  The retained key carries exactly those
        // matrix facts: buffer identity, BEGV and ZV.
        let clip_changed = match (retained_matrix, buffer_state) {
            (Some(retained), Some(buffer)) => {
                // The key stores BEGV and ZV as `CharPos0` counts
                // (neovm_bridge.rs:2029-2031), so compare the same form.
                let matrix_matches = window_end_valid_at_entry
                    && retained.gnu_accuracy.as_ref().is_some_and(|accuracy| {
                        accuracy.buffer_id == buf_id
                            && accuracy.accessible_chars.start() == buffer.point_min_char_pos()
                            && accuracy.accessible_chars.end() == buffer.point_max_char_pos()
                    });
                buffer.mode_line_clip_changed() && !matrix_matches
            }
            (Some(_), None) => false,
            (None, Some(buffer)) => buffer.mode_line_clip_changed(),
            (None, None) => false,
        };
        let gnu_matrix_reuse = GnuMatrixReuse::at_entry(
            window_end_valid_at_entry,
            evaluator.gnu_redisplay_refuses_cursor_movement(),
            self.frame_other_windows_changed,
            clip_changed,
            prevent_redisplay_optimizations,
            window_outdated,
        );
        let finished_walk = match &render_outcome {
            BufferSourceRenderAttemptOutcome::Finished {
                redisplay_positions,
                cursor_only,
                reused_matrix_rows,
                ..
            } => Some((
                redisplay_positions.window_end_lisp(),
                gnu_matrix_reuse.skips_probe(*cursor_only || reused_matrix_rows.is_some()),
            )),
            _ => None,
        };
        // Set when this walk's own visible fontification is a source-only
        // retry. Display-when then compares against that post-hook token, so
        // the fontifier's admitted source edits are not a second cause.
        let mut fontification_source_baseline: Option<
            neovm_core::window::WindowLayoutAttemptFreshness,
        > = None;
        let pending_sync_image_retry =
            lisp_ledger.query_pass_will_retry_for_pending_images(&self.pending_sync_images);
        let visible_fontification_plan = if attempt_mode == FrameAttemptMode::Converging
            && !pending_sync_image_retry
            && let Some((window_end, skip_probe)) = finished_walk
        {
            // GNU `partial_line_height` (`src/xdisp.c:11630-11661`): when
            // `try_window` ran with TRY_WINDOW_CHECK_MARGINS, it re-walks to
            // the window bottom and then scans the FIRST screen row after the
            // window end, entering fontification hooks at that row's stops
            // (the sole call site is `try_window`, src/xdisp.c:21718).  That
            // row starts at the walk's published window end.
            let probe = if skip_probe
                || is_continuation_snap
                || position_publication.is_synchronous_query()
            {
                neovm_core::emacs_core::xdisp::ProbeRow::None
            } else {
                fontification_probe_row(evaluator, params, frame_id, window_id, buf_id, window_end)
            };
            let coverage = window_snapshot
                .iter()
                .rev()
                .map(WindowPresentationSnapshot::display_snapshot)
                .find(|snapshot| snapshot.window_id == window_id)
                .map(|snapshot| {
                    // A declining pre-walk hook or read-only synchronous-query
                    // prepass did not fontify unfontified text in the budget
                    // span, so the walk's visible positions must be considered
                    // by the coverage pass.  A marking or all-fontified prepass
                    // keeps the prepass boundary.
                    let prepass_end = if matches!(
                        fontification_outcome,
                        neovm_core::emacs_core::xdisp::RedisplayFontificationOutcome::CallbacksUnchanged
                            | neovm_core::emacs_core::xdisp::RedisplayFontificationOutcome::DeferredToVisibleWalk
                    ) {
                        neovm_core::buffer::CharPos0::new(window_start.max(0) as usize)
                    } else {
                        neovm_core::buffer::CharPos0::new(fontify_end.max(0) as usize)
                    };
                    if admitted_edit_sync_fontify_attempt {
                        VisibleFontificationCoverage::inspect_for_edit_sync(
                            buffer,
                            snapshot,
                            prepass_end,
                            true,
                        )
                    } else {
                        // Finished plus the body/chrome freshness and topology
                        // checks above certify this attempt's actual rows.
                        // Numeric refusal retains the exact global iterator.
                        VisibleFontificationCoverage::inspect_completed(
                            buffer,
                            snapshot,
                            prepass_end,
                        )
                    }
                })
                .unwrap_or(VisibleFontificationCoverage::Complete);
            match coverage {
                VisibleFontificationCoverage::Requires(plan) => Some((probe, plan)),
                VisibleFontificationCoverage::Complete => None,
            }
        } else {
            None
        };
        // Pre-resolve the optional fringe background color before dropping
        // `layout_buffer` so post-walk fontification never keeps the buffer
        // snapshot (`Rc<TextPropertyTable>`) alive on the stack.
        let fringe_bg_color =
            Self::resolve_window_fringe_background_color(buffer, face_resolver, layout_box);
        // Consume `layout_buffer` BEFORE running visible-walk fontification or
        // post-walk `display (when ...)` Lisp so `BufferTextSnapshot` (`Rc<TextBackend>`
        // and `Rc<TextPropertyTable>`) and `OwnedTextPropertyRoots` are dropped
        // first: fontification's `put-text-property` then mutates the live
        // `TextPropertyTable` in place with zero copy-on-write clones.
        let post_walk_display_when = layout_buffer.into_post_walk_display_when();
        if let Some((probe, plan)) = visible_fontification_plan {
            // Every span here comes from the same certified walk. Fontify
            // all of them before replaying: a successful fontification
            // necessarily changes the buffer's property ticks, so testing
            // freshness inside the loop would replay after the first span
            // and leave the rest of the plan unfontified. A folded Org
            // buffer yields dozens of sparse visible runs -- more than the
            // retry budget -- so that shape could never converge.
            let mut requires_replay = false;
            let spans: Vec<_> = plan.spans().collect();
            let last_span = spans.len().checked_sub(1);
            for (index, span) in spans.iter().enumerate() {
                let span_probe = if Some(index) == last_span {
                    probe
                } else {
                    neovm_core::emacs_core::xdisp::ProbeRow::None
                };
                let outcome = lisp_ledger.rows_fontification.ensure(
                    evaluator,
                    buf_id,
                    span.start(),
                    span.end(),
                    params.point_charpos().get() as i64 + 1,
                    neovm_core::emacs_core::xdisp::RedisplayFontificationRequest::VisibleWalk,
                    span_probe,
                );
                if evaluator.redisplay_hook_flow_pending() {
                    if let Some(attempt) = window_end_attempt.take() {
                        evaluator.reject_redisplay_window_end_attempt(attempt);
                    }
                    return LeafLayoutAttempt::AbortedByFlow;
                }
                requires_replay |= outcome.requires_layout_retry();
                if evaluator.frame_manager().window_topology_generation() != topology_generation {
                    if let Some(attempt) = window_end_attempt.take() {
                        evaluator.reject_redisplay_window_end_attempt(attempt);
                    }
                    return LeafLayoutAttempt::LogicalInputsChanged;
                }
            }
            // Check freshness once, after the whole plan ran. The property
            // ticks it changed were produced by the fontification this
            // attempt itself requested.
            let freshness_after_visible_fontification =
                evaluator.window_layout_attempt_freshness(frame_id, window_id, buf_id);
            if requires_replay
                || freshness_after_visible_fontification.as_ref() != freshness_after_leaf.as_deref()
            {
                let seals_completed_body = matches!(
                    position_publication,
                    WindowPositionPublication::Redisplay
                        | WindowPositionPublication::RedisplayResumedScrollHook
                        | WindowPositionPublication::RedisplayMiniEobFallback
                );
                let source_only = match (
                    freshness_after_leaf.as_ref(),
                    freshness_after_visible_fontification.as_ref(),
                ) {
                    (Some(before), Some(after)) => before.remains_valid_across(
                        after,
                        neovm_core::window::WindowLayoutLispBoundary::WindowChrome,
                    ),
                    _ => false,
                };
                // A finished body may keep its rows across a source edit
                // this fontification itself performed. Finish the siblings
                // and seal; the frame loop retries, and publishes this
                // attempt when the budget is spent. Owner, physical, and
                // topology changes stay on the discard path above.
                if seals_completed_body && source_only {
                    fontification_source_baseline = freshness_after_visible_fontification;
                    let (first_window, mut stops_fingerprint) = lisp_ledger
                        .source_only_retry
                        .unwrap_or((DisplayWindowId::new(params.window_id), 0xcbf29ce484222325));
                    for word in [params.window_id as u64, spans.len() as u64] {
                        stops_fingerprint ^= word;
                        stops_fingerprint = stops_fingerprint.wrapping_mul(0x100000001b3);
                    }
                    for span in &spans {
                        for word in [span.start() as u64, span.end() as u64] {
                            stops_fingerprint ^= word;
                            stops_fingerprint = stops_fingerprint.wrapping_mul(0x100000001b3);
                        }
                    }
                    lisp_ledger.source_only_retry = Some((first_window, stops_fingerprint));
                } else {
                    if let Some(attempt) = window_end_attempt.take() {
                        evaluator.reject_redisplay_window_end_attempt(attempt);
                    }
                    return LeafLayoutAttempt::LogicalInputsChanged;
                }
            }
        }

        // The `when` clauses the walk took by the structural rule: evaluate
        // them now with GNU's bindings, and replay the frame once if an
        // answer disagrees with the rule the rows were drawn by.
        if !is_continuation_snap
            && !pending_sync_image_retry
            && matches!(
                &render_outcome,
                BufferSourceRenderAttemptOutcome::Finished { .. }
            )
        {
            if attempt_mode == FrameAttemptMode::ExhaustionSnapshot {
                lisp_ledger
                    .display_when
                    .settle_window(window_id, crate::display_when::DisplayWhenRecord::Unknown);
            } else {
                let conditions = post_walk_display_when.conditions();
                let evaluates_lisp = conditions.has_recorded_visits();
                let settlement = crate::display_when::settle_display_when_visits_with_mode(
                    evaluator,
                    buf_id,
                    window_id,
                    conditions,
                    display_target,
                    &mut lisp_ledger.display_when,
                    position_publication.is_synchronous_query(),
                );
                if evaluator.redisplay_hook_flow_pending() || evaluator.has_mode_line_display_flow()
                {
                    if let Some(attempt) = window_end_attempt.take() {
                        evaluator.reject_redisplay_window_end_attempt(attempt);
                    }
                    return LeafLayoutAttempt::AbortedByFlow;
                }
                let display_when_baseline = fontification_source_baseline
                    .as_ref()
                    .or(freshness_after_leaf.as_deref());
                if evaluates_lisp
                    && (evaluator.frame_manager().window_topology_generation()
                        != topology_generation
                        || evaluator
                            .window_layout_attempt_freshness(frame_id, window_id, buf_id)
                            .as_ref()
                            != display_when_baseline)
                {
                    if let Some(attempt) = window_end_attempt.take() {
                        evaluator.reject_redisplay_window_end_attempt(attempt);
                    }
                    return LeafLayoutAttempt::PostWalkDisplayWhenInputsChanged;
                }
                match settlement {
                    crate::display_when::DisplayWhenSettlement::Replay => {
                        if let Some(attempt) = window_end_attempt.take() {
                            evaluator.reject_redisplay_window_end_attempt(attempt);
                        }
                        return LeafLayoutAttempt::DisplayWhenReplay;
                    }
                    crate::display_when::DisplayWhenSettlement::Settled(record) => {
                        // A reuse without evaluation keeps the rows, and so the
                        // record, it reused.
                        let record = if display_when_reuse
                            == DisplayWhenPrewalkReuse::KnownSitesReused
                            && record == crate::display_when::DisplayWhenRecord::NoSites
                        {
                            crate::display_when::DisplayWhenRecord::Known
                        } else {
                            record
                        };
                        tracing::trace!(target: "neomacs_layout_engine::display_when",
                            window = window_id.0, ?record, ?display_when_reuse,
                            "walk's `when' record settled");
                        // The record lives with the frame attempt's display-when
                        // ledger (a stack local), not in LayoutEngine: it must not
                        // add bytes to the thread-local redisplay runtime.
                        lisp_ledger.display_when.settle_window(window_id, record);
                    }
                }
            }
        }

        drop(freshness_after_leaf);
        let completed_body_key;
        let (redisplay_positions, blank_faces, line_number_field) = match render_outcome {
            BufferSourceRenderAttemptOutcome::GlyphMatrixCapacityExhausted => {
                if let Some(attempt) = window_end_attempt.take() {
                    evaluator.reject_redisplay_window_end_attempt(attempt);
                }
                if is_continuation_snap {
                    // A continuation probe must never mutate live window state
                    // (`glyph_matrix_row_scale`) or abort the frame: decline
                    // the probe and let the real `Resolve` walk proceed.
                    return LeafLayoutAttempt::Retry(Box::new(WindowLayoutRetry {
                        params: orig_params.clone(),
                        remaining_visibility_retries,
                        viewport_resolution: ViewportResolutionPhase::Resolve,
                        tall_point_row_settled,
                    }));
                }
                // The producer certifies a real GUI viewport row crossing the
                // semantic desired-matrix bound while text remains visible.
                // Query, measurement and growing-source grids cannot request it.
                if !params.window_system
                    || params.source_extent != WindowSourceExtent::Viewport
                    || effective_publication.is_synchronous_query()
                    || params.measurement_pixels.is_some()
                    || params.measurement_rows.is_some()
                    || params.measurement_stop_after_charpos.is_some()
                {
                    return LeafLayoutAttempt::MatrixCapacityUnavailable;
                }
                if let Some(display) = evaluator
                    .frame_manager_mut()
                    .get_mut(frame_id)
                    .and_then(|frame| frame.find_window_mut(window_id))
                    .and_then(|window| window.display_mut())
                {
                    let scale = &display.glyph_matrix_row_scale;
                    if scale.grow_if(params.glyph_matrix_row_scale).is_none()
                        && scale.current() == params.glyph_matrix_row_scale
                    {
                        // Same-value refusal means dormant GUI state or checked
                        // overflow. Neither can converge by retrying unchanged.
                        return LeafLayoutAttempt::MatrixCapacityUnavailable;
                    }
                }
                // Recollect numeric inputs after growth or stale CAS. This
                // does not move start/point or spend a visibility retry.
                return LeafLayoutAttempt::LogicalInputsChanged;
            }
            BufferSourceRenderAttemptOutcome::LogicalInputsChanged => {
                reject_changed_cursor_sources(evaluator, &mut window_end_attempt, true);
                return LeafLayoutAttempt::LogicalInputsChanged;
            }
            BufferSourceRenderAttemptOutcome::ChromeSourceInvalidated => {
                reject_changed_cursor_sources(evaluator, &mut window_end_attempt, true);
                return LeafLayoutAttempt::ChromeInputsChanged;
            }
            BufferSourceRenderAttemptOutcome::OverlayViewUnusable(reason) => {
                if let Some(attempt) = window_end_attempt.take() {
                    evaluator.reject_redisplay_window_end_attempt(attempt);
                }
                return LeafLayoutAttempt::OverlayViewUnusable(reason);
            }
            BufferSourceRenderAttemptOutcome::GnuMiniEobCursorUnavailable { boundary } => {
                if let Some(attempt) = window_end_attempt.take() {
                    evaluator.reject_redisplay_window_end_attempt(attempt);
                }
                let Ok(site) = lisp_ledger.mini_eob_scroll.next_site(
                    evaluator,
                    frame_id,
                    window_id,
                    buf_id,
                    resolved_window_start,
                    params,
                    layout_box.body().height,
                    topology_generation,
                    boundary,
                ) else {
                    return LeafLayoutAttempt::LogicalInputsChanged;
                };
                // Commit the independently resolved decision marker, even
                // when the producer proved the prepared source line is stable.
                let _ = evaluator.publish_redisplay_window_start(
                    frame_id,
                    window_id,
                    crate::coords::layout_i64_char_pos_to_lisp_char_pos(site.window_start().get()),
                );
                let effect = LayoutEffect::RunWindowScrollFunctions(
                    crate::layout_effect::WindowScrollEffect::new(site),
                );
                if attempt_mode == FrameAttemptMode::Converging
                    && evaluator.window_scroll_functions_may_run(window_id)
                {
                    return LeafLayoutAttempt::Effect(effect);
                }
                // With no Lisp hook, acknowledge the same semantic decision
                // and re-enter the real producer instead of manufacturing a
                // second callback or treating a missing hook as convergence.
                lisp_ledger.acknowledge_scroll_hook(&effect);
                return LeafLayoutAttempt::Retry(Box::new(WindowLayoutRetry {
                    params: params.clone(),
                    remaining_visibility_retries,
                    viewport_resolution: ViewportResolutionPhase::Commit(site.window_start()),
                    tall_point_row_settled: false,
                }));
            }
            BufferSourceRenderAttemptOutcome::EmptyBodyChromeMeasured { measured, .. }
                if attempt_mode == FrameAttemptMode::Converging
                    && layout_box.chrome() != measured =>
            {
                if let Some(attempt) = window_end_attempt.take() {
                    evaluator.reject_redisplay_window_end_attempt(attempt);
                }
                let outcome = WindowLayoutOutcome::from_empty_body_measurement(
                    layout_box.chrome(),
                    measured,
                    lisp_ledger.sync_image_resolve_pass,
                    lisp_ledger.pending_image_settlement(&self.pending_sync_images),
                );
                return LeafLayoutAttempt::Completed {
                    outcome,
                    window_end_attempt: None,
                    snapshot: window_snapshot,
                    produced_key: None,
                    reused_body_face_ids: None,
                };
            }
            BufferSourceRenderAttemptOutcome::Skipped
            | BufferSourceRenderAttemptOutcome::EmptyBodyChromeMeasured { .. } => {
                // A real redisplay attempt that visited this leaf window (e.g.
                // degenerate `text_width <= 0.0` before reaching the chrome
                // renderer) must still clear `chrome_dirty` at commit, matching
                // GNU `mark_window_display_accurate` (`src/xdisp.c:18013-18024,
                // 18371`).
                if matches!(
                    position_publication,
                    WindowPositionPublication::Redisplay
                        | WindowPositionPublication::InactiveEchoArea
                ) && !neovm_core::emacs_core::xdisp::mode_line_display_active(evaluator)
                {
                    self.pass_records
                        .record_zero_chrome_acknowledged(params.window_id);
                }
                self.frame_output
                    .render_window_info(WindowFrameInfoRenderRequest::new(
                        params,
                        live_window_frame_metadata(evaluator, buf_id),
                        // No body walk ran, so no line-number glyphs were
                        // produced and there is no field on screen to report.
                        None,
                    ));
                self.publish_window_fringe_background_color(fringe_bg_color, layout_box);
                window_snapshot = Some(WindowPresentationSnapshot::live(WindowDisplaySnapshot {
                    window_id,
                    cell_origin: neovm_core::window::geometry::CellOrigin::new(
                        params.left_col,
                        params.top_line,
                    ),
                    regions: layout_box.regions(),
                    regions_materialized: false,
                    ..WindowDisplaySnapshot::default()
                }));
                Self::mark_inactive_echo_snapshot_geometry_only(
                    &mut window_snapshot,
                    position_publication,
                );
                return LeafLayoutAttempt::Completed {
                    outcome: WindowLayoutOutcome::Skipped,
                    window_end_attempt,
                    snapshot: window_snapshot,
                    produced_key: None,
                    reused_body_face_ids: None,
                };
            }
            BufferSourceRenderAttemptOutcome::ReplayMispredicted
            | BufferSourceRenderAttemptOutcome::SyncSourceHorizonExhausted { .. }
            | BufferSourceRenderAttemptOutcome::QuerySourceHorizonExhausted => {
                if let Some(attempt) = window_end_attempt.take() {
                    evaluator.reject_redisplay_window_end_attempt(attempt);
                }
                // The bounded edit-replay walk failed post-walk validation
                // (span re-wrapped / re-measured / lost position continuity).
                // Re-lay this window from scratch with no fast-path plan —
                // replay-free layout cannot mispredict, so this terminates.
                return LeafLayoutAttempt::Retry(Box::new(WindowLayoutRetry {
                    params: params.clone(),
                    remaining_visibility_retries,
                    viewport_resolution: viewport_resolution.clone(),
                    tall_point_row_settled,
                }));
            }
            BufferSourceRenderAttemptOutcome::ResolveViewport {
                decision: ViewportDecision::NeedMoreMeasurement(measurement),
            } => {
                if let Some(attempt) = window_end_attempt.take() {
                    evaluator.reject_redisplay_window_end_attempt(attempt);
                }
                let mut measurement_params = params.clone();
                measurement_params.window_start = measurement.probe_window_start().get();
                measurement_params.force_start = false;
                measurement_params.previous_visible_end = None;
                return LeafLayoutAttempt::Retry(Box::new(WindowLayoutRetry {
                    params: measurement_params,
                    remaining_visibility_retries: remaining_visibility_retries.saturating_sub(1),
                    viewport_resolution: ViewportResolutionPhase::Measure(measurement),
                    tall_point_row_settled: false,
                }));
            }
            BufferSourceRenderAttemptOutcome::ResolveViewport {
                decision:
                    ViewportDecision::PlaceRelativeToPoint {
                        lines_above_point,
                        fallback_window_start,
                    },
            } => {
                if let Some(attempt) = window_end_attempt.take() {
                    evaluator.reject_redisplay_window_end_attempt(attempt);
                }
                let freshness_before_motion =
                    evaluator.window_layout_attempt_freshness(frame_id, window_id, buf_id);
                let point = neovm_core::buffer::CharPos0::new(params.point.max(0) as usize);
                let resolved_start = if attempt_mode == FrameAttemptMode::ExhaustionSnapshot {
                    fallback_window_start
                } else {
                    evaluator
                        .redisplay_start_before_point_by_display_rows(
                            buf_id,
                            window_id,
                            point,
                            lines_above_point,
                        )
                        .map_or(fallback_window_start, |start| {
                            ResolvedWindowStart::from_layout_charpos(start.get() as i64)
                        })
                };
                tracing::debug!(
                    "layout_window_rust: point-relative placement win={} point={} lines_above={} fallback={} resolved={} remaining={}",
                    params.window_id,
                    point.get(),
                    lines_above_point,
                    fallback_window_start.get(),
                    resolved_start.get(),
                    remaining_visibility_retries,
                );
                // A display-motion error, or a motion engine that cannot
                // represent a better start for this display span, preserves
                // the semantic viewport. Do not spend the remaining budget
                // rediscovering the same no-op placement.
                //
                // A motion result equal to the start this attempt already
                // laid out from is the same story: layout from those inputs
                // is deterministic (the freshness check above pins them), so
                // re-committing it cannot change the producer's decision and
                // would only cycle.  Stop the chain there; the numeric
                // retry budget is a bound, not a convergence plan.  Measure
                // phases are exempt: their start is a probe, and a commit of
                // the same position re-runs the producer *without* the probe
                // continuation, which can legitimately converge differently.
                //
                // A zero budget is the producer's signal to finish at the
                // committed start (`ViewportDecision::resolve_with_budget`,
                // GNU `redisplay_window`'s `done:`), so the retry below is
                // the last attempt for this leaf.
                let reattempting_current_start =
                    !matches!(&viewport_resolution, ViewportResolutionPhase::Measure(_))
                        && resolved_start.get() == params.window_start;
                // A fallback past this start is a measured scroll, as a
                // `Commit` would be: it keeps the remaining budget.
                let fallback_preserves_start = fallback_window_start.get() <= params.window_start;
                let next_visibility_retries = if (resolved_start == fallback_window_start
                    && fallback_preserves_start)
                    || reattempting_current_start
                {
                    0
                } else {
                    remaining_visibility_retries.saturating_sub(1)
                };
                if evaluator.frame_manager().window_topology_generation() != topology_generation
                    || evaluator.window_layout_attempt_freshness(frame_id, window_id, buf_id)
                        != freshness_before_motion
                {
                    return LeafLayoutAttempt::LogicalInputsChanged;
                }
                lisp_ledger.finish_hook_resume(window_id);
                let mut retry_params = params.clone();
                retry_params.window_start = resolved_start.get();
                retry_params.force_start = false;
                retry_params.previous_visible_end = None;
                return LeafLayoutAttempt::Retry(Box::new(WindowLayoutRetry {
                    params: retry_params,
                    remaining_visibility_retries: next_visibility_retries,
                    viewport_resolution: ViewportResolutionPhase::Commit(resolved_start),
                    tall_point_row_settled: true,
                }));
            }
            BufferSourceRenderAttemptOutcome::ResolveViewport {
                decision: ViewportDecision::Keep | ViewportDecision::Commit { .. },
            } => unreachable!("only unresolved viewport decisions leave the row producer"),
            BufferSourceRenderAttemptOutcome::Retry {
                window_start,
                tall_point_row_settled,
            } => {
                if let Some(attempt) = window_end_attempt.take() {
                    evaluator.reject_redisplay_window_end_attempt(attempt);
                }
                // This is a new visibility/recenter decision, not the exact
                // continuation from the hook-reread start.
                lisp_ledger.finish_hook_resume(window_id);
                let mut retry_params = params.clone();
                retry_params.window_start = window_start;
                retry_params.force_start = false;
                // The retry re-lays the window from a different start, so the
                // previous layout's visible end describes nothing about it.
                retry_params.previous_visible_end = None;
                // A visibility retry re-flows the window from a new window_start,
                // so the Phase A fast-path plan (snapshotted against the original
                // window_start) no longer applies — re-lay from scratch.
                return LeafLayoutAttempt::Retry(Box::new(WindowLayoutRetry {
                    params: retry_params,
                    remaining_visibility_retries: remaining_visibility_retries.saturating_sub(1),
                    viewport_resolution: ViewportResolutionPhase::Commit(
                        ResolvedWindowStart::from_layout_charpos(window_start),
                    ),
                    tall_point_row_settled,
                }));
            }
            BufferSourceRenderAttemptOutcome::RetryPointIntoWindow {
                point_charpos,
                re_collect_live_inputs,
            } => {
                if let Some(attempt) = window_end_attempt.take() {
                    evaluator.reject_redisplay_window_end_attempt(attempt);
                }
                if evaluator.has_mode_line_display_flow() || evaluator.redisplay_hook_flow_pending()
                {
                    return LeafLayoutAttempt::AbortedByFlow;
                }
                if re_collect_live_inputs {
                    return LeafLayoutAttempt::ForceStartHookDirtied;
                }
                let mut retry_params = params.clone();
                retry_params.point = point_charpos;
                retry_params.force_start = false;
                return LeafLayoutAttempt::Retry(Box::new(WindowLayoutRetry {
                    params: retry_params,
                    remaining_visibility_retries: remaining_visibility_retries.saturating_sub(1),
                    viewport_resolution: ViewportResolutionPhase::Commit(resolved_window_start),
                    tall_point_row_settled: true,
                }));
            }
            BufferSourceRenderAttemptOutcome::Finished {
                redisplay_positions,
                query_translation_proof,
                query_row_coverage,
                query_target_prefix_policy,
                window_end_record,
                freshness_before_chrome,
                chrome_lisp_admission: _,
                blank_faces,
                cursor_only,
                reused_matrix_rows,
                line_number_field_width,
            } => {
                if let ViewportResolutionPhase::ContinuationSnap(measurement) = viewport_resolution
                {
                    if let Some(attempt) = window_end_attempt.take() {
                        evaluator.reject_redisplay_window_end_attempt(attempt);
                    }
                    let measured_rows = window_snapshot
                        .as_ref()
                        .map(|snapshot| snapshot.display_snapshot().rows.as_slice())
                        .unwrap_or(&[]);
                    let text_area_height = layout_box.body().height.round() as i64;
                    let is_mid_line = |pos: crate::types::LayoutCharPos0| -> bool {
                        evaluator.buffer_manager().get(buf_id).is_some_and(|buf| {
                            let begv_byte = buf.point_min_emacs_byte_pos();
                            let begv = buf.emacs_byte_pos_to_char_pos_clamped(begv_byte);
                            let zv = buf.point_max_char_pos();
                            let p = neovm_core::buffer::CharPos0::new(pos.get().max(0) as usize)
                                .clamp(begv, zv);
                            if p <= begv {
                                return false;
                            }
                            let b = buf.char_pos_to_emacs_byte_pos_clamped(p);
                            b > begv_byte
                                && buf.emacs_byte_at_pos(neovm_core::buffer::EmacsBytePos::new(
                                    b.get().saturating_sub(1),
                                )) != Some(b'\n')
                        })
                    };
                    return match measurement.observe(measured_rows, text_area_height, is_mid_line) {
                        ContinuationStartOutcome::NeedMore(next) => {
                            LeafLayoutAttempt::Retry(Box::new(WindowLayoutRetry {
                                params: orig_params.clone(),
                                remaining_visibility_retries,
                                viewport_resolution: ViewportResolutionPhase::ContinuationSnap(
                                    next,
                                ),
                                tall_point_row_settled,
                            }))
                        }
                        ContinuationStartOutcome::Resolved { snapped, commit } => {
                            let set_force_start = commit.sets_force_start();
                            // Commit the snapped start silently to the live
                            // window before `Resolve` runs:
                            // - Call site 1 (`SilentSnap`): GNU updates
                            //   `w->start` silently without running
                            //   `window-scroll-functions` unless `force_start`
                            //   was already set (`xdisp.c:20580, 21039`).
                            // - Call site 2 (`ForceStart`): GNU sets live
                            //   `w->force_start = true` so the `force_start:`
                            //   branch runs `window-scroll-functions` even on
                            //   a no-op snap (`xdisp.c:21016, 20748`).
                            evaluator.commit_continuation_window_start(
                                frame_id,
                                window_id,
                                crate::coords::layout_i64_char_pos_to_lisp_char_pos(snapped.get()),
                                set_force_start,
                            );
                            let mut retry_params = orig_params.clone();
                            retry_params.window_start = snapped.get();
                            retry_params.previous_visible_end = None;
                            retry_params.force_start |= set_force_start;
                            LeafLayoutAttempt::Retry(Box::new(WindowLayoutRetry {
                                params: retry_params,
                                remaining_visibility_retries,
                                viewport_resolution: ViewportResolutionPhase::Resolve,
                                tall_point_row_settled,
                            }))
                        }
                        ContinuationStartOutcome::Keep => {
                            LeafLayoutAttempt::Retry(Box::new(WindowLayoutRetry {
                                params: orig_params.clone(),
                                remaining_visibility_retries,
                                viewport_resolution: ViewportResolutionPhase::Resolve,
                                tall_point_row_settled,
                            }))
                        }
                    };
                }
                let body = freshness_before_chrome;
                if let Some(snapshot) = window_snapshot.as_mut() {
                    let snapshot = snapshot.display_snapshot_mut();
                    snapshot.layout_freshness = body.freshness.into_freshness();
                    snapshot.display_when_status =
                        match lisp_ledger.display_when.settled_for(window_id) {
                            Some(crate::display_when::DisplayWhenRecord::NoSites) => {
                                neovm_core::window::SnapshotDisplayWhenStatus::NoSites
                            }
                            Some(
                                crate::display_when::DisplayWhenRecord::Known
                                | crate::display_when::DisplayWhenRecord::Unknown,
                            ) => neovm_core::window::SnapshotDisplayWhenStatus::HasSitesOrUnknown,
                            None => neovm_core::window::SnapshotDisplayWhenStatus::NotWalked,
                        };
                    snapshot.buffer_modiff = Some(body.buffer_modiff);
                }
                lisp_ledger.completed_body_inputs.insert(
                    source_window,
                    CompletedBodyIdentity {
                        source_buffer: buf_id,
                        inputs: body.attempt,
                    },
                );
                completed_body_key = body.key.into_retained();
                lisp_ledger
                    .cursor_sources
                    .insert(source_window, body.sources);
                if position_publication.is_synchronous_query() {
                    self.query_row_coverage = query_row_coverage;
                    self.query_target_prefix_policy = query_target_prefix_policy;
                }
                if params.measurement_pixels.is_some()
                    || params.measurement_end_charpos.is_some()
                    || (params.measurement_rows.is_some()
                        && params.measurement_stop_after_charpos.is_none())
                {
                    self.query_translation_proof = query_translation_proof;
                }
                if let Some(snapshot) = window_snapshot
                    .iter_mut()
                    .rev()
                    .map(|snapshot| snapshot.display_snapshot_mut())
                    .find(|snapshot| snapshot.window_id == window_id)
                {
                    snapshot.window_end_record = Some(window_end_record);
                }
                if cursor_only {
                    self.verbatim_body_replays.insert(
                        DisplayWindowId::new(params.window_id),
                        verbatim_replay_kind.unwrap_or(VerbatimBodyReplayKind::CursorOnly),
                    );
                }
                if let Some(reused) = reused_matrix_rows {
                    let window_id = DisplayWindowId::new(params.window_id);
                    if is_edit {
                        self.edit_window_ids.insert(window_id, reused);
                    } else {
                        self.scroll_window_ids
                            .insert(window_id, (reused, scroll_dvpos));
                    }
                }
                (
                    redisplay_positions,
                    blank_faces,
                    LineNumberFieldWidth::measured(line_number_field_width),
                )
            }
        };

        // Window metadata is an accepted per-leaf artifact. Visibility and
        // edit-replay retries recurse through this function, so publish it
        // only after the row walk has reached its final start. Publishing it
        // before a retry would retain speculative geometry and install the
        // same output identity twice.
        self.frame_output
            .render_window_info(WindowFrameInfoRenderRequest::new(
                params,
                live_window_frame_metadata(evaluator, buf_id),
                line_number_field,
            ));
        self.publish_window_fringe_background_color(fringe_bg_color, layout_box);

        tracing::debug!(
            "  layout_window_rust: window_start={} window_end={}",
            redisplay_positions.window_start().as_i64(),
            redisplay_positions.window_end_lisp().as_i64()
        );

        let assumed = WindowChromeMetrics::from_params(params);
        let measured = window_snapshot
            .iter()
            .rev()
            .map(WindowPresentationSnapshot::display_snapshot)
            .find(|snapshot| snapshot.window_id == window_id)
            .map(WindowChromeMetrics::from_snapshot)
            .unwrap_or(assumed);
        let outcome = if attempt_mode == FrameAttemptMode::ExhaustionSnapshot {
            WindowLayoutOutcome::exhaustion(*layout_box, blank_faces)
        } else {
            // The chrome metrics are publishable only when every image this
            // walk measured is decoded, or the frame is at its resolve pass
            // cap. `window_layout`'s private `publish` is the one place that
            // decision is made; the gates above read the same predicate, so a
            // walk that skipped them can never publish a placeholder height.
            WindowLayoutOutcome::from_walk_measurement(
                *layout_box,
                measured,
                blank_faces,
                lisp_ledger.sync_image_resolve_pass,
                lisp_ledger.pending_image_settlement(&self.pending_sync_images),
            )
        };
        if matches!(
            outcome,
            WindowLayoutOutcome::NeedsRelayout { .. } | WindowLayoutOutcome::ProvisionalImageExtent
        ) {
            if let WindowLayoutOutcome::NeedsRelayout { assumed, measured } = &outcome {
                tracing::debug!(
                    window = params.window_id,
                    ?assumed,
                    ?measured,
                    "window chrome metrics changed; rejecting speculative layout"
                );
            }
            if let Some(attempt) = window_end_attempt.take() {
                evaluator.reject_redisplay_window_end_attempt(attempt);
            }
        } else {
            Self::mark_inactive_echo_snapshot_geometry_only(
                &mut window_snapshot,
                position_publication,
            );
        }
        LeafLayoutAttempt::Completed {
            outcome,
            window_end_attempt,
            snapshot: window_snapshot,
            produced_key: completed_body_key,
            reused_body_face_ids: if cursor_only_replay_finished {
                candidate_cursor_only_body_face_ids
            } else {
                None
            },
        }
    }

    /// Paint the window's left and right fringe columns with the window's
    /// resolved `fringe` face background (honoring buffer-local
    /// `face-remapping-alist`, matching GNU `draw_window_fringes` in
    /// `src/fringe.c`). Runs for accepted and empty/minibuffer windows; TTY
    /// frames have no fringe regions and emit nothing.
    fn resolve_window_fringe_background_color(
        buffer: &impl super::neovm_bridge::LayoutBufferView,
        face_resolver: &super::neovm_bridge::FaceResolver,
        layout_box: &crate::window_layout::WindowLayoutBox,
    ) -> Option<Color> {
        let regions = layout_box.regions();
        if regions.left_fringe.is_none() && regions.right_fringe.is_none() {
            return None;
        }
        let fringe_face = crate::display_row::face_environment::FrameFaces::new(face_resolver)
            .for_window(buffer)
            .resolve_fixed_face(neovm_core::emacs_core::intern::WellKnown::Fringe);
        (!fringe_face.use_default_background).then(|| Color::from_pixel(fringe_face.bg))
    }

    fn publish_window_fringe_background_color(
        &mut self,
        color: Option<Color>,
        layout_box: &crate::window_layout::WindowLayoutBox,
    ) {
        let Some(color) = color else {
            return;
        };
        let regions = layout_box.regions();
        for rect in [regions.left_fringe, regions.right_fringe]
            .into_iter()
            .flatten()
        {
            if rect.width > 0.0 && rect.height > 0.0 {
                self.frame_output.add_fringe_background(rect, color);
            }
        }
    }

    fn publish_window_fringe_backgrounds(
        &mut self,
        buffer: &impl super::neovm_bridge::LayoutBufferView,
        face_resolver: &super::neovm_bridge::FaceResolver,
        layout_box: &crate::window_layout::WindowLayoutBox,
    ) {
        let color = Self::resolve_window_fringe_background_color(buffer, face_resolver, layout_box);
        self.publish_window_fringe_background_color(color, layout_box);
    }

    /// Trigger fontification for a buffer region via the Rust Context.
    ///
    /// Delegates to the neovm-core redisplay helper modeled after GNU
    /// `handle_fontified_prop`: walk the visible Lisp character region and
    /// invoke `fontification-functions` at each unfontified position.
    fn ensure_fontified_rust(
        evaluator: &mut neovm_core::emacs_core::Context,
        buf_id: neovm_core::buffer::BufferId,
        from: i64,
        to: i64,
        request: neovm_core::emacs_core::xdisp::RedisplayFontificationRequest,
        probe: neovm_core::emacs_core::xdisp::ProbeRow,
        window_point: i64,
    ) -> neovm_core::emacs_core::xdisp::RedisplayFontificationOutcome {
        match neovm_core::emacs_core::xdisp::ensure_fontified_for_redisplay_for_window_request(
            evaluator,
            buf_id,
            from,
            to,
            request,
            probe,
            window_point,
        ) {
            Ok(outcome) => outcome,
            Err(flow) => {
                evaluator.defer_redisplay_hook_flow(flow);
                neovm_core::emacs_core::xdisp::RedisplayFontificationOutcome::CallbacksUnchanged
            }
        }
    }
}

/// GNU's matrix-reuse eligibility for one window redisplay
/// (`current_matrix_up_to_date_p`, src/xdisp.c:20557-20586).
///
/// `redisplay_window` reads `w->window_end_valid` at ENTRY and only consults
/// `try_cursor_movement` (`:20923`) and
/// `try_window_reusing_current_matrix` (`:21041`) when the predicate holds.
/// The same-start branch otherwise falls into
/// `try_window (..., TRY_WINDOW_CHECK_MARGINS)` (`:21052`), so this is also
/// the gate for `partial_line_height`'s probe row.
///
/// Known follow-ups (N1-F2..F5) — each is a GNU comparison this predicate's
/// first implementation does not perform yet; none changes the six inputs
/// above:
///
/// * N1-F2 — GNU's strict boundary in `window_outdated` (src/window.c:231-236)
///   is `w->last_modified < BUF_MODIFF` and
///   `w->last_overlay_modified < BUF_OVERLAY_MODIFF`.  Neo records both ticks
///   at acceptance and compares with `!=`, so a tick that moves backwards
///   refuses reuse where GNU would accept it.
/// * N1-F3 — hscroll/vscroll buffer scope.  GNU raises the *buffer's*
///   `prevent_redisplay_optimizations_p` when `set-window-hscroll` changes
///   `w->hscroll` (src/window.c:1303), `set-window-vscroll` changes
///   `w->vscroll` (src/window.c:8971), or redisplay auto-hscrolls
///   (src/xdisp.c:16879), so every window showing that buffer refuses reuse.
///   Neo records hscroll/vscroll in the changed window's retained key but
///   does not raise the buffer's prevent revision, so a sibling window
///   showing the same buffer can still reuse its matrix.
/// * N1-F4 — jit-lock steady state.  GNU records `w->last_modified` /
///   `w->last_overlay_modified` only when the matrix is marked accurate
///   (`mark_window_display_accurate_1`, src/xdisp.c:18282-18290); Neo records
///   them on every accepted retained matrix.  Verify that repeated
///   property-only fontification settles to one rebuild and then reuses.
/// * N1-F5 — recenter/scroll `TRY_WINDOW_CHECK_MARGINS`.  GNU passes the
///   flag on the same-start (`src/xdisp.c:21052`) and recenter (`:21403`)
///   walks, where `partial_line_height` can move the window start; Neo has no
///   carried check-margins bit and refuses every non-presentation walk, so
///   that arm is UNATTESTED.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GnuMatrixReuse {
    /// The predicate held at entry: GNU may display this window from the
    /// current matrix and `partial_line_height` does not run.
    Eligible,
    /// GNU re-walks with `try_window (..., TRY_WINDOW_CHECK_MARGINS)`.
    NotEligible,
}

impl GnuMatrixReuse {
    /// `window_end_valid` must be the value from the START of this window's
    /// redisplay: the walk republishes it.
    ///
    /// `windows_or_buffers_changed` clears `w->window_end_valid` and forces
    /// the predicate false (src/xdisp.c:20576-20586); Neo represents that
    /// pending scope with `gnu_redisplay_refuses_cursor_movement`, and the
    /// sibling-window change flag is its frame-local companion.
    ///
    /// The predicate has three more per-buffer/per-window inputs
    /// (src/xdisp.c:20557-20565):
    ///
    /// * `current_buffer->clip_changed` is not read raw: `redisplay_window`
    ///   calls `reconsider_clip_changes (w)` first (src/xdisp.c:20486,
    ///   :17271-17277), which clears it when the window's current matrix still
    ///   matches the buffer and its BEGV/ZV.  Neo's caller performs the same
    ///   reconsideration against the retained matrix's buffer/BEGV/ZV before
    ///   passing `clip_changed`; the durable witness itself is never cleared
    ///   here (the mode-line path owns that).
    /// * `current_buffer->prevent_redisplay_optimizations_p` has its own
    ///   per-buffer revision, raised by `set-buffer-redisplay`
    ///   (src/xdisp.c:929) and both `force-mode-line-update` branches
    ///   (src/buffer.c:1538-1545) and recorded on the accepted matrix outside
    ///   its reuse key.  `force-window-update` additionally moves the body
    ///   revision; either move is a refusal.  Chrome-only raises never move
    ///   the body revision.
    /// * `window_outdated (w)` -- `w->last_modified < BUF_MODIFF` or
    ///   `w->last_overlay_modified < BUF_OVERLAY_MODIFF` (src/window.c:231-236).
    ///   Neo records both at acceptance (`modified_tick`, the overlay tick).
    ///   Its own reuse keys the overlay SET on a digest, so the raw overlay
    ///   tick must be compared here: a touch that leaves the set identical is
    ///   still "outdated" to GNU and still disables its optimizations.
    ///
    /// A window that is stale for any of these is `NotEligible` even if the
    /// walk later reuses rows internally.
    fn at_entry(
        window_end_valid: bool,
        refuses_cursor_movement: bool,
        other_windows_changed: bool,
        clip_changed: bool,
        prevent_redisplay_optimizations: bool,
        window_outdated: bool,
    ) -> Self {
        if window_end_valid
            && !refuses_cursor_movement
            && !other_windows_changed
            && !clip_changed
            && !prevent_redisplay_optimizations
            && !window_outdated
        {
            Self::Eligible
        } else {
            Self::NotEligible
        }
    }

    /// GNU runs `partial_line_height` unless the predicate held AND the walk
    /// reused the current matrix.  When the predicate held but Neo rebuilt
    /// the rows, GNU's own fallback would have called `try_window` with the
    /// check-margins flag, so the probe still runs.
    fn skips_probe(self, walk_reused_rows: bool) -> bool {
        self == Self::Eligible && walk_reused_rows
    }
}

/// GNU `partial_line_height`'s probe row (`src/xdisp.c:11630-11661`).
///
/// `try_window` runs it only under `TRY_WINDOW_CHECK_MARGINS` with
/// `w->vscroll == 0` in a non-minibuffer window (`src/xdisp.c:21696-21722`);
/// the flag is passed on the same-window-start path (`:21052`) and recenter
/// (`:21402`) but not on a forced start (`:20767`, `:20901`) or a plain
/// `try_window (..., 0)`.  Neo has no carried check-margins bit: this helper
/// represents that gate by refusing every non-presentation walk (query
/// target, measurement rows/pixels, accessible-end extent) and every
/// `force_start` walk; the matrix-reuse half of the gate is
/// [`GnuMatrixReuse`], applied by the caller.  `partial_line_height` walks to
/// the window bottom
/// and, unless that walk hits EOB, scans the FIRST screen row after the
/// window end with `move_it_by_lines (&it, 1)`.  The returned typed probe is
/// that row's exclusive Lisp end.  A long-line truncated buffer returns early
/// (`:11636-11638`).
///
/// The row starts at the completed walk's PUBLISHED window end -- the
/// exclusive first position after the last displayed row, the same value the
/// engine records as `window-end` -- and its boundary is measured by the
/// display line-motion engine (`MotionEngine::ComputeMotion`), not from a
/// character count, so wrapping and truncation decide it.
fn fontification_probe_row(
    evaluator: &mut neovm_core::emacs_core::Context,
    params: &crate::types::WindowParams,
    frame_id: neovm_core::window::FrameId,
    window_id: neovm_core::window::WindowId,
    buf_id: neovm_core::buffer::BufferId,
    window_end: neovm_core::buffer::LispCharPos1,
) -> neovm_core::emacs_core::xdisp::ProbeRow {
    use neovm_core::emacs_core::xdisp::ProbeRow;
    // `force_start` bypasses TRY_WINDOW_CHECK_MARGINS (src/xdisp.c:20767,
    // :20901): one pass, no probe row.
    if params.force_start {
        return ProbeRow::None;
    }
    // Neo does not carry GNU's TRY_WINDOW_CHECK_MARGINS bit; these params
    // identify the walks that are not a margin-checked presentation walk
    // (`try_window (..., 0)` and synchronous measurement/query walks), and
    // they get no probe.
    if params.query_target.is_some()
        || params.measurement_rows.is_some()
        || params.measurement_pixels.is_some()
        || params.source_extent == crate::types::WindowSourceExtent::AccessibleEnd
    {
        return ProbeRow::None;
    }
    // `try_window`'s own gates (src/xdisp.c:21696-21722).
    if params.is_minibuffer() {
        return ProbeRow::None;
    }
    let Some(window) = evaluator
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.find_window(window_id))
    else {
        return ProbeRow::None;
    };
    if let neovm_core::window::Window::Leaf { vscroll, .. } = window
        && *vscroll != 0
    {
        return ProbeRow::None;
    }
    let Some(buffer) = evaluator.edit.buffers.get(buf_id) else {
        return ProbeRow::None;
    };
    // `partial_line_height` returns early for a long-line truncated buffer
    // (src/xdisp.c:11636-11638).
    if buffer.long_line_optimizations_p()
        && params.wrap_mode == crate::types::LineWrapMode::Truncate
    {
        return ProbeRow::None;
    }
    // GNU's `move_it_to (..., it.last_visible_y, ...)` re-walks the window to
    // its bottom and `move_it_by_lines (&it, 1)` then scans the FIRST screen
    // row after the window end (`src/xdisp.c:11630-11661`). That row starts at
    // the position Neo publishes as `window-end`: the exclusive first
    // position after the last displayed row, passed in from the same
    // `TextWindowRedisplayPositions` record the engine turns into the
    // `WindowEndRecord` it publishes (and that `window-end` returns).
    //
    // Do not derive it from `visible_buffer_span().end()`: that is the last
    // drawn glyph (an inclusive position), and a right-truncated row reports
    // its skipped line terminator there, so a probe started there begins
    // inside a row the window already displayed and its one-line advance
    // does not reach the following row. The published end also sits after a
    // closing glyph that covers a source range (`display` property or
    // composition), where last-glyph arithmetic has no exact successor in the
    // buffer.
    let probe_start = window_end;
    // The re-walk reached EOB: GNU takes the `IT_EOB` branch and never scans
    // a following row (`src/xdisp.c:11644-11649`).
    if probe_start.as_i64() >= buffer.point_max_lisp_char_pos().as_i64() {
        return ProbeRow::None;
    }
    let start_byte = buffer.lisp_pos_to_emacs_byte_pos(probe_start);
    // Pass the laid-out window, not the selected one: GNU's
    // `move_it_by_lines` uses THIS window's width and wrap decision.
    let window_value = Value::make_window(window_id.0);
    let Ok((end_byte, moved)) = neovm_core::emacs_core::indent::vmotion_target(
        evaluator,
        buf_id,
        start_byte,
        Some(window_value),
        1,
    ) else {
        return ProbeRow::None;
    };
    if moved == 0 || end_byte <= start_byte {
        return ProbeRow::None;
    }
    let Some(buffer) = evaluator.edit.buffers.get(buf_id) else {
        return ProbeRow::None;
    };
    let end_lisp = buffer.emacs_byte_pos_to_lisp_char_pos(end_byte).as_i64();
    if end_lisp <= probe_start.as_i64() {
        ProbeRow::None
    } else {
        ProbeRow::Through(end_lisp)
    }
}

impl LayoutEngine {
    /// Render the frame-level tab-bar from GNU Lisp keymap output on the Rust path.
    ///
    /// Build the frame-level tab-bar row and attach it to the published
    /// `FrameDisplayState` as frame chrome, not as a leaf-window row.
    ///
    /// GNU handles the tab bar outside ordinary leaf-window text rows:
    /// - GUI uses `frame->tab_bar_window`
    /// - TTY writes tab-bar rows directly into the frame matrix
    ///
    /// Neomacs keeps immutable snapshots, so this method records typed
    /// frame-chrome content that every renderer can consume directly.
    #[allow(clippy::too_many_arguments)]
    fn render_frame_tab_bar_rust(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        face_resolver: &super::neovm_bridge::FaceResolver,
        frame_params: &FrameParams,
        overline_margin: crate::types::OverlineMargin,
        tab_bar_height: f32,
        presentation_id: u64,
        tab_bar: BuiltTabBar,
        face_attempt: &FrameFaceAttempt,
        pending_sync_images: Option<crate::types::PendingSyncImageQueue>,
    ) -> Option<TabBarRender> {
        let width = frame_params.width;
        let mut tab_bar_face =
            face_resolver.default_base_face_for_origin_without_buffer(&DisplayOrigin::TabBar);
        face_resolver.realize_for_display(&mut tab_bar_face, evaluator);
        let tab_bar_ascent = frame_params.char_height * 0.8;
        let fallback_metrics =
            DisplayRowFallbackMetrics::from_frame_defaults(frame_params, tab_bar_ascent);
        let metrics = DisplayRowFaceRealizer::new(self.fonts.frame_fonts()).row_metrics_for_face(
            &tab_bar_face,
            fallback_metrics,
            overline_margin,
            DisplayRowMeasurementMode::from_frame_window_system(frame_params.window_system),
        );
        let mut face_ids = face_attempt.clone();
        let automatic_composition =
            crate::neovm_bridge::current_string_composition_rules(evaluator);
        let root_scope = crate::string_property_snapshot::StringSourceRootScope::Rooted(
            evaluator.owned_root_retainer(),
        );
        let rendered_tab_bar = {
            let tab_bar_face_scope =
                crate::display_source_resolver::DisplaySourceFaceScope::frame_local_with_vars(
                    evaluator.variables(),
                );
            let _tab_bar_scope_roots = ScratchGcRootScope::new();
            for value in [
                tab_bar_face_scope.char_property_alias_alist(),
                tab_bar_face_scope.default_text_properties(),
                tab_bar_face_scope.font_encoding_charset_alist(),
            ]
            .into_iter()
            .flatten()
            {
                neovm_core::emacs_core::eval::push_scratch_gc_root(value);
            }
            let (display_host, obarray, evaluator) = if face_resolver.has_tty_realization() {
                (None, None, Some(&mut *evaluator))
            } else {
                (
                    evaluator.local_display_host_ref(),
                    Some(evaluator.obarray()),
                    None,
                )
            };
            let evaluator = std::cell::RefCell::new(evaluator);
            let tty_category_lookup =
                crate::display_source_resolver::RefCellCategoryLookup(&evaluator);
            let category_lookup: &dyn crate::display_source_resolver::CategorySymbolPropertyLookup =
                match obarray {
                    Some(obarray) => obarray,
                    None => &tty_category_lookup,
                };
            let realize = |face: &mut super::neovm_bridge::ResolvedFace| {
                if let Some(evaluator) = evaluator.borrow_mut().as_deref_mut() {
                    face_resolver.realize_for_display(face, evaluator);
                }
            };
            let realizer = face_resolver
                .has_tty_realization()
                .then_some(&realize as &dyn Fn(&mut super::neovm_bridge::ResolvedFace));
            self.frame_output.render_frame_tab_bar_row(
                FrameTabBarDisplayRowRequest {
                    row_index: 0,
                    y: 0.0,
                    width,
                    height: tab_bar_height,
                    metrics,
                    base_face: &tab_bar_face,
                    text: tab_bar.text,
                    face_scope: tab_bar_face_scope,
                    image_scale_environment: frame_params.image_scale_environment,
                },
                ChromeRowRenderServices::new(
                    self.fonts.frame_fonts(),
                    face_resolver,
                    &mut face_ids,
                    root_scope,
                    overline_margin,
                )
                .with_pending_sync_images(pending_sync_images)
                .with_face_realizer(realizer)
                .with_category_lookup(Some(category_lookup))
                .with_automatic_composition(automatic_composition),
                display_host,
            )
        }?;
        let FrameTabBarDisplayRowRender::Measured(measured) = rendered_tab_bar else {
            return Some(TabBarRender::Empty);
        };
        let pointer_slots = tab_bar_pointer_slot_plan(
            evaluator,
            measured.rendered(),
            tab_bar.text,
            &tab_bar.source_items,
        );
        let effective_mouse_faces = tab_bar_effective_mouse_faces(&pointer_slots);
        let mut realized_mouse_faces = Vec::new();
        for value in effective_mouse_faces {
            let Some(mut resolved) = face_resolver.resolve_face_value_over(&tab_bar_face, &value)
            else {
                continue;
            };
            resolved.lisp_name = value.as_bare_symbol_name().map(std::sync::Arc::from);
            let face_id = crate::display_row::face_state::stable_face_id_for_resolved(
                &mut face_ids,
                &resolved,
            );
            resolved.face_id = face_id.get();
            let realized = DisplayRowFaceRealizer::new(self.fonts.frame_fonts()).realize_face(
                face_id,
                &resolved,
                metrics.char_width(),
                metrics.ascent(),
                metrics.row_height(),
            );
            let registered = face_ids
                .import_face(realized.render_face())
                .expect("pointer face must preserve its realized identity");
            self.frame_output.install_pointer_face(&registered);
            realized_mouse_faces.push((value, face_id));
        }
        let actual_tab_bar_height = measured.bounds().height;
        let (horizontal_margin, vertical_margin, thickness) =
            tab_bar_button_relief_geometry(evaluator);
        let pointer_style = gnu_tab_bar_pointer_appearance_style(
            tab_bar_face.bg,
            frame_params.background,
            horizontal_margin,
            vertical_margin,
            thickness,
        );
        let image_styles = tab_bar_image_relief_styles(
            measured.rendered(),
            tab_bar_face.bg,
            frame_params.background,
            horizontal_margin,
            vertical_margin,
            thickness,
        );
        let pointer_plan = tab_bar_presented_pointer_plan(
            evaluator,
            presentation_id,
            &pointer_slots,
            &tab_bar.source_items,
            actual_tab_bar_height,
            pointer_style,
            &image_styles,
            &realized_mouse_faces,
        );
        let hit_regions = pointer_plan.hit_regions().to_vec();
        self.frame_output.add_frame_chrome_band(
            ChromeBandRequest::new(
                ProtocolFrameChromeKind::TabBar,
                actual_tab_bar_height,
                FrameChromeContent::DisplayRow(frame_chrome_display_row(&measured)),
            )
            .with_hit_regions(hit_regions),
        );
        self.pending_tab_bar_pointer = Some(pointer_plan);
        Some(TabBarRender::Measured(actual_tab_bar_height))
    }

    /// Paint a reserved-but-empty TTY tab-bar band in the realized `tab-bar`
    /// face across the full frame width, matching GNU `display_tab_bar`
    /// (`src/xdisp.c:14671-14761`).
    fn render_empty_tty_tab_bar_rust(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::Context,
        face_resolver: &super::neovm_bridge::FaceResolver,
        frame_params: &FrameParams,
        overline_margin: crate::types::OverlineMargin,
        tab_bar_height: f32,
        face_attempt: &FrameFaceAttempt,
    ) {
        let mut tab_bar_face =
            face_resolver.default_base_face_for_origin_without_buffer(&DisplayOrigin::TabBar);
        face_resolver.realize_for_display(&mut tab_bar_face, evaluator);
        let tab_bar_ascent = frame_params.char_height * 0.8;
        let fallback_metrics =
            DisplayRowFallbackMetrics::from_frame_defaults(frame_params, tab_bar_ascent);
        let metrics = DisplayRowFaceRealizer::new(self.fonts.frame_fonts()).row_metrics_for_face(
            &tab_bar_face,
            fallback_metrics,
            overline_margin,
            DisplayRowMeasurementMode::from_frame_window_system(frame_params.window_system),
        );
        let mut face_ids = face_attempt.clone();
        let face_id = crate::display_row::face_state::stable_face_id_for_resolved(
            &mut face_ids,
            &tab_bar_face,
        );
        tab_bar_face.face_id = face_id.get();
        let realized = DisplayRowFaceRealizer::new(self.fonts.frame_fonts()).realize_face(
            face_id,
            &tab_bar_face,
            metrics.char_width(),
            metrics.ascent(),
            metrics.row_height(),
        );
        let registered = face_ids
            .import_face(realized.render_face())
            .expect("empty TTY tab-bar face must preserve its realized identity");
        self.frame_output.install_frame_chrome_face(&registered);

        let row_height = tab_bar_height.max(1.0);
        let row_ascent = metrics.ascent().max(0.0).min(row_height);
        let mut row = neomacs_display_protocol::glyph_matrix::GlyphRow::new(
            neomacs_display_protocol::GlyphRowRole::TabBar,
        );
        row.height_px = row_height;
        row.ascent_px = row_ascent;
        crate::display_row::finalizer::RowTrailingFaceFill::new(
            face_id,
            frame_params.width,
            row_height,
            row_ascent,
            metrics.char_width(),
        )
        .with_box_vertical_edges(neomacs_display_protocol::face::BoxVerticalEdges::Both)
        .apply_to(&mut row);
        crate::display_row::finalizer::GlyphRowFinalizationContext::new(
            crate::output::builder::FRAME_CHROME_WINDOW_ID as u64,
            0,
            Rect::new(0.0, 0.0, frame_params.width, tab_bar_height),
        )
        .finalize_row(&mut row, 0, None);
        self.frame_output
            .add_frame_chrome_band(ChromeBandRequest::new(
                ProtocolFrameChromeKind::TabBar,
                tab_bar_height,
                FrameChromeContent::DisplayRow(
                    neomacs_display_protocol::frame_chrome::ChromeDisplayRow::new(row),
                ),
            ));
        self.pending_tab_bar_pointer = None;
    }

    /// Layout a MockFrameContent into FrameDisplayState snapshots.
    ///
    /// This is the mock-display entry point.  The real neomacs GUI pipeline
    /// goes through `layout_frame_rust()` which takes a live Lisp evaluator.
    pub fn layout_mock_frame(
        &mut self,
        content: &super::mock_frame::MockFrameContent,
        char_w: f32,
        char_h: f32,
    ) -> Vec<neomacs_display_protocol::glyph_matrix::FrameDisplayState> {
        layout_mock_frame_content(content, char_w, char_h, self.fonts.frame_fonts())
    }
}

#[cfg(test)]
#[path = "engine/tests/engine_test.rs"]
mod tests;

#[cfg(test)]
#[path = "engine/tests/header_line_svg_redisplay_test.rs"]
mod header_line_svg_redisplay_test;

#[cfg(test)]
#[path = "engine/tests/callback_lifetime_test.rs"]
mod callback_lifetime_test;

#[cfg(test)]
#[path = "engine/tests/mode_line_flow_test.rs"]
mod mode_line_flow_test;

/// What the GUI tab-bar render measured for this attempt.
#[derive(Clone, Copy, Debug, PartialEq)]
enum TabBarRender {
    /// The band was laid out; its height in pixels.
    Measured(f32),
    /// The desired tab-bar string is empty, so nothing was laid out.
    Empty,
}

/// GNU `auto-resize-tab-bars` is `grow-only`: the bar never shrinks.
fn auto_resize_tab_bars_grow_only(evaluator: &neovm_core::emacs_core::Context) -> bool {
    crate::neovm_bridge::visible_value_by_name(evaluator, "auto-resize-tab-bars").is_some_and(
        |value| {
            value
                .as_bare_symbol_name()
                .is_some_and(|name| name == "grow-only")
        },
    )
}

/// Install a measured tab-bar height the way GNU `x_change_tab_bar_height`
/// (xfns.c) does for a GUI frame: a zero height also stores
/// `tab-bar-lines` 0, so the frame stops reserving the row. Returns `true`
/// when the tab-bar pixel height changed.
fn apply_measured_tab_bar_height(frame: &mut neovm_core::window::Frame, height: f32) -> bool {
    let old_height = frame.tab_bar_height;
    if height <= 0.0 {
        frame.set_parameter(
            neovm_core::window::FrameParam::TabBarLines.symbol(),
            neovm_core::emacs_core::Value::fixnum(0),
        );
        frame.tab_bar_height = 0;
    } else {
        frame.tab_bar_height = height.max(1.0) as u32;
    }
    frame.sync_window_area_bounds();
    frame.tab_bar_height != old_height
}

#[cfg(test)]
#[path = "engine/tests/pass_records_ownership_test.rs"]
mod pass_records_ownership_test;
