//! Bridge between neovm-core data types and the layout engine.
//!
//! Provides functions to build `WindowParams` and `FrameParams` from
//! the Rust Context's state, replacing C FFI data sources.
//!
//! | Knob | Default | Values | Gate |
//! | --- | --- | --- | --- |
//! | `NEOMACS_LAYOUT_LINE_COUNT` | `on` | `off`, `on`, `verify` | Count source newlines with `memchr` over the same backend chunks; verify compares with the scalar scan. |
//! | `NEOMACS_LAYOUT_PROPERTY_KEYS_INLINE` | `on` | `off`; `on`/`1`/`true`/`yes` | Store the canonical key directly; canonical-only ON avoids allocation, and aliases retain ordered heap storage. |
//! The numeric mode is read once per process. Indexed counts and byte-range
//! clamping precede the fallback scan in every mode. Concurrent readers share
//! only the initialized numeric mode; each scan borrows its own backend view
//! and creates no buffer-specific or Lisp-state cache.

use neomacs_display_protocol::face::TtySpaceIdentity;
use neovm_core::emacs_core::eval::VariableView;
use neovm_core::emacs_core::intern::intern;
use neovm_core::emacs_core::xfaces::realization::XfacesRealizationContextExt;
use neovm_core::face::realization::BasicFace;
use neovm_core::window::DisplayFrameExt;
use neovm_core::window::DisplayFrameManagerExt;
use std::cmp::Ordering;

mod divider_corners;
pub(crate) use divider_corners::{
    DividerCornerPolicy, divider_corner_at_path, divider_corner_policies,
};

mod borrowed_buffer;
mod buffer_snapshot;
pub(crate) use borrowed_buffer::BorrowedLayoutBuffer;
#[cfg(test)]
pub(crate) use buffer_snapshot::CATEGORY_PLIST_SCANS;
use buffer_snapshot::capture_string_composition_rules;
pub(crate) use buffer_snapshot::resolve_single_layout_var;
pub(crate) use buffer_snapshot::{
    AutoCompositionPolicy, AutomaticCompositionResolution, LayoutBufferSnapshot, OverlaySourceMode,
    overlay_source_mode,
};

#[cfg(test)]
#[path = "neovm_bridge/tests/property_keys_support.rs"]
pub(crate) mod property_keys_test_support;

#[cfg(test)]
#[path = "neovm_bridge/tests/property_keys_canonical_test.rs"]
mod property_keys_canonical_tests;

#[cfg(test)]
#[path = "neovm_bridge/tests/property_keys_alias_test.rs"]
mod property_keys_alias_tests;

#[cfg(test)]
#[path = "neovm_bridge/tests/effective_extent_progress_test.rs"]
mod effective_extent_progress_tests;

mod property_keys;
use property_keys::PropertyKeyOrder;

mod fixed_faces;
use fixed_faces::FixedFace;

mod face_colors;
use face_colors::{FaceColorAttributes, FaceColorState, TtyPaint, TtyPaintKey};
mod face_sources;
use face_sources::RootedFace;
pub(crate) use face_sources::{FaceDefinitions, RootedFaceTable};

use neovm_core::buffer::{
    Buffer, CharPos0, CharRange, EmacsByteLen, EmacsBytePos, EmacsByteRange, LispCharPos1,
    buffer::{BufferSlotInfo, lookup_buffer_slot_by_sym_id},
    overlay::{
        LiveOverlayView, OverlayList, OverlayPropertyAtPoint, OverlayPropertyFilter,
        OverlayPropertyResolver, OverlayRead,
    },
};
use neovm_core::emacs_core::effect_profile::{
    EffectScope, effect_name_from_lisp, effect_operation_from_lisp,
};
use neovm_core::emacs_core::image_catalog::image_scale_environment;
use neovm_core::emacs_core::invisibility::{Invisibility, text_prop_means_invisible};
use neovm_core::emacs_core::plist::plist_get;
use neovm_core::emacs_core::textprop::{DirectCharProperties, resolve_effective_char_property};
use neovm_core::emacs_core::value::{ValueKind, eq_value, list_to_vec};
use neovm_core::emacs_core::{Context, Value};
use neovm_core::face::{
    BoxBorder as NeoBoxBorder, BoxStyle as NeoBoxStyle, Color as NeoColor, Face as NeoFace,
    FaceDecoration, FaceHeight, FaceTable, FontWeight, UnderlinePosition as NeoUnderlinePosition,
    UnderlineStyle as NeoUnderlineStyle,
};
pub(crate) use neovm_core::window::WindowLayoutVariable as LayoutVar;
use neovm_core::window::{
    CursorTypeSymbol, Frame, FrameDivider, FrameId, VerticalScrollBarType, Window, WindowEndState,
    WindowId, resolve_window_scroll_bar_geometry,
};

use super::types::{
    DisplayLineNumbersMode, FrameParams, LineWrapMode, NobreakDisplayMode, VisualCursorSpec,
    WindowCursorRole, WindowKind, WindowParams,
};
use crate::coords::{
    clamped_lisp_charpos_to_layout_i64, layout_char_pos_from_i64, layout_emacs_byte_pos_from_i64,
    lisp_char_pos_to_layout_i64, lisp_charpos_to_layout_char_pos,
};
use crate::display_face_policy::BaseFacePolicy;
use crate::display_item::{DisplaySourceMappedFaceRun, GlyphlessAcronym, GlyphlessMethod};
use crate::display_origin::DisplayOrigin;
use crate::font::frame_metrics::{FaceSizeCandidate, FrameFontDomain, GraphicFontSizePx};
use crate::font::sizing::FontSizing;
use neomacs_display_protocol::TerminalColor;
use neomacs_display_protocol::cursor::{CursorBarWidth, CursorKind, CursorSpec};
use neomacs_display_protocol::face::{BasicFaceId, BoxLineWidth};
use neomacs_display_protocol::types::{FaceId, Rect};
use neomacs_display_protocol::{EffectsConfig, PresentedResizeEdge, ScrollBarThumbLength};
use strum::{EnumString, IntoStaticStr, VariantArray};

// Lazy native key identities only. Every query checks the registry epoch;
// concurrent mutators share no property values, overlay order or Lisp roots.
#[cfg(test)]
use crate::fixed_symbols::X_CURSOR_FORE_PIXEL;
use crate::fixed_symbols::{
    BAR as BAR_CURSOR_TYPE, CATEGORY as OVERLAY_CATEGORY_PROPERTY, CHARSET as CHARSET_PROPERTY,
    DEFAULT_FACE as DEFAULT_FACE_NAME, DISPLAY as DISPLAY_TEXT_PROPERTY,
    FACE as OVERLAY_FACE_PROPERTY, FRINGE_INDICATOR_ALIST, INVISIBLE as INVISIBLE_TEXT_PROPERTY,
    MODE_LINE_IN_NON_SELECTED_WINDOWS, NEOMACS_CURSOR_EFFECT, NOBREAK_CHAR_ASCII_DISPLAY,
    PRIORITY as OVERLAY_PRIORITY_PROPERTY, SCROLL_BAR_ADJUST_THUMB_PORTION,
    SCROLL_MINIBUFFER_CONSERVATIVELY, X_STRETCH_CURSOR,
};
use neovm_core::emacs_core::intern::WellKnown;

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
enum DisplayLineNumbersSymbol {
    Relative,
    Visual,
}

impl DisplayLineNumbersSymbol {
    fn from_symbol_name(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    #[cfg(test)]
    fn name(self) -> &'static str {
        self.into()
    }
}

impl DisplayLineNumbersMode {
    fn from_lisp_value(value: Option<Value>) -> Self {
        match value {
            // GNU dispatches only the two special symbols
            // (`xdisp.c` maybe_produce_line_number: `EQ (..., Qrelative)`
            // and `EQ (..., Qvisual)`); every other non-nil value — `t`,
            // the `'absolute` a user init sets, anything else truthy — is
            // ABSOLUTE line numbers. Rejecting unrecognized symbols here
            // switched the whole gutter off for
            // `(setq display-line-numbers-type 'absolute)` (issue #441).
            Some(value) if value.is_truthy() => {
                match DisplayLineNumbersSymbol::from_symbol_name(
                    value.as_bare_symbol_name().unwrap_or(""),
                ) {
                    Some(DisplayLineNumbersSymbol::Relative) => Self::Relative,
                    Some(DisplayLineNumbersSymbol::Visual) => Self::Visual,
                    // GNU's absolute: `t`, `'absolute`, any other truthy value.
                    None => Self::Absolute,
                }
            }
            _ => Self::Off,
        }
    }
}

/// Why a layout attempt's overlay view cannot certify the completed walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OverlayViewUnusable {
    /// The walk consumed at or past a window-range overlay view's end.
    Exhausted,
    /// A query read below a window-range overlay view's captured start floor.
    Underflow,
    /// A bounded category-plist capture encountered a category symbol outside
    /// its captured span and must retry with whole-buffer category capture.
    CategoryCaptureMissed,
    /// A live overlay view's generation stamp no longer matches the buffer's
    /// live index (Lisp mutated overlays mid-attempt).
    Stale,
}

enum LayoutOverlayIter<S, L> {
    Snapshot(S),
    Live(L),
}

impl<S, L> Iterator for LayoutOverlayIter<S, L>
where
    S: Iterator<Item = Value>,
    L: Iterator<Item = Value>,
{
    type Item = Value;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Snapshot(iter) => iter.next(),
            Self::Live(iter) => iter.next(),
        }
    }
}

/// Overlay view a layout attempt reads. Both variants implement [`OverlayRead`]
/// and dispatch statically without trait objects.
#[derive(Clone, Copy)]
pub(crate) enum LayoutOverlays<'a> {
    Snapshot(&'a OverlayList),
    Live(&'a LiveOverlayView),
}

impl<'a> LayoutOverlays<'a> {
    pub(crate) fn is_empty(self) -> bool {
        match self {
            Self::Snapshot(list) => OverlayRead::is_empty(list),
            Self::Live(live) => OverlayRead::is_empty(live),
        }
    }
    pub(crate) fn note_query_at_emacs_byte_pos(self, pos: EmacsBytePos) {
        match self {
            Self::Snapshot(list) => OverlayRead::note_query_at_emacs_byte_pos(list, pos),
            Self::Live(live) => OverlayRead::note_query_at_emacs_byte_pos(live, pos),
        }
    }
    pub(crate) fn may_contain_property(self, property: Value) -> bool {
        match self {
            Self::Snapshot(list) => OverlayRead::may_contain_property(list, property),
            Self::Live(live) => OverlayRead::may_contain_property(live, property),
        }
    }
    /// Record range-view underflow at `pos` BEFORE checking whether any
    /// overlay in this view may carry one of `properties`.
    ///
    /// Every absent-property or empty-view fast path must route through this
    /// helper (or call `note_query_at_emacs_byte_pos` before checking
    /// `is_empty`) so a window-range view queried below its capture floor
    /// still latches underflow and escalates to the whole-buffer retry.
    #[inline]
    pub(crate) fn may_contain_any_property_at(
        self,
        pos: EmacsBytePos,
        properties: impl IntoIterator<Item = Value>,
    ) -> bool {
        self.note_query_at_emacs_byte_pos(pos);
        if self.is_empty() {
            return false;
        }
        properties
            .into_iter()
            .any(|property| self.may_contain_property(property))
    }
    pub(crate) fn overlay_plist(self, overlay: Value) -> Option<Value> {
        match self {
            Self::Snapshot(list) => OverlayRead::overlay_plist(list, overlay),
            Self::Live(live) => OverlayRead::overlay_plist(live, overlay),
        }
    }
    pub(crate) fn overlay_get_named(self, overlay: Value, prop_name: Value) -> Option<Value> {
        match self {
            Self::Snapshot(list) => OverlayRead::overlay_get_named(list, overlay, prop_name),
            Self::Live(live) => OverlayRead::overlay_get_named(live, overlay, prop_name),
        }
    }
    pub(crate) fn overlay_applies_to_window(self, overlay: Value, window_id: Option<u64>) -> bool {
        match self {
            Self::Snapshot(list) => {
                OverlayRead::overlay_applies_to_window(list, overlay, window_id)
            }
            Self::Live(live) => OverlayRead::overlay_applies_to_window(live, overlay, window_id),
        }
    }
    pub(crate) fn overlay_start_emacs_byte_pos(self, overlay: Value) -> Option<EmacsBytePos> {
        match self {
            Self::Snapshot(list) => OverlayRead::overlay_start_emacs_byte_pos(list, overlay),
            Self::Live(live) => OverlayRead::overlay_start_emacs_byte_pos(live, overlay),
        }
    }
    pub(crate) fn overlay_end_emacs_byte_pos(self, overlay: Value) -> Option<EmacsBytePos> {
        match self {
            Self::Snapshot(list) => OverlayRead::overlay_end_emacs_byte_pos(list, overlay),
            Self::Live(live) => OverlayRead::overlay_end_emacs_byte_pos(live, overlay),
        }
    }
    pub(crate) fn overlays_at_emacs_byte_pos(self, pos: EmacsBytePos) -> Vec<Value> {
        match self {
            Self::Snapshot(list) => OverlayRead::overlays_at_emacs_byte_pos(list, pos),
            Self::Live(live) => OverlayRead::overlays_at_emacs_byte_pos(live, pos),
        }
    }
    #[cfg(test)]
    pub(crate) fn overlays_in_emacs_byte_range(self, range: EmacsByteRange) -> Vec<Value> {
        match self {
            Self::Snapshot(list) => OverlayRead::overlays_in_emacs_byte_range(list, range),
            Self::Live(live) => OverlayRead::overlays_in_emacs_byte_range(live, range),
        }
    }
    pub(crate) fn overlays_with_ranges_in_emacs_byte_range(
        self,
        range: EmacsByteRange,
    ) -> Vec<(Value, EmacsByteRange)> {
        match self {
            Self::Snapshot(list) => {
                OverlayRead::overlays_with_ranges_in_emacs_byte_range(list, range)
            }
            Self::Live(live) => OverlayRead::overlays_with_ranges_in_emacs_byte_range(live, range),
        }
    }
    pub(crate) fn next_boundary_after_emacs_byte_pos(
        self,
        pos: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        match self {
            Self::Snapshot(list) => OverlayRead::next_boundary_after_emacs_byte_pos(list, pos),
            Self::Live(live) => OverlayRead::next_boundary_after_emacs_byte_pos(live, pos),
        }
    }
    pub(crate) fn next_property_boundary_after_until_emacs_byte_pos(
        self,
        pos: EmacsBytePos,
        limit: EmacsBytePos,
        properties: &[Value],
    ) -> Option<EmacsBytePos> {
        match self {
            Self::Snapshot(list) => OverlayRead::next_property_boundary_after_until_emacs_byte_pos(
                list, pos, limit, properties,
            ),
            Self::Live(live) => OverlayRead::next_property_boundary_after_until_emacs_byte_pos(
                live, pos, limit, properties,
            ),
        }
    }
    pub(crate) fn highest_priority_overlay_property_value_at_emacs_byte_pos(
        self,
        pos: EmacsBytePos,
        property: Value,
        window_id: Option<u64>,
    ) -> Option<Value> {
        match self {
            Self::Snapshot(list) => {
                OverlayRead::highest_priority_overlay_property_value_at_emacs_byte_pos(
                    list, pos, property, window_id,
                )
            }
            Self::Live(live) => {
                OverlayRead::highest_priority_overlay_property_value_at_emacs_byte_pos(
                    live, pos, property, window_id,
                )
            }
        }
    }
    pub(crate) fn sort_overlay_ids_by_priority_desc_with(
        self,
        overlay_ids: &mut [Value],
        priority_of: &dyn Fn(Value) -> Option<Value>,
    ) {
        match self {
            Self::Snapshot(list) => {
                OverlayRead::sort_overlay_ids_by_priority_desc_with(list, overlay_ids, priority_of)
            }
            Self::Live(live) => {
                OverlayRead::sort_overlay_ids_by_priority_desc_with(live, overlay_ids, priority_of)
            }
        }
    }
    pub(crate) fn iter_overlays_at_emacs_byte_pos(
        self,
        pos: EmacsBytePos,
    ) -> impl Iterator<Item = Value> + 'a {
        match self {
            Self::Snapshot(list) => {
                LayoutOverlayIter::Snapshot(OverlayRead::iter_overlays_at_emacs_byte_pos(list, pos))
            }
            Self::Live(live) => {
                LayoutOverlayIter::Live(OverlayRead::iter_overlays_at_emacs_byte_pos(live, pos))
            }
        }
    }
    pub(crate) fn iter_overlays_in_accessible_emacs_byte_range(
        self,
        range: EmacsByteRange,
        accessible_end: EmacsBytePos,
    ) -> impl Iterator<Item = Value> + 'a {
        match self {
            Self::Snapshot(list) => LayoutOverlayIter::Snapshot(
                OverlayRead::iter_overlays_in_accessible_emacs_byte_range(
                    list,
                    range,
                    accessible_end,
                ),
            ),
            Self::Live(live) => {
                LayoutOverlayIter::Live(OverlayRead::iter_overlays_in_accessible_emacs_byte_range(
                    live,
                    range,
                    accessible_end,
                ))
            }
        }
    }
    pub(crate) fn resolve_overlay_property_at_emacs_byte_pos<R>(
        self,
        pos: EmacsBytePos,
        window_id: Option<u64>,
        property_value: R,
    ) -> OverlayPropertyAtPoint<'a, R>
    where
        R: OverlayPropertyResolver,
    {
        match self {
            Self::Snapshot(list) => OverlayRead::resolve_overlay_property_at_emacs_byte_pos(
                list,
                pos,
                window_id,
                property_value,
            ),
            Self::Live(live) => OverlayRead::resolve_overlay_property_at_emacs_byte_pos(
                live,
                pos,
                window_id,
                property_value,
            ),
        }
    }
}

pub(crate) trait LayoutBufferView {
    // Raw, frame-less buffer readers retain graphical classification. Window
    // snapshots must supply their actual frame target at construction.
    fn layout_display_target(&self) -> crate::display_property::DisplayPropertyTarget {
        crate::display_property::DisplayPropertyTarget::Graphical
    }
    /// Buffer-selected regexp tables for automatic composition of strings
    /// displayed in this window. Unibyte strings are excluded by their source,
    /// independently of the displayed buffer's own multibyte setting.
    fn layout_string_composition_rules(
        &self,
    ) -> Option<neovm_core::emacs_core::composite::AutomaticCompositionRules> {
        None
    }
    /// The evaluated `(when FORM . SPEC)` conditions of the walk this view
    /// serves; `structural()` for a view nothing evaluated for.
    fn layout_display_when_conditions(&self) -> crate::display_when::DisplayWhenConditions {
        crate::display_when::DisplayWhenConditions::structural()
    }
    fn layout_is_multibyte(&self) -> bool;
    fn layout_text_storage(&self) -> crate::unicode::EmacsTextStorage {
        crate::unicode::EmacsTextStorage::from_multibyte(self.layout_is_multibyte())
    }
    fn layout_buffer_local_value(&self, var: LayoutVar) -> Option<Value>;
    /// Per-window display table (`window-display-table`), if any.
    fn layout_window_display_table(&self) -> Option<Value> {
        None
    }
    fn layout_point_min_emacs_byte_pos(&self) -> EmacsBytePos;
    fn layout_point_max_emacs_byte_pos(&self) -> EmacsBytePos;
    fn layout_point_max_char_pos(&self) -> CharPos0;
    /// GNU `long_line_optimizations_p` for the displayed buffer
    /// (`src/xdisp.c:20646`): redisplay found a line above
    /// `long-line-threshold`, enabling its long-line shortcuts. A view that
    /// cannot prove the flag keeps the exact (unoptimized) walk.
    fn layout_long_line_optimizations_p(&self) -> bool {
        false
    }
    fn layout_total_emacs_byte_len(&self) -> EmacsByteLen;
    fn layout_char_pos_to_emacs_byte_pos(&self, charpos: CharPos0) -> EmacsBytePos;
    fn layout_emacs_byte_pos_to_char_pos(&self, bytepos: EmacsBytePos) -> CharPos0;
    fn layout_copy_emacs_byte_range_to(&self, range: EmacsByteRange, out: &mut Vec<u8>);
    fn layout_try_for_each_emacs_byte_range_chunk<E>(
        &self,
        range: EmacsByteRange,
        f: impl FnMut(&[u8]) -> Result<(), E>,
    ) -> Result<(), E>;
    fn layout_emacs_byte_at_pos(&self, pos: EmacsBytePos) -> Option<u8>;
    /// `\n`s in RANGE from the buffer's text line index, or `None` when the
    /// index does not serve this count and the caller scans.
    fn layout_indexed_newline_count(&self, _range: EmacsByteRange) -> Option<usize> {
        None
    }
    /// Position just past the `n`th `\n` in `[from, limit)`, and how many
    /// were crossed (fewer than `n` when `limit` came first). The buffer's
    /// `nth_newline_emacs_byte`: one `memchr` pass, or its text line index.
    fn layout_nth_newline_emacs_byte(
        &self,
        from: EmacsBytePos,
        limit: EmacsBytePos,
        n: usize,
    ) -> (EmacsBytePos, usize);
    /// Last `\n` in `[floor, from)`. The buffer's `prev_newline_emacs_byte`:
    /// `memrchr` over windows that widen back from `from`.
    fn layout_prev_newline_emacs_byte(
        &self,
        from: EmacsBytePos,
        floor: EmacsBytePos,
    ) -> Option<EmacsBytePos>;
    /// Prove the complete source has no text properties, including categories
    /// and aliases. Projected/unknown views must conservatively return false.
    fn layout_text_props_is_empty(&self) -> bool {
        false
    }
    fn layout_text_prop_at_emacs_byte_pos(&self, pos: EmacsBytePos, name: Value) -> Option<Value>;
    /// Char-indexed text property lookup for callers (such as
    /// `BufferTextSourceCursor`) that already hold a `CharPos0`, avoiding a
    /// `char -> byte -> char` round-trip on multibyte buffers.
    fn layout_text_prop_at_char_pos(&self, pos: CharPos0, name: Value) -> Option<Value> {
        let bytepos = self.layout_char_pos_to_emacs_byte_pos(pos);
        self.layout_text_prop_at_emacs_byte_pos(bytepos, name)
    }
    /// Direct char-indexed text property lookup when the caller already proved
    /// `name` may exist in this immutable view's text-property table.
    fn layout_text_prop_at_char_pos_known_possible(
        &self,
        pos: CharPos0,
        name: Value,
    ) -> Option<Value> {
        self.layout_text_prop_at_char_pos(pos, name)
    }
    /// Return PROPERTY from CATEGORY's symbol plist as captured for this
    /// immutable layout view. Live-buffer test adapters have no evaluator
    /// symbol environment and therefore use the default empty implementation.
    fn layout_category_symbol_property(&self, _category: Value, _property: Value) -> Option<Value> {
        None
    }
    /// Return CATEGORY's full symbol plist as captured for this immutable
    /// layout view (`Some(Value::NIL)` means captured and empty; `None` means
    /// uncaptured or no symbol environment is available, so callers must
    /// treat the category conservatively).
    fn layout_category_symbol_plist(&self, _category: Value) -> Option<Value> {
        None
    }
    #[cfg(test)]
    fn layout_next_text_prop_change_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Option<EmacsBytePos>;
    /// Next raw text-property interval boundary after `pos`, without comparing
    /// adjacent plists (single `find_id`, zero plist/cons reads). Layout
    /// run/face horizon queries only need a safe upper bound where properties
    /// might change and must not scan uncoalesced equal-plist runs.
    fn layout_next_text_prop_boundary_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Option<EmacsBytePos>;
    /// Char-indexed text-property interval boundary lookup for callers that
    /// already hold a `CharPos0`, avoiding a `char -> byte -> char -> byte -> char`
    /// conversion chain on multibyte buffers.
    fn layout_next_text_prop_boundary_after_char_pos(&self, pos: CharPos0) -> Option<CharPos0> {
        let bytepos = self.layout_char_pos_to_emacs_byte_pos(pos);
        self.layout_next_text_prop_boundary_after_emacs_byte_pos(bytepos)
            .map(|next| self.layout_emacs_byte_pos_to_char_pos(next))
    }
    /// Next position after `pos` where the single text property `name` changes
    /// (compared by `eq`), ignoring changes to any other property.  Mirrors the
    /// text-property half of GNU `next_single_char_property_change`.
    fn layout_next_single_text_prop_change_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        name: Value,
    ) -> Option<EmacsBytePos>;
    /// Bounded variant for display scans that only need the next boundary
    /// within the visible window (invisible/display): stops at `limit` and
    /// returns it as a soft boundary if `name` has not changed by then. Must
    /// NOT be used where the exact extent matters (e.g. mouse-face highlight).
    fn layout_next_single_text_prop_change_after_emacs_byte_pos_bounded(
        &self,
        pos: EmacsBytePos,
        name: Value,
        limit: EmacsBytePos,
    ) -> Option<EmacsBytePos>;
    fn layout_previous_single_text_prop_change_before_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        name: Value,
    ) -> Option<EmacsBytePos>;
    /// Direct GNU `get_property_and_range` (`src/intervals.c:2135-2168`) for a
    /// single text property at `pos`, unclipped by buffer narrowing (`BEGV`/`ZV`).
    fn layout_single_text_prop_unclipped_char_range(
        &self,
        pos: CharPos0,
        name: Value,
        max_len: Option<usize>,
    ) -> Option<(Value, CharPos0, CharPos0)>;
    /// Next position after `pos` where any of `keys` changes presence or
    /// value.  Explicit nil differs from absent; effective-property scans need
    /// that so an explicit nil can start or stop shadowing a lower-priority
    /// source.
    fn layout_next_watched_text_prop_state_change_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        keys: &[Value],
    ) -> Option<EmacsBytePos>;
    /// Previous position before `pos` where any of `keys` changes presence or
    /// value.  The active state is the one at `pos`.
    fn layout_previous_watched_text_prop_state_change_before_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        keys: &[Value],
    ) -> Option<EmacsBytePos>;
    /// True when `name` may occur in any interval of this layout view.  A
    /// false answer lets effective-value scans skip the boundary walk: the
    /// only remaining source is the view-constant `default-text-properties`.
    fn layout_text_prop_present_anywhere(&self, name: Value) -> bool;
    /// End of the char run from `pos` over which `syntax-table`/`category`
    /// are constant (see `TextPropertyTable::syntax_prop_free_run_end`).
    fn layout_syntax_prop_free_run_end_char_pos(&self, pos: CharPos0, cap: CharPos0) -> CharPos0;
    /// Start of the run containing `pos` over which `syntax-table`/`category`
    /// are constant in presence and value (backward companion).
    fn layout_previous_syntax_prop_state_run_start_char_pos(&self, pos: CharPos0) -> CharPos0;
    fn layout_overlays(&self) -> LayoutOverlays<'_>;
    /// Exclusive character end of a window-range overlay view, or `None` for
    /// a whole-buffer view. A walk that consumes at or past it was answered
    /// from a subset and must be retried with the whole buffer.
    fn layout_overlay_view_end_char(&self) -> Option<neovm_core::buffer::CharPos0> {
        None
    }
    /// True when this attempt queried the overlay view below its captured
    /// start. Such an answer may be missing overlays from before the view, so
    /// the walk must be retried with the whole-buffer view.
    fn layout_overlay_view_start_underflow(&self) -> bool {
        false
    }
    /// True when a bounded category-plist capture missed a category symbol
    /// outside its captured span.
    fn layout_category_capture_missed(&self) -> bool {
        false
    }
    /// True when a live overlay view detected a generation mismatch against
    /// the owning buffer's overlay index.
    fn layout_overlay_view_stale(&self) -> bool {
        false
    }
    /// Check whether this overlay view can certify a completed walk up to
    /// `window_end`. Returns the specific usability defect if the attempt must
    /// be discarded and retried.
    fn layout_overlay_view_unusable(
        &self,
        window_end: neovm_core::buffer::CharPos0,
    ) -> Option<OverlayViewUnusable> {
        if self.layout_overlay_view_stale() {
            return Some(OverlayViewUnusable::Stale);
        }
        if self.layout_overlay_view_start_underflow() {
            return Some(OverlayViewUnusable::Underflow);
        }
        if self.layout_category_capture_missed() {
            return Some(OverlayViewUnusable::CategoryCaptureMissed);
        }
        if self
            .layout_overlay_view_end_char()
            .is_some_and(|end| window_end.get() >= end.get())
        {
            return Some(OverlayViewUnusable::Exhausted);
        }
        None
    }
    /// Automatic-composition span whose first character is `pos`.
    ///
    /// These spans are compiled from the live Lisp rule table when the
    /// immutable layout snapshot is built.  A live-buffer adapter deliberately
    /// has none: it lacks the evaluator environment needed to resolve rules.
    fn layout_automatic_composition_spans(&self) -> &[CharRange] {
        &[]
    }
    /// Upper charpos bound of bounded automatic-composition capture when
    /// `auto-composition-mode` was active (`None` when disabled or whole-buffer).
    fn layout_automatic_composition_capture_end(&self) -> Option<CharPos0> {
        None
    }
    fn layout_automatic_composition_starting_at(&self, _pos: CharPos0) -> Option<CharRange> {
        None
    }
    fn layout_next_automatic_composition_start(
        &self,
        _pos: CharPos0,
        _limit: CharPos0,
    ) -> Option<CharPos0> {
        None
    }
    /// GNU `composition_gstring_width` of the automatic composition whose
    /// first character is `pos`, when the snapshot resolved it through the
    /// evaluator's rule machinery.  A live-buffer adapter has no evaluator
    /// environment, and a snapshot taken without one stores no advance, so
    /// the row writer falls back to measuring the composed text.
    fn layout_automatic_composition_advance_px(&self, _pos: CharPos0) -> Option<f32> {
        None
    }
}

/// The buffer-owned input needed while resolving named faces on display
/// strings.  Capturing this value keeps the display-source pipeline independent
/// of the much wider, non-object-safe [`LayoutBufferView`] interface.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BufferFaceRemapping {
    alist: Option<Value>,
}

impl BufferFaceRemapping {
    pub(crate) fn capture(buffer: &impl LayoutBufferView) -> Self {
        Self {
            alist: buffer.layout_buffer_local_value(LayoutVar::FaceRemappingAlist),
        }
    }

    fn alist(self) -> Option<Value> {
        self.alist
    }

    #[cfg(test)]
    pub(crate) fn empty() -> Self {
        Self { alist: None }
    }

    #[cfg(test)]
    pub(crate) fn for_alist(alist: Option<Value>) -> Self {
        Self { alist }
    }
}

/// ADMITTED-WORK counters, read and reset once per accepted frame into
/// [`crate::incremental_layout::LayoutStats`].
///
/// Process-wide atomics, matching the row-route telemetry next door: the
/// buffer snapshot is built far from the engine that owns the stats, and
/// threading a counter through every constructor would be worse than the
/// problem. Counting only -- nothing here decides anything.
pub(crate) static SNAPSHOTS_BUILT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
/// Chrome rows installed from a retained matrix rather than walked.
pub(crate) static CHROME_ROWS_REUSED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Take and reset both counters.
pub(crate) fn take_snapshot_work() -> (usize, usize, usize) {
    use std::sync::atomic::Ordering::Relaxed;
    (
        SNAPSHOTS_BUILT.swap(0, Relaxed),
        neovm_core::emacs_core::composite::take_bytes_scanned(),
        CHROME_ROWS_REUSED.swap(0, Relaxed),
    )
}

pub(crate) fn window_string_composition_rules(
    evaluator: &neovm_core::emacs_core::Context,
    window_id: neovm_core::window::WindowId,
) -> Option<neovm_core::emacs_core::composite::AutomaticCompositionRules> {
    let buffer_id = evaluator
        .frame_manager()
        .lookup_window(window_id)?
        .buffer_id()?;
    capture_string_composition_rules(
        evaluator.buffer_manager().get(buffer_id)?,
        evaluator.variables(),
        evaluator.symbol_mode(),
    )
}

pub(crate) fn current_string_composition_rules(
    evaluator: &neovm_core::emacs_core::Context,
) -> Option<neovm_core::emacs_core::composite::AutomaticCompositionRules> {
    capture_string_composition_rules(
        evaluator.buffer_manager().current_buffer()?,
        evaluator.variables(),
        evaluator.symbol_mode(),
    )
}

struct LayoutVarInfo {
    slot: Option<&'static BufferSlotInfo>,
    /// Whether [`LayoutBufferSnapshot`] captures this variable's DEFAULT
    /// value. Deliberately the historical curated subset: the snapshot falls
    /// back to the default only for these (e.g. `char-property-alias-alist`
    /// is a plain global that indent-bars mutates), while the rest — and the
    /// live-Buffer impl for ALL variables — return None without a local
    /// binding or slot. Widening this set changes display semantics; do it
    /// as its own change, not as a side effect of plumbing.
    captures_default: bool,
}

fn layout_var_info(var: LayoutVar) -> &'static LayoutVarInfo {
    use std::sync::OnceLock;
    use strum::VariantArray;
    static INFOS: OnceLock<Vec<LayoutVarInfo>> = OnceLock::new();
    &INFOS.get_or_init(|| {
        LayoutVar::VARIANTS
            .iter()
            .map(|var| {
                let sym_id = var.sym_id();
                LayoutVarInfo {
                    slot: lookup_buffer_slot_by_sym_id(sym_id),
                    captures_default: matches!(
                        var,
                        LayoutVar::AutoCompositionFunction
                            | LayoutVar::AutoCompositionMode
                            | LayoutVar::CharPropertyAliasAlist
                            | LayoutVar::DefaultTextProperties
                            | LayoutVar::DisplayFillColumnIndicator
                            | LayoutVar::DisplayFillColumnIndicatorCharacter
                            | LayoutVar::DisplayFillColumnIndicatorColumn
                            | LayoutVar::DisplayLineNumbers
                            | LayoutVar::DisplayLineNumbersCurrentAbsolute
                            | LayoutVar::DisplayLineNumbersMajorTick
                            | LayoutVar::DisplayLineNumbersMinorTick
                            | LayoutVar::DisplayLineNumbersOffset
                            | LayoutVar::DisplayLineNumbersWiden
                            | LayoutVar::DisplayLineNumbersWidth
                            | LayoutVar::FaceRemappingAlist
                            | LayoutVar::FontEncodingCharsetAlist
                            | LayoutVar::GlyphlessCharDisplay
                            | LayoutVar::LargeHscrollThreshold
                            | LayoutVar::LinePrefix
                            | LayoutVar::NeomacsCursorEffect
                            | LayoutVar::NeomacsCursorFollowGlyph
                            | LayoutVar::NeomacsVisualCursors
                            | LayoutVar::ShowTrailingWhitespace
                            | LayoutVar::StandardDisplayTable
                            | LayoutVar::WrapPrefix
                            | LayoutVar::WordWrapByCategory
                    ),
                }
            })
            .collect()
    })[var as usize]
}

#[cfg(test)]
static NEXT_TEXT_PROP_CHANGE_CALLS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn record_next_text_prop_change_call_for_test() {
    NEXT_TEXT_PROP_CHANGE_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn reset_next_text_prop_change_calls_for_test() {
    NEXT_TEXT_PROP_CHANGE_CALLS.store(0, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn next_text_prop_change_calls_for_test() -> usize {
    NEXT_TEXT_PROP_CHANGE_CALLS.load(std::sync::atomic::Ordering::Relaxed)
}

impl LayoutBufferView for Buffer {
    fn layout_is_multibyte(&self) -> bool {
        self.get_multibyte()
    }

    fn layout_buffer_local_value(&self, var: LayoutVar) -> Option<Value> {
        self.buffer_local_value_id(var.sym_id())
    }

    fn layout_point_min_emacs_byte_pos(&self) -> EmacsBytePos {
        self.point_min_emacs_byte_pos()
    }

    fn layout_point_max_emacs_byte_pos(&self) -> EmacsBytePos {
        self.point_max_emacs_byte_pos()
    }

    fn layout_point_max_char_pos(&self) -> CharPos0 {
        self.point_max_char_pos()
    }

    fn layout_long_line_optimizations_p(&self) -> bool {
        Buffer::long_line_optimizations_p(self)
    }

    fn layout_total_emacs_byte_len(&self) -> EmacsByteLen {
        self.total_emacs_byte_len()
    }

    fn layout_char_pos_to_emacs_byte_pos(&self, charpos: CharPos0) -> EmacsBytePos {
        self.char_pos_to_emacs_byte_pos_clamped(charpos)
    }

    fn layout_emacs_byte_pos_to_char_pos(&self, bytepos: EmacsBytePos) -> CharPos0 {
        self.emacs_byte_pos_to_char_pos_clamped(bytepos)
    }

    fn layout_copy_emacs_byte_range_to(&self, range: EmacsByteRange, out: &mut Vec<u8>) {
        self.copy_emacs_byte_range_to(range, out);
    }

    fn layout_try_for_each_emacs_byte_range_chunk<E>(
        &self,
        range: EmacsByteRange,
        f: impl FnMut(&[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        self.try_for_each_emacs_byte_range_chunk(range, f)
    }

    fn layout_emacs_byte_at_pos(&self, pos: EmacsBytePos) -> Option<u8> {
        self.emacs_byte_at_pos(pos)
    }

    fn layout_indexed_newline_count(&self, range: EmacsByteRange) -> Option<usize> {
        // The layout's counts are the line-number gutter's, repeated for
        // every redisplay: large enough ranges may build the index.
        self.indexed_newline_count(range, neovm_core::buffer::LineIndexBuild::IfLarge)
    }

    fn layout_nth_newline_emacs_byte(
        &self,
        from: EmacsBytePos,
        limit: EmacsBytePos,
        n: usize,
    ) -> (EmacsBytePos, usize) {
        self.nth_newline_emacs_byte(from, limit, n)
    }

    fn layout_prev_newline_emacs_byte(
        &self,
        from: EmacsBytePos,
        floor: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.prev_newline_emacs_byte(from, floor)
    }

    fn layout_text_props_is_empty(&self) -> bool {
        self.text_props_is_empty()
    }

    fn layout_text_prop_at_emacs_byte_pos(&self, pos: EmacsBytePos, name: Value) -> Option<Value> {
        self.text_props_get_property_at_emacs_byte_pos(pos, name)
    }

    fn layout_text_prop_at_char_pos(&self, pos: CharPos0, name: Value) -> Option<Value> {
        self.text_props_get_property_at_char_pos(pos, name)
    }

    fn layout_text_prop_at_char_pos_known_possible(
        &self,
        pos: CharPos0,
        name: Value,
    ) -> Option<Value> {
        self.text_props_get_property_at_char_pos_known_possible(pos, name)
    }

    #[cfg(test)]
    fn layout_next_text_prop_change_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        record_next_text_prop_change_call_for_test();
        self.text_props_next_change_after_emacs_byte_pos(pos)
    }

    fn layout_next_text_prop_boundary_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.text_props_next_interval_boundary_after_emacs_byte_pos(pos)
    }

    fn layout_next_single_text_prop_change_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        name: Value,
    ) -> Option<EmacsBytePos> {
        self.text_props_next_single_change_after_emacs_byte_pos(pos, name)
    }

    fn layout_next_single_text_prop_change_after_emacs_byte_pos_bounded(
        &self,
        pos: EmacsBytePos,
        name: Value,
        limit: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.text_props_next_single_change_after_emacs_byte_pos_bounded(pos, name, limit)
    }

    fn layout_previous_single_text_prop_change_before_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        name: Value,
    ) -> Option<EmacsBytePos> {
        self.text_props_previous_single_change_before_emacs_byte_pos(pos, name)
    }

    fn layout_single_text_prop_unclipped_char_range(
        &self,
        pos: CharPos0,
        name: Value,
        max_len: Option<usize>,
    ) -> Option<(Value, CharPos0, CharPos0)> {
        self.text_props_single_property_unclipped_char_range(pos, name, max_len)
    }

    fn layout_next_watched_text_prop_state_change_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        keys: &[Value],
    ) -> Option<EmacsBytePos> {
        self.next_watched_property_state_change_after_emacs_byte_pos(pos, keys)
    }

    fn layout_previous_watched_text_prop_state_change_before_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        keys: &[Value],
    ) -> Option<EmacsBytePos> {
        self.previous_watched_property_state_change_before_emacs_byte_pos(pos, keys)
    }

    fn layout_text_prop_present_anywhere(&self, name: Value) -> bool {
        self.text_props_has_property_anywhere(name)
    }

    fn layout_syntax_prop_free_run_end_char_pos(&self, pos: CharPos0, cap: CharPos0) -> CharPos0 {
        self.syntax_prop_free_run_end_at_char_pos(pos, cap)
    }

    fn layout_previous_syntax_prop_state_run_start_char_pos(&self, pos: CharPos0) -> CharPos0 {
        self.previous_syntax_prop_state_run_start_at_char_pos(pos)
    }

    fn layout_overlays(&self) -> LayoutOverlays<'_> {
        LayoutOverlays::Snapshot(self.overlays())
    }
}

/// GNU's read of a `DEFVAR_*` global from display code: `find_symbol_value`
/// with `buffer_id` current.  xdisp.c calls `set_buffer_internal` before the
/// reads that decide what to draw, so the buffer's slot/local binding, a live
/// specpdl `let`, and the default cell are all visible; the default-only
/// accessor sees neither of the first two.
pub(crate) fn visible_display_value(
    evaluator: &neovm_core::emacs_core::Context,
    buffer_id: neovm_core::buffer::BufferId,
    id: neovm_core::emacs_core::SymId,
) -> Option<Value> {
    evaluator.variable_value_in_buffer(evaluator.buffer_manager().get(buffer_id), id)
}

/// [`visible_value`] starting from the variable's name (interned per call;
/// menu/chrome paths resolve caller-named symbols this way).
pub(crate) fn visible_value_by_name(
    evaluator: &neovm_core::emacs_core::Context,
    name: &str,
) -> Option<Value> {
    evaluator.builtin_var_value_by_name(name)
}

/// The current-context visible read (`find_symbol_value` in whatever buffer
/// and dynamic extent the caller runs in), for globals read from the command
/// or startup path rather than from a specific displayed buffer.
pub(crate) fn visible_value(
    evaluator: &neovm_core::emacs_core::Context,
    id: neovm_core::emacs_core::SymId,
) -> Option<Value> {
    evaluator.builtin_var_value(id)
}

/// GNU's paragraph directions for one window.
///
/// Buffer text follows the displayed buffer's BVARs (`src/xdisp.c:3600-3611`):
/// a nil `bidi-display-reordering` turns bidi off entirely, a
/// `bidi-paragraph-direction` of `left-to-right`/`right-to-left` pins the base
/// level, and every other value (including nil) selects UAX#9 P2/P3.  The read
/// goes through `effective_buffer_value`, GNU's `find_symbol_value` with this
/// buffer current, so a live `let` of the variable is visible just like the
/// buffer slot.
///
/// Chrome rows are display strings: `display_mode_line` (mode, header and tab
/// lines, `src/xdisp.c:28165`) and `display_tab_bar` (`src/xdisp.c:14727`) set
/// `it->paragraph_embedding = L2R` unconditionally, and `reseat_to_string`
/// gates string reordering on the DEFAULT `bidi-display-reordering`
/// (`buffer_defaults`), not the buffer's.
pub(crate) fn layout_paragraph_directions(
    buffer: &Buffer,
    vars: VariableView<'_>,
) -> crate::bidi::ParagraphDirections {
    use crate::bidi::{ParagraphDirection, ParagraphDirections};
    let text = if effective_buffer_value(buffer, vars, LayoutVar::BidiDisplayReordering)
        .is_none_or(|value| value.is_nil())
    {
        ParagraphDirection::Off
    } else {
        match effective_buffer_value(buffer, vars, LayoutVar::BidiParagraphDirection) {
            Some(value) if value == Value::symbol("left-to-right") => {
                ParagraphDirection::LeftToRight
            }
            Some(value) if value == Value::symbol("right-to-left") => {
                ParagraphDirection::RightToLeft
            }
            _ => ParagraphDirection::Auto,
        }
    };
    let chrome = match vars.default_value(LayoutVar::BidiDisplayReordering.sym_id()) {
        Some(value) if !value.is_nil() => ParagraphDirection::LeftToRight,
        _ => ParagraphDirection::Off,
    };
    ParagraphDirections { text, chrome }
}

pub(crate) fn buffer_local_value<B: LayoutBufferView + ?Sized>(
    buffer: &B,
    var: LayoutVar,
) -> Option<Value> {
    // GNU `buffer_local_value` (`buffer.c:1359-1413`) returns a buffer's
    // local binding when present and otherwise falls through to the default
    // value.  Layout uses this helper for display variables such as
    // `display-line-numbers-current-absolute`; using the local-only predicate
    // here silently loses global/default display state.
    buffer.layout_buffer_local_value(var)
}

fn effective_buffer_value(
    buffer: &Buffer,
    vars: VariableView<'_>,
    var: LayoutVar,
) -> Option<Value> {
    // GNU's display read is `find_symbol_value` with this buffer current: the
    // buffer's slot/local binding, a live `let`, then the default.  The old
    // two-step read (buffer-local, else `vars.value`) answered the DEFAULT
    // cell for a buffer-local variable, so a dynamic binding was invisible.
    vars.value_in_buffer(Some(buffer), var.sym_id())
}

fn frame_fixed_parameter_int(
    frame: &Frame,
    key: &neovm_core::emacs_core::intern::WellKnown,
    default: i64,
) -> i64 {
    frame
        .parameter_symbol(key)
        .and_then(|v| v.as_int())
        .unwrap_or(default)
}

/// Resolve a face's foreground as an Emacs packed pixel (`0x00RRGGBB`).
///
/// Mirrors the encoding GNU's display layer uses for face colors and
/// matches `NeoColor::from_pixel` (R<<16 | G<<8 | B) which the consumers
/// decode through. `resolve` follows `:inherit` chains, so faces like
/// `nobreak-space` (`:inherit escape-glyph`) report the inherited color.
/// `fallback` is returned when the face leaves its foreground unspecified.
fn face_fg_pixel(face_table: &FaceTable, name: FixedFace, fallback: u32) -> u32 {
    name.resolve(face_table)
        .foreground
        .map(|c| (c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32)
        .unwrap_or(fallback)
}

/// Resolve a face's background as an Emacs packed pixel (`0x00RRGGBB`).
///
/// Sibling of [`face_fg_pixel`]; see it for the encoding and inheritance
/// semantics.
fn face_bg_pixel(face_table: &FaceTable, name: FixedFace, fallback: u32) -> u32 {
    name.resolve(face_table)
        .background
        .map(|c| (c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32)
        .unwrap_or(fallback)
}

/// Build `FrameParams` from a neovm-core `Frame`, reading default face
/// colors from the face table.
pub fn frame_params_from_neovm(
    frame: &Frame,
    face_table: &FaceTable,
    vars: VariableView<'_>,
) -> FrameParams {
    // Read default face background from face table
    let default_face = face_table.get_fixed(&crate::fixed_symbols::DEFAULT_FACE);
    let bg = default_face
        .and_then(|f| f.background)
        .map(|c| (c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32)
        .unwrap_or(0x00FFFFFF); // white fallback
    let fg = default_face
        .and_then(|f| f.foreground)
        .map(|c| (c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32)
        .unwrap_or(0x00000000); // black fallback

    FrameParams {
        width: frame.width as f32,
        height: frame.height as f32,
        menu_bar_height: frame.menu_bar_height as f32,
        tool_bar_height: frame.reserved_tool_bar_height() as f32,
        compact_bar_height: frame.compact_bar_height as f32,
        tab_bar_height: frame.tab_bar_height as f32,
        char_width: frame.char_width,
        char_height: frame.char_height,
        font_pixel_size: frame.font_pixel_size,
        image_scale_environment: image_scale_environment(frame, vars, None),
        window_system: frame.effective_window_system().is_some(),
        background: bg,
        vertical_border_fg: face_fg_pixel(face_table, FixedFace::VerticalBorder, fg),
        zero_width_vertical_border_edge: match frame
            .known_parameter(neovm_core::window::FrameParam::VerticalScrollBars)
            .and_then(|value| VerticalScrollBarType::from_symbol_value(&value))
        {
            Some(VerticalScrollBarType::Left) => PresentedResizeEdge::Leading,
            Some(VerticalScrollBarType::Right) | None => PresentedResizeEdge::Trailing,
        },
        right_divider_width: frame.effective_divider_width(FrameDivider::Right) as i32,
        bottom_divider_width: frame.effective_divider_width(FrameDivider::Bottom) as i32,
        has_minibuffer_sibling: frame
            .minibuffer_leaf
            .as_ref()
            .is_some_and(|minibuffer| minibuffer.id() != frame.root_window().id()),
        divider_fg: face_fg_pixel(face_table, FixedFace::WindowDivider, fg),
        divider_first_fg: face_fg_pixel(face_table, FixedFace::WindowDividerFirstPixel, fg),
        divider_last_fg: face_fg_pixel(face_table, FixedFace::WindowDividerLastPixel, fg),
        face_near_same_color_threshold: face_near_same_color_threshold_from_vars(vars),
        overline_margin: overline_margin_from_vars(vars),
    }
}

fn overline_margin_from_vars(vars: VariableView<'_>) -> crate::types::OverlineMargin {
    match vars.value_without_buffer(
        neovm_core::emacs_core::eval::BufferlessAccess::ProcessOrFrameGlobal,
        LayoutVar::OverlineMargin.sym_id(),
    ) {
        Some(v) if v.is_fixnum() => crate::types::OverlineMargin::from_gnu(v.as_fixnum().unwrap()),
        _ => crate::types::OverlineMargin::GNU_DEFAULT,
    }
}

fn face_near_same_color_threshold_from_vars(vars: VariableView<'_>) -> i64 {
    vars.value_by_name_without_buffer(
        neovm_core::emacs_core::eval::BufferlessAccess::ProcessOrFrameGlobal,
        "face-near-same-color-threshold",
    )
    .and_then(|value| {
        value
            .as_fixnum()
            .or_else(|| value.as_bignum().and_then(|big| i64::try_from(big).ok()))
    })
    .unwrap_or(FACE_NEAR_SAME_COLOR_THRESHOLD)
}

/// Helper: extract an integer buffer-local variable.
pub(crate) fn buffer_local_int<B: LayoutBufferView>(
    buffer: &B,
    var: LayoutVar,
    default: i64,
) -> i64 {
    match buffer_local_value(buffer, var) {
        Some(v) if v.is_fixnum() => v.as_fixnum().unwrap(),
        _ => default,
    }
}

fn effective_buffer_int(
    buffer: &Buffer,
    vars: VariableView<'_>,
    var: LayoutVar,
    default: i64,
) -> i64 {
    match effective_buffer_value(buffer, vars, var) {
        Some(v) if v.is_fixnum() => v.as_fixnum().unwrap(),
        _ => default,
    }
}

/// Helper: extract a boolean buffer-local variable (nil = false, anything else = true).
pub(crate) fn buffer_local_bool<B: LayoutBufferView>(buffer: &B, var: LayoutVar) -> bool {
    match buffer_local_value(buffer, var) {
        Some(v) if v.is_nil() => false,
        None => false,
        Some(_) => true,
    }
}

fn effective_buffer_bool(buffer: &Buffer, vars: VariableView<'_>, var: LayoutVar) -> bool {
    match effective_buffer_value(buffer, vars, var) {
        Some(v) if v.is_nil() => false,
        None => false,
        Some(_) => true,
    }
}

pub(crate) fn window_parameter_by_name(window: &Window, name: &str) -> Option<Value> {
    window
        .parameters()
        .iter()
        .find(|(key, _)| key.as_bare_symbol_name() == Some(name))
        .map(|(_, value)| *value)
}

/// Boolean read of a display-time C variable whose GNU read happens with the
/// displayed buffer current (`set_buffer_internal_1`, xdisp.c:20555): the
/// buffer's own binding wins, else the default.  The old `vars.value` read
/// answered the default cell only, so a buffer-local binding was invisible.
fn effective_buffer_bool_id(buffer: &Buffer, vars: VariableView<'_>, symbol: &WellKnown) -> bool {
    vars.value_in_buffer(Some(buffer), symbol.id())
        .is_some_and(|value| !value.is_nil())
}

/// GNU's display-time `mode-line-in-non-selected-windows` read
/// (dispextern.h:1542/1583/1618 macros, evaluated while the window's buffer is
/// current): nil means every window shows its mode line.
fn display_mode_line_in_non_selected_windows(buffer: &Buffer, vars: VariableView<'_>) -> bool {
    vars.value_in_buffer(Some(buffer), MODE_LINE_IN_NON_SELECTED_WINDOWS.id())
        .is_some_and(Value::is_nil)
}

/// GNU redisplay_window's `scroll-minibuffer-conservatively` read
/// (xdisp.c:21092/21103) with the window's buffer current (xdisp.c:20555);
/// void keeps the GNU default t.
fn effective_scroll_minibuffer_conservatively(buffer: &Buffer, vars: VariableView<'_>) -> bool {
    vars.value_in_buffer(Some(buffer), SCROLL_MINIBUFFER_CONSERVATIVELY.id())
        .is_none_or(|value| !value.is_nil())
}

/// GNU `cursor_row_fully_visible_p`'s `make-cursor-line-fully-visible` read
/// (`src/xdisp.c:19310`) with the window's buffer current (`xdisp.c:20555`);
/// void keeps the GNU default t.
fn effective_make_cursor_line_fully_visible(buffer: &Buffer, vars: VariableView<'_>) -> bool {
    vars.value_in_buffer(
        Some(buffer),
        neovm_core::emacs_core::intern::intern("make-cursor-line-fully-visible"),
    )
    .is_none_or(|value| !value.is_nil())
}

fn effective_nobreak_char_display(buffer: &Buffer, vars: VariableView<'_>) -> NobreakDisplayMode {
    // `nobreak-char-display` is a `DEFVAR_LISP`, but GNU reads `Vnobreak_char_display`
    // while displaying buffer text (xdisp.c:8522, with the window's buffer current),
    // so a buffer-local binding takes effect. Read buffer-local-then-global, not the
    // raw global.
    match effective_buffer_value(buffer, vars, LayoutVar::NobreakCharDisplay) {
        Some(value) if value.is_nil() => NobreakDisplayMode::Literal,
        Some(value) if value.is_t() => {
            // GNU reads the DEFVAR_BOOL in the same glyph-production walk as
            // `nobreak-char-display` (xdisp.c:8604/8618), with the window's
            // buffer current (xdisp.c:20555; the C swap is
            // set_buffer_internal_2, buffer.c:2374-2391), so its buffer-local
            // binding takes effect too.
            if effective_buffer_bool_id(buffer, vars, &NOBREAK_CHAR_ASCII_DISPLAY) {
                NobreakDisplayMode::HighlightAscii
            } else {
                NobreakDisplayMode::HighlightOriginal
            }
        }
        Some(_) => NobreakDisplayMode::Escape,
        None => NobreakDisplayMode::Literal,
    }
}

fn frame_total_cols(frame: &Frame) -> i64 {
    // `width` is a GNU frame query parameter, not one of the 54 typed
    // `frame_parms[]` entries; the fixed identity avoids re-interning it and
    // keeps the string constructor's accounting.
    frame
        .parameter_symbol(&crate::fixed_symbols::WIDTH_PARAM)
        .and_then(|value| value.as_int())
        .unwrap_or(frame.columns() as i64)
}

fn window_total_cols(window: &Window, char_width: f32) -> i64 {
    let width = window.bounds().width;
    if char_width > 0.0 {
        (width / char_width) as i64
    } else {
        0
    }
}

fn effective_wrap_mode(
    window: &Window,
    buffer: &Buffer,
    frame: &Frame,
    vars: VariableView<'_>,
    hscroll: usize,
) -> LineWrapMode {
    if effective_buffer_bool(buffer, vars, LayoutVar::TruncateLines) {
        return LineWrapMode::Truncate;
    }

    // GNU `xdisp.c:init_iterator` only enables wrapping when the
    // window is not horizontally scrolled.
    if hscroll != 0 {
        return LineWrapMode::Truncate;
    }

    let total_cols = window_total_cols(window, frame.char_width);
    let frame_cols = frame_total_cols(frame);

    if total_cols >= frame_cols {
        return LineWrapMode::Wrap;
    }

    let truncate =
        match effective_buffer_value(buffer, vars, LayoutVar::TruncatePartialWidthWindows) {
            Some(value) if value.is_nil() => false,
            Some(value) if value.is_fixnum() => total_cols < value.as_fixnum().unwrap(),
            Some(_) => true,
            None => false,
        };

    if truncate {
        LineWrapMode::Truncate
    } else {
        LineWrapMode::Wrap
    }
}

fn chrome_face_pixel_height(
    face: &ResolvedFace,
    fallback_char_height: f32,
    device_scale: neomacs_display_protocol::DeviceScale,
    overline_margin: crate::types::OverlineMargin,
    mode: crate::display_row::face_state::DisplayRowMeasurementMode,
) -> f32 {
    // A terminal frame's chrome rows (mode, header and tab line) are one
    // character cell tall: GNU gives it `column_width = line_height = 1`
    // (`src/frame.c:1184-1185`) and realizes its faces without fonts, so no
    // face font, box or overline can grow them.
    if mode == crate::display_row::face_state::DisplayRowMeasurementMode::LogicalCells {
        return fallback_char_height.max(1.0);
    }
    let line_height = if face.font_line_height > 0.0 {
        face.font_line_height.ceil()
    } else {
        fallback_char_height.ceil()
    };
    let box_pixels = if face.box_type != 0 {
        2.0 * face
            .box_line_width
            .logical_geometry(neomacs_display_protocol::GnuPixelUnit::on_host(
                device_scale,
            ))
            .row_expansion_per_edge()
            .get()
    } else {
        0.0
    };
    let overline_pixels = if face.overline {
        overline_margin.logical_px(neomacs_display_protocol::GnuPixelUnit::on_host(
            device_scale,
        ))
    } else {
        0.0
    };
    (line_height + box_pixels + overline_pixels).max(1.0)
}

/// Resolve a LOGICAL fringe indicator (`empty-line`, `truncation`,
/// `continuation`, `up`, `down`, …) to a concrete fringe-bitmap registry index,
/// honoring `fringe-indicator-alist`. Direct port of GNU
/// `get_logical_fringe_bitmap` (`src/fringe.c`).
///
/// `right_p` selects the right vs left element; `partial_p` selects the
/// partial vs full element. The alist `cdr` for an indicator is either:
///   * a BARE SYMBOL — used for every (left/right/partial) case, or
///   * a list `(LEFT RIGHT [PARTIAL-LEFT PARTIAL-RIGHT])` — indexed by
///     `right_p ? (partial_p ? 3 : 1) : (partial_p ? 2 : 0)`, falling back to
///     the non-partial element (`ix1 = right_p`) when a partial element is
///     absent.
///
/// An element equal to `t` means "no bitmap here" (skip to the fallback). The
/// buffer-local alist is consulted first, then the global/default value.
///
/// Returns `None` when no bitmap applies (the `t`/missing/unregistered cases),
/// matching GNU's `NO_FRINGE_BITMAP`.
pub(crate) fn resolve_fringe_indicator_bitmap_index<B: LayoutBufferView>(
    buffer: &B,
    ctx: &Context,
    logical_sym: Value,
    right_p: bool,
    partial_p: bool,
) -> Option<u16> {
    let local = buffer.layout_buffer_local_value(LayoutVar::FringeIndicatorAlist);
    resolve_fringe_indicator_bitmap_index_with_local(local, ctx, logical_sym, right_p, partial_p)
}

pub(crate) fn resolve_fringe_indicator_bitmap_index_for_buffer(
    buffer_id: neovm_core::buffer::BufferId,
    ctx: &Context,
    logical_sym: Value,
    right_p: bool,
    partial_p: bool,
) -> Option<u16> {
    let local = visible_display_value(ctx, buffer_id, FRINGE_INDICATOR_ALIST.id());
    resolve_fringe_indicator_bitmap_index_with_local(local, ctx, logical_sym, right_p, partial_p)
}

fn resolve_fringe_indicator_bitmap_index_with_local(
    local: Option<Value>,
    ctx: &Context,
    logical_sym: Value,
    right_p: bool,
    partial_p: bool,
) -> Option<u16> {
    let ix1 = usize::from(right_p);
    let ix2 = ix1 + if partial_p { 2 } else { 0 };

    // Look up the cdr of (LOGICAL . SPEC) in an alist value.
    fn assq_cdr(alist: Value, key: Value) -> Option<Value> {
        let mut cursor = alist;
        while cursor.is_cons() {
            let entry = cursor.cons_car();
            if entry.is_cons() && eq_value(&entry.cons_car(), &key) {
                return Some(entry.cons_cdr());
            }
            cursor = cursor.cons_cdr();
        }
        None
    }

    // From a resolved cdr SPEC, pick the bitmap SYMBOL for this (right/partial)
    // case. `t` (or out-of-range) yields `None`; a bare symbol is used directly.
    // When `partial_p` and the partial element is absent, fall back to `ix1`.
    fn pick_bitmap_symbol(spec: Value, ix1: usize, ix2: usize, partial_p: bool) -> Option<Value> {
        if spec.is_nil() {
            // GNU: a present-but-nil cdr means NO_FRINGE_BITMAP for the whole
            // indicator (handled by the caller treating `None` as "stop").
            return None;
        }
        if !spec.is_cons() {
            // BARE SYMBOL: used for all cases unless it is `t`.
            return (spec.bits() != Value::T.bits()).then_some(spec);
        }
        let items = list_to_vec(&spec)?;
        // Prefer the partial element when requested and present & not `t`.
        if partial_p
            && let Some(elem) = items.get(ix2).copied()
            && elem.bits() != Value::T.bits()
        {
            return Some(elem);
        }
        // Non-partial (or partial-absent) fallback: the ix1 element.
        let elem = items.get(ix1).copied()?;
        (elem.bits() != Value::T.bits()).then_some(elem)
    }

    let registry = ctx.fringe_bitmap_registry();
    let resolve_index = |sym: Value| -> Option<u16> {
        let sym_id = sym.as_bare_symbol_id()?;
        let index = registry.index_of(sym_id)?;
        u16::try_from(index).ok()
    };

    // 1. Buffer-local `fringe-indicator-alist` (passed in `local`).
    // 2. Global/default value (GNU `BVAR(&buffer_defaults, fringe_indicator_alist)`).
    // `fringe-indicator-alist` is a forwarded per-buffer slot, so its default
    // lives in `buffer_defaults` — the obarray value cell is always nil.
    // GNU reads the DEFVAR `Vfringe_indicator_alist`; the fringe resolver runs
    // on every layout pass and previously re-interned the fixed spelling.
    let global = ctx.buffer_default_value_fixed(&FRINGE_INDICATOR_ALIST);

    // Try the buffer-local binding first. GNU only falls through to the global
    // value when the local lookup yields no usable element (a `t` element or a
    // missing partial spec); a present non-`t` element short-circuits.
    if let Some(local) = local.filter(|v| !v.is_nil())
        && let Some(cdr) = assq_cdr(local, logical_sym)
    {
        if cdr.is_nil() {
            // Explicit nil cdr => NO_FRINGE_BITMAP for this indicator.
            return None;
        }
        if let Some(sym) = pick_bitmap_symbol(cdr, ix1, ix2, partial_p) {
            return resolve_index(sym);
        }
    }

    // Fall back to the global/default alist.
    let global = global.filter(|v| !v.is_nil())?;
    let cdr = assq_cdr(global, logical_sym)?;
    if cdr.is_nil() {
        return None;
    }
    let sym = pick_bitmap_symbol(cdr, ix1, ix2, partial_p)?;
    resolve_index(sym)
}

#[cfg(test)]
pub(crate) fn buffer_display_line_numbers_mode<B: LayoutBufferView>(
    buffer: &B,
) -> DisplayLineNumbersMode {
    DisplayLineNumbersMode::from_lisp_value(buffer_local_value(
        buffer,
        LayoutVar::DisplayLineNumbers,
    ))
}

fn buffer_fill_column_indicator(buffer: &Buffer, vars: VariableView<'_>) -> Option<(i32, char)> {
    // GNU `fill_column_indicator_column` in xdisp.c enables the indicator only
    // when `display-fill-column-indicator` is non-nil, the indicator character
    // satisfies CHARACTERP, and the effective column is a nonnegative integer.
    // Read the EFFECTIVE value (buffer-local, else global/default) for all four:
    // `display-fill-column-indicator-column` in particular defaults to `t` (use
    // fill-column) and is rarely set locally, so a buffer-local-only read returns
    // None and disables the indicator even when the mode is on.
    if !effective_buffer_bool(buffer, vars, LayoutVar::DisplayFillColumnIndicator) {
        return None;
    }

    let character_value =
        effective_buffer_value(buffer, vars, LayoutVar::DisplayFillColumnIndicatorCharacter)?;
    if !character_value.is_char() {
        return None;
    }
    let character = character_value.as_char()?;

    let column_value =
        match effective_buffer_value(buffer, vars, LayoutVar::DisplayFillColumnIndicatorColumn) {
            Some(value) if value.bits() == Value::T.bits() => {
                effective_buffer_value(buffer, vars, LayoutVar::FillColumn)
            }
            value => value,
        }?;
    let column = column_value.as_fixnum()?;
    if column < 0 || column > i32::MAX as i64 {
        return None;
    }

    Some((column as i32, character))
}

/// Index of the selective-display / invisible ellipsis slot in a display
/// table's extra slots (`DISP_INVIS_VECTOR`, `disptab.h:35` -> `extras[4]`).
const DISP_INVIS_VECTOR_SLOT: usize = 4;

/// The decoded text and run-length encoded Lisp faces carried by a
/// display-table glyph vector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BufferDisplayTableGlyphs {
    pub(crate) text: String,
    pub(crate) lisp_face_runs: Box<[DisplaySourceMappedFaceRun]>,
}

/// `make-glyph-code` (`disp-table.el`) encodes a glyph as either a bare
/// non-negative character fixnum packing optional face id above the low 22
/// char bits, or a `(char . face-id)` cons. Invalid entries fall back to `' '`
/// with no face override (GNU `GLYPH_CODE_P`, `src/dispextern.h:2040-2050`,
/// and `next_element_from_display_vector`, `src/xdisp.c:9271-9340`).
fn glyph_code_parts(glyph: Value) -> (char, Option<neovm_core::face::LispFaceId>) {
    let decoded = neovm_core::emacs_core::chartable::DecodedDisplayGlyph::from_lisp(glyph);
    (
        decoded.ch,
        decoded
            .face_id
            .and_then(neovm_core::face::LispFaceId::glyph_override),
    )
}

fn glyph_code_char(glyph: Value) -> char {
    glyph_code_parts(glyph).0
}

/// The active display table for a window/buffer, matching GNU
/// `window_display_table` (`src/window.c:2470-2487`):
/// `window-display-table` -> `buffer-display-table` -> `standard-display-table`,
/// accepting only validated `DISP_TABLE_P` tables.
pub(crate) fn active_buffer_display_table<B: LayoutBufferView + ?Sized>(
    buffer: &B,
) -> Option<neovm_core::emacs_core::chartable::DisplayTable> {
    neovm_core::emacs_core::chartable::DisplayTable::select(
        buffer.layout_window_display_table(),
        buffer_local_value(buffer, LayoutVar::BufferDisplayTable),
        buffer_local_value(buffer, LayoutVar::StandardDisplayTable),
    )
}

/// Whether an active display table (buffer-local or standard) exists for
/// `buffer`. The row-acquisition classifier uses this: any active table can
/// remap arbitrary chars, so such buffers stay on the buffer pipeline.
pub(crate) fn buffer_has_active_display_table<B: LayoutBufferView + ?Sized>(buffer: &B) -> bool {
    active_buffer_display_table(buffer).is_some()
}

/// Whether a decoded display-table entry for `'\n'` contains any newline glyph
/// (trailing `[?$ ?\n]` or embedded `[?\n ?X]`) that triggers a display row
/// break in GNU `next_element_from_display_vector`.
#[inline]
pub(crate) fn display_table_glyphs_contain_newline(decoded_text: &str) -> bool {
    decoded_text.contains('\n')
}

/// Whether a raw `'\n'` byte breaks a display row under the buffer's active
/// display table. Returns `true` when no display-table vector remaps `?\n`, or
/// when its replacement vector contains `'\n'` (e.g. `[?$ ?\n]` or `[?\n ?X]`).
/// Returns `false` for `[]` or vectors without `'\n'` (e.g. `[? ]`, `[?$]`),
/// because GNU joins lines instead of breaking the row.
pub(crate) fn display_table_newline_breaks_row<B: LayoutBufferView + ?Sized>(buffer: &B) -> bool {
    let nl = neovm_core::emacs_core::emacs_char::EmacsChar::from_char('\n');
    if !buffer_display_table_glyph_vector_p(buffer, nl) {
        return true;
    }
    buffer_display_table_glyphs(buffer, nl)
        .is_none_or(|glyphs| display_table_glyphs_contain_newline(&glyphs.text))
}

/// O(1) conservative check for whether ANY mechanism in `buffer` could collapse
/// or split a raw `'\n'` (active display table, static or automatic
/// composition, `display` or `invisible` text properties/overlays, or indirect
/// `category` / `default-text-properties` / `char-property-alias-alist`).
/// When this returns `false`, every raw `'\n'` byte is guaranteed to break the
/// display row once with no suffix glyphs, letting truncation skip and hscroll
/// jump take their O(1) fast paths.
pub(crate) fn buffer_may_collapse_newlines<B: LayoutBufferView + ?Sized>(buffer: &B) -> bool {
    if buffer_has_active_display_table(buffer) {
        return true;
    }
    if !buffer.layout_automatic_composition_spans().is_empty()
        || buffer.layout_automatic_composition_capture_end().is_some()
    {
        return true;
    }
    if buffer
        .layout_buffer_local_value(LayoutVar::DefaultTextProperties)
        .is_some_and(|v| !v.is_nil())
        || buffer
            .layout_buffer_local_value(LayoutVar::CharPropertyAliasAlist)
            .is_some_and(|v| !v.is_nil())
    {
        return true;
    }
    for sym in [
        &crate::fixed_symbols::COMPOSITION,
        &crate::fixed_symbols::DISPLAY,
        &crate::fixed_symbols::INVISIBLE,
        &crate::fixed_symbols::CATEGORY,
    ] {
        if buffer.layout_text_prop_present_anywhere(Value::symbol(sym)) {
            return true;
        }
    }
    let overlays = buffer.layout_overlays();
    if !overlays.is_empty()
        && (overlays.may_contain_property(Value::symbol(&crate::fixed_symbols::DISPLAY))
            || overlays.may_contain_property(Value::symbol(&crate::fixed_symbols::INVISIBLE))
            || overlays.may_contain_property(Value::symbol(&crate::fixed_symbols::CATEGORY)))
    {
        return true;
    }
    false
}

/// Resolved replacing `display` property at a buffer byte position, for
/// the truncation skip (`overflow.rs`).
#[derive(Clone, Debug)]
pub(crate) struct DisplayReplacementSpan {
    pub(crate) end_byte: EmacsBytePos,
    pub(crate) breaks_row: bool,
}

/// Resolve whether an active replacing `display` property/overlay covers
/// `pos_byte`, along with its covered byte end and whether a replacement string
/// itself contains `'\n'`. Non-replacing modifiers (`raise`, `height`, etc.)
/// return `None`.
pub(crate) fn display_replacement_span_at<B: LayoutBufferView + ?Sized>(
    buffer: &B,
    pos_byte: EmacsBytePos,
    window_id: Option<u64>,
) -> Option<DisplayReplacementSpan> {
    let lookup =
        LayoutCharPropertyLookup::new(buffer, Value::symbol(&crate::fixed_symbols::DISPLAY));
    let source = lookup.overlay_or_text_source_at(buffer, pos_byte, window_id)?;
    let conditions = buffer.layout_display_when_conditions();
    let pos_char = buffer.layout_emacs_byte_pos_to_char_pos(pos_byte).get() as i64;
    let classified = crate::display_property::classify_display_property_at(
        source.value,
        &conditions,
        crate::display_property::DisplayPropertyObject::Buffer,
        buffer.layout_display_target(),
        crate::display_when::DisplayWhenLookup::buffer_at_char_pos(pos_char),
    );
    let replacement = classified.replacement()?;
    let zv = buffer.layout_point_max_emacs_byte_pos();
    let end_byte = if let Some(overlay) = source.overlay {
        buffer
            .layout_overlays()
            .overlay_end_emacs_byte_pos(overlay)
            .map_or_else(
                || EmacsBytePos::new(pos_byte.get().saturating_add(1)).min(zv),
                |end| end.min(zv),
            )
    } else {
        lookup
            .effective_text_extent_at(buffer, pos_byte, EmacsByteRange::new(pos_byte, zv))
            .map_or_else(
                || EmacsBytePos::new(pos_byte.get().saturating_add(1)).min(zv),
                |r| r.end(),
            )
    };
    match replacement {
        crate::display_property::DisplayReplacementProperty::String => {
            let text = classified
                .replacement_spec()
                .as_lisp_string()
                .map(|s| {
                    s.as_utf8_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| String::from_utf8_lossy(s.as_bytes()).into_owned())
                })
                .unwrap_or_default();
            let breaks_row = text.contains('\n');
            Some(DisplayReplacementSpan {
                end_byte,
                breaks_row,
            })
        }
        crate::display_property::DisplayReplacementProperty::Stretch(_) => {
            Some(DisplayReplacementSpan {
                end_byte,
                breaks_row: false,
            })
        }
        crate::display_property::DisplayReplacementProperty::Media(_)
        | crate::display_property::DisplayReplacementProperty::Fringe(_)
        | crate::display_property::DisplayReplacementProperty::Margin(_) => {
            Some(DisplayReplacementSpan {
                end_byte,
                breaks_row: false,
            })
        }
    }
}

/// Validated static `composition` property matching GNU Emacs 31.1's exact
/// contract:
/// - `get_property_and_range` (`src/intervals.c:2135-2168`): direct
///   `composition` text property (no alias/category/overlay lookup), contiguous
///   `eq`-identical run unclipped by buffer narrowing (`BEGV`/`ZV`).
/// - `composition_valid_p` (`src/composite.h:227-241`): exact
///   `COMPOSITION_LENGTH(prop) == end - start`.
/// - `handle_composition_prop` (`src/xdisp.c:6866-6874`): `!(start < pos)`
///   when `require_start_at_pos` is true, and `PT <= start || PT >= end` when
///   `point_char` is `Some`.
pub(crate) struct ValidStaticComposition {
    pub(crate) start_char: CharPos0,
    pub(crate) end_char: CharPos0,
    pub(crate) display: neovm_core::emacs_core::composite::CompositionDisplayText,
}

pub(crate) fn valid_static_composition_at<B: LayoutBufferView + ?Sized>(
    buffer: &B,
    char_pos: CharPos0,
    point_char: Option<CharPos0>,
    require_start_at_pos: bool,
) -> Option<ValidStaticComposition> {
    let comp_sym = Value::symbol(&crate::fixed_symbols::COMPOSITION);
    if !buffer.layout_text_prop_present_anywhere(comp_sym) {
        return None;
    }
    let byte_pos = buffer.layout_char_pos_to_emacs_byte_pos(char_pos);
    let prop = buffer.layout_text_prop_at_emacs_byte_pos(byte_pos, comp_sym)?;
    if prop.is_nil() {
        return None;
    }
    let display = neovm_core::emacs_core::composite::composition_display_text_for_property(prop)?;
    let declared_len = display.char_len();
    if declared_len == 0 {
        return None;
    }
    let (_value, start_char, end_char) = buffer.layout_single_text_prop_unclipped_char_range(
        char_pos,
        comp_sym,
        Some(declared_len),
    )?;
    if require_start_at_pos && start_char < char_pos {
        return None;
    }
    if end_char.get().saturating_sub(start_char.get()) != declared_len {
        return None;
    }
    if let Some(pt) = point_char
        && pt > start_char
        && pt < end_char
    {
        return None;
    }
    Some(ValidStaticComposition {
        start_char,
        end_char,
        display,
    })
}

/// GNU `composition_break_at_point` (`src/xdisp.c:17235-17263`):
/// returns true when point moved strictly into or out of a valid static
/// `composition` run, requiring redisplay to decompose or recompose the row
/// instead of reusing the retained matrix via cursor-only replay.
pub(crate) fn point_breaks_static_composition<B: LayoutBufferView + ?Sized>(
    buffer: &B,
    prev_point: CharPos0,
    curr_point: CharPos0,
) -> bool {
    if prev_point == curr_point {
        return false;
    }
    let comp_sym = Value::symbol(&crate::fixed_symbols::COMPOSITION);
    if !buffer.layout_text_prop_present_anywhere(comp_sym) {
        return false;
    }
    let begv = buffer.layout_emacs_byte_pos_to_char_pos(buffer.layout_point_min_emacs_byte_pos());
    let zv = buffer.layout_point_max_char_pos();
    if prev_point > begv
        && prev_point < zv
        && let Some(comp) = valid_static_composition_at(buffer, prev_point, None, false)
        && comp.start_char < prev_point
        && prev_point < comp.end_char
    {
        return curr_point <= comp.start_char || curr_point >= comp.end_char;
    }
    curr_point > begv
        && curr_point < zv
        && valid_static_composition_at(buffer, curr_point, None, false)
            .is_some_and(|comp| comp.start_char < curr_point && curr_point < comp.end_char)
}

/// String half of GNU `handle_composition_prop` (`src/xdisp.c:6842-6891`):
/// direct `composition` text property with unclipped `eq` extent matching
/// `COMPOSITION_LENGTH(prop)` and `start == char_pos` (no `PT` gate).
pub(crate) fn valid_static_composition_in_string(
    props: &neovm_core::buffer::text_props::TextPropertyReadView,
    char_pos: CharPos0,
    total_chars: usize,
) -> Option<ValidStaticComposition> {
    let comp_sym = Value::symbol(&crate::fixed_symbols::COMPOSITION);
    let prop = props.get_property_at_char_pos(char_pos, comp_sym)?;
    if prop.is_nil() {
        return None;
    }
    let display = neovm_core::emacs_core::composite::composition_display_text_for_property(prop)?;
    let declared_len = display.char_len();
    if declared_len == 0 {
        return None;
    }
    let start_char = props
        .previous_single_property_change_before_char_pos(char_pos, comp_sym)
        .unwrap_or(CharPos0::ZERO);
    if start_char < char_pos {
        return None;
    }
    let end_char = props
        .next_single_property_change_after_char_pos(char_pos, comp_sym)
        .unwrap_or_else(|| CharPos0::new(total_chars));
    if end_char.get().saturating_sub(start_char.get()) != declared_len {
        return None;
    }
    Some(ValidStaticComposition {
        start_char,
        end_char,
        display,
    })
}

/// Whether a raw `'\n'` at `newline_charpos` breaks a display row (not
/// collapsed by `buffer-display-table`, a valid static `composition` property,
/// an automatic composition span, `invisible`, or a replacing `display`
/// property/overlay).
#[cfg(test)]
pub(crate) fn newline_at_charpos_breaks_row<B: LayoutBufferView + ?Sized>(
    buffer: &B,
    newline_charpos: CharPos0,
    window_id: Option<u64>,
) -> bool {
    if !display_table_newline_breaks_row(buffer) {
        return false;
    }
    if valid_static_composition_at(buffer, newline_charpos, None, false).is_some() {
        return false;
    }
    let pos_byte = buffer.layout_char_pos_to_emacs_byte_pos(newline_charpos);
    let auto_spans = buffer.layout_automatic_composition_spans();
    if !auto_spans.is_empty() {
        let idx = auto_spans.partition_point(|span| span.end() <= newline_charpos);
        if let Some(span) = auto_spans.get(idx)
            && span.start() <= newline_charpos
            && newline_charpos < span.end()
        {
            return false;
        }
    }
    if RustTextPropAccess::new_for_optional_window(buffer, window_id)
        .invisible_status_at(newline_charpos.get() as i64)
        .hidden()
    {
        return false;
    }
    if let Some(repl) = display_replacement_span_at(buffer, pos_byte, window_id) {
        return repl.breaks_row;
    }
    true
}

/// Whether the active display table maps `ch` to a glyph vector. This keeps
/// text-run scanning on the cheap presence path; decoding is deferred until
/// the mapped item is emitted.
pub(crate) fn buffer_display_table_glyph_vector_p<B: LayoutBufferView + ?Sized>(
    buffer: &B,
    character: neovm_core::emacs_core::emacs_char::EmacsChar,
) -> bool {
    active_buffer_display_table(buffer)
        .and_then(|table| table.char_vector(i64::from(character.code())))
        .is_some()
}

/// A captured terminal character-display environment for one buffer.
///
/// GNU's `lookup_glyphless_char_display` (`xdisp.c:8314`) selects the cdr of a
/// `(GRAPHICAL . TEXT)` entry on a TTY, then converts the Lisp value into a
/// closed display method. Capturing the validated table once lets buffer text,
/// replacement strings, and window chrome share the same policy without
/// carrying an untyped Lisp variable through each rendering pipeline.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TtyGlyphlessCharDisplay {
    table: Option<Value>,
    /// Bit `c` is set when ASCII code point `c < 128` resolves to a
    /// non-`None` [`GlyphlessMethod`] in `table`. Under GNU's default
    /// `glyphless-char-display` this mask is `0`, letting the per-character
    /// hot path return `None` without touching the char-table.
    ascii_non_none_mask: u128,
}

impl TtyGlyphlessCharDisplay {
    /// The identity of the captured table, for a memo key; its contents are
    /// covered by the character-table revision.
    pub(crate) fn table_bits(self) -> Option<usize> {
        self.table.map(Value::bits)
    }

    /// True when no ASCII code point `< 128` has a glyphless display entry.
    #[inline]
    pub(crate) const fn has_no_ascii_entries(self) -> bool {
        self.ascii_non_none_mask == 0
    }

    pub(crate) fn capture<B: LayoutBufferView + ?Sized>(buffer: &B) -> Self {
        let table = buffer_local_value(buffer, LayoutVar::GlyphlessCharDisplay).filter(|value| {
            value
                .as_char_table_obj()
                .is_some_and(|table| !table.extras.is_empty())
        });
        let mut ascii_non_none_mask = 0u128;
        if let Some(table_val) = table {
            for code in 0u32..128 {
                if Self::method_for_table(table_val, code).is_some() {
                    ascii_non_none_mask |= 1u128 << code;
                }
            }
        }
        Self {
            table,
            ascii_non_none_mask,
        }
    }

    #[inline]
    fn method_for_table(table: Value, code: u32) -> Option<GlyphlessMethod> {
        let mut method = neovm_core::emacs_core::chartable::ct_ref(&table, i64::from(code));
        if method.is_nil() {
            return None;
        }
        if method.is_cons() {
            method = method.cons_cdr();
            if method.is_nil() {
                return None;
            }
        }
        match method.as_bare_symbol_name() {
            Some("zero-width") => Some(GlyphlessMethod::ZeroWidth),
            Some("thin-space") => Some(GlyphlessMethod::ThinSpace),
            Some("empty-box") => Some(GlyphlessMethod::EmptyBox),
            Some("hex-code") => Some(GlyphlessMethod::HexCode),
            _ => method
                .as_runtime_string_owned()
                .and_then(|text| GlyphlessAcronym::from_ascii(&text))
                .map(GlyphlessMethod::Acronym),
        }
    }

    #[inline]
    pub(crate) fn method_for(
        self,
        character: neovm_core::emacs_core::emacs_char::EmacsChar,
    ) -> Option<GlyphlessMethod> {
        let code = character.code();
        if code < 128 && (self.ascii_non_none_mask & (1u128 << code)) == 0 {
            return None;
        }
        Self::method_for_table(self.table?, code)
    }
}

/// Resolve the active terminal character mapping for one buffer character.
#[cfg(test)]
pub(crate) fn buffer_glyphless_char_display<B: LayoutBufferView + ?Sized>(
    buffer: &B,
    character: neovm_core::emacs_core::emacs_char::EmacsChar,
) -> Option<GlyphlessMethod> {
    TtyGlyphlessCharDisplay::capture(buffer).method_for(character)
}

/// Resolve the ellipsis string GNU renders for invisible/selective-display
/// folds from the active display table's `DISP_INVIS_VECTOR` slot.
///
/// GNU `setup_for_ellipsis` (`xdisp.c:5654`) uses the buffer's display table
/// (`buffer-display-table`, else `standard-display-table`) selective-display
/// slot when it holds a vector of glyph codes, and otherwise falls back to the
/// default three `.` glyphs.  We mirror the character selection; returning
/// `None` lets the caller use the hard-coded `"..."` default.
pub(crate) fn buffer_invisible_ellipsis_text<B: LayoutBufferView + ?Sized>(
    buffer: &B,
) -> Option<String> {
    invisible_ellipsis_text(active_buffer_display_table(buffer)?.value())
}

pub(crate) fn invisible_ellipsis_text(table: Value) -> Option<String> {
    let slot = table
        .as_char_table_obj()?
        .extras
        .get(DISP_INVIS_VECTOR_SLOT)
        .copied()?;
    let glyphs = slot.as_vector_data()?;
    if glyphs.is_empty() {
        return None;
    }
    let text: String = glyphs.iter().map(glyph_code_char).collect();
    (!text.is_empty()).then_some(text)
}

/// Resolve the per-character display-vector for `ch` from the active display
/// table, returning the decoded glyph characters and their GNU Lisp face runs.
///
/// Mirrors GNU `get_next_display_element` (`xdisp.c:8463`): `dv =
/// DISP_CHAR_VECTOR(it->dp, c)`; when `dv` is a non-empty vector the character
/// is displayed as the sequence of glyph codes in the vector (each decoded by
/// `GLYPH_CODE_CHAR = code & MAX_CHAR`), all sharing the original char's buffer
/// position.  We return the decoded glyph string and typed face runs so the caller
/// can emit it as a single `SourceMappedText` item over the one source char
/// (the whole vector is one display item, consumed once — matching GNU's
/// `dpvec_char_len`-once advance), and so a `?\t` glyph inside the vector
/// re-expands through the normal tab path. Face realization happens later,
/// against the saved surrounding face.
///
/// Returns `None` (the hot path) when there is no active display table, no
/// entry for `ch`, or the entry is not a vector — leaving `ch` to render
/// literally.  An EMPTY vector means "display nothing"; we return `Some("")`
/// so the char is replaced by no glyphs (GNU skips it entirely).
///
pub(crate) fn buffer_display_table_glyphs<B: LayoutBufferView + ?Sized>(
    buffer: &B,
    character: neovm_core::emacs_core::emacs_char::EmacsChar,
) -> Option<BufferDisplayTableGlyphs> {
    let entry = active_buffer_display_table(buffer)?.char_vector(i64::from(character.code()))?;
    let glyphs = entry.as_vector_data()?;
    let decoded: Vec<_> = glyphs.iter().map(glyph_code_parts).collect();
    let text = decoded.iter().map(|(ch, _)| *ch).collect();
    let mut face_runs: Vec<DisplaySourceMappedFaceRun> = Vec::new();
    for (_, lisp_face_id) in decoded {
        if let Some(last) = face_runs.last_mut()
            && last.lisp_face_id == lisp_face_id
        {
            last.char_len = last.char_len.saturating_add(1);
        } else {
            face_runs.push(DisplaySourceMappedFaceRun::new(1, lisp_face_id));
        }
    }
    Some(BufferDisplayTableGlyphs {
        text,
        lisp_face_runs: face_runs.into(),
    })
}

pub(crate) fn buffer_selective_display<B: LayoutBufferView + ?Sized>(buffer: &B) -> i32 {
    match buffer_local_value(buffer, LayoutVar::SelectiveDisplay) {
        Some(v) if v.is_fixnum() => v.as_fixnum().unwrap() as i32,
        Some(v) if v.bits() == Value::T.bits() => i32::MAX,
        _ => 0,
    }
}

/// Evidence available for estimating forward scrolling before all intervening
/// display rows have been produced.
///
/// Counting source newlines can under-estimate display rows (wrapping and
/// inserted display material), which a later measured retry can correct.  It
/// must not over-estimate them: selective display, invisibility and replacing
/// display properties can collapse many source lines into one display item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ForwardScrollMeasurement {
    SourceLineEstimate,
    DisplayRowsRequired,
}

fn parse_color_pixel(
    value: &Value,
    platform_colors: &neomacs_display_protocol::PlatformColorMap,
) -> Option<u32> {
    value
        .as_runtime_string_owned()
        .or_else(|| value.as_bare_symbol_name().map(str::to_string))
        .and_then(|spec| NeoColor::parse_with_platform(&spec, platform_colors))
        .map(|color| color_to_pixel(&color))
}

fn parse_cursor_spec(value: &Value) -> Option<CursorSpec> {
    if value.is_nil() {
        return Some(CursorSpec::no_cursor());
    }

    if value.bits() == Value::T.bits() {
        return Some(CursorSpec::filled_box());
    }
    if let Some(cursor_type) = CursorTypeSymbol::from_symbol_value(value) {
        return Some(match cursor_type {
            CursorTypeSymbol::Box => CursorSpec::filled_box(),
            CursorTypeSymbol::Hollow => CursorSpec::hollow_box(),
            CursorTypeSymbol::Bar => CursorSpec::bar(CursorBarWidth::TWO),
            CursorTypeSymbol::Hbar => CursorSpec::hbar(CursorBarWidth::TWO),
        });
    }
    if value.is_cons() {
        let car = value.cons_car();
        let cdr = value.cons_cdr();
        if let (Some(cursor_type), Some(bar_width)) = (
            CursorTypeSymbol::from_symbol_value(&car),
            cdr.as_fixnum().and_then(CursorBarWidth::from_lisp_fixnum),
        ) && cursor_type.accepts_width_tail()
        {
            return Some(match cursor_type {
                CursorTypeSymbol::Box => CursorSpec::new(CursorKind::FilledBox, bar_width),
                CursorTypeSymbol::Bar => CursorSpec::bar(bar_width),
                CursorTypeSymbol::Hbar => CursorSpec::hbar(bar_width),
                CursorTypeSymbol::Hollow => unreachable!("hollow does not accept a width tail"),
            });
        }
    }

    Some(CursorSpec::hollow_box())
}

fn frame_cursor_spec(frame: &Frame) -> CursorSpec {
    frame
        .parameter_symbol(&crate::fixed_symbols::CURSOR_TYPE_PARAM)
        .and_then(|value| parse_cursor_spec(&value))
        .unwrap_or(CursorSpec::filled_box())
}

fn default_cursor_color_pixel(face_table: &FaceTable) -> u32 {
    FixedFace::Cursor
        .resolve(face_table)
        .background
        .or_else(|| FixedFace::Default.resolve(face_table).foreground)
        .map(|color| color_to_pixel(&color))
        .unwrap_or(0x000000)
}

fn frame_background_color_pixel(frame: &Frame, face_table: &FaceTable) -> u32 {
    frame
        .parameter_symbol(&crate::fixed_symbols::BACKGROUND_COLOR_PARAM)
        .and_then(|value| parse_color_pixel(&value, face_table.platform_colors()))
        .or_else(|| {
            FixedFace::Default
                .resolve(face_table)
                .background
                .map(|color| color_to_pixel(&color))
        })
        .unwrap_or(0x00ffffff)
}

fn frame_foreground_color_pixel(frame: &Frame, face_table: &FaceTable) -> u32 {
    frame
        .parameter_symbol(&crate::fixed_symbols::FOREGROUND_COLOR_PARAM)
        .and_then(|value| parse_color_pixel(&value, face_table.platform_colors()))
        .or_else(|| {
            FixedFace::Default
                .resolve(face_table)
                .foreground
                .map(|color| color_to_pixel(&color))
        })
        .unwrap_or(0x000000)
}

fn frame_mouse_color_pixel(frame: &Frame, face_table: &FaceTable) -> u32 {
    frame
        .parameter_symbol(&crate::fixed_symbols::MOUSE_COLOR_PARAM)
        .and_then(|value| parse_color_pixel(&value, face_table.platform_colors()))
        .unwrap_or(0x000000)
}

fn frame_cursor_color_pixel(frame: &Frame, face_table: &FaceTable) -> u32 {
    let pixel = frame
        .parameter_symbol(&crate::fixed_symbols::CURSOR_COLOR_PARAM)
        .and_then(|value| parse_color_pixel(&value, face_table.platform_colors()))
        .unwrap_or_else(|| default_cursor_color_pixel(face_table));

    // GNU GUI ports resolve `cursor-color` through x_set_cursor_color
    // (xfns.c): when the requested cursor pixel equals the frame background,
    // the actual physical cursor pixel falls back to the mouse pixel so an
    // empty-line or end-of-line filled box remains visible.  TTY frames keep
    // the terminal cursor color sentinel path, so only apply this to GUI
    // frames.
    if frame.effective_window_system().is_none() {
        return pixel;
    }

    let background = frame_background_color_pixel(frame, face_table);
    if pixel != background {
        return pixel;
    }

    let mouse = frame_mouse_color_pixel(frame, face_table);
    if mouse != background {
        return mouse;
    }

    // GNU first falls back to the mouse pixel. A dark child frame can make
    // cursor, mouse, and background all identical, however. Keep the stronger
    // renderer invariant that a filled cursor background remains visible on
    // an empty EOL/EOB slot, where there is no glyph foreground to rescue it.
    frame_foreground_color_pixel(frame, face_table)
}

fn frame_cursor_foreground_pixel(
    frame: &Frame,
    face_table: &FaceTable,
    x_cursor_fore_pixel: Option<Value>,
) -> u32 {
    // GNU's Vx_cursor_fore_pixel is a color-name string when explicitly set;
    // otherwise x_set_cursor_color uses FRAME_BACKGROUND_PIXEL.  The read is
    // in x_set_cursor_color (xfns.c:1482-1490), installed as the cursor-color
    // frame-parameter handler (xfns.c:10187): a command-context read of the C
    // global, so a live `let` is visible.  The caller resolves it with the
    // evaluator's current-context visible read.
    x_cursor_fore_pixel
        .and_then(|value| parse_color_pixel(&value, face_table.platform_colors()))
        .unwrap_or_else(|| frame_background_color_pixel(frame, face_table))
}

fn cursor_effect_name_from_symbol(value: Value) -> Option<String> {
    effect_name_from_lisp(value, EffectScope::Cursor).ok()
}

fn apply_cursor_effect_form(effects: &mut EffectsConfig, form: Value) -> bool {
    if form.is_nil() {
        return false;
    }
    let Ok(operation) = effect_operation_from_lisp(form, EffectScope::Cursor) else {
        return false;
    };
    let Ok(updated) = effects.apply_effects(&[operation]) else {
        return false;
    };
    *effects = updated;
    true
}

fn parse_cursor_effect_profile(value: Value) -> Option<EffectsConfig> {
    if value.is_nil() {
        return None;
    }
    let mut effects = EffectsConfig::cursor_profile_baseline();
    if value.is_cons() {
        let forms = list_to_vec(&value)?;
        let is_single_command = forms
            .first()
            .is_some_and(|head| cursor_effect_name_from_symbol(*head).is_some());
        if is_single_command {
            apply_cursor_effect_form(&mut effects, value).then_some(effects)
        } else {
            let mut any = false;
            for form in forms {
                if !apply_cursor_effect_form(&mut effects, form) {
                    return None;
                }
                any = true;
            }
            any.then_some(effects)
        }
    } else {
        apply_cursor_effect_form(&mut effects, value).then_some(effects)
    }
}

fn parse_visual_cursor_spec(
    value: Value,
    index: usize,
    default_color: u32,
    platform_colors: &neomacs_display_protocol::PlatformColorMap,
) -> Option<VisualCursorSpec> {
    let items = list_to_vec(&value)?;
    let mut charpos: Option<i64> = None;
    let mut cursor_type = Value::symbol(&BAR_CURSOR_TYPE);
    let mut color = default_color;
    let mut effects = None;

    let mut iter = items.chunks_exact(2);
    for pair in &mut iter {
        let key = pair[0].as_bare_symbol_name()?;
        let value = pair[1];
        match key {
            ":position" | ":pos" => {
                charpos = value.as_int().map(clamped_lisp_charpos_to_layout_i64);
            }
            ":cursor-type" | ":type" => {
                cursor_type = value;
            }
            ":color" => {
                if let Some(pixel) = parse_color_pixel(&value, platform_colors) {
                    color = pixel;
                }
            }
            ":effect" | ":effects" => {
                effects = parse_cursor_effect_profile(value);
            }
            _ => {}
        }
    }
    if !iter.remainder().is_empty() {
        return None;
    }

    let cursor = parse_cursor_spec(&cursor_type)?;
    Some(VisualCursorSpec {
        id: -1_000_000 - index as i32,
        charpos: charpos?,
        cursor_kind: cursor.cursor_kind,
        cursor_bar_width: cursor.bar_width,
        color,
        effects: effects.map(crate::types::SharedCursorEffects::from),
    })
}

fn parse_visual_cursors(
    buffer: &Buffer,
    default_color: u32,
    platform_colors: &neomacs_display_protocol::PlatformColorMap,
) -> Vec<VisualCursorSpec> {
    let Some(value) = buffer_local_value(buffer, LayoutVar::NeomacsVisualCursors) else {
        return Vec::new();
    };
    let Some(items) = list_to_vec(&value) else {
        return Vec::new();
    };
    items
        .into_iter()
        .enumerate()
        .filter_map(|(index, item)| {
            parse_visual_cursor_spec(item, index, default_color, platform_colors)
        })
        .collect()
}

fn effective_cursor_spec(
    frame: &Frame,
    buffer: &Buffer,
    cursor_role: WindowCursorRole,
    is_minibuffer: bool,
    window_cursor_type: Value,
) -> Option<CursorSpec> {
    let base = if window_cursor_type.bits() != Value::T.bits() {
        parse_cursor_spec(&window_cursor_type)
    } else if let Some(buffer_cursor_type) = buffer_local_value(buffer, LayoutVar::CursorType) {
        if buffer_cursor_type.bits() == Value::T.bits() {
            Some(frame_cursor_spec(frame))
        } else {
            parse_cursor_spec(&buffer_cursor_type)
        }
    } else {
        Some(frame_cursor_spec(frame))
    }?;

    // GNU `get_window_cursor_type` (xdisp.c:34670): the selected window of
    // a window-system frame that does not hold the display's focus
    // (`f != highlight_frame`) gets the non-selected cursor too.
    let frame_focused =
        frame.effective_window_system().is_none() || frame.display_focus.is_focused();
    if cursor_role.is_active() && frame_focused {
        return Some(base);
    }

    if !cursor_role.is_active() && is_minibuffer {
        return None;
    }

    let alt_cursor = buffer_local_value(buffer, LayoutVar::CursorInNonSelectedWindows);
    if let Some(value) = alt_cursor
        && value.bits() != Value::T.bits()
    {
        return parse_cursor_spec(&value);
    }

    // GNU `xdisp.c::get_window_cursor_type` applies the non-selected
    // fallback after resolving the base cursor kind: FilledBox becomes
    // HollowBox, explicit alternate cursor types win, and BAR cursors
    // narrow by one pixel when `cursor-in-non-selected-windows` is `t`.
    let mut adjusted = base;
    if adjusted.cursor_kind == CursorKind::FilledBox {
        adjusted.cursor_kind = CursorKind::HollowBox;
    } else if adjusted.cursor_kind == CursorKind::Bar {
        adjusted.bar_width = adjusted.bar_width.narrowed_for_non_selected_bar();
    }
    Some(adjusted)
}

/// Build `WindowParams` from neovm-core window + buffer + frame data.
///
/// `is_selected` indicates whether this window is the frame's selected window.
/// `is_minibuffer` indicates whether this is the minibuffer window.
///
/// Returns `None` for internal (non-leaf) windows.
#[allow(clippy::too_many_arguments)]
pub fn window_params_from_neovm(
    window: &Window,
    buffer: &Buffer,
    frame: &Frame,
    vars: VariableView<'_>,
    face_table: &FaceTable,
    default_font_ascent: Option<f32>,
    is_selected: bool,
    is_minibuffer: bool,
    window_cursor_type: Value,
    window_cursor_effect: Value,
    x_cursor_fore_pixel: Option<Value>,
) -> Option<WindowParams> {
    window_params_from_neovm_with_font_sizing(
        window,
        buffer,
        frame,
        vars,
        face_table,
        default_font_ascent,
        WindowDisplayRole {
            is_selected,
            cursor_role: WindowCursorRole::from_active(is_selected),
            mode_line_active: is_selected,
            is_minibuffer,
        },
        window_cursor_type,
        window_cursor_effect,
        x_cursor_fore_pixel,
        FontSizing::native_gui(),
    )
}

/// Selection-dependent display roles for one window.
///
/// GNU keeps cursor selection, active mode-line selection, and minibuffer
/// identity separate: during minibuffer input the caller loses the cursor but
/// retains its active mode line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowDisplayRole {
    /// Lisp/frame selection, published to consumers as window identity.
    pub is_selected: bool,
    /// Ownership of the frame's physical cursor; GNU may redirect this to the
    /// inactive echo-area mini-window without selecting it.
    pub cursor_role: WindowCursorRole,
    pub mode_line_active: bool,
    pub is_minibuffer: bool,
}

#[allow(clippy::too_many_arguments)]
pub fn window_params_from_neovm_with_font_sizing(
    window: &Window,
    buffer: &Buffer,
    frame: &Frame,
    vars: VariableView<'_>,
    face_table: &FaceTable,
    default_font_ascent: Option<f32>,
    display_role: WindowDisplayRole,
    window_cursor_type: Value,
    window_cursor_effect: Value,
    x_cursor_fore_pixel: Option<Value>,
    font_sizing: FontSizing,
) -> Option<WindowParams> {
    window_params_from_neovm_with_font_sizing_and_cache(
        window,
        buffer,
        frame,
        vars,
        face_table,
        default_font_ascent,
        display_role,
        window_cursor_type,
        window_cursor_effect,
        x_cursor_fore_pixel,
        font_sizing,
        None,
    )
}

/// Face-resolver source for [`window_params_from_neovm_with_font_sizing_and_resolver`].
///
/// Layout passes that already realized the frame's [`FaceResolver`] pass
/// [`Self::PreparedFrame`] (immediately after `realize_frame_fonts` with no
/// intervening Lisp) or [`Self::VerifyShared`] (after Lisp callbacks may have
/// run), avoiding a second `FaceResolver` construction and a second parse of
/// `font-encoding-charset-alist` per window.
#[derive(Clone, Copy)]
pub(crate) enum WindowParamsFaceResolver<'a> {
    PreparedFrame(&'a FaceResolver),
    VerifyShared(&'a FaceResolver),
    BuildFresh {
        gui_distant_cache: Option<&'a std::sync::Arc<GuiDistantPaintCache>>,
    },
}

/// Which `WindowParams` fields a caller actually consumes.
///
/// `TextExtent` / `TextExtentGeometry` walks never render window chrome
/// (`mode-line`, `header-line`, `tab-line`), cursors, or fill-column
/// indicators, so encoding that distinction as an enum skips resolving chrome
/// faces and cursor profiles on every `buffer-text-pixel-size` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowParamsScope {
    FullWindow,
    TextExtentOnly,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn window_params_from_neovm_with_font_sizing_and_cache(
    window: &Window,
    buffer: &Buffer,
    frame: &Frame,
    vars: VariableView<'_>,
    face_table: &FaceTable,
    default_font_ascent: Option<f32>,
    display_role: WindowDisplayRole,
    window_cursor_type: Value,
    window_cursor_effect: Value,
    x_cursor_fore_pixel: Option<Value>,
    font_sizing: FontSizing,
    gui_distant_cache: Option<&std::sync::Arc<GuiDistantPaintCache>>,
) -> Option<WindowParams> {
    window_params_from_neovm_with_font_sizing_and_resolver(
        window,
        buffer,
        frame,
        vars,
        face_table,
        default_font_ascent,
        display_role,
        window_cursor_type,
        window_cursor_effect,
        x_cursor_fore_pixel,
        font_sizing,
        WindowParamsFaceResolver::BuildFresh { gui_distant_cache },
        WindowParamsScope::FullWindow,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn window_params_from_neovm_with_font_sizing_and_resolver(
    window: &Window,
    buffer: &Buffer,
    frame: &Frame,
    vars: VariableView<'_>,
    face_table: &FaceTable,
    default_font_ascent: Option<f32>,
    display_role: WindowDisplayRole,
    window_cursor_type: Value,
    window_cursor_effect: Value,
    x_cursor_fore_pixel: Option<Value>,
    font_sizing: FontSizing,
    resolver_source: WindowParamsFaceResolver<'_>,
    params_scope: WindowParamsScope,
) -> Option<WindowParams> {
    let WindowDisplayRole {
        is_selected,
        cursor_role,
        mode_line_active,
        is_minibuffer,
    } = display_role;
    // GNU uses the same activity predicate for mode, header and tab lines:
    // selected/minibuffer-caller windows, or every window when this option is
    // nil (dispextern.h:1541-1558,1582-1599,1617-1633).
    let mode_line_active = mode_line_active
        || (neovm_core::face::realization::enabled()
            && neovm_core::face::realization::frame_is_tty_target(frame)
            && display_mode_line_in_non_selected_windows(buffer, vars));
    // Only leaf windows can be laid out.
    let effective_window_system = frame.effective_window_system();
    let is_window_system = effective_window_system.is_some();
    let window_system =
        effective_window_system.and_then(|v| v.as_bare_symbol_name().map(|s| s.to_string()));

    let (
        win_id,
        _buf_id,
        bounds,
        window_start,
        force_start,
        window_end,
        point,
        hscroll,
        vscroll,
        margins,
        left_fringe_width,
        right_fringe_width,
    ) = match window {
        Window::Leaf {
            id,
            buffer_id,
            bounds,
            window_start,
            force_start,
            window_end,
            point,
            hscroll,
            vscroll,
            margins,
            display,
            ..
        } => (
            *id,
            *buffer_id,
            bounds,
            *window_start,
            *force_start,
            *window_end,
            *point,
            *hscroll,
            *vscroll,
            *margins,
            // Mirrors GNU window_body_width (window.c:1109-1111):
            //   - (FRAME_WINDOW_P (f) ? WINDOW_FRINGES_WIDTH (w) : 0)
            // Fringes only subtract from the text area on GUI frames.
            // TTY frames always have 0 fringes regardless of the
            // `left-fringe` / `right-fringe` frame parameter values.
            if is_window_system {
                if display.left_fringe_width >= 0 {
                    display.left_fringe_width
                } else {
                    frame_fixed_parameter_int(frame, &crate::fixed_symbols::LEFT_FRINGE_PARAM, 8)
                        as i32
                }
            } else {
                0
            },
            if is_window_system {
                if display.right_fringe_width >= 0 {
                    display.right_fringe_width
                } else {
                    frame_fixed_parameter_int(frame, &crate::fixed_symbols::RIGHT_FRINGE_PARAM, 8)
                        as i32
                }
            } else {
                0
            },
        ),
        Window::Internal { .. } => return None,
    };

    let char_width = frame.char_width;
    let char_height = frame.char_height;
    let device_scale = neomacs_display_protocol::DeviceScale::new(frame.device_scale_factor as f32)
        .unwrap_or(neomacs_display_protocol::DeviceScale::ONE);
    // One authority for the default face's realized pixels, shared with the
    // image builtins so a spec keys the image cache identically from Lisp and
    // from layout (GNU: `lookup_image` via `DEFAULT_FACE_ID`).
    enum ActiveFaceResolver<'a> {
        Borrowed(&'a FaceResolver),
        Owned(Box<FaceResolver>),
    }
    impl std::ops::Deref for ActiveFaceResolver<'_> {
        type Target = FaceResolver;
        fn deref(&self) -> &Self::Target {
            match self {
                Self::Borrowed(shared) => shared,
                Self::Owned(owned) => owned,
            }
        }
    }
    let build_fresh_resolver =
        |distant_cache: Option<&std::sync::Arc<GuiDistantPaintCache>>| -> ActiveFaceResolver<'_> {
            let (default_fg, default_bg) = face_table.default_face_colors();
            let mut fresh = FaceResolver::with_definitions(
                // Window parameters are read in one step that runs no Lisp.
                FaceDefinitions::CallbackFree(face_table.clone()),
                default_fg,
                default_bg,
                frame.font_pixel_size,
                window_system,
                font_sizing,
                face_near_same_color_threshold_from_vars(vars),
            );
            if let Some(cache) = distant_cache {
                fresh.attach_gui_distant_cache(std::sync::Arc::clone(cache));
            }
            fresh.set_font_encoding_charset_alist_from_vars(vars);
            ActiveFaceResolver::Owned(Box::new(fresh))
        };
    let active_face_resolver = match resolver_source {
        WindowParamsFaceResolver::PreparedFrame(shared)
            if shared.can_reuse_prepared_frame_resolver(frame) =>
        {
            ActiveFaceResolver::Borrowed(shared)
        }
        WindowParamsFaceResolver::VerifyShared(shared)
            if shared.can_reuse_for_window_params(face_table, frame, vars, font_sizing) =>
        {
            ActiveFaceResolver::Borrowed(shared)
        }
        WindowParamsFaceResolver::PreparedFrame(shared)
        | WindowParamsFaceResolver::VerifyShared(shared) => {
            build_fresh_resolver(Some(shared.gui_distant_cache()))
        }
        WindowParamsFaceResolver::BuildFresh { gui_distant_cache } => {
            build_fresh_resolver(gui_distant_cache)
        }
    };
    let face_resolver: &FaceResolver = &active_face_resolver;

    // Convert neovm-core Rect to display Rect (same fields, different types).
    let display_bounds = Rect::new(bounds.x, bounds.y, bounds.width, bounds.height);

    let scroll_bar_geometry = window
        .display()
        .map(|display| resolve_window_scroll_bar_geometry(frame, display, is_minibuffer))
        .unwrap_or_default();
    let vertical_scroll_bar_side = scroll_bar_geometry
        .vertical_type
        .and_then(|value| VerticalScrollBarType::from_symbol_value(&value))
        .map(|side| side.name().to_string());
    let left_sb = scroll_bar_geometry.left_area_width.max(0) as f32;
    let right_sb = scroll_bar_geometry.right_area_width.max(0) as f32;
    let scroll_bar_pixel_width = left_sb.max(right_sb);
    let scroll_bar_pixel_height = scroll_bar_geometry.horizontal_area_height.max(0) as f32;
    let horizontal_scroll_bar = scroll_bar_pixel_height > 0.0;
    let scroll_bar_thumb_length =
        if effective_buffer_bool_id(buffer, vars, &SCROLL_BAR_ADJUST_THUMB_PORTION) {
            // `WINDOW_TOTAL_LINES` (src/gtkutil.c:5018).
            ScrollBarThumbLength::WindowLines(window.total_lines(char_height))
        } else {
            ScrollBarThumbLength::Portion
        };

    // Compute text bounds (bounds minus scroll bars, fringes, and margins).
    let left_fringe = left_fringe_width.max(0) as f32;
    let right_fringe = right_fringe_width.max(0) as f32;
    let left_margin = margins.left() as f32 * char_width;
    let right_margin = margins.right() as f32 * char_width;
    let text_x = bounds.x + left_sb + left_fringe + left_margin;
    let text_width = (bounds.width
        - left_sb
        - right_sb
        - left_fringe
        - right_fringe
        - left_margin
        - right_margin)
        .max(0.0);
    let text_bounds = Rect::new(text_x, bounds.y, text_width, bounds.height);

    let window_kind = if is_minibuffer {
        WindowKind::Minibuffer
    } else {
        WindowKind::Main
    };

    // Read buffer-local variables.
    let wrap_mode = effective_wrap_mode(window, buffer, frame, vars, hscroll);
    let word_wrap = effective_buffer_bool(buffer, vars, LayoutVar::WordWrap);
    let word_wrap_policy = neovm_core::window::word_wrap_policy_for_buffer(
        buffer,
        if word_wrap && effective_buffer_bool(buffer, vars, LayoutVar::WordWrapByCategory) {
            neovm_core::window::WordWrapMode::Category
        } else {
            neovm_core::window::WordWrapMode::Whitespace
        },
    );
    let tab_width = effective_buffer_int(buffer, vars, LayoutVar::TabWidth, 8) as i32;
    let display_line_numbers = DisplayLineNumbersMode::from_lisp_value(effective_buffer_value(
        buffer,
        vars,
        LayoutVar::DisplayLineNumbers,
    ))
    .for_window_kind(window_kind);
    // GNU `try_scrolling` reads `scroll-conservatively` / `scroll-margin`
    // (buffer-local with a global fallback) to choose between minimal scrolling
    // and recentering point when point jumps off-screen (src/xdisp.c).
    let scroll_conservatively =
        effective_buffer_int(buffer, vars, LayoutVar::ScrollConservatively, 0);
    let scroll_step = effective_buffer_int(buffer, vars, LayoutVar::ScrollStep, 0);
    // GNU reads `scroll-minibuffer-conservatively` in redisplay_window
    // (xdisp.c:21092/21103), with the window's buffer current (xdisp.c:20555),
    // so a buffer-local binding takes effect.
    let scroll_minibuffer_conservatively = effective_scroll_minibuffer_conservatively(buffer, vars);
    let make_cursor_line_fully_visible = effective_make_cursor_line_fully_visible(buffer, vars);
    // GNU `window_scroll_margin` (src/window.c:6207) caps `scroll-margin` by
    // `maximum-scroll-margin`, which only counts when it is a float. Resolve
    // both here so every layout consumer sees the same effective margin.
    let scroll_margin = neovm_core::window::ScrollMargin::from_lisp_values(
        effective_buffer_int(buffer, vars, LayoutVar::ScrollMargin, 0),
        effective_buffer_value(buffer, vars, LayoutVar::MaximumScrollMargin)
            .and_then(Value::as_float),
    );

    let overline_margin = crate::types::OverlineMargin::from_gnu(effective_buffer_int(
        buffer,
        vars,
        LayoutVar::OverlineMargin,
        2,
    ));

    let (
        mode_line_height,
        header_line_height,
        tab_line_height,
        cursor_spec,
        cursor_color,
        cursor_foreground,
        cursor_effects,
        visual_cursors,
        x_stretch_cursor,
        fill_column_indicator,
    ) = match params_scope {
        WindowParamsScope::TextExtentOnly => (
            0.0,
            0.0,
            0.0,
            CursorSpec {
                cursor_kind: CursorKind::NoCursor,
                bar_width: CursorBarWidth::DEFAULT,
            },
            0,
            0,
            None,
            Vec::new(),
            false,
            None,
        ),
        WindowParamsScope::FullWindow => {
            // GNU window.c gates chrome reservation through window_wants_*:
            // a mode/header/tab line is shown only for leaf non-minibuffer
            // windows whose window parameter is not `none`, whose window
            // parameter or buffer-local format is non-nil, and whose window is
            // high enough to hold the requested chrome.
            let chrome = neovm_core::window::WindowChromePresence::resolve(
                window,
                buffer,
                frame,
                is_minibuffer,
            );
            use neovm_core::window::WindowChromeLine;
            let wants_mode_line = chrome.contains(WindowChromeLine::ModeLine);
            let wants_header_line = chrome.contains(WindowChromeLine::HeaderLine);
            let wants_tab_line = chrome.contains(WindowChromeLine::TabLine);

            // Window chrome is buffer-owned in GNU: `face-remapping-alist` can remap
            // mode-line, header-line, and tab-line independently for this buffer.  Keep
            // the buffer in the resolution seam for both the geometry estimate and the
            // later row render so they cannot select different effective faces.
            let mut chrome_face_next_check = buffer.point_max_char_pos().get();
            let mut resolve_window_chrome_face = |origin: DisplayOrigin| {
                face_resolver.default_base_face_for_origin(
                    Some(buffer),
                    &origin,
                    &mut chrome_face_next_check,
                )
            };
            let chrome_measurement_mode =
                crate::display_row::face_state::DisplayRowMeasurementMode::of_frame(frame);

            // GNU xdisp.c's estimate_mode_line_height starts from the frame line
            // height and lets realized face metrics grow from there.
            let mode_line_height = if wants_mode_line {
                chrome_face_pixel_height(
                    &resolve_window_chrome_face(DisplayOrigin::ModeLine {
                        selected: mode_line_active,
                    }),
                    char_height,
                    device_scale,
                    overline_margin,
                    chrome_measurement_mode,
                )
            } else {
                0.0
            };

            let cursor_spec = effective_cursor_spec(
                frame,
                buffer,
                cursor_role,
                is_minibuffer,
                window_cursor_type,
            )
            .unwrap_or(CursorSpec {
                cursor_kind: CursorKind::NoCursor,
                bar_width: CursorBarWidth::DEFAULT,
            });
            let cursor_color = frame_cursor_color_pixel(frame, face_table);
            let cursor_foreground =
                frame_cursor_foreground_pixel(frame, face_table, x_cursor_fore_pixel);
            let cursor_effects = parse_cursor_effect_profile(window_cursor_effect).or_else(|| {
                buffer_local_value(buffer, LayoutVar::NeomacsCursorEffect)
                    .and_then(parse_cursor_effect_profile)
            });
            let visual_cursors =
                parse_visual_cursors(buffer, cursor_color, face_table.platform_colors());
            // GNU reads `x-stretch-cursor` while drawing the cursor from the window's
            // buffer: display_and_set_cursor (xdisp.c:2727) and
            // x_draw_stretch_glyph_string (xterm.c:10645) run inside redisplay_window,
            // which made the window's buffer current (xdisp.c:20555).  The
            // buffer-local binding therefore wins over the global default.
            let x_stretch_cursor = effective_buffer_bool_id(buffer, vars, &X_STRETCH_CURSOR);
            let fill_column_indicator = buffer_fill_column_indicator(buffer, vars);

            let header_line_height = if wants_header_line {
                chrome_face_pixel_height(
                    &resolve_window_chrome_face(DisplayOrigin::HeaderLine {
                        selected: mode_line_active,
                    }),
                    char_height,
                    device_scale,
                    overline_margin,
                    chrome_measurement_mode,
                )
            } else {
                0.0
            };

            let tab_line_height = if wants_tab_line {
                chrome_face_pixel_height(
                    &face_resolver.resolve_buffer_tab_line_face(
                        buffer,
                        crate::display_face_policy::TabLineFaceRole::from(mode_line_active),
                    ),
                    char_height,
                    device_scale,
                    overline_margin,
                    chrome_measurement_mode,
                )
            } else {
                0.0
            };
            (
                mode_line_height,
                header_line_height,
                tab_line_height,
                cursor_spec,
                cursor_color,
                cursor_foreground,
                cursor_effects,
                visual_cursors,
                x_stretch_cursor,
                fill_column_indicator,
            )
        }
    };

    let buffer_default_face = face_resolver.resolve_buffer_default_face(buffer);
    let default_fg = buffer_default_face.fg;
    let default_bg = buffer_default_face.bg;
    // The frame's own `default` face, un-remapped: GNU's `FRAME_FOREGROUND_PIXEL`
    // and `FRAME_BACKGROUND_PIXEL` (src/image.c:6518, :10092), which a buffer's
    // `face-remapping-alist` does not move (issue #556).
    let frame_foreground = face_resolver.default_face().fg;
    let frame_background = face_resolver.default_face().bg;

    let bidi_paragraph_directions = layout_paragraph_directions(buffer, vars);
    let glyph_matrix_input = window.display()?.glyph_matrix_row_scale.snapshot();
    Some(WindowParams {
        // Filled in by `resolve_window_display_source_params`, the one place
        // every window's params pass through that also holds the evaluator.
        space_image_catalog: None,
        platform_colors: face_table.platform_colors_arc(),
        pending_sync_images: None,
        window_id: win_id.0 as i64,
        buffer_id: buffer.id().0,
        bounds: display_bounds,
        text_bounds,
        selected: is_selected,
        cursor_role,
        mode_line_active,
        kind: window_kind,
        left_col: window.left_col(),
        top_line: window.top_line(),
        // Window::window_start tracks GNU marker positions (1-based).
        // Normalize to the layout engine's internal 0-based char positions.
        window_start: lisp_char_pos_to_layout_i64(window_start),
        measurement_rows: None,
        measurement_width: None,
        source_extent: crate::types::WindowSourceExtent::Viewport,
        measurement_pixels: None,
        measurement_end_charpos: None,
        measurement_stop_after_charpos: None,
        snapshot_content_kind: neovm_core::window::SnapshotContentKind::FullPresentation,
        query_target: None,
        force_start,
        // GNU stores this as an offset from Z; recover the Lisp position and
        // normalize to the layout engine's 0-based space.
        previous_visible_end: match window_end {
            WindowEndState::Current(record) => {
                let buffer_z = LispCharPos1::from_one_based_usize(
                    buffer.point_max_char_pos().get().saturating_add(1),
                );
                Some(lisp_char_pos_to_layout_i64(record.charpos_from_z(buffer_z)))
            }
            WindowEndState::Unrecorded | WindowEndState::Stale(_) => None,
        },
        // Mirror GNU `window.c:window_point` (around line 1782):
        //
        //   return (w == XWINDOW (selected_window)
        //           ? BUF_PT (XBUFFER (w->contents))
        //           : XMARKER (w->pointm)->charpos);
        //
        // For the selected window, the authoritative point lives in the
        // buffer (`BUF_PT`), because editing commands like
        // self-insert-command advance `buf->pt` but do not touch
        // `w->pointm` until the window is later deselected (via
        // `select_window`, which saves the live buffer point into the
        // outgoing window's pointm marker).  Reading `Window::point` here
        // would see a stale pre-command value and place the cursor one
        // character behind where typing just landed.  For non-selected
        // windows, `Window::point` is the right source (it was snapshotted
        // from `buf->pt` the last time the window was deselected).
        //
        // Buffer point is already 0-based (matches the layout engine's
        // internal coordinate system); `Window::point` is GNU/Lisp 1-based
        // and gets normalized with the usual `-1`.
        point: if is_selected {
            buffer.point_char_pos().get() as i64
        } else {
            lisp_char_pos_to_layout_i64(point)
        },
        buffer_size: buffer.point_max_char_pos().get() as i64,
        buffer_modiff: buffer.modified_tick(),
        buffer_begv: buffer.point_min_char_pos().get() as i64,
        display_line_numbers,
        hscroll: hscroll as i32,
        vscroll,
        wrap_mode,
        word_wrap,
        word_wrap_policy,
        bidi_paragraph_directions,
        tab_width,
        scroll_conservatively,
        scroll_step,
        scroll_minibuffer_conservatively,
        make_cursor_line_fully_visible,
        scroll_margin,
        default_fg,
        default_bg,
        frame_foreground,
        frame_background,
        char_width,
        char_height,
        window_system: is_window_system,
        glyph_matrix_row_scale: glyph_matrix_input.row_scale(),
        glyph_matrix_rows: glyph_matrix_input.allocated_rows(),
        smallest_opened_font_height: frame.layout_inputs().smallest_opened_font_height,
        font_pixel_size: frame.font_pixel_size,
        image_scale_environment: image_scale_environment(frame, vars, Some(buffer)),
        font_ascent: if is_window_system {
            default_font_ascent
                .filter(|ascent| *ascent > 0.0)
                .unwrap_or_else(|| (frame.font_pixel_size * 0.8).round())
        } else {
            // GNU terminal redisplay has no font object here.  Stretch
            // glyphs and ordinary rows use one terminal cell, not the
            // GUI default font pixel ascent.
            char_height.max(1.0)
        },
        mode_line_height,
        header_line_height,
        tab_line_height,
        cursor_kind: cursor_spec.cursor_kind,
        cursor_bar_width: cursor_spec.bar_width,
        x_stretch_cursor,
        cursor_follow_glyph: is_window_system
            && effective_buffer_bool(buffer, vars, LayoutVar::NeomacsCursorFollowGlyph),
        cursor_color,
        cursor_foreground,
        cursor_effects: cursor_effects.map(crate::types::SharedCursorEffects::from),
        visual_cursors,
        left_fringe_width: left_fringe,
        right_fringe_width: right_fringe,
        fringes_outside_margins: window
            .display()
            .is_some_and(|display| display.fringes_outside_margins),
        // `indicate-empty-lines` and `show-trailing-whitespace` are per-buffer
        // display variables in GNU (DEFVAR_PER_BUFFER): a `setq-default` enables
        // them in every buffer that has no local override. Read the EFFECTIVE
        // value (buffer-local, else global/default) — `buffer_local_bool` sees
        // only an explicit local binding and so silently ignored `setq-default`.
        indicate_empty_lines: if effective_buffer_bool(buffer, vars, LayoutVar::IndicateEmptyLines)
        {
            1
        } else {
            0
        },
        show_trailing_whitespace: effective_buffer_bool(
            buffer,
            vars,
            LayoutVar::ShowTrailingWhitespace,
        ),
        trailing_ws_bg: face_bg_pixel(face_table, FixedFace::TrailingWhitespace, 0),
        fill_column_indicator: fill_column_indicator
            .map(|(column, _)| column)
            .unwrap_or(-1),
        fill_column_indicator_char: fill_column_indicator
            .map(|(_, character)| character)
            .unwrap_or('|'),
        fill_column_indicator_fg: face_fg_pixel(face_table, FixedFace::FillColumnIndicator, 0),
        extra_line_spacing: match buffer_local_value(buffer, LayoutVar::LineSpacing) {
            Some(v) if v.is_fixnum() => v.as_fixnum().unwrap() as f32,
            Some(v) if v.is_float() => v.xfloat() as f32,
            _ => 0.0,
        },
        overline_margin,
        selective_display: buffer_selective_display(buffer),
        escape_glyph_fg: face_fg_pixel(face_table, FixedFace::EscapeGlyph, 0),
        nobreak_char_display: effective_nobreak_char_display(buffer, vars),
        // GNU merges `nobreak-space` for non-ASCII spaces (and `nobreak-hyphen`
        // for hyphens) in highlight mode; `nobreak-space` inherits `escape-glyph`,
        // so `resolve` yields the escape-glyph color when nobreak-space itself
        // sets no foreground (xdisp.c:8594-8617, faces.el `nobreak-space`).
        nobreak_char_fg: face_fg_pixel(face_table, FixedFace::NobreakSpace, 0),
        glyphless_char_fg: face_fg_pixel(face_table, FixedFace::GlyphlessChar, 0),
        wrap_prefix: Vec::new(),
        line_prefix: Vec::new(),
        left_margin_width: left_margin,
        left_margin_columns: i64::try_from(margins.left())
            .expect("left margin column count fits in evaluator geometry"),
        right_margin_width: right_margin,
        right_margin_columns: i64::try_from(margins.right())
            .expect("right margin column count fits in evaluator geometry"),
        vertical_scroll_bar_side,
        scroll_bar_thumb_length,
        horizontal_scroll_bar,
        scroll_bar_pixel_width,
        scroll_bar_pixel_height,
    })
}

/// The sole owner of a frame's active physical cursor for one redisplay.
///
/// Window selection remains a separate fact.  `InactiveEchoArea` models GNU's
/// `cursor-in-echo-area` redirection without manufacturing a selected
/// minibuffer window, while `None` prevents non-selected frames from
/// publishing an active cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RedisplayCursorTarget {
    None,
    LiveWindow(WindowId),
    InactiveEchoArea(WindowId),
}

impl RedisplayCursorTarget {
    pub(crate) fn role_for(self, window_id: WindowId) -> WindowCursorRole {
        WindowCursorRole::from_active(matches!(
            self,
            Self::LiveWindow(owner) | Self::InactiveEchoArea(owner) if owner == window_id
        ))
    }
}

pub(crate) fn redisplay_cursor_target(
    evaluator: &Context,
    frame_id: FrameId,
) -> RedisplayCursorTarget {
    let Some(frame) = evaluator.frame_manager().get(frame_id) else {
        return RedisplayCursorTarget::None;
    };
    let frame_is_selected = evaluator
        .frame_manager()
        .selected_frame()
        .is_some_and(|selected| selected.id == frame_id);
    if !frame_is_selected {
        return RedisplayCursorTarget::None;
    }

    // A window system frame shows the cursor in its window while the echo area
    // is empty (GNU `set_window_cursor_after_update`, src/dispnew.c:5088). A terminal does not
    // ask for a message (`tty_set_cursor`, src/dispnew.c:5675).
    let echo_area_takes_cursor =
        evaluator.has_current_message() || frame.effective_window_system().is_none();
    if echo_area_takes_cursor
        && evaluator.inactive_echo_area_cursor_requested()
        && let Some(minibuffer) = frame.minibuffer_window
        && !evaluator.minibuffer_window_is_active(minibuffer)
    {
        return RedisplayCursorTarget::InactiveEchoArea(minibuffer);
    }

    RedisplayCursorTarget::LiveWindow(frame.selected_window)
}

/// Collect all leaf windows from a frame (including minibuffer) and build
/// `WindowParams` for each.
///
/// Returns `(FrameParams, Vec<WindowParams>)`, or `None` if the frame does
/// not exist.
pub fn collect_layout_params(
    evaluator: &Context,
    frame_id: FrameId,
    default_font_ascent: Option<f32>,
) -> Option<(FrameParams, Vec<WindowParams>)> {
    collect_layout_params_with_font_sizing(
        evaluator,
        frame_id,
        default_font_ascent,
        FontSizing::native_gui(),
    )
}

pub fn collect_layout_params_with_font_sizing(
    evaluator: &Context,
    frame_id: FrameId,
    default_font_ascent: Option<f32>,
    font_sizing: FontSizing,
) -> Option<(FrameParams, Vec<WindowParams>)> {
    collect_layout_params_with_font_sizing_and_cache(
        evaluator,
        frame_id,
        default_font_ascent,
        font_sizing,
        None,
    )
}

pub(crate) fn collect_layout_params_with_font_sizing_and_cache(
    evaluator: &Context,
    frame_id: FrameId,
    default_font_ascent: Option<f32>,
    font_sizing: FontSizing,
    gui_distant_cache: Option<&std::sync::Arc<GuiDistantPaintCache>>,
) -> Option<(FrameParams, Vec<WindowParams>)> {
    collect_layout_params_with_font_sizing_and_resolver(
        evaluator,
        frame_id,
        default_font_ascent,
        font_sizing,
        WindowParamsFaceResolver::BuildFresh { gui_distant_cache },
    )
}

pub(crate) fn collect_layout_params_with_font_sizing_and_resolver(
    evaluator: &Context,
    frame_id: FrameId,
    default_font_ascent: Option<f32>,
    font_sizing: FontSizing,
    resolver_source: WindowParamsFaceResolver<'_>,
) -> Option<(FrameParams, Vec<WindowParams>)> {
    let frame = evaluator.frame_manager().get(frame_id)?;
    let frame_is_selected = evaluator
        .frame_manager()
        .selected_frame()
        .is_some_and(|selected| selected.id == frame_id);
    let minibuffer_caller = evaluator.minibuffer_selected_window_id();
    let cursor_target = redisplay_cursor_target(evaluator, frame_id);
    let frame_params =
        frame_params_from_neovm(frame, evaluator.face_table(), evaluator.variables());
    // GNU reads Vx_cursor_fore_pixel in x_set_cursor_color (xfns.c:1482-1490,
    // the cursor-color frame-parameter handler installed at xfns.c:10187): a
    // command-context C-global read, so a live `let` is visible.
    let x_cursor_fore_pixel =
        visible_value(evaluator, crate::fixed_symbols::X_CURSOR_FORE_PIXEL.id());

    let mut window_params = Vec::new();

    // Collect leaf windows from the root window tree.  Root leaves only --
    // the minibuffer is positioned separately below -- so this is
    // `root_leaf_ids`, not `all_leaf_ids`.
    let leaf_ids = frame.root_leaf_ids();
    for win_id in &leaf_ids {
        let Some(window) = frame.find_window(*win_id) else {
            continue;
        };
        let Some(buf_id) = window.buffer_id() else {
            continue;
        };
        let Some(buffer) = evaluator.buffer_manager().get(buf_id) else {
            continue;
        };
        let is_selected = frame_is_selected && frame.selected_window == *win_id;
        let mode_line_active = frame_is_selected
            && (frame.selected_window == *win_id || minibuffer_caller == Some(*win_id));
        let window_cursor_type = evaluator.frame_manager().window_cursor_type(*win_id);
        let window_cursor_effect = evaluator
            .frame_manager()
            .window_parameter(*win_id, &Value::symbol(&NEOMACS_CURSOR_EFFECT))
            .unwrap_or(Value::NIL);
        if let Some(wp) = window_params_from_neovm_with_font_sizing_and_resolver(
            window,
            buffer,
            frame,
            evaluator.variables(),
            evaluator.face_table(),
            default_font_ascent,
            WindowDisplayRole {
                is_selected,
                cursor_role: cursor_target.role_for(*win_id),
                mode_line_active,
                is_minibuffer: frame.minibuffer_window == Some(*win_id),
            },
            window_cursor_type,
            window_cursor_effect,
            x_cursor_fore_pixel,
            font_sizing,
            resolver_source,
            WindowParamsScope::FullWindow,
        ) {
            tracing::debug!(
                "layout window cursor: win={} selected={} minibuffer={} kind={:?} width={} color=#{:06x} window-cursor-type={:?}",
                wp.window_id,
                wp.selected,
                wp.is_minibuffer(),
                wp.cursor_kind,
                wp.cursor_bar_width,
                wp.cursor_color,
                window_cursor_type,
            );
            window_params.push(wp);
        }
    }

    if window_params.len() > 1 {
        tracing::debug!(
            "collect_layout_params: {} leaf windows, root bounds=({},{} {}x{})",
            window_params.len(),
            frame.root_window().bounds().x,
            frame.root_window().bounds().y,
            frame.root_window().bounds().width,
            frame.root_window().bounds().height,
        );
    }

    // Add minibuffer window if present.
    if let Some(mini_leaf) = &frame.minibuffer_leaf {
        let buf_id = mini_leaf.buffer_id();
        let buffer = buf_id.and_then(|id| evaluator.buffer_manager().get(id));
        if let Some(buffer) = buffer {
            let is_selected = frame_is_selected && frame.selected_window == mini_leaf.id();
            let window_cursor_type = evaluator.frame_manager().window_cursor_type(mini_leaf.id());
            let window_cursor_effect = evaluator
                .frame_manager()
                .window_parameter(mini_leaf.id(), &Value::symbol(&NEOMACS_CURSOR_EFFECT))
                .unwrap_or(Value::NIL);
            if let Some(wp) = window_params_from_neovm_with_font_sizing_and_resolver(
                mini_leaf,
                buffer,
                frame,
                evaluator.variables(),
                evaluator.face_table(),
                default_font_ascent,
                WindowDisplayRole {
                    is_selected,
                    cursor_role: cursor_target.role_for(mini_leaf.id()),
                    mode_line_active: is_selected,
                    is_minibuffer: true,
                },
                window_cursor_type,
                window_cursor_effect,
                x_cursor_fore_pixel,
                font_sizing,
                resolver_source,
                WindowParamsScope::FullWindow,
            ) {
                tracing::debug!(
                    "layout window cursor: win={} selected={} minibuffer=true kind={:?} width={} color=#{:06x} window-cursor-type={:?}",
                    wp.window_id,
                    wp.selected,
                    wp.cursor_kind,
                    wp.cursor_bar_width,
                    wp.cursor_color,
                    window_cursor_type,
                );
                tracing::debug!(
                    "  minibuffer id={} bounds=({},{} {}x{})",
                    wp.window_id,
                    wp.bounds.x,
                    wp.bounds.y,
                    wp.bounds.width,
                    wp.bounds.height,
                );
                window_params.push(wp);
            }
        }
    }

    Some((frame_params, window_params))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LayoutLineCountMode {
    Off,
    On,
    Verify,
}

impl LayoutLineCountMode {
    #[inline]
    fn from_setting(setting: Option<&str>) -> Self {
        match setting
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("on" | "1" | "true" | "yes") => Self::On,
            Some("verify") => Self::Verify,
            None => Self::On,
            _ => Self::Off,
        }
    }
}

#[inline]
fn layout_line_count_mode() -> LayoutLineCountMode {
    static MODE: std::sync::OnceLock<LayoutLineCountMode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        LayoutLineCountMode::from_setting(
            std::env::var("NEOMACS_LAYOUT_LINE_COUNT").ok().as_deref(),
        )
    })
}

/// Buffer accessor for the layout engine.
///
/// Wraps a reference to a neovm-core `Buffer` and provides the operations
/// that the layout engine needs: text byte copying, position conversion,
/// and line counting.
pub(crate) struct RustBufferAccess<'a, B: LayoutBufferView> {
    buffer: &'a B,
}

impl<'a, B: LayoutBufferView> RustBufferAccess<'a, B> {
    /// Create a new buffer accessor.
    pub fn new(buffer: &'a B) -> Self {
        Self { buffer }
    }

    /// The underlying layout view (for buffer-local lookups the accessor does
    /// not wrap).
    pub fn view(&self) -> &'a B {
        self.buffer
    }

    /// Convert an internal neovm buffer character position to a byte position.
    ///
    /// `WindowParams` used by the pure-Rust layout path carry neovm-core's
    /// internal character positions, which are 0-based and use an exclusive
    /// accessible end (`accessible_end_char` / `buffer_size`).
    pub fn charpos_to_bytepos(&self, charpos: i64) -> i64 {
        buffer_i64_charpos_to_emacs_byte_pos(self.buffer, charpos).get() as i64
    }

    /// Classify an unmeasured layout-character span for forward scrolling.
    ///
    /// This is shared by pre-layout source selection and post-layout retries;
    /// neither phase may silently fall back to source-line arithmetic across a
    /// span whose display walk can consume or replace source text.
    pub(crate) fn forward_scroll_measurement(
        &self,
        char_from: i64,
        char_to: i64,
    ) -> ForwardScrollMeasurement {
        if char_to <= char_from {
            return ForwardScrollMeasurement::SourceLineEstimate;
        }
        if buffer_selective_display(self.view()) != 0
            || RustTextPropAccess::new(self.view())
                .has_display_row_collapse_between(char_from, char_to)
        {
            ForwardScrollMeasurement::DisplayRowsRequired
        } else {
            ForwardScrollMeasurement::SourceLineEstimate
        }
    }

    /// Convert a GNU Lisp-visible buffer position to a byte position.
    ///
    /// GNU Lisp positions are 1-based, so this is only appropriate for
    /// values coming from Lisp APIs such as `minibuffer-prompt-end`.
    pub fn lisp_charpos_to_bytepos(&self, charpos: i64) -> i64 {
        let Some(charpos) = lisp_charpos_to_layout_char_pos(charpos) else {
            return 0;
        };
        buffer_charpos_to_emacs_byte_pos(self.buffer, charpos).get() as i64
    }

    /// Copy buffer text bytes in the range `[byte_from, byte_to)` into `out`.
    ///
    /// Uses backend-neutral Emacs byte ranges so layout is independent of
    /// the concrete buffer storage.
    pub fn copy_text(&self, byte_from: i64, byte_to: i64, out: &mut Vec<u8>) {
        let Some(range) = clamped_layout_emacs_byte_range(self.buffer, byte_from, byte_to) else {
            out.clear();
            return;
        };
        self.buffer.layout_copy_emacs_byte_range_to(range, out);
    }

    /// Count the number of newlines in `[byte_from, byte_to)`.
    ///
    /// Used for line number display.
    pub fn count_lines(&self, byte_from: i64, byte_to: i64) -> i64 {
        let Some(range) = clamped_layout_emacs_byte_range(self.buffer, byte_from, byte_to) else {
            return 0;
        };
        if let Some(count) = self.buffer.layout_indexed_newline_count(range) {
            return count as i64;
        }
        self.count_line_chunks(range, layout_line_count_mode())
    }

    #[inline]
    fn count_line_chunks(&self, range: EmacsByteRange, mode: LayoutLineCountMode) -> i64 {
        let mut count: i64 = 0;
        self.buffer
            .layout_try_for_each_emacs_byte_range_chunk(range, |chunk| {
                let found = match mode {
                    LayoutLineCountMode::Off => chunk.iter().filter(|byte| **byte == b'\n').count(),
                    LayoutLineCountMode::On => memchr::memchr_iter(b'\n', chunk).count(),
                    LayoutLineCountMode::Verify => {
                        let found = memchr::memchr_iter(b'\n', chunk).count();
                        let scalar = chunk.iter().filter(|byte| **byte == b'\n').count();
                        assert_eq!(found, scalar, "line count verify: chunk scan disagrees");
                        found
                    }
                };
                count += found as i64;
                Ok::<(), std::convert::Infallible>(())
            })
            .expect("newline counting is infallible");
        count
    }

    /// Find a read boundary after N source newlines that cannot be consumed by
    /// a display/invisible property, scanning only `[byte_from, byte_limit)`.
    /// Inserted strings and wrapping only add rows. Conservatively ignore every
    /// newline covered by either property, including inactive values and
    /// overlays belonging to another window. Skip hazardous extents directly,
    /// so a large fold needs no per-line property queries. The returned offset
    /// always follows a real newline.
    ///
    /// This is a line-EXISTENCE query: `None` says the bounded region holds
    /// fewer than `n` preserved newlines, never that the buffer ended. GNU
    /// asks the same question of `find_newline` (src/search.c:675), which
    /// answers it from the newline cache's newline-free region records
    /// (src/search.c:595-644 `region_cache_forward`), and it bounds its own
    /// continued-line search by the window's cell count
    /// (`WINDOW_TOTAL_LINES (w) * WINDOW_TOTAL_COLS (w)`, src/xdisp.c:19763).
    /// A caller that only needs a screenful of lines must pass such a bound,
    /// or a newline-less tail walks (and is then copied) to ZV.
    pub fn find_nth_preserved_newline_within(
        &self,
        byte_from: i64,
        byte_limit: i64,
        n: usize,
    ) -> Option<i64> {
        let bounds =
            clamped_layout_emacs_byte_range(self.buffer, byte_from, byte_limit.min(self.zv()))?;
        if n == 0 {
            return Some(bounds.start().get() as i64);
        }
        // GNU `get_next_display_element` (`src/xdisp.c:8488-8513`): if the
        // active display table remaps `?\n` without a trailing `?\n` (e.g. `[]`
        // or `[? ]`), raw newlines join lines instead of breaking display rows.
        if !display_table_newline_breaks_row(self.buffer) {
            return None;
        }
        let lookups = [
            &crate::fixed_symbols::DISPLAY,
            &crate::fixed_symbols::INVISIBLE,
            &crate::fixed_symbols::COMPOSITION,
        ]
        .map(|symbol| LayoutCharPropertyLookup::new(self.buffer, Value::symbol(symbol)));
        let auto_spans = self.buffer.layout_automatic_composition_spans();
        let auto_capture_end = self.buffer.layout_automatic_composition_capture_end();
        let overlays = self.buffer.layout_overlays();
        // Record range-view underflow for the scan floor BEFORE any absent-key
        // fast path skips the overlay loop.
        let overlay_lookup_relevant = [
            lookups[0].overlays_may_carry_property_at(overlays, bounds.start()),
            lookups[1].overlays_may_carry_property_at(overlays, bounds.start()),
            lookups[2].overlays_may_carry_property_at(overlays, bounds.start()),
        ];
        let check_overlays = overlay_lookup_relevant.iter().any(|&relevant| relevant);
        let mut start = bounds.start();
        let mut remaining = n;
        while start < bounds.end() {
            let mut offset = start.get();
            let result = self.buffer.layout_try_for_each_emacs_byte_range_chunk(
                EmacsByteRange::new(start, bounds.end()),
                |chunk| {
                    // memchr, not a scalar byte loop: on a newline-free region
                    // this query is a scan for the first newline, which GNU
                    // answers from the newline cache without reading the bytes
                    // at all (src/search.c:595-644); the vectorized search is
                    // the closest bounded equivalent.
                    let mut searched = 0;
                    while let Some(found) = memchr::memchr(b'\n', &chunk[searched..]) {
                        let index = searched + found;
                        searched = index + 1;
                        let pos = EmacsBytePos::new(offset + index);
                        let after = EmacsBytePos::new(pos.get() + 1);
                        let mut skip_to = pos;
                        for lookup in &lookups {
                            if let Some(extent) =
                                lookup.effective_text_extent_at(self.buffer, pos, bounds)
                            {
                                skip_to = skip_to.max(extent.end());
                            }
                        }
                        if !auto_spans.is_empty() || auto_capture_end.is_some() {
                            let pos_char = self.buffer.layout_emacs_byte_pos_to_char_pos(pos);
                            if auto_capture_end.is_some_and(|cap_end| pos_char >= cap_end) {
                                // Automatic compositions past the bounded
                                // capture horizon were not computed; refuse to
                                // claim a non-retryable WindowRows cutoff here.
                                return Err((false, bounds.end()));
                            }
                            let idx = auto_spans.partition_point(|span| span.end() <= pos_char);
                            if let Some(span) = auto_spans.get(idx)
                                && span.start() <= pos_char
                                && pos_char < span.end()
                            {
                                let span_end = self
                                    .buffer
                                    .layout_char_pos_to_emacs_byte_pos(span.end())
                                    .min(bounds.end());
                                skip_to = skip_to.max(span_end);
                            }
                        }
                        if check_overlays {
                            for overlay in overlays.iter_overlays_in_accessible_emacs_byte_range(
                                EmacsByteRange::new(pos, after),
                                bounds.end(),
                            ) {
                                let Some(end) = overlays.overlay_end_emacs_byte_pos(overlay) else {
                                    continue;
                                };
                                // Empty overlays insert strings but consume no source.
                                if end <= pos
                                    || overlays
                                        .overlay_start_emacs_byte_pos(overlay)
                                        .is_none_or(|begin| begin > pos)
                                {
                                    continue;
                                }
                                if lookups.iter().zip(overlay_lookup_relevant).any(
                                    |(lookup, relevant)| {
                                        relevant
                                            && lookup
                                                .effective_overlay_value(self.buffer, overlay)
                                                .is_some()
                                    },
                                ) {
                                    skip_to = skip_to.max(end.min(bounds.end()));
                                }
                            }
                        }
                        if skip_to > pos {
                            return Err((false, skip_to));
                        }
                        remaining -= 1;
                        if remaining == 0 {
                            return Err((true, after));
                        }
                    }
                    offset += chunk.len();
                    Ok(())
                },
            );
            match result {
                Err((true, end)) => return Some(end.get() as i64),
                Err((false, resume)) => start = resume,
                Ok(()) => return None,
            }
        }
        None
    }

    /// Read a single byte at the given byte position.
    ///
    /// Returns `None` if the position is out of bounds.
    pub fn byte_at(&self, byte_pos: i64) -> Option<u8> {
        self.byte_at_emacs_pos(layout_emacs_byte_pos_from_i64(byte_pos)?)
    }

    /// Typed byte access; character positions cannot enter this boundary.
    pub(crate) fn byte_at_emacs_pos(&self, pos: EmacsBytePos) -> Option<u8> {
        if pos < layout_total_emacs_byte_end_pos(self.buffer) {
            self.buffer.layout_emacs_byte_at_pos(pos)
        } else {
            None
        }
    }

    /// Get the buffer's narrowed beginning (begv) as byte position.
    pub fn begv(&self) -> i64 {
        self.buffer.layout_point_min_emacs_byte_pos().get() as i64
    }

    /// Get the buffer's narrowed end (zv) as byte position.
    pub fn zv(&self) -> i64 {
        self.buffer.layout_point_max_emacs_byte_pos().get() as i64
    }
}

impl<B: LayoutBufferView> crate::scroll_policy::LineText for RustBufferAccess<'_, B> {
    fn charpos_to_bytepos(&self, charpos: i64) -> i64 {
        RustBufferAccess::charpos_to_bytepos(self, charpos)
    }

    fn bytepos_to_charpos(&self, bytepos: i64) -> i64 {
        layout_emacs_byte_pos_from_i64(bytepos).map_or(0, |pos| {
            buffer_emacs_byte_pos_to_charpos(self.buffer, pos) as i64
        })
    }

    fn after_nth_newline(&self, from: i64, to: i64, n: usize) -> (i64, usize) {
        let (Some(from_pos), Some(to_pos)) = (
            layout_emacs_byte_pos_from_i64(from),
            layout_emacs_byte_pos_from_i64(to),
        ) else {
            return (from, 0);
        };
        let (after, crossed) = self
            .buffer
            .layout_nth_newline_emacs_byte(from_pos, to_pos, n);
        (after.get() as i64, crossed)
    }

    fn last_newline_before(&self, from: i64, to: i64) -> Option<i64> {
        let floor = layout_emacs_byte_pos_from_i64(from)?;
        let before = layout_emacs_byte_pos_from_i64(to)?;
        self.buffer
            .layout_prev_newline_emacs_byte(before, floor)
            .map(|newline| newline.get() as i64)
    }
}

/// Soft cap (in emacs bytes) on how far ahead the display `invisible` scan
/// walks the text-property interval tree per redisplay. Beyond this the scan
/// returns a soft boundary and the checkpoint cache re-scans a screenful later;
/// a code buffer with no invisible text no longer walks to buffer-end on every
/// redisplay. Chosen to comfortably span a tall window so most redisplays scan
/// once. Mirrors GNU's `TEXT_PROP_DISTANCE_LIMIT` in `compute_stop_pos`.
const INVISIBLE_SCAN_BYTE_LIMIT: usize = 2048;

/// Whether an overlay's contributions (face, before/after strings) apply in the
/// window currently being laid out — GNU `overlay_matches_window`: an overlay
/// carrying a `window` property contributes in that window only (e.g. hl-line
/// with a non-sticky flag sets it to the selected window, so the same buffer in
/// two windows highlights only the selected one), a missing or non-window `window`
/// property is unrestricted, and `current_window_id == None` (frame chrome / TTY)
/// applies every overlay.
///
/// Delegates to `OverlayList::overlay_applies_to_window`, which the core property
/// resolvers apply themselves. The rule lives THERE, next to the precedence
/// comparator, so a resolver and a hand-written overlay scan cannot disagree about
/// which overlays speak in this window — which is how hl-line's per-window
/// highlight leaked into every window before.
pub(crate) fn overlay_applies_to_window<B: LayoutBufferView + ?Sized>(
    buffer: &B,
    overlay_id: Value,
    current_window_id: Option<u64>,
) -> bool {
    buffer
        .layout_overlays()
        .overlay_applies_to_window(overlay_id, current_window_id)
}

/// Raw overlay presence before window/face filtering; an attribute-free
/// overlay still selects GNU's generic realization path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum OverlayPresence {
    #[default]
    Absent,
    Present,
}

static_assertions::assert_impl_all!(OverlayPresence: Copy, Send, Sync);
const _: () = assert!(std::mem::size_of::<OverlayPresence>() == 1);

/// The overlay-`face` portion of GNU `face_at_buffer_position`: overlay `face`
/// values at `bytepos` in ascending `sort_overlays` precedence (merge in order —
/// higher precedence wins by being applied last), windowed overlays filtered to
/// `window_id`.
///
/// Both the precedence order and the `window` filter delegate to
/// `OverlayList` (`sort_overlay_ids_by_priority_desc` and
/// `overlay_applies_to_window`), the same policy owners used by the
/// single-winner resolvers (`display`, `invisible`, `mouse-face`).  This keeps
/// ordering and the window rule from drifting apart — which is exactly how
/// hl-line's per-window highlight once leaked into every window.
///
/// This is the single implementation of the face scan. Every face-resolution path
/// — the per-glyph buffer face (`BufferTextSourceCursor::face_at`) and the
/// resolved-face/row-fill path (`FaceResolver::face_at_pos`) — calls it, so the
/// `font-lock-face` fallback boundary stays consistent too.
pub(crate) struct OverlayFacesAtPosition {
    /// Overlay `face` values to merge, in ascending priority.
    pub(crate) faces: Vec<Value>,
    /// GNU tests raw presence before filtering overlays by window or face.
    presence: OverlayPresence,
}

impl OverlayFacesAtPosition {
    pub(crate) fn into_sources(self, text_property: Option<Value>) -> OrderedFaceSources {
        let mut sources = OrderedFaceSources::from_text_and_overlays(text_property, self.faces);
        sources.overlay_presence = self.presence;
        sources
    }

    #[inline]
    pub(crate) fn is_absent(&self) -> bool {
        self.presence == OverlayPresence::Absent
    }

    #[cfg(test)]
    pub(crate) fn has_overlay(&self) -> bool {
        self.presence == OverlayPresence::Present
    }
}

/// Whether a pre-fetched [`LineOverlay`] can possibly contribute a `face`
/// property (directly, via configured aliases, or via `category`).
///
/// Populated once per overlay by `ViewportOverlayCache`'s plist classification
/// so `overlay_faces_at_from_line_overlays` can skip metadata-only overlays
/// (e.g. `magit-hunk`, `smerge--refine-*`) while still preserving GNU raw
/// [`OverlayPresence::Present`] semantics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineOverlayFaceHint {
    Unknown,
    NoFace,
    MayAffectFace,
}

impl LineOverlayFaceHint {
    #[inline]
    pub(crate) const fn may_affect_face(self) -> bool {
        match self {
            Self::NoFace => false,
            Self::Unknown | Self::MayAffectFace => true,
        }
    }
}

/// A pre-fetched overlay together with its byte span inside a candidate row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LineOverlay {
    overlay: Value,
    range: EmacsByteRange,
    face_hint: LineOverlayFaceHint,
}

impl LineOverlay {
    #[inline]
    pub(crate) const fn new(overlay: Value, range: EmacsByteRange) -> Self {
        Self {
            overlay,
            range,
            face_hint: LineOverlayFaceHint::Unknown,
        }
    }

    #[inline]
    pub(crate) const fn with_face_hint(mut self, face_hint: LineOverlayFaceHint) -> Self {
        self.face_hint = face_hint;
        self
    }

    #[inline]
    pub(crate) const fn face_hint(self) -> LineOverlayFaceHint {
        self.face_hint
    }

    #[inline]
    pub(crate) const fn overlay(self) -> Value {
        self.overlay
    }

    #[inline]
    pub(crate) const fn range(self) -> EmacsByteRange {
        self.range
    }

    #[inline]
    pub(crate) const fn contains(self, pos: EmacsBytePos) -> bool {
        pos.get() >= self.range.start().get() && pos.get() < self.range.end().get()
    }

    #[inline]
    pub(crate) const fn endpoints(self) -> [EmacsBytePos; 2] {
        [self.range.start(), self.range.end()]
    }
}

/// Result of querying a [`LineOverlayWindow`] for the next overlay face-check
/// boundary strictly after `pos`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LineOverlayBoundary {
    /// Exact nearest overlay start/end boundary in `(pos, window.end_byte]`.
    Exact(EmacsBytePos),
    /// No overlay starts or ends in `(pos, window.end_byte]` and `pos < end_byte`,
    /// so `window.end_byte` is a sound next-check bound without re-walking the
    /// full buffer overlay B+ tree.
    WindowEnd(EmacsBytePos),
    /// `pos >= window.end_byte`: caller must consult the full overlay B+ tree.
    AtOrPastWindowEnd,
}

/// Borrowed view of all overlays intersecting a row's byte coverage
/// `[row_start, end_byte]`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LineOverlayWindow<'a> {
    overlays: &'a [LineOverlay],
    end_byte: EmacsBytePos,
}

impl<'a> LineOverlayWindow<'a> {
    #[inline]
    pub(crate) const fn new(overlays: &'a [LineOverlay], end_byte: EmacsBytePos) -> Self {
        Self { overlays, end_byte }
    }

    #[inline]
    pub(crate) const fn overlays(self) -> &'a [LineOverlay] {
        self.overlays
    }

    /// Nearest overlay start/end boundary strictly after `pos` and at or
    /// before `self.end_byte`, or `None` when no boundary falls in that span.
    #[inline]
    pub(crate) fn next_boundary_after(self, pos: EmacsBytePos) -> Option<EmacsBytePos> {
        self.overlays
            .iter()
            .flat_map(|entry| entry.endpoints())
            .filter(|&boundary| boundary > pos && boundary <= self.end_byte)
            .min()
    }

    /// Sound next-check overlay boundary strictly after `pos` using only the
    /// pre-fetched window whenever `pos < self.end_byte`.
    #[inline]
    pub(crate) fn next_check_boundary_after(self, pos: EmacsBytePos) -> LineOverlayBoundary {
        if let Some(boundary) = self.next_boundary_after(pos) {
            LineOverlayBoundary::Exact(boundary)
        } else if pos < self.end_byte {
            LineOverlayBoundary::WindowEnd(self.end_byte)
        } else {
            LineOverlayBoundary::AtOrPastWindowEnd
        }
    }
}

/// Where [`FaceResolver::face_at_pos_impl`] reads overlays and overlay
/// boundaries from.
#[derive(Clone, Copy, Debug)]
pub(crate) enum FaceOverlaySource<'a> {
    /// Query the buffer's overlay interval/endpoint B+ trees directly.
    BufferTree,
    /// Reuse overlays pre-fetched for the enclosing routed row or viewport.
    PreFetched(LineOverlayWindow<'a>),
}

struct PositionFaceInputs {
    face_prop: Option<Value>,
    overlays: OverlayFacesAtPosition,
    preferred_charset: Option<neovm_core::emacs_core::SymId>,
    next_check: usize,
}

/// Compact inline key for overlay presence and ascending overlay face
/// `Value::bits()` without heap allocation for the common 0/1/2 cases.
///
/// Combines `OverlayPresence` and overlay faces into one enum so the impossible
/// state "no overlay present, yet overlay faces exist" is unrepresentable.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum WalkOverlayFaceKey {
    Absent,
    PresentNoFaces,
    One(usize),
    Two(usize, usize),
    Many(Box<[usize]>),
}

impl WalkOverlayFaceKey {
    #[inline]
    fn from_overlays(overlays: &OverlayFacesAtPosition) -> Self {
        match overlays.faces.as_slice() {
            [] => match overlays.presence {
                OverlayPresence::Absent => Self::Absent,
                OverlayPresence::Present => Self::PresentNoFaces,
            },
            [a] => Self::One(a.bits()),
            [a, b] => Self::Two(a.bits(), b.bits()),
            many => Self::Many(many.iter().map(|v| v.bits()).collect()),
        }
    }
}

/// Identity of one logical buffer-position face combination during an
/// immutable layout walk (`LayoutBufferSnapshot` guarantees `face-remapping-alist`,
/// `char-property-alias-alist`, `default-text-properties`, and `FaceEpoch` are
/// constant across the walk).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct WalkFaceSourceKey {
    text_face_bits: Option<usize>,
    overlays: WalkOverlayFaceKey,
    preferred_charset: Option<neovm_core::emacs_core::intern::SymId>,
}

impl WalkFaceSourceKey {
    #[inline]
    fn from_parts(
        text_face: Option<Value>,
        overlays: &OverlayFacesAtPosition,
        preferred_charset: Option<neovm_core::emacs_core::intern::SymId>,
    ) -> Self {
        Self {
            text_face_bits: text_face.filter(|v| !v.is_nil()).map(|v| v.bits()),
            overlays: WalkOverlayFaceKey::from_overlays(overlays),
            preferred_charset,
        }
    }
}

/// Token binding a [`WalkFaceSourceKey`] to the face-change epoch under which
/// it was resolved, so [`WalkFaceResolutionCache::record_committed`] refuses
/// to seed entries across an epoch bump or pending TTY hook flow.
#[derive(Clone, Debug)]
pub(crate) struct WalkFaceCacheTicket {
    epoch: u64,
    key: WalkFaceSourceKey,
}

/// Outcome of querying [`WalkFaceResolutionCache::resolve_at_pos`].
pub(crate) enum WalkFaceResolutionLookup<'a, M> {
    /// Exact `(text_face, overlay_faces, preferred_charset)` already resolved,
    /// realized, bound, and measured earlier in this walk under the same epoch.
    Cached(&'a M),
    /// First time this combination is encountered in this walk (or caching is
    /// disabled because no valid epoch is active).
    Fresh {
        ticket: Option<WalkFaceCacheTicket>,
        resolved: ResolvedFace,
    },
}

/// Position-level face resolution outcome together with the next character
/// position where text properties or overlays may change the face.
pub(crate) struct WalkFacePosResolution<'a, M> {
    pub(crate) lookup: WalkFaceResolutionLookup<'a, M>,
    pub(crate) next_check: usize,
}

/// Walk-scoped face-resolution cache capturing per-buffer invariants once
/// (`face` and `charset` property lookups, `face-remapping-alist`, default face)
/// and memoizing committed measured faces by [`WalkFaceSourceKey`].
pub(crate) struct WalkFaceResolutionCache<M> {
    remapping: BufferFaceRemapping,
    base_default: ResolvedFace,
    face_lookup: LayoutCharPropertyLookup,
    charset_lookup: LayoutCharPropertyLookup,
    cached_epoch: Option<u64>,
    measured_cache: rustc_hash::FxHashMap<WalkFaceSourceKey, M>,
}

impl<M> WalkFaceResolutionCache<M> {
    pub(crate) fn capture<B: LayoutBufferView>(buffer: &B, face_resolver: &FaceResolver) -> Self {
        let remapping = BufferFaceRemapping::capture(buffer);
        let base_default = face_resolver.resolve_remapped_default_face(remapping);
        let face_lookup =
            LayoutCharPropertyLookup::new(buffer, Value::symbol(OVERLAY_FACE_PROPERTY));
        let charset_lookup = LayoutCharPropertyLookup::new(buffer, Value::symbol(CHARSET_PROPERTY));
        Self {
            remapping,
            base_default,
            face_lookup,
            charset_lookup,
            cached_epoch: None,
            measured_cache: rustc_hash::FxHashMap::default(),
        }
    }

    #[inline]
    fn sync_epoch(&mut self, cache_epoch: Option<u64>) {
        if self.cached_epoch != cache_epoch {
            self.measured_cache.clear();
            self.cached_epoch = cache_epoch;
        }
    }

    pub(crate) fn resolve_at_pos<B: LayoutBufferView>(
        &mut self,
        face_resolver: &FaceResolver,
        buffer: &B,
        charpos: CharPos0,
        overlay_source: FaceOverlaySource<'_>,
        cache_epoch: Option<u64>,
    ) -> WalkFacePosResolution<'_, M> {
        self.sync_epoch(cache_epoch);
        let inputs = face_resolver.resolve_face_inputs_at_pos(
            buffer,
            charpos,
            &self.face_lookup,
            &self.charset_lookup,
            overlay_source,
        );
        let next_check = inputs.next_check;
        let key = if cache_epoch.is_some() {
            Some(WalkFaceSourceKey::from_parts(
                inputs.face_prop,
                &inputs.overlays,
                inputs.preferred_charset,
            ))
        } else {
            None
        };
        if let Some(ref key) = key
            && let Some(cached) = self.measured_cache.get(key)
        {
            return WalkFacePosResolution {
                lookup: WalkFaceResolutionLookup::Cached(cached),
                next_check,
            };
        }

        let sources = inputs.overlays.into_sources(inputs.face_prop);
        let mut resolved = face_resolver
            .resolve_remapped_face_sources_over(self.remapping, &self.base_default, &sources)
            .unwrap_or_else(|| self.base_default.clone());
        resolved.preferred_charset = inputs.preferred_charset;
        let ticket = cache_epoch
            .zip(key)
            .map(|(epoch, key)| WalkFaceCacheTicket { epoch, key });
        WalkFacePosResolution {
            lookup: WalkFaceResolutionLookup::Fresh { ticket, resolved },
            next_check,
        }
    }

    pub(crate) fn record_committed(
        &mut self,
        ticket: WalkFaceCacheTicket,
        measured: M,
        current_epoch: Option<u64>,
    ) {
        if current_epoch == Some(ticket.epoch) {
            self.sync_epoch(current_epoch);
            self.measured_cache.insert(ticket.key, measured);
        } else {
            self.sync_epoch(current_epoch);
        }
    }
}

/// One effective GNU character-property lookup prepared for an immutable layout
/// buffer walk.
///
/// Per-key whole-buffer presence captured once for an immutable layout view so
/// per-run property resolution never probes absent `category` or alias keys
/// (nor re-runs table-level absence checks for keys already proven present).
#[derive(Clone, Copy, Debug)]
struct TextPropKeyPresence {
    canonical: bool,
    category: bool,
    /// Bit `i` is set when alias `i` (`i < 64`) may exist in the buffer's
    /// text-property table.
    alias_bits: u64,
    /// Set when any alias at index `>= 64` may exist.
    overflow_aliases: bool,
}

impl TextPropKeyPresence {
    fn capture<B: LayoutBufferView + ?Sized>(
        buffer: &B,
        canonical: Value,
        category: Value,
        aliases: &[Value],
    ) -> Self {
        let canonical_present = buffer.layout_text_prop_present_anywhere(canonical);
        let category_present = buffer.layout_text_prop_present_anywhere(category);
        let mut alias_bits = 0u64;
        let mut overflow_aliases = false;
        for (idx, &alias) in aliases.iter().enumerate() {
            if buffer.layout_text_prop_present_anywhere(alias) {
                if idx < 64 {
                    alias_bits |= 1u64 << idx;
                } else {
                    overflow_aliases = true;
                }
            }
        }
        Self {
            canonical: canonical_present,
            category: category_present,
            alias_bits,
            overflow_aliases,
        }
    }

    #[inline]
    fn any_present(self) -> bool {
        self.canonical || self.category || self.alias_bits != 0 || self.overflow_aliases
    }

    #[inline]
    fn any_alias_present(self) -> bool {
        self.alias_bits != 0 || self.overflow_aliases
    }

    #[inline]
    fn alias_may_exist(self, index: usize) -> bool {
        if index < 64 {
            (self.alias_bits & (1u64 << index)) != 0
        } else {
            self.overflow_aliases
        }
    }
}

/// Captures `char-property-alias-alist`, `default-text-properties`, and
/// buffer-wide text/overlay property presence once at construction; callers
/// must not mutate text properties or overlays on the backing buffer while the
/// lookup is alive. Each query then delegates direct/category/alias/default
/// precedence to neovm-core's shared `resolve_effective_char_property', so
/// redisplay and Lisp primitives cannot quietly implement different rules.
#[derive(Clone, Debug)]
pub(crate) struct LayoutCharPropertyLookup {
    lookup_order: PropertyKeyOrder,
    default: Option<Value>,
    text_prop_presence: TextPropKeyPresence,
    overlays_may_carry: bool,
}

impl LayoutCharPropertyLookup {
    pub(crate) fn new<B: LayoutBufferView + ?Sized>(buffer: &B, property: Value) -> Self {
        let lookup_order = PropertyKeyOrder::capture(buffer, property);
        let default = buffer
            .layout_buffer_local_value(LayoutVar::DefaultTextProperties)
            .filter(|value| value.is_cons())
            .and_then(|defaults| plist_get(defaults, &property));
        let (canonical, aliases) = lookup_order.canonical_and_aliases();
        let category = Value::symbol(&OVERLAY_CATEGORY_PROPERTY);
        let text_prop_presence = TextPropKeyPresence::capture(buffer, canonical, category, aliases);
        let overlays = buffer.layout_overlays();
        let overlays_may_carry = !overlays.is_empty()
            && (overlays.may_contain_property(category)
                || lookup_order
                    .ordered()
                    .any(|key| overlays.may_contain_property(key)));
        Self {
            lookup_order,
            default,
            text_prop_presence,
            overlays_may_carry,
        }
    }

    #[inline]
    pub(crate) fn default_value(&self) -> Option<Value> {
        self.default
    }

    #[inline]
    pub(crate) fn has_aliases(&self) -> bool {
        !self.lookup_order.canonical_and_aliases().1.is_empty()
    }

    /// True when the buffer's text properties captured at construction can
    /// possibly supply a value for this lookup (directly, through `category`,
    /// or via configured aliases).
    #[inline]
    pub(crate) fn text_props_may_carry(&self) -> bool {
        self.text_prop_presence.any_present()
    }

    #[inline]
    pub(crate) fn has_default(&self) -> bool {
        self.default.is_some()
    }

    pub(crate) fn text_value_at<B: LayoutBufferView + ?Sized>(
        &self,
        buffer: &B,
        bytepos: EmacsBytePos,
    ) -> Option<Value> {
        if !self.text_props_may_carry() {
            return self.default;
        }
        let char_pos = buffer.layout_emacs_byte_pos_to_char_pos(bytepos);
        self.text_value_at_char_pos(buffer, char_pos)
    }

    pub(crate) fn text_value_at_char_pos<B: LayoutBufferView + ?Sized>(
        &self,
        buffer: &B,
        char_pos: CharPos0,
    ) -> Option<Value> {
        let presence = self.text_prop_presence;
        if !presence.any_present() {
            return self.default;
        }
        let (canonical, aliases) = self.lookup_order.canonical_and_aliases();
        let value = if presence.canonical {
            buffer.layout_text_prop_at_char_pos_known_possible(char_pos, canonical)
        } else {
            None
        };
        if value.is_some() {
            return value;
        }
        if !presence.category && !presence.any_alias_present() {
            return self.default;
        }
        let category = if presence.category {
            buffer.layout_text_prop_at_char_pos_known_possible(
                char_pos,
                Value::symbol(&OVERLAY_CATEGORY_PROPERTY),
            )
        } else {
            None
        };
        resolve_effective_char_property(
            DirectCharProperties { value, category },
            |cat, property| buffer.layout_category_symbol_property(cat, property),
            canonical,
            aliases
                .iter()
                .enumerate()
                .filter(|&(idx, _)| presence.alias_may_exist(idx))
                .map(|(_, &alias)| alias),
            |property| buffer.layout_text_prop_at_char_pos_known_possible(char_pos, property),
            self.default,
        )
    }

    /// Maximal text range over which this lookup resolves to the same effective
    /// value. Direct values can skip shadowed category/alias changes; fallback
    /// runs resolve each plist boundary, including absent versus explicit nil.
    pub(crate) fn effective_text_extent_at<B: LayoutBufferView + ?Sized>(
        &self,
        buffer: &B,
        bytepos: EmacsBytePos,
        bounds: EmacsByteRange,
    ) -> Option<EmacsByteRange> {
        if bounds.is_empty() || bytepos < bounds.start() || bytepos >= bounds.end() {
            return None;
        }
        let target = self
            .text_value_at(buffer, bytepos)
            .filter(|value| !value.is_nil())?;
        let canonical = self.lookup_order.canonical_and_aliases().0;
        // Every key that can supply the effective value. The presence-aware
        // query is required: an explicit nil suppresses a lower-priority alias,
        // category or default, while an absent key lets it through, and both
        // read as nil to a value-only boundary query.
        let category = Value::symbol(&OVERLAY_CATEGORY_PROPERTY);
        let mut watched: Vec<Value> = self.lookup_order.ordered().collect();
        if !watched
            .iter()
            .any(|property| property.bits() == category.bits())
        {
            watched.push(category);
        }
        // When the canonical key and every alias are absent from the whole
        // view, only `category` can change the effective value. Walk the
        // syntax/category runs instead of every plist boundary, so a default
        // value spanning a long history with a few category-bearing spans
        // neither reads unrelated plists nor exhausts the dependency budget.
        if self
            .lookup_order
            .ordered()
            .all(|key| !buffer.layout_text_prop_present_anywhere(key))
        {
            return self.effective_extent_from_syntax_runs(buffer, bytepos, bounds, &target);
        }
        // With no watched key present anywhere, only the view-constant
        // default can supply the (non-nil) target.
        if !watched
            .iter()
            .any(|key| buffer.layout_text_prop_present_anywhere(*key))
        {
            return Some(EmacsByteRange::new(bounds.start(), bounds.end()));
        }
        let has_direct_value = |cursor| {
            buffer
                .layout_text_prop_at_emacs_byte_pos(cursor, canonical)
                .is_some_and(|value| !value.is_nil())
        };
        let previous_change = |cursor| {
            // A direct canonical value wins over category and every alias.
            // Those keys cannot change the effective value until this direct
            // run ends. Searching their (often distant) boundaries would scan
            // an entire history for each short mouse-face button.
            if has_direct_value(cursor) {
                return buffer.layout_previous_single_text_prop_change_before_emacs_byte_pos(
                    cursor, canonical,
                );
            }
            buffer.layout_previous_watched_text_prop_state_change_before_emacs_byte_pos(
                cursor, &watched,
            )
        };
        let next_change = |cursor| {
            if has_direct_value(cursor) {
                return buffer
                    .layout_next_single_text_prop_change_after_emacs_byte_pos(cursor, canonical);
            }
            buffer.layout_next_watched_text_prop_state_change_after_emacs_byte_pos(cursor, &watched)
        };

        let mut start = bytepos;
        while start > bounds.start() {
            let start_char = buffer.layout_emacs_byte_pos_to_char_pos(start);
            let previous_char = CharPos0::new(start_char.get().saturating_sub(1));
            let probe = buffer.layout_char_pos_to_emacs_byte_pos(previous_char);
            if self
                .text_value_at(buffer, probe)
                .is_none_or(|value| !eq_value(&value, &target))
            {
                break;
            }
            // Resolve just BEFORE the boundary. If an alias/category supplies
            // the same value across a direct-property transition, looking at
            // the boundary again would rediscover it without making progress.
            let next_start = previous_change(probe)
                .unwrap_or(bounds.start())
                .max(bounds.start());
            debug_assert!(
                next_start < start,
                "extent walk must move backward: {next_start:?} >= {start:?}"
            );
            start = next_start;
        }

        let mut end = bounds.end();
        let mut cursor = bytepos;
        while let Some(boundary) = next_change(cursor) {
            if boundary >= bounds.end() {
                break;
            }
            if self
                .text_value_at(buffer, boundary)
                .is_none_or(|value| !eq_value(&value, &target))
            {
                end = boundary;
                break;
            }
            cursor = boundary;
        }

        Some(EmacsByteRange::new(start, end))
    }

    /// Extent for the case where only `category` can vary: the canonical
    /// property and every alias are provably absent from the whole view.
    ///
    /// Both directions walk out from the queried position over
    /// syntax/category-constant runs. `syntax_prop_free_run_end_char_pos` and
    /// its backward companion jump prop-free gaps through the syntax-range
    /// index, so a query near the end of a long history does not touch every
    /// unrelated plist, and a long default run stays O(number of category
    /// spans), not O(buffer length).
    fn effective_extent_from_syntax_runs<B: LayoutBufferView + ?Sized>(
        &self,
        buffer: &B,
        bytepos: EmacsBytePos,
        bounds: EmacsByteRange,
        target: &Value,
    ) -> Option<EmacsByteRange> {
        let end_char = buffer.layout_emacs_byte_pos_to_char_pos(bounds.end());
        let mut cursor = buffer.layout_emacs_byte_pos_to_char_pos(bytepos);
        let end = loop {
            let run_end = buffer
                .layout_syntax_prop_free_run_end_char_pos(cursor, end_char)
                .max(CharPos0::new(cursor.get().saturating_add(1)));
            let run_end_byte = buffer.layout_char_pos_to_emacs_byte_pos(run_end);
            if run_end >= end_char {
                break bounds.end();
            }
            if self
                .text_value_at(buffer, run_end_byte)
                .is_some_and(|value| eq_value(&value, target))
            {
                cursor = run_end;
            } else {
                break run_end_byte;
            }
        };

        let mut start = bytepos;
        while start > bounds.start() {
            let start_char = buffer.layout_emacs_byte_pos_to_char_pos(start);
            let probe_char = CharPos0::new(start_char.get().saturating_sub(1));
            let probe = buffer.layout_char_pos_to_emacs_byte_pos(probe_char);
            if self
                .text_value_at(buffer, probe)
                .is_none_or(|value| !eq_value(&value, target))
            {
                break;
            }
            let run_start = buffer.layout_previous_syntax_prop_state_run_start_char_pos(probe_char);
            let next_start = buffer
                .layout_char_pos_to_emacs_byte_pos(run_start)
                .max(bounds.start());
            debug_assert!(
                next_start < start,
                "syntax-run walk must move backward: {next_start:?} >= {start:?}"
            );
            if next_start >= start {
                break;
            }
            start = next_start;
        }

        Some(EmacsByteRange::new(start, end))
    }

    pub(crate) fn effective_overlay_value<B: LayoutBufferView + ?Sized>(
        &self,
        buffer: &B,
        overlay: Value,
    ) -> Option<Value> {
        let (canonical, aliases) = self.lookup_order.canonical_and_aliases();
        let overlays = buffer.layout_overlays();
        resolve_effective_char_property(
            DirectCharProperties::from_getter(
                |property| overlays.overlay_get_named(overlay, property),
                canonical,
            ),
            |category, property| buffer.layout_category_symbol_property(category, property),
            canonical,
            aliases.iter().copied(),
            |property| overlays.overlay_get_named(overlay, property),
            None,
        )
        .filter(|value| !value.is_nil())
    }

    /// Build a conservative endpoint-tree signature from every direct key that
    /// can supply this effective property. `category` is included because its
    /// symbol plist may provide the canonical value; configured aliases remain
    /// ordinary keys and require no index-specific policy.
    pub(crate) fn overlay_endpoint_filter(&self) -> OverlayPropertyFilter {
        OverlayPropertyFilter::for_properties(
            self.lookup_order
                .ordered()
                .chain(std::iter::once(Value::symbol(&OVERLAY_CATEGORY_PROPERTY))),
        )
    }

    /// Resolve overlay presence at one position without starting an extent
    /// sweep.  The returned proof owns this exact lookup's resolver and is
    /// bound to the originating overlay list.
    pub(crate) fn overlay_at_point<'a, B: LayoutBufferView + ?Sized>(
        &'a self,
        buffer: &'a B,
        bytepos: EmacsBytePos,
        current_window_id: Option<u64>,
    ) -> OverlayPropertyAtPoint<'a, impl FnMut(Value) -> Option<Value> + 'a> {
        let overlays = buffer.layout_overlays();
        overlays.resolve_overlay_property_at_emacs_byte_pos(
            bytepos,
            current_window_id,
            move |overlay| self.effective_overlay_value(buffer, overlay),
        )
    }

    pub(crate) fn overlay_or_text_value_at<B: LayoutBufferView + ?Sized>(
        &self,
        buffer: &B,
        bytepos: EmacsBytePos,
        current_window_id: Option<u64>,
    ) -> Option<Value> {
        self.overlay_or_text_source_at(buffer, bytepos, current_window_id)
            .map(|source| source.value)
    }

    /// Record a query at `pos` for range-view underflow detection, then report
    /// whether any overlay in `overlays` can possibly supply a value for this
    /// property (directly, through an alias, or via `category` indirection).
    #[inline]
    pub(crate) fn overlays_may_carry_property_at(
        &self,
        overlays: LayoutOverlays<'_>,
        pos: EmacsBytePos,
    ) -> bool {
        overlays.note_query_at_emacs_byte_pos(pos);
        self.overlays_may_carry
    }

    /// O(1) conservative check whether this property (direct, alias, category,
    /// or `default-text-properties`) can possibly be non-nil at `bytepos`.
    #[inline]
    pub(crate) fn may_exist_at<B: LayoutBufferView + ?Sized>(
        &self,
        buffer: &B,
        bytepos: EmacsBytePos,
    ) -> bool {
        self.default.is_some()
            || self.text_props_may_carry()
            || self.overlays_may_carry_property_at(buffer.layout_overlays(), bytepos)
    }

    /// The winning value AND where it came from.
    ///
    /// Which overlay won is not bookkeeping: GNU's `display` handling bounds an
    /// OVERLAY-sourced property by that overlay's end rather than by the next
    /// property change (xdisp.c:6337-6363), so a consumer that only sees the
    /// value cannot compute the covered range correctly.
    pub(crate) fn overlay_or_text_source_at<B: LayoutBufferView + ?Sized>(
        &self,
        buffer: &B,
        bytepos: EmacsBytePos,
        current_window_id: Option<u64>,
    ) -> Option<CharPropertySource> {
        if !self.overlays_may_carry_property_at(buffer.layout_overlays(), bytepos) {
            return self
                .text_value_at(buffer, bytepos)
                .map(|value| CharPropertySource {
                    value,
                    overlay: None,
                });
        }
        match self.overlay_at_point(buffer, bytepos, current_window_id) {
            OverlayPropertyAtPoint::Present(resolution) => Some(CharPropertySource {
                value: resolution.value(),
                overlay: Some(resolution.overlay()),
            }),
            OverlayPropertyAtPoint::Vacant(_) => {
                self.text_value_at(buffer, bytepos)
                    .map(|value| CharPropertySource {
                        value,
                        overlay: None,
                    })
            }
        }
    }

    /// Collect overlay `face` values at `bytepos` in ascending `sort_overlays`
    /// precedence with a single overlay interval lookup, filtering window and
    /// property applicability before priority sorting.
    pub(crate) fn overlay_faces_at<B: LayoutBufferView + ?Sized>(
        &self,
        buffer: &B,
        bytepos: EmacsBytePos,
        current_window_id: Option<u64>,
    ) -> OverlayFacesAtPosition {
        let overlays = buffer.layout_overlays();
        overlays.note_query_at_emacs_byte_pos(bytepos);
        if overlays.is_empty() {
            return OverlayFacesAtPosition {
                faces: Vec::new(),
                presence: OverlayPresence::Absent,
            };
        }
        let overlay_ids = overlays.overlays_at_emacs_byte_pos(bytepos);
        self.overlay_faces_from_ids(
            buffer,
            overlays,
            overlay_ids.into_iter(),
            bytepos,
            current_window_id,
        )
    }

    /// Same semantics as [`Self::overlay_faces_at`], reusing a pre-fetched
    /// [`LineOverlay`] slice covering the enclosing line so routed rows never
    /// re-walk the overlay B+ tree per segment.
    pub(crate) fn overlay_faces_at_from_line_overlays<B: LayoutBufferView + ?Sized>(
        &self,
        buffer: &B,
        bytepos: EmacsBytePos,
        current_window_id: Option<u64>,
        line_overlays: &[LineOverlay],
    ) -> OverlayFacesAtPosition {
        let overlays = buffer.layout_overlays();
        overlays.note_query_at_emacs_byte_pos(bytepos);
        if line_overlays.is_empty() || overlays.is_empty() {
            return OverlayFacesAtPosition {
                faces: Vec::new(),
                presence: OverlayPresence::Absent,
            };
        }
        enum LineOverlayCoverage {
            Absent,
            PresentNoFace,
            PresentWithCandidates,
        }
        let mut coverage = LineOverlayCoverage::Absent;
        for entry in line_overlays {
            if entry.contains(bytepos) {
                if entry.face_hint().may_affect_face() {
                    coverage = LineOverlayCoverage::PresentWithCandidates;
                    break;
                }
                coverage = LineOverlayCoverage::PresentNoFace;
            }
        }
        match coverage {
            LineOverlayCoverage::Absent => {
                return OverlayFacesAtPosition {
                    faces: Vec::new(),
                    presence: OverlayPresence::Absent,
                };
            }
            LineOverlayCoverage::PresentNoFace => {
                return OverlayFacesAtPosition {
                    faces: Vec::new(),
                    presence: OverlayPresence::Present,
                };
            }
            LineOverlayCoverage::PresentWithCandidates => {}
        }
        if !self.overlays_may_carry_property_at(overlays, bytepos) {
            return OverlayFacesAtPosition {
                faces: Vec::new(),
                presence: OverlayPresence::Present,
            };
        }
        let face_candidates = line_overlays.iter().filter_map(|entry| {
            (entry.contains(bytepos) && entry.face_hint().may_affect_face())
                .then_some(entry.overlay())
        });
        self.overlay_faces_from_ids(
            buffer,
            overlays,
            face_candidates,
            bytepos,
            current_window_id,
        )
    }

    fn overlay_faces_from_ids<B: LayoutBufferView + ?Sized>(
        &self,
        buffer: &B,
        overlays: LayoutOverlays<'_>,
        mut overlay_ids: impl Iterator<Item = Value>,
        bytepos: EmacsBytePos,
        current_window_id: Option<u64>,
    ) -> OverlayFacesAtPosition {
        let Some(first_overlay) = overlay_ids.next() else {
            return OverlayFacesAtPosition {
                faces: Vec::new(),
                presence: OverlayPresence::Absent,
            };
        };
        let presence = OverlayPresence::Present;
        if !self.overlays_may_carry_property_at(overlays, bytepos) {
            return OverlayFacesAtPosition {
                faces: Vec::new(),
                presence,
            };
        }
        let (canonical, aliases) = self.lookup_order.canonical_and_aliases();
        let mut first_match: Option<(Value, Value)> = None;
        let mut multi_matches: Vec<(Value, Value)> = Vec::new();
        for overlay in std::iter::once(first_overlay).chain(overlay_ids) {
            if !overlays.overlay_applies_to_window(overlay, current_window_id) {
                continue;
            }
            if let Some(face) = resolve_effective_char_property(
                DirectCharProperties::from_getter(
                    |property| overlays.overlay_get_named(overlay, property),
                    canonical,
                ),
                |category, property| buffer.layout_category_symbol_property(category, property),
                canonical,
                aliases.iter().copied(),
                |property| overlays.overlay_get_named(overlay, property),
                None,
            )
            .filter(|value| !value.is_nil())
            {
                if multi_matches.is_empty() {
                    if let Some(first) = first_match.take() {
                        multi_matches.push(first);
                        multi_matches.push((overlay, face));
                    } else {
                        first_match = Some((overlay, face));
                    }
                } else {
                    multi_matches.push((overlay, face));
                }
            }
        }
        let faces = if !multi_matches.is_empty() {
            // GNU's `sort_overlays' reads `priority' through `Foverlay_get', so
            // an overlay carrying only a `category' is ordered by that symbol's
            // `priority'.
            let mut matching_ids: Vec<Value> =
                multi_matches.iter().map(|&(overlay, _)| overlay).collect();
            let face_by_overlay: rustc_hash::FxHashMap<usize, Value> = multi_matches
                .into_iter()
                .map(|(overlay, face)| (overlay.bits(), face))
                .collect();
            let priority_property = Value::symbol(OVERLAY_PRIORITY_PROPERTY);
            let category_property = Value::symbol(OVERLAY_CATEGORY_PROPERTY);
            let priority_of = |overlay: Value| -> Option<Value> {
                if let Some(own) = overlays.overlay_get_named(overlay, priority_property) {
                    return Some(own);
                }
                let category = overlays.overlay_get_named(overlay, category_property)?;
                buffer.layout_category_symbol_property(category, priority_property)
            };
            overlays.sort_overlay_ids_by_priority_desc_with(&mut matching_ids, &priority_of);
            matching_ids.reverse();
            matching_ids
                .into_iter()
                .filter_map(|overlay| face_by_overlay.get(&overlay.bits()).copied())
                .collect()
        } else if let Some((_, face)) = first_match {
            vec![face]
        } else {
            Vec::new()
        };
        OverlayFacesAtPosition { faces, presence }
    }
}

/// A resolved char-property value together with the overlay that supplied it,
/// or `None` for a text property.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CharPropertySource {
    pub(crate) value: Value,
    pub(crate) overlay: Option<Value>,
}

#[cfg(test)]
pub(crate) fn overlay_faces_at<B: LayoutBufferView + ?Sized>(
    buffer: &B,
    bytepos: EmacsBytePos,
    current_window_id: Option<u64>,
) -> OverlayFacesAtPosition {
    // `face` is GNU's one MERGE policy: overlay faces stack over the
    // text-property face in ascending `sort_overlays` precedence. Ordering and
    // the `window`-property filter delegate to OverlayList's shared comparator
    // and applicability rule, so this path cannot drift from the single-winner
    // resolvers.
    LayoutCharPropertyLookup::new(buffer, Value::symbol(&OVERLAY_FACE_PROPERTY)).overlay_faces_at(
        buffer,
        bytepos,
        current_window_id,
    )
}

/// Text property and overlay accessor for the layout engine.
///
/// Wraps a reference to a neovm-core `Buffer` and provides query methods
/// for invisible text, display properties, overlay strings, and other
/// text property-based features.
pub(crate) struct RustTextPropAccess<'a, B: LayoutBufferView + ?Sized> {
    buffer: &'a B,
    window_id: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct OverlayDisplayString {
    pub(crate) string: Value,
    pub(crate) overlay_id: Value,
    /// The overlay's buffer start, carried with the display string because an
    /// integer `cursor` text property defines its coverage from this position
    /// even when an after-string is rendered at the overlay's end.
    pub(crate) overlay_start_charpos: CharPos0,
    /// True for an after-string, false for a before-string. Drives GNU's
    /// `compare_overlay_entries` interleaving order.
    pub(crate) after_string_p: bool,
    /// The overlay's `priority` plist value, captured at collection time so the
    /// comparator does not re-read the plist.
    pub(crate) priority: i64,
}

impl OverlayDisplayString {
    #[cfg(test)]
    pub(crate) fn bytes(&self) -> Option<&[u8]> {
        self.string.as_lisp_string().map(|string| string.as_bytes())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InvisiblePropertyOrigin {
    TextProperty,
    Overlay,
}

/// The resolved visibility at one buffer position.
///
/// Making visibility a sum type rules out contradictory states such as
/// "visible with ellipsis" and retains the property origin needed by GNU's
/// boundary-overlay-string rule in `handle_invisible_prop`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InvisibleStatus {
    Visible,
    Hidden {
        ellipsis: bool,
        origin: InvisiblePropertyOrigin,
    },
}

impl InvisibleStatus {
    #[cfg(test)]
    const VISIBLE: Self = Self::Visible;

    const fn from_invisibility(
        invisibility: Invisibility,
        origin: InvisiblePropertyOrigin,
    ) -> Self {
        match invisibility {
            Invisibility::Visible => Self::Visible,
            Invisibility::Hidden => Self::Hidden {
                ellipsis: false,
                origin,
            },
            Invisibility::HiddenWithEllipsis => Self::Hidden {
                ellipsis: true,
                origin,
            },
        }
    }

    pub(crate) const fn hidden(self) -> bool {
        matches!(self, Self::Hidden { .. })
    }

    pub(crate) const fn ellipsis(self) -> bool {
        matches!(self, Self::Hidden { ellipsis: true, .. })
    }

    /// GNU only reloads strings from the old stop position after invisibility
    /// came from a text property.  Overlay invisibility makes its own start and
    /// end strings indistinguishable and is handled at the overlay endpoint.
    pub(crate) const fn preserves_boundary_overlay_strings(self) -> bool {
        matches!(
            self,
            Self::Hidden {
                origin: InvisiblePropertyOrigin::TextProperty,
                ..
            }
        )
    }
}

fn layout_total_emacs_byte_end_pos<B: LayoutBufferView>(buffer: &B) -> EmacsBytePos {
    EmacsBytePos::ZERO.add_len(buffer.layout_total_emacs_byte_len())
}

fn clamped_layout_char_pos<B: LayoutBufferView + ?Sized>(buffer: &B, charpos: i64) -> CharPos0 {
    layout_char_pos_from_i64(charpos)
        .unwrap_or(CharPos0::ZERO)
        .min(buffer.layout_point_max_char_pos())
}

fn buffer_charpos_to_emacs_byte_pos<B: LayoutBufferView + ?Sized>(
    buffer: &B,
    charpos: CharPos0,
) -> EmacsBytePos {
    buffer.layout_char_pos_to_emacs_byte_pos(charpos.min(buffer.layout_point_max_char_pos()))
}

fn buffer_i64_charpos_to_emacs_byte_pos<B: LayoutBufferView + ?Sized>(
    buffer: &B,
    charpos: i64,
) -> EmacsBytePos {
    buffer_charpos_to_emacs_byte_pos(buffer, clamped_layout_char_pos(buffer, charpos))
}

fn buffer_emacs_byte_pos_to_charpos<B: LayoutBufferView + ?Sized>(
    buffer: &B,
    bytepos: EmacsBytePos,
) -> usize {
    buffer
        .layout_emacs_byte_pos_to_char_pos(bytepos.min(buffer.layout_point_max_emacs_byte_pos()))
        .get()
        .min(buffer.layout_point_max_char_pos().get())
}

fn clamped_layout_emacs_byte_pos<B: LayoutBufferView>(
    buffer: &B,
    bytepos: i64,
) -> Option<EmacsBytePos> {
    layout_emacs_byte_pos_from_i64(bytepos)
        .map(|pos| pos.min(layout_total_emacs_byte_end_pos(buffer)))
}

fn clamped_layout_emacs_byte_range<B: LayoutBufferView>(
    buffer: &B,
    byte_from: i64,
    byte_to: i64,
) -> Option<EmacsByteRange> {
    let from = clamped_layout_emacs_byte_pos(buffer, byte_from)?;
    let to = clamped_layout_emacs_byte_pos(buffer, byte_to)?;
    (from < to).then(|| EmacsByteRange::new(from, to))
}

fn invisible_status_with_origin(
    prop: Option<Value>,
    spec: Value,
    origin: InvisiblePropertyOrigin,
) -> InvisibleStatus {
    let invisibility = prop.map_or(Invisibility::Visible, |property| {
        text_prop_means_invisible(property, spec)
    });
    InvisibleStatus::from_invisibility(invisibility, origin)
}

pub(crate) fn invisible_property_is_hidden(prop: Value, spec: Value) -> bool {
    !matches!(text_prop_means_invisible(prop, spec), Invisibility::Visible)
}

impl<'a, B: LayoutBufferView + ?Sized> RustTextPropAccess<'a, B> {
    /// Create a new text property accessor.
    pub fn new(buffer: &'a B) -> Self {
        Self {
            buffer,
            window_id: None,
        }
    }

    /// Create a text property accessor scoped to the redisplay window.
    /// Accessor for a caller that already carries an optional window scope (the
    /// producer's cursor), so it need not branch on `Some`/`None` itself.
    pub fn new_for_optional_window(buffer: &'a B, window_id: Option<u64>) -> Self {
        Self { buffer, window_id }
    }

    pub fn new_for_window(buffer: &'a B, window_id: u64) -> Self {
        Self {
            buffer,
            window_id: Some(window_id),
        }
    }

    /// Check if text at `charpos` is invisible.
    ///
    /// Returns `(status, next_visible_pos)`.
    /// `next_visible_pos` is the next char position where visibility might change.
    /// If no change is found, returns `buffer.zv` as the next boundary.
    pub fn check_invisible(&self, charpos: i64) -> (InvisibleStatus, i64) {
        let status = self.invisible_status_at(charpos);
        let mut next_change = self.next_invisible_boundary(charpos);
        if status.hidden() {
            // GNU `handle_invisible_prop` collapses CONSECUTIVE invisible runs
            // into a single ellipsis even when the `invisible` value changes
            // within the run.  Example: a folded org subtree (overlay
            // `invisible` = `org-fold-outline`, shows ellipsis) that contains an
            // org-link whose URL is separately invisible (`org-link`, no
            // ellipsis) -> three runs of differing `invisible` value but all
            // hidden.  Without collapsing, each run emits its own ellipsis
            // (`... [...]  [...]  [...]`); GNU shows one.  Extend the region over
            // every consecutive hidden position; the ellipsis flag stays that of
            // the run that opened the region (`status`, matching GNU which sets
            // `display_ellipsis` from the entry position).
            let max = self.buffer.layout_point_max_char_pos().get() as i64;
            while next_change < max && self.invisible_status_at(next_change).hidden() {
                next_change = self.next_invisible_boundary(next_change);
            }
        }
        (status, next_change)
    }

    /// Classify a bounded acquisition span with the same visibility rule as
    /// the live iterator. A hidden run must close before `limit`; otherwise
    /// the caller cannot yet know its complete source extent or ellipsis.
    pub(crate) fn invisible_run_before(
        &self,
        charpos: i64,
        limit: i64,
    ) -> Option<(InvisibleStatus, i64)> {
        if charpos >= limit {
            return None;
        }
        let status = self.invisible_status_at(charpos);
        if !status.hidden() {
            return Some((status, charpos));
        }
        // Acquisition already bounds the number of source characters. Step by
        // invisible property/overlay boundaries within `limit` instead of
        // probing every character, while avoiding coalescing past `limit`.
        let mut position = self.next_invisible_boundary(charpos).min(limit);
        while position < limit {
            if !self.invisible_status_at(position).hidden() {
                return Some((status, position));
            }
            let next = self.next_invisible_boundary(position).min(limit);
            if next <= position {
                break;
            }
            position = next;
        }
        None
    }

    /// Whether a REPLACING `display` spec applies at `charpos`.
    ///
    /// GNU's handler chain runs `handle_display_prop` BEFORE
    /// `handle_invisible_prop` (`it_props`, xdisp.c:1012-1021), and a replacing
    /// spec returns HANDLED_RETURN (xdisp.c:5974), which makes `handle_stop`
    /// "return immediately to the caller, to continue iteration without calling
    /// any further handlers" - so invisibility is never consulted at a position
    /// whose text a display string or image has already replaced.
    ///
    /// Resolution mirrors [`Self::invisible_status_at`] deliberately: the
    /// highest-precedence overlay carrying `display` wins outright and shadows
    /// the text property. The two questions are decided at the same position by
    /// the same chain, so they must not resolve their properties differently.
    pub fn replacing_display_at(&self, charpos: i64) -> bool {
        let bytepos = buffer_i64_charpos_to_emacs_byte_pos(self.buffer, charpos);
        self.buffer
            .layout_overlays()
            .highest_priority_overlay_property_value_at_emacs_byte_pos(
                bytepos,
                Value::symbol(&DISPLAY_TEXT_PROPERTY),
                self.window_id,
            )
            .or_else(|| {
                self.buffer.layout_text_prop_at_emacs_byte_pos(
                    bytepos,
                    Value::symbol(&DISPLAY_TEXT_PROPERTY),
                )
            })
            .is_some_and(|value| {
                crate::display_property::classify_display_property_at(
                    value,
                    &self.buffer.layout_display_when_conditions(),
                    crate::display_property::DisplayPropertyObject::Buffer,
                    self.buffer.layout_display_target(),
                    crate::display_when::DisplayWhenLookup::buffer_at_char_pos(charpos),
                )
                .replacement()
                .is_some()
            })
    }

    /// Whether `[char_from, char_to)` contains an effective property that can
    /// collapse source rows during the display walk.
    ///
    /// This predicate is range- and semantics-aware.  A face-only overlay, an
    /// out-of-range overlay, a non-replacing `display` value, or an `invisible`
    /// value disabled by `buffer-invisibility-spec` cannot make source-line
    /// counting over-estimate display rows and therefore must not force
    /// screen-at-a-time visibility retries.
    pub(crate) fn has_display_row_collapse_between(&self, char_from: i64, char_to: i64) -> bool {
        // Bound candidate-boundary probes using GNU's SCROLL_LIMIT-side budget
        // (`try_scrolling`, src/xdisp.c:19393, 19408-19466). Non-carrier
        // overlays are skipped in O(1)/O(log N) via `may_contain_property` and
        // `OrderedFilterMask` without consuming steps; if a pathological buffer
        // still exceeds the probe bound (e.g. hundreds of non-replacing
        // `display` or disabled `invisible` transitions), fall back
        // conservatively to `true` (`DisplayRowsRequired`, i.e. GNU's measured
        // `try_scrolling` -> `recenter:` walk), never truncating the answer.
        const MAX_COLLAPSE_PROBE_STEPS: usize =
            (crate::scroll_policy::SCROLL_SEARCH_LIMIT_LINES as usize) * 4;

        let max = self.buffer.layout_point_max_char_pos().get() as i64;
        let mut charpos = char_from.clamp(0, max);
        let end = char_to.clamp(charpos, max);
        if charpos >= end {
            return false;
        }
        // A window-bounded overlay snapshot excludes overlays past
        // `layout_overlay_view_end_char()`. Never certify `SourceLineEstimate`
        // across a range extending past that ceiling: an `invisible` or
        // replacing-`display` overlay beyond the snapshot end would be absent
        // from this subset view and could cause `scroll_down_from_available_rows`
        // to over-scroll.
        if self
            .buffer
            .layout_overlay_view_end_char()
            .is_some_and(|view_end| end > view_end.get() as i64)
        {
            return true;
        }
        let end_byte = buffer_i64_charpos_to_emacs_byte_pos(self.buffer, end);
        let invisible = Value::symbol(&INVISIBLE_TEXT_PROPERTY);
        let display = Value::symbol(&DISPLAY_TEXT_PROPERTY);
        let collapse_props = [invisible, display];
        let mut steps = 0usize;

        while charpos < end {
            if steps >= MAX_COLLAPSE_PROBE_STEPS {
                return true;
            }
            steps += 1;

            if self.invisible_status_at(charpos).hidden() || self.replacing_display_at(charpos) {
                return true;
            }

            let bytepos = buffer_i64_charpos_to_emacs_byte_pos(self.buffer, charpos);
            let next_invisible_text = self
                .buffer
                .layout_next_single_text_prop_change_after_emacs_byte_pos_bounded(
                    bytepos, invisible, end_byte,
                )
                .map(|next| buffer_emacs_byte_pos_to_charpos(self.buffer, next) as i64)
                .unwrap_or(end);
            let next_display_text = self
                .buffer
                .layout_next_single_text_prop_change_after_emacs_byte_pos_bounded(
                    bytepos, display, end_byte,
                )
                .map(|next| buffer_emacs_byte_pos_to_charpos(self.buffer, next) as i64)
                .unwrap_or(end);
            let next_overlay = self
                .buffer
                .layout_overlays()
                .next_property_boundary_after_until_emacs_byte_pos(
                    bytepos,
                    end_byte,
                    &collapse_props,
                )
                .map(|next| buffer_emacs_byte_pos_to_charpos(self.buffer, next) as i64)
                .unwrap_or(end);
            let next = next_invisible_text
                .min(next_display_text)
                .min(next_overlay)
                .min(end);
            charpos = next.max(charpos.saturating_add(1));
        }

        // Symmetric lower-bound guard: if `char_from` fell below a bounded
        // snapshot's `view_query_floor`, `note_overlay_view_query` latched
        // underflow; refuse to certify `SourceLineEstimate` for an unobserved
        // prefix.
        self.buffer.layout_overlay_view_start_underflow()
    }

    /// Combined `invisible` status at `charpos` from the `invisible` text
    /// property and the highest-priority overlay (GNU `invisible_p`).
    pub(crate) fn invisible_status_at(&self, charpos: i64) -> InvisibleStatus {
        let bytepos = buffer_i64_charpos_to_emacs_byte_pos(self.buffer, charpos);
        let spec = self
            .buffer
            .layout_buffer_local_value(LayoutVar::BufferInvisibilitySpec)
            .unwrap_or(Value::T);
        // GNU `handle_invisible_prop` resolves `invisible` through
        // `get_char_property_and_overlay (pos, Qinvisible, it->window)`: the
        // highest-precedence overlay carrying `invisible` wins OUTRIGHT and
        // shadows the text property, and its value is then judged against
        // `buffer-invisibility-spec`.
        //
        // Hand-rolling that policy produced two rendering bugs, both of which hid
        // text GNU shows: scanning on PAST the winner until some overlay happened
        // to say "hidden" (so a low-priority `invisible` overrode a
        // higher-priority overlay whose value is not in the spec), and consulting
        // the text property FIRST (so a text property hid text that a covering
        // overlay declared visible).
        let overlay_value = self
            .buffer
            .layout_overlays()
            .highest_priority_overlay_property_value_at_emacs_byte_pos(
                bytepos,
                Value::symbol(&INVISIBLE_TEXT_PROPERTY),
                self.window_id,
            );
        let (value, origin) = if let Some(value) = overlay_value {
            (Some(value), InvisiblePropertyOrigin::Overlay)
        } else {
            (
                self.buffer.layout_text_prop_at_emacs_byte_pos(
                    bytepos,
                    Value::symbol(&INVISIBLE_TEXT_PROPERTY),
                ),
                InvisiblePropertyOrigin::TextProperty,
            )
        };
        invisible_status_with_origin(value, spec, origin)
    }

    /// Next position where the `invisible` property changes, combining the
    /// `invisible` text-property extent with overlay boundaries (the text-prop
    /// half of GNU `next_single_char_property_change(pos, Qinvisible, ...)`).
    /// Scanning only `invisible` (not *any* property) avoids fragmenting a
    /// contiguous invisible region at every `face` change in a fontified buffer.
    fn next_invisible_boundary(&self, charpos: i64) -> i64 {
        let bytepos = buffer_i64_charpos_to_emacs_byte_pos(self.buffer, charpos);
        // Bound the `invisible` scan to a window-sized distance ahead instead of
        // walking the whole interval tree to buffer-end. The checkpoint cache
        // (`InvisibleTextScanCheckpoint`) only re-scans once the walk reaches the
        // returned boundary, so a soft boundary at `bytepos + LIMIT` just makes
        // the next re-scan happen a screenful later -- the invisible status at
        // every position is still looked up exactly, so nothing rendered changes.
        // Turns this per-redisplay scan from O(buffer) into O(window).
        // Mirrors GNU's TEXT_PROP_DISTANCE_LIMIT cap in `compute_stop_pos`.
        let scan_limit = EmacsBytePos::new(bytepos.get().saturating_add(INVISIBLE_SCAN_BYTE_LIMIT));
        let max_char = self.buffer.layout_point_max_char_pos().get();
        let max_byte = buffer_i64_charpos_to_emacs_byte_pos(self.buffer, max_char as i64);
        let invisible = Value::symbol(&INVISIBLE_TEXT_PROPERTY);
        let next_text_change = self
            .buffer
            .layout_next_single_text_prop_change_after_emacs_byte_pos_bounded(
                bytepos, invisible, scan_limit,
            )
            .map(|next| buffer_emacs_byte_pos_to_charpos(self.buffer, next))
            .unwrap_or(max_char);
        let next_overlay_change = self
            .buffer
            .layout_overlays()
            .next_property_boundary_after_until_emacs_byte_pos(bytepos, max_byte, &[invisible])
            .map(|next| buffer_emacs_byte_pos_to_charpos(self.buffer, next))
            .unwrap_or(max_char);
        next_text_change.min(next_overlay_change) as i64
    }

    /// Next overlay start/end boundary strictly after `charpos`, if any.
    /// Overlay before/after-strings anchor exactly at overlay start and end
    /// positions, so scanning for overlay strings only needs to probe these
    /// boundaries, not every character.
    pub fn next_overlay_boundary_charpos_after(&self, charpos: i64) -> Option<i64> {
        let bytepos = buffer_i64_charpos_to_emacs_byte_pos(self.buffer, charpos);
        self.buffer
            .layout_overlays()
            .next_boundary_after_emacs_byte_pos(bytepos)
            .map(|next| buffer_emacs_byte_pos_to_charpos(self.buffer, next) as i64)
    }

    /// Collect overlay before-string and after-string at `charpos`.
    ///
    /// Before-strings come from overlays starting at charpos.
    /// After-strings come from overlays ending at charpos.
    ///
    /// Returns `(before_strings, after_strings)` where each entry preserves the
    /// Lisp string object.  GNU `reseat_to_string' keeps string intervals live
    /// for overlay strings, so redisplay must not flatten these to bytes before
    /// the layout iterator has handled text properties such as `display'.
    /// Collect the overlay before/after-strings active at `charpos` into ONE
    /// list ordered by GNU's `compare_overlay_entries` (`src/xdisp.c`): after-
    /// strings come in front of before-strings from *different* overlays, before-
    /// strings precede after-strings of the *same* overlay, before-strings sort
    /// by ascending priority and after-strings by descending priority. Returns a
    /// single interleaved list (not separate before/after lists) so consumers can
    /// render them in GNU's exact visual order.
    pub fn overlay_strings_at(&self, charpos: i64) -> Vec<OverlayDisplayString> {
        let bytepos = buffer_i64_charpos_to_emacs_byte_pos(self.buffer, charpos);
        let scan_range = EmacsByteRange::new(
            bytepos.saturating_sub_len(EmacsByteLen::new(1)),
            bytepos.add_len(EmacsByteLen::new(1)),
        );
        let overlays = self.buffer.layout_overlays();
        let before_prop = Value::symbol(crate::fixed_symbols::BEFORE_STRING);
        let after_prop = Value::symbol(crate::fixed_symbols::AFTER_STRING);
        if !overlays.may_contain_any_property_at(scan_range.start(), [before_prop, after_prop]) {
            return Vec::new();
        }
        let mut entries = Vec::new();

        // GNU `load_overlay_strings' (`src/xdisp.c') scans overlays that
        // start or end at the iterator position, not only overlays covering
        // the position.  Zero-length completion overlays sit at point/EOB and
        // carry their displayed candidates in `before-string', so `overlays_at'
        // would miss exactly the strings redisplay must show.
        let mut overlay_ranges = overlays.overlays_with_ranges_in_emacs_byte_range(scan_range);
        // Deduplicate by object identity (`eq`), NOT `Value::eq` (Lisp `equal`):
        // two distinct overlays at the same endpoints with equal-text
        // `before-string`s (e.g. `" "` carrying different `display` fringe specs)
        // compare `equal` because Lisp `equal` ignores string text properties.
        overlay_ranges.sort_by_key(|(v, _)| v.bits());
        overlay_ranges.dedup_by_key(|(v, _)| v.bits());

        for (oid, range) in overlay_ranges {
            let starts_here = range.start() == bytepos;
            let ends_here = range.end() == bytepos;
            // "Skip this overlay if it doesn't start or end at IT's current
            // position" (xdisp.c:7152-7155). The scan range is a window AROUND
            // the position, so most of what it returns anchors nothing and must
            // not pay for the property reads below.
            if !starts_here && !ends_here {
                continue;
            }
            if !self.overlay_applies_to_window(oid) {
                continue;
            }
            let priority = overlay_string_priority(oid);
            let overlay_start_charpos =
                self.buffer.layout_emacs_byte_pos_to_char_pos(range.start());
            // GNU: "If the text ``under'' the overlay is invisible, both before-
            // and after-strings from this overlay are visible; start and end
            // position are indistinguishable" (xdisp.c:7157-7173). The iterator
            // never stops inside the hidden text, so this is what carries an
            // invisible overlay's before-string to the one position that is
            // still displayed.
            let hides_its_text = self.overlay_hides_its_own_text(oid);

            if (starts_here || (ends_here && hides_its_text))
                && let Some(string) = self.displayable_overlay_string(oid, before_prop)
            {
                entries.push(OverlayDisplayString {
                    string,
                    overlay_id: oid,
                    overlay_start_charpos,
                    after_string_p: false,
                    priority,
                });
            }

            if (ends_here || (starts_here && hides_its_text))
                && let Some(string) = self.displayable_overlay_string(oid, after_prop)
            {
                entries.push(OverlayDisplayString {
                    string,
                    overlay_id: oid,
                    overlay_start_charpos,
                    after_string_p: true,
                    priority,
                });
            }
        }

        // Stable insertion sort by GNU compare_overlay_entries. A MANUAL sort is
        // used (not slice::sort_by) because compare_overlay_entries is NOT a
        // total order: a zero-length overlay carrying both a before- and an
        // after-string can create a comparison cycle, which GNU's qsort tolerates
        // but Rust's sort_by may reject with a panic. Insertion sort applies the
        // pairwise rules without requiring transitivity and only moves an element
        // when it is strictly Less than its predecessor (so equal/cyclic entries
        // keep collection order). Overlay-string counts at a position are tiny, so
        // O(n^2) is irrelevant.
        for i in 1..entries.len() {
            let mut j = i;
            while j > 0 && compare_overlay_entries(&entries[j], &entries[j - 1]) == Ordering::Less {
                entries.swap(j, j - 1);
                j -= 1;
            }
        }
        entries
    }

    /// GNU `TEXT_PROP_MEANS_INVISIBLE` applied to the overlay's OWN `invisible`
    /// property (xdisp.c:7168-7169): does this overlay hide the text it covers?
    ///
    /// The overlay's own value is read directly, exactly as GNU's
    /// `Foverlay_get (overlay, Qinvisible)` does — this is not the resolved
    /// "is the text at this position invisible" question that
    /// [`invisible_status_at`](Self::invisible_status_at) answers by letting the
    /// highest-priority overlay win, because the rule is about THIS overlay's
    /// own endpoints collapsing.
    fn overlay_hides_its_own_text(&self, overlay_id: Value) -> bool {
        let Some(invisible) = self
            .buffer
            .layout_overlays()
            .overlay_get_named(overlay_id, Value::symbol(&INVISIBLE_TEXT_PROPERTY))
        else {
            return false;
        };
        let spec = self
            .buffer
            .layout_buffer_local_value(LayoutVar::BufferInvisibilitySpec)
            .unwrap_or(Value::T);
        invisible_status_with_origin(Some(invisible), spec, InvisiblePropertyOrigin::Overlay)
            .hidden()
    }

    /// The overlay's `before-string` / `after-string` if it is something GNU
    /// would display: `STRINGP (str) && SCHARS (str)` (xdisp.c:7171-7182).
    ///
    /// Both rejections belong HERE rather than downstream. A position whose only
    /// contribution is an empty string is not an anchor at all, and treating it
    /// as one costs a run boundary, a produced element and a route refusal for a
    /// string that will render nothing.
    ///
    /// Furthermore, if the entire string carries an `invisible` text property
    /// that evaluates to invisible under `buffer-invisibility-spec` without an
    /// ellipsis (GNU xdisp.c:5442-5452), the string is skipped.
    fn displayable_overlay_string(&self, overlay_id: Value, property: Value) -> Option<Value> {
        let value = self
            .buffer
            .layout_overlays()
            .overlay_get_named(overlay_id, property)?;
        let string = value.as_lisp_string()?;
        if string.as_bytes().is_empty() {
            return None;
        }

        if string.has_intervals()
            && let Some(props) =
                neovm_core::emacs_core::value::borrow_string_text_properties_table_for_value(value)
        {
            let spec = self
                .buffer
                .layout_buffer_local_value(LayoutVar::BufferInvisibilitySpec)
                .unwrap_or(Value::T);
            let invisible_sym = Value::symbol("invisible");
            let len = string.schars();
            let mut charpos = 0;
            let mut all_invisible_without_ellipsis = true;

            while charpos < len {
                let prop = props
                    .get_property_at_char_pos(CharPos0::new(charpos), invisible_sym)
                    .unwrap_or(Value::NIL);
                let invis = text_prop_means_invisible(prop, spec);
                if invis != Invisibility::Hidden {
                    all_invisible_without_ellipsis = false;
                    break;
                }
                match props.next_single_property_change_after_char_pos(
                    CharPos0::new(charpos),
                    invisible_sym,
                ) {
                    Some(next) if next.get() > charpos => {
                        charpos = next.get();
                    }
                    _ => break,
                }
            }

            if all_invisible_without_ellipsis {
                return None;
            }
        }

        Some(value)
    }

    /// Test-only helper: split the interleaved `overlay_strings_at` list back
    /// into (before-strings, after-strings), each preserving its GNU within-kind
    /// order (before ascending priority, after descending priority).
    #[cfg(test)]
    pub fn overlay_strings_split_at(
        &self,
        charpos: i64,
    ) -> (Vec<OverlayDisplayString>, Vec<OverlayDisplayString>) {
        let entries = self.overlay_strings_at(charpos);
        let before = entries
            .iter()
            .copied()
            .filter(|e| !e.after_string_p)
            .collect();
        let after = entries
            .iter()
            .copied()
            .filter(|e| e.after_string_p)
            .collect();
        (before, after)
    }

    fn overlay_applies_to_window(&self, overlay_id: Value) -> bool {
        overlay_applies_to_window(self.buffer, overlay_id, self.window_id)
    }

    /// Get the next position where any text property changes.
    ///
    /// Test-only helper for direct property-table regression coverage.
    #[cfg(test)]
    pub fn next_property_change(&self, charpos: i64) -> i64 {
        let bytepos = buffer_i64_charpos_to_emacs_byte_pos(self.buffer, charpos);
        self.buffer
            .layout_next_text_prop_change_after_emacs_byte_pos(bytepos)
            .map(|next| buffer_emacs_byte_pos_to_charpos(self.buffer, next))
            .unwrap_or_else(|| self.buffer.layout_point_max_char_pos().get()) as i64
    }

    /// Get a character property (overlay first, then text) at a position.
    ///
    /// Mirrors GNU `get_it_property`, which calls `Fget_char_property` with the
    /// window as OBJECT: a non-nil overlay value that applies to this window
    /// wins over the text property. Its callers read `line-prefix` and
    /// `wrap-prefix`.
    pub fn get_property(&self, charpos: i64, name: Value) -> Option<Value> {
        let bytepos = buffer_i64_charpos_to_emacs_byte_pos(self.buffer, charpos);
        LayoutCharPropertyLookup::new(self.buffer, name).overlay_or_text_value_at(
            self.buffer,
            bytepos,
            self.window_id,
        )
    }
}

/// Rust port of GNU `compare_overlay_entries` (`src/xdisp.c`). Orders overlay
/// before/after-strings into one visual sequence:
/// - differing kind: same overlay → before-string precedes after-string;
///   different overlays → after-string precedes before-string;
/// - same kind, differing priority: after-strings sort by *decreasing* priority,
///   before-strings by *increasing* priority;
/// - else equal (a stable sort keeps collection order).
fn compare_overlay_entries(e1: &OverlayDisplayString, e2: &OverlayDisplayString) -> Ordering {
    if e1.after_string_p != e2.after_string_p {
        if e1.overlay_id.bits() == e2.overlay_id.bits() {
            // Same overlay: before-string in front of after-string.
            if e1.after_string_p {
                Ordering::Greater
            } else {
                Ordering::Less
            }
        } else {
            // Different overlays: after-strings in front of before-strings.
            if e1.after_string_p {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
    } else if e1.priority != e2.priority {
        if e1.after_string_p {
            // After-strings: decreasing priority.
            e2.priority.cmp(&e1.priority)
        } else {
            // Before-strings: increasing priority.
            e1.priority.cmp(&e2.priority)
        }
    } else {
        Ordering::Equal
    }
}

fn overlay_string_priority(overlay: Value) -> i64 {
    let Some(data) = overlay.as_overlay_data() else {
        return 0;
    };
    let Some(priority) = neovm_core::emacs_core::plist::plist_get(
        data.plist,
        &Value::symbol(&OVERLAY_PRIORITY_PROPERTY),
    ) else {
        return 0;
    };
    match priority.kind() {
        ValueKind::Fixnum(n) => n,
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// ResolvedFace — pure-Rust equivalent of FaceDataFFI
// ---------------------------------------------------------------------------

/// Convert a neovm-core `Color` to a packed sRGB pixel (0x00RRGGBB).
fn color_to_pixel(c: &NeoColor) -> u32 {
    c.to_pixel()
}

/// GNU `face-near-same-color-threshold`'s default (src/xfaces.c:7749).
pub(crate) const FACE_NEAR_SAME_COLOR_THRESHOLD: i64 = 30_000;

/// GNU `color_distance` (src/xfaces.c:4768-4789), Riemersma's metric on the
/// 16-bit channels of two loaded colors. A packed sRGB channel C loads as
/// `C * 257` (`#rrggbb` parses to `0xrrrr`).
fn color_distance(a: u32, b: u32) -> i64 {
    let channel = |pixel: u32, shift: u32| i64::from((pixel >> shift) & 0xFF) * 257;
    let (ar, ag, ab) = (channel(a, 16), channel(a, 8), channel(a, 0));
    let (br, bg, bb) = (channel(b, 16), channel(b, 8), channel(b, 0));
    let (r, g, bl) = (ar - br, ag - bg, ab - bb);
    let r_mean = (ar + br) >> 1;
    ((((2 * 65536 + r_mean) * r * r) >> 16)
        + 4 * g * g
        + (((2 * 65536 + 65535 - r_mean) * bl * bl) >> 16))
        >> 16
}

/// Whether `:distant-foreground` replaces the foreground: GNU
/// `load_face_colors` swaps when `color_distance (bg, fg)` is below
/// `face-near-same-color-threshold` (src/xfaces.c:1417-1419).
fn colors_close(a: u32, b: u32, threshold: i64) -> bool {
    color_distance(a, b) < threshold
}

/// Resolve a `:stipple` string — a built-in bitmap name (`gray3`, …) or an XBM
/// file — to a [`StipplePattern`](neomacs_display_protocol::StipplePattern),
/// mirroring GNU's `image_create_bitmap_from_file`. Built-ins are portable and
/// need no I/O; files are read and parsed once, then cached, because face
/// realization runs during layout and must never touch disk per frame. The
/// `x-bitmap-file-path` Lisp search list is not reachable from the layout
/// bridge; explicit paths and the standard X11 bitmap directories are searched.
fn stipple_from_name_or_file(name: &str) -> Option<neomacs_display_protocol::StipplePattern> {
    use neomacs_display_protocol::StipplePattern;
    if let Some(pattern) = StipplePattern::builtin(name) {
        return Some(pattern);
    }
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, Option<StipplePattern>>>,
    > = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(std::sync::Mutex::default);
    if let Ok(guard) = cache.lock()
        && let Some(hit) = guard.get(name)
    {
        return hit.clone();
    }
    let pattern = stipple_file_search_paths(name)
        .into_iter()
        .find_map(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| StipplePattern::from_xbm_source(&text));
    if let Ok(mut guard) = cache.lock() {
        guard.insert(name.to_string(), pattern.clone());
    }
    pattern
}

/// Candidate paths for a `:stipple` bitmap file name. An absolute or
/// cwd-relative path is used directly; a bare name is also looked up in the
/// standard X11 bitmap directories (GNU's `x-bitmap-file-path` default subset).
fn stipple_file_search_paths(name: &str) -> Vec<std::path::PathBuf> {
    let mut paths = vec![std::path::PathBuf::from(name)];
    if !std::path::Path::new(name).is_absolute() {
        for dir in [
            "/usr/include/X11/bitmaps",
            "/usr/share/X11/bitmaps",
            "/usr/X11R6/include/X11/bitmaps",
        ] {
            paths.push(std::path::Path::new(dir).join(name));
        }
    }
    paths
}

/// Resolved face attributes ready for the layout engine.
///
/// This is the neovm-core equivalent of `FaceDataFFI`.  All attributes are
/// fully realized (no `Option`s) so the layout engine can use them directly.
#[derive(Clone, Debug)]
pub struct ResolvedFace {
    /// Foreground color (sRGB pixel: 0x00RRGGBB).
    pub fg: u32,
    /// Background color (sRGB pixel: 0x00RRGGBB).
    pub bg: u32,
    /// What a TERMINAL frame writes for `fg`: the index `tty-color-desc`
    /// returned, which is the whole of GNU's `face->foreground` on a tty
    /// (`map_tty_color`, src/xfaces.c:6640-6648).  `None` on a GUI frame, and
    /// on a tty for a colour the palette could not resolve -- GNU's
    /// `FACE_TTY_DEFAULT_COLOR`, which `turn_on_face` emits nothing for.
    pub terminal_fg: Option<TerminalColor>,
    /// What a TERMINAL frame writes for `bg`; see [`Self::terminal_fg`].
    pub terminal_bg: Option<TerminalColor>,
    /// Use the terminal's default foreground instead of `fg`.
    pub use_default_foreground: bool,
    /// Use the terminal's default background instead of `bg`.
    pub use_default_background: bool,
    /// Font family name.
    pub font_family: neomacs_display_protocol::face::FaceString,
    /// Font foundry name (e.g. `"SRC"`), inherited from `default`.
    pub font_foundry: Option<neomacs_display_protocol::face::FaceString>,
    /// Canonical `:fontset` name, if explicitly specified (or inherited from a
    /// face with `:fontset`). `None` uses the default fontset.
    pub font_fontset: Option<neomacs_display_protocol::face::FaceString>,
    /// Resolved GNU `charset` text/overlay/category property (after
    /// `font-encoding-charset-alist` remapping, `src/fontset.c:984-1003`) for
    /// this character run. `None` for ordinary text without a valid `charset`
    /// property.
    pub preferred_charset: Option<neovm_core::emacs_core::SymId>,
    /// Font weight (CSS 100-900).
    pub font_weight: u16,
    /// Full GNU font slant (normal, italic, oblique, reverse-italic, reverse-oblique).
    pub font_slant: neovm_core::face::FontSlant,
    /// Full GNU font width (ultra-condensed .. ultra-expanded).
    pub font_width: neovm_core::face::FontWidth,
    /// Font size in pixels.
    pub font_size: f32,
    /// Merged logical `:height` in tenths of a point (`LFACE_HEIGHT_INDEX`),
    /// retained so relative `:height` floats merge in tenths of a point before
    /// `POINT_TO_PIXEL` conversion like GNU `merge_face_heights`
    /// (`src/xfaces.c:2253-2270`).
    font_height_tenths: Option<i32>,
    /// Underline style, GNU's `enum face_underline_type`
    /// (src/dispextern.h:1760-1765): 0=none, 1=line, 2=double-line, 3=wave,
    /// 4=dots, 5=dashes.
    pub underline_style: u8,
    /// GNU underline placement semantics retained until glyph-row layout.
    pub underline_position: NeoUnderlinePosition,
    /// Underline color (sRGB pixel, 0 = use foreground).
    pub underline_color: u32,
    /// What a TERMINAL frame writes for the underline colour: GNU's
    /// `face->underline_color` (src/dispextern.h:1811), which
    /// `realize_tty_face` fills through `map_tty_color` (src/xfaces.c:6748,
    /// :6777) exactly as it fills the foreground and the background.
    ///
    /// This is a different quantity from [`Self::underline_color`], not a
    /// different spelling of it.  That one defaults to `fg` so the GUI draws a
    /// plain `:underline t` in the text colour; GNU's terminal slot stays 0 in
    /// that case and `turn_on_face` emits no underline colour at all
    /// (src/term.c:2120).  `None` here is that 0.
    pub terminal_underline_color: Option<TerminalColor>,
    /// Strike-through enabled.
    pub strike_through: bool,
    /// Strike-through color (sRGB pixel, 0 = use foreground).
    pub strike_through_color: u32,
    /// Overline enabled.
    pub overline: bool,
    /// Overline color (sRGB pixel, 0 = use foreground).
    pub overline_color: u32,
    /// Box type (0=none, 1=line).
    pub box_type: u8,
    /// Box color (sRGB pixel).
    pub box_color: u32,
    /// GNU scalar box line width, including inside/outside sign semantics.
    pub box_line_width: BoxLineWidth,
    /// Extend background to end of line.
    pub extend: bool,
    /// Simulate bold by drawing twice at x and x+1.
    pub overstrike: bool,
    /// Preserve terminal inverse-video when both colors are terminal defaults.
    pub terminal_inverse_video: bool,
    /// Original color attributes retained across merges; paint colors are
    /// intentionally not reversible (inverse defaults and distant colors).
    color_state: FaceColorState,
    /// Whether GUI realization swapped `:distant-foreground` (`Some(true)`),
    /// kept the face's own color (`Some(false)`), or had no GUI distant
    /// decision (`None`, e.g. TTY or no `:distant-foreground`).
    gui_distant_applied: Option<bool>,
    /// Which decoration colors were defaulted from realized `fg` or `bg`
    /// rather than given an explicit color (`src/xfaces.c:6386-6415`).
    defaulted_decorations: DefaultedDecorationColors,
    /// Fully merged logical attributes, before terminal color callbacks.
    /// The owning frame/layout attempt confines this immutable snapshot to its
    /// mutator; Arc shares strings and attributes without sharing Lisp mutation.
    source_attributes: Option<std::sync::Arc<RootedFace>>,
    /// Canonical forced basic realization, distinct even when its logical
    /// attributes equal another basic role's. Every logical merge clears it.
    canonical_tty_role: Option<BasicFace>,
    /// Current logical default-slot identity, never inferred from arena ids.
    pub(crate) tty_space_identity: TtySpaceIdentity,
    /// Per-face measured character advance width (from FontMetricsService, 0.0 = use default).
    font_char_width: f32,
    /// Per-face font ascent (from FontMetricsService, 0.0 = use default).
    pub font_ascent: f32,
    /// Per-face line height (from FontMetricsService, 0.0 = use default).
    pub font_line_height: f32,
    /// Face cache ID — matches [`BasicFaceId`] for basic faces (0–19)
    /// or a dynamically allocated ID (≥20) for other faces.
    pub face_id: u32,
    /// GNU `lface_same_font_attributes_p (default_face->lface, attrs)`: this
    /// face's font attributes equal the frame default's, so its font is
    /// FRAME_FONT (`realize_face`, src/xfaces.c:6297-6302). That opened size
    /// is final and never passes through the rescale ratio again.
    pub(crate) frame_font: bool,
    /// Lisp face name this face was resolved from, when it came from a
    /// named face (GNU keeps the name reachable via `struct face::lface`).
    /// `None` for anonymous attribute-plist faces.
    pub lisp_name: Option<neomacs_display_protocol::face::FaceString>,
    /// Realized `:stipple` bitmap, if the face specified one. GNU realizes the
    /// `LFACE_STIPPLE_INDEX` spec to a pixmap id in `face->stipple`; neomacs
    /// realizes it directly to the XBM `StipplePattern` the renderer tiles.
    pub stipple: Option<std::sync::Arc<neomacs_display_protocol::StipplePattern>>,
}

impl Default for ResolvedFace {
    fn default() -> Self {
        Self {
            fg: 0x00000000,
            bg: 0x00FFFFFF,
            terminal_fg: None,
            terminal_bg: None,
            use_default_foreground: false,
            use_default_background: false,
            font_family: neomacs_display_protocol::face::empty_face_string(),
            font_foundry: None,
            font_fontset: None,
            preferred_charset: None,
            font_weight: 400,
            font_slant: neovm_core::face::FontSlant::Normal,
            font_width: neovm_core::face::FontWidth::Normal,
            font_size: 14.0,
            font_height_tenths: None,
            underline_style: 0,
            underline_position: NeoUnderlinePosition::FontMetric,
            underline_color: 0,
            terminal_underline_color: None,
            strike_through: false,
            strike_through_color: 0,
            overline: false,
            overline_color: 0,
            box_type: 0,
            box_color: 0,
            box_line_width: BoxLineWidth::default(),
            extend: false,
            overstrike: false,
            terminal_inverse_video: false,
            color_state: FaceColorState::Seed,
            gui_distant_applied: None,
            defaulted_decorations: DefaultedDecorationColors::default(),
            source_attributes: None,
            canonical_tty_role: None,
            tty_space_identity: TtySpaceIdentity::Unknown,
            font_char_width: 0.0,
            font_ascent: 0.0,
            font_line_height: 0.0,
            face_id: 0, // DEFAULT_FACE_ID
            frame_font: false,
            lisp_name: None,
            stipple: None,
        }
    }
}

/// GNU `lface_same_font_attributes_p` (`src/xfaces.c:4622-4641`): family and
/// foundry compare case-insensitively, the height/style/fontset slots by
/// value. A face that matches the default face uses FRAME_FONT.
fn same_font_attributes(face: &ResolvedFace, default: &ResolvedFace) -> bool {
    face.font_family
        .eq_ignore_ascii_case(default.font_family.as_ref())
        && match (&face.font_foundry, &default.font_foundry) {
            (Some(left), Some(right)) => left.eq_ignore_ascii_case(right.as_ref()),
            (None, None) => true,
            _ => false,
        }
        && face.font_height_tenths == default.font_height_tenths
        && face.font_size == default.font_size
        && face.font_weight == default.font_weight
        && face.font_slant == default.font_slant
        && face.font_width == default.font_width
        && match (&face.font_fontset, &default.font_fontset) {
            (Some(left), Some(right)) => left.eq_ignore_ascii_case(right.as_ref()),
            (None, None) => true,
            _ => false,
        }
}

/// GNU compares lface attributes `EQ` first and only falls back to `equal`
/// per slot (`face_attr_equal_p`, src/xfaces.c:4483-4497), because a
/// re-derived face re-reads the same definition objects and identical slots
/// are the overwhelmingly common verdict. [`ResolvedFace`] carries the same
/// shortcut structurally: `source_attributes` is the interned merged source,
/// and every consumer of one composition shares one `Arc`, so allocation
/// identity proves content identity and skips the whole `Face`/`Value` walk.
/// Distinct allocations still compare by content -- a face id must stay
/// stable for content-equal sources across transactions, and those re-fold
/// into fresh allocations whenever a definition change retired the cache.
impl PartialEq for ResolvedFace {
    fn eq(&self, other: &Self) -> bool {
        let shared_source = match (&self.source_attributes, &other.source_attributes) {
            (Some(left), Some(right)) => std::sync::Arc::ptr_eq(left, right),
            (None, None) => true,
            (Some(_), None) | (None, Some(_)) => return false,
        };
        self.fg == other.fg
            && self.bg == other.bg
            && self.terminal_fg == other.terminal_fg
            && self.terminal_bg == other.terminal_bg
            && self.use_default_foreground == other.use_default_foreground
            && self.use_default_background == other.use_default_background
            && self.font_family == other.font_family
            && self.font_foundry == other.font_foundry
            && self.font_fontset == other.font_fontset
            && self.preferred_charset == other.preferred_charset
            && self.font_weight == other.font_weight
            && self.font_slant == other.font_slant
            && self.font_width == other.font_width
            && self.font_size == other.font_size
            && self.font_height_tenths == other.font_height_tenths
            && self.underline_style == other.underline_style
            && self.underline_position == other.underline_position
            && self.underline_color == other.underline_color
            && self.terminal_underline_color == other.terminal_underline_color
            && self.strike_through == other.strike_through
            && self.strike_through_color == other.strike_through_color
            && self.overline == other.overline
            && self.overline_color == other.overline_color
            && self.box_type == other.box_type
            && self.box_color == other.box_color
            && self.box_line_width == other.box_line_width
            && self.extend == other.extend
            && self.overstrike == other.overstrike
            && self.terminal_inverse_video == other.terminal_inverse_video
            && self.color_state == other.color_state
            && self.canonical_tty_role == other.canonical_tty_role
            && self.tty_space_identity == other.tty_space_identity
            && self.font_char_width == other.font_char_width
            && self.font_ascent == other.font_ascent
            && self.font_line_height == other.font_line_height
            && self.face_id == other.face_id
            && self.lisp_name == other.lisp_name
            && self.stipple == other.stipple
            && (shared_source || self.source_attributes == other.source_attributes)
    }
}

/// Which decoration color slots were defaulted from realized `fg` or `bg`
/// rather than given an explicit color (GNU `src/xfaces.c:6386-6415`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
struct DefaultedDecorationColors(u8);

impl DefaultedDecorationColors {
    const UNDERLINE_FG: u8 = 1 << 0;
    const OVERLINE_FG: u8 = 1 << 1;
    const STRIKE_THROUGH_FG: u8 = 1 << 2;
    const BOX_FG: u8 = 1 << 3;
    const BOX_BG: u8 = 1 << 4;

    fn set(&mut self, bit: u8, active: bool) {
        if active {
            self.0 |= bit;
        } else {
            self.0 &= !bit;
        }
    }

    fn has(self, bit: u8) -> bool {
        (self.0 & bit) != 0
    }
}

/// Logical pre-threshold identity of a GUI face that carries
/// `:distant-foreground`, mirroring GNU `lookup_face` / `lface_equal_p`
/// (`src/xfaces.c:4517-4526, 5064-5093`).
///
/// Keyed by merged source color attributes and non-color logical attributes
/// (independent of realized `fg`/`bg` pixels and of `face-near-same-color-threshold`),
/// so an already-realized face keeps its realization-time swap decision across
/// unrelated relayouts until `(clear-face-cache)` / `face_change` retires the
/// frame's face cache.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GuiDistantFaceKey {
    color_attributes: FaceColorAttributes,
    font_family: neomacs_display_protocol::face::FaceString,
    font_foundry: Option<neomacs_display_protocol::face::FaceString>,
    font_fontset: Option<neomacs_display_protocol::face::FaceString>,
    font_weight: u16,
    font_slant: neovm_core::face::FontSlant,
    font_width: neovm_core::face::FontWidth,
    font_size_bits: u32,
    font_height_tenths: Option<i32>,
    underline_style: u8,
    underline_position: NeoUnderlinePosition,
    underline_explicit_color: Option<u32>,
    strike_through: bool,
    strike_through_explicit_color: Option<u32>,
    overline: bool,
    overline_explicit_color: Option<u32>,
    box_type: u8,
    box_explicit_color: Option<u32>,
    box_line_width: BoxLineWidth,
    extend: bool,
    overstrike: bool,
    stipple: Option<std::sync::Arc<neomacs_display_protocol::StipplePattern>>,
}

// `StipplePattern` holds only `(u32, u32, Vec<u8>)`, so `PartialEq` is total.
impl Eq for GuiDistantFaceKey {}

impl std::hash::Hash for GuiDistantFaceKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.color_attributes.hash(state);
        self.font_family.hash(state);
        self.font_foundry.hash(state);
        self.font_fontset.hash(state);
        self.font_weight.hash(state);
        self.font_slant.hash(state);
        self.font_width.hash(state);
        self.font_size_bits.hash(state);
        self.font_height_tenths.hash(state);
        self.underline_style.hash(state);
        match self.underline_position {
            NeoUnderlinePosition::FontMetric => 0u8.hash(state),
            NeoUnderlinePosition::DescentLine { pixels_above } => {
                1u8.hash(state);
                pixels_above.hash(state);
            }
        }
        self.underline_explicit_color.hash(state);
        self.strike_through.hash(state);
        self.strike_through_explicit_color.hash(state);
        self.overline.hash(state);
        self.overline_explicit_color.hash(state);
        self.box_type.hash(state);
        self.box_explicit_color.hash(state);
        self.box_line_width.hash(state);
        self.extend.hash(state);
        self.overstrike.hash(state);
        if let Some(stipple) = &self.stipple {
            1u8.hash(state);
            stipple.width.hash(state);
            stipple.height.hash(state);
            stipple.bits.hash(state);
        } else {
            0u8.hash(state);
        }
    }
}

/// Per-frame realization-time `:distant-foreground` swap verdicts, scoped to
/// one `FaceEpoch` (`FrameFaceArena`).
pub(crate) type GuiDistantPaintCache = rustc_hash::FxHashMap<GuiDistantFaceKey, bool>;

/// The color that fills a cell without a character.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BlankPaint {
    DefaultBackground,
    /// An inverse face on the terminal's own colors.
    DefaultForeground,
    Color {
        pixel: u32,
        /// What a terminal is told: two of its colors may have one RGB value.
        terminal: Option<TerminalColor>,
    },
}

impl ResolvedFace {
    pub fn is_italic(&self) -> bool {
        self.font_slant.is_italic()
    }

    /// What a blank cell in this face shows: GNU's `face->background`.
    ///
    /// `realize_tty_face` (src/xfaces.c) swaps the colors of an inverse face.
    /// Here `terminal_inverse_video` stands for a swap of a terminal's default
    /// color, and the colors stay where they were.
    pub(crate) fn blank_paint(&self) -> BlankPaint {
        if self.terminal_inverse_video {
            if self.use_default_foreground {
                BlankPaint::DefaultForeground
            } else {
                BlankPaint::Color {
                    pixel: self.fg,
                    terminal: self.terminal_fg,
                }
            }
        } else if self.use_default_background {
            BlankPaint::DefaultBackground
        } else {
            BlankPaint::Color {
                pixel: self.bg,
                terminal: self.terminal_bg,
            }
        }
    }

    /// Derive GNU `realize_tty_face` + `turn_on_face` terminal cell attributes
    /// through the shared protocol conversion.
    pub(crate) fn terminal_attrs(
        &self,
    ) -> neomacs_display_protocol::terminal_attributes::CellAttrs {
        use neomacs_display_protocol::terminal_attributes::{CellAttrs, TerminalFaceInput};
        let weight_gnu_numeric =
            neovm_core::face::FontWeight::from_css_weight(self.font_weight).gnu_numeric();
        let slant_gnu_numeric = self.font_slant.gnu_numeric();
        match self.color_state {
            face_colors::FaceColorState::Realized(attributes) => {
                let (foreground, background, inverse_video) = attributes.terminal_pixels();
                CellAttrs::from_terminal_face(TerminalFaceInput {
                    foreground,
                    background,
                    inverse_video,
                    weight_gnu_numeric,
                    slant_gnu_numeric,
                    underline: self.underline_style,
                    underline_color: self.terminal_underline_color,
                    strikethrough: self.strike_through,
                    suppress_bold_inverse_default_colors: false,
                })
            }
            face_colors::FaceColorState::Seed => CellAttrs {
                fg: (!self.use_default_foreground)
                    .then_some(self.terminal_fg)
                    .flatten(),
                bg: (!self.use_default_background)
                    .then_some(self.terminal_bg)
                    .flatten(),
                bold: CellAttrs::bold_for_gnu_weight(weight_gnu_numeric),
                italic: CellAttrs::italic_for_gnu_slant(slant_gnu_numeric),
                underline: self.underline_style,
                underline_color: self.terminal_underline_color,
                strikethrough: self.strike_through,
                inverse: self.terminal_inverse_video,
            },
        }
    }

    pub(crate) fn font_selection(&self) -> crate::font::metrics::RealizedFaceFontSelection<'_> {
        let family = if self.font_family.is_empty() {
            "monospace"
        } else {
            self.font_family.as_ref()
        };
        let selection = crate::font::metrics::RealizedFaceFontSelection::new(
            family,
            self.font_weight,
            self.font_slant.is_italic(),
            self.font_size.max(1.0),
        )
        .with_foundry(self.font_foundry.as_deref())
        .with_fontset_name(self.font_fontset.as_deref())
        .with_preferred_charset(self.preferred_charset)
        .with_slant(self.font_slant)
        .with_width(self.font_width);
        if self.face_id == 0 {
            // GNU `realize_default_face` (`src/xfaces.c:6025`) gives the
            // default face `FRAME_FONT`: its primary pixel size is already the
            // opened size, while fontset fallbacks still open fresh through
            // `font_open_for_lface` (`src/fontset.c:668`).
            selection.with_opened_frame_font_px(crate::font::metrics::OpenedPx::from_opened_object(
                self.font_size.max(1.0),
            ))
        } else {
            selection
        }
    }

    fn apply_neo_face_font_style(&mut self, face: &NeoFace) {
        if let Some(family) = face.family_runtime_string_shared() {
            self.font_family = family;
        }
        if let Some(foundry) = face
            .foundry
            .as_ref()
            .and_then(|value| value.as_lisp_string())
            .map(|value| neovm_core::emacs_core::emacs_char::to_utf8_lossy(value.as_bytes()))
            .filter(|value| !value.is_empty())
        {
            self.font_foundry = Some(std::sync::Arc::from(foundry));
        }
        if face.fontset.is_some() {
            // A non-None `face.fontset` overrides any inherited fontset:
            // string names set the base fontset, while `'reset` clears back
            // to `None` (default fontset) per GNU `merge_face_vectors` +
            // `face_fontset`.
            self.font_fontset = face
                .fontset_runtime_string_shared()
                .filter(|value| !value.is_empty());
        }
        if let Some(weight) = face.weight {
            self.font_weight = weight.css_weight();
        }
        if let Some(slant) = face.slant {
            self.font_slant = slant;
        }
        if let Some(width) = face.width {
            self.font_width = width;
        }
    }

    fn require_generic_tty_lookup(&mut self) {
        self.canonical_tty_role = None;
        self.tty_space_identity = TtySpaceIdentity::Unknown;
    }

    fn project_generic_tty_identity(
        &mut self,
        evaluator: &Context,
        frame_id: FrameId,
        attributes: &NeoFace,
    ) {
        use neovm_core::face::realization::CachedFaceSlot;
        self.tty_space_identity =
            match evaluator.cached_display_face_slot_for_frame(frame_id, attributes) {
                CachedFaceSlot::Unavailable => TtySpaceIdentity::Unknown,
                CachedFaceSlot::Default => TtySpaceIdentity::CanonicalDefault,
                CachedFaceSlot::NonDefault => TtySpaceIdentity::OtherRealized,
            };
    }

    fn sync_defaulted_decoration_colors(&mut self) {
        if self.underline_style != 0
            && self
                .defaulted_decorations
                .has(DefaultedDecorationColors::UNDERLINE_FG)
        {
            self.underline_color = self.fg;
        }
        if self.overline
            && self
                .defaulted_decorations
                .has(DefaultedDecorationColors::OVERLINE_FG)
        {
            self.overline_color = self.fg;
        }
        if self.strike_through
            && self
                .defaulted_decorations
                .has(DefaultedDecorationColors::STRIKE_THROUGH_FG)
        {
            self.strike_through_color = self.fg;
        }
        if self.box_type != 0 {
            if self
                .defaulted_decorations
                .has(DefaultedDecorationColors::BOX_FG)
            {
                self.box_color = self.fg;
            } else if self
                .defaulted_decorations
                .has(DefaultedDecorationColors::BOX_BG)
            {
                self.box_color = self.bg;
            }
        }
    }

    pub(crate) fn gui_distant_face_key(&self) -> Option<GuiDistantFaceKey> {
        let FaceColorState::Realized(color_attributes) = self.color_state else {
            return None;
        };
        if !color_attributes.has_distant_foreground() {
            return None;
        }
        let underline_explicit_color = (self.underline_style != 0
            && !self
                .defaulted_decorations
                .has(DefaultedDecorationColors::UNDERLINE_FG))
        .then_some(self.underline_color);
        let overline_explicit_color = (self.overline
            && !self
                .defaulted_decorations
                .has(DefaultedDecorationColors::OVERLINE_FG))
        .then_some(self.overline_color);
        let strike_through_explicit_color = (self.strike_through
            && !self
                .defaulted_decorations
                .has(DefaultedDecorationColors::STRIKE_THROUGH_FG))
        .then_some(self.strike_through_color);
        let box_explicit_color = (self.box_type != 0
            && !self
                .defaulted_decorations
                .has(DefaultedDecorationColors::BOX_FG)
            && !self
                .defaulted_decorations
                .has(DefaultedDecorationColors::BOX_BG))
        .then_some(self.box_color);
        Some(GuiDistantFaceKey {
            color_attributes,
            font_family: self.font_family.clone(),
            font_foundry: self.font_foundry.clone(),
            font_fontset: self.font_fontset.clone(),
            font_weight: self.font_weight,
            font_slant: self.font_slant,
            font_width: self.font_width,
            font_size_bits: self.font_size.to_bits(),
            font_height_tenths: self.font_height_tenths,
            underline_style: self.underline_style,
            underline_position: self.underline_position,
            underline_explicit_color,
            strike_through: self.strike_through,
            strike_through_explicit_color,
            overline: self.overline,
            overline_explicit_color,
            box_type: self.box_type,
            box_explicit_color,
            box_line_width: self.box_line_width,
            extend: self.extend,
            overstrike: self.overstrike,
            stipple: self.stipple.clone(),
        })
    }

    pub(crate) fn gui_distant_realization(&self) -> Option<(GuiDistantFaceKey, bool)> {
        let applied = self.gui_distant_applied?;
        Some((self.gui_distant_face_key()?, applied))
    }

    fn reapply_gui_distant_decision(&mut self, use_distant: bool) {
        if self.gui_distant_applied == Some(use_distant) {
            return;
        }
        let FaceColorState::Realized(color_attributes) = self.color_state else {
            return;
        };
        color_attributes
            .realize_with_cached_distant(use_distant)
            .install(self);
        self.sync_defaulted_decoration_colors();
    }

    fn install_realized_tty_colors(&mut self, realized: &NeoFace) {
        // Read the retained pre-inverse channel state, never reverse-engineer
        // source colors from this face's already-inverted paint.
        FaceColorAttributes::from_base(self)
            .merge_terminal_realization(realized)
            .realize_terminal()
            .install(self);
        self.terminal_underline_color = realized
            .underline
            .enabled()
            .and_then(|underline| underline.color.as_ref())
            .and_then(|color| color.terminal);
        if let Some(underline) = realized.underline.enabled() {
            self.underline_color = underline
                .color
                .as_ref()
                .map(color_to_pixel)
                .unwrap_or(self.fg);
        }
    }

    fn retain_source_over(
        &mut self,
        resolver: &FaceResolver,
        base: &ResolvedFace,
        overlay: &NeoFace,
        overlay_identity: Option<&std::sync::Arc<NeoFace>>,
    ) {
        self.canonical_tty_role = None;
        self.tty_space_identity = TtySpaceIdentity::Unknown;
        let Some(source) = base.source_attributes.clone() else {
            return;
        };
        if let Some(identity) = overlay_identity
            && let Some(shared) = resolver.cached_composed_identity_over(&source, identity)
        {
            self.source_attributes = Some(shared);
            return;
        }
        if let Some(shared) = resolver.cached_composed_over(&source, overlay) {
            if let Some(identity) = overlay_identity {
                resolver.record_composed_identity_over(source, identity.clone(), shared.clone());
            }
            self.source_attributes = Some(shared);
            return;
        }
        let mut merged = source.attributes().merge(overlay);
        merged.inherit = None;
        merged.doc = None;
        let Some(shared) = resolver.shared_composed_source(merged, Some(&source)) else {
            self.source_attributes = None;
            return;
        };
        resolver.record_composed_over(source.clone(), overlay.clone(), shared.clone());
        if let Some(identity) = overlay_identity {
            resolver.record_composed_identity_over(source, identity.clone(), shared.clone());
        }
        self.source_attributes = Some(shared);
    }

    pub(crate) fn has_same_color_source(&self, other: &Self) -> bool {
        FaceColorAttributes::from_base(self) == FaceColorAttributes::from_base(other)
    }

    /// Identity fast path for repeated checkpoint probes: one interned
    /// composed source shared by allocation, plus the entry state that
    /// realization reads.
    ///
    /// GNU's frame face cache keys a realized face by its merged lface
    /// vector — `lookup_face` hashes and compares the lface, never the
    /// realized `struct face` (src/xfaces.c:5064-5075) — because every
    /// realized field is a deterministic function of that merged lface.
    /// Allocation identity of an interned source is the strict refinement of
    /// the same key: the source IS the merged content. Two fields escape
    /// that implication and carry their own comparison — `font_size` may
    /// fold a relative `:height` against different base faces, and
    /// `lisp_name` is assigned by the named-face resolver after interning.
    /// Faces without a retained source answer `false`; callers fall back to
    /// full equality.
    pub(crate) fn shares_resolved_identity(&self, other: &Self) -> bool {
        let (Some(left), Some(right)) = (&self.source_attributes, &other.source_attributes) else {
            return false;
        };
        std::sync::Arc::ptr_eq(left, right)
            && self.font_size == other.font_size
            && self.font_height_tenths == other.font_height_tenths
            && self.lisp_name == other.lisp_name
            && self.canonical_tty_role == other.canonical_tty_role
            && self.tty_space_identity == other.tty_space_identity
            && self.color_state == other.color_state
            && self.underline_color == other.underline_color
            && self.terminal_underline_color == other.terminal_underline_color
            && self.preferred_charset == other.preferred_charset
    }

    /// Typed view of this bridge-side face id. `ResolvedFace.face_id` stays a
    /// raw u32 (the neovm bridge boundary keeps raw reprs); this is THE
    /// conversion point where ids leave the bridge as [`FaceId`].
    pub(crate) fn display_face_id(&self) -> FaceId {
        FaceId::new(self.face_id)
    }

    /// Store a typed face id back into the raw bridge-side field.
    pub(crate) fn set_display_face_id(&mut self, id: FaceId) {
        self.face_id = id.get();
    }

    pub(crate) fn measured_char_width_px(&self) -> f32 {
        self.font_char_width
    }

    pub(crate) fn set_measured_char_width_px(&mut self, width: f32) {
        self.font_char_width = width;
    }

    /// Assign GNU's whole realized foreground from one realized colour.
    ///
    /// The pixel and the terminal index are two readings of the same
    /// `map_tty_color` result (src/xfaces.c:6620-6694), so they are assigned
    /// together and never separately -- a site that set one and forgot the
    /// other would put the writer back to guessing an index from RGB.
    fn set_foreground(&mut self, color: &NeoColor) {
        self.canonical_tty_role = None;
        self.tty_space_identity = TtySpaceIdentity::Unknown;
        self.fg = color_to_pixel(color);
        self.terminal_fg = color.terminal;
        self.use_default_foreground = false;
    }

    /// Assign GNU's whole realized background from one realized colour.
    fn set_background(&mut self, color: &NeoColor) {
        self.canonical_tty_role = None;
        self.tty_space_identity = TtySpaceIdentity::Unknown;
        self.bg = color_to_pixel(color);
        self.terminal_bg = color.terminal;
        self.use_default_background = false;
    }

    /// The frame's fallback foreground, used when the default face specifies
    /// none.  It never came from `tty-color-desc`, so it carries no terminal
    /// colour: GNU's `FACE_TTY_DEFAULT_FG_COLOR`, which `turn_on_face` emits
    /// no colour for at all.
    fn set_frame_default_foreground(&mut self, pixel: u32) {
        self.canonical_tty_role = None;
        self.tty_space_identity = TtySpaceIdentity::Unknown;
        self.fg = pixel;
        self.terminal_fg = None;
        self.use_default_foreground = true;
    }

    /// The frame's fallback background; see
    /// [`Self::set_frame_default_foreground`].
    fn set_frame_default_background(&mut self, pixel: u32) {
        self.canonical_tty_role = None;
        self.tty_space_identity = TtySpaceIdentity::Unknown;
        self.bg = pixel;
        self.terminal_bg = None;
        self.use_default_background = true;
    }
}

// ---------------------------------------------------------------------------
// FaceResolver
// ---------------------------------------------------------------------------

/// Outcome of testing whether a face-spec list is a GNU
/// `(:filtered FILTER SPEC)` form and, if so, whether FILTER matches.
enum FilteredFaceSpec {
    /// Not a `:filtered` form at all — the caller handles `items` as an inline
    /// face plist or a list of face specs.
    NotFiltered,
    /// A `:filtered` form whose FILTER did NOT match (or is malformed). The
    /// wrapped SPEC must be DROPPED — contribute no attributes — never
    /// re-interpreted as an inline plist. GNU `evaluate_face_filter` returns
    /// false here and the spec is skipped.
    Rejected,
    /// A `:filtered` form whose FILTER matched — the caller recurses into the
    /// unwrapped SPEC.
    Matched(Vec<Value>),
}

/// One source in GNU's `face_at_buffer_position` merge order.
///
/// Keeping text and overlay sources distinct makes the ordering contract
/// explicit at call sites: the text property is lower precedence, followed by
/// overlays in ascending `sort_overlays` order.
#[derive(Clone, Copy, Debug)]
enum OrderedFaceSource {
    TextProperty(Value),
    Overlay(Value),
}

/// Logical face sources which must be merged before terminal realization.
///
/// GNU accumulates all lface attributes first and calls `lookup_face` once.
/// In particular, `:inverse-video` is not applied between the text property
/// and an overlay.  This type prevents those sources from being passed around
/// as an already-realized [`ResolvedFace`] chain.
#[derive(Clone, Debug, Default)]
enum OrderedFaceSourceList {
    #[default]
    Empty,
    One(OrderedFaceSource),
    Two([OrderedFaceSource; 2]),
    Many(Vec<OrderedFaceSource>),
}

impl OrderedFaceSourceList {
    #[inline]
    fn as_slice(&self) -> &[OrderedFaceSource] {
        match self {
            Self::Empty => &[],
            Self::One(one) => std::slice::from_ref(one),
            Self::Two(two) => two.as_slice(),
            Self::Many(many) => many.as_slice(),
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.as_slice().len()
    }

    #[inline]
    fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct OrderedFaceSources {
    sources: OrderedFaceSourceList,
    overlay_presence: OverlayPresence,
}

impl OrderedFaceSources {
    pub(crate) fn from_text_and_overlays(
        text_property: Option<Value>,
        overlays_ascending: Vec<Value>,
    ) -> Self {
        let overlay_presence = if overlays_ascending.is_empty() {
            OverlayPresence::Absent
        } else {
            OverlayPresence::Present
        };
        let text_source = text_property
            .filter(|value| !value.is_nil())
            .map(OrderedFaceSource::TextProperty);
        let sources = match (text_source, overlays_ascending.len()) {
            (None, 0) => OrderedFaceSourceList::Empty,
            (Some(text), 0) => OrderedFaceSourceList::One(text),
            (None, 1) => {
                OrderedFaceSourceList::One(OrderedFaceSource::Overlay(overlays_ascending[0]))
            }
            (Some(text), 1) => OrderedFaceSourceList::Two([
                text,
                OrderedFaceSource::Overlay(overlays_ascending[0]),
            ]),
            (None, 2) => OrderedFaceSourceList::Two([
                OrderedFaceSource::Overlay(overlays_ascending[0]),
                OrderedFaceSource::Overlay(overlays_ascending[1]),
            ]),
            (text, overlay_len) => {
                let mut vec = Vec::with_capacity(usize::from(text.is_some()) + overlay_len);
                if let Some(text) = text {
                    vec.push(text);
                }
                vec.extend(
                    overlays_ascending
                        .into_iter()
                        .map(OrderedFaceSource::Overlay),
                );
                OrderedFaceSourceList::Many(vec)
            }
        };
        Self {
            sources,
            overlay_presence,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        match self.overlay_presence {
            OverlayPresence::Absent => self.sources.is_empty(),
            OverlayPresence::Present => false,
        }
    }

    pub(crate) fn single_value(&self) -> Option<Value> {
        if self.sources.len() == 1 {
            self.values().next()
        } else {
            None
        }
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = Value> + '_ {
        self.sources.as_slice().iter().map(|source| match source {
            OrderedFaceSource::TextProperty(value) | OrderedFaceSource::Overlay(value) => *value,
        })
    }
}

/// One resolved face source: its logical attributes plus, when the source is
/// a single named face folded in this resolver, the shared specification it
/// was folded into. The identity lets a repeated composition be recognized by
/// pointer equality instead of re-digesting the content.
struct FaceSpecContribution {
    face: NeoFace,
    identity: Option<std::sync::Arc<NeoFace>>,
}

impl FaceSpecContribution {
    fn anonymous(face: NeoFace) -> Self {
        Self {
            face,
            identity: None,
        }
    }
}

/// Accumulates GNU lface attributes without realizing colors or decorations.
///
/// `ResolvedFace` is deliberately absent from the stored state.  Consequently
/// inverse-video, distant-foreground, and terminal-default color mapping can
/// only run in [`Self::realize`], after every source has contributed.
#[derive(Default)]
struct UnresolvedFaceComposition {
    attributes: Option<NeoFace>,
    identity: Option<std::sync::Arc<NeoFace>>,
}

/// GNU's face merger reports invalid references only at the display-property
/// boundary.  Once a valid named face has been entered, its remapping and
/// stored `:inherit` graph are merged with `err_msgs=false`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FaceReferenceDiagnostics {
    Report,
    Suppress,
}

impl UnresolvedFaceComposition {
    /// The identity survives only a single-source composition; once a second
    /// source merges in, the accumulated attributes no longer equal any one
    /// shared specification.
    fn merge_ided(&mut self, contribution: FaceSpecContribution) {
        match self.attributes.take() {
            Some(attributes) => {
                self.attributes = Some(attributes.merge(&contribution.face));
                self.identity = None;
            }
            None => {
                self.attributes = Some(contribution.face);
                self.identity = contribution.identity;
            }
        }
    }

    fn merge_optional(&mut self, contribution: Option<FaceSpecContribution>) {
        if let Some(contribution) = contribution {
            self.merge_ided(contribution);
        }
    }

    /// One owner for GNU's generic lookup identity, including faceless overlays.
    #[inline]
    fn realize_sources(
        self,
        resolver: &FaceResolver,
        base: &ResolvedFace,
        sources: &OrderedFaceSources,
    ) -> Option<ResolvedFace> {
        if sources.is_empty() {
            return None;
        }
        // A bound TTY has a distinct slot even when no source adds attributes.
        // GUI/unbound resolution retains the inherited face in that case.
        let mut resolved = self
            .realize(resolver, base)
            .or_else(|| resolver.has_tty_realization().then(|| base.clone()))?;
        resolved.require_generic_tty_lookup();
        Some(resolved)
    }

    fn realize(self, resolver: &FaceResolver, base: &ResolvedFace) -> Option<ResolvedFace> {
        self.attributes.map(|attributes| {
            resolver.apply_specified_face_over(base, &attributes, self.identity.as_ref())
        })
    }
}

/// One real-TTY source snapshot, captured only after core initialized its
/// frame cache. Every face-source invalidation advances the global counter;
/// equal generations therefore need no frame-table identity lookup. A change
/// on another frame may retag this source without invalidating its identity.
/// This immutable token belongs to the resolver's exclusive owning mutator.
#[derive(Clone, Copy)]
struct BoundTtyFaceSource {
    frame_id: FrameId,
    generation: u64,
}

impl BoundTtyFaceSource {
    #[inline]
    fn is_current(self, evaluator: &Context, table: &FaceTable) -> bool {
        self.generation == evaluator.face_change_count()
            || evaluator.display_face_source_table_is_current(self.frame_id, table)
    }
}

enum FaceRealizationSource {
    MergeOverDefault,
    Complete(std::sync::Arc<RootedFace>),
}

/// A render-local capability for pure resolution plus optional cold-entry
/// observation. Ordinary rendering uses FaceResolver itself, so its existing
/// one-pointer services borrow and empty observation specialize unchanged.
pub(crate) trait FaceServices {
    fn resolver(&self) -> &FaceResolver;
    fn realize_for_display(&self, face: &mut ResolvedFace, evaluator: &mut Context);

    /// Compute the colors FACE has on the display that shows it.
    fn realized_for_display(
        &self,
        mut face: ResolvedFace,
        evaluator: &mut Context,
    ) -> DisplayRealizedFace {
        self.realize_for_display(&mut face, evaluator);
        DisplayRealizedFace(face)
    }
}

/// A face whose colors were computed for the display that shows it.
///
/// On a terminal a [`ResolvedFace`] with a color of its own has no terminal
/// color until `tty-color-desc` was asked for it; drawn before that, it loses
/// the color. GNU has no such state: `lookup_basic_face` (src/xfaces.c) always
/// returns a realized face. Only [`FaceServices::realized_for_display`] makes
/// this type, so a face that needs it cannot be drawn unrealized.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DisplayRealizedFace(ResolvedFace);

impl DisplayRealizedFace {
    /// A face of a test without an evaluator to realize it.
    #[cfg(test)]
    pub(crate) fn for_test(face: ResolvedFace) -> Self {
        Self(face)
    }
}

impl std::ops::Deref for DisplayRealizedFace {
    type Target = ResolvedFace;

    fn deref(&self) -> &ResolvedFace {
        &self.0
    }
}

trait ColdFaceEntryObserver {
    fn before_entry(&self);
}

struct NoColdFaceEntryObserver;
impl ColdFaceEntryObserver for NoColdFaceEntryObserver {
    #[inline]
    fn before_entry(&self) {}
}

impl ColdFaceEntryObserver for std::cell::Cell<bool> {
    #[inline]
    fn before_entry(&self) {
        self.set(true);
    }
}

/// This borrowed capability is created only for an actual synchronous Rows
/// producer. The sticky Cell outlives every physical retry of that producer.
pub(crate) struct ObservedFaceServices<'a> {
    resolver: &'a FaceResolver,
    cold_entry: &'a std::cell::Cell<bool>,
}

impl<'a> ObservedFaceServices<'a> {
    pub(crate) fn new(resolver: &'a FaceResolver, cold_entry: &'a std::cell::Cell<bool>) -> Self {
        Self {
            resolver,
            cold_entry,
        }
    }
}

impl FaceServices for ObservedFaceServices<'_> {
    fn resolver(&self) -> &FaceResolver {
        self.resolver
    }

    fn realize_for_display(&self, face: &mut ResolvedFace, evaluator: &mut Context) {
        // Pending hook flow must keep the original placeholder behavior. In
        // the quiescent case a native warm lookup cannot enter user Lisp.
        if !evaluator.redisplay_hook_flow_pending()
            && self.resolver.realize_cached_for_display(face, evaluator)
        {
            return;
        }
        self.resolver
            .realize_with_cold_observer(face, evaluator, self.cold_entry);
    }
}

impl FaceServices for FaceResolver {
    #[inline]
    fn resolver(&self) -> &FaceResolver {
        self
    }

    #[inline]
    fn realize_for_display(&self, face: &mut ResolvedFace, evaluator: &mut Context) {
        FaceResolver::realize_for_display(self, face, evaluator);
    }
}

/// Resolves face attributes at buffer positions using the neovm-core
/// `FaceTable`, text properties, and overlays.
///
/// Replaces the C FFI `face_at_buffer_position()` path for the pure-Rust
/// backend.
pub struct FaceResolver {
    face_table: FaceDefinitions,
    /// The frame's realized default face. Shared with [`TtyRealizationPin`] so
    /// a redisplay that re-adopts the previous realization bumps a refcount
    /// instead of copying the face (GNU keeps realized faces on the frame and
    /// redisplays reference them, src/xfaces.c:3098-3105). Clone-on-write only
    /// where a backend installs newly opened font metrics.
    default_face: std::sync::Arc<ResolvedFace>,
    /// Frame ownership is supplied by production layout. Unit resolvers have
    /// no evaluator capability and remain pure. No evaluator or Lisp state is
    /// retained here or in thread-local storage.
    tty_face_source: Option<BoundTtyFaceSource>,
    /// Only real TTY bindings need the large enum-indexed basic projection.
    /// Unbound/default-off/GUI resolvers retain one empty pointer-sized option.
    /// Shared with the realization pin for the same reason as [`Self::default_face`].
    realized_basic_faces:
        Option<std::sync::Arc<enum_map::EnumMap<BasicFace, Option<ResolvedFace>>>>,
    /// Window system in use: `None` for TTY, `Some("x")` for X11,
    /// `Some("wayland")` for Wayland, etc.  Used to evaluate
    /// `:filtered` face spec predicates.
    window_system: Option<String>,
    /// The window-parameters `(PARAM . VALUE)` alist of the window whose faces
    /// are currently being resolved. Set per-window (see
    /// `set_current_window_parameters`) so the GNU `(:window PARAM VALUE)`
    /// `:filtered` face predicate can match — the `FaceResolver` is created
    /// once per frame and shared `&` across windows, so this is interior
    /// mutability updated at each window boundary rather than a constructor arg.
    /// Empty for frame chrome / TTY / any non-window context, matching GNU's
    /// "no window ⇒ filter fails".
    current_window_parameters: std::cell::RefCell<Vec<(Value, Value)>>,
    /// Numeric id of the window whose faces are currently being resolved, or
    /// `None` for frame chrome / TTY / any non-window context. Set per-window
    /// alongside [`set_current_window_parameters`]. Used to honor an overlay's
    /// `window` property: GNU restricts such an overlay (e.g. hl-line with a
    /// non-sticky flag, which sets `window` to the selected window) to that one
    /// window, so the same buffer shown in two windows highlights only the
    /// selected one — see the overlay-face loop in `face_at_pos`.
    current_window_id: std::cell::Cell<Option<u64>>,
    /// Diagnostics produced while merging buffer face references. Layout can
    /// retry speculatively, so the resolver records them without mutating the
    /// evaluator; the engine logs only the accepted attempt.
    invalid_face_references: std::cell::RefCell<Vec<String>>,
    /// One shared [`RootedFace`] per distinct composed source, so repeated
    /// compositions of the same logical face compare by `Arc` identity in
    /// every downstream probe, the way GNU's merged lface vectors compare by
    /// EQ on shared slots (src/xfaces.c:4483-4497). Content-keyed: an entry
    /// is a function of its merged attributes, never of their provenance, so
    /// the cache cannot go stale against this resolver's immutable table
    /// snapshot; the cap bounds churning inline-plist faces.
    ///
    /// Held behind an `Rc` shared with the engine: a resolver lives for one
    /// redisplay transaction, but its folded named specifications and merged
    /// sources stay valid for as long as the face table snapshot does — GNU
    /// keeps a frame's whole face cache across redisplays and frees it only
    /// when a definition changes (`face_change`, src/xfaces.c:3098-3105).
    composed_sources: std::rc::Rc<std::cell::RefCell<ComposedSourceCache>>,
    font_sizing: FontSizing,
    frame_font_domain: FrameFontDomain,
    /// Frame-scoped snapshot of Lisp `face-near-same-color-threshold`
    /// (`src/xfaces.c:1417-1425, 7737-7749`).
    near_same_color_threshold: i64,
    /// Committed per-frame `:distant-foreground` swap verdicts for the current
    /// `FaceEpoch`, mirroring GNU's `FRAME_FACE_CACHE(f)` (`lookup_face`,
    /// `src/xfaces.c:5064-5093`). Empty for standalone/unit resolvers or after
    /// `(clear-face-cache)` / `face_change`.
    committed_gui_distant_cache: std::sync::Arc<GuiDistantPaintCache>,
    /// Frame-scoped GC-free snapshot of `font-encoding-charset-alist`
    /// (`src/fontset.c:991-1003`) used for chrome/string display sources and
    /// live buffers that have no buffer-local `LayoutVar::FontEncodingCharsetAlist`
    /// override.
    font_encoding_charset_alist: std::sync::Arc<
        [(
            neovm_core::emacs_core::SymId,
            Option<neovm_core::emacs_core::SymId>,
        )],
    >,
    /// True when the `default` face itself specified both foreground and
    /// background colors, so constructor fallback colors never affect resolution.
    has_explicit_default_colors: bool,
}

/// RAII scope guard that binds a window's filter parameters and window id on a
/// [`FaceResolver`] and unconditionally clears both on drop.
///
/// Clearing on drop guarantees that neither stale `:window` filter parameters
/// nor transient Lisp `Value`s can leak across windows or survive when a GUI
/// `FaceResolver` is parked across layout passes.
#[must_use = "WindowFaceResolverScope resets window filter state on drop"]
pub(crate) struct WindowFaceResolverScope<'a> {
    resolver: &'a FaceResolver,
}

impl Drop for WindowFaceResolverScope<'_> {
    fn drop(&mut self) {
        self.resolver.current_window_parameters.borrow_mut().clear();
        self.resolver.current_window_id.set(None);
    }
}

/// Shared-source interning for face compositions, mirroring GNU's face cache
/// keyed by the merged lface vector (`lookup_face`, src/xfaces.c:5064-5093).
#[derive(Default)]
struct ComposedSourceCache {
    /// Distinct merged sources by content digest.
    entries: rustc_hash::FxHashMap<u64, Vec<std::sync::Arc<RootedFace>>>,
    /// `base + overlay` compositions, so a repeated composition reuses its
    /// merged source without rebuilding it. The base is pinned by a weak
    /// reference: a freed base cannot match, and a live allocation cannot be
    /// confused with another face that later reuses its address.
    compositions: rustc_hash::FxHashMap<(usize, u64), Vec<ComposedOverlayEntry>>,
    /// `base + overlay` compositions keyed by allocation identity, GNU's
    /// `EQ`-first bucket verification (src/xfaces.c:4483-4497): both keys are
    /// pinned by weak references, so a hit is two pointer comparisons.
    identity_compositions: rustc_hash::FxHashMap<(usize, usize), Vec<IdentityComposedEntry>>,
    /// Fully folded overlay specifications per named face — GNU resolves a
    /// named face through the immutable `face_face` frame table every time
    /// (`get_lface_attributes`), which this resolver snapshots once, so the
    /// folded result is a function of the name. Buffer folds carry the
    /// identity of the `face-remapping-alist` object they ran against; see
    /// [`NamedSpecEntry`].
    named_specs: rustc_hash::FxHashMap<Box<str>, NamedSpecEntry>,
    len: usize,
    /// Routed-row speculation depth: insert methods journal their undo
    /// records while this is non-zero (see [`FaceCacheRewind`]). The route
    /// arms before its first face probe and rewinds on any refusal, so a
    /// refused row leaves the caches exactly as it found them.
    speculation_depth: u32,
    speculation_journal: Vec<FaceCacheRewind>,
}

/// One folded named-face specification plus the buffer-local
/// `face-remapping-alist` object it was folded against.
///
/// GNU re-runs its live remapping check on every lookup
/// (`merge_named_face`, src/xfaces.c:3269-3295): an `assq` for the face name
/// against the current alist, then the cached definition fold. The memo
/// keeps exactly that shape — the fold path re-runs the name's `assq` miss
/// check per lookup (a hit takes the remapping branch before the memo is
/// consulted), so the entry only has to record which alist OBJECT the fold
/// saw. Top-level lookups may instead consult the memo before the `assq`
/// (`resolve_buffer_named_face_overlay_spec_inner`): every recorded fold ran
/// with an empty remap stack, so its own `assq` miss is part of what the
/// entry encodes for that alist object. `setq`-replacing the alist (the only
/// mutation `face-remap.el` and
/// friends perform) produces a new list object, misses the recorded bits,
/// and re-folds. In-place splicing an entry for one of the fold's
/// *inherited* names is the one change an identity key cannot observe; the
/// pin's table snapshot has the same identity-implies-content trust for
/// `Rc::make_mut` storage. Pure table folds (`resolve_named_face_overlay_spec`)
/// never read the alist and are recorded under [`ALIST_INDEPENDENT`].
#[derive(Clone)]
struct NamedSpecEntry {
    shared: std::sync::Arc<NeoFace>,
    alist_bits: usize,
}

/// Recorded for folds that never consulted a buffer-local remapping alist.
const ALIST_INDEPENDENT: usize = usize::MAX;

struct ComposedOverlayEntry {
    base: std::sync::Weak<RootedFace>,
    overlay: NeoFace,
    merged: std::sync::Arc<RootedFace>,
}

struct IdentityComposedEntry {
    base: std::sync::Weak<RootedFace>,
    overlay: std::sync::Weak<NeoFace>,
    merged: std::sync::Arc<RootedFace>,
}

impl ComposedSourceCache {
    fn clear(&mut self) {
        self.entries.clear();
        self.compositions.clear();
        self.identity_compositions.clear();
        self.named_specs.clear();
        self.len = 0;
        // The wholesale reset only runs at speculation depth 0 (see the
        // insert methods), where the journal is already empty; clearing it
        // here keeps that invariant explicit rather than accidental.
        self.speculation_journal.clear();
    }

    /// Evict folded named-face entries that depended on a buffer-local
    /// `face-remapping-alist`. Those folds can embed Lisp `Value`s from the
    /// remapping alist (not `FaceTable`) and are keyed by raw `alist_bits`;
    /// clearing them across pass boundaries prevents GC ABA reuse from
    /// surfacing unrooted `Value`s while keeping pure `FaceTable` folds warm.
    fn evict_alist_dependent_named_specs(&mut self) {
        let before = self.named_specs.len();
        self.named_specs
            .retain(|_, entry| entry.alist_bits == 0 || entry.alist_bits == ALIST_INDEPENDENT);
        let removed = before.saturating_sub(self.named_specs.len());
        self.len = self.len.saturating_sub(removed);
    }
}

/// One undo record of a face-cache insert performed inside a speculative
/// routed-row attempt. GNU lets a retried display keep the faces it
/// realized — the frame face cache empties only on `face_change`
/// (src/xfaces.c:3098-3105) — but a routed row here must be INVISIBLE when
/// refused: the buffer pipeline re-renders it, and the attempt's cache
/// entries would otherwise change which later insert trips the wholesale
/// [`COMPOSED_SOURCE_CACHE_LIMIT`] reset or which paint a one-slot memo
/// still answers for. Records apply in reverse insertion order, so a
/// pushed entry is still the last of its bucket when its undo runs.
enum FaceCacheRewind {
    /// A realized terminal paint recorded beside its source; the previous
    /// slot contents are restored wholesale (the slot is one deep).
    TtyPaint {
        source: std::sync::Arc<RootedFace>,
        previous: Option<face_colors::TtyPaintMemo>,
    },
    /// An interned composed source appended to a digest bucket.
    ComposedEntry {
        hash: u64,
        pushed: std::sync::Arc<RootedFace>,
    },
    /// A content-keyed `base + overlay` composition.
    Composition {
        key: (usize, u64),
        pushed: std::sync::Arc<RootedFace>,
    },
    /// An identity-keyed `base + overlay` composition.
    IdentityComposition {
        key: (usize, usize),
        pushed: std::sync::Arc<RootedFace>,
    },
    /// A folded named-face specification; `previous` restores a replaced
    /// fold, or removes a fresh one.
    NamedSpec {
        name: Box<str>,
        previous: Option<NamedSpecEntry>,
    },
}

impl FaceCacheRewind {
    /// Undo the insert this record was journaled for. Bucket entries are
    /// matched by allocation identity, never by content: an equal-content
    /// entry from before the attempt must survive the rewind.
    fn apply(self, cache: &mut ComposedSourceCache) {
        let removed = match self {
            FaceCacheRewind::TtyPaint { source, previous } => {
                source.rewind_tty_paint(previous);
                return;
            }
            FaceCacheRewind::ComposedEntry { hash, pushed } => cache
                .entries
                .get_mut(&hash)
                .is_some_and(|bucket| remove_by_identity(bucket, &pushed, |entry| entry)),
            FaceCacheRewind::Composition { key, pushed } => cache
                .compositions
                .get_mut(&key)
                .is_some_and(|bucket| remove_by_identity(bucket, &pushed, |entry| &entry.merged)),
            FaceCacheRewind::IdentityComposition { key, pushed } => cache
                .identity_compositions
                .get_mut(&key)
                .is_some_and(|bucket| remove_by_identity(bucket, &pushed, |entry| &entry.merged)),
            FaceCacheRewind::NamedSpec { name, previous } => {
                match previous {
                    Some(entry) => cache.named_specs.insert(name, entry),
                    None => cache.named_specs.remove(&name),
                };
                // The insert always counted one entry, even when it replaced
                // a fold; the undo owes the same one back.
                true
            }
        };
        if removed {
            cache.len = cache.len.saturating_sub(1);
        }
    }
}

/// Drop `pushed` from `bucket` by allocation identity. Bucket order carries
/// no meaning (probes scan linearly), so a swap-remove is exact.
fn remove_by_identity<E>(
    bucket: &mut Vec<E>,
    pushed: &std::sync::Arc<RootedFace>,
    merged_of: impl Fn(&E) -> &std::sync::Arc<RootedFace>,
) -> bool {
    bucket
        .iter()
        .position(|entry| std::sync::Arc::ptr_eq(merged_of(entry), pushed))
        .is_some_and(|position| {
            bucket.swap_remove(position);
            true
        })
}

/// Marker of a face-cache speculation window handed back by
/// [`FaceResolver::arm_face_cache_speculation`]. Opaque by design: only the
/// resolver's accept/rewind pair consumes it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FaceCacheSpeculationMark {
    journal_len: usize,
}

/// Beyond this many distinct composed sources the cache resets wholesale: a
/// session composing thousands of distinct inline-plist faces keeps bounded
/// memory, and steady workloads stay far under the cap.
const COMPOSED_SOURCE_CACHE_LIMIT: usize = 4096;

/// Engine-side carry of one resolver's [`ComposedSourceCache`] across redisplay
/// transactions.
///
/// A resolver is rebuilt per transaction (twice when a TTY color callback
/// forces a mid-transaction refresh), and with it every folded named-face
/// specification and interned composed source used to be refolded from the
/// table on every keystroke. GNU instead keeps each frame's face cache across
/// redisplays and discards it only when a definition changes: `face_change` /
/// `f->face_change` (src/xfaces.c:349, src/xfaces.c:746), set by the
/// definition writers (src/xfaces.c:3098-3105). Entries are keyed by merged
/// content or by allocation identity, so only the folded named specifications
/// can go stale: [`ComposedSourcePin::apply_to`] adopts the cache across a
/// changed-table refresh after dropping those folds. A changed table is a
/// different snapshot by construction — evaluation mutates through
/// `Rc::make_mut`, which reallocates rather than disturb this pin.
pub(crate) struct ComposedSourcePin {
    table: FaceTable,
    cache: std::rc::Rc<std::cell::RefCell<ComposedSourceCache>>,
}

impl ComposedSourcePin {
    /// Hand the cache to `resolver`: wholesale when its table snapshot still
    /// matches the one this pin was folded against, otherwise with the folded
    /// named specifications dropped (see below).
    pub(crate) fn apply_to(&self, resolver: &mut FaceResolver) {
        if resolver.face_table.same_snapshot(&self.table) {
            self.cache.borrow_mut().evict_alist_dependent_named_specs();
            resolver.composed_sources = std::rc::Rc::clone(&self.cache);
            return;
        }
        // A definitions refresh re-derived at least one face, so this pin's
        // table snapshot is stale — but staleness is scoped. The folded named
        // specifications are functions of the OLD table's definitions and must
        // re-fold. The composition and identity entries are functions of their
        // inputs: their keys name the base allocation and the overlay content
        // or allocation, and an input the new table no longer produces simply
        // never probes again — a definition change cannot corrupt a hit,
        // because equal content realizes equal paint and unequal content
        // misses by key. Keeping them preserves the merged-source allocations,
        // so unchanged faces keep their source identity across the refresh,
        // GNU's lface vectors surviving a `face_change` that re-realizes only
        // what changed (src/xfaces.c:349, src/xfaces.c:3098-3105). Realized
        // terminal paint stays retirement-stamped by `face_change_count`.
        let mut cache = self.cache.borrow_mut();
        cache.len = cache.len.saturating_sub(cache.named_specs.len());
        cache.named_specs.clear();
        resolver.composed_sources = std::rc::Rc::clone(&self.cache);
    }
}

/// Engine-side carry of one resolver's realized terminal faces.
///
/// `prepare_tty_realization` re-derives the default and every basic face from
/// core's per-frame display cache, roots each source, and installs its
/// realized colors. A redisplay where no face definition changed needs none of
/// that work: GNU's realized faces survive on the frame until `face_change`
/// invalidates them (src/xfaces.c:3098-3105), and the binding generation —
/// the `face_change_count` at realization time — is that stamp here.
pub(crate) struct TtyRealizationPin {
    frame_id: FrameId,
    generation: u64,
    table: FaceTable,
    /// Shared handles to the frame's realized faces. The next transaction's
    /// resolver adopts these by refcount and re-pins the same allocations; a
    /// definition/table change misses this pin and rebuilds, which is exactly
    /// the existing invalidation boundary. Nothing is copied per redisplay.
    default_face: std::sync::Arc<ResolvedFace>,
    basic_faces: std::sync::Arc<enum_map::EnumMap<BasicFace, Option<ResolvedFace>>>,
}

/// GNU basic-face lookup has two realization outcomes.  A canonical lookup
/// keeps the fixed `enum face_id` slot.  A window-named lookup starts from the
/// frame's unremapped default, then may incorporate direct or inherited entries
/// from `face-remapping-alist`, so it needs a content-addressed dynamic slot.
/// Keeping the base in the variant name records GNU's non-obvious ordering:
/// start realization from the frame default, then apply remapping while walking
/// the named face and its `:inherit` graph.  Starting from an already-remapped
/// default would apply a `default` text scale twice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BufferBasicFaceLookup {
    Canonical(BasicFaceId),
    WindowNamedOverFrameDefault(BasicFaceId),
}

/// The DEFSYM spelling of each GNU basic face. `BasicFaceId::name` is a
/// fixed C-static name, so callers of the remapping interpreter resolve it
/// through the table instead of re-interning the spelling per row.
pub(crate) const fn basic_face_symbol(
    face: neomacs_display_protocol::face::BasicFaceId,
) -> WellKnown {
    use neomacs_display_protocol::face::BasicFaceId;
    match face {
        BasicFaceId::Default => WellKnown::Default,
        BasicFaceId::ModeLineActive => WellKnown::ModeLineActive,
        BasicFaceId::ModeLineInactive => WellKnown::ModeLineInactive,
        BasicFaceId::ToolBar => WellKnown::ToolBar,
        BasicFaceId::Fringe => WellKnown::Fringe,
        BasicFaceId::HeaderLineActive => WellKnown::HeaderLineActive,
        BasicFaceId::HeaderLineInactive => WellKnown::HeaderLineInactive,
        BasicFaceId::ScrollBar => WellKnown::ScrollBar,
        BasicFaceId::Border => WellKnown::Border,
        BasicFaceId::Cursor => WellKnown::Cursor,
        BasicFaceId::Mouse => WellKnown::Mouse,
        BasicFaceId::Menu => WellKnown::Menu,
        BasicFaceId::VerticalBorder => WellKnown::VerticalBorder,
        BasicFaceId::WindowDivider => WellKnown::WindowDivider,
        BasicFaceId::WindowDividerFirstPixel => WellKnown::WindowDividerFirstPixel,
        BasicFaceId::WindowDividerLastPixel => WellKnown::WindowDividerLastPixel,
        BasicFaceId::InternalBorder => WellKnown::InternalBorder,
        BasicFaceId::ChildFrameBorder => WellKnown::ChildFrameBorder,
        BasicFaceId::TabBar => WellKnown::TabBar,
        BasicFaceId::TabLine => WellKnown::TabLine,
    }
}

/// Basic-face id of this symbol object, compared by `SymId`.
///
/// GNU's face hash and `assq_no_quit` are EQ (`Fgethash`,
/// src/xfaces.c:2060-2075; `get_lface_attributes`, src/xfaces.c:2141).
/// The printed spelling is not the key: an uninterned `mode-line-active`
/// does not share `WellKnown::ModeLineActive`'s id.
fn basic_face_id_for_symbol_object(value: Value) -> Option<BasicFaceId> {
    let symbol = value.as_bare_symbol_id()?;
    BasicFaceId::VARIANTS
        .iter()
        .copied()
        .find(|&face| basic_face_symbol(face).id() == symbol)
}

/// Cache role for a basic-face id. `tab-line` has a fixed id and no
/// `BasicFace` role of that spelling (`tab-line-active` / `tab-line-inactive`
/// are the roles).
fn realized_basic_role(face_id: BasicFaceId) -> Option<BasicFace> {
    use BasicFace::*;
    Some(match face_id {
        BasicFaceId::Default => Default,
        BasicFaceId::ModeLineActive => ModeLineActive,
        BasicFaceId::ModeLineInactive => ModeLineInactive,
        BasicFaceId::ToolBar => ToolBar,
        BasicFaceId::Fringe => Fringe,
        BasicFaceId::HeaderLineActive => HeaderLineActive,
        BasicFaceId::HeaderLineInactive => HeaderLineInactive,
        BasicFaceId::ScrollBar => ScrollBar,
        BasicFaceId::Border => Border,
        BasicFaceId::Cursor => Cursor,
        BasicFaceId::Mouse => Mouse,
        BasicFaceId::Menu => Menu,
        BasicFaceId::VerticalBorder => VerticalBorder,
        BasicFaceId::WindowDivider => WindowDivider,
        BasicFaceId::WindowDividerFirstPixel => WindowDividerFirstPixel,
        BasicFaceId::WindowDividerLastPixel => WindowDividerLastPixel,
        BasicFaceId::InternalBorder => InternalBorder,
        BasicFaceId::ChildFrameBorder => ChildFrameBorder,
        BasicFaceId::TabBar => TabBar,
        BasicFaceId::TabLine => return None,
    })
}

/// Realized-cache role for the boot-time symbol object only.
///
/// `margin`, `tab-line-active`, and `tab-line-inactive` have no
/// `BasicFaceId`. The role is the static DEFSYM: `Qmargin`
/// (src/xdisp.c:38309, loaded at src/xfaces.c:5214, realized at 5982) and
/// `Qtab_line_inactive` / `Qtab_line_active` (src/xfaces.c:7541-7542,
/// loaded at 5198-5199, realized at 5980-5981). `lookup_interned` follows
/// the current obarray, so unintern + intern would give the role to the
/// new symbol and take it from the original.
fn basic_face_role_for_symbol_object(value: Value) -> Option<BasicFace> {
    if let Some(face_id) = basic_face_id_for_symbol_object(value) {
        return realized_basic_role(face_id);
    }
    let symbol = value.as_bare_symbol_id()?;
    if symbol == WellKnown::TabLineActive.id() {
        Some(BasicFace::TabLineActive)
    } else if symbol == WellKnown::TabLineInactive.id() {
        Some(BasicFace::TabLineInactive)
    } else if symbol == WellKnown::Margin.id() {
        Some(BasicFace::Margin)
    } else {
        None
    }
}

impl FaceResolver {
    fn resolve_face_height(
        &self,
        height: &FaceHeight,
        inherited_size: f32,
        inherited_tenths: Option<i32>,
    ) -> (f32, Option<i32>) {
        match height {
            FaceHeight::Absolute(tenths) => {
                let px = self.font_sizing.face_height_to_layout_pixels(*tenths);
                let candidate = FaceSizeCandidate::Absolute(px);
                let size = self
                    .frame_font_domain
                    .resolve_face_size(candidate, inherited_size);
                let resolved_tenths = if *tenths > 0 && px > 0.0 {
                    Some(*tenths)
                } else {
                    inherited_tenths
                };
                (size, resolved_tenths)
            }
            FaceHeight::Relative(factor) => {
                if matches!(self.frame_font_domain, FrameFontDomain::Graphic { .. })
                    && let Some(base_tenths) = inherited_tenths
                {
                    // GNU `merge_face_heights` (src/xfaces.c:2265):
                    // `make_fixnum (XFLOAT_DATA (from) * XFIXNUM (to))` truncates
                    // toward zero in tenths of a point before `POINT_TO_PIXEL`.
                    let merged_tenths = (*factor * f64::from(base_tenths)) as i32;
                    let candidate = FaceSizeCandidate::Relative(
                        self.font_sizing.face_height_to_layout_pixels(merged_tenths),
                    );
                    let size = self
                        .frame_font_domain
                        .resolve_face_size(candidate, inherited_size);
                    let resolved_tenths = if merged_tenths > 0 {
                        Some(merged_tenths)
                    } else {
                        inherited_tenths
                    };
                    return (size, resolved_tenths);
                }
                let candidate = FaceSizeCandidate::Relative(inherited_size * *factor as f32);
                let size = self
                    .frame_font_domain
                    .resolve_face_size(candidate, inherited_size);
                (size, None)
            }
        }
    }

    /// Commit the default font that the graphic backend actually opened.
    /// Every subsequently realized face then inherits from the same size that
    /// supplied frame geometry and will be sent to rasterization.
    pub(crate) fn retain_opened_default_font_size(&mut self, opened_size: GraphicFontSizePx) {
        // The realized default may be shared with the previous transaction's
        // pin; a backend font installation is the rare case that must fork it.
        let df = std::sync::Arc::make_mut(&mut self.default_face);
        let opened = opened_size.get();
        let tenths_match_opened = df.font_height_tenths.is_some_and(|tenths| {
            (self.font_sizing.face_height_to_layout_pixels(tenths) - opened).abs() < 0.5
        });
        if !tenths_match_opened {
            df.font_height_tenths = Some(
                self.font_sizing
                    .face_height_tenths_for_layout_pixels(opened.round().max(1.0) as u32),
            );
        }
        df.font_size = opened;
        self.frame_font_domain
            .retain_opened_graphic_size(opened_size);
    }

    pub(crate) fn is_window_system(&self) -> bool {
        self.window_system.is_some()
    }

    fn face_spec_is_plist(items: &[Value]) -> bool {
        match items.first() {
            Some(v) if v.is_bare_keyword() => true,
            Some(item) => item
                .as_bare_symbol_name()
                .is_some_and(|name| name.starts_with(':')),
            None => false,
        }
    }

    /// Create a resolver for work that runs no Lisp while the resolver lives.
    ///
    /// It clones the `FaceTable`, so it does not borrow from the `Context`, but
    /// only the live table keeps the cloned values. Redisplay runs Lisp and
    /// uses [`Self::with_definitions`] with rooted definitions.
    pub fn new(
        face_table: &FaceTable,
        default_fg: u32,
        default_bg: u32,
        default_font_size: f32,
        window_system: Option<String>,
    ) -> Self {
        Self::new_with_font_sizing(
            face_table,
            default_fg,
            default_bg,
            default_font_size,
            window_system,
            FontSizing::native_gui(),
        )
    }

    pub(crate) fn font_sizing(&self) -> FontSizing {
        self.font_sizing
    }

    pub fn new_with_font_sizing(
        face_table: &FaceTable,
        default_fg: u32,
        default_bg: u32,
        default_font_size: f32,
        window_system: Option<String>,
        font_sizing: FontSizing,
    ) -> Self {
        Self::with_definitions(
            FaceDefinitions::CallbackFree(face_table.clone()),
            default_fg,
            default_bg,
            default_font_size,
            window_system,
            font_sizing,
            FACE_NEAR_SAME_COLOR_THRESHOLD,
        )
    }

    pub(crate) fn with_definitions(
        definitions: FaceDefinitions,
        default_fg: u32,
        default_bg: u32,
        default_font_size: f32,
        window_system: Option<String>,
        font_sizing: FontSizing,
        near_same_color_threshold: i64,
    ) -> Self {
        let frame_font_domain =
            FrameFontDomain::for_frame(window_system.is_some(), default_font_size);
        let neo_default = FixedFace::Default.resolve(&definitions);
        let has_explicit_default_colors =
            neo_default.foreground.is_some() && neo_default.background.is_some();
        let mut df = ResolvedFace::default();
        df.frame_font = true;
        if let Some(color) = neo_default.foreground.as_ref() {
            df.set_foreground(color);
        } else {
            df.set_frame_default_foreground(default_fg);
        }
        if let Some(color) = neo_default.background.as_ref() {
            df.set_background(color);
        } else {
            df.set_frame_default_background(default_bg);
        }
        df.font_family = neomacs_display_protocol::face::empty_face_string();
        df.font_weight = FontWeight::NORMAL.css_weight();
        df.apply_neo_face_font_style(&neo_default);
        let (requested_default_size, default_height_tenths) = match &neo_default.height {
            Some(FaceHeight::Absolute(tenths)) if *tenths > 0 => {
                let px = font_sizing.face_height_to_layout_pixels(*tenths);
                (px, (px > 0.0).then_some(*tenths))
            }
            Some(FaceHeight::Absolute(tenths)) => {
                (font_sizing.face_height_to_layout_pixels(*tenths), None)
            }
            _ => (default_font_size, None),
        };
        df.font_size = frame_font_domain.resolve_face_size(
            FaceSizeCandidate::Absolute(requested_default_size),
            default_font_size,
        );
        df.font_height_tenths = default_height_tenths;
        df.extend = neo_default.extend.unwrap_or(false);
        df.overstrike = neo_default.overstrike;

        // Underline
        if let Some(ul) = neo_default.underline.enabled() {
            df.underline_style = underline_style_to_u8(&ul.style);
            df.underline_color = ul.color.as_ref().map(color_to_pixel).unwrap_or(0);
            df.terminal_underline_color = ul.color.as_ref().and_then(|color| color.terminal);
            df.defaulted_decorations
                .set(DefaultedDecorationColors::UNDERLINE_FG, ul.color.is_none());
        }
        // Overline
        if neo_default.overline == Some(true) {
            df.overline = true;
            df.defaulted_decorations.set(
                DefaultedDecorationColors::OVERLINE_FG,
                neo_default.overline_color.is_none(),
            );
        }
        // Strike-through
        if neo_default.strike_through == Some(true) {
            df.strike_through = true;
            df.defaulted_decorations.set(
                DefaultedDecorationColors::STRIKE_THROUGH_FG,
                neo_default.strike_through_color.is_none(),
            );
        }
        FaceColorAttributes::from_base(&df)
            .merge(&neo_default)
            .realize(near_same_color_threshold)
            .install(&mut df);
        apply_box_border(&mut df, &neo_default.box_border);

        Self {
            face_table: definitions,
            default_face: std::sync::Arc::new(df),
            tty_face_source: None,
            realized_basic_faces: None,
            window_system,
            current_window_parameters: std::cell::RefCell::new(Vec::new()),
            current_window_id: std::cell::Cell::new(None),
            invalid_face_references: std::cell::RefCell::new(Vec::new()),
            composed_sources: std::rc::Rc::new(std::cell::RefCell::default()),
            font_sizing,
            frame_font_domain,
            near_same_color_threshold,
            committed_gui_distant_cache: std::sync::Arc::default(),
            font_encoding_charset_alist: std::sync::Arc::from([]),
            has_explicit_default_colors,
        }
    }

    pub(crate) fn set_font_encoding_charset_alist_from_vars(&mut self, vars: VariableView<'_>) {
        let pairs = vars
            .value_without_buffer(
                neovm_core::emacs_core::eval::BufferlessAccess::ExplicitDefault,
                LayoutVar::FontEncodingCharsetAlist.sym_id(),
            )
            .map(neovm_core::emacs_core::fontset::parse_font_encoding_charset_alist)
            .unwrap_or_default();
        self.font_encoding_charset_alist = std::sync::Arc::from(pairs);
    }

    pub(crate) fn same_face_table(&self, table: &FaceTable) -> bool {
        self.face_table.same_snapshot(table)
    }

    pub(crate) fn matches_font_encoding_charset_alist_vars(&self, vars: VariableView<'_>) -> bool {
        match vars.value_without_buffer(
            neovm_core::emacs_core::eval::BufferlessAccess::ExplicitDefault,
            LayoutVar::FontEncodingCharsetAlist.sym_id(),
        ) {
            Some(alist) => {
                neovm_core::emacs_core::fontset::font_encoding_charset_alist_matches_pairs(
                    alist,
                    &self.font_encoding_charset_alist,
                )
            }
            None => self.font_encoding_charset_alist.is_empty(),
        }
    }

    /// True when this resolver is a pure GUI resolver with no TTY realization
    /// state, so it may safely be parked across frames once
    /// [`Self::reset_transient_window_state`] clears transient window values.
    pub(crate) fn is_parkable_gui_resolver(&self) -> bool {
        self.is_window_system()
            && self.tty_face_source.is_none()
            && self.realized_basic_faces.is_none()
    }

    /// Clear every per-window transient slot, diagnostic buffer, and
    /// `face-remapping-alist`-dependent named-face fold so zero transient or
    /// non-`FaceTable` Lisp `Value`s survive when parking across layout passes.
    pub(crate) fn reset_transient_window_state(&self) {
        self.current_window_parameters.borrow_mut().clear();
        self.current_window_id.set(None);
        self.invalid_face_references.borrow_mut().clear();
        self.composed_sources
            .borrow_mut()
            .evict_alist_dependent_named_specs();
    }

    /// O(1) reuse check when this resolver was just prepared by
    /// `realize_frame_fonts` in the same layout pass with no intervening Lisp.
    pub(crate) fn can_reuse_prepared_frame_resolver(&self, frame: &Frame) -> bool {
        !self.has_tty_realization()
            && self.has_explicit_default_colors
            && self.default_face.font_size.to_bits() == frame.font_pixel_size.to_bits()
            && self.current_window_parameters.borrow().is_empty()
            && self.current_window_id.get().is_none()
    }

    /// True when this prepared resolver produces identical `WindowParams` face
    /// resolutions to constructing a fresh resolver for `(face_table, frame,
    /// vars, font_sizing)`.
    pub(crate) fn can_reuse_for_window_params(
        &self,
        face_table: &FaceTable,
        frame: &Frame,
        vars: VariableView<'_>,
        font_sizing: FontSizing,
    ) -> bool {
        if self.has_tty_realization()
            || !self.has_explicit_default_colors
            || !self.same_face_table(face_table)
            || self.font_sizing != font_sizing
            || self.near_same_color_threshold != face_near_same_color_threshold_from_vars(vars)
            || !self.current_window_parameters.borrow().is_empty()
            || self.current_window_id.get().is_some()
        {
            return false;
        }
        let frame_ws = frame
            .effective_window_system()
            .and_then(|v| v.as_bare_symbol_name());
        if self.window_system.as_deref() != frame_ws {
            return false;
        }
        if self.default_face.font_size.to_bits() != frame.font_pixel_size.to_bits() {
            return false;
        }
        self.matches_font_encoding_charset_alist_vars(vars)
    }

    /// Resolve a `charset` text/overlay/category property value into a
    /// preferred fontset repertory charset, using `buffer_alist` when present
    /// (buffer-local or captured `LayoutBufferSnapshot` value) and falling
    /// back to the resolver's frame-level `font-encoding-charset-alist`
    /// snapshot (GNU `src/fontset.c:991-1003`).
    pub(crate) fn resolve_preferred_charset_prop(
        &self,
        buffer_alist: Option<Value>,
        prop: Value,
    ) -> Option<neovm_core::emacs_core::SymId> {
        match buffer_alist {
            Some(alist) => {
                neovm_core::emacs_core::fontset::preferred_charset_from_property_with_alist(
                    prop, alist,
                )
            }
            None => neovm_core::emacs_core::fontset::preferred_charset_from_property_with_pairs(
                prop,
                &self.font_encoding_charset_alist,
            ),
        }
    }

    pub(crate) fn attach_gui_distant_cache(&mut self, cache: std::sync::Arc<GuiDistantPaintCache>) {
        self.committed_gui_distant_cache = cache;
        if self.is_window_system() && !self.committed_gui_distant_cache.is_empty() {
            let mut df = (*self.default_face).clone();
            self.apply_cached_gui_distant_decision(&mut df);
            self.default_face = std::sync::Arc::new(df);
        }
    }

    pub(crate) fn gui_distant_cache(&self) -> &std::sync::Arc<GuiDistantPaintCache> {
        &self.committed_gui_distant_cache
    }

    fn apply_cached_gui_distant_decision(&self, rf: &mut ResolvedFace) {
        if !self.is_window_system() || self.committed_gui_distant_cache.is_empty() {
            return;
        }
        let Some(key) = rf.gui_distant_face_key() else {
            return;
        };
        let Some(&cached_use_distant) = self.committed_gui_distant_cache.get(&key) else {
            return;
        };
        rf.reapply_gui_distant_decision(cached_use_distant);
    }

    /// Bind the pure resolver to the real terminal frame. Basic-face colors
    /// were realized by core's GNU lifecycle; importing them is read-only and
    /// must not demand synthetic or missing basic names (notably tab-line).
    ///
    /// `previous` carries the last bound resolver's realized faces: when the
    /// frame, the `face_change_count` stamp, and the table snapshot all match,
    /// the realization is reused instead of re-derived — GNU keeps a frame's
    /// realized faces until a definition change invalidates them
    /// (src/xfaces.c:3098-3105).
    pub(crate) fn prepare_tty_realization(
        &mut self,
        frame_id: FrameId,
        evaluator: &mut Context,
        previous: Option<TtyRealizationPin>,
    ) {
        if !neovm_core::face::realization::enabled()
            || self.window_system.is_some()
            || !evaluator.frame_is_tty_face_target(frame_id)
        {
            return;
        }
        if let Err(error) = self.face_table.ensure_rooted(evaluator, frame_id) {
            tracing::error!(
                ?error,
                "terminal face definitions require an installed mutator heap"
            );
            return;
        }
        if let Some(pin) = previous
            && pin.frame_id == frame_id
            && pin.generation == evaluator.face_change_count()
            && self.face_table.same_snapshot(&pin.table)
            && pin.basic_faces[BasicFace::Default].is_some()
        {
            self.default_face = pin.default_face;
            self.tty_face_source = Some(BoundTtyFaceSource {
                frame_id,
                generation: pin.generation,
            });
            self.realized_basic_faces = Some(pin.basic_faces);
            return;
        }
        let Some((default_source, default_paint)) =
            evaluator.cached_basic_display_face_for_frame(frame_id, BasicFace::Default.name())
        else {
            return;
        };
        let rooted_default = match RootedFace::new(default_source.clone()) {
            Ok(source) => std::sync::Arc::new(source),
            Err(error) => {
                tracing::error!(
                    ?error,
                    "terminal face binding requires an installed mutator heap"
                );
                return;
            }
        };
        let mut default = self.realize_face_with_source(
            &default_source,
            FaceRealizationSource::Complete(rooted_default),
        );
        default.install_realized_tty_colors(&default_paint);
        default.canonical_tty_role = Some(BasicFace::Default);
        default.tty_space_identity = TtySpaceIdentity::CanonicalDefault;
        self.default_face = std::sync::Arc::new(default);
        self.tty_face_source = Some(BoundTtyFaceSource {
            frame_id,
            generation: evaluator.face_change_count(),
        });
        let mut named_default = (*self.default_face).clone();
        named_default.lisp_name = Some(std::sync::Arc::from(BasicFace::Default.name()));
        let mut basic_faces = Box::new(enum_map::EnumMap::default());
        basic_faces[BasicFace::Default] = Some(named_default);
        for name in neovm_core::face::realization::basic_face_names() {
            let Some(role) = BasicFace::from_name(name) else {
                continue;
            };
            if role == BasicFace::Default {
                continue;
            }
            let Some((source, paint)) =
                evaluator.cached_basic_display_face_for_frame(frame_id, name)
            else {
                continue;
            };
            let rooted_source = match RootedFace::with_base(
                source.clone(),
                self.default_face.source_attributes.as_deref(),
            ) {
                Ok(source) => std::sync::Arc::new(source),
                Err(error) => {
                    tracing::error!(
                        ?error,
                        "basic face source requires an installed mutator heap"
                    );
                    continue;
                }
            };
            let mut resolved = self
                .realize_face_with_source(&source, FaceRealizationSource::Complete(rooted_source));
            resolved.install_realized_tty_colors(&paint);
            resolved.canonical_tty_role = Some(role);
            resolved.tty_space_identity = if role == BasicFace::Default {
                TtySpaceIdentity::CanonicalDefault
            } else {
                TtySpaceIdentity::OtherRealized
            };
            resolved.lisp_name = Some(std::sync::Arc::from(name));
            resolved.face_id =
                BasicFaceId::from_name(name).map_or(BasicFaceId::SENTINEL, u32::from);
            basic_faces[role] = Some(resolved);
        }
        self.realized_basic_faces = Some(std::sync::Arc::from(basic_faces));
    }

    pub(crate) fn has_tty_realization(&self) -> bool {
        self.tty_face_source.is_some()
    }

    /// True when the resolver is either non-TTY or its bound TTY face source
    /// still matches the evaluator's live face definitions.
    #[inline]
    pub(crate) fn tty_face_source_is_current(&self, evaluator: &Context) -> bool {
        match self.tty_face_source {
            Some(source) => source.is_current(evaluator, &self.face_table),
            None => true,
        }
    }

    /// The realized terminal faces and their binding stamp, for the engine to
    /// carry into the next redisplay's resolver (see [`TtyRealizationPin`]).
    pub(crate) fn tty_realization_pin(&self) -> Option<TtyRealizationPin> {
        let bound = self.tty_face_source?;
        let basic_faces = self.realized_basic_faces.as_ref()?;
        Some(TtyRealizationPin {
            frame_id: bound.frame_id,
            generation: bound.generation,
            table: FaceTable::clone(&self.face_table),
            default_face: std::sync::Arc::clone(&self.default_face),
            basic_faces: std::sync::Arc::clone(basic_faces),
        })
    }

    /// The composed-source cache together with the face table snapshot it was
    /// folded against, so the engine can carry it to the next redisplay's
    /// resolver (see [`ComposedSourcePin`]).
    pub(crate) fn composed_source_pin(&self) -> ComposedSourcePin {
        ComposedSourcePin {
            table: FaceTable::clone(&self.face_table),
            cache: std::rc::Rc::clone(&self.composed_sources),
        }
    }

    /// A speculative row probe may consume an existing realization, but must
    /// never enter Lisp for a face the iterator has not reached yet.
    pub(crate) fn realize_cached_for_display(
        &self,
        face: &mut ResolvedFace,
        evaluator: &Context,
    ) -> bool {
        let Some(source) = self.tty_face_source else {
            return true;
        };
        if !source.is_current(evaluator, &self.face_table) {
            return false;
        }
        if face.canonical_tty_role.is_some() {
            return true;
        }
        let frame_id = source.frame_id;
        let Some(attributes) = face.source_attributes.clone() else {
            return true;
        };
        if let Some(paint) =
            self.cached_tty_paint(face, &attributes, frame_id, evaluator.face_change_count())
        {
            paint.install(face);
            face.project_generic_tty_identity(evaluator, frame_id, attributes.attributes());
            return true;
        }
        let Some(realized) =
            evaluator.cached_display_face_for_frame(frame_id, attributes.attributes())
        else {
            return false;
        };
        // The memo must answer probes of the UNREALIZED entry state, so the
        // key is read before the install writes realized colors into `face`.
        let probe_key = TtyPaintKey::of(face);
        face.install_realized_tty_colors(&realized);
        face.project_generic_tty_identity(evaluator, frame_id, attributes.attributes());
        self.record_tty_paint(
            probe_key,
            face,
            attributes,
            frame_id,
            evaluator.face_change_count(),
        );
        true
    }

    pub(crate) fn realize_for_display(&self, face: &mut ResolvedFace, evaluator: &mut Context) {
        self.realize_with_cold_observer(face, evaluator, &NoColdFaceEntryObserver);
    }

    #[inline]
    fn realize_with_cold_observer<O: ColdFaceEntryObserver>(
        &self,
        face: &mut ResolvedFace,
        evaluator: &mut Context,
        observer: &O,
    ) {
        if let Some(source) = self.tty_face_source
            && source.is_current(evaluator, &self.face_table)
        {
            if face.canonical_tty_role.is_some() {
                return;
            }
            // A prior color callback may have replaced this frame's source
            // definitions, including through nested redisplay. Leave temporary
            // paint alone until the transaction rejects/restarts; entering Lisp
            // here would realize a later glyph from obsolete source attributes.
            let Some(attributes) = face.source_attributes.clone() else {
                return;
            };
            if let Some(paint) = self.cached_tty_paint(
                face,
                &attributes,
                source.frame_id,
                evaluator.face_change_count(),
            ) {
                paint.install(face);
                face.project_generic_tty_identity(
                    evaluator,
                    source.frame_id,
                    attributes.attributes(),
                );
                return;
            }
            // Observe the actual demand entry, including pending/error/no-
            // insertion returns. Cache journals record only later successes.
            observer.before_entry();
            let realized =
                evaluator.realize_display_face_for_frame(source.frame_id, attributes.attributes());
            // See realize_cached_for_display: the memo key is the
            // pre-realization entry state the next probe arrives in.
            let probe_key = TtyPaintKey::of(face);
            face.install_realized_tty_colors(&realized);
            // A deferred or in-flight hook flow realized against a placeholder
            // (`realize_display_face_for_frame` returns the source unchanged);
            // such paint is transactional and must not seed the memo.
            if !evaluator.redisplay_hook_flow_pending() {
                face.project_generic_tty_identity(
                    evaluator,
                    source.frame_id,
                    attributes.attributes(),
                );
                self.record_tty_paint(
                    probe_key,
                    face,
                    attributes,
                    source.frame_id,
                    evaluator.face_change_count(),
                );
            } else {
                face.tty_space_identity = TtySpaceIdentity::Unknown;
            }
        }
    }

    /// A bound TTY lifecycle retains plist strings until the complete lface
    /// reaches the evaluator; no palette approximation can replace a callback.
    fn plist_palette(&self) -> Option<&neomacs_display_protocol::TtyPalette> {
        if self.has_tty_realization() {
            None
        } else {
            self.face_table.tty_palette()
        }
    }

    /// Discard diagnostics from a speculative frame-layout attempt.
    pub(crate) fn clear_diagnostics(&self) {
        self.invalid_face_references.borrow_mut().clear();
    }

    /// Drain invalid named face references from the accepted layout attempt.
    pub(crate) fn take_invalid_face_references(&self) -> Vec<String> {
        self.invalid_face_references.take()
    }

    /// Begin journaling this resolver's face-cache inserts for a speculative
    /// routed-row attempt. While the window is open every insert appends an
    /// undo record; [`Self::rewind_face_cache_speculation`] restores the
    /// caches to this point so a refused row leaves no face-cache side
    /// effects visible, and [`Self::accept_face_cache_speculation`] keeps
    /// what a routed row earned. The journal rides the shared composed-source
    /// cache, so it survives a mid-attempt resolver refresh unchanged. A Lisp
    /// color callback that runs a nested layout inside the window journals
    /// those inserts too; undoing them is safe because every cache here is a
    /// pure function of its inputs — the nested layout's published state
    /// never reads the memo back through this journal.
    pub(crate) fn arm_face_cache_speculation(&self) -> FaceCacheSpeculationMark {
        let mut cache = self.composed_sources.borrow_mut();
        cache.speculation_depth += 1;
        FaceCacheSpeculationMark {
            journal_len: cache.speculation_journal.len(),
        }
    }

    /// Close a speculation window whose row routed: the inserts stay, their
    /// undo records go.
    pub(crate) fn accept_face_cache_speculation(&self, mark: FaceCacheSpeculationMark) {
        let mut cache = self.composed_sources.borrow_mut();
        cache.speculation_depth = cache.speculation_depth.saturating_sub(1);
        cache.speculation_journal.truncate(mark.journal_len);
    }

    /// Close a speculation window whose row was refused: undo its inserts in
    /// reverse order. Records apply newest-first, so a pushed bucket entry is
    /// still the last of its bucket when its undo runs.
    pub(crate) fn rewind_face_cache_speculation(&self, mark: FaceCacheSpeculationMark) {
        let mut cache = self.composed_sources.borrow_mut();
        cache.speculation_depth = cache.speculation_depth.saturating_sub(1);
        while cache.speculation_journal.len() > mark.journal_len {
            let Some(undo) = cache.speculation_journal.pop() else {
                break;
            };
            undo.apply(&mut cache);
        }
    }

    /// Point the resolver at the window whose faces are about to be resolved,
    /// so a `(:window PARAM VALUE)` `:filtered` predicate can consult that
    /// window's parameters. Call at each window boundary (and with an empty
    /// alist for frame chrome / non-window contexts). GNU threads the window
    /// `w` into `evaluate_face_filter`; the resolver being frame-shared and
    /// used behind `&`, this is the equivalent interior-mutable hook.
    pub fn set_current_window_parameters(&self, params: Vec<(Value, Value)>) {
        self.current_window_parameters.replace(params);
    }

    /// Point the resolver at the window whose faces are about to be resolved so
    /// an overlay's `window` property can be honored (a windowed overlay applies
    /// only in its window). `None` for frame chrome / non-window contexts, which
    /// then applies every overlay (matching GNU's "no window ⇒ unrestricted").
    /// Call at each window boundary alongside `set_current_window_parameters`.
    pub fn set_current_window_id(&self, window_id: Option<u64>) {
        self.current_window_id.set(window_id);
    }

    /// Bind window-scoped face filter state for the duration of one window
    /// layout pass; automatically resets `current_window_parameters` and
    /// `current_window_id` on drop so transient Lisp `Value`s can never escape
    /// the window scope or leak into a parked resolver.
    pub(crate) fn enter_window_scope(
        &self,
        params: Vec<(Value, Value)>,
        window_id: Option<u64>,
    ) -> WindowFaceResolverScope<'_> {
        self.set_current_window_parameters(params);
        self.set_current_window_id(window_id);
        WindowFaceResolverScope { resolver: self }
    }

    /// The window whose faces are currently being resolved (see
    /// [`set_current_window_id`](Self::set_current_window_id)); `None` for
    /// frame chrome / TTY / non-window contexts.
    pub(crate) fn current_window_id(&self) -> Option<u64> {
        self.current_window_id.get()
    }

    /// Return a reference to the resolved default face.
    pub fn default_face(&self) -> &ResolvedFace {
        &self.default_face
    }

    /// GNU `lface_same_font_attributes_p (default_face->lface, attrs)`: the
    /// resolver's default face uses FRAME_FONT, and so does any face whose
    /// font attributes equal it. Every path that returns a resolved face
    /// stamps this so the selection knows its opened size is final.
    pub(crate) fn uses_frame_font(&self, face: &ResolvedFace) -> bool {
        same_font_attributes(face, &self.default_face)
    }

    pub(crate) fn platform_colors_arc(
        &self,
    ) -> std::sync::Arc<neomacs_display_protocol::PlatformColorMap> {
        self.face_table.platform_colors_arc()
    }

    /// Resolve a named face from the face table, assigning a stable
    /// face-cache ID.
    ///
    /// Basic faces (see [`BasicFaceId`]) get their fixed enum value.
    /// Other faces get a dynamically allocated ID ≥
    /// [`BasicFaceId::SENTINEL`] (20).
    /// Resolve a fixed DEFSYM face without a by-name lookup.
    ///
    /// Same basic-face fast path, same `FaceTable` key and the same realized
    /// face as [`Self::resolve_named_face`]; only the lookup key comes from
    /// the static identity instead of re-interning the printed spelling.
    pub(crate) fn resolve_fixed_face(&self, handle: WellKnown) -> ResolvedFace {
        use neomacs_display_protocol::face::BasicFaceId;
        let name = handle.name();
        if let Some(role) = BasicFace::from_name(name)
            && let Some(faces) = &self.realized_basic_faces
            && let Some(face) = &faces[role]
        {
            return face.clone();
        }
        let face = self.face_table.resolve_fixed_symbol(&handle);
        let mut resolved = self.realize_face(&face);
        resolved.lisp_name = Some(std::sync::Arc::from(name));
        if let Some(basic) = BasicFaceId::from_name(name) {
            resolved.face_id = basic.into();
        } else {
            resolved.face_id = BasicFaceId::SENTINEL;
        }
        resolved
    }

    pub fn resolve_named_face(&self, name: &str) -> ResolvedFace {
        use neomacs_display_protocol::face::BasicFaceId;
        if let Some(role) = BasicFace::from_name(name)
            && let Some(faces) = &self.realized_basic_faces
            && let Some(face) = &faces[role]
        {
            return face.clone();
        }
        let face = self.face_table.resolve(name);
        let mut resolved = self.realize_face(&face);
        resolved.lisp_name = Some(std::sync::Arc::from(name));
        if let Some(basic) = BasicFaceId::from_name(name) {
            resolved.face_id = basic.into();
        } else {
            // Non-basic faces carry no stable id from here. Every consumer that
            // needs a matrix face id re-keys via the frame-scoped allocator
            // (GNU's single `face_cache->used`); the sentinel makes that
            // "must be re-keyed" contract explicit.
            resolved.face_id = BasicFaceId::SENTINEL;
        }
        resolved
    }

    /// Resolve an actual bare symbol without discarding producer identity.
    ///
    /// The basic-face cache and the fixed face id are keyed by the symbol
    /// object (`basic_face_id_for_symbol_object`), not by `from_name` on the
    /// spelling. An uninterned object misses both and resolves through the
    /// eq face table.
    pub(crate) fn resolve_named_face_producer(&self, value: Value) -> Option<ResolvedFace> {
        let name = value.as_bare_symbol_name()?;
        if let Some(role) = basic_face_role_for_symbol_object(value)
            && let Some(faces) = &self.realized_basic_faces
            && let Some(face) = &faces[role]
        {
            return Some(face.clone());
        }
        let face = self.face_table.resolve_producer(value)?;
        let mut resolved = self.realize_face(&face);
        resolved.lisp_name = Some(std::sync::Arc::from(name));
        resolved.face_id = basic_face_id_for_symbol_object(value)
            .map(u32::from)
            .unwrap_or(BasicFaceId::SENTINEL);
        Some(resolved)
    }

    /// Resolve a named face while ignoring its final `:inverse-video`
    /// attribute.
    ///
    /// GNU's toolkit-backed menu bars use the `menu` face resources for
    /// foreground/background/font, but the default `menu` defface has an
    /// empty `x-toolkit` branch instead of the TTY/fallback inverse-video
    /// branch.  Neomacs' GUI menu bar is custom-rendered, so use this helper
    /// at that toolkit boundary: preserve the face's concrete attributes, but
    /// do not swap foreground/background for `:inverse-video`.
    pub fn resolve_named_face_without_inverse_video(&self, name: &str) -> ResolvedFace {
        use neomacs_display_protocol::face::BasicFaceId;
        let mut face = self.face_table.resolve(name);
        face.inverse_video = Some(false);
        let mut resolved = self.realize_face(&face);
        resolved.lisp_name = Some(std::sync::Arc::from(name));
        if let Some(basic) = BasicFaceId::from_name(name) {
            resolved.face_id = basic.into();
        } else {
            // See `resolve_named_face`: non-basic faces are re-keyed by consumers
            // via the frame-scoped allocator (GNU `face_cache->used`).
            resolved.face_id = BasicFaceId::SENTINEL;
        }
        resolved.terminal_inverse_video = false;
        resolved
    }

    /// One `Arc<RootedFace>` per distinct composed source.
    ///
    /// Every glyph-run composition of the same logical face reuses the shared
    /// source, so memo probes (`face_id_for_resolved`, `remember_face`) and
    /// frame-realization lookups compare by pointer identity instead of
    /// walking merged attributes again — GNU's merged lface vectors get the
    /// same effect by sharing slot objects, making `lface_equal_p`'s EQ
    /// fast path the common case (src/xfaces.c:4483-4497).
    fn shared_composed_source(
        &self,
        merged: neovm_core::face::Face,
        base: Option<&RootedFace>,
    ) -> Option<std::sync::Arc<RootedFace>> {
        let hash = merged.content_hash();
        {
            let cache = self.composed_sources.borrow();
            if let Some(bucket) = cache.entries.get(&hash)
                && let Some(shared) = bucket.iter().find(|shared| *shared.attributes() == merged)
            {
                return Some(std::sync::Arc::clone(shared));
            }
        }
        // Rooting allocates leases; run it without the cache borrowed.
        let rooted = match RootedFace::with_base(merged, base) {
            Ok(rooted) => std::sync::Arc::new(rooted),
            Err(error) => {
                tracing::error!(
                    ?error,
                    "bound face composition lost its installed mutator heap"
                );
                return None;
            }
        };
        let mut cache = self.composed_sources.borrow_mut();
        if cache.len >= COMPOSED_SOURCE_CACHE_LIMIT {
            if cache.speculation_depth > 0 {
                // A speculative insert must not trip the wholesale reset
                // (undoing one would mean snapshotting the whole cache);
                // leave this source uncached and let the next plain insert
                // take the reset.
                return Some(rooted);
            }
            cache.clear();
        }
        let speculative = cache.speculation_depth > 0;
        cache.entries.entry(hash).or_default().push(rooted.clone());
        cache.len += 1;
        if speculative {
            cache
                .speculation_journal
                .push(FaceCacheRewind::ComposedEntry {
                    hash,
                    pushed: rooted.clone(),
                });
        }
        Some(rooted)
    }

    /// The folded overlay specification for `name`, when it was already folded
    /// in this resolver. Folding resolves the table entry plus its `:inherit`
    /// graph, a pure function of the immutable snapshot, so one fold per name
    /// per resolver is enough; GNU keeps the same economy by reusing the
    /// frame's cached lface for a named face (`get_lface_attributes`,
    /// src/xfaces.c:2124-2163).
    fn cached_named_overlay_spec(&self, name: &str) -> Option<std::sync::Arc<NeoFace>> {
        self.composed_sources
            .borrow()
            .named_specs
            .get(name)
            .filter(|entry| entry.alist_bits == ALIST_INDEPENDENT)
            .map(|entry| std::sync::Arc::clone(&entry.shared))
    }

    fn record_named_overlay_spec(&self, name: &str, folded: NeoFace) -> std::sync::Arc<NeoFace> {
        self.record_named_overlay_spec_for_alist(name, folded, ALIST_INDEPENDENT)
    }

    /// The fold for `name` under this buffer's remapping alist object, when
    /// already folded against that same object (see [`NamedSpecEntry`]). A
    /// buffer with no alist accepts pure table folds too: without an alist
    /// there is nothing for the fold to consult, so the two coincide.
    fn cached_buffer_named_overlay_spec(
        &self,
        name: &str,
        alist_bits: usize,
    ) -> Option<std::sync::Arc<NeoFace>> {
        self.composed_sources
            .borrow()
            .named_specs
            .get(name)
            .filter(|entry| {
                entry.alist_bits == alist_bits
                    || (alist_bits == 0 && entry.alist_bits == ALIST_INDEPENDENT)
            })
            .map(|entry| std::sync::Arc::clone(&entry.shared))
    }

    fn record_named_overlay_spec_for_alist(
        &self,
        name: &str,
        folded: NeoFace,
        alist_bits: usize,
    ) -> std::sync::Arc<NeoFace> {
        let shared = std::sync::Arc::new(folded);
        let mut cache = self.composed_sources.borrow_mut();
        if cache.len >= COMPOSED_SOURCE_CACHE_LIMIT {
            if cache.speculation_depth > 0 {
                // See `shared_composed_source`: a speculative fold stays out
                // of the cache rather than trip the wholesale reset.
                return shared;
            }
            cache.clear();
        }
        let previous = (cache.speculation_depth > 0)
            .then(|| cache.named_specs.get(name).cloned())
            .flatten();
        cache.named_specs.insert(
            name.into(),
            NamedSpecEntry {
                shared: std::sync::Arc::clone(&shared),
                alist_bits,
            },
        );
        cache.len += 1;
        if cache.speculation_depth > 0 {
            cache.speculation_journal.push(FaceCacheRewind::NamedSpec {
                name: name.into(),
                previous,
            });
        }
        shared
    }

    /// The previously realized terminal paint for `face`'s composed source,
    /// when this exact realization ran against the same frame definitions.
    ///
    /// Paint is a pure function of the entry color state, the underline slot
    /// the install preserves, and the rooted source — whose realization is
    /// stamped by the binding `face_change_count`. A hit is GNU serving a
    /// repeated merged-lface lookup from the frame face cache
    /// (`lookup_face`, src/xfaces.c:5064-5093) without re-running
    /// `realize_tty_face`.
    fn cached_tty_paint(
        &self,
        face: &ResolvedFace,
        source: &std::sync::Arc<RootedFace>,
        frame: FrameId,
        face_change_count: u64,
    ) -> Option<TtyPaint> {
        source.cached_tty_paint(frame, face_change_count, face)
    }

    /// Retain one realized terminal paint for reuse beside its source; the
    /// allocation holds the memo, so its address cannot be recycled under an
    /// entry and a retired source releases its paint with everything else.
    /// `probe_key` is the face's PRE-realization entry state — see
    /// [`RootedFace::record_tty_paint`].
    fn record_tty_paint(
        &self,
        probe_key: TtyPaintKey,
        face: &ResolvedFace,
        source: std::sync::Arc<RootedFace>,
        frame: FrameId,
        face_change_count: u64,
    ) {
        // The slot is one deep, so a speculative record would evict whatever
        // paint the source carried into this attempt; journal the previous
        // contents for the rewind (see `FaceCacheRewind::TtyPaint`).
        let previous =
            (self.composed_sources.borrow().speculation_depth > 0).then(|| source.tty_paint_slot());
        source.record_tty_paint(frame, face_change_count, probe_key, face);
        if let Some(previous) = previous {
            self.composed_sources
                .borrow_mut()
                .speculation_journal
                .push(FaceCacheRewind::TtyPaint { source, previous });
        }
    }

    /// The previously merged source for `overlay` over `base`, when this exact
    /// composition was already built. Composition is a pure function of the
    /// base's source identity and the overlay's content, so a hit is exact.
    fn cached_composed_over(
        &self,
        base: &std::sync::Arc<RootedFace>,
        overlay: &NeoFace,
    ) -> Option<std::sync::Arc<RootedFace>> {
        let key = (
            std::sync::Arc::as_ptr(base) as usize,
            overlay.content_hash(),
        );
        let cache = self.composed_sources.borrow();
        let bucket = cache.compositions.get(&key)?;
        bucket
            .iter()
            .find(|entry| {
                entry
                    .base
                    .upgrade()
                    .is_some_and(|pinned| std::sync::Arc::ptr_eq(&pinned, base))
                    && &entry.overlay == overlay
            })
            .map(|entry| std::sync::Arc::clone(&entry.merged))
    }

    /// Identity-keyed composition reuse: both the base's rooted source and the
    /// overlay's folded specification are shared allocations, so the probe is
    /// pointer equality on both, GNU's `EQ` fast path for shared lface slots
    /// (src/xfaces.c:4483-4497). Weak pins on both sides keep address reuse
    /// from aliasing a different face.
    fn cached_composed_identity_over(
        &self,
        base: &std::sync::Arc<RootedFace>,
        overlay: &std::sync::Arc<NeoFace>,
    ) -> Option<std::sync::Arc<RootedFace>> {
        let key = (
            std::sync::Arc::as_ptr(base) as usize,
            std::sync::Arc::as_ptr(overlay) as usize,
        );
        let cache = self.composed_sources.borrow();
        let bucket = cache.identity_compositions.get(&key)?;
        bucket
            .iter()
            .find(|entry| {
                entry
                    .base
                    .upgrade()
                    .is_some_and(|pinned| std::sync::Arc::ptr_eq(&pinned, base))
                    && entry
                        .overlay
                        .upgrade()
                        .is_some_and(|pinned| std::sync::Arc::ptr_eq(&pinned, overlay))
            })
            .map(|entry| std::sync::Arc::clone(&entry.merged))
    }

    fn record_composed_identity_over(
        &self,
        base: std::sync::Arc<RootedFace>,
        overlay: std::sync::Arc<NeoFace>,
        merged: std::sync::Arc<RootedFace>,
    ) {
        let key = (
            std::sync::Arc::as_ptr(&base) as usize,
            std::sync::Arc::as_ptr(&overlay) as usize,
        );
        let mut cache = self.composed_sources.borrow_mut();
        if cache.len >= COMPOSED_SOURCE_CACHE_LIMIT {
            if cache.speculation_depth > 0 {
                // See `shared_composed_source`.
                return;
            }
            cache.clear();
        }
        let speculative = cache.speculation_depth > 0;
        cache
            .identity_compositions
            .entry(key)
            .or_default()
            .push(IdentityComposedEntry {
                base: std::sync::Arc::downgrade(&base),
                overlay: std::sync::Arc::downgrade(&overlay),
                merged: std::sync::Arc::clone(&merged),
            });
        cache.len += 1;
        if speculative {
            cache
                .speculation_journal
                .push(FaceCacheRewind::IdentityComposition {
                    key,
                    pushed: merged,
                });
        }
    }

    fn record_composed_over(
        &self,
        base: std::sync::Arc<RootedFace>,
        overlay: NeoFace,
        merged: std::sync::Arc<RootedFace>,
    ) {
        let key = (
            std::sync::Arc::as_ptr(&base) as usize,
            overlay.content_hash(),
        );
        let mut cache = self.composed_sources.borrow_mut();
        if cache.len >= COMPOSED_SOURCE_CACHE_LIMIT {
            if cache.speculation_depth > 0 {
                // See `shared_composed_source`.
                return;
            }
            cache.clear();
        }
        let speculative = cache.speculation_depth > 0;
        cache
            .compositions
            .entry(key)
            .or_default()
            .push(ComposedOverlayEntry {
                base: std::sync::Arc::downgrade(&base),
                overlay,
                merged: std::sync::Arc::clone(&merged),
            });
        cache.len += 1;
        if speculative {
            cache
                .speculation_journal
                .push(FaceCacheRewind::Composition {
                    key,
                    pushed: merged,
                });
        }
    }

    fn apply_specified_face_over(
        &self,
        base: &ResolvedFace,
        face: &NeoFace,
        face_identity: Option<&std::sync::Arc<NeoFace>>,
    ) -> ResolvedFace {
        let mut rf = base.clone();
        rf.retain_source_over(self, base, face, face_identity);
        FaceColorAttributes::from_base(base)
            .merge(face)
            .realize(self.near_same_color_threshold)
            .install(&mut rf);
        rf.sync_defaulted_decoration_colors();

        rf.apply_neo_face_font_style(face);
        if let Some(height) = &face.height {
            (rf.font_size, rf.font_height_tenths) =
                self.resolve_face_height(height, rf.font_size, rf.font_height_tenths);
        }

        match &face.underline {
            FaceDecoration::Unspecified => {}
            FaceDecoration::Disabled => {
                rf.underline_style = 0;
                rf.underline_position = NeoUnderlinePosition::FontMetric;
                rf.underline_color = 0;
                rf.terminal_underline_color = None;
                rf.defaulted_decorations
                    .set(DefaultedDecorationColors::UNDERLINE_FG, false);
            }
            FaceDecoration::Enabled(underline) => {
                rf.underline_style = underline_style_to_u8(&underline.style);
                rf.underline_position = underline.position;
                // GNU draws `:underline t` (no explicit color) in the face's
                // foreground -- e.g. `nobreak-space` inherits `escape-glyph`'s
                // brown fg and underlines in that same brown. Default the
                // unspecified color to `rf.fg` here (fg is applied earlier in
                // this merge), mirroring the box-border resolution below so a
                // downstream pixel-0 underline color means "explicit black"
                // uniformly with box.
                rf.underline_color = underline
                    .color
                    .as_ref()
                    .map(color_to_pixel)
                    .unwrap_or(rf.fg);
                rf.defaulted_decorations.set(
                    DefaultedDecorationColors::UNDERLINE_FG,
                    underline.color.is_none(),
                );
                // GNU does NOT default the terminal slot to the foreground:
                // `realize_tty_face` leaves `face->underline_color` at 0 for an
                // underline with no `:color` of its own (src/xfaces.c:6741,
                // :6756) and for `(:color foreground-color)` (:6772-6773), and
                // `turn_on_face` emits nothing for 0 (src/term.c:2120).
                rf.terminal_underline_color =
                    underline.color.as_ref().and_then(|color| color.terminal);
            }
        }
        if let Some(overline) = face.overline {
            rf.overline = overline;
            // GNU draws `:overline t` (no explicit color) in the face
            // foreground, like `:underline t` and `:box t` above. An explicit
            // `:overline COLOR` (handled just below) overrides.
            if overline {
                rf.overline_color = rf.fg;
                rf.defaulted_decorations
                    .set(DefaultedDecorationColors::OVERLINE_FG, true);
            } else {
                rf.defaulted_decorations
                    .set(DefaultedDecorationColors::OVERLINE_FG, false);
            }
        }
        if let Some(color) = &face.overline_color {
            rf.overline_color = color_to_pixel(color);
            rf.defaulted_decorations
                .set(DefaultedDecorationColors::OVERLINE_FG, false);
        }
        if let Some(strike) = face.strike_through {
            rf.strike_through = strike;
            // Same rule for `:strike-through t` -> face foreground.
            if strike {
                rf.strike_through_color = rf.fg;
                rf.defaulted_decorations
                    .set(DefaultedDecorationColors::STRIKE_THROUGH_FG, true);
            } else {
                rf.defaulted_decorations
                    .set(DefaultedDecorationColors::STRIKE_THROUGH_FG, false);
            }
        }
        if let Some(color) = &face.strike_through_color {
            rf.strike_through_color = color_to_pixel(color);
            rf.defaulted_decorations
                .set(DefaultedDecorationColors::STRIKE_THROUGH_FG, false);
        }
        apply_box_border(&mut rf, &face.box_border);
        if let Some(extend) = face.extend {
            rf.extend = extend;
        }
        if face.overstrike {
            rf.overstrike = true;
        }

        // Stipple: a face that specifies `:stipple` overrides the inherited
        // one; leaving it unspecified keeps the base face's stipple (GNU merge
        // semantics). This is the path buffer-text (text-property / overlay /
        // font-lock) faces take, e.g. `indent-bars`.
        if let Some(pat) = self.realize_stipple(face) {
            rf.stipple = Some(std::sync::Arc::new(pat));
        }

        self.apply_cached_gui_distant_decision(&mut rf);
        rf
    }

    fn resolve_named_face_overlay_spec(
        &self,
        name: &str,
        depth: usize,
        diagnostics: FaceReferenceDiagnostics,
    ) -> std::sync::Arc<NeoFace> {
        if depth > 40 {
            return std::sync::Arc::new(NeoFace::default());
        }
        if name == "default" && depth > 0 {
            return std::sync::Arc::new(NeoFace::default());
        }
        // `default` folds differently per depth, so only ordinary names are
        // shared; invalid names stay unmemoized to keep per-lookup
        // diagnostics.
        if name != "default"
            && let Some(shared) = self.cached_named_overlay_spec(name)
        {
            return shared;
        }

        let Some(face) = self.face_table.get(name).cloned() else {
            if diagnostics == FaceReferenceDiagnostics::Report {
                self.invalid_face_references
                    .borrow_mut()
                    .push(name.to_owned());
            }
            return std::sync::Arc::new(NeoFace::default());
        };
        let folded =
            self.resolve_face_overlay_spec(face, depth, FaceReferenceDiagnostics::Suppress);
        if name != "default" {
            self.record_named_overlay_spec(name, folded)
        } else {
            std::sync::Arc::new(folded)
        }
    }

    fn resolve_face_overlay_spec(
        &self,
        mut face: NeoFace,
        depth: usize,
        diagnostics: FaceReferenceDiagnostics,
    ) -> NeoFace {
        if depth > 40 {
            return NeoFace::default();
        }

        let parent = match face.inherit.take() {
            Some(inherit_ref) => {
                self.resolve_face_ref_overlay_spec(inherit_ref, depth + 1, diagnostics)
            }
            None => NeoFace::default(),
        };
        parent.merge(&face)
    }

    fn resolve_face_ref_overlay_spec(
        &self,
        face_ref: Value,
        depth: usize,
        diagnostics: FaceReferenceDiagnostics,
    ) -> NeoFace {
        self.resolve_face_value_overlay_spec(face_ref, depth, diagnostics)
            .map(|contribution| contribution.face)
            .unwrap_or_default()
    }

    /// Resolve one GNU face reference to logical attributes, without realizing
    /// it against a base face yet.
    fn resolve_face_value_overlay_spec(
        &self,
        face_ref: Value,
        depth: usize,
        diagnostics: FaceReferenceDiagnostics,
    ) -> Option<FaceSpecContribution> {
        if depth > 40 || face_ref.is_nil() || face_ref.is_bare_symbol_named("nil") {
            return None;
        }

        if let Some(name) = Self::face_name_from_value(&face_ref) {
            let shared = self.resolve_named_face_overlay_spec(name, depth, diagnostics);
            return Some(FaceSpecContribution {
                face: (*shared).clone(),
                identity: Some(shared),
            });
        }

        let items = list_to_vec(&face_ref)?;
        if items.is_empty() {
            return None;
        }

        match self.eval_filtered_face_spec(&items) {
            FilteredFaceSpec::Matched(filtered_spec) => {
                return self.resolve_face_value_overlay_spec(
                    Value::list(filtered_spec),
                    depth + 1,
                    diagnostics,
                );
            }
            // Filter didn't match → the wrapped spec contributes nothing.
            FilteredFaceSpec::Rejected => return None,
            FilteredFaceSpec::NotFiltered => {}
        }
        if Self::face_spec_is_plist(&items) {
            let face = NeoFace::from_plist_realized_with_platform(
                "--inline--",
                &items,
                self.plist_palette(),
                self.face_table.platform_colors(),
            );
            let face = self.resolve_face_overlay_spec(face, depth + 1, diagnostics);
            return Some(FaceSpecContribution::anonymous(face));
        }

        let mut composition = UnresolvedFaceComposition::default();
        for item in items.iter().rev() {
            composition.merge_optional(self.resolve_face_value_overlay_spec(
                *item,
                depth + 1,
                diagnostics,
            ));
        }
        composition.attributes.map(|face| FaceSpecContribution {
            face,
            identity: composition.identity,
        })
    }

    fn face_name_from_value(value: &Value) -> Option<&str> {
        match value.kind() {
            ValueKind::Symbol(_) => value.as_bare_symbol_name(),
            ValueKind::String => value.as_utf8_str(),
            _ => None,
        }
    }

    /// Classify `items` as a GNU `(:filtered FILTER SPEC…)` form and evaluate
    /// FILTER against the current context. Distinguishing the three outcomes
    /// matters: a REJECTED filter must drop its wrapped SPEC entirely — the
    /// earlier `Option` return conflated "rejected" with "not a filter", so the
    /// caller fell through and mis-applied `(:filtered …)` as an inline plist,
    /// ignoring the filter.
    ///
    /// Supported filter predicates:
    ///   `:window PARAMETER VALUE` — GNU's only real face filter
    ///                          (`evaluate_face_filter`, src/xfaces.c): matches
    ///                          when the current window's window-parameter
    ///                          PARAMETER is `eq` to VALUE. This is what
    ///                          indent-bars' per-window stipple-rotation remap
    ///                          uses (`(:window indent-bars-whr WHR)`).
    ///   `:window-system SYM`  — matches when `self.window_system == SYM`
    ///                          (nil for TTY, "x" for X11, etc.). Non-GNU
    ///                          neomacs extension, retained.
    fn eval_filtered_face_spec(&self, items: &[Value]) -> FilteredFaceSpec {
        let Some(name) = items.first().and_then(|first| first.as_bare_symbol_name()) else {
            return FilteredFaceSpec::NotFiltered;
        };
        if name != "filtered" && name != ":filtered" {
            return FilteredFaceSpec::NotFiltered; // not a :filtered form
        }
        // From here it IS a `:filtered` form: a malformed or unmatched filter
        // DROPS the spec (GNU returns false); it is never re-read as a plist.
        if items.len() < 3 {
            return FilteredFaceSpec::Rejected; // malformed: need (:filtered FILTER SPEC)
        }

        let filter = &items[1];
        let spec = &items[2..];

        let ValueKind::Cons = filter.kind() else {
            return FilteredFaceSpec::Rejected; // non-list filter — malformed
        };
        // Evaluate filter predicates. All predicates must pass; mirrors GNU's
        // `face_spec_match_p` (`src/xfaces.c`).
        let filter_items = list_to_vec(filter).unwrap_or_default();
        let mut i = 0;
        while i < filter_items.len() {
            let Some(pred_name) = filter_items
                .get(i)
                .and_then(|pred| pred.as_bare_symbol_name())
            else {
                return FilteredFaceSpec::Rejected;
            };
            match pred_name {
                ":window" | "window" => {
                    // GNU `evaluate_face_filter` (src/xfaces.c): the filter is
                    // `(:window PARAMETER VALUE)` and matches only when the
                    // current window has window-parameter PARAMETER `eq` VALUE.
                    // No current window (frame chrome / TTY) ⇒ no match.
                    let (Some(parameter), Some(value)) =
                        (filter_items.get(i + 1), filter_items.get(i + 2))
                    else {
                        return FilteredFaceSpec::Rejected; // malformed (:window …)
                    };
                    let params = self.current_window_parameters.borrow();
                    let matches = params.iter().any(|(param, val)| {
                        param.bits() == parameter.bits() && val.bits() == value.bits()
                    });
                    if !matches {
                        return FilteredFaceSpec::Rejected;
                    }
                    i += 2; // consumed PARAMETER + VALUE (pred skipped below)
                }
                ":window-system" | "window-system" => {
                    i += 1;
                    let ws_name = filter_items
                        .get(i)
                        .and_then(|val| val.as_bare_symbol_name())
                        .unwrap_or("");
                    let current = self.window_system.as_deref().unwrap_or("nil");
                    if current != ws_name && ws_name != "nil" {
                        return FilteredFaceSpec::Rejected;
                    }
                    if ws_name == "nil" && self.window_system.is_some() {
                        return FilteredFaceSpec::Rejected; // TTY filter, but we're on GUI
                    }
                }
                _ => {
                    // Unknown predicate — fail (matches GNU).
                    return FilteredFaceSpec::Rejected;
                }
            }
            i += 1;
        }
        FilteredFaceSpec::Matched(spec.to_vec())
    }

    fn buffer_face_remapping_specs(
        remapping: BufferFaceRemapping,
        face_name: &str,
    ) -> Option<Value> {
        let mut cursor = remapping.alist()?;
        loop {
            if !cursor.is_cons() {
                return None;
            }
            let entry_car = cursor.cons_car();
            let entry_cdr = cursor.cons_cdr();
            if entry_car.is_cons() {
                let mapping_car = entry_car.cons_car();
                let mapping_cdr = entry_car.cons_cdr();
                if Self::face_name_from_value(&mapping_car).is_some_and(|name| name == face_name) {
                    return Some(mapping_cdr);
                }
            }
            cursor = entry_cdr;
        }
    }

    /// `assq_no_quit` on `face-remapping-alist` (src/xfaces.c:2141): EQ on the
    /// symbol object. A same-spelling uninterned symbol misses.
    fn buffer_face_remapping_specs_eq(
        remapping: BufferFaceRemapping,
        face: &Value,
    ) -> Option<Value> {
        let mut cursor = remapping.alist()?;
        loop {
            if !cursor.is_cons() {
                return None;
            }
            let entry_car = cursor.cons_car();
            let entry_cdr = cursor.cons_cdr();
            if entry_car.is_cons() && eq_value(&entry_car.cons_car(), face) {
                return Some(entry_car.cons_cdr());
            }
            cursor = entry_cdr;
        }
    }

    fn buffer_basic_face_lookup(
        &self,
        remapping: BufferFaceRemapping,
        face_id: BasicFaceId,
    ) -> BufferBasicFaceLookup {
        let Some(remapping_alist) = remapping.alist() else {
            return BufferBasicFaceLookup::Canonical(face_id);
        };
        if remapping_alist.is_nil() {
            return BufferBasicFaceLookup::Canonical(face_id);
        }

        let face_name = face_id.name();
        let has_direct_mapping = Self::buffer_face_remapping_specs(remapping, face_name).is_some();
        let inherits = self
            .face_table
            .get(face_name)
            .and_then(|face| face.inherit)
            .is_some_and(|inherit| {
                // GNU `UNSPECIFIEDP` is `EQ` to `Qunspecified`, not the spelling.
                // This path has no `symbols-with-pos-enabled` binding, so the
                // compare stays bare. `eq_value` is that bare `EQ`.
                !inherit.is_nil()
                    && !eq_value(&inherit, &Value::from_sym_id(WellKnown::Unspecified.id()))
            });

        // This is GNU `lookup_basic_face`'s fast path: an unrelated, non-nil
        // remapping alist cannot change a basic face that neither has a direct
        // mapping nor inherits from another face.
        if !has_direct_mapping && !inherits {
            BufferBasicFaceLookup::Canonical(face_id)
        } else {
            BufferBasicFaceLookup::WindowNamedOverFrameDefault(face_id)
        }
    }

    /// Resolve one of GNU's fixed basic faces in a displayed window.
    ///
    /// The result is canonical when this buffer's remapping cannot affect the
    /// face. Otherwise it is a dynamically keyed realization over the frame's
    /// canonical default, matching `lookup_basic_face` -> `lookup_named_face`.
    fn resolve_remapped_basic_face(
        &self,
        remapping: BufferFaceRemapping,
        face_id: BasicFaceId,
    ) -> ResolvedFace {
        match self.buffer_basic_face_lookup(remapping, face_id) {
            BufferBasicFaceLookup::Canonical(face_id) => {
                let mut resolved = self.resolve_fixed_face(basic_face_symbol(face_id));
                resolved.face_id = u32::from(face_id);
                resolved
            }
            BufferBasicFaceLookup::WindowNamedOverFrameDefault(face_id) => {
                // GNU `lookup_named_face` initializes ATTRS from the frame's
                // canonical DEFAULT_FACE_ID before merging the named face and
                // its buffer-local remappings. Starting from the remapped
                // default would apply a default-only text scale twice.
                let base = (*self.default_face).clone();
                let mut resolved = self
                    .resolve_remapped_face_value_over(
                        remapping,
                        &base,
                        &Value::symbol(face_id.name()),
                    )
                    .unwrap_or(base);
                // Zero asks the frame face arena for a content-addressed
                // dynamic slot; a remapped basic face cannot occupy its fixed
                // frame slot.
                resolved.face_id = 0;
                resolved.canonical_tty_role = None;
                resolved.tty_space_identity = TtySpaceIdentity::Unknown;
                resolved.lisp_name = Some(face_id.name_shared());
                resolved
            }
        }
    }

    fn resolve_buffer_named_face_overlay_spec_inner(
        &self,
        remapping: BufferFaceRemapping,
        name: &str,
        remap_stack: &mut Vec<String>,
        depth: usize,
        diagnostics: FaceReferenceDiagnostics,
    ) -> Option<FaceSpecContribution> {
        if depth > 40 || name == "nil" {
            return None;
        }

        let alist_bits = remapping.alist().map_or(0, Value::bits);

        // A fold recorded for this exact alist object already encodes that
        // alist's remapping decision for `name`, so a top-level lookup can
        // consult it before walking the alist at all. Recursive resolutions
        // keep the full order below: inside an active remap cycle the plain
        // definition is what the guard must reach, not the completed fold.
        if remap_stack.is_empty()
            && let Some(shared) = self.cached_buffer_named_overlay_spec(name, alist_bits)
        {
            return Some(FaceSpecContribution {
                face: (*shared).clone(),
                identity: Some(shared),
            });
        }

        // GNU face remapping is non-recursive for the face being remapped:
        // `(FACE REMAP FACE)` applies REMAP over FACE's ordinary definition.
        if !remap_stack.iter().any(|active| active == name)
            && let Some(specs) = Self::buffer_face_remapping_specs(remapping, name)
        {
            remap_stack.push(name.to_string());
            let remapped = self.resolve_buffer_face_value_overlay_spec_inner(
                remapping,
                &specs,
                remap_stack,
                depth + 1,
                FaceReferenceDiagnostics::Suppress,
            );
            remap_stack.pop();
            if remapped.is_some() {
                return remapped;
            }
        }

        // Every logical composition is ultimately realized over the already
        // resolved buffer default.  GNU therefore treats an inherited
        // `default` here as a merge point, not as a second fully specified
        // face.  Re-merging its weight/colors into each named source would
        // let a higher-priority `italic` overlay erase a lower-priority
        // `bold` text face.
        if name == "default" {
            return Some(FaceSpecContribution::anonymous(NeoFace::default()));
        }

        // Reaching here means the name's own remapping `assq` missed above,
        // exactly GNU's per-lookup liveness check (merge_named_face,
        // src/xfaces.c:3269-3295). The fold below is then shared per name and
        // alist object identity; see [`NamedSpecEntry`] for the invalidation
        // contract. This second probe still serves recursive resolutions,
        // which skip the hoisted lookup above.
        if let Some(shared) = self.cached_buffer_named_overlay_spec(name, alist_bits) {
            return Some(FaceSpecContribution {
                face: (*shared).clone(),
                identity: Some(shared),
            });
        }

        let Some(mut face) = self.face_table.get(name).cloned() else {
            if diagnostics == FaceReferenceDiagnostics::Report {
                self.invalid_face_references
                    .borrow_mut()
                    .push(name.to_owned());
            }
            return Some(FaceSpecContribution::anonymous(NeoFace::default()));
        };
        let parent = face.inherit.take().and_then(|inherit_ref| {
            self.resolve_buffer_face_value_overlay_spec_inner(
                remapping,
                &inherit_ref,
                remap_stack,
                depth + 1,
                FaceReferenceDiagnostics::Suppress,
            )
        });
        let folded = match parent {
            Some(parent) => parent.face.merge(&face),
            None => face,
        };
        // Only top-level folds enter the memo: one recorded inside an active
        // remap cycle skipped this name's remapping by the guard, and the
        // hoisted lookup above must never answer a remapped name with that
        // plain fold. Cycle folds simply re-fold on their rare revisits.
        let shared = if remap_stack.is_empty() {
            self.record_named_overlay_spec_for_alist(name, folded, alist_bits)
        } else {
            std::sync::Arc::new(folded)
        };
        Some(FaceSpecContribution {
            face: (*shared).clone(),
            identity: Some(shared),
        })
    }

    fn resolve_buffer_face_value_overlay_spec_inner(
        &self,
        remapping: BufferFaceRemapping,
        val: &Value,
        remap_stack: &mut Vec<String>,
        depth: usize,
        diagnostics: FaceReferenceDiagnostics,
    ) -> Option<FaceSpecContribution> {
        if depth > 40 {
            return None;
        }
        match val.kind() {
            ValueKind::Nil => None,
            ValueKind::Symbol(_) | ValueKind::String => {
                let name = Self::face_name_from_value(val)?;
                if name == "nil" {
                    return None;
                }
                self.resolve_buffer_named_face_overlay_spec_inner(
                    remapping,
                    name,
                    remap_stack,
                    depth + 1,
                    diagnostics,
                )
            }
            ValueKind::Cons => {
                let items = list_to_vec(val)?;
                if items.is_empty() {
                    return None;
                }
                match self.eval_filtered_face_spec(&items) {
                    FilteredFaceSpec::Matched(filtered_spec) => {
                        // Recurse into the filtered spec (unwrap the :filtered wrapper)
                        return self.resolve_buffer_face_value_overlay_spec_inner(
                            remapping,
                            &Value::list(filtered_spec),
                            remap_stack,
                            depth + 1,
                            diagnostics,
                        );
                    }
                    // Filter didn't match → the remap contributes nothing.
                    FilteredFaceSpec::Rejected => return None,
                    FilteredFaceSpec::NotFiltered => {}
                }
                if Self::face_spec_is_plist(&items) {
                    let mut inline = NeoFace::from_plist_realized_with_platform(
                        "--inline--",
                        &items,
                        self.plist_palette(),
                        self.face_table.platform_colors(),
                    );
                    let parent = inline.inherit.take().and_then(|inherit_ref| {
                        self.resolve_buffer_face_value_overlay_spec_inner(
                            remapping,
                            &inherit_ref,
                            remap_stack,
                            depth + 1,
                            diagnostics,
                        )
                    });
                    return Some(match parent {
                        Some(parent) => FaceSpecContribution::anonymous(parent.face.merge(&inline)),
                        None => FaceSpecContribution::anonymous(inline),
                    });
                }

                let mut composition = UnresolvedFaceComposition::default();
                for item in items.iter().rev() {
                    composition.merge_optional(self.resolve_buffer_face_value_overlay_spec_inner(
                        remapping,
                        item,
                        remap_stack,
                        depth + 1,
                        diagnostics,
                    ));
                }
                composition.attributes.map(|face| FaceSpecContribution {
                    face,
                    identity: composition.identity,
                })
            }
            _ => None,
        }
    }

    pub(crate) fn resolve_buffer_face_value_over<B: LayoutBufferView>(
        &self,
        buffer: &B,
        base: &ResolvedFace,
        val: &Value,
    ) -> Option<ResolvedFace> {
        self.resolve_remapped_face_value_over(BufferFaceRemapping::capture(buffer), base, val)
    }

    pub(crate) fn resolve_remapped_face_value_over(
        &self,
        remapping: BufferFaceRemapping,
        base: &ResolvedFace,
        val: &Value,
    ) -> Option<ResolvedFace> {
        let mut remap_stack = Vec::new();
        self.resolve_buffer_face_value_overlay_spec_inner(
            remapping,
            val,
            &mut remap_stack,
            0,
            FaceReferenceDiagnostics::Report,
        )
        .map(|contribution| {
            self.apply_specified_face_over(base, &contribution.face, contribution.identity.as_ref())
        })
    }

    /// GNU `lookup_derived_face (w, f, symbol, base_face_id, false)` (xfaces.c):
    /// resolve a named face (symbol or string) merged over `base`, returning
    /// `None` without recording a diagnostic when `val` does not name a defined
    /// or remapped face.
    pub(crate) fn resolve_remapped_derived_face_over(
        &self,
        remapping: BufferFaceRemapping,
        base: &ResolvedFace,
        val: &Value,
    ) -> Option<ResolvedFace> {
        let name = Self::face_name_from_value(val)?;
        if name == "nil" {
            return None;
        }
        let remapped = Self::buffer_face_remapping_specs(remapping, name).is_some();
        if !remapped && (name == "default" || self.face_table.get(name).is_none()) {
            return None;
        }
        let mut remap_stack = Vec::new();
        self.resolve_buffer_named_face_overlay_spec_inner(
            remapping,
            name,
            &mut remap_stack,
            0,
            FaceReferenceDiagnostics::Suppress,
        )
        .map(|contribution| {
            self.apply_specified_face_over(base, &contribution.face, contribution.identity.as_ref())
        })
    }

    /// Resolve NAME in a captured displayed-window face environment.
    ///
    /// Keeping this operation beside the remapping interpreter prevents
    /// structural window decorations from reimplementing GNU's
    /// `lookup_named_face(window, ...)` semantics. Basic faces retain their
    /// canonical cache slot only when remapping provably cannot affect them;
    /// other named faces are content-addressed by the frame arena.
    pub(crate) fn resolve_remapped_named_face(
        &self,
        remapping: BufferFaceRemapping,
        name: &str,
    ) -> ResolvedFace {
        if let Some(face_id) = BasicFaceId::from_name(name) {
            return self.resolve_remapped_basic_face(remapping, face_id);
        }
        if remapping.alist().is_none_or(Value::is_nil) {
            return self.resolve_named_face(name);
        }

        let base = (*self.default_face).clone();
        let mut resolved = self
            .resolve_remapped_face_value_over(remapping, &base, &Value::from_sym_id(intern(name)))
            .unwrap_or(base);
        resolved.face_id = BasicFaceId::SENTINEL;
        resolved.canonical_tty_role = None;
        resolved.tty_space_identity = TtySpaceIdentity::Unknown;
        resolved.lisp_name = Some(std::sync::Arc::from(name));
        resolved
    }

    /// Resolve a fixed DEFSYM face in a captured displayed-window face
    /// environment: the same remapping interpreter and basic fastpath as
    /// [`Self::resolve_remapped_named_face`], with the identity supplied by
    /// the caller instead of re-interned from the spelling.
    pub(crate) fn resolve_remapped_fixed_face(
        &self,
        remapping: BufferFaceRemapping,
        handle: WellKnown,
    ) -> ResolvedFace {
        let name = handle.name();
        if let Some(face_id) = BasicFaceId::from_name(name) {
            return self.resolve_remapped_basic_face(remapping, face_id);
        }
        if remapping.alist().is_none_or(Value::is_nil) {
            return self.resolve_fixed_face(handle);
        }
        let base = (*self.default_face).clone();
        let mut resolved = self
            .resolve_remapped_face_value_over(remapping, &base, &Value::symbol(handle))
            .unwrap_or(base);
        resolved.face_id = BasicFaceId::SENTINEL;
        resolved.canonical_tty_role = None;
        resolved.tty_space_identity = TtySpaceIdentity::Unknown;
        resolved.lisp_name = Some(std::sync::Arc::from(name));
        resolved
    }

    /// Keep a caller-owned named symbol through frame resolution.
    ///
    /// The basic-face fast path and the remap `assq` both key on the symbol
    /// object. A canonical interned symbol still uses the name-keyed
    /// interpreter, because interning that spelling returns the same object.
    /// An uninterned object is never re-interned and never passed through
    /// `BasicFaceId::from_name`.
    pub(crate) fn resolve_remapped_named_face_producer(
        &self,
        remapping: BufferFaceRemapping,
        value: Value,
    ) -> Option<ResolvedFace> {
        let name = value.as_bare_symbol_name()?;
        if let Some(face_id) = basic_face_id_for_symbol_object(value) {
            return Some(self.resolve_remapped_basic_face(remapping, face_id));
        }
        if remapping.alist().is_none_or(Value::is_nil) {
            return self.resolve_named_face_producer(value);
        }
        if value
            .as_bare_symbol_id()
            .is_some_and(neovm_core::emacs_core::intern::is_canonical_id)
        {
            return Some(self.resolve_remapped_named_face(remapping, name));
        }
        if let Some(specs) = Self::buffer_face_remapping_specs_eq(remapping, &value) {
            return Some(self.realize_exact_symbol_remap(remapping, value, specs));
        }
        self.resolve_named_face_producer(value)
    }

    /// Display merge for an `assq` hit on the exact symbol object.
    ///
    /// GNU starts the attribute vector at `unspecified` and merges the alist
    /// cdr (`get_lface_attributes`, src/xfaces.c:2152-2157). The face's own
    /// definition is not also merged.
    fn realize_exact_symbol_remap(
        &self,
        remapping: BufferFaceRemapping,
        value: Value,
        specs: Value,
    ) -> ResolvedFace {
        let base = (*self.default_face).clone();
        let mut resolved = self
            .resolve_remapped_face_value_over(remapping, &base, &specs)
            .unwrap_or(base);
        resolved.face_id = BasicFaceId::SENTINEL;
        resolved.canonical_tty_role = None;
        resolved.tty_space_identity = TtySpaceIdentity::Unknown;
        if let Some(name) = value.as_bare_symbol_name() {
            resolved.lisp_name = Some(std::sync::Arc::from(name));
        }
        resolved
    }

    /// GNU display_mode_line initializes its iterator with the selected
    /// active/inactive tab-line basic source, then lookup_basic_face applies
    /// buffer remapping (xdisp.c:3257-3290,28145; xfaces.c:5198-5199).
    pub(crate) fn resolve_buffer_tab_line_face<B: LayoutBufferView>(
        &self,
        buffer: &B,
        role: crate::display_face_policy::TabLineFaceRole,
    ) -> ResolvedFace {
        let remapping = BufferFaceRemapping::capture(buffer);
        if !self.has_tty_realization() {
            return self.resolve_remapped_basic_face(remapping, BasicFaceId::TabLine);
        }
        let mut resolved = self.resolve_remapped_named_face(remapping, role.name());
        // Keep every protocol basic ID unchanged. Both GNU tab-line roles can
        // coexist in one frame, so they cannot share the renderer's old slot
        // 19. The row request API explicitly uses zero to allocate a content-
        // addressed ID (display_row/mod.rs DisplayRowSourceRenderRequest::from_base_face);
        // its ordinary nonbasic SENTINEL would be treated as an assigned ID.
        resolved.face_id = 0;
        resolved
    }

    /// Merge all buffer face sources logically, then realize exactly once.
    pub(crate) fn resolve_buffer_face_sources_over<B: LayoutBufferView>(
        &self,
        buffer: &B,
        base: &ResolvedFace,
        sources: &OrderedFaceSources,
    ) -> Option<ResolvedFace> {
        self.resolve_remapped_face_sources_over(BufferFaceRemapping::capture(buffer), base, sources)
    }

    pub(crate) fn resolve_remapped_face_sources_over(
        &self,
        remapping: BufferFaceRemapping,
        base: &ResolvedFace,
        sources: &OrderedFaceSources,
    ) -> Option<ResolvedFace> {
        let mut remap_stack = Vec::new();
        let mut composition = UnresolvedFaceComposition::default();
        crate::cursor_source_dependencies::observe_face_collections(sources.values(), || {
            for value in sources.values() {
                composition.merge_optional(self.resolve_buffer_face_value_overlay_spec_inner(
                    remapping,
                    &value,
                    &mut remap_stack,
                    0,
                    FaceReferenceDiagnostics::Report,
                ));
            }
        });
        composition
            .realize_sources(self, base, sources)
            .map(|mut face| {
                face.frame_font = self.uses_frame_font(&face);
                face
            })
    }

    pub(crate) fn resolve_buffer_default_face<B: LayoutBufferView>(
        &self,
        buffer: &B,
    ) -> ResolvedFace {
        self.resolve_remapped_default_face(BufferFaceRemapping::capture(buffer))
    }

    pub(crate) fn resolve_remapped_default_face(
        &self,
        remapping: BufferFaceRemapping,
    ) -> ResolvedFace {
        // With no buffer-local remapping entry for `default`, the merged
        // result IS the frame default face: the fold below would apply an
        // all-unspecified overlay (`FaceSpecContribution::anonymous`) over
        // `self.default_face` — GNU's `merge_face_ref` over an un-remapped
        // `default` returns the definition unchanged (`merge_named_face`
        // assq miss, src/xfaces.c:3269-3295). Answer the common case with the
        // assq alone and skip the anonymous composition probe entirely.
        if Self::buffer_face_remapping_specs(remapping, "default").is_none() {
            return (*self.default_face).clone();
        }
        let mut remap_stack = Vec::new();
        self.resolve_buffer_face_value_overlay_spec_inner(
            remapping,
            &Value::symbol(&DEFAULT_FACE_NAME),
            &mut remap_stack,
            0,
            FaceReferenceDiagnostics::Report,
        )
        .map(|contribution| {
            self.apply_specified_face_over(
                &self.default_face,
                &contribution.face,
                contribution.identity.as_ref(),
            )
        })
        .unwrap_or_else(|| (*self.default_face).clone())
    }

    pub fn resolve_face_value_over(
        &self,
        base: &ResolvedFace,
        val: &Value,
    ) -> Option<ResolvedFace> {
        self.resolve_face_value_overlay_spec(*val, 0, FaceReferenceDiagnostics::Report)
            .map(|contribution| {
                let mut resolved = self.apply_specified_face_over(
                    base,
                    &contribution.face,
                    contribution.identity.as_ref(),
                );
                resolved.frame_font = self.uses_frame_font(&resolved);
                resolved
            })
    }

    /// Merge a frame-local GNU Lisp face over `base` without converting the
    /// numeric lface identity back through a string name.
    pub(crate) fn resolve_lisp_face_over(
        &self,
        base: &ResolvedFace,
        lisp_face_id: neovm_core::face::LispFaceId,
    ) -> Option<ResolvedFace> {
        let face_ref = self.face_table.lisp_face_ref(lisp_face_id)?;
        self.resolve_face_value_overlay_spec(face_ref, 0, FaceReferenceDiagnostics::Suppress)
            .map(|contribution| {
                self.apply_specified_face_over(
                    base,
                    &contribution.face,
                    contribution.identity.as_ref(),
                )
            })
    }

    pub(crate) fn lisp_face_ref(
        &self,
        lisp_face_id: neovm_core::face::LispFaceId,
    ) -> Option<Value> {
        self.face_table.lisp_face_ref(lisp_face_id)
    }

    pub(crate) fn resolve_face_sources_over(
        &self,
        base: &ResolvedFace,
        sources: &OrderedFaceSources,
    ) -> Option<ResolvedFace> {
        let mut composition = UnresolvedFaceComposition::default();
        for value in sources.values() {
            composition.merge_optional(self.resolve_face_value_overlay_spec(
                value,
                0,
                FaceReferenceDiagnostics::Report,
            ));
        }
        composition
            .realize_sources(self, base, sources)
            .map(|mut face| {
                face.frame_font = self.uses_frame_font(&face);
                face
            })
    }

    /// Resolve face attributes at a buffer position.
    ///
    /// Reads "face" and "font-lock-face" text properties, collects overlay
    /// faces (sorted by priority), merges them via `FaceTable`, and produces
    /// a fully-realized `ResolvedFace`.
    ///
    /// `next_check` is set to the minimum of all property change positions
    /// so the caller can skip per-character lookups until that boundary.
    fn face_at_pos<B: LayoutBufferView>(
        &self,
        buffer: &B,
        charpos: usize,
        next_check: &mut usize,
    ) -> ResolvedFace {
        self.face_at_pos_impl(buffer, charpos, next_check, FaceOverlaySource::BufferTree)
    }

    pub(crate) fn face_at_pos_with_line_overlays<B: LayoutBufferView>(
        &self,
        buffer: &B,
        charpos: usize,
        next_check: &mut usize,
        line_overlays: LineOverlayWindow<'_>,
    ) -> ResolvedFace {
        self.face_at_pos_impl(
            buffer,
            charpos,
            next_check,
            FaceOverlaySource::PreFetched(line_overlays),
        )
    }

    fn resolve_face_inputs_at_pos<B: LayoutBufferView>(
        &self,
        buffer: &B,
        charpos: CharPos0,
        face_lookup: &LayoutCharPropertyLookup,
        charset_lookup: &LayoutCharPropertyLookup,
        overlay_source: FaceOverlaySource<'_>,
    ) -> PositionFaceInputs {
        let bytepos = buffer_charpos_to_emacs_byte_pos(buffer, charpos);
        let mut min_next = buffer.layout_point_max_char_pos().get();

        // GNU redisplay asks `Fget_text_property' for the effective `face':
        // direct value, category fallback, configured aliases such as
        // `font-lock-face', then `default-text-properties'.
        let face_prop = face_lookup.text_value_at_char_pos(buffer, charpos);

        // Update next_check from the next raw text-property interval boundary
        // (single `find_id`, zero plist/cons reads).
        if let Some(nc) = buffer.layout_next_text_prop_boundary_after_char_pos(charpos) {
            min_next = min_next.min(nc.get());
        }

        // Overlay faces are collected once by the shared resolver (ascending
        // priority, windowed overlays filtered to this window). Merge each in
        // order; higher priority wins by being applied last.
        let overlays = match overlay_source {
            FaceOverlaySource::PreFetched(window) => face_lookup
                .overlay_faces_at_from_line_overlays(
                    buffer,
                    bytepos,
                    self.current_window_id.get(),
                    window.overlays(),
                ),
            FaceOverlaySource::BufferTree => {
                face_lookup.overlay_faces_at(buffer, bytepos, self.current_window_id.get())
            }
        };

        // GNU `face_for_char` (`src/fontset.c:991-1003`, `src/xdisp.c:8733`):
        // read `Fget_char_property (pos, Qcharset, Qnil)` (buffer overlays
        // without window filtering, then text properties + category + aliases
        // + default-text-properties) and remap via `font-encoding-charset-alist`.
        let preferred_charset = if charset_lookup.may_exist_at(buffer, bytepos) {
            charset_lookup
                .overlay_or_text_value_at(buffer, bytepos, None)
                .and_then(|prop| {
                    self.resolve_preferred_charset_prop(
                        buffer.layout_buffer_local_value(LayoutVar::FontEncodingCharsetAlist),
                        prop,
                    )
                })
        } else {
            None
        };

        // Also consider overlay boundaries so next_check doesn't skip past
        // positions where an overlay starts or ends. When a pre-fetched line
        // overlay window is provided, any boundary in `(bytepos, window.end_byte()]`
        // is already in that window and gives the exact next overlay boundary
        // without re-walking the overlay endpoint B+ tree.
        let next_overlay_byte = match overlay_source {
            FaceOverlaySource::PreFetched(window) => {
                match window.next_check_boundary_after(bytepos) {
                    LineOverlayBoundary::Exact(boundary)
                    | LineOverlayBoundary::WindowEnd(boundary) => Some(boundary),
                    LineOverlayBoundary::AtOrPastWindowEnd => buffer
                        .layout_overlays()
                        .next_boundary_after_emacs_byte_pos(bytepos),
                }
            }
            FaceOverlaySource::BufferTree => buffer
                .layout_overlays()
                .next_boundary_after_emacs_byte_pos(bytepos),
        };
        if let Some(nb) = next_overlay_byte {
            min_next = min_next.min(buffer_emacs_byte_pos_to_charpos(buffer, nb));
        }

        PositionFaceInputs {
            face_prop,
            overlays,
            preferred_charset,
            next_check: min_next,
        }
    }

    fn face_at_pos_impl<B: LayoutBufferView>(
        &self,
        buffer: &B,
        charpos: usize,
        next_check: &mut usize,
        overlay_source: FaceOverlaySource<'_>,
    ) -> ResolvedFace {
        let base = self.resolve_buffer_default_face(buffer);
        let face_lookup =
            LayoutCharPropertyLookup::new(buffer, Value::symbol(OVERLAY_FACE_PROPERTY));
        let charset_lookup = LayoutCharPropertyLookup::new(buffer, Value::symbol(CHARSET_PROPERTY));
        let inputs = self.resolve_face_inputs_at_pos(
            buffer,
            CharPos0::new(charpos),
            &face_lookup,
            &charset_lookup,
            overlay_source,
        );
        let sources = inputs.overlays.into_sources(inputs.face_prop);
        let mut resolved = self
            .resolve_buffer_face_sources_over(buffer, &base, &sources)
            .unwrap_or(base);
        resolved.preferred_charset = inputs.preferred_charset;
        *next_check = inputs.next_check;
        resolved
    }

    /// Resolve the base face for an overlay `before-string' or
    /// `after-string'.
    ///
    /// GNU redisplay treats overlay strings specially: their base face depends
    /// only on text properties at the anchor position and ignores overlay
    /// faces/current iterator face.  The overlay string's own text properties
    /// are merged later by the Lisp string display-source iterator.
    pub(crate) fn face_for_overlay_string<B: LayoutBufferView>(
        &self,
        buffer: &B,
        anchor_charpos: usize,
        next_check: &mut usize,
    ) -> ResolvedFace {
        let charpos = CharPos0::new(anchor_charpos);
        let mut min_next = buffer.layout_point_max_char_pos().get();
        let remapping = BufferFaceRemapping::capture(buffer);
        let mut resolved = self.resolve_remapped_default_face(remapping);
        let face_prop =
            LayoutCharPropertyLookup::new(buffer, Value::symbol(&OVERLAY_FACE_PROPERTY))
                .text_value_at_char_pos(buffer, charpos);
        let generic_lookup = face_prop.is_some_and(|value| !value.is_nil())
            || remapping.alist().is_some_and(|alist| !alist.is_nil());
        if let Some(face_prop) = face_prop
            && let Some(next) = self.resolve_buffer_face_value_over(buffer, &resolved, &face_prop)
        {
            resolved = next;
        }
        if generic_lookup {
            resolved.require_generic_tty_lookup();
        }

        if let Some(nc) = buffer.layout_next_text_prop_boundary_after_char_pos(charpos) {
            min_next = min_next.min(nc.get());
        }

        *next_check = min_next;
        resolved
    }

    pub(crate) fn base_face_for_origin<B: LayoutBufferView>(
        &self,
        buffer: Option<&B>,
        origin: &DisplayOrigin,
        policy: BaseFacePolicy,
        next_check: &mut usize,
    ) -> ResolvedFace {
        match policy {
            BaseFacePolicy::BufferFaceIncludingOverlays => {
                let buffer = buffer.expect("buffer text face policy requires a buffer");
                let DisplayOrigin::BufferText { charpos } = origin else {
                    unreachable!(
                        "buffer text face policy received incompatible origin: {origin:?}"
                    );
                };
                self.face_at_pos(buffer, charpos.get(), next_check)
            }
            BaseFacePolicy::OverlayStringAtAnchor => {
                let buffer = buffer.expect("overlay string face policy requires a buffer");
                let DisplayOrigin::OverlayString { anchor_charpos, .. } = origin else {
                    unreachable!(
                        "overlay string face policy received incompatible origin: {origin:?}"
                    );
                };
                self.face_for_overlay_string(buffer, anchor_charpos.get(), next_check)
            }
            BaseFacePolicy::DisplayPropertyUnderlyingFace => {
                let buffer = buffer.expect("display property face policy requires a buffer");
                let DisplayOrigin::DisplayPropertyString { anchor_charpos, .. } = origin else {
                    unreachable!(
                        "display property face policy received incompatible origin: {origin:?}"
                    );
                };
                // GNU `xdisp.c:8714-8733` + `fontset.c:991`: when displaying a
                // `display` replacement string, `it->string` is the string, so
                // `Fget_char_property (IT_STRING_CHARPOS (*it), Qcharset, it->string)`
                // reads `charset` from the replacement string, NOT the anchor
                // buffer character.
                let mut face = self.face_at_pos(buffer, anchor_charpos.get(), next_check);
                face.preferred_charset = None;
                face
            }
            BaseFacePolicy::BufferRemappedBasicFace(face_id) => {
                let buffer = buffer.expect("buffer-remapped basic face policy requires a buffer");
                self.resolve_remapped_basic_face(BufferFaceRemapping::capture(buffer), face_id)
            }
            BaseFacePolicy::FrameBasicFace(face_id) => {
                self.resolve_fixed_face(basic_face_symbol(face_id))
            }
        }
    }

    pub(crate) fn default_base_face_for_origin<B: LayoutBufferView>(
        &self,
        buffer: Option<&B>,
        origin: &DisplayOrigin,
        next_check: &mut usize,
    ) -> ResolvedFace {
        self.base_face_for_origin(
            buffer,
            origin,
            origin.default_base_face_policy(),
            next_check,
        )
    }

    pub(crate) fn default_base_face_for_origin_without_buffer(
        &self,
        origin: &DisplayOrigin,
    ) -> ResolvedFace {
        match origin.default_base_face_policy() {
            BaseFacePolicy::FrameBasicFace(face_id) => {
                self.resolve_fixed_face(basic_face_symbol(face_id))
            }
            BaseFacePolicy::BufferRemappedBasicFace(_) => {
                panic!("display origin {origin:?} requires a buffer for basic-face remapping")
            }
            policy => {
                panic!(
                    "display origin {origin:?} requires a buffer for base face policy {policy:?}"
                )
            }
        }
    }

    /// Extract face name(s) from a Lisp Value.
    ///
    /// Face property values can be:
    /// - A symbol naming a face: `Value::Symbol(id)` -> `vec!["face-name"]`
    /// - A list of symbols: each element is a face name
    /// - Nil: no face
    /// - Otherwise: empty vec (unrecognized format)
    pub fn resolve_face_value(val: &Value) -> Vec<String> {
        match val.kind() {
            ValueKind::Nil => Vec::new(),
            ValueKind::Symbol(_) => {
                if let Some(name) = val.as_bare_symbol_name() {
                    if name == "nil" {
                        Vec::new()
                    } else {
                        vec![name.to_string()]
                    }
                } else {
                    Vec::new()
                }
            }
            ValueKind::Cons => {
                // Could be a list of face names, or a plist of face attributes.
                if let Some(items) = list_to_vec(val) {
                    // Check if first item is a keyword (plist like :foreground "red")
                    if Self::face_spec_is_plist(&items) {
                        // Plist face — handled by face_at_pos via face_from_plist().
                        // Return a sentinel that face_at_pos recognizes.
                        vec!["--plist-face--".to_string()]
                    } else {
                        // List of face name symbols.
                        items
                            .iter()
                            .filter_map(|item| {
                                item.as_bare_symbol_name()
                                    .filter(|n| *n != "nil")
                                    .map(|n| n.to_string())
                            })
                            .collect()
                    }
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    /// Parse an inline face plist like `(:foreground "red" :weight bold)` into
    /// a `Face` object.  Handles the same keywords as GNU Emacs face specs.
    pub fn face_from_plist(&self, val: &Value) -> Option<NeoFace> {
        let items = list_to_vec(val)?;
        Some(NeoFace::from_plist_realized_with_platform(
            "--inline--",
            &items,
            self.plist_palette(),
            self.face_table.platform_colors(),
        ))
    }

    /// Convert a neovm-core `Face` into a fully-realized `ResolvedFace`.
    ///
    /// Unset fields fall back to the default face.  Handles `inverse_video`,
    /// `FaceHeight` (absolute/relative), underline, overline, strike-through,
    /// box, overstrike, and extend.
    #[inline]
    pub fn realize_face(&self, face: &NeoFace) -> ResolvedFace {
        self.realize_face_with_source(face, FaceRealizationSource::MergeOverDefault)
    }

    fn realize_face_with_source(
        &self,
        face: &NeoFace,
        source: FaceRealizationSource,
    ) -> ResolvedFace {
        let mut rf = (*self.default_face).clone();
        // The clone starts from the default face; an anonymous face must not
        // inherit its *name*. Named resolvers overwrite this after realizing.
        rf.lisp_name = None;
        match source {
            FaceRealizationSource::MergeOverDefault => {
                rf.retain_source_over(self, &self.default_face, face, None)
            }
            FaceRealizationSource::Complete(source) => {
                rf.source_attributes = Some(source);
                rf.canonical_tty_role = None;
                rf.tty_space_identity = TtySpaceIdentity::Unknown;
            }
        }

        FaceColorAttributes::from_base(&self.default_face)
            .merge(face)
            .realize(self.near_same_color_threshold)
            .install(&mut rf);
        rf.sync_defaulted_decoration_colors();

        // Font style (family, foundry, weight, slant+italic, width)
        rf.apply_neo_face_font_style(face);
        // Font height
        if let Some(h) = &face.height {
            (rf.font_size, rf.font_height_tenths) = self.resolve_face_height(
                h,
                self.default_face.font_size,
                self.default_face.font_height_tenths,
            );
        }

        // Underline
        match &face.underline {
            FaceDecoration::Unspecified => {}
            FaceDecoration::Disabled => {
                rf.underline_style = 0;
                rf.underline_position = NeoUnderlinePosition::FontMetric;
                rf.underline_color = 0;
                rf.terminal_underline_color = None;
                rf.defaulted_decorations
                    .set(DefaultedDecorationColors::UNDERLINE_FG, false);
            }
            FaceDecoration::Enabled(underline) => {
                rf.underline_style = underline_style_to_u8(&underline.style);
                rf.underline_position = underline.position;
                // GNU draws `:underline t` (no explicit color) in the face's
                // foreground -- e.g. `nobreak-space` inherits `escape-glyph`'s
                // brown fg and underlines in that same brown. Default the
                // unspecified color to `rf.fg` here (fg is applied earlier in
                // this merge), mirroring the box-border resolution below so a
                // downstream pixel-0 underline color means "explicit black"
                // uniformly with box.
                rf.underline_color = underline
                    .color
                    .as_ref()
                    .map(color_to_pixel)
                    .unwrap_or(rf.fg);
                rf.defaulted_decorations.set(
                    DefaultedDecorationColors::UNDERLINE_FG,
                    underline.color.is_none(),
                );
                // GNU does NOT default the terminal slot to the foreground:
                // `realize_tty_face` leaves `face->underline_color` at 0 for an
                // underline with no `:color` of its own (src/xfaces.c:6741,
                // :6756) and for `(:color foreground-color)` (:6772-6773), and
                // `turn_on_face` emits nothing for 0 (src/term.c:2120).
                rf.terminal_underline_color =
                    underline.color.as_ref().and_then(|color| color.terminal);
            }
        }
        // Overline
        if let Some(over) = face.overline {
            rf.overline = over;
            // GNU draws `:overline t` (no explicit color) in the face
            // foreground, like `:underline t` and `:box t`. Explicit
            // `:overline COLOR` (just below) overrides.
            if over {
                rf.overline_color = rf.fg;
                rf.defaulted_decorations
                    .set(DefaultedDecorationColors::OVERLINE_FG, true);
            } else {
                rf.defaulted_decorations
                    .set(DefaultedDecorationColors::OVERLINE_FG, false);
            }
        }
        if let Some(c) = &face.overline_color {
            rf.overline_color = color_to_pixel(c);
            rf.defaulted_decorations
                .set(DefaultedDecorationColors::OVERLINE_FG, false);
        }
        // Strike-through
        if let Some(st) = face.strike_through {
            rf.strike_through = st;
            // Same rule for `:strike-through t` -> face foreground.
            if st {
                rf.strike_through_color = rf.fg;
                rf.defaulted_decorations
                    .set(DefaultedDecorationColors::STRIKE_THROUGH_FG, true);
            } else {
                rf.defaulted_decorations
                    .set(DefaultedDecorationColors::STRIKE_THROUGH_FG, false);
            }
        }
        if let Some(c) = &face.strike_through_color {
            rf.strike_through_color = color_to_pixel(c);
            rf.defaulted_decorations
                .set(DefaultedDecorationColors::STRIKE_THROUGH_FG, false);
        }
        // Box border
        apply_box_border(&mut rf, &face.box_border);
        // Extend
        if let Some(ext) = face.extend {
            rf.extend = ext;
        }
        // Overstrike
        if face.overstrike {
            rf.overstrike = true;
        }

        // Stipple: realize the `:stipple` spec to the XBM pattern the renderer
        // tiles behind glyphs. GNU realizes `LFACE_STIPPLE_INDEX` to a pixmap
        // id in `face->stipple`; neomacs keeps the small bitmap on the face.
        if let Some(pat) = self.realize_stipple(face) {
            rf.stipple = Some(std::sync::Arc::new(pat));
        }

        self.apply_cached_gui_distant_decision(&mut rf);
        rf
    }

    /// Realize a face's inline `:stipple (WIDTH HEIGHT DATA)` bitmap spec into
    /// the XBM [`StipplePattern`](neomacs_display_protocol::StipplePattern) the
    /// renderer tiles. Returns `None` when the face specifies no stipple (or a
    /// non-inline file/symbol form, which is not yet loaded); callers keep the
    /// base face's stipple in that case, matching GNU merge semantics.
    fn realize_stipple(&self, face: &NeoFace) -> Option<neomacs_display_protocol::StipplePattern> {
        let spec = face.stipple.as_ref()?;
        // Inline `(WIDTH HEIGHT DATA)` bitmap spec (what `indent-bars` emits).
        // GNU `load_pixmap` (src/xfaces.c:872-896) first checks `bitmap-spec-p`
        // and then reads only the first three elements with `Fcar`/`Fcdr`, so a
        // spec such as `(8 2 "ab" extra)` or `(8 2 "ab" . 7)` renders its
        // pattern, and one whose DATA is too short for its size does not.
        if spec.is_cons() {
            if !neovm_core::emacs_core::builtins::bitmap_spec_p(*spec) {
                return None;
            }
            let width = spec.cons_car().as_fixnum()?;
            let rest = spec.cons_cdr();
            let height = rest.cons_car().as_fixnum()?;
            let data = rest.cons_cdr().cons_car();
            let data = data.as_lisp_string()?;
            return Some(neomacs_display_protocol::StipplePattern {
                width: u32::try_from(width).ok()?,
                height: u32::try_from(height).ok()?,
                bits: data.as_bytes().to_vec(),
            });
        }
        // A named built-in bitmap (`gray`/`gray1`/`gray3`/...) or an XBM file.
        if let Some(name) = spec.as_utf8_str() {
            return stipple_from_name_or_file(name);
        }
        None
    }

    /// Resolve a face from a Lisp Value (as found in overlay "face" property).
    ///
    /// Returns None if the value doesn't specify any known face names.
    pub fn resolve_face_from_value(&self, val: &Value) -> Option<ResolvedFace> {
        self.resolve_face_value_over(&self.default_face, val)
    }
}

fn underline_style_to_u8(style: &NeoUnderlineStyle) -> u8 {
    style.gnu_code()
}

fn apply_box_border(face: &mut ResolvedFace, border: &FaceDecoration<NeoBoxBorder>) {
    match border {
        FaceDecoration::Unspecified => {}
        FaceDecoration::Disabled => {
            face.box_type = 0;
            face.box_line_width = BoxLineWidth::default();
            face.defaulted_decorations
                .set(DefaultedDecorationColors::BOX_FG, false);
            face.defaulted_decorations
                .set(DefaultedDecorationColors::BOX_BG, false);
        }
        FaceDecoration::Enabled(border) => {
            face.box_type = border.style.gnu_code();
            if let Some(color) = &border.color {
                face.box_color = color_to_pixel(color);
                face.defaulted_decorations
                    .set(DefaultedDecorationColors::BOX_FG, false);
                face.defaulted_decorations
                    .set(DefaultedDecorationColors::BOX_BG, false);
            } else {
                match border.style {
                    NeoBoxStyle::Simple => {
                        face.box_color = face.fg;
                        face.defaulted_decorations
                            .set(DefaultedDecorationColors::BOX_FG, true);
                        face.defaulted_decorations
                            .set(DefaultedDecorationColors::BOX_BG, false);
                    }
                    // GNU flat-button uses the face background directly;
                    // 3D relief uses it as the base of the shadow colors.
                    NeoBoxStyle::Flat | NeoBoxStyle::Raised | NeoBoxStyle::Pressed => {
                        face.box_color = face.bg;
                        face.defaulted_decorations
                            .set(DefaultedDecorationColors::BOX_FG, false);
                        face.defaulted_decorations
                            .set(DefaultedDecorationColors::BOX_BG, true);
                    }
                }
            }
            face.box_line_width = BoxLineWidth::from_gnu_pair(border.vertical_width, border.width);
        }
    }
}

#[cfg(test)]
#[path = "neovm_bridge/tests/neovm_bridge_test.rs"]
mod tests;

#[cfg(test)]
#[path = "neovm_bridge/tests/tty_space_identity_test.rs"]
mod tty_space_identity_test;

#[cfg(test)]
#[path = "neovm_bridge/tests/tty_paint_memo_test.rs"]
mod tty_paint_memo_test;

#[cfg(test)]
#[path = "neovm_bridge/tests/face_cache_speculation_test.rs"]
mod face_cache_speculation_test;

#[cfg(test)]
#[path = "neovm_bridge/tests/resolved_identity_test.rs"]
mod resolved_identity_test;

#[cfg(test)]
#[path = "neovm_bridge/tests/composed_source_pin_test.rs"]
mod composed_source_pin_test;

#[cfg(test)]
#[path = "neovm_bridge/tests/line_count_test.rs"]
mod line_count_test;

#[cfg(test)]
#[path = "neovm_bridge/tests/rows_face_witness_test.rs"]
mod rows_face_witness_test;

#[cfg(test)]
#[path = "neovm_bridge/tests/tty_realization_pin_test.rs"]
mod tty_realization_pin_test;

#[cfg(test)]
#[path = "neovm_bridge/tests/face_producer_transport_test.rs"]
mod face_producer_transport_test;
