//! Incremental-layout scaffolding (Phase 0a).
//!
//! This module holds the retained-matrix data types and the per-frame layout
//! instrumentation that the incremental-redisplay work is built on. In Phase
//! 0a NONE of the retained state is *read*: the engine still rebuilds every
//! window every cycle. What ships here is (a) the containers a later phase
//! reuses rows out of, written at the accepted `break` only, and (b) the
//! relaid-row-count metric that gates every phase — without it, a phase whose
//! golden matrices pass but which silently relays every row (i.e. regresses to
//! today's full-rebuild) is invisible.
//!
//! Spec: docs/superpowers/specs/2026-06-26-neomacs-incremental-layout-design.md
//! (§4.1 retained structure, §4.6 RowDamage, §5 Phase 0a, §7 go-criteria).

use crate::display_cursor::ResolvedCursorCoordinatePair;
use crate::frame_face_arena::FrameFaceGeneration;
use crate::neovm_bridge::RustBufferAccess;
use crate::types::{
    DisplayLineNumbersMode, LineWrapMode, NobreakDisplayMode, PartialBodyWalkStart,
    PointMotionBodyDependency, WindowParams,
};
use crate::window_layout::{WindowLayoutBox, WindowPartitionSignature};
use neomacs_display_protocol::frame_glyphs::{DisplaySlotId, PhysCursor};
pub use neomacs_display_protocol::glyph_matrix::RowDamage;
use neomacs_display_protocol::glyph_matrix::{
    GlyphArea, GlyphPointerOccurrenceIdentity, GlyphPointerSourceKind, GlyphRow, MatrixRow,
    SealedGlyphMatrix,
};
use neomacs_display_protocol::types::FaceId;
#[cfg(test)]
use neomacs_display_protocol::types::Rect;
use neovm_core::buffer::{Buffer, position::LispCharPos1};
use neovm_core::window::display::WindowDisplayContextExt;
use neovm_core::window::{DisplayPointSnapshot, DisplayRowSnapshot, WindowCursorSnapshot};

#[cfg(test)]
pub(crate) static RETAINED_WINDOW_KEY_BUILDS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

pub(crate) mod buffer_mutation;
pub(crate) mod chrome_memo;
pub(crate) mod edit_sync;
pub(crate) mod mode_line_gate;
mod overlay_damage;
pub(crate) use buffer_mutation::RetainedBufferMutationRelation;
use overlay_damage::FaceOverlayCoverage;
pub(crate) use overlay_damage::face_overlay_aliases_supported;

/// How a window's layout was produced this cycle.
///
/// Phase 0a only ever produces [`LayoutClass::Full`]; the classifier that
/// yields the other variants arrives in Phases 1-3. Tracked per window so the
/// bench can assert, e.g., that an hl-line-on cursor move did NOT silently fall
/// back to `Full` (spec §5 Phase 1 gate).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LayoutClass {
    /// Full rebuild — every row relaid (today's only behavior).
    #[default]
    Full,
    /// Cursor moved; body reused verbatim, only cursor rows re-decorated (Phase 1).
    CursorOnly,
    /// Window scrolled by whole rows; rows shifted, newly-exposed laid (Phase 2).
    Scroll,
    /// Localized edit; only intersecting rows relaid (Phase 3).
    Edit,
}

/// Gate bit on a retained matrix.
///
/// A retained matrix may be reused only after a clean, fully-fontified,
/// non-probe pass set it [`MatrixValidity::Valid`]. Phase 0a sets it but never
/// reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum MatrixValidity {
    /// Not safe to reuse (default, and after any escalation).
    #[default]
    Invalid,
    /// Produced by a clean, fully-fontified, accepted (non-probe) pass.
    Valid,
}

/// How a window's vertical pixel scroll (`w->vscroll`) affects row placement.
///
/// Encoding the GUI vs TTY/minibuffer distinction in the key itself guarantees
/// that no caller (`build_scroll_replay`, `PreparedViewports::scroll_replay`,
/// `face_overlay_scroll_replay`) can shift a TTY or minibuffer window's rows
/// vertically when `vscroll` changes (on TTY/minibuffer windows `vscroll`
/// shrinks `text_height` instead of shifting `row_origin_y`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VscrollMode {
    /// Ordinary graphical window: GNU stores `w->vscroll <= 0`, shifting row 0
    /// upward by `pixels` (`pixel_y = text_body_top - pixels`).
    ShiftContentUp { pixels: u32 },
    /// Terminal or minibuffer window (or unexpected positive/`i32::MIN` raw
    /// value): alters viewport geometry rather than shifting row origins;
    /// never vertical-shift replayable across `vscroll` changes.
    ShrinkViewport { raw: i32 },
}

impl VscrollMode {
    pub const ZERO_GUI: Self = Self::ShiftContentUp { pixels: 0 };

    pub fn from_window_params(raw: i32, window_system: bool, is_minibuffer: bool) -> Self {
        if window_system && !is_minibuffer && raw <= 0 && raw > i32::MIN {
            Self::ShiftContentUp {
                pixels: raw.unsigned_abs(),
            }
        } else {
            Self::ShrinkViewport { raw }
        }
    }

    pub const fn with_zero_offset(self) -> Self {
        match self {
            Self::ShiftContentUp { .. } => Self::ShiftContentUp { pixels: 0 },
            Self::ShrinkViewport { .. } => Self::ShrinkViewport { raw: 0 },
        }
    }

    pub const fn raw_vscroll(self) -> i32 {
        match self {
            Self::ShiftContentUp { pixels } => 0i32.saturating_sub_unsigned(pixels),
            Self::ShrinkViewport { raw } => raw,
        }
    }

    pub fn delta_to(self, next: Self) -> VscrollChange {
        if self == next {
            return VscrollChange::Unchanged;
        }
        match (self, next) {
            (Self::ShiftContentUp { pixels: prev }, Self::ShiftContentUp { pixels: curr }) => {
                // `pixel_y` moves by `(-curr) - (-prev) = prev - curr`.
                let delta = i64::from(prev) - i64::from(curr);
                match std::num::NonZeroI64::new(delta) {
                    Some(shift) => VscrollChange::ContentShift(shift),
                    None => VscrollChange::Unchanged,
                }
            }
            _ => VscrollChange::ViewportGeometryChanged,
        }
    }
}

/// Typed difference between two windows' [`VscrollMode`] values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VscrollChange {
    Unchanged,
    /// Guaranteed GUI non-minibuffer vertical content shift in pixels
    /// (`new_row0_y - old_row0_y = prev.pixels - curr.pixels`).
    ContentShift(std::num::NonZeroI64),
    /// Mode switched or `ShrinkViewport` vscroll changed; sets `other_changed`.
    ViewportGeometryChanged,
}

impl VscrollChange {
    pub const fn is_unchanged(self) -> bool {
        matches!(self, Self::Unchanged)
    }

    pub const fn content_shift_px(self) -> Option<std::num::NonZeroI64> {
        match self {
            Self::ContentShift(shift) => Some(shift),
            Self::Unchanged | Self::ViewportGeometryChanged => None,
        }
    }
}

/// Snapshot of the layout inputs that, if changed, force a window's retained
/// matrix to be dropped (spec §4.2 window-level escalation list).
///
/// Phase 0a captures the geometry/window inputs that already exist on
/// [`WindowParams`]. Phase 0b/1 adds the neovm-core source-of-truth signals
/// (`chars`/`props`/`overlay` modified ticks + `face_change_count`). Any move
/// of these — or of geometry/window_start — escalates a window out of the
/// cursor-only fast path to a full rebuild ([`Self::cursor_only_eligible`]).
///
/// `PartialEq` is the reuse predicate: two keys are equal iff EVERY layout input
/// is identical. f32 fields compare bitwise-exactly — for an unchanged frame the
/// values are recomputed from identical inputs, so they are bit-identical; any
/// real geometry/metric change makes them differ and forces a full rebuild.
///
/// What actually moved between two layout keys.
///
/// The fast-path predicates were written as "clone the previous key, align the
/// fields this path tolerates, compare". The trick is a good one -- a field
/// ADDED to the key escalates by default, which is the safe direction -- but
/// it left every guard reading an anonymous pile of booleans, with no name for
/// the case that matters most. Four bugs in one day came from a guard
/// justified by MOTION being evaluated when nothing had moved: two scroll
/// bails, a cursor-row identity, and a displayed-column refusal.
///
/// Naming the delta makes "nothing moved" something a new guard has to think
/// about rather than something it falls through. `other` keeps the
/// align-and-compare trick, so a new key field still escalates until someone
/// deliberately accounts for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowDelta {
    /// Point moved. NOT on its own a reason to relay anything.
    pub point_moved: bool,
    /// Buffer text changed -- the chars tick, or the size that follows it.
    pub text_changed: bool,
    /// Text properties changed (font-lock refontifying the edited region).
    pub properties_changed: bool,
    /// The overlay SET changed. Keyed on the content digest, not the tick, so
    /// tooling that rebuilds an identical set does not count as a change --
    /// see `RetainedWindowKey::overlay_digest`.
    pub overlays_changed: bool,
    /// The visible region moved.
    pub window_start_moved: bool,
    /// Vertical pixel scroll (`vscroll`) change, typed by shiftability.
    pub vscroll_change: VscrollChange,
    /// Anything else in the key: geometry, faces, display variables, the
    /// wrap and tab settings, selection. The catch-all is what makes a newly
    /// added field safe by default.
    pub other_changed: bool,
}

impl WindowDelta {
    /// Decompose the difference between two keys.
    pub fn between(prev: &RetainedWindowKey, curr: &RetainedWindowKey) -> Self {
        let mut aligned = prev.clone();
        aligned.point = curr.point;
        aligned.chars_modified_tick = curr.chars_modified_tick;
        aligned.buffer_size = curr.buffer_size;
        aligned.props_modified_tick = curr.props_modified_tick;
        // The TICK is aligned away everywhere; `overlay_digest` is the field
        // that decides, so an identical rebuild is not a change.
        aligned.overlay_modified_tick = curr.overlay_modified_tick;
        aligned.overlay_digest = curr.overlay_digest;
        aligned.face_overlay_coverage = curr.face_overlay_coverage;
        aligned.window_start = curr.window_start;
        let vscroll_change = prev.vscroll.delta_to(curr.vscroll);
        if matches!(vscroll_change, VscrollChange::ContentShift(_)) {
            aligned.vscroll = curr.vscroll;
            // Visible capacity includes the fractional pixel offset (`vscroll`);
            // all physical dimensions and row heights remain compared below.
            aligned.viewport_rows = curr.viewport_rows;
        }
        // Category and overlay-arrow symbols share this counter. A point-only
        // wake keeps the current glyphs: GNU `Fput` sets no redisplay flag
        // (fns.c:2729-2737) and `try_cursor_movement` reuses the matrix
        // (xdisp.c:19867-19902). `body_redisplay` stays out of this list, so
        // `force-window-update` still escalates. An overlay-arrow string or
        // bitmap that moves only this counter is the same reuse until another
        // unaligned field wakes a full layout (xdisp.c:17098-17135).
        aligned.symbol_property_revision = curr.symbol_property_revision;
        Self {
            point_moved: prev.point != curr.point,
            text_changed: prev.chars_modified_tick != curr.chars_modified_tick
                || prev.buffer_size != curr.buffer_size,
            properties_changed: prev.props_modified_tick != curr.props_modified_tick,
            overlays_changed: prev.overlay_digest != curr.overlay_digest,
            window_start_moved: prev.window_start != curr.window_start,
            vscroll_change,
            other_changed: aligned != *curr,
        }
    }

    /// Nothing about this window changed at all -- not even point.
    pub fn is_still(self) -> bool {
        !self.point_moved && self.only_point_moved_at_most()
    }

    /// Nothing changed except possibly point: the retained body is verbatim
    /// reusable.
    pub fn only_point_moved_at_most(self) -> bool {
        !self.text_changed
            && !self.properties_changed
            && !self.overlays_changed
            && !self.window_start_moved
            && self.vscroll_change.is_unchanged()
            && !self.other_changed
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RetainedWindowKey {
    /// Fontset rules can change without touching buffer, face, or display ticks.
    pub fontset_generation: u64,
    pub prefixes: neovm_core::window::LayoutPrefixInputs,
    pub invisibility: neovm_core::window::LayoutInvisibilityInput,
    pub char_table_revision: neovm_core::window::CharTableLayoutRevision,
    pub symbol_property_revision: neovm_core::emacs_core::symbol::SymbolPropertyRevision,
    pub display_table: neovm_core::window::LayoutDisplayTableInput,
    /// Generation of asynchronously decoded media (see
    /// `Context::invalidate_media`). An image that finishes decoding changes
    /// none of the buffer ticks or geometry below, so without this term the
    /// window kept reusing the matrix that captured the image's 1x1 `Pending`
    /// placeholder and every async-decoded buffer image stayed one pixel.
    pub media_generation: u64,
    /// Explicit body-redisplay revision for this window and its buffer
    /// (`force-window-update`, see `neovm_core::window::BodyRedisplayRevision`).
    ///
    /// A Lisp caller can mutate an image/display spec in place and then ask for
    /// a forced redisplay; no buffer tick, face counter, or media generation
    /// moves (GNU's `image-flush` of a freshly mutated spec need not invalidate
    /// the catalog entry for the *old* source), so without this term the
    /// retained key matched and the stale body rows were reused. Kept separate
    /// from `media_generation` (async decode) and from the generic
    /// `redisplay_generation` (which also moves for chrome/menu-only work and
    /// must not relayout text).
    pub body_redisplay: neovm_core::window::BodyRedisplayRevision,
    pub buffer_id: u64,
    pub window_start: i64,
    pub point: i64,
    /// Effective line-number semantics baked into the retained left margin.
    /// Unlike a generic display-variable generation, this typed value also
    /// declares how bare point motion invalidates body glyphs.
    pub display_line_numbers: DisplayLineNumbersMode,
    pub buffer_begv: i64,
    pub buffer_size: i64,
    pub(crate) partition: WindowPartitionSignature,
    pub hscroll: i32,
    pub vscroll: VscrollMode,
    pub wrap_mode: LineWrapMode,
    pub word_wrap: bool,
    pub word_wrap_policy: neovm_core::window::WordWrapPolicy,
    /// The buffer's paragraph direction at layout time (GNU
    /// `it->paragraph_embedding`). Changing it changes every row's visual
    /// order and alignment, so retained rows must not be reused across it.
    pub bidi_paragraph_directions: crate::bidi::ParagraphDirections,
    pub tab_width: i32,
    pub char_width: f32,
    pub char_height: f32,
    /// Graphical-connection font minimum; `None` when the frame has no
    /// graphical connection (GNU `FRAME_SMALLEST_FONT_HEIGHT` exists only for
    /// window-system displays, src/frame.h:1831).
    pub smallest_opened_font_height: Option<u32>,
    pub glyph_matrix_row_scale: std::num::NonZeroU32,
    pub glyph_matrix_rows: Option<usize>,
    pub font_pixel_size: f32,
    // --- Additional layout-affecting inputs (adversarial-review fixes). These
    // are read fresh from buffer-locals / window state each frame but do NOT
    // bump any of the four ticks below; a change must still force a full rebuild,
    // so they live in the key and the derived PartialEq compares them.
    /// `line-spacing` extra pixels per row; changes row height + window_end.
    pub extra_line_spacing: f32,
    /// Effective `overline-margin`; changes row height + window_end.
    pub overline_margin: crate::types::OverlineMargin,
    /// GNU `default_line_pixel_height` (`src/xdisp.c:1595-1624`): frame line
    /// height plus resolved buffer/default/frame `line-spacing` in pixels.
    /// Drives `ScrollMargin::pixels` on cursor-only replay.
    pub default_line_pixel_height: i64,
    /// `selective-display`; hides/shows lines past a column.
    pub selective_display: i32,
    /// Whether this is the frame's Lisp-selected window.
    pub selected: bool,
    /// `scroll-margin` resolved through `maximum-scroll-margin` (GNU
    /// `window_scroll_margin`). A point move into either margin forces a full
    /// layout so redisplay can scroll; the cursor-only path never re-derives
    /// `window_start`. Kept in the key so changing either variable also
    /// invalidates the retained body.
    pub scroll_margin: neovm_core::window::ScrollMargin,
    /// Row capacity of the physical viewport (GNU
    /// `window_box_height / frame_line_height`), independent of how many rows
    /// a near-end-of-buffer walk actually emitted. The scroll margins are
    /// computed from this capacity, never from the emitted row count.
    pub viewport_rows: usize,
    /// Physical cursor ownership and active-vs-inactive cursor presentation.
    /// This can differ from `selected` while the cursor is in the echo area.
    pub cursor_role: crate::types::WindowCursorRole,
    /// Resolved physical cursor shape and bar thickness (`set-window-cursor-type`,
    /// `cursor-type`, `cursor-in-non-selected-windows`, frame `cursor-type`).
    /// Must invalidate retained cursors and window skips when the effective
    /// cursor appearance changes.
    pub cursor_kind: neomacs_display_protocol::frame_glyphs::CursorKind,
    pub cursor_bar_width: neomacs_display_protocol::cursor::CursorBarWidth,
    pub cursor_follow_glyph: bool,
    /// `show-trailing-whitespace` + the resolved background color.
    pub show_trailing_whitespace: bool,
    pub trailing_ws_bg: u32,
    /// Effective `nobreak-char-display` + `nobreak-char-ascii-display` policy;
    /// changes special-character rendering.
    pub nobreak_char_display: NobreakDisplayMode,
    pub glyphless_char_fg: u32,
    /// `indicate-empty-lines` controls empty-line fringe glyphs baked into
    /// reused rows. Physical fringe allocation lives in `partition`.
    pub indicate_empty_lines: i32,
    /// `line-prefix` / `wrap-prefix` (prepended glyphs on each line / wrap).
    pub line_prefix: Vec<u8>,
    pub wrap_prefix: Vec<u8>,
    /// Buffer multibyteness; char→byte mapping (window_end_byte) + char widths
    /// flip on `set-buffer-multibyte`.
    pub is_multibyte: bool,
    /// neovm-core per-buffer character-modification tick (spec §4.2 signal,
    /// chars). Any move means the buffer text changed → not cursor-only.
    pub chars_modified_tick: i64,
    /// Per-buffer text-property tick (face/display/invisible/composition; spec
    /// §4.2 (A)). Catches `put-text-property`, fontification, prettify-symbols.
    pub props_modified_tick: i64,
    /// Per-buffer overlay tick (spec §4.2 (B)). Catches hl-line, show-paren,
    /// region, flymake/lsp, iedit — any of which co-moves with the cursor.
    pub overlay_modified_tick: i64,
    /// Content digest of the buffer's overlays (span + whole property list).
    /// The tick above says an overlay was TOUCHED; this says whether the set
    /// actually differs. Tooling rebuilds identical overlays constantly -- an
    /// LSP client re-creates its diagnostics on every change -- and without
    /// this every such rebuild forces a full relayout of the window.
    pub overlay_digest: u64,
    /// Numeric coverage only; no Lisp objects survive a layout/GC boundary.
    pub(crate) face_overlay_coverage: FaceOverlayCoverage,
    /// Per-buffer snapshot of active overlay arrows targeting `buffer_id`
    /// (GNU `overlay_arrows_changed_p`, `src/xdisp.c:17098-17135`). Invalidates
    /// windows whose own arrows appear, move, change string/bitmap, or clear
    /// without waking unrelated windows via `display_var_change_count`.
    pub(crate) overlay_arrows: Vec<crate::display_overlay_arrow::OverlayArrowKeyEntry>,
    /// Global face-subsystem change counter (spec §4.2 (C)). Catches
    /// `set-face-attribute` / theme load / face-remap that mutate pixels with
    /// no buffer tick.
    pub face_change_count: u64,
    /// Per-buffer fail-closed structural fingerprint of body-affecting display
    /// variables (`#18859`). Isolates windows on unrelated buffers from global
    /// counter churn and catches in-place container mutations (`delete`,
    /// `setcar`/`setcdr`, `aset`).
    pub display_vars: neovm_core::window::DisplayVarFingerprint,
    /// Per-window fail-closed structural fingerprint of `window.display_table`
    /// (`set-window-display-table` + in-place `aset` / glyph-vector edits).
    pub window_display_table: neovm_core::window::DisplayVarFingerprint,
    /// Per-buffer fail-closed structural fingerprint of `face-remapping-alist`
    /// (catches both rebindings and in-place `setcar`/`setcdr` without storing
    /// raw unrooted `Value::bits()`).
    pub face_remapping_alist: neovm_core::window::DisplayVarFingerprint,
}

/// GNU `gui_set_line_spacing` (`src/frame.c:5516-5570`): convert a frame's
/// `line-spacing` parameter into `f->extra_line_spacing` pixels.
fn frame_extra_line_spacing_px(val: neovm_core::emacs_core::Value, base_line_height: i64) -> i64 {
    if val.is_nil() {
        return 0;
    }
    if let Some(n) = val.as_fixnum() {
        return if (0..=i32::MAX as i64).contains(&n) {
            n
        } else {
            0
        };
    }
    if let Some(f) = val.as_float() {
        if f.is_finite() && f >= 0.0 {
            return (f * base_line_height as f64) as i64;
        }
        return 0;
    }
    if val.is_cons() {
        let above = val.cons_car();
        let below = val.cons_cdr();
        if let (Some(a), Some(b)) = (above.as_fixnum(), below.as_fixnum()) {
            if (0..=i32::MAX as i64).contains(&a) && (0..=i32::MAX as i64).contains(&b) {
                return a.saturating_add(b);
            }
        } else if let (Some(a), Some(b)) = (above.as_float(), below.as_float())
            && a.is_finite()
            && b.is_finite()
            && a >= 0.0
            && b >= 0.0
        {
            return ((a + b) * base_line_height as f64) as i64;
        }
    }
    0
}

/// GNU `default_line_pixel_height` (`src/xdisp.c:1595-1624`):
/// `FRAME_LINE_HEIGHT` plus buffer `line-spacing` (or its default when the
/// buffer value is `nil`), falling back to the frame's `extra_line_spacing`.
pub(crate) fn default_line_pixel_height(
    char_height: f32,
    window_id: neovm_core::window::WindowId,
    buffer_id: neovm_core::buffer::BufferId,
    evaluator: &neovm_core::emacs_core::Context,
) -> i64 {
    let base = char_height.round().max(1.0) as i64;
    let Some(buffer) = evaluator.buffer_manager().get(buffer_id) else {
        return base;
    };
    let line_spacing_sym = crate::neovm_bridge::LayoutVar::LineSpacing.sym_id();
    let val = buffer
        .buffer_local_value_id(line_spacing_sym)
        .filter(|v| !v.is_nil())
        .or_else(|| {
            evaluator
                .buffer_default_value_fixed(&crate::fixed_symbols::LINE_SPACING)
                .filter(|v| !v.is_nil())
        });
    let extra = if let Some(val) = val {
        if let Some(n) = val.as_fixnum() {
            if (0..=i32::MAX as i64).contains(&n) {
                n
            } else {
                0
            }
        } else if let Some(f) = val.as_float() {
            if f.is_finite() {
                let addon = (f * base as f64 + 0.5) as i64;
                addon.max(0)
            } else {
                0
            }
        } else {
            0
        }
    } else {
        evaluator
            .frame_manager()
            .find_window_frame_id(window_id)
            .and_then(|fid| evaluator.frame_manager().get(fid))
            .and_then(|frame| frame.known_parameter(neovm_core::window::FrameParam::LineSpacing))
            .map_or(0, |frame_val| frame_extra_line_spacing_px(frame_val, base))
    };
    base.saturating_add(extra).max(1)
}

impl RetainedWindowKey {
    /// Row contents are independent of their viewport start and pixel offset.
    /// Keep every source, font, window-policy and geometry invalidator intact.
    pub(crate) fn row_content_eligible(previous: &Self, current: &Self) -> bool {
        let mut placed = current.clone();
        placed.window_start = previous.window_start;
        placed.vscroll = previous.vscroll;
        // Visible capacity includes the fractional pixel offset. It bounds
        // foreground scroll margins, but does not change intrinsic row content.
        // Keep its comparison in the ordinary cursor-only/whole-matrix gate.
        placed.viewport_rows = previous.viewport_rows;
        Self::cursor_only_eligible(previous, &placed)
    }

    /// Structural equality for debug assertions, treating two
    /// `DisplayVarFingerprint::Uncacheable` fields as matching (their normal
    /// `PartialEq` intentionally fails closed so uncacheable buffers never hit).
    #[cfg(debug_assertions)]
    pub(crate) fn same_inputs_for_debug_assert(&self, other: &Self) -> bool {
        use neovm_core::window::DisplayVarFingerprint;
        let same_fp = |a: DisplayVarFingerprint, b: DisplayVarFingerprint| match (a, b) {
            (DisplayVarFingerprint::Uncacheable, DisplayVarFingerprint::Uncacheable) => true,
            _ => a == b,
        };
        if !same_fp(self.display_vars, other.display_vars)
            || !same_fp(self.window_display_table, other.window_display_table)
            || !same_fp(self.face_remapping_alist, other.face_remapping_alist)
        {
            return false;
        }
        let mut lhs = self.clone();
        let mut rhs = other.clone();
        lhs.display_vars = DisplayVarFingerprint::Cached(0);
        rhs.display_vars = DisplayVarFingerprint::Cached(0);
        lhs.window_display_table = DisplayVarFingerprint::Cached(0);
        rhs.window_display_table = DisplayVarFingerprint::Cached(0);
        lhs.face_remapping_alist = DisplayVarFingerprint::Cached(0);
        rhs.face_remapping_alist = DisplayVarFingerprint::Cached(0);
        lhs == rhs
    }

    /// Snapshot the layout inputs from the resolved window params for this pass,
    /// reading the per-buffer invalidation ticks + global face counter from the
    /// evaluator. A missing buffer falls back to zero ticks (it will not match a
    /// real retained key, so it harmlessly forces a full rebuild).
    pub(crate) fn from_params(
        p: &WindowParams,
        layout_box: WindowLayoutBox,
        evaluator: &neovm_core::emacs_core::Context,
    ) -> Self {
        #[cfg(test)]
        RETAINED_WINDOW_KEY_BUILDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self::from_params_uncounted(p, layout_box, evaluator)
    }

    /// Same as [`Self::from_params`] without incrementing the test-only
    /// `RETAINED_WINDOW_KEY_BUILDS` probe (used by debug assertions).
    pub(crate) fn from_params_uncounted(
        p: &WindowParams,
        layout_box: WindowLayoutBox,
        evaluator: &neovm_core::emacs_core::Context,
    ) -> Self {
        // Read buffer_size FRESH (same accessor as WindowParams, neovm_bridge.rs)
        // alongside the ticks, so the key is internally consistent: if Lisp edits
        // the buffer mid-render (after window params were captured), the fresh
        // chars tick + fresh buffer_size both reflect it and the edit/full path
        // sees a correct delta (adversarial-review Phase A staleness fix).
        let (
            chars_modified_tick,
            props_modified_tick,
            overlay_modified_tick,
            is_multibyte,
            buffer_size,
            overlay_digest,
        ) = evaluator
            .buffer_manager()
            .get(neovm_core::buffer::BufferId(p.buffer_id))
            .map(|buffer| {
                (
                    buffer.chars_modified_tick(),
                    buffer.props_modified_tick(),
                    buffer.overlay_modified_tick(),
                    buffer.get_multibyte(),
                    buffer.point_max_char_pos().get() as i64,
                    // The retained-window key compares across a moving
                    // window_start, so it needs a range-independent digest.
                    // The window-range digest is for the layout view itself;
                    // making this key range-scoped would disable scroll and
                    // prepared-viewport replay (offscreen_row_test).
                    buffer.overlay_content_digest(),
                )
            })
            .unwrap_or((0, 0, 0, false, p.buffer_size, 0));
        Self {
            fontset_generation: neovm_core::emacs_core::fontset::fontset_generation(),
            media_generation: evaluator.media_generation(),
            body_redisplay: evaluator.body_redisplay_revision(
                neovm_core::window::WindowId(p.window_id as u64),
                neovm_core::buffer::BufferId(p.buffer_id),
            ),
            char_table_revision: neovm_core::window::current_char_table_layout_revision(),
            symbol_property_revision:
                neovm_core::emacs_core::symbol::SymbolPropertyRevision::current(),
            display_table: evaluator
                .layout_display_table_input(neovm_core::buffer::BufferId(p.buffer_id))
                .unwrap_or_default(),
            prefixes: evaluator
                .layout_prefix_inputs(neovm_core::buffer::BufferId(p.buffer_id))
                .unwrap_or_default(),
            invisibility: evaluator
                .layout_invisibility_input(neovm_core::buffer::BufferId(p.buffer_id))
                .unwrap_or_default(),
            buffer_id: p.buffer_id,
            window_start: p.window_start,
            point: p.point,
            display_line_numbers: p.display_line_numbers,
            buffer_begv: p.buffer_begv,
            buffer_size,
            partition: WindowPartitionSignature::from_layout_box(layout_box),
            hscroll: p.hscroll,
            vscroll: VscrollMode::from_window_params(p.vscroll, p.window_system, p.is_minibuffer()),
            wrap_mode: p.wrap_mode,
            word_wrap: p.word_wrap,
            word_wrap_policy: p.word_wrap_policy.clone(),
            bidi_paragraph_directions: p.bidi_paragraph_directions,
            tab_width: p.tab_width,
            char_width: p.char_width,
            char_height: p.char_height,
            smallest_opened_font_height: p.smallest_opened_font_height,
            glyph_matrix_row_scale: p.glyph_matrix_row_scale,
            glyph_matrix_rows: p.glyph_matrix_rows,
            font_pixel_size: p.font_pixel_size,
            extra_line_spacing: p.extra_line_spacing,
            overline_margin: p.overline_margin,
            default_line_pixel_height: default_line_pixel_height(
                p.char_height,
                neovm_core::window::WindowId(p.window_id as u64),
                neovm_core::buffer::BufferId(p.buffer_id),
                evaluator,
            ),
            selective_display: p.selective_display,
            selected: p.selected,
            scroll_margin: p.scroll_margin,
            viewport_rows:
                crate::buffer_source::window_geometry::BufferWindowGeometryRequest::viewport_rows(
                    p,
                    &layout_box,
                ),
            cursor_role: p.cursor_role,
            cursor_kind: p.cursor_kind,
            cursor_bar_width: p.cursor_bar_width,
            cursor_follow_glyph: p.cursor_follow_glyph,
            show_trailing_whitespace: p.show_trailing_whitespace,
            trailing_ws_bg: p.trailing_ws_bg,
            nobreak_char_display: p.nobreak_char_display,
            glyphless_char_fg: p.glyphless_char_fg,
            indicate_empty_lines: p.indicate_empty_lines,
            line_prefix: p.line_prefix.clone(),
            wrap_prefix: p.wrap_prefix.clone(),
            is_multibyte,
            chars_modified_tick,
            props_modified_tick,
            overlay_modified_tick,
            overlay_digest,
            face_overlay_coverage: evaluator
                .buffer_manager()
                .get(neovm_core::buffer::BufferId(p.buffer_id))
                .map(FaceOverlayCoverage::capture)
                .unwrap_or_default(),
            overlay_arrows: crate::display_overlay_arrow::capture_overlay_arrow_key(
                evaluator,
                neovm_core::buffer::BufferId(p.buffer_id),
                p.window_system,
                p.left_fringe_width,
            ),
            face_change_count: evaluator.face_change_count(),
            display_vars: evaluator
                .buffer_display_var_fingerprint(neovm_core::buffer::BufferId(p.buffer_id)),
            window_display_table: evaluator.window_display_table_fingerprint_by_window(
                neovm_core::window::WindowId(p.window_id as u64),
            ),
            face_remapping_alist: evaluator
                .buffer_face_remapping_alist_fingerprint(neovm_core::buffer::BufferId(p.buffer_id)),
        }
    }

    /// Whether a window may take the cursor-only fast path this frame: every
    /// layout input is identical to the retained (`prev`) key EXCEPT possibly
    /// `point`. This covers BOTH a cursor move (point differs, re-decorate the
    /// cursor) AND a no-change re-layout (point equal — e.g. a non-edited window
    /// in a multi-window frame, which must reuse its body verbatim instead of
    /// full-rebuilding; re-decorating the cursor at the same point is a no-op).
    /// Any tick/geometry/window_start move escalates to full (the buffer text,
    /// properties, overlays, faces, or the viewport changed, so the retained body
    /// rows are no longer trustworthy).
    pub fn cursor_only_eligible(prev: &Self, curr: &Self) -> bool {
        if !Self::trailing_whitespace_unchanged_by_point_motion(prev, curr) {
            return false;
        }
        // Nothing moved except possibly point.
        //
        // Note what this now tolerates that it did not before: an overlay set
        // rebuilt identically. This predicate compared the raw
        // `overlay_modified_tick`, while `edit_eligible` compared the digest,
        // so the same identical rebuild was a change to one path and a
        // non-change to the other. That inconsistency was invisible while the
        // two predicates were written as separate field-alignment recipes;
        // saying "the overlay SET changed" once makes it impossible.
        WindowDelta::between(prev, curr).only_point_moved_at_most()
    }

    /// Highlighting suppresses the whitespace run ending at point. A moved
    /// point can therefore change body faces despite unchanged source text.
    /// GNU likewise refuses these shortcuts with show-trailing-whitespace
    /// (xdisp.c:19880,21804); unchanged-point body reuse remains safe here.
    pub(crate) fn trailing_whitespace_unchanged_by_point_motion(prev: &Self, curr: &Self) -> bool {
        !curr.show_trailing_whitespace || prev.point == curr.point
    }

    /// Whether a window whose GNU redisplay hooks report
    /// `gnu_window_needs_no_redisplay` (`src/xdisp.c:14213-14231`, `:20479`)
    /// may keep its previously presented matrix and chrome untouched.
    ///
    /// Checks every structural, geometry (outer/dividers/margins/fringes/
    /// scrollbars), buffer-content, face, font, and per-window/per-buffer
    /// invalidator while intentionally tolerating global/default display-var
    /// and chrome-height estimate differences that GNU does not apply to an
    /// unmarked window until a subsequent force/edit/face-change/redraw.
    pub(crate) fn gnu_no_redisplay_eligible(prev: &Self, curr: &Self) -> bool {
        prev.buffer_id == curr.buffer_id
            && prev.window_start == curr.window_start
            && prev.point == curr.point
            && prev.buffer_begv == curr.buffer_begv
            && prev.buffer_size == curr.buffer_size
            && prev.partition.outer_and_non_chrome_match(curr.partition)
            && prev.hscroll == curr.hscroll
            && prev.vscroll == curr.vscroll
            && prev.selected == curr.selected
            && prev.cursor_role == curr.cursor_role
            && prev.cursor_kind == curr.cursor_kind
            && prev.cursor_bar_width == curr.cursor_bar_width
            && prev.cursor_follow_glyph == curr.cursor_follow_glyph
            && prev.face_change_count == curr.face_change_count
            && prev.fontset_generation == curr.fontset_generation
            && prev.media_generation == curr.media_generation
            && prev.body_redisplay == curr.body_redisplay
            && prev.char_width.to_bits() == curr.char_width.to_bits()
            && prev.char_height.to_bits() == curr.char_height.to_bits()
            && prev.smallest_opened_font_height == curr.smallest_opened_font_height
            && prev.glyph_matrix_row_scale == curr.glyph_matrix_row_scale
            && prev.glyph_matrix_rows == curr.glyph_matrix_rows
            && prev.font_pixel_size.to_bits() == curr.font_pixel_size.to_bits()
            && prev.is_multibyte == curr.is_multibyte
            && prev.chars_modified_tick == curr.chars_modified_tick
            && prev.props_modified_tick == curr.props_modified_tick
            && prev.overlay_modified_tick == curr.overlay_modified_tick
            && prev.overlay_arrows == curr.overlay_arrows
            && prev.window_display_table == curr.window_display_table
            && prev.face_remapping_alist == curr.face_remapping_alist
    }

    /// Whether a window may take the pure-scroll fast path: every layout input is
    /// identical to the retained (`prev`) key EXCEPT `window_start` (which moved)
    /// and `point` (which may follow the scroll). Any tick/geometry/face move
    /// escalates to a full rebuild. Whether the scroll is by WHOLE rows is decided
    /// separately against the retained matrix ([`RetainedWindowMatrix::scroll_replay`]).
    pub fn scroll_eligible(prev: &Self, curr: &Self) -> bool {
        if !Self::trailing_whitespace_unchanged_by_point_motion(prev, curr) {
            return false;
        }
        let delta = WindowDelta::between(prev, curr);
        // The visible region moved (by line start and/or GUI vertical pixel
        // offset) and nothing else did.
        (delta.window_start_moved || delta.vscroll_change.content_shift_px().is_some())
            && !delta.text_changed
            && !delta.properties_changed
            && !delta.overlays_changed
            && !delta.other_changed
    }

    /// Whether a window may take the localized-edit fast path: the CHARS tick
    /// (a plain text edit) and/or the PROPS tick (a text-property write —
    /// font-lock re-fontifying the edited region) moved, while overlay/face
    /// ticks, window_start, and geometry are all unchanged. Property changes
    /// are covered because they feed the same unchanged-region accumulator as
    /// char edits (GNU BUF_COMPUTE_UNCHANGED parity, textprop.c), so the
    /// dirty span bounds BOTH kinds of damage; GNU's try_window_id likewise
    /// proceeds through property changes and hard-bails only on overlay
    /// modiff (xdisp.c GIVE_UP 200). An overlay/face move still escalates to
    /// a full rebuild. `point` may also move with the edit.
    pub fn edit_eligible(prev: &Self, curr: &Self) -> bool {
        // Even an unchanged numeric point can change which source endpoint it
        // suppresses when an edit above shifts a reused row. GNU try_window_id
        // refuses this shortcut outright with trailing whitespace (xdisp:22653).
        if curr.show_trailing_whitespace {
            return false;
        }
        let delta = WindowDelta::between(prev, curr);
        // Something about the TEXT changed -- characters or properties -- and
        // nothing else did. An unchanged buffer is the cursor-only path's
        // business, not this one's.
        //
        // The buffer SIZE follows a char edit, so it counts as text rather
        // than as an escalation; `buffer_begv` does not, so a narrowing change
        // still lands in `other_changed`. The overlay TICK may move freely
        // because `overlays_changed` is keyed on the content digest: GNU has
        // to give up on any overlay modification (xdisp.c:22598 GIVE_UP (200))
        // because `OVERLAY_MODIFF` is its only signal and it has no per-window
        // retained key to hang a digest on.
        (delta.text_changed || delta.properties_changed)
            && !delta.overlays_changed
            && !delta.window_start_moved
            && delta.vscroll_change.is_unchanged()
            && !delta.other_changed
    }

    /// Whether a window may take the combined bottom-edit + forward-scroll /
    /// GUI `vscroll` replay path (mutually exclusive with [`Self::edit_eligible`]
    /// and [`Self::scroll_eligible`]).
    ///
    /// Returns `Some(vscroll_shift)` when text/properties changed alongside a
    /// `window_start` move and/or `VscrollChange::ContentShift` on a GUI
    /// `ShiftContentUp` window with no other key changes, no trailing
    /// whitespace, no `selective-display`, no `display-line-numbers`, and zero
    /// `scroll-margin`.
    pub(crate) fn edit_scroll_eligible(
        prev: &Self,
        curr: &Self,
    ) -> Option<Option<std::num::NonZeroI64>> {
        if curr.show_trailing_whitespace
            || curr.selective_display != 0
            || !curr.scroll_margin.is_zero()
            || curr.display_line_numbers.enabled()
            || matches!(curr.vscroll, VscrollMode::ShrinkViewport { .. })
        {
            return None;
        }
        let delta = WindowDelta::between(prev, curr);
        let vscroll_shift = match delta.vscroll_change {
            VscrollChange::Unchanged => None,
            VscrollChange::ContentShift(shift) => Some(shift),
            VscrollChange::ViewportGeometryChanged => return None,
        };
        if !(delta.text_changed || delta.properties_changed)
            || delta.overlays_changed
            || delta.other_changed
            || !(delta.window_start_moved || vscroll_shift.is_some())
        {
            return None;
        }
        Some(vscroll_shift)
    }

    /// The names of every field that differs between two keys — the
    /// diagnostic behind a declined fast path (`RUST_LOG=neomacs_layout_engine=debug`).
    pub(crate) fn differing_fields(&self, other: &Self) -> Vec<&'static str> {
        macro_rules! diff {
            ($($field:ident),* $(,)?) => {{
                let mut out = Vec::new();
                $( if self.$field != other.$field { out.push(stringify!($field)); } )*
                out
            }};
        }
        diff!(
            fontset_generation,
            prefixes,
            invisibility,
            char_table_revision,
            symbol_property_revision,
            display_table,
            media_generation,
            buffer_id,
            window_start,
            point,
            display_line_numbers,
            buffer_begv,
            buffer_size,
            partition,
            hscroll,
            vscroll,
            wrap_mode,
            word_wrap,
            word_wrap_policy,
            tab_width,
            char_width,
            char_height,
            smallest_opened_font_height,
            glyph_matrix_row_scale,
            glyph_matrix_rows,
            font_pixel_size,
            extra_line_spacing,
            overline_margin,
            default_line_pixel_height,
            selective_display,
            selected,
            cursor_role,
            cursor_kind,
            cursor_bar_width,
            cursor_follow_glyph,
            show_trailing_whitespace,
            trailing_ws_bg,
            nobreak_char_display,
            glyphless_char_fg,
            indicate_empty_lines,
            line_prefix,
            wrap_prefix,
            is_multibyte,
            chars_modified_tick,
            props_modified_tick,
            overlay_modified_tick,
            overlay_digest,
            face_overlay_coverage,
            overlay_arrows,
            face_change_count,
            display_vars,
            window_display_table,
            face_remapping_alist,
        )
    }
}

/// Recorded overlay-start bound when a [`RetainedWindowMatrix`] was committed.
///
/// Used by partial-dirty prefix queries to prove that no overlay overlapped a
/// reused leading prefix `[start, reached_end)` at commit time even when
/// overlays later changed (e.g., an EOB cursor overlay moved or was deleted).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecordedOverlayStartBound {
    /// Overlay state was not captured (e.g. synthetic or prepared matrix);
    /// fail closed whenever `overlay_modified_tick` changed.
    Unknown,
    /// Buffer had zero overlays when this matrix was committed.
    NoOverlays,
    /// Every overlay in the buffer when this matrix was committed started at
    /// or after this 1-based Lisp char position.
    AllAtOrAfter(neovm_core::buffer::LispCharPos1),
}

impl RecordedOverlayStartBound {
    pub(crate) fn capture(buffer: &neovm_core::buffer::Buffer) -> Self {
        let overlays = buffer.overlays();
        if overlays.is_empty() {
            return Self::NoOverlays;
        }
        let mut min_start: Option<neovm_core::buffer::LispCharPos1> = None;
        for overlay in overlays.overlays_in_gnu_lists_order() {
            let Some(start_byte) = overlays.overlay_start_emacs_byte_pos(overlay) else {
                return Self::Unknown;
            };
            let start_lisp = buffer
                .emacs_byte_pos_to_char_pos_clamped(start_byte)
                .to_lisp();
            min_start = Some(match min_start {
                Some(prev) => prev.min(start_lisp),
                None => start_lisp,
            });
        }
        match min_start {
            Some(pos) => Self::AllAtOrAfter(pos),
            None => Self::NoOverlays,
        }
    }

    pub(crate) fn proves_no_overlay_before(self, limit: neovm_core::buffer::LispCharPos1) -> bool {
        match self {
            Self::Unknown => false,
            Self::NoOverlays => true,
            Self::AllAtOrAfter(min_start) => min_start >= limit,
        }
    }

    /// Conservatively combine two overlay-start bounds (for example when a
    /// scroll replay carries retained rows from an earlier generation while
    /// remeasuring rows affected by changed face overlays).
    pub(crate) fn combine_conservative(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
            (Self::NoOverlays, rhs) => rhs,
            (lhs, Self::NoOverlays) => lhs,
            (Self::AllAtOrAfter(a), Self::AllAtOrAfter(b)) => Self::AllAtOrAfter(a.min(b)),
        }
    }
}

/// One window's retained layout, owned across cycles by `LayoutEngine`.
///
/// Committed at the accepted `break` only — never on a retry-loop `continue`
/// (mini/tab-bar resize), an exhaustion snapshot, or a zero-row pass. Phase
/// 0a writes it; nothing reads it yet.
#[derive(Clone, Debug)]
pub struct RetainedWindowMatrix {
    /// The last clean pass's per-window matrix (the GNU "current matrix" analog).
    pub matrix: SealedGlyphMatrix,
    /// Snapshot of every layout input for the reuse predicate.
    pub key: RetainedWindowKey,
    /// GNU accuracy stamped after callbacks at the accepted whole-frame seal.
    /// This is independent of the original `key` used for actual row reuse.
    /// Synthetic matrices carry no accepted GNU accuracy.
    pub gnu_accuracy: Option<neovm_core::window::GnuWindowAccuracy>,
    /// Reuse gate; only `Valid` matrices may be reused (Phases 1+).
    pub validity: MatrixValidity,
    /// The clean pass's window display snapshot (point-independent body row
    /// snapshots + per-span display points). The cursor-only fast path (Phase 1)
    /// replays its body half verbatim, re-decorating only the cursor; the
    /// position fields are unchanged because the visible region did not move.
    /// The window's snapshot from the frame that produced this matrix, shared
    /// with that frame's publication (never copied).
    pub display_snapshot: std::sync::Arc<neovm_core::window::WindowDisplaySnapshot>,
    /// Exact renderer-facing cursor produced by the accepted full display walk.
    /// Kept separately from the integer window snapshot so unchanged cursor-only
    /// replay preserves subpixel geometry and explicit display-string placement.
    pub presented_cursor: Option<PhysCursor>,
    /// Sealed frame-face generation that owns every ID referenced by `matrix`.
    pub(crate) face_generation: FrameFaceGeneration,
    /// Monotonic interval-tree mutation tick of the buffer's text properties
    /// when this matrix was committed. Catches direct text-property mutations
    /// that do not advance `props_modified_tick`.
    pub(crate) text_props_mutation_tick: Option<u64>,
    /// `buffer.unchanged_modified_tick()` snapped right after this frame
    /// acknowledged and reset the buffer's damage accumulator. If another frame
    /// renders the same buffer and resets the accumulator in between, this tick
    /// advances and damage-based replays decline safely.
    pub(crate) unchanged_modified_tick: Option<i64>,
    /// Earliest overlay start position when this matrix was committed, so
    /// partial-dirty prefix queries can soundly prove overlay disjointness
    /// across overlay edits (including overlay deletions/moves).
    pub(crate) recorded_overlay_start_bound: RecordedOverlayStartBound,
    /// Whether the chrome this matrix carries displayed `%c` / `%C`. GNU's
    /// `w->column_number_displayed`; a column is the one point-dependent
    /// construct the same-row precondition does not pin, so chrome that shows
    /// one is never reused.
    pub(crate) chrome_uses_column: bool,
    /// The buffer's modified flag when this chrome was generated — GNU's
    /// `w->last_had_star`. GNU compares it in `redisplay_internal`
    /// (xdisp.c:17487-17488, `if ((SAVE_MODIFF < MODIFF) != w->last_had_star)
    /// w->update_mode_line = true;`) and the flip DISQUALIFIES the one-line
    /// optimization, which is how `%*` / `%+` stay honest across the first edit
    /// to a clean buffer. It is a comparison rather than a trigger because
    /// nothing at edit time knows the flag changed value.
    pub(crate) chrome_modified_flag: bool,
    /// `NEOMACS_CHROME_MEMO`: the fingerprints this matrix's chrome rows were
    /// rendered from; `None` with the knob off or when no row could be
    /// fingerprinted.
    pub(crate) chrome_fingerprints: Option<std::sync::Arc<[chrome_memo::ChromeRowFingerprint]>>,
    /// GNU `w->start_at_line_beg` (`src/xdisp.c:20993, 21421`): whether the
    /// committed `window_start` began at `BEGV` or immediately after `\n`.
    pub(crate) start_at_line_beg: bool,
    /// Lazily cached sorted distinct non-default `FaceId`s referenced by
    /// enabled body rows of `matrix` (shared across cursor-only replays).
    pub(crate) cached_body_face_ids: std::sync::OnceLock<std::sync::Arc<[FaceId]>>,
    /// Lazily cached sorted distinct non-default `FaceId`s referenced by all
    /// enabled rows (body + chrome) of `matrix` for `GnuNoRedisplaySkip`.
    pub(crate) cached_all_face_ids: std::sync::OnceLock<std::sync::Arc<[FaceId]>>,
    /// Lazily cached distinct `ImageId`s referenced by `matrix`, so a frame
    /// with a timed-out image checks each window in O(1) without rescanning
    /// every retained glyph on every redisplay.
    pub(crate) cached_image_ids:
        std::sync::OnceLock<std::sync::Arc<[neomacs_display_protocol::ImageId]>>,
    /// Monotonic identity for this window's enabled text-body rows, minted on
    /// non-cursor-only body walks and carried verbatim across `CursorOnlyReplay`
    /// and `GnuNoRedisplaySkip` so `realize_frame_fonts_with_body_cache` can
    /// reuse resolved body font tables without rescanning body glyphs.
    pub(crate) body_content_id: u64,
}

/// Why a window could not take the cursor-only fast path.
///
/// A bare `None` was not enough to work with: a window that silently
/// full-rebuilds every frame costs as much as an edited one and leaves no
/// trace of which condition rejected it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorOnlyDecline {
    /// The retained matrix is not usable as a base.
    MatrixNotValid,
    /// Some layout input other than `point` moved.
    KeyMoved,
    /// Relative/visual line numbers derive every gutter value from point.
    LineNumbersCoverWholeWindow,
    /// Nothing non-chrome to reuse.
    NoBodyRows,
    /// No retained body row spans the current point.
    PointOutsideEveryRetainedRow,
    /// Absolute line numbers bake the current-line face into the margin, and
    /// point moved to a different display row.
    LineNumberedCursorRowChanged,
    /// The cursor's row cannot carry a re-decorated cursor.
    CursorRowNotReDecoratable,
    /// Point moved into the bottom `scroll-margin` with buffer left below,
    /// which a full layout must answer by scrolling (GNU
    /// `try_window`'s margin check, src/xdisp.c:21702).
    PointMoveMayScrollDown,
    /// Point moved into the top `scroll-margin` while scrolled off the buffer
    /// start, which a full layout must answer by scrolling.
    PointMoveMayScrollUp,
    /// Edit damage is not provably strictly below the retained viewport (for
    /// example, EOB is visible in the window or `dirty_start` reaches the
    /// bottom retained row / its pointer ranges).
    EditTouchesViewport,
}

/// Basis under which [`RetainedWindowMatrix::body_only_replay_with_basis`]
/// reuses all retained body rows without running a body walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BodyReplayBasis {
    /// No buffer text or property changes occurred (`cursor_only_eligible`).
    UnchangedBuffer,
    /// An edit occurred strictly past the last visible body row while EOB is
    /// not visible in the window (GNU `try_window_id` return `2`,
    /// `src/xdisp.c:22776-22814`).
    EditStrictlyBelowViewport { dirty_start: i64 },
}

/// Why a window's body rows are being replayed verbatim.
///
/// Separating the cause lets commit-time telemetry record an off-screen
/// below-viewport edit as [`LayoutClass::Edit`] rather than conflating it with
/// [`LayoutClass::CursorOnly`] while sharing the verbatim body-replay machinery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VerbatimBodyReplayKind {
    CursorOnly,
    OffscreenBelowEdit,
}

/// Everything the verbatim body-replay fast path needs to replay a window
/// without re-walking the buffer: the retained body rows to install verbatim,
/// the point-independent emitter body state to seed, and the old/new point so
/// the cursor can be cleared and re-decorated.
///
/// Built in the engine window loop from the previous frame's
/// [`RetainedWindowMatrix`] when [`RetainedWindowKey::cursor_only_eligible`]
/// or off-screen below-viewport edit reuse holds and the cursor neighbourhood
/// is structurally safe; consumed inside the window render path in place of
/// the body walk.
#[derive(Clone, Debug)]
pub struct CursorOnlyReplay {
    /// Semantic cause of this verbatim body replay.
    pub(crate) kind: VerbatimBodyReplayKind,
    /// `(matrix_row_index, finalized GlyphRow)` for each retained NON-chrome
    /// row, installed verbatim (cursor decoration stripped, re-applied for the
    /// new point).
    pub body_rows: Vec<(usize, MatrixRow)>,
    /// Precomputed sorted distinct non-default `FaceId`s referenced by
    /// `body_rows`, carried from `RetainedWindowMatrix::cached_body_face_ids`
    /// so `extend_retained_face_ids` is O(distinct faces) instead of O(glyphs).
    pub(crate) body_face_ids: std::sync::Arc<[FaceId]>,
    /// Retained body `DisplayRowSnapshot`s (point-independent) to seed the
    /// emitter so `finish_and_install` rebuilds an identical window snapshot.
    pub body_row_snapshots: Vec<DisplayRowSnapshot>,
    /// Retained per-span display points (point-independent).
    pub points: Vec<DisplayPointSnapshot>,
    pub point_rows: Option<neovm_core::window::DisplayPointRows>,
    /// Retained `'display` replacement strings and glyph coordinates.
    pub display_strings: neovm_core::window::PresentedWindowDisplayStrings,
    /// 0-based buffer position the cursor moved to this frame.
    pub new_point: i64,
    /// Matrix row index that now contains the new point (where the cursor is
    /// re-decorated).
    pub new_cursor_row_index: usize,
    /// Matrix row index that carried the cursor in the RETAINED pass — GNU's
    /// `this_line_vpos`. The chrome skip requires this to equal
    /// `new_cursor_row_index`; see [`RetainedWindowMatrix::retained_chrome`].
    pub retained_cursor_row_index: Option<usize>,
    /// The retained chrome to install verbatim instead of re-walking it, or
    /// `None` when the chrome must be regenerated. Filled by the engine, which
    /// owns the dirty flags; the builder always produces `None`.
    pub chrome: Option<RetainedChrome>,
    /// `NEOMACS_CHROME_MEMO`: the previous chrome rows and fingerprints,
    /// when `chrome` is `None` and the chrome is evaluated this frame.
    pub(crate) chrome_memo: Option<chrome_memo::ChromeMemo>,
    /// The authoritative cursor identities from the retained display, when
    /// point is unchanged. The renderer-facing placement and GNU live-window
    /// output coordinate travel as one value so replay cannot collapse them.
    /// This also preserves explicit display-string `cursor` placement;
    /// reconstructing from buffer point would lose that semantic override.
    pub(crate) retained_cursor: Option<RetainedTextWindowCursor>,
    /// Semantic selection survives unchanged placement independently of paint.
    pub(crate) retained_logical_cursor: Option<RetainedLogicalCursor>,
    /// Original complete-source evidence, refreshed by the engine at consumption.
    pub(crate) ordinary_cursor_source:
        Option<crate::cursor_source_dependencies::OrdinaryCursorSourceProof>,
    /// Layout `window_start` (0-based, matching `WindowParams::window_start`)
    /// that `body_rows` was built for. Preserving this start keeps an accepted
    /// cursor-only replay (including GNU opt-2 horizontal motion on a tall
    /// cursor row at vpos 0) and a Phase-A resolved `prepared_viewports` hit
    /// aligned with their replayed rows.
    pub(crate) window_start: i64,
    /// Sealed frame-face generation that owns every ID in `body_rows`.
    pub(crate) face_generation: FrameFaceGeneration,
    /// Realized line-number gutter pixel width from the retained snapshot so
    /// `CursorOnlyReplay` preserves `line_number_pixel_width` across unchanged
    /// frames.
    pub(crate) reused_line_number_pixel_width: i64,
}

/// Accepted semantic cursor authority, including a measured extent when known.
/// A nonpainting selection is not the same as absence of a selection.
#[derive(Clone, Debug)]
pub(crate) struct RetainedLogicalCursor {
    pub(crate) position: neovm_core::window::WindowCursorPos,
    pub(crate) dimensions: Option<neovm_core::window::LogicalCursorDimensions>,
}

/// A retained cursor's renderer placement paired with its live-window output
/// coordinate. Neither half is meaningful as a cursor replay without the
/// other, so the incremental boundary never exposes two independent options.
#[derive(Clone, Debug)]
pub(crate) struct RetainedTextWindowCursor {
    presented: PhysCursor,
    coordinates: ResolvedCursorCoordinatePair,
    output_snapshot: WindowCursorSnapshot,
}

impl RetainedTextWindowCursor {
    fn new(
        presented: PhysCursor,
        output_slot_id: DisplaySlotId,
        output_snapshot: WindowCursorSnapshot,
    ) -> Option<Self> {
        let coordinates =
            ResolvedCursorCoordinatePair::from_slots(output_slot_id, presented.slot_id)?;
        Some(Self {
            presented,
            coordinates,
            output_snapshot,
        })
    }

    pub(crate) fn presented(&self) -> &PhysCursor {
        &self.presented
    }

    pub(crate) const fn coordinates(&self) -> ResolvedCursorCoordinatePair {
        self.coordinates
    }

    pub(crate) fn output_snapshot(&self) -> &WindowCursorSnapshot {
        &self.output_snapshot
    }
}

/// Reuse plan for the pure-scroll fast path (Phase 2): the overlapping retained
/// body rows shifted to their new positions, plus the span of newly-exposed rows
/// that still must be laid out. Built when the window scrolled by whole rows with
/// no text/appearance change.
#[derive(Debug)]
pub struct ScrollReplay {
    /// Uniform vertical shift applied to every reused row's `pixel_y` (negative =
    /// scrolled up / content moved up). The removed top rows' total height.
    pub dvpos: f32,
    /// `(new_matrix_row_index, shifted GlyphRow)` for each reused body row, with
    /// `pixel_y` already shifted by `dvpos` and cursor decoration stripped.
    pub reused_rows: Vec<(usize, MatrixRow)>,
    /// The reused rows' display-snapshot rows, re-indexed (`row -= s`) and
    /// y-shifted (`y += round(dvpos)`), to seed the emitter so `finish` rebuilds
    /// an identical window snapshot.
    pub reused_row_snapshots: Vec<DisplayRowSnapshot>,
    /// The reused rows' display points, re-indexed + y-shifted likewise.
    pub reused_points: Vec<DisplayPointSnapshot>,
    pub reused_point_rows: Option<neovm_core::window::DisplayPointRows>,
    /// The reused rows' `'display` replacement strings, re-indexed likewise.
    pub reused_display_strings: neovm_core::window::PresentedWindowDisplayStrings,
    /// First buffer position regenerated by the partial body walk.  This is
    /// intentionally distinct from semantic point and window-start.
    pub walk_start: PartialBodyWalkStart,
    /// Matrix row index of the first newly-exposed row.
    pub exposed_row_base: usize,
    /// Number of newly-exposed rows to lay out (= the whole-row scroll distance).
    pub exposed_row_count: usize,
    /// Window-relative y where the first newly-exposed row begins.
    pub exposed_text_y: f32,
    /// The real new window_start (where the reused region begins) — the partial
    /// walk reads from [`Self::walk_start`], but the published redisplay
    /// positions + mode-line must use this.
    pub new_window_start: i64,
    /// 0-based point for this frame (the cursor is re-decorated as in Phase 1,
    /// since a scroll usually accompanies a point move).
    pub new_point: i64,
    /// Phase 3 below-reuse: when true, the partial walk is BOUNDED to
    /// `exposed_row_count` rows (the edited line only) — the rows below the edit
    /// are reused (charpos-shifted, same pixel_y) and are already included in
    /// `reused_rows`. When false (scroll, above-only edit) the walk runs to the
    /// window bottom as usual.
    pub bound_walk: bool,
    /// Post-walk validation contract for `bound_walk` plans (GNU try_window_id
    /// analog: the regenerated region must sync back up with the reused rows).
    /// `None` for unbounded walks. The render compares the walked span against
    /// these NEW-coordinate expectations and bails the replay (relaying the
    /// window without it) on any mismatch — the runtime backstop for whatever
    /// the prove-ahead gates could not see (a property change re-wrapping or
    /// re-measuring a span line).
    pub expected_walk: Option<ExpectedBoundWalk>,
    /// The retained chrome to install verbatim instead of re-walking it, or
    /// `None` when the chrome must be regenerated. Filled by the engine, which
    /// owns the dirty flags; the builders always produce `None`.
    pub chrome: Option<RetainedChrome>,
    /// `NEOMACS_CHROME_MEMO`: the previous chrome rows and fingerprints,
    /// for a frame that evaluates the chrome (including one whose
    /// `one_line_contract` breaks).
    pub(crate) chrome_memo: Option<chrome_memo::ChromeMemo>,
    /// `NEOMACS_MODE_LINE_GATE=gnu`: what the walked cursor line must look
    /// like for the retained `chrome` to stand (GNU's `display_line` result
    /// checks for optimization 1). The render drops the chrome and evaluates
    /// the mode line when the walk breaks it. `None` = no post-walk check.
    pub(crate) one_line_contract: Option<mode_line_gate::OneLineContract>,
    /// `NEOMACS_LAYOUT_EDIT_SYNC=sync`: the rows below the edit the walk may
    /// synchronize with (GNU `try_window_id`). The walk runs unbounded and
    /// stops where the next row would begin at the plan's `stop_charpos`;
    /// only then are these rows installed, moved by what the walk produced.
    pub(crate) sync: Option<edit_sync::PreparedEditSuffix>,
    /// An edit replay (window-start kept), as opposed to a scroll.
    pub(crate) edit: bool,
    /// Sealed frame-face generation that owns every ID in `reused_rows`.
    pub(crate) face_generation: FrameFaceGeneration,
    /// Realized line-number prefix pixel width (`WindowDisplaySnapshot::line_number_pixel_width`)
    /// carried from the retained snapshot so pure-reuse replays preserve it even
    /// when zero exposed rows are walked.
    pub(crate) reused_line_number_pixel_width: i64,
}

/// Exact matrix-row identities reused by one accepted incremental replay.
///
/// Edit replay can reuse rows both above and below the regenerated span, so
/// the set is deliberately not representable as a prefix length.  Keeping the
/// identities in this type prevents commit and renderer provenance from
/// reconstructing a different set of rows from a lossy count.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReusedMatrixRows {
    rows: std::collections::BTreeSet<usize>,
    /// The subset that moved vertically, with the shift's `f32` bits: an
    /// edit replay that synchronized below a span which changed height
    /// (`NEOMACS_LAYOUT_EDIT_SYNC`).
    shifted: Option<(std::collections::BTreeSet<usize>, u32)>,
}

impl ReusedMatrixRows {
    pub(crate) fn from_indices(indices: impl IntoIterator<Item = usize>) -> Self {
        Self {
            rows: indices.into_iter().collect(),
            shifted: None,
        }
    }

    pub(crate) fn from_replay_rows(rows: &[(usize, MatrixRow)]) -> Self {
        Self::from_indices(rows.iter().map(|(index, _)| *index))
    }

    /// Record that the rows at `indices` (already among the reused rows)
    /// moved down by `dy` pixels.
    pub(crate) fn with_shift(mut self, indices: impl IntoIterator<Item = usize>, dy: f32) -> Self {
        let indices: std::collections::BTreeSet<usize> = indices.into_iter().collect();
        if !indices.is_empty() && dy != 0.0 {
            self.shifted = Some((indices, dy.to_bits()));
        }
        self
    }

    pub(crate) fn contains(&self, index: usize) -> bool {
        self.rows.contains(&index)
    }

    pub(crate) fn len(&self) -> usize {
        self.rows.len()
    }

    /// The vertical shift the row at `index` took, if it moved.
    pub(crate) fn shift_of(&self, index: usize) -> Option<f32> {
        self.shifted
            .as_ref()
            .filter(|(rows, _)| rows.contains(&index))
            .map(|(_, dy)| f32::from_bits(*dy))
    }

    /// How many of the reused rows moved vertically.
    pub(crate) fn shifted_len(&self) -> usize {
        self.shifted.as_ref().map_or(0, |(rows, _)| rows.len())
    }
}

/// The current-frame facts a chrome reuse decision compares the retained
/// chrome against. Bundled so a caller cannot supply one and forget the other.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ChromeReuseContext {
    /// GNU `w->update_mode_line || update_mode_lines` for this window.
    pub(crate) chrome_dirty: bool,
    /// The buffer's modified flag NOW, compared against the flag the retained
    /// chrome was generated with (GNU's `w->last_had_star`).
    pub(crate) buffer_modified: bool,
}

/// One window's retained chrome (mode / header / tab line), ready to install
/// verbatim in place of a chrome walk.
///
/// This is the payload of GNU's one-line optimization as it applies to chrome:
/// GNU does not *reuse* a mode line, it simply never regenerates one, because
/// `redisplay_window` — and so `display_mode_lines` — is never entered
/// (xdisp.c:17572-17726). Neomacs re-emits every row into a fresh frame each
/// redisplay, so "never regenerated" has to be spelled as "re-installed from
/// the retained matrix", which is the same output by construction: these are
/// the exact rows the previous accepted frame published.
///
/// All three pieces are needed because the chrome walk produces all three, and
/// a skip that dropped any of them would be a silent divergence rather than an
/// optimization:
///   * `rows` — the glyphs;
///   * `row_snapshots` — what the emitter would have pushed, which is what
///     populates `WindowDisplaySnapshot.rows`;
///   * `metrics` — the MEASURED heights, which is what `window-mode-line-height`
///     reports (never the face-only estimate the text area was reserved from).
#[derive(Clone, Debug)]
pub struct RetainedChrome {
    pub rows: Vec<(usize, MatrixRow)>,
    pub row_snapshots: Vec<DisplayRowSnapshot>,
    pub chrome_strings: neovm_core::window::PresentedWindowChromeStrings,
    pub(crate) metrics: crate::window_layout::WindowChromeMetrics,
}

/// Complete retained window payload for a window skipped under GNU's
/// `needs_no_redisplay` gate (`src/xdisp.c:14213-14231`, `:20479-20496`).
///
/// Re-emits the previous accepted frame's matrix rows (both body and chrome),
/// cursor, and display snapshot verbatim without entering `layout_window_rust`
/// or evaluating any Lisp (`jit-lock`, `display`, `:eval` chrome formats).
#[derive(Debug)]
pub(crate) struct GnuNoRedisplaySkip {
    pub(crate) matrix_nrows: usize,
    pub(crate) matrix_ncols: usize,
    pub(crate) rows: Vec<(usize, MatrixRow)>,
    pub(crate) cached_face_ids: std::sync::Arc<[FaceId]>,
    pub(crate) display_snapshot: std::sync::Arc<neovm_core::window::WindowDisplaySnapshot>,
    pub(crate) presented_cursor: Option<PhysCursor>,
    pub(crate) retained_key: RetainedWindowKey,
    pub(crate) retained_accuracy: neovm_core::window::GnuWindowAccuracy,
    pub(crate) retained_chrome_metrics: crate::window_layout::SizedChromeMetrics,
    pub(crate) chrome_modified_flag: bool,
    pub(crate) face_generation: FrameFaceGeneration,
}

impl GnuNoRedisplaySkip {
    pub(crate) fn extend_retained_face_ids(&self, ids: &mut std::collections::BTreeSet<FaceId>) {
        ids.extend(self.cached_face_ids.iter().copied());
    }

    pub(crate) fn retained_face_ids(&self) -> Vec<FaceId> {
        #[cfg(test)]
        crate::engine::retained_face_gather_test_support::note_materialization();
        self.cached_face_ids.to_vec()
    }
}

/// One window's accumulated edit damage for a frame: the dirty char span in
/// POST-EDIT (current buffer) coordinates plus the net size delta since the
/// retained frame was committed.
///
/// The retained matrix's rows carry PRE-EDIT positions, so replay building
/// constantly needs both coordinate systems. Every conversion lives here as a
/// method — callers never do the `end - delta` arithmetic ad hoc (the exact
/// arithmetic a raw `(i64, i64)` span made easy to get wrong).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditDamage {
    /// First damaged char position. The unchanged PREFIX is shared by both
    /// coordinate systems, so this needs no conversion.
    span_start: i64,
    /// One past the last damaged char, in POST-EDIT coordinates.
    span_end_new: i64,
    /// Net buffer-size change (chars) since the retained frame.
    delta: i64,
    /// Newlines inside the post-edit span (the line-structure invariant's
    /// NEW-side count).
    span_newlines: usize,
}

impl EditDamage {
    pub fn new(span_start: i64, span_end_new: i64, delta: i64, span_newlines: usize) -> Self {
        Self {
            span_start,
            span_end_new,
            delta,
            span_newlines,
        }
    }

    /// First damaged position (valid in both coordinate systems).
    pub fn start(&self) -> i64 {
        self.span_start
    }

    /// Span end in POST-EDIT coordinates.
    pub fn end_new(&self) -> i64 {
        self.span_end_new
    }

    /// Span end in PRE-EDIT (retained matrix) coordinates: the unchanged
    /// SUFFIX is what the accumulator preserves, so the old end sits `delta`
    /// before the new one.
    pub fn end_old(&self) -> i64 {
        self.span_end_new - self.delta
    }

    pub fn delta(&self) -> i64 {
        self.delta
    }

    pub fn span_newlines(&self) -> usize {
        self.span_newlines
    }
}

/// Positions for one retained replay decision. Immutable numeric copies
/// retain no Lisp state; independent mutators own separate synchronous attempts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EditReplayPositions {
    span_start: i64,
    span_end_new: i64,
    delta: i64,
}
impl EditReplayPositions {
    #[inline]
    pub(crate) fn new(span_start: i64, span_end_new: i64, delta: i64) -> Self {
        Self {
            span_start,
            span_end_new,
            delta,
        }
    }
    #[inline]
    fn start(self) -> i64 {
        self.span_start
    }
    #[inline]
    fn end_old(self) -> i64 {
        self.span_end_new - self.delta
    }
    #[inline]
    fn delta(self) -> i64 {
        self.delta
    }
}
impl From<EditDamage> for EditReplayPositions {
    #[inline]
    fn from(damage: EditDamage) -> Self {
        Self::new(damage.start(), damage.end_new(), damage.delta())
    }
}

/// An observed source proof under the caller's immutable Buffer borrow. This
/// attempt-local result owns no Lisp value, shared cache, or mutator dependency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditReplaySourceProof {
    Rejected,
    Simple { newlines: usize },
}

/// What a bounded edit-replay walk must produce for the reused-below rows to
/// remain valid. All values are in post-edit (NEW) coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExpectedBoundWalk {
    /// The last walked row must end exactly here (old span-end charpos shifted
    /// by the edit delta) — position continuity with the first reused-below row.
    pub last_row_end_charpos: usize,
    /// Total pixel height the walked span must occupy (the retained span rows'
    /// height sum) — the reused-below rows keep their `pixel_y` only if the
    /// span's height is unchanged.
    pub total_height_px: f32,
    /// No walked row may be continued (a wrap changes the row structure).
    pub row_count: usize,
}

fn referenced_face_ids<'a>(rows: impl IntoIterator<Item = &'a GlyphRow>) -> Vec<FaceId> {
    #[cfg(test)]
    crate::engine::retained_face_gather_test_support::note_materialization();
    rows.into_iter()
        .flat_map(GlyphRow::referenced_face_ids)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Faces referenced by a retained candidate's rows. Only the retry path uses
/// this: admitting them at plan time would materialize the set even when the
/// streaming gather mode is active.
pub(crate) fn candidate_face_ids(rows: &[MatrixRow]) -> Vec<FaceId> {
    referenced_face_ids(rows.iter().map(|row| row.as_ref()))
}

/// Stream a retained candidate's row dependencies into the frame set without
/// materializing an intermediate vector (the gather path used by Phase A).
pub(crate) fn extend_rows_face_ids(
    rows: &[MatrixRow],
    ids: &mut std::collections::BTreeSet<FaceId>,
) {
    extend_referenced_face_ids(rows.iter().map(|row| row.as_ref()), ids);
}

/// Add every row dependency to the exclusively owned numeric frame set.
/// Immutable retained rows and face IDs contain no Lisp state; the set
/// belongs to one synchronous attempt and is not shared or cached.
#[inline]
fn extend_referenced_face_ids<'a>(
    rows: impl IntoIterator<Item = &'a GlyphRow>,
    ids: &mut std::collections::BTreeSet<FaceId>,
) {
    for row in rows {
        // Attempt-local numeric state, reset at every row boundary. All row
        // dependencies still pass through the same complete iterator.
        let mut previous = None;
        for id in row.referenced_face_ids() {
            if id == FaceId::new(0) {
                previous = None;
                continue;
            }
            if previous != Some(id) {
                ids.insert(id);
            }
            previous = Some(id);
        }
    }
}

/// The face IDs a reused chrome plan references, so Phase A admits them with
/// the body's. Re-installing a chrome row moves its GLYPHS but not the face
/// publication the chrome walk would have done
/// (`install_measured_window_display_row` -> `install_faces`), so a skip that
/// forgot this would leave the mode line's face IDs dangling in the frame's
/// face table — glyphs correct, colors arbitrary.
fn chrome_face_ids<'a>(
    chrome: Option<&'a RetainedChrome>,
    memo: Option<&'a chrome_memo::ChromeMemo>,
) -> impl Iterator<Item = &'a GlyphRow> {
    chrome
        .into_iter()
        .flat_map(|chrome| chrome.rows.iter().map(|(_, row)| row.as_ref()))
        .chain(memo.into_iter().flat_map(chrome_memo::ChromeMemo::rows))
}

impl CursorOnlyReplay {
    #[inline]
    pub(crate) fn extend_retained_face_ids(&self, ids: &mut std::collections::BTreeSet<FaceId>) {
        ids.extend(self.body_face_ids.iter().copied());
        extend_referenced_face_ids(
            chrome_face_ids(self.chrome.as_ref(), self.chrome_memo.as_ref()),
            ids,
        );
    }

    pub(crate) fn retained_face_ids(&self) -> Vec<FaceId> {
        #[cfg(test)]
        crate::engine::retained_face_gather_test_support::note_materialization();
        let mut ids = std::collections::BTreeSet::new();
        self.extend_retained_face_ids(&mut ids);
        ids.into_iter().collect()
    }
}

impl ScrollReplay {
    #[inline]
    pub(crate) fn extend_retained_face_ids(&self, ids: &mut std::collections::BTreeSet<FaceId>) {
        let sync_rows = self.sync.iter().flat_map(|plan| plan.face_rows());
        extend_referenced_face_ids(
            self.reused_rows
                .iter()
                .map(|(_, row)| row.as_ref())
                .chain(sync_rows)
                .chain(chrome_face_ids(
                    self.chrome.as_ref(),
                    self.chrome_memo.as_ref(),
                )),
            ids,
        );
    }

    pub(crate) fn retained_face_ids(&self) -> Vec<FaceId> {
        // The rows an edit sync may install are retained rows too: their
        // faces must be admitted with the rest, whether or not the walk ends
        // up synchronizing.
        let sync_rows = self.sync.iter().flat_map(|plan| plan.face_rows());
        referenced_face_ids(
            self.reused_rows
                .iter()
                .map(|(_, row)| row.as_ref())
                .chain(sync_rows)
                .chain(chrome_face_ids(
                    self.chrome.as_ref(),
                    self.chrome_memo.as_ref(),
                )),
        )
    }
}

impl RetainedWindowMatrix {
    /// Distinct image IDs referenced by any row in this retained matrix,
    /// indexed at most once for the lifetime of the matrix.
    pub(crate) fn image_ids(&self) -> &[neomacs_display_protocol::ImageId] {
        self.cached_image_ids
            .get_or_init(|| {
                let mut ids = Vec::new();
                for row in &self.matrix.rows {
                    for glyph in row.glyphs.iter().flatten() {
                        if let neomacs_display_protocol::glyph_matrix::GlyphType::Image {
                            image_id,
                            ..
                        } = glyph.glyph_type
                            && let Ok(id) = u32::try_from(image_id)
                        {
                            let image_id = neomacs_display_protocol::ImageId::new(id);
                            if !ids.contains(&image_id) {
                                ids.push(image_id);
                            }
                        }
                    }
                }
                std::sync::Arc::from(ids)
            })
            .as_ref()
    }

    /// Every enabled row of this matrix, when a scroll continuation under
    /// `curr` could still reuse them. A point move that may scroll has no
    /// replay to plan yet, but the leaf can discover the new start and continue
    /// as an ordinary scroll; that continuation reuses body rows and the
    /// retained/memoized chrome, so Phase A must admit all of their faces
    /// BEFORE the leaf starts. Retained face IDs cannot be admitted once the
    /// leaf has allocated fresh ones.
    ///
    /// Every continuation (`scroll_replay`, `face_overlay_scroll_replay`,
    /// `prepared_projection_prefix`) requires a valid matrix and a key that
    /// changed at most in point, window start, text, properties and overlays.
    /// Any other change -- `face_change_count` moving on `set-face-attribute` or
    /// a theme load, a font, frame or display-variable change -- re-realizes
    /// faces, including the basic chrome faces (`mode-line-active` keeps its
    /// basic ID with new content), so the retained rows' face IDs name stale
    /// realizations. Admitting them would claim those IDs for content the
    /// fresh walk then contradicts. No continuation can use these rows, so
    /// none of their faces may be admitted.
    pub(crate) fn continuation_candidate_rows(
        &self,
        curr: &RetainedWindowKey,
    ) -> Option<Vec<MatrixRow>> {
        if self.validity != MatrixValidity::Valid
            || WindowDelta::between(&self.key, curr).other_changed
        {
            return None;
        }
        Some(
            self.matrix
                .rows
                .iter()
                .filter(|row| row.enabled)
                .cloned()
                .collect(),
        )
    }

    /// True for chrome rows (mode/header/tab line, tab bar) — re-walked every
    /// frame, never reused. NOTE the discriminator is the row ROLE, not the
    /// `GlyphRow::mode_line` flag (which is set only for `ModeLine`, so header /
    /// tab lines have `mode_line == false`).
    pub fn is_chrome_role(role: neomacs_display_protocol::frame_glyphs::GlyphRowRole) -> bool {
        use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
        matches!(
            role,
            GlyphRowRole::ModeLine
                | GlyphRowRole::HeaderLine
                | GlyphRowRole::TabLine
                | GlyphRowRole::TabBar
        )
    }

    /// Harvest this window's retained chrome for verbatim re-install, or
    /// `None` when there is none to reuse.
    ///
    /// Callers must have already established that the chrome is ALLOWED to be
    /// reused — this only gathers it. The permission half lives in
    /// [`Self::chrome_reusable_after_cursor_move`] and
    /// [`Self::chrome_reusable_after_edit`].
    pub(crate) fn retained_chrome(&self) -> Option<RetainedChrome> {
        let mut rows: Vec<(usize, MatrixRow)> = Vec::new();
        let mut indices: rustc_hash::FxHashSet<usize> =
            rustc_hash::FxHashSet::with_capacity_and_hasher(
                self.matrix.rows.len(),
                Default::default(),
            );
        for (idx, row) in self.matrix.rows.iter().enumerate() {
            if row.enabled && Self::is_chrome_role(row.role) {
                indices.insert(idx);
                // Copy-on-write reuse: a refcount bump, not a deep copy.
                rows.push((idx, MatrixRow::clone(row)));
            }
        }
        if rows.is_empty() {
            return None;
        }
        let row_snapshots = self
            .display_snapshot
            .rows
            .iter()
            .filter(|snapshot| indices.contains(&(snapshot.row as usize)))
            .cloned()
            .collect();
        Some(RetainedChrome {
            rows,
            row_snapshots,
            chrome_strings: self.display_snapshot.chrome_strings.clone(),
            metrics: crate::window_layout::WindowChromeMetrics::from_snapshot(
                &self.display_snapshot,
            ),
        })
    }

    /// Harvest the complete retained window (every enabled body and chrome row,
    /// presented cursor, snapshot, key, and GNU accuracy record) for verbatim
    /// replay when GNU's `needs_no_redisplay` gate skips this window.
    pub(crate) fn gnu_no_redisplay_skip(
        &self,
        retained_chrome_metrics: crate::window_layout::SizedChromeMetrics,
    ) -> Option<GnuNoRedisplaySkip> {
        if self.validity != MatrixValidity::Valid || !self.display_snapshot.regions_materialized {
            return None;
        }
        let snapshot_chrome =
            crate::window_layout::WindowChromeMetrics::from_snapshot(&self.display_snapshot);
        if retained_chrome_metrics.metrics() != snapshot_chrome {
            return None;
        }
        let retained_accuracy = self.gnu_accuracy.clone()?;
        let rows: Vec<(usize, MatrixRow)> = self
            .matrix
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.enabled)
            .map(|(idx, row)| (idx, MatrixRow::clone(row)))
            .collect();
        if rows.is_empty() {
            return None;
        }
        let cached_face_ids = std::sync::Arc::clone(self.cached_all_face_ids.get_or_init(|| {
            let mut ids = std::collections::BTreeSet::new();
            extend_referenced_face_ids(rows.iter().map(|(_, row)| row.as_ref()), &mut ids);
            ids.into_iter().collect::<Vec<_>>().into()
        }));
        Some(GnuNoRedisplaySkip {
            matrix_nrows: self.matrix.nrows.max(self.matrix.rows.len()),
            matrix_ncols: self.matrix.ncols,
            rows,
            cached_face_ids,
            display_snapshot: self.display_snapshot.clone(),
            presented_cursor: self.presented_cursor.clone(),
            retained_key: self.key.clone(),
            retained_accuracy,
            retained_chrome_metrics,
            chrome_modified_flag: self.chrome_modified_flag,
            face_generation: self.face_generation,
        })
    }

    /// The memo a replay that evaluates this window's chrome may render
    /// from (`NEOMACS_CHROME_MEMO`): the retained chrome rows with the
    /// fingerprints they were rendered from.
    pub(crate) fn chrome_memo(&self) -> Option<chrome_memo::ChromeMemo> {
        let fingerprints = self.chrome_fingerprints.clone()?;
        Some(chrome_memo::ChromeMemo::new(
            self.retained_chrome()?,
            fingerprints,
        ))
    }

    /// Whether a CURSOR-ONLY replay of this window may skip its chrome walk.
    ///
    /// This is GNU's one-line optimization guard (`xdisp.c:17572-17610`)
    /// restated in this engine's terms. The pieces GNU spells and we inherit
    /// from fast-path eligibility (same buffer, no face change, no property or
    /// overlay movement, unchanged geometry) are already in
    /// [`RetainedWindowKey`]; what is left is the part GNU gets structurally
    /// and we must state:
    ///
    /// * **The dirty flags.** `!w->update_mode_line && !update_mode_lines`,
    ///   xdisp.c:17577 — the caller supplies this from [`ChromeDirty`].
    /// * **Point stays on the recorded line.** GNU enters the optimization only
    ///   while `PT >= CHARPOS (tlbufpos) && PT <= Z - CHARPOS (tlendpos)`
    ///   (xdisp.c:17591-17593); once point leaves that line control falls to
    ///   `cancel:`, whose comment is "Text changed drastically or point moved
    ///   off of line" (xdisp.c:17813), and a full `redisplay_window` follows.
    ///   THAT restriction is the entire reason `%l` cannot go stale while GNU
    ///   skips, and our cursor-only eligibility does NOT imply it — the key
    ///   compares every field except `point`, so point may move to any retained
    ///   row. The screen row is the exact analogue of `this_line_vpos`, and
    ///   requiring it to be unchanged is both free here and stricter than "same
    ///   buffer line" (a continued line spans several rows).
    /// * **No column displayed.** See `chrome_uses_column`.
    pub(crate) fn chrome_reusable_after_cursor_move(
        &self,
        replay: &CursorOnlyReplay,
        ctx: ChromeReuseContext,
    ) -> bool {
        self.chrome_reuse_baseline(ctx)
            && replay.retained_cursor_row_index == Some(replay.new_cursor_row_index)
    }

    /// The clauses every chrome reuse needs, whatever moved: the dirty flags,
    /// the displayed-column refusal, and GNU's modified-star comparison.
    fn chrome_reuse_baseline(&self, ctx: ChromeReuseContext) -> bool {
        !ctx.chrome_dirty
            && !self.chrome_uses_column
            && self.chrome_modified_flag == ctx.buffer_modified
    }

    /// Position-only chrome guard. The borrowed predicate is consumed during
    /// this synchronous attempt and is never retained or published.
    #[inline]
    pub(crate) fn chrome_reusable_after_edit_positions(
        &self,
        replay: &ScrollReplay,
        damage: EditReplayPositions,
        ctx: ChromeReuseContext,
        region_contains_newline: impl Fn(i64, i64) -> bool,
    ) -> bool {
        if !self.chrome_reuse_baseline(ctx) {
            return false;
        }
        // The visible region must not have moved, because `%p` is computed
        // from window-start and window-end.
        //
        // DEFENSIVE, and deliberately kept as such: every edit replay already
        // satisfies this (`edit_replay` builds with `dvpos: 0.0` and the
        // eligibility check pins window-start), so a mutation of this clause
        // alone reds no pin. The scroll path's refusal is structural — it never
        // asks for chrome reuse at all — and THAT is what
        // `p52_scroll_re_evaluates_the_mode_line` pins, verified by mutating
        // `build_scroll_replay` to attach chrome. This clause states the
        // invariant at the point that depends on it, so a future replay shape
        // with a nonzero dvpos cannot silently inherit chrome reuse.
        if replay.dvpos != 0.0 || replay.new_window_start != self.key.window_start {
            return false;
        }
        // (The line-structure test is below, once the cursor row is known.)
        // That row must be the one holding the cursor, and point must still be
        // inside it after the edit. Row bounds are PRE-edit, so the end moves
        // by the edit's delta; `+ 1` admits point resting just past the last
        // character, which is where an append leaves it.
        let Some((_, cursor_row)) = self
            .matrix
            .rows
            .iter()
            .enumerate()
            .find(|(idx, row)| *idx == replay.exposed_row_base && row.cursor_type.is_some())
        else {
            return false;
        };
        let start = cursor_row.start_charpos as i64;
        let end = cursor_row.end_charpos as i64 + damage.delta();
        // Point must still be on the line the retained chrome described, which
        // is what keeps `%l` honest. Rows ABOVE the cursor row are reused
        // verbatim and the damage starts at or after this row's start, so the
        // newline count before this row cannot have moved; all that remains is
        // whether a newline now sits between the row's start and point.
        //
        // This is a bounded scan (a row is at most a window's width), and it
        // is the test that `span_newlines` could not be. That counter reports
        // newlines PRESENT in the damaged span, and jit-lock's span covers the
        // whole line including its terminator, so it is >= 1 on every ordinary
        // keystroke — using it refused 199 of 199 real edits while reading as
        // a faithful port of `text_outside_line_unchanged_p`.

        damage.start() >= start
            && damage.end_old() <= cursor_row.end_charpos as i64 + 1
            && replay.new_point >= start
            && replay.new_point <= end + 1
            && !region_contains_newline(start, replay.new_point)
    }

    /// A certified prove producer may replace general sync only when both
    /// regenerate the same old rows. Restrict its first row to an interior
    /// edit: then GNU sync removes no predecessor that prove would widen.
    /// The bounded end must equal the earliest unchanged-tail matrix anchor
    /// (GNU find_first_unchanged_at_end_row, xdisp.c:22325-22380).
    /// Numeric metadata only; no new vector, glyph copy, Lisp or publication.
    #[inline]
    pub(crate) fn prove_span_matches_sync(
        &self,
        damage: EditDamage,
        proved: &ScrollReplay,
    ) -> bool {
        let Some(expected) = proved.expected_walk else {
            return false;
        };
        if !proved.bound_walk || expected.row_count != proved.exposed_row_count {
            return false;
        }
        let Some(first) = self.matrix.rows.get(proved.exposed_row_base) else {
            return false;
        };
        if !first.enabled
            || Self::is_chrome_role(first.role)
            || damage.start() <= first.start_charpos as i64
        {
            return false;
        }
        // Prove may have widened to a plain predecessor at the next line's
        // start. General sync drops that row. Require the first row's actual
        // old extent to reach the damage, using the producer's display-string
        // extent rule rather than the final glyph's source position alone.
        let next = self
            .matrix
            .rows
            .iter()
            .skip(proved.exposed_row_base + 1)
            .find(|row| row.enabled && !Self::is_chrome_role(row.role));
        let extent_end = next
            .filter(|next| next.start_charpos > first.start_charpos)
            .map_or(first.end_charpos as i64, |next| {
                (first.end_charpos as i64).max(next.start_charpos as i64 - 1)
            });
        if extent_end < damage.start() {
            return false;
        }
        let Some(min_start) = damage.end_old().checked_add(1) else {
            return false;
        };
        let Some(proved_end) = proved.exposed_row_base.checked_add(expected.row_count) else {
            return false;
        };
        // A successful original prove admission has already rejected every
        // continued body row, so sync's continuation skip cannot extend this
        // anchor. Gaps/disabled rows fail the exact matrix-index equality.
        self.matrix
            .rows
            .iter()
            .enumerate()
            .skip(proved.exposed_row_base + 1)
            .find(|(_, row)| {
                row.enabled
                    && !Self::is_chrome_role(row.role)
                    && row.start_charpos as i64 >= min_start
            })
            .is_some_and(|(index, _)| index == proved_end)
    }

    /// Build a [`CursorOnlyReplay`] for this window if it can be reused this
    /// frame with only the cursor re-decorated, else `None` (→ full rebuild).
    ///
    /// Bails when the matrix is invalid, the reuse predicate fails
    /// ([`RetainedWindowKey::cursor_only_eligible`]), the new point lands outside
    /// the retained body rows, or the new cursor row is structurally unsafe
    /// (continuation / left-truncation / overlay-arrow fringe — the column
    /// resolve cannot place the cursor on those correctly).
    pub fn cursor_only_replay(
        &self,
        curr: &RetainedWindowKey,
    ) -> Result<CursorOnlyReplay, CursorOnlyDecline> {
        self.cursor_only_replay_with_forced_start(curr, false, None)
    }

    /// Whether only point changed since this valid retained matrix was built
    /// (GNU `try_cursor_movement` entry condition, `src/xdisp.c:19880-19885,
    /// 20098-20118`). Used by the full-walk fallback when cursor-only replay
    /// declines so tall partially visible point rows receive GNU's
    /// `temp_scroll_step` flag.
    pub(crate) fn is_cursor_movement_eligible(&self, curr: &RetainedWindowKey) -> bool {
        self.validity == MatrixValidity::Valid
            && self.key.point != curr.point
            && !curr.show_trailing_whitespace
            && curr.display_line_numbers.point_motion_body_dependency()
                != PointMotionBodyDependency::EntireWindow
            && WindowDelta::between(&self.key, curr).only_point_moved_at_most()
    }

    /// An explicit scroll fixes the viewport start even when point lands on
    /// its boundary. Keep all content/cursor validation; only the ordinary
    /// point-motion recenter guard is unnecessary in that case.
    pub(crate) fn cursor_only_replay_with_forced_start(
        &self,
        curr: &RetainedWindowKey,
        force_start: bool,
        live_buffer: Option<&Buffer>,
    ) -> Result<CursorOnlyReplay, CursorOnlyDecline> {
        self.body_only_replay_with_basis(
            curr,
            force_start,
            live_buffer,
            BodyReplayBasis::UnchangedBuffer,
        )
    }

    /// Reuse all retained body rows when an edit occurred strictly below the
    /// visible viewport and ZV is not visible in the window (GNU
    /// `try_window_id` return `2`, `src/xdisp.c:22776-22814`).
    pub(crate) fn offscreen_below_edit_replay(
        &self,
        curr: &RetainedWindowKey,
        dirty_start: i64,
        live_buffer: Option<&Buffer>,
    ) -> Result<CursorOnlyReplay, CursorOnlyDecline> {
        self.body_only_replay_with_basis(
            curr,
            false,
            live_buffer,
            BodyReplayBasis::EditStrictlyBelowViewport { dirty_start },
        )
    }

    fn body_only_replay_with_basis(
        &self,
        curr: &RetainedWindowKey,
        force_start: bool,
        live_buffer: Option<&Buffer>,
        basis: BodyReplayBasis,
    ) -> Result<CursorOnlyReplay, CursorOnlyDecline> {
        if self.validity != MatrixValidity::Valid {
            return Err(CursorOnlyDecline::MatrixNotValid);
        }
        let key_eligible = match basis {
            BodyReplayBasis::UnchangedBuffer => {
                RetainedWindowKey::cursor_only_eligible(&self.key, curr)
            }
            BodyReplayBasis::EditStrictlyBelowViewport { .. } => {
                RetainedWindowKey::edit_eligible(&self.key, curr)
            }
        };
        if !key_eligible {
            return Err(CursorOnlyDecline::KeyMoved);
        }
        let point_moved = self.key.point != curr.point;
        let point_dependency = curr.display_line_numbers.point_motion_body_dependency();
        if (point_moved || matches!(basis, BodyReplayBasis::EditStrictlyBelowViewport { .. }))
            && point_dependency == PointMotionBodyDependency::EntireWindow
        {
            // GNU xdisp.c refuses cursor-only / try_window_id redisplay for
            // relative and visual line numbers: every gutter value is derived
            // from point, so the retained body as a whole is stale.
            return Err(CursorOnlyDecline::LineNumbersCoverWholeWindow);
        }
        let new_point = curr.point;
        let mut body_rows: Vec<(usize, MatrixRow)> = Vec::new();
        let mut body_indices: rustc_hash::FxHashSet<usize> =
            rustc_hash::FxHashSet::with_capacity_and_hasher(
                self.matrix.rows.len(),
                Default::default(),
            );
        let mut retained_cursor_row_index: Option<usize> = None;
        for (idx, row) in self.matrix.rows.iter().enumerate() {
            if !row.enabled || Self::is_chrome_role(row.role) {
                continue;
            }
            if row.cursor_type.is_some() {
                retained_cursor_row_index = Some(idx);
            }
            body_indices.insert(idx);
            // Copy-on-write reuse: a refcount bump, not a per-glyph deep copy.
            body_rows.push((idx, MatrixRow::clone(row)));
        }
        if body_rows.is_empty() {
            return Err(CursorOnlyDecline::NoBodyRows);
        }
        if let BodyReplayBasis::EditStrictlyBelowViewport { dirty_start } = basis {
            if dirty_start <= 0 {
                return Err(CursorOnlyDecline::EditTouchesViewport);
            }
            // GNU `try_window_id` (`src/xdisp.c:22776-22784`): cannot take the
            // below-viewport shortcut when ZV is visible in the window.
            if body_rows
                .iter()
                .any(|(_, row)| !row.displays_text || row.ends_at_zv)
            {
                return Err(CursorOnlyDecline::EditTouchesViewport);
            }
            let (last_idx, last_row) = body_rows.last().expect("non-empty body_rows");
            let Some(last_snap) = self
                .display_snapshot
                .rows
                .iter()
                .find(|snap| snap.row == *last_idx as i64)
            else {
                return Err(CursorOnlyDecline::EditTouchesViewport);
            };
            if last_row.continued
                || last_snap.truncated_end_buffer_pos.is_some()
                || !last_snap.end_source.is_buffer()
                || last_row.ends_in_ellipsis
                || last_row.ends_in_newline_from_string
            {
                return Err(CursorOnlyDecline::EditTouchesViewport);
            }
            let last_end = last_row.end_charpos as i64;
            // Verify `last_end` is a real newline in the buffer so no invisible
            // suffix or display replacement was consumed past `last_end`.
            let ends_at_real_newline = live_buffer.is_some_and(|buffer| {
                let byte = buffer.char_pos_to_emacs_byte_pos_clamped(
                    neovm_core::buffer::CharPos0::new(last_row.end_charpos),
                );
                buffer.is_at_newline(byte)
            });
            if !ends_at_real_newline {
                return Err(CursorOnlyDecline::EditTouchesViewport);
            }
            let zv_strictly_below = last_row.next_buffer_row_start().is_some_and(|next| {
                let next_i64 = next as i64;
                next_i64 < self.key.buffer_size && next_i64 < curr.buffer_size
            });
            if !zv_strictly_below || dirty_start <= last_end {
                return Err(CursorOnlyDecline::EditTouchesViewport);
            }
            // Box-run end ownership on a row's final glyph depends on the
            // first following source face (GNU `end_of_box_run_p`).
            if dirty_start.saturating_sub(1) <= last_end && edit_sync::row_has_boxed_glyph(last_row)
            {
                return Err(CursorOnlyDecline::EditTouchesViewport);
            }
            let pointers_stable = body_rows.iter().all(|(_, row)| {
                row.pointer_appearances().iter().all(|appearance| {
                    let identity = appearance.source;
                    let range_ok = identity.kind != GlyphPointerSourceKind::Buffer
                        || (identity.range_end as i64) < dirty_start;
                    let anchor_ok = match identity.occurrence {
                        GlyphPointerOccurrenceIdentity::BufferDisplayReplacement {
                            anchor, ..
                        } => (anchor as i64) < dirty_start,
                        _ => true,
                    };
                    range_ok && anchor_ok
                })
            });
            if !pointers_stable {
                return Err(CursorOnlyDecline::EditTouchesViewport);
            }
        }
        let retained_cursor = (self.key.point == curr.point)
            .then(|| {
                self.presented_cursor
                    .clone()
                    .zip(self.display_snapshot.phys_cursor.clone())
                    .and_then(|(presented, output)| {
                        let output_slot_id = DisplaySlotId {
                            window_id: presented.window_id,
                            row: u32::try_from(output.row).ok()?,
                            col: u16::try_from(output.col).ok()?,
                        };
                        RetainedTextWindowCursor::new(presented, output_slot_id, output)
                    })
            })
            .flatten();
        // Share the exact same cursor-row ownership resolver as the scroll/edit
        // fast paths (`find_cursor_row_in_matrix`, GNU `row_containing_pos` /
        // `row_for_charpos_p`). When point has not moved and an authoritative
        // retained cursor exists on a body row (e.g. an overlay string with a
        // `cursor` property), keep its captured row index.
        let new_cursor_row_index = retained_cursor
            .as_ref()
            .map(|retained| retained.presented().row)
            .filter(|row_idx| body_indices.contains(row_idx))
            .or_else(|| {
                usize::try_from(new_point).ok().and_then(|point| {
                    // Precompute right-truncated row flags once per lookup (O(rows),
                    // zero allocation when no row is right-truncated) instead of
                    // scanning `display_snapshot.rows` inside `find_cursor_row_in_matrix`.
                    let mut truncated_rows: Option<Vec<bool>> = None;
                    for snap in &self.display_snapshot.rows {
                        if snap.truncated_end_buffer_pos.is_some()
                            && let Ok(row_idx) = usize::try_from(snap.row)
                            && row_idx < self.matrix.rows.len()
                        {
                            let flags = truncated_rows
                                .get_or_insert_with(|| vec![false; self.matrix.rows.len()]);
                            flags[row_idx] = true;
                        }
                    }
                    crate::output::window_state::find_cursor_row_in_matrix(
                        &self.matrix.rows,
                        point,
                        crate::output::window_state::CursorRowBidiPolicy::from_paragraph_direction(
                            self.key.bidi_paragraph_directions.text,
                        ),
                        |idx| {
                            truncated_rows
                                .as_deref()
                                .is_some_and(|flags| flags.get(idx).copied().unwrap_or(false))
                        },
                    )
                })
            });
        let Some(new_cursor_row_index) = new_cursor_row_index else {
            return Err(CursorOnlyDecline::PointOutsideEveryRetainedRow);
        };
        let cursor_row = self.matrix.rows[new_cursor_row_index].as_ref();
        if point_moved
            && point_dependency == PointMotionBodyDependency::CurrentDisplayRow
            && retained_cursor_row_index != Some(new_cursor_row_index)
        {
            // The number face follows the buffer line across its wrapped rows.
            // Use the same line count as the number producer. A detached replay
            // has no live buffer and must keep the same-display-row fallback.
            let same_buffer_line = live_buffer.is_some_and(|buffer| {
                let access = RustBufferAccess::new(buffer);
                let old_byte = access.charpos_to_bytepos(self.key.point);
                let new_byte = access.charpos_to_bytepos(new_point);
                access.count_lines(old_byte.min(new_byte), old_byte.max(new_byte)) == 0
            });
            if !same_buffer_line {
                return Err(CursorOnlyDecline::LineNumberedCursorRowChanged);
            }
        }
        // Replay combines the point face's metrics with the retained row
        // through the canonical cursor rule. Unmeasured raised glyphs cannot
        // establish that geometry and still require a fresh walk.
        if (retained_cursor.is_none()
            && cursor_row
                .glyphs
                .iter()
                .flatten()
                .any(|glyph| glyph.vertical_offset_px != 0.0 && glyph.pixel_height <= 0.0))
            || cursor_row.truncated_left
            || (retained_cursor.is_none()
                && (cursor_row.continued || cursor_row.left_fringe_bitmap.is_some())
                && !self.display_snapshot.iter_points().any(|point| {
                    point.row == new_cursor_row_index as i64
                        && point.buffer_pos.as_i64() == new_point + 1
                }))
        {
            return Err(CursorOnlyDecline::CursorRowNotReDecoratable);
        }
        // Scroll-safety (GNU `try_window`'s margin check, src/xdisp.c:21702, and
        // `try_cursor_movement`): point inside either `scroll-margin` makes the
        // cursor row fail the fully-visible test even though it is on screen,
        // and redisplay responds by scrolling. The cursor-only path never
        // re-derives `window_start`, so it must decline and let the full pass
        // run:
        //   * a row below `last_usable_row` (even at ZV — GNU's
        //     `w->cursor.y > last_visible_y - bot_scroll_margin - 1` has no
        //     ZV exemption, src/xdisp.c:21718) → scroll down,
        //   * a row above the top margin while the window is scrolled off the
        //     buffer start → scroll up.
        // GNU's own top check also requires `CHARPOS (start) > BEGV`
        // (xdisp.c:21710), which is `window_at_buffer_top` here.
        let first_body_index = body_rows.first().map(|(idx, _)| *idx);
        let last_body_index = body_rows.last().map(|(idx, _)| *idx);
        let window_at_buffer_top = curr.window_start <= curr.buffer_begv + 1;
        // GNU derives the margin from the window's own height
        // (window_scroll_margin, src/window.c:6216), not from the rows a walk
        // emitted: a window near end-of-buffer may hold fewer rows than its
        // viewport capacity, and the margin must not shrink with them.
        let viewport_rows = i64::try_from(curr.viewport_rows).unwrap_or(i64::MAX);
        let line_scroll_margin = curr.scroll_margin.lines(viewport_rows);
        let last_usable_row = curr.scroll_margin.last_usable_line(viewport_rows);
        let cursor_body_row = body_rows
            .iter()
            .position(|(idx, _)| *idx == new_cursor_row_index)
            .map(|ordinal| ordinal as i64);
        // Both bails are about a point MOVE onto an edge row, which is why they
        // are gated on `point_moved`. With point unchanged there is no motion
        // to keep visible: the retained matrix IS the layout a full pass
        // already accepted for exactly these inputs, scroll decision included.
        // Ungated, this rejected every frame of a window nothing had touched --
        // 200 consecutive frames of the rust-lsp-typing fixture rebuilt a
        // 7-row window in full with `differing=[]`.
        // A forced start may still move point out of a clipped boundary row or
        // scroll out of `scroll-margin` (`src/xdisp.c:20806-20856`). Only a
        // completely visible cursor row outside `scroll-margin` can bypass the
        // recenter guard.
        let body = curr.partition.text_body();
        let cursor_top = cursor_row.pixel_y + self.display_snapshot.regions.outer.y;
        let cursor_bottom = cursor_top + cursor_row.height_px;
        // GNU `try_cursor_movement` (`src/xdisp.c:19911, 19939, 19965,
        // 20037-20039`) checks `scroll-margin` in pixels (`MARGIN_IN_PIXELS`,
        // `window_scroll_margin`, `src/window.c:6207-6230`) using
        // `default_line_pixel_height` (`src/xdisp.c:1595-1624`):
        // `last_y = window_text_bottom_y - this_scroll_margin` and
        // `row->y < top_scroll_margin`. Comparing in pixels catches tall rows
        // (`line-spacing`, `:height` faces, `text-scale`) whose row ordinal is
        // still below `last_usable_row`.
        let body_height = body.height.max(0.0).round() as i64;
        let default_line_height = curr.default_line_pixel_height.max(1);
        let scroll_margin_px = curr.scroll_margin.pixels(body_height, default_line_height) as f32;
        let has_scroll_margin = scroll_margin_px > 0.0 || line_scroll_margin > 0;
        let in_bottom_scroll_margin = (scroll_margin_px > 0.0
            && cursor_bottom > body.y + body.height - scroll_margin_px)
            || (line_scroll_margin > 0 && cursor_body_row.is_some_and(|row| row > last_usable_row));
        let in_top_scroll_margin = !window_at_buffer_top
            && ((scroll_margin_px > 0.0 && cursor_top < body.y + scroll_margin_px)
                || (line_scroll_margin > 0
                    && cursor_body_row.is_some_and(|row| row < line_scroll_margin)));
        let in_scroll_margin = in_bottom_scroll_margin || in_top_scroll_margin;
        let forced_visible = force_start
            && !in_scroll_margin
            && cursor_top >= body.y
            && cursor_bottom <= body.y + body.height;
        // GNU `try_window_id` (`src/xdisp.c:22797-22799`): even when point did
        // not move, decline the below-viewport shortcut if point sits on a
        // partially visible bottom row.
        if matches!(basis, BodyReplayBasis::EditStrictlyBelowViewport { .. })
            && Some(new_cursor_row_index) == last_body_index
            && cursor_bottom > body.y + body.height + 0.5
        {
            return Err(CursorOnlyDecline::PointMoveMayScrollDown);
        }
        if point_moved && !forced_visible {
            let cursor_row_taller_than_body = cursor_row.height_px > body.height;
            let cursor_row_exact_body_height =
                !cursor_row_taller_than_body && cursor_row.height_px >= body.height;
            let cursor_row_overflows_bottom = cursor_bottom > body.y + body.height + 0.5;
            let same_retained_cursor_row = retained_cursor_row_index == Some(new_cursor_row_index);

            // GNU `try_cursor_movement` (src/xdisp.c:20098-20125) declines when
            // point moves onto a partially visible row taller than the window
            // (even at ZV), letting `try_scrolling` / `recenter:` pick the new
            // start. An exact-height row (`row.height == body.height`) passes
            // `cursor_row_fully_visible_p(w, false, ...)` without scrolling.
            // Horizontal motion within the same already-displayed tall row stays
            // on the fast path (GNU `redisplay_internal` opt 2,
            // src/xdisp.c:17774-17820) without re-scrolling, even at vpos 0 or
            // with `scroll-margin > 0`.
            if cursor_row_taller_than_body {
                if !same_retained_cursor_row
                    && cursor_row_overflows_bottom
                    && new_cursor_row_index > 0
                {
                    return Err(CursorOnlyDecline::PointMoveMayScrollDown);
                }
                if !same_retained_cursor_row {
                    if Some(new_cursor_row_index) == first_body_index && !window_at_buffer_top {
                        return Err(CursorOnlyDecline::PointMoveMayScrollUp);
                    }
                    if in_bottom_scroll_margin {
                        return Err(CursorOnlyDecline::PointMoveMayScrollDown);
                    }
                    if in_top_scroll_margin {
                        return Err(CursorOnlyDecline::PointMoveMayScrollUp);
                    }
                }
            } else {
                let cursor_row_partially_visible =
                    cursor_top < body.y || cursor_bottom > body.y + body.height;
                if !cursor_row_exact_body_height
                    && Some(new_cursor_row_index) == last_body_index
                    && !cursor_row.ends_at_zv
                    && (cursor_row_partially_visible || cursor_row.continued || has_scroll_margin)
                {
                    // A point move onto a clipped, continued, or scroll-margin-guarded
                    // last row may scroll into view (GNU `try_cursor_movement`,
                    // `src/xdisp.c:19938, 19963-19971, 20099-20125`). An unclipped,
                    // non-continued last row with `scroll-margin == 0` never triggers
                    // a scroll in a full pass.
                    return Err(CursorOnlyDecline::PointMoveMayScrollDown);
                }
                if Some(new_cursor_row_index) == first_body_index && !window_at_buffer_top {
                    return Err(CursorOnlyDecline::PointMoveMayScrollUp);
                }
                // Inside the window, GNU still scrolls when point enters the
                // pixel margin even though the row is on screen, including at ZV
                // (try_cursor_movement / try_window, src/xdisp.c:19939, 19965,
                // 21718).
                if !cursor_row_exact_body_height && in_bottom_scroll_margin {
                    return Err(CursorOnlyDecline::PointMoveMayScrollDown);
                }
                if in_top_scroll_margin {
                    return Err(CursorOnlyDecline::PointMoveMayScrollUp);
                }
            }
        }
        let body_row_snapshots = self
            .display_snapshot
            .rows
            .iter()
            .filter(|snapshot| body_indices.contains(&(snapshot.row as usize)))
            .cloned()
            .collect();
        let body_face_ids = std::sync::Arc::clone(self.cached_body_face_ids.get_or_init(|| {
            let mut ids = std::collections::BTreeSet::new();
            extend_referenced_face_ids(body_rows.iter().map(|(_, row)| row.as_ref()), &mut ids);
            ids.into_iter().collect::<Vec<_>>().into()
        }));
        let kind = match basis {
            BodyReplayBasis::UnchangedBuffer => VerbatimBodyReplayKind::CursorOnly,
            BodyReplayBasis::EditStrictlyBelowViewport { .. } => {
                VerbatimBodyReplayKind::OffscreenBelowEdit
            }
        };
        Ok(CursorOnlyReplay {
            kind,
            body_rows,
            body_face_ids,
            body_row_snapshots,
            points: self.display_snapshot.points.clone(),
            point_rows: self.display_snapshot.point_rows.clone(),
            display_strings: self.display_snapshot.display_strings.clone(),
            new_point,
            new_cursor_row_index,
            retained_cursor_row_index,
            // Chrome is decided separately, by the engine, because the decision
            // needs the chrome dirty flags off the evaluator. `None` = walk.
            chrome: None,
            chrome_memo: None,
            retained_cursor,
            retained_logical_cursor: if point_moved {
                None
            } else {
                self.display_snapshot
                    .logical_cursor
                    .clone()
                    .map(|position| RetainedLogicalCursor {
                        position,
                        dimensions: self.display_snapshot.logical_cursor_dimensions,
                    })
            },
            ordinary_cursor_source: None,
            window_start: self.key.window_start,
            face_generation: self.face_generation,
            reused_line_number_pixel_width: self.display_snapshot.line_number_pixel_width,
        })
    }

    /// Build a [`ScrollReplay`] if this window scrolled by WHOLE rows with no
    /// text/appearance change, else `None` (→ full rebuild). Handles forward
    /// (downward) scroll — the new `window_start` lands on a retained row
    /// boundary `s` rows down; rows `[s..]` are reused (shifted up by `dvpos`)
    /// and `s` newly-exposed rows remain to be laid at the bottom. A backward
    /// scroll walks exposed rows until it proves synchronization with the old
    /// top. The engine limits that optimization to small moves. Vscroll, line
    /// numbers, and unsafe continuation/truncation rows bail conservatively.
    pub fn scroll_replay(&self, curr: &RetainedWindowKey) -> Option<ScrollReplay> {
        self.scroll_replay_for_placement(curr, None, None, None)
    }

    pub(crate) fn scroll_replay_with_buffer(
        &self,
        curr: &RetainedWindowKey,
        live_buffer: Option<&neovm_core::buffer::Buffer>,
    ) -> Option<ScrollReplay> {
        self.scroll_replay_for_placement(curr, None, None, live_buffer)
    }

    /// Reuse only rows outside both generations of face-overlay coverage.
    /// Forward scrolling keeps a clean prefix; backward scrolling walks to a
    /// clean suffix. Faces can change row heights and box-run boundaries, not
    /// just colors, so every affected row must be measured again.
    pub(crate) fn face_overlay_scroll_replay_with_buffer(
        &self,
        curr: &RetainedWindowKey,
        live_buffer: Option<&neovm_core::buffer::Buffer>,
    ) -> Option<ScrollReplay> {
        if !RetainedWindowKey::trailing_whitespace_unchanged_by_point_motion(&self.key, curr) {
            return None;
        }
        let delta = WindowDelta::between(&self.key, curr);
        if !delta.overlays_changed
            || !(delta.window_start_moved || delta.vscroll_change.content_shift_px().is_some())
            || delta.text_changed
            || delta.properties_changed
            || delta.other_changed
        {
            return None;
        }
        let damage = self
            .key
            .face_overlay_coverage
            .damage(curr.face_overlay_coverage, self.key.window_start)?;
        self.scroll_replay_for_placement(curr, None, Some(damage), live_buffer)
    }

    /// A shifted prefix for joining with prepared coverage. It is not a
    /// partial-walk plan: the join must certify the complete target viewport.
    pub(crate) fn prepared_projection_prefix(
        &self,
        curr: &RetainedWindowKey,
        text_y: f32,
    ) -> Option<ScrollReplay> {
        self.scroll_replay_for_placement(curr, Some(text_y), None, None)
    }

    fn scroll_replay_for_placement(
        &self,
        curr: &RetainedWindowKey,
        projected_y: Option<f32>,
        face_damage: Option<(i64, i64)>,
        live_buffer: Option<&neovm_core::buffer::Buffer>,
    ) -> Option<ScrollReplay> {
        if self.validity != MatrixValidity::Valid {
            return None;
        }
        let vscroll_change = self.key.vscroll.delta_to(curr.vscroll);
        let vscroll_shift = vscroll_change.content_shift_px();
        let eligible = if projected_y.is_some() {
            RetainedWindowKey::row_content_eligible(&self.key, curr)
        } else {
            // A damage bound is supplied only by the checked face-overlay
            // entry point above; ordinary scrolling keeps its existing
            // eligibility rules. Changing `vscroll` requires a guaranteed GUI
            // non-minibuffer `VscrollChange::ContentShift` and materialized
            // window regions so bottom clipping is exact. With
            // `display-line-numbers` enabled (GNU `src/xdisp.c:21830`,
            // `25559-25605`), only pure `vscroll` shifts in `Absolute` mode
            // with unchanged `window_start` and `point` are eligible: the
            // line-number width, current-line face, and every retained row's
            // prefix glyphs are invariant, and any newly exposed bottom row
            // initializes its logical line number from `walk_start`.
            let vscroll_line_numbers_ok = match curr.display_line_numbers {
                crate::types::DisplayLineNumbersMode::Off => true,
                crate::types::DisplayLineNumbersMode::Absolute => {
                    curr.window_start == self.key.window_start
                        && curr.point == self.key.point
                        && (curr.smallest_opened_font_height.is_none()
                            || curr.glyph_matrix_rows.is_some())
                }
                crate::types::DisplayLineNumbersMode::Relative
                | crate::types::DisplayLineNumbersMode::Visual => false,
            };
            (face_damage.is_some() || RetainedWindowKey::scroll_eligible(&self.key, curr))
                && (vscroll_change.is_unchanged()
                    || (vscroll_shift.is_some()
                        && self.display_snapshot.regions_materialized
                        && vscroll_line_numbers_ok))
        };
        if !eligible {
            return None;
        }
        // A complete prepared join at the same source origin can translate
        // wrapped rows and their fringes without restarting line layout. Other
        // shifts still require the ordinary conservative decoration guards.
        let same_origin_projection =
            projected_y.is_some() && curr.window_start == self.key.window_start;
        let mut body: Vec<(usize, &MatrixRow)> = Vec::new();
        for (idx, row) in self.matrix.rows.iter().enumerate() {
            if !row.enabled || Self::is_chrome_role(row.role) {
                continue;
            }
            if !row.glyphs[GlyphArea::LeftMargin.index()].is_empty()
                || (row.continued && !same_origin_projection)
                || row.truncated_left
            {
                return None;
            }
            // Fringe bitmaps on TEXT rows are buffer-dependent decorations the
            // replay cannot re-derive. The indicate-empty-lines fillers past
            // EOB (!displays_text, left OR right side) are position-independent
            // and carry real ZV bounds, so they reuse like the placeholder.
            if (row.left_fringe_bitmap.is_some() || row.right_fringe_bitmap.is_some())
                && row.displays_text
                && !same_origin_projection
                && !self.row_has_only_invariant_right_truncation_fringe(idx, row)
            {
                return None;
            }
            body.push((idx, row));
        }
        if body.len() < 2 {
            return None;
        }
        if projected_y.is_some() && curr.window_start < body[0].1.start_charpos as i64 {
            return None;
        }
        // Whole-row scroll distance: the body row whose start matches the new
        // window_start. `None` (no match) → partial-row scroll or scroll-up → bail.
        // Match only rows that DISPLAY buffer text: an empty line or the EOB
        // placeholder now also carries a real buffer position, but window_start
        // is always the position of a line that shows text, so gating on
        // `displays_text` keeps a positionless-but-real empty row from being
        // taken as the new top (GNU only starts a window at a text row).
        // P3.5 G3: the start moved BACK. Walk the newly exposed rows from the
        // new start and synchronize with the old first row below them.
        // GNU `w->vscroll` is stored non-positive (`-N` shifts row 0 up by N px),
        // so `vscroll_shift` (`prev.pixels - curr.pixels`) shifts the row-0 origin.
        let vscroll_delta = vscroll_shift.map_or(0.0, |shift| shift.get() as f32);
        if curr.window_start < body[0].1.start_charpos as i64 && edit_sync::scroll_back_enabled() {
            if vscroll_shift.is_some() && body.last().is_some_and(|(_, row)| row.ends_at_zv) {
                // Near EOB with changing `vscroll`, backward sync cannot
                // synthesize newly exposed `indicate-empty-lines` fillers below
                // the reused tail; let full layout rebuild cleanly.
                return None;
            }
            let clean_start = if let Some((_, end)) = face_damage {
                // A suffix row and its preceding source character must both
                // be outside the old and new overlay spans (box boundaries).
                body.iter()
                    .position(|(_, row)| row.start_charpos as i64 > end)?
            } else {
                0
            };
            let preparation = edit_sync::prepare_backward_scroll(self, &body[clean_start..])?;
            let (first_index, first_row) = body[0];
            return Some(ScrollReplay {
                // The real shift is what the walk produces; the install
                // records it with the reused rows.
                dvpos: 0.0,
                reused_rows: Vec::new(),
                reused_row_snapshots: Vec::new(),
                reused_points: Vec::new(),
                reused_point_rows: self
                    .display_snapshot
                    .point_rows
                    .as_ref()
                    .map(|_| neovm_core::window::DisplayPointRows { rows: Vec::new() }),
                reused_display_strings: Default::default(),
                walk_start: PartialBodyWalkStart::new(curr.window_start),
                exposed_row_base: first_index,
                exposed_row_count: body.len(),
                exposed_text_y: first_row.pixel_y + vscroll_delta,
                new_window_start: curr.window_start,
                new_point: curr.point,
                bound_walk: false,
                expected_walk: None,
                chrome: None,
                chrome_memo: None,
                one_line_contract: None,
                sync: Some(preparation),
                edit: false,
                face_generation: self.face_generation,
                reused_line_number_pixel_width: self.display_snapshot.line_number_pixel_width,
            });
        }
        let s = body.iter().position(|(_, row)| {
            row.displays_text && row.start_charpos as i64 == curr.window_start
        })?;
        if s == 0 && vscroll_shift.is_none() && projected_y.is_none() {
            return None;
        }
        let new_first_y = body[0].1.pixel_y + vscroll_delta;
        let dvpos = projected_y.unwrap_or(new_first_y) - body[s].1.pixel_y;
        let mut reuse_end = if let Some((start, _)) = face_damage {
            // The next row's source start bounds even a row ending in a
            // display replacement. Include the predecessor for box-run end
            // ownership, which depends on the following character's face.
            let start = start.saturating_sub(1);
            (s..body.len())
                .find(|&index| {
                    let row_end = body[index].1.end_charpos as i64;
                    let extent = body.get(index + 1).map_or(row_end, |(_, next)| {
                        row_end.max(next.start_charpos as i64 - 1)
                    });
                    extent >= start
                })
                .unwrap_or(body.len())
        } else {
            body.len()
        };
        let visible_bottom = self.display_snapshot.regions.text_body.bottom()
            - self.display_snapshot.regions.outer.y;
        if vscroll_shift.is_some() && projected_y.is_none() {
            // Let the partial walk's tail loop regenerate empty-line fillers
            // (`!displays_text`) up to `visible_bottom` so `indicate-empty-lines`
            // bottom clamping stays exact.
            let before_trim = reuse_end;
            while reuse_end > s && !body[reuse_end - 1].1.displays_text {
                reuse_end -= 1;
            }
            let trimmed_fillers = reuse_end < before_trim;
            if trimmed_fillers
                && (!curr.line_prefix.is_empty()
                    || curr.prefixes.is_any_active()
                    || body[reuse_end..before_trim]
                        .iter()
                        .any(|(_, row)| row.total_glyphs() > 0))
            {
                // Regenerating trimmed EOB fillers without walking the last
                // buffer line would drop `beyond_accessible_end_line_prefix`
                // (whether from buffer-local variables or text/overlay props).
                return None;
            }
            if dvpos > 0.0 {
                // Shifting rows down can push trailing text rows past the
                // physical text-body bottom; drop any off-screen rows.
                while reuse_end > s
                    && body[reuse_end - 1].1.pixel_y + dvpos >= visible_bottom - 0.001
                {
                    reuse_end -= 1;
                }
            }
        }
        if reuse_end <= s {
            return None;
        }
        let last = reuse_end - 1;
        let (last_idx, last_row) = body[last];
        let exposed_text_y = last_row.pixel_y + dvpos + last_row.height_px;
        let walk_start_pos = match body.get(reuse_end) {
            Some((_, row)) => row.start_charpos as i64,
            None => {
                // Without a following retained row to supply `start_charpos`,
                // resuming a partial tail walk at `last_row.end_charpos + 1` is
                // only sound when `last_row` ended cleanly on a literal buffer
                // newline (not right-truncated, not a string newline, not an
                // ellipsis, not selective-display-skipped) and `end_charpos`
                // points to `'\n'` in the live buffer.
                if projected_y.is_none() && !last_row.ends_at_zv {
                    if curr.selective_display != 0
                        || last_row.continued
                        || last_row.ends_in_ellipsis
                        || last_row.ends_in_newline_from_string
                    {
                        return None;
                    }
                    if !self.display_snapshot.rows.is_empty()
                        && !self.row_has_clean_buffer_newline_boundary(last_idx, last_row)
                    {
                        return None;
                    }
                    if let Some(buffer) = live_buffer
                        && !self.row_ends_at_live_buffer_newline_for_matrix_row(
                            last_idx, last_row, buffer,
                        )
                    {
                        return None;
                    }
                }
                self.next_buffer_row_start_for_matrix_row(last_idx, last_row)? as i64
            }
        };
        if vscroll_shift.is_some() && projected_y.is_none() {
            // 1. If the last reused row already rendered ZV (e.g. an EOB
            //    `after-string` overlay or a buffer without a trailing newline),
            //    starting the partial walk at `end_charpos + 1` clamps to ZV and
            //    would run EOB tail rendering a second time.
            // 2. If the walk would start at ZV with an active `line-prefix`
            //    (even with zero prior fillers), it would miss capturing
            //    `beyond_accessible_end_line_prefix`.
            // 3. Bound reused body rows against `curr`'s exact `matrix_body_rows`
            //    (matching `window_geometry.rs:391-403`) so reused or exposed rows
            //    can never collide with `allocated_mode_line_row`.
            let top_chrome = body[0].0;
            let bottom_chrome = usize::from(self.display_snapshot.regions.mode_line.is_some());
            let matrix_body_rows = curr
                .smallest_opened_font_height
                .and_then(|_| curr.glyph_matrix_rows)
                .map(|cap| {
                    cap.saturating_sub(top_chrome.saturating_add(bottom_chrome))
                        .max(curr.viewport_rows)
                })
                .unwrap_or(curr.viewport_rows);
            let reused_count = reuse_end - s;
            let exposes_tail = exposed_text_y < visible_bottom - 0.001;
            let capacity_exceeded = if exposes_tail {
                reused_count >= matrix_body_rows
            } else {
                reused_count > matrix_body_rows
            };
            let prefix_at_zv = walk_start_pos >= curr.buffer_size
                && (!curr.line_prefix.is_empty() || curr.prefixes.is_any_active());
            if last_row.ends_at_zv || prefix_at_zv || capacity_exceeded {
                return None;
            }
        }
        self.build_shifted_prefix_replay(
            curr,
            &body,
            s,
            last,
            dvpos,
            walk_start_pos,
            exposed_text_y,
            vscroll_shift.is_some()
                && projected_y.is_none()
                && exposed_text_y < visible_bottom - 0.001,
            visible_bottom,
            false,
        )
    }

    /// Materialize a shifted leading prefix `body[s..=last]` into a
    /// [`ScrollReplay`], remapping matrix row indices and snapshot coordinates
    /// uniformly by `dvpos`. Shared by [`Self::scroll_replay_for_placement`]
    /// and [`Self::edit_scroll_replay`].
    #[allow(clippy::too_many_arguments)]
    fn build_shifted_prefix_replay(
        &self,
        curr: &RetainedWindowKey,
        body: &[(usize, &MatrixRow)],
        s: usize,
        last: usize,
        dvpos: f32,
        walk_start_pos: i64,
        exposed_text_y: f32,
        extend_exposed_tail_count: bool,
        visible_bottom: f32,
        edit: bool,
    ) -> Option<ScrollReplay> {
        if dvpos != 0.0
            && body[s..=last].iter().any(|(_, row)| {
                row.contains_window_fitted_video()
                    && (dvpos.abs() > 0.001 || (row.pixel_y + dvpos).floor() != row.pixel_y.floor())
            })
        {
            // A window-fitted video's height is derived from
            // `body_bottom - row.pixel_y`; moving the row vertically without
            // re-laying it out leaves stale fitted height.
            return None;
        }
        let reused_count = last - s + 1;
        let dvpos_i64 = dvpos.round() as i64;
        // old matrix row index -> new matrix row index for each reused row.
        let mut remap: rustc_hash::FxHashMap<i64, i64> =
            rustc_hash::FxHashMap::with_capacity_and_hasher(reused_count, Default::default());
        let mut reused_rows = Vec::with_capacity(reused_count);
        for p in s..=last {
            // A shift mutates placement (pixel_y), so this reuse is a real
            // copy; verbatim reuse elsewhere is a refcount bump.
            let mut shifted = GlyphRow::clone(body[p].1);
            shifted.pixel_y += dvpos;
            shifted.cursor_col = None;
            shifted.cursor_type = None;
            shifted.keep_appearance_of(body[p].1);
            remap.insert(body[p].0 as i64, body[p - s].0 as i64);
            reused_rows.push((body[p - s].0, MatrixRow::new(shifted)));
        }
        let reused_row_snapshots = self
            .display_snapshot
            .rows
            .iter()
            .filter_map(|row| {
                remap.get(&row.row).map(|&new_row| {
                    let mut row = row.clone();
                    row.row = new_row;
                    row.y += dvpos_i64;
                    row
                })
            })
            .collect();
        let reused_points = self
            .display_snapshot
            .points
            .iter()
            .filter_map(|point| {
                remap.get(&point.row).map(|&new_row| {
                    let mut point = point.clone();
                    point.row = new_row;
                    point.y += dvpos_i64;
                    point
                })
            })
            .collect();
        let reused_point_rows = self.display_snapshot.point_rows.as_ref().map(|points| {
            neovm_core::window::DisplayPointRows {
                rows: points
                    .rows
                    .iter()
                    .filter_map(|row| {
                        let new_row = *remap.get(&row.row())?;
                        Some(row.replaced_placement(new_row, row.y() + dvpos_i64, 0))
                    })
                    .collect(),
            }
        });
        let reused_display_strings = self
            .display_snapshot
            .display_strings
            .map_rows(|row| remap.get(&row).copied());
        let mut exposed_row_count = body.len().saturating_sub(reused_count);
        if extend_exposed_tail_count {
            let remaining_rows = ((visible_bottom - exposed_text_y) / curr.char_height.max(1.0))
                .ceil()
                .max(1.0) as usize;
            exposed_row_count = exposed_row_count
                .max(remaining_rows)
                .max(curr.viewport_rows.saturating_sub(reused_count));
        }
        Some(ScrollReplay {
            dvpos,
            reused_rows,
            reused_row_snapshots,
            reused_points,
            reused_point_rows,
            reused_display_strings,
            walk_start: PartialBodyWalkStart::new(walk_start_pos),
            exposed_row_base: body.get(last - s + 1).map_or(body[last].0 + 1, |row| row.0),
            exposed_row_count,
            exposed_text_y,
            new_window_start: curr.window_start,
            new_point: curr.point,
            bound_walk: false,
            expected_walk: None,
            chrome: None,
            chrome_memo: None,
            one_line_contract: None,
            sync: None,
            edit,
            face_generation: self.face_generation,
            reused_line_number_pixel_width: self.display_snapshot.line_number_pixel_width,
        })
    }

    /// True when `row.end_charpos` points to a literal `'\n'` character in
    /// `buffer` (so `row.end_charpos + 1` is the exact start of the next source
    /// line, never mid-line, on an unconsumed `'\n'`, or past a right-truncated
    /// tail).
    fn row_ends_at_live_buffer_newline(
        row: &GlyphRow,
        buffer: &neovm_core::buffer::Buffer,
    ) -> bool {
        let byte = buffer
            .char_pos_to_emacs_byte_pos_clamped(neovm_core::buffer::CharPos0::new(row.end_charpos));
        buffer.is_at_newline(byte)
    }

    fn truncated_end_for_row(
        &self,
        matrix_row_idx: usize,
    ) -> Option<neovm_core::buffer::LispCharPos1> {
        self.display_snapshot
            .rows
            .iter()
            .find(|snap| snap.row == matrix_row_idx as i64)
            .and_then(|snap| snap.truncated_end_buffer_pos)
    }

    /// True when `row` carries only a right-truncation fringe arrow on a
    /// non-continued, non-left-truncated, LTR text row (`truncate-lines = t`).
    /// That bitmap depends solely on the row's own text and window width, so
    /// vertical scroll shifts and edits strictly below the row leave it
    /// invariant (GNU `draw_window_fringes`, `src/fringe.c:1220-1308`).
    fn row_has_only_invariant_right_truncation_fringe(
        &self,
        matrix_row_idx: usize,
        row: &GlyphRow,
    ) -> bool {
        row.left_fringe_bitmap.is_none()
            && !row.continued
            && !row.truncated_left
            && !row.reversed_p
            && self.truncated_end_for_row(matrix_row_idx).is_some()
    }

    fn next_buffer_row_start_for_matrix_row(
        &self,
        matrix_row_idx: usize,
        row: &GlyphRow,
    ) -> Option<usize> {
        if let Some(trunc_end) = self.truncated_end_for_row(matrix_row_idx) {
            if row.continued {
                return None;
            }
            trunc_end.to_char_pos().get().checked_add(1)
        } else {
            row.next_buffer_row_start()
        }
    }

    fn row_ends_at_live_buffer_newline_for_matrix_row(
        &self,
        matrix_row_idx: usize,
        row: &GlyphRow,
        buffer: &neovm_core::buffer::Buffer,
    ) -> bool {
        if let Some(trunc_end) = self.truncated_end_for_row(matrix_row_idx) {
            if row.continued {
                return false;
            }
            let byte = buffer.char_pos_to_emacs_byte_pos_clamped(trunc_end.to_char_pos());
            buffer.is_at_newline(byte)
        } else {
            Self::row_ends_at_live_buffer_newline(row, buffer)
        }
    }

    /// True when retained row `matrix_row_idx` ends cleanly on a literal
    /// buffer newline (no continuation, no ellipsis, no string-supplied
    /// newline; including right-truncated rows whose terminator is recorded in
    /// `truncated_end_buffer_pos`), so `next_buffer_row_start_for_matrix_row`
    /// is the exact source boundary of the following display line.
    fn row_has_clean_buffer_newline_boundary(&self, matrix_row_idx: usize, row: &GlyphRow) -> bool {
        if row.continued || row.ends_in_ellipsis || row.ends_in_newline_from_string {
            return false;
        }
        self.display_snapshot
            .rows
            .iter()
            .find(|snap| snap.row == matrix_row_idx as i64)
            .is_some_and(|snap| {
                if snap.truncated_end_buffer_pos.is_some() {
                    snap.end_source.is_buffer()
                } else {
                    snap.end_source == neovm_core::window::DisplayRowEndSource::BufferNewline
                }
            })
    }

    /// Build an edit replay (Phase 3 `try_window_id` analog) reusing the rows
    /// ABOVE the dirty span verbatim and partial-walking the dirty line + every
    /// row below it. `dirty_start` is the buffer's accumulated `changed_char_range`
    /// start. Reuses the [`ScrollReplay`] shape with `dvpos = 0` (no scroll, so
    /// the reused rows keep their position). Returns `None` (→ full rebuild) when
    /// the edit touches the very top visible row (nothing above to reuse) or the
    /// reuse predicate fails. The reused rows' charpos is valid because the edit
    /// is strictly below them.
    pub fn edit_replay(
        &self,
        curr: &RetainedWindowKey,
        damage: EditDamage,
        allow_below_reuse: bool,
    ) -> Option<ScrollReplay> {
        self.edit_replay_with(
            curr,
            damage,
            if allow_below_reuse {
                edit_sync::BelowReuse::Prove
            } else {
                edit_sync::BelowReuse::Off
            },
        )
    }

    /// [`Self::edit_replay`] with the below-reuse strategy spelled out:
    /// [`edit_sync::BelowReuse::Sync`] synchronizes the walk with the first
    /// unchanged row the way GNU's `try_window_id` does instead of proving
    /// ahead that every changed line stays one row.
    #[inline]
    pub(crate) fn edit_replay_with(
        &self,
        curr: &RetainedWindowKey,
        damage: EditDamage,
        below: edit_sync::BelowReuse,
    ) -> Option<ScrollReplay> {
        self.edit_replay_with_source_proof(curr, damage.into(), below, || {
            EditReplaySourceProof::Simple {
                newlines: damage.span_newlines(),
            }
        })
    }

    /// General Sync with a bounded-proof fallback. The FnOnce borrows source
    /// only for this synchronous decision; successful Sync never evaluates it.
    /// The callback/result is not cached or published to another mutator.
    #[inline]
    pub(crate) fn edit_replay_sync_lazy(
        &self,
        curr: &RetainedWindowKey,
        damage: EditReplayPositions,
        source_proof: impl FnOnce() -> EditReplaySourceProof,
    ) -> Option<ScrollReplay> {
        self.edit_replay_with_source_proof(
            curr,
            damage,
            edit_sync::BelowReuse::Sync {
                prove_fallback: true,
            },
            source_proof,
        )
    }

    fn edit_replay_with_source_proof(
        &self,
        curr: &RetainedWindowKey,
        damage: EditReplayPositions,
        below: edit_sync::BelowReuse,
        source_proof: impl FnOnce() -> EditReplaySourceProof,
    ) -> Option<ScrollReplay> {
        if !RetainedWindowKey::edit_eligible(&self.key, curr) {
            return None;
        }
        self.localized_replay_with_source_proof(curr, damage, below, source_proof)
    }

    /// Reuse unchanged leading rows when a localized bottom edit occurs
    /// together with a forward `window_start` shift and/or a GUI `vscroll`
    /// shift (e.g. a terminal redraw appending lines at EOB and re-anchoring
    /// the bottom of the window).
    ///
    /// Aligned with GNU `try_window_id` (`src/xdisp.c:22585-22835`): when all
    /// edits lie strictly after `curr.window_start` (`GIVE_UP (15)`), retained
    /// rows `[s..reuse_end)` whose source extents and pointer identities sit
    /// strictly before `damage.start()` are shifted by `dvpos` and kept, while
    /// the partial walk only relays the dirty/newly-exposed tail from
    /// `walk_start`.
    pub(crate) fn edit_scroll_replay(
        &self,
        curr: &RetainedWindowKey,
        damage: EditReplayPositions,
        live_buffer: Option<&neovm_core::buffer::Buffer>,
    ) -> Option<ScrollReplay> {
        if self.validity != MatrixValidity::Valid || !self.display_snapshot.regions_materialized {
            return None;
        }
        let vscroll_shift = RetainedWindowKey::edit_scroll_eligible(&self.key, curr)?;
        let dirty_start = damage.start();
        // GNU `try_window_id` GIVE_UP (15): decline if window start lies at or
        // past the beginning of the changed area.
        if curr.window_start >= dirty_start {
            return None;
        }
        let mut body: Vec<(usize, &MatrixRow)> = Vec::new();
        for (idx, row) in self.matrix.rows.iter().enumerate() {
            if !row.enabled || Self::is_chrome_role(row.role) {
                continue;
            }
            if !row.glyphs[GlyphArea::LeftMargin.index()].is_empty()
                || row.continued
                || row.truncated_left
            {
                return None;
            }
            if (row.left_fringe_bitmap.is_some() || row.right_fringe_bitmap.is_some())
                && row.displays_text
                && !self.row_has_only_invariant_right_truncation_fringe(idx, row)
            {
                return None;
            }
            body.push((idx, row));
        }
        if body.len() < 2 {
            return None;
        }
        let s = body.iter().position(|(_, row)| {
            row.displays_text && row.start_charpos as i64 == curr.window_start
        })?;
        // When shifting forward past earlier rows, prove `body[s - 1]` ended
        // cleanly at a literal buffer newline right before `curr.window_start`
        // so `body[s]` is not the continuation of an `after-string` / display
        // string owned by an overlay ending at `curr.window_start`.
        if s > 0 {
            let (prev_idx, prev_row) = body[s - 1];
            if !self.row_has_clean_buffer_newline_boundary(prev_idx, prev_row)
                || self.next_buffer_row_start_for_matrix_row(prev_idx, prev_row)
                    != Some(curr.window_start as usize)
            {
                return None;
            }
        }
        let row_extent_end = |index: usize| -> i64 {
            let (matrix_idx, row) = body[index];
            let mut end = row.end_charpos as i64;
            if let Some(trunc_end) = self.truncated_end_for_row(matrix_idx) {
                end = end.max(trunc_end.to_char_pos().get() as i64);
            }
            if row.ends_at_zv && row.displays_text {
                return end.max(self.key.buffer_size);
            }
            match body.get(index + 1) {
                Some((_, next)) if next.start_charpos > row.start_charpos => {
                    end.max(next.start_charpos as i64 - 1)
                }
                _ => end,
            }
        };
        let damage_first_by_charpos = (0..body.len())
            .position(|index| row_extent_end(index) >= dirty_start)
            .unwrap_or(body.len());
        let topology_dirty_start = dirty_start.saturating_sub(1);
        let mut first_dirty_by_charpos = (0..body.len())
            .position(|index| row_extent_end(index) >= topology_dirty_start)
            .unwrap_or(body.len());
        if first_dirty_by_charpos < damage_first_by_charpos
            && !edit_sync::row_has_boxed_glyph(body[first_dirty_by_charpos].1)
        {
            first_dirty_by_charpos = damage_first_by_charpos;
        }
        if first_dirty_by_charpos <= s {
            return None;
        }
        let row_pointers_stable = |row: &GlyphRow| {
            row.pointer_appearances().iter().all(|appearance| {
                let identity = appearance.source;
                let range_ok = identity.kind != GlyphPointerSourceKind::Buffer
                    || (identity.range_end as i64) < dirty_start;
                let anchor_ok = match identity.occurrence {
                    GlyphPointerOccurrenceIdentity::BufferDisplayReplacement { anchor, .. } => {
                        (anchor as i64) < dirty_start
                    }
                    _ => true,
                };
                range_ok && anchor_ok
            })
        };
        let stable_len = body[s..first_dirty_by_charpos]
            .iter()
            .take_while(|(_, row)| row_pointers_stable(row))
            .count();
        let mut reuse_end = s + stable_len;

        // Trim any trailing `!displays_text` empty-line fillers so the partial
        // walk regenerates them accurately up to `visible_bottom`.
        let before_trim = reuse_end;
        while reuse_end > s && !body[reuse_end - 1].1.displays_text {
            reuse_end -= 1;
        }
        if reuse_end < before_trim
            && (!curr.line_prefix.is_empty()
                || curr.prefixes.is_any_active()
                || body[reuse_end..before_trim]
                    .iter()
                    .any(|(_, row)| row.total_glyphs() > 0))
        {
            return None;
        }

        let vscroll_delta = vscroll_shift.map_or(0.0, |shift| shift.get() as f32);
        let dvpos = (body[0].1.pixel_y + vscroll_delta) - body[s].1.pixel_y;
        // Integer snapshot y coordinates (`row.y + dvpos.round()`) can drift by
        // 1px from `shifted.pixel_y` when `dvpos` is fractional; fail closed.
        if dvpos.fract() != 0.0 {
            return None;
        }
        let visible_bottom = self.display_snapshot.regions.text_body.bottom()
            - self.display_snapshot.regions.outer.y;
        if dvpos > 0.0 {
            while reuse_end > s && body[reuse_end - 1].1.pixel_y + dvpos >= visible_bottom - 0.001 {
                reuse_end -= 1;
            }
        }
        if reuse_end <= s {
            return None;
        }
        let last = reuse_end - 1;
        let (last_idx, last_row) = body[last];
        if last_row.ends_at_zv || !self.row_has_clean_buffer_newline_boundary(last_idx, last_row) {
            return None;
        }
        let expected_next_start = self.next_buffer_row_start_for_matrix_row(last_idx, last_row)?;
        let walk_start_pos = match body.get(reuse_end) {
            Some((_, next_row)) => {
                if next_row.start_charpos != expected_next_start {
                    return None;
                }
                next_row.start_charpos as i64
            }
            None => {
                // Verify `last_row` ends at a real newline in the live buffer
                // so neither an invisible / replaced suffix past its end nor a
                // partial truncation can be skipped or double-walked.
                let ends_at_real_newline = live_buffer.is_some_and(|buffer| {
                    self.row_ends_at_live_buffer_newline_for_matrix_row(last_idx, last_row, buffer)
                });
                if !ends_at_real_newline {
                    return None;
                }
                expected_next_start as i64
            }
        };
        let exposed_text_y = last_row.pixel_y + dvpos + last_row.height_px;
        let top_chrome = body[0].0;
        let bottom_chrome = usize::from(self.display_snapshot.regions.mode_line.is_some());
        let matrix_body_rows = curr
            .smallest_opened_font_height
            .and_then(|_| curr.glyph_matrix_rows)
            .map(|cap| {
                cap.saturating_sub(top_chrome.saturating_add(bottom_chrome))
                    .max(curr.viewport_rows)
            })
            .unwrap_or(curr.viewport_rows);
        let reused_count = reuse_end - s;
        let exposes_tail = exposed_text_y < visible_bottom - 0.001;
        let capacity_exceeded = if exposes_tail {
            reused_count >= matrix_body_rows
        } else {
            reused_count > matrix_body_rows
        };
        let prefix_at_zv = walk_start_pos >= curr.buffer_size
            && (!curr.line_prefix.is_empty() || curr.prefixes.is_any_active());
        if prefix_at_zv || capacity_exceeded {
            return None;
        }
        self.build_shifted_prefix_replay(
            curr,
            &body,
            s,
            last,
            dvpos,
            walk_start_pos,
            exposed_text_y,
            exposes_tail,
            visible_bottom,
            true,
        )
    }

    /// The text and its properties are unchanged. Rewalk the union of ALL old
    /// and new face-overlay spans, then synchronize with unchanged rows. Never
    /// use the monospace proof: a face can change font metrics and row height.
    pub(crate) fn face_overlay_replay(&self, curr: &RetainedWindowKey) -> Option<ScrollReplay> {
        let delta = WindowDelta::between(&self.key, curr);
        if !delta.overlays_changed
            || delta.text_changed
            || delta.properties_changed
            || delta.window_start_moved
            || !delta.vscroll_change.is_unchanged()
            || delta.other_changed
        {
            return None;
        }
        let (start, end) = self
            .key
            .face_overlay_coverage
            .damage(curr.face_overlay_coverage, self.key.window_start)?;
        self.localized_replay_with_source_proof(
            curr,
            EditReplayPositions::new(start, end, 0),
            edit_sync::BelowReuse::Sync {
                prove_fallback: false,
            },
            || EditReplaySourceProof::Rejected,
        )
    }

    fn localized_replay_with_source_proof(
        &self,
        curr: &RetainedWindowKey,
        damage: EditReplayPositions,
        below: edit_sync::BelowReuse,
        source_proof: impl FnOnce() -> EditReplaySourceProof,
    ) -> Option<ScrollReplay> {
        let allow_below_reuse = below.prove_allowed();
        let sync = matches!(below, edit_sync::BelowReuse::Sync { .. });
        let dirty_start = damage.start();
        let dirty_end_old = damage.end_old();
        if self.validity != MatrixValidity::Valid {
            return None;
        }
        if self.key.vscroll != curr.vscroll
            || !curr.scroll_margin.is_zero()
            || curr.display_line_numbers.point_motion_body_dependency()
                == PointMotionBodyDependency::EntireWindow
        {
            // Relative/visual prefixes live in GlyphArea::Text and depend on
            // point across the whole window. An edit can change point's line
            // even at the same charpos; neither above nor below row cloning
            // can preserve these numbers (GNU's try_window_id also declines).
            // A non-zero `scroll-margin` declines for the same reason as
            // `edit_sync::sync_layout_conditions` (GNU `try_window_id` aborts
            // when cursor enters either margin, src/xdisp.c:23091-23115):
            // appending or editing lines can push point into the bottom margin
            // where full layout must scroll, which localized replay never does.
            return None;
        }
        let mut body: Vec<(usize, &MatrixRow)> = Vec::new();
        for (idx, row) in self.matrix.rows.iter().enumerate() {
            if !row.enabled || Self::is_chrome_role(row.role) {
                continue;
            }
            if !row.glyphs[GlyphArea::LeftMargin.index()].is_empty()
                || row.continued
                || row.truncated_left
            {
                return None;
            }
            // Fringe bitmaps on TEXT rows are buffer-dependent decorations the
            // replay cannot re-derive. The indicate-empty-lines fillers past
            // EOB (!displays_text, left OR right side) are position-independent
            // and carry real ZV bounds, so they reuse like the placeholder.
            if (row.left_fringe_bitmap.is_some() || row.right_fringe_bitmap.is_some())
                && row.displays_text
                && !self.row_has_only_invariant_right_truncation_fringe(idx, row)
            {
                return None;
            }
            body.push((idx, row));
        }
        if body.is_empty() {
            return None;
        }
        // Box-run end ownership on a row's final glyph depends on the first
        // following source face (GNU `end_of_box_run_p`).  Therefore damage at
        // N has a one-character backwards dependency even when N begins the
        // next visual row.  Widening here keeps the replay proof local and
        // prevents a verbatim predecessor row from retaining stale Right/open
        // ownership after a face-property edit.
        let topology_dirty_start = dirty_start.saturating_sub(1);
        // A row's `end_charpos` is where its last GLYPH came from, which is
        // short of where the row really ends when it closes with text a
        // `display` string replaces (or invisible text): the string's glyphs
        // carry its start. GNU's MATRIX_ROW_END_CHARPOS is the iterator
        // position instead. The next row's start is that position, so a row
        // reaches at least up to it: an edit just past a line-final display
        // string otherwise left the string's row "clean", reused it verbatim
        // and walked the next row from the wrong matrix index.
        let row_extent_end = |index: usize| -> i64 {
            let (matrix_idx, row) = body[index];
            let mut end = row.end_charpos as i64;
            if let Some(trunc_end) = self.truncated_end_for_row(matrix_idx) {
                end = end.max(trunc_end.to_char_pos().get() as i64);
            }
            if row.ends_at_zv && row.displays_text {
                return end.max(self.key.buffer_size);
            }
            match body.get(index + 1) {
                Some((_, next)) if next.start_charpos > row.start_charpos => {
                    end.max(next.start_charpos as i64 - 1)
                }
                _ => end,
            }
        };
        let damage_first_by_charpos =
            (0..body.len()).position(|index| row_extent_end(index) >= dirty_start)?;
        // First dirty row = first body row whose OLD extent reaches the widened
        // source dependency. Rows above it have unchanged positions and box
        // terminals.
        // An edit on the window's FIRST row leaves nothing above to reuse, but
        // the rows below still reuse shifted (GNU `try_window_id` regenerates
        // from the first row and syncs up with the rest the same way); only
        // the above-only fallback at the end has nothing to offer then.
        let mut first_dirty_by_charpos =
            (0..body.len()).position(|index| row_extent_end(index) >= topology_dirty_start)?;
        // The lookbehind only matters for a row that carries a box face: its
        // final glyph's box-run ownership is the one thing that depends on
        // the next character. Under `sync` a plain predecessor is not pulled
        // into the walk (the prove path keeps its historical widening).
        if sync
            && first_dirty_by_charpos < damage_first_by_charpos
            && !edit_sync::row_has_boxed_glyph(body[first_dirty_by_charpos].1)
        {
            first_dirty_by_charpos = damage_first_by_charpos;
        }
        // A row's CHARPOS is unchanged above the edit, but its pointer
        // identities (mouse-face source ranges, display-replacement anchors)
        // carry the RANGE's positions, and a range reaching the edit point is
        // restructured by the insert itself — the end shifts, or the interval
        // splits around non-inheriting inserted text — which verbatim reuse
        // cannot reproduce. Reuse only the leading rows whose identities
        // provably cannot change (every buffer range strictly before the
        // edit), relaying the rest.
        let row_pointers_stable = |row: &GlyphRow| {
            row.pointer_appearances().iter().all(|appearance| {
                let identity = appearance.source;
                let range_ok = identity.kind != GlyphPointerSourceKind::Buffer
                    || (identity.range_end as i64) < dirty_start;
                let anchor_ok = match identity.occurrence {
                    GlyphPointerOccurrenceIdentity::BufferDisplayReplacement { anchor, .. } => {
                        (anchor as i64) < dirty_start
                    }
                    _ => true,
                };
                range_ok && anchor_ok
            })
        };
        let stable_prefix = body[..first_dirty_by_charpos]
            .iter()
            .take_while(|(_, row)| row_pointers_stable(row))
            .count();
        let mut first_dirty = first_dirty_by_charpos.min(stable_prefix);
        let pointer_shrunk_prefix = first_dirty < first_dirty_by_charpos;
        // A row that follows a newline inside a display or overlay string
        // starts in the middle of that string, but its buffer position is the
        // string's anchor. Restarting the walk there would draw the whole
        // string again below the rows it already has. Like GNU
        // `try_window_id` (xdisp.c:22863-22866), move up past the rows that
        // end in a newline from a string, to the row where that line begins.
        while first_dirty > 0 && body[first_dirty - 1].1.ends_in_newline_from_string {
            first_dirty -= 1;
        }
        let mut reused_rows = Vec::with_capacity(first_dirty);
        let mut above_indices: rustc_hash::FxHashSet<i64> =
            rustc_hash::FxHashSet::with_capacity_and_hasher(first_dirty, Default::default());
        for &(idx, row) in body.iter().take(first_dirty) {
            // Verbatim reuse is a refcount bump; only a row still carrying
            // cursor decoration pays a copy to strip it.
            let row = if row.cursor_col.is_some() || row.cursor_type.is_some() {
                let mut stripped = GlyphRow::clone(row);
                stripped.cursor_col = None;
                stripped.cursor_type = None;
                stripped.keep_appearance_of(row);
                MatrixRow::new(stripped)
            } else {
                MatrixRow::clone(row)
            };
            above_indices.insert(idx as i64);
            reused_rows.push((idx, row));
        }
        let mut reused_row_snapshots: Vec<DisplayRowSnapshot> = self
            .display_snapshot
            .rows
            .iter()
            .filter(|row| above_indices.contains(&row.row))
            .cloned()
            .collect();
        let mut reused_points: Vec<DisplayPointSnapshot> = self
            .display_snapshot
            .points
            .iter()
            .filter(|point| above_indices.contains(&point.row))
            .cloned()
            .collect();
        let mut reused_point_rows = self.display_snapshot.point_rows.as_ref().map(|points| {
            neovm_core::window::DisplayPointRows {
                rows: points
                    .rows
                    .iter()
                    .filter(|row| above_indices.contains(&row.row()))
                    .cloned()
                    .collect(),
            }
        });
        let mut reused_display_strings = self
            .display_snapshot
            .display_strings
            .map_rows(|row| above_indices.contains(&row).then_some(row));
        let dirty_row = body[first_dirty].1;
        // The dirty SPAN: every body row whose OLD extent intersects
        // `[dirty_start, dirty_end_old)` must be relaid — with property changes
        // feeding the accumulator, the span routinely covers the whole
        // refontified region, not just the edited line. Rows strictly below the
        // span are untouched content whose positions shift by the edit delta.
        // A pure insert has an empty old span (`dirty_end_old == dirty_start`),
        // which keeps the span at exactly the edited row.
        let damage_span_last = (damage_first_by_charpos..body.len())
            .take_while(|&i| {
                i == damage_first_by_charpos || (body[i].1.start_charpos as i64) < dirty_end_old
            })
            .last()
            .unwrap_or(damage_first_by_charpos);
        // The physical retry also includes any predecessor row pulled in by
        // box-topology lookbehind. Keep that extra row OUT of the edit's
        // line-structure proof: its contents did not change, only its final
        // edge ownership depends on the damaged source position.
        let span_last = damage_span_last.max(first_dirty);
        let span_count = span_last - first_dirty + 1;

        // BELOW-REUSE (full try_window_id, post-walk-validated). When this is a
        // simple insert into a monospace span that has rows below it, build
        // the plan OPTIMISTICALLY: reuse the rows below the span too (content
        // unchanged, charpos shifted by the inserted count, same pixel_y) and
        // BOUND the walk to the span rows. The render validates post-walk
        // against `expected_walk` (row count, no continuation, end-charpos and
        // height continuity with the first reused-below row); on failure it
        // bails to a replay-free relayout.
        // `allow_below_reuse` is the kill switch for this path, not a staging
        // gate: it defaults to TRUE at every `LayoutEngine` construction site,
        // so below-reuse is the production path. Tests flip it off to isolate
        // above-only reuse.
        if sync
            && let Some(plan) = edit_sync::RetainedEditBody::new(
                &body,
                edit_sync::EditSyncBodyRowIndex::new(first_dirty),
            )
            .and_then(|body| edit_sync::prepare_positions(self, body, damage))
        {
            #[cfg(test)]
            lazy_proof_test_support::note_sync_admission();
            return Some(ScrollReplay {
                dvpos: 0.0,
                reused_rows,
                reused_row_snapshots,
                reused_points,
                reused_point_rows,
                reused_display_strings,
                walk_start: PartialBodyWalkStart::new(dirty_row.start_charpos as i64),
                exposed_row_base: body[first_dirty].0,
                // The walk is not bounded by a row count: it runs until it
                // synchronizes with `plan` or reaches the window bottom.
                exposed_row_count: body.len() - first_dirty,
                exposed_text_y: dirty_row.pixel_y,
                new_window_start: curr.window_start,
                new_point: curr.point,
                bound_walk: false,
                expected_walk: None,
                chrome: None,
                chrome_memo: None,
                one_line_contract: None,
                sync: Some(plan.into()),
                edit: true,
                face_generation: self.face_generation,
                reused_line_number_pixel_width: self.display_snapshot.line_number_pixel_width,
            });
        }

        if allow_below_reuse {
            let delta = damage.delta();
            debug_assert_eq!(
                delta,
                curr.buffer_size - self.key.buffer_size,
                "EditDamage delta must equal the retained-key size delta"
            );
            // Every span row must be plain monospace text, and every span line
            // must PROVABLY still fit in one row after the insert (no wrap →
            // the rows below keep their pixel_y). The source callback below
            // certifies simple/char_width chars before bounded materialization,
            // so `(cols + delta) * char_width` is exact once both gates pass. Applying `delta` to every span row is over-conservative
            // (the insert lands in exactly one of them) but always safe.
            let walk_rows = || body[first_dirty..=span_last].iter().map(|(_, row)| *row);
            let damage_rows = || {
                body[damage_first_by_charpos..=damage_span_last]
                    .iter()
                    .map(|(_, row)| *row)
            };
            let monospace = damage_rows().all(|row| {
                let text_glyphs = &row.glyphs[GlyphArea::Text.index()];
                !text_glyphs.is_empty()
                    && text_glyphs
                        .iter()
                        .all(|g| (g.pixel_width - curr.char_width).abs() < 0.5)
            });
            let stays_one_row = damage_rows().all(|row| {
                let cols = row.glyphs[GlyphArea::Text.index()].len();
                (cols as f32 + delta.max(0) as f32) * curr.char_width
                    <= curr.partition.text_body().width
            });
            // Pointer identities on the rows below shift with the insert only
            // when their buffer positions lie entirely at/after it. A range
            // that BEGINS above the edit can be restructured by the insert
            // itself (a text-property interval splits around non-inheriting
            // inserted text), which no position shift reproduces — such rows
            // fall back to the above-only reuse below, which relays them.
            let below_pointers_shiftable = body.iter().skip(span_last + 1).all(|(_, row)| {
                row.pointer_appearances().iter().all(|appearance| {
                    let identity = appearance.source;
                    let range_ok = identity.kind != GlyphPointerSourceKind::Buffer
                        || identity.range_start as i64 >= dirty_start;
                    let anchor_ok = match identity.occurrence {
                        GlyphPointerOccurrenceIdentity::BufferDisplayReplacement {
                            anchor, ..
                        } => anchor as i64 >= dirty_start,
                        _ => true,
                    };
                    range_ok && anchor_ok
                })
            });
            // `delta == 0` is the props-only refontification frame: content and
            // positions below the span are bitwise unchanged, so below-reuse
            // needs no shift and no fit proof beyond the span rows themselves.
            // `delta < 0` is a delete: the span rows only shrink (never wrap),
            // and the deleted chars cannot be inspected — a deleted NEWLINE
            // changes the row structure, which the prove-ahead gates cannot
            // see, so deletes lean entirely on the post-walk `expected_walk`
            // validation (the merged line misses the end-charpos contract and
            // the replay bails). Pointer-appearance shifting is add-only, so
            // deletes additionally require pointer-free rows below.
            let below_pointer_free = || {
                body.iter()
                    .skip(span_last + 1)
                    .all(|(_, row)| row.pointer_appearances().is_empty())
            };
            // Line-structure invariant: below-reuse is sound only when the
            // edit did not add or remove a newline — the span's line count
            // (and with it every below row's pixel_y) is preserved exactly
            // when the NEW span's newline count equals the OLD span's. The
            // old span's content is gone, but its newline count survives in
            // the retained rows: each span row whose line end lies strictly
            // inside the old span contributed exactly one newline. Typing
            // keeps 1/1 (the jit-lock line region includes the trailing
            // newline both sides); Enter makes 1 new against 0 old (or 2
            // against 1 under font-lock); a newline-join delete makes 0
            // against 1 — all structure changes fall to above-only here, with
            // the post-walk validation as the backstop for anything subtler.
            let old_span_newlines = (damage_first_by_charpos..=damage_span_last)
                .filter(|&index| row_extent_end(index) < dirty_end_old)
                .count();
            if !pointer_shrunk_prefix
                && span_last + 1 < body.len()
                && monospace
                && stays_one_row
                && below_pointers_shiftable
                && (delta >= 0 || below_pointer_free())
                && matches!(source_proof(),
                    EditReplaySourceProof::Simple { newlines } if newlines == old_span_newlines)
            {
                let shift = |p: LispCharPos1| {
                    LispCharPos1::from_one_based_usize(
                        (p.to_one_based_usize() as i64 + delta) as usize,
                    )
                };
                let mut below_indices: rustc_hash::FxHashSet<i64> =
                    rustc_hash::FxHashSet::with_capacity_and_hasher(
                        body.len().saturating_sub(span_last + 1),
                        Default::default(),
                    );
                for &(idx, row) in body.iter().skip(span_last + 1) {
                    // A props-only frame (delta 0) shifts nothing: verbatim
                    // refcount reuse unless a stale cursor must be stripped.
                    if delta == 0 {
                        let row = if row.cursor_col.is_some() || row.cursor_type.is_some() {
                            let mut stripped = GlyphRow::clone(row);
                            stripped.cursor_col = None;
                            stripped.cursor_type = None;
                            stripped.keep_appearance_of(row);
                            MatrixRow::new(stripped)
                        } else {
                            MatrixRow::clone(row)
                        };
                        below_indices.insert(idx as i64);
                        reused_rows.push((idx, row));
                        continue;
                    }
                    let source = row;
                    let mut row = GlyphRow::clone(row);
                    row.cursor_col = None;
                    row.cursor_type = None;
                    // Positions and cursor decoration only: it draws what it drew.
                    row.keep_appearance_of(source);
                    // Every enabled body row below the edit sits at a real buffer
                    // position past the insert point, so all of them move by the
                    // inserted count — including empty lines (which carry their
                    // line's charpos) and the trailing EOB placeholder (which
                    // carries ZV, and ZV moves by `delta`). A full rebuild of the
                    // post-edit state reproduces exactly these shifted positions.
                    // Glyphs that map to no buffer position (the empty-row face
                    // anchor and `:extend` fill, charpos `NO_BUFFER_POSITION`)
                    // keep their sentinel.
                    row.start_charpos = (row.start_charpos as i64 + delta) as usize;
                    row.end_charpos = (row.end_charpos as i64 + delta) as usize;
                    for area in row.glyphs.iter_mut() {
                        for g in area.iter_mut() {
                            g.provenance = g
                                .provenance
                                .shifted_buffer_positions(dirty_start.max(0) as usize, delta);
                        }
                    }
                    // String indices are row-local string coordinates and do
                    // not move. Replacement coverage is occurrence-wide, so
                    // shift each row side-table entry exactly once.
                    row.shift_string_source_buffer_positions(dirty_start.max(0) as usize, delta);
                    // Pointer identities carry buffer positions too (mouse-face
                    // source ranges, display-replacement anchors); a range that
                    // crosses the relaid row into these reused rows must key
                    // identically to the fresh appearance the relaid row got,
                    // or hover paints the pieces separately.
                    // Add-only API; deletes are gated to pointer-free rows
                    // above, so a negative delta never reaches this call with
                    // anything to shift.
                    if delta > 0 {
                        row.shift_pointer_appearance_buffer_positions(
                            dirty_start.max(0) as u64,
                            delta as u64,
                        );
                    }
                    below_indices.insert(idx as i64);
                    reused_rows.push((idx, MatrixRow::new(row)));
                }
                for snap in self
                    .display_snapshot
                    .rows
                    .iter()
                    .filter(|r| below_indices.contains(&r.row))
                {
                    let mut snap = snap.clone();
                    snap.start_buffer_pos = snap.start_buffer_pos.map(shift);
                    snap.end_buffer_pos = snap.end_buffer_pos.map(shift);
                    snap.truncated_end_buffer_pos = snap.truncated_end_buffer_pos.map(shift);
                    reused_row_snapshots.push(snap);
                }
                for point in self
                    .display_snapshot
                    .points
                    .iter()
                    .filter(|p| below_indices.contains(&p.row))
                {
                    let mut point = point.clone();
                    point.buffer_pos = shift(point.buffer_pos);
                    reused_points.push(point);
                }
                if let (Some(reused), Some(original)) =
                    (&mut reused_point_rows, &self.display_snapshot.point_rows)
                {
                    reused.rows.extend(
                        original
                            .rows
                            .iter()
                            .filter(|row| below_indices.contains(&row.row()))
                            .map(|row| row.replaced_placement(row.row(), row.y(), delta)),
                    );
                }
                let below_display_strings = self
                    .display_snapshot
                    .display_strings
                    .map_rows_and_positions(
                        |row| below_indices.contains(&row).then_some(row),
                        &shift,
                    );
                reused_display_strings = reused_display_strings.merge(&below_display_strings);
                let span_end_row = body[span_last].1;
                return Some(ScrollReplay {
                    dvpos: 0.0,
                    reused_rows,
                    reused_row_snapshots,
                    reused_points,
                    reused_point_rows,
                    reused_display_strings,
                    walk_start: PartialBodyWalkStart::new(dirty_row.start_charpos as i64),
                    exposed_row_base: body[first_dirty].0,
                    // Bound the walk to the dirty span's rows (no body row is
                    // continued, so every span line occupies exactly one row).
                    exposed_row_count: span_count,
                    exposed_text_y: dirty_row.pixel_y,
                    new_window_start: curr.window_start,
                    new_point: curr.point,
                    bound_walk: true,
                    expected_walk: Some(ExpectedBoundWalk {
                        last_row_end_charpos: (span_end_row.end_charpos as i64 + delta) as usize,
                        total_height_px: walk_rows().map(|row| row.height_px).sum(),
                        row_count: span_count,
                    }),
                    chrome: None,
                    chrome_memo: None,
                    one_line_contract: None,
                    sync: None,
                    edit: true,
                    face_generation: self.face_generation,
                    reused_line_number_pixel_width: self.display_snapshot.line_number_pixel_width,
                });
            }
        }

        // Above-only reuse with no row above the edit is a full walk in
        // disguise; let the plain rebuild own that frame.
        if reused_rows.is_empty() {
            return None;
        }
        Some(ScrollReplay {
            dvpos: 0.0,
            reused_rows,
            reused_row_snapshots,
            reused_points,
            reused_point_rows,
            reused_display_strings,
            walk_start: PartialBodyWalkStart::new(dirty_row.start_charpos as i64),
            exposed_row_base: body[first_dirty].0,
            exposed_row_count: body.len() - first_dirty,
            exposed_text_y: dirty_row.pixel_y,
            new_window_start: curr.window_start,
            new_point: curr.point,
            bound_walk: false,
            expected_walk: None,
            chrome: None,
            chrome_memo: None,
            one_line_contract: None,
            sync: None,
            edit: true,
            face_generation: self.face_generation,
            reused_line_number_pixel_width: self.display_snapshot.line_number_pixel_width,
        })
    }
}

/// Per-frame layout instrumentation — THE gate metric for every phase.
///
/// Reset at the top of each `layout_frame_rust`, populated as the frame is
/// committed, and read by the bench harness. Each phase ships ONLY when its
/// bench cases prove the win on relaid-row-count, not wall-time alone (spec §7).
#[derive(Clone, Debug, Default)]
pub struct LayoutStats {
    /// The accepted reuse decision for each content window in this frame.
    /// A sibling's reused rows (including a still minibuffer) grant no reuse
    /// authority to this window's derived presentation products.
    pub window_classes:
        rustc_hash::FxHashMap<neomacs_display_protocol::DisplayWindowId, LayoutClass>,
    /// Calls entering the actual coverage exporter, including declined
    /// attempts. A renewed surface incurs no export work for this window.
    pub coverage_export_calls:
        rustc_hash::FxHashMap<neomacs_display_protocol::DisplayWindowId, usize>,
    /// Buffer-text ("body") rows laid out from scratch this frame. THE
    /// rank-1 gate metric: Phase 1 cursor-only must drive this to 0.
    pub relaid_body_rows: usize,
    /// Chrome rows (mode/header/tab line) laid out this frame. Chrome is always
    /// re-walked (spec §4.2), so this stays nonzero even on the fast paths.
    pub relaid_chrome_rows: usize,
    /// Rows reused verbatim from the retained matrix. Phase 0a: 0.
    pub reused_rows: usize,
    /// Rows reused with a uniform vertical shift. Phase 0a: 0.
    pub reused_shifted_rows: usize,
    /// Windows classified `Full` this frame. Phase 0a: all of them.
    pub full_windows: usize,
    /// Windows that took the cursor-only fast path (Phase 1).
    pub cursor_only_windows: usize,
    /// Subset of body replays restored from an older prepared viewport.
    pub prepared_windows: usize,
    /// Windows that took the pure-scroll fast path (Phase 2).
    pub scroll_windows: usize,
    /// Windows that took the localized-edit fast path (Phase 3).
    pub edit_windows: usize,
    /// Wall-time spent evaluating the reuse predicate (Phase 0a: ~0). Tracked
    /// because the predicate could approach relayout cost for screenfuls of
    /// short rows when the dirty set is small (spec §6).
    pub reuse_predicate_cpu: std::time::Duration,
    /// Chrome rows installed from the retained matrix instead of walked.
    ///
    /// Without this, `relaid_chrome_rows` counted every enabled chrome row
    /// whether or not it was re-walked, so the stat COULD NOT show chrome
    /// reuse and a change that altered chrome cost left the numbers
    /// untouched.
    pub reused_chrome_rows: usize,
    /// ADMITTED WORK, not emitted rows. Everything above counts what the
    /// frame produced; these count what it spent to decide, which is where
    /// two regressions hid in one day: a chrome reuse that deep-cloned a
    /// snapshot per frame, and a composition scan that swept the whole
    /// buffer per window per frame. Both left every row counter identical.
    /// A statistic that cannot move when the cost moves is worse than none.
    pub buffer_snapshots_built: usize,
    /// Number of bounded-snapshot retries triggered by `CategoryCaptureMissed`
    /// during this frame.
    pub category_capture_retries: usize,
    /// Bytes of buffer text handed to the automatic-composition scan this
    /// frame. Proportional to BUFFER size today; it should be proportional to
    /// what is visible. Bytes rather than characters so the instrument stays
    /// O(1).
    pub composition_bytes_scanned: usize,
    /// Copy-on-write copies of buffer text since the previous accepted frame
    /// (`neovm_core::buffer::text_snapshot`). A snapshot that outlived its
    /// layout makes the next edit copy the whole buffer; steady-state typing
    /// under `NEOMACS_TEXT_SNAPSHOT=share` must keep this at 0.
    pub buffer_text_cow_copies: usize,
    /// Copy-on-write copies of buffer `TextPropertyTable`s since the previous
    /// accepted frame (`neovm_core::buffer::text_snapshot`). Post-walk
    /// fontification (`RowsFontificationDemand::ensure`) must drop the buffer
    /// snapshot before mutating text properties so this stays 0.
    pub buffer_text_props_cow_copies: usize,
    /// Mini-windows that stood still this frame: every row reused through the
    /// cursor-only replay (`NEOMACS_LAYOUT_MINI_STILL`).
    pub mini_window_still: usize,
    /// Chrome rows evaluated this frame but installed from the previous
    /// frame's row because the evaluation rendered the same
    /// (`NEOMACS_CHROME_MEMO`). They are still counted in
    /// `relaid_chrome_rows`: the mode line WAS evaluated.
    pub chrome_memo_hits: usize,
    /// Number of callback-inhibited exhaustion-snapshot fallback passes run to
    /// publish this frame (0 for every ordinary converging frame).
    pub exhaustion_snapshot_passes: usize,
    /// Number of post-prepass freshness rechecks performed on this frame
    /// (0 when no fontification callback ran).
    pub prepass_freshness_rechecks: usize,
    /// Number of chrome outputs cloned/rooted for ExhaustionSnapshot reuse
    /// during this frame (0 on every zero-retry converging frame).
    pub chrome_exhaustion_captures: usize,
}

#[cfg(test)]
thread_local! {
    static MINI_STILL_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Force `NEOMACS_LAYOUT_MINI_STILL` on this thread (tests only).
#[cfg(test)]
pub(crate) fn set_mini_window_still_for_test(enabled: Option<bool>) {
    MINI_STILL_OVERRIDE.with(|cell| cell.set(enabled));
}

/// `NEOMACS_LAYOUT_MINI_STILL=on` (P3.5 D): the mini-window is retained and
/// may take the cursor-only replay when nothing it displays changed. Read
/// once per process; default on. Explicit off keeps the full mini-window walk.
pub(crate) fn mini_window_still_enabled() -> bool {
    #[cfg(test)]
    if let Some(enabled) = MINI_STILL_OVERRIDE.with(|cell| cell.get()) {
        return enabled;
    }
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        matches!(
            std::env::var("NEOMACS_LAYOUT_MINI_STILL")
                .ok()
                .map(|value| value.trim().to_ascii_lowercase())
                .as_deref(),
            None | Some("on" | "1" | "true" | "yes")
        )
    })
}

impl LayoutStats {
    /// Total rows laid out from scratch this frame (body + chrome).
    pub fn relaid_rows(&self) -> usize {
        self.relaid_body_rows + self.relaid_chrome_rows
    }

    /// Total windows laid out this frame, across all classifications.
    pub fn total_windows(&self) -> usize {
        self.full_windows + self.cursor_only_windows + self.scroll_windows + self.edit_windows
    }

    /// Bump the per-class window counter for one laid-out window.
    pub fn record_window_class(
        &mut self,
        window: neomacs_display_protocol::DisplayWindowId,
        class: LayoutClass,
    ) {
        self.window_classes.insert(window, class);
        match class {
            LayoutClass::Full => self.full_windows += 1,
            LayoutClass::CursorOnly => self.cursor_only_windows += 1,
            LayoutClass::Scroll => self.scroll_windows += 1,
            LayoutClass::Edit => self.edit_windows += 1,
        }
    }
}

#[cfg(test)]
#[path = "incremental_layout/tests/scroll_classifier_test.rs"]
mod scroll_classifier_tests;

#[cfg(test)]
#[path = "incremental_layout/tests/edit_sync_lazy_proof_support.rs"]
pub(crate) mod lazy_proof_test_support;

#[cfg(test)]
#[path = "incremental_layout/tests/buffer_mutation_test.rs"]
mod buffer_mutation_tests;

#[cfg(test)]
#[path = "incremental_layout/tests/retained_face_gather_boundary_test.rs"]
mod retained_face_gather_boundary_tests;
