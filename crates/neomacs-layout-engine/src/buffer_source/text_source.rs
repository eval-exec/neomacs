use std::cell::Cell;

use crate::buffer_source::mouse_face::{MouseFaceRuns, MouseFaceStableRun, ResolvedMouseFace};
use crate::buffer_source::producer::frame::{
    DisplayReplacementExtentLookup, ReplacementCoveredSpan,
};
use crate::display_item::{
    BufferDisplayPropertyReplacementItem, BufferDisplayReplacementSource, DisplayItem,
    DisplayItemKind, DisplayItemLayout, DisplayLineHeightPolicy, DisplayLineSpacingPolicy,
    DisplayPointerAppearance, DisplayPointerSourceRange, DisplaySourceMappedText,
    DisplaySourcePosition, DisplayStringBoxBoundaries, DisplayTextRun, RenderFaceRef, SourceSpan,
};
use crate::display_property::DisplayPropertyClassification;
use crate::display_source::{
    DisplayItemSource, DisplayPropertySourceCursorAction, DisplayPropertySourceFaces,
    DisplayPropertySourcePlan, DisplaySourceContext, DisplaySourceResumeCursor,
    LispStringInvisibility, LispStringSourceStack, TextSourceCharClassification,
    classify_text_source_char, display_item_kind_for_text_source_char_with_tty_mapping,
};
use crate::neovm_bridge::{
    LayoutBufferView, LayoutCharPropertyLookup, OverlayDisplayString, RustTextPropAccess,
};
use crate::unicode::{EmacsTextSlice, EmacsTextStorage, decode_emacs_char};
use neomacs_display_protocol::face::BoxVerticalEdges;
use neovm_core::buffer::{BufferId, CharLen, CharPos0, EmacsByteLen, EmacsBytePos, EmacsByteRange};
use neovm_core::emacs_core::Value;
use neovm_core::emacs_core::emacs_char::EmacsChar;
use neovm_core::emacs_core::intern::WellKnown;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BufferTextDisplayReplacementMode {
    InlineSourceItems,
    TypedReplacementItem,
}

impl BufferTextDisplayReplacementMode {
    pub(crate) fn consumes_typed_replacements(self) -> bool {
        matches!(self, Self::TypedReplacementItem)
    }

    fn inlines_replacement_strings(self) -> bool {
        matches!(self, Self::InlineSourceItems)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum BufferTextCursorItem {
    Item(DisplayItem),
    DisplayPropertyReplacement(BufferDisplayPropertyReplacementItem),
    /// Overlay before/after-strings anchored at a buffer position, collected and
    /// GNU-ordered by the producer. INSERTION semantics (GNU `push_it (it,
    /// NULL)`): the buffer position does not advance, so the character at the
    /// anchor is produced next and the strings render in front of it.
    OverlayStrings(BufferOverlayStringsItem),
}

/// The overlay strings anchored at one buffer position, in GNU
/// `compare_overlay_entries` order.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BufferOverlayStringsItem {
    anchor_charpos: CharPos0,
    strings: Vec<OverlayDisplayString>,
    box_boundaries: DisplayStringBoxBoundaries,
}

/// The first and last characters in one non-empty, GNU-ordered overlay-string
/// element.  Word wrapping checks the first character before append and uses
/// the last character to determine whether the following buffer character may
/// open another wrap candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferOverlayStringWordWrapBoundary {
    first: char,
    last: char,
}

impl BufferOverlayStringWordWrapBoundary {
    pub(crate) const fn first(self) -> char {
        self.first
    }

    pub(crate) const fn last(self) -> char {
        self.last
    }
}

impl BufferOverlayStringsItem {
    pub(crate) fn anchor_charpos(&self) -> CharPos0 {
        self.anchor_charpos
    }

    pub(crate) fn strings(&self) -> &[OverlayDisplayString] {
        &self.strings
    }

    pub(crate) const fn box_boundaries(&self) -> DisplayStringBoxBoundaries {
        self.box_boundaries
    }

    /// Decode the boundary characters of the strings exactly as the display
    /// source does.  Collection rejects empty strings, but `Option` keeps this
    /// boundary total if another producer is added later.
    pub(crate) fn word_wrap_boundary(&self) -> Option<BufferOverlayStringWordWrapBoundary> {
        let mut first = None;
        let mut last = None;
        for entry in &self.strings {
            let string = entry.string.as_lisp_string()?;
            let Some((string_first, string_last)) =
                EmacsTextSlice::from_lisp_string(string).first_and_last_char()
            else {
                continue;
            };
            // Raw eight-bit bytes render as octal escapes (`\NNN`), never as
            // Unicode whitespace/hyphen break points.
            first.get_or_insert(string_first.as_rust_char().unwrap_or('\\'));
            last = Some(string_last.as_rust_char().unwrap_or('0'));
        }
        Some(BufferOverlayStringWordWrapBoundary {
            first: first?,
            last: last?,
        })
    }
}

/// A `DisplayItemSource` that reads plain buffer text (with face and display
/// property boundaries) and emits `DisplayItem` values for the shared row
/// renderer. The main buffer walk consumes this cursor through the source-walk
/// bridge, which preserves typed display items while splitting text runs only
/// where the remaining buffer walk still needs per-character wrap/cursor
/// decisions.
/// The exclusive end of a plain text run: STRICTLY past the run's start. An
/// empty run is unrepresentable — issue #445: a composition-start limit
/// clamped ONTO the run's start once produced an empty `TextRun`, whose
/// missing source character made consumption refuse the item and the walk
/// abandon the row, committing it blank.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NonEmptyRunEnd(CharPos0);

impl NonEmptyRunEnd {
    /// `scanned_end`, floored at `start + 1` (progress is structural) and
    /// never clamped below that floor by `limit`: a limit at or before the
    /// run's start cannot yield a run, and honouring it would re-create the
    /// empty run.
    pub(crate) fn past(start: CharPos0, scanned_end: CharPos0, limit: CharPos0) -> Self {
        let floor = start.add_len(CharLen::new(1));
        Self(scanned_end.max(floor).min(limit.max(floor)))
    }

    pub(crate) fn get(self) -> CharPos0 {
        self.0
    }
}

/// Cached overlay boundary & emptiness span within the immutable buffer view.
///
/// Within `(anchor_byte, end_byte)` strictly, NO overlay starts or ends, so no
/// `before-string` / `after-string` can be anchored there and the set of
/// covering overlays cannot change. Once a point query at `empty_from_byte`
/// (`anchor_byte <= empty_from_byte < end_byte`) proves zero overlays cover it,
/// `EmptyCovering` certifies that EVERY position in `[empty_from_byte, end_byte)`
/// has zero covering overlays.
#[derive(Clone, Copy, Debug)]
enum OverlaySpanCache {
    BoundaryOnly {
        anchor_byte: EmacsBytePos,
        end_byte: EmacsBytePos,
        end_char: CharPos0,
    },
    EmptyCovering {
        anchor_byte: EmacsBytePos,
        empty_from_byte: EmacsBytePos,
        end_byte: EmacsBytePos,
        end_char: CharPos0,
    },
}

impl OverlaySpanCache {
    #[inline]
    fn boundary_for(self, byte: EmacsBytePos, char_pos: CharPos0) -> Option<CharPos0> {
        let (anchor_byte, end_byte, end_char) = match self {
            Self::BoundaryOnly {
                anchor_byte,
                end_byte,
                end_char,
            }
            | Self::EmptyCovering {
                anchor_byte,
                end_byte,
                end_char,
                ..
            } => (anchor_byte, end_byte, end_char),
        };
        (anchor_byte <= byte && byte < end_byte && char_pos < end_char).then_some(end_char)
    }

    /// True when `byte` lies strictly between two adjacent overlay endpoints
    /// (`anchor_byte < byte < end_byte`), proving no overlay starts or ends at
    /// `byte` (so no `before-string` / `after-string` can be anchored there).
    #[inline]
    fn has_no_overlay_endpoints_at(self, byte: EmacsBytePos) -> bool {
        let (anchor_byte, end_byte) = match self {
            Self::BoundaryOnly {
                anchor_byte,
                end_byte,
                ..
            }
            | Self::EmptyCovering {
                anchor_byte,
                end_byte,
                ..
            } => (anchor_byte, end_byte),
        };
        anchor_byte < byte && byte < end_byte
    }

    /// True when zero overlays cover `byte`.
    #[inline]
    fn has_no_covering_overlays_at(self, byte: EmacsBytePos) -> bool {
        matches!(
            self,
            Self::EmptyCovering {
                empty_from_byte,
                end_byte,
                ..
            } if empty_from_byte <= byte && byte < end_byte
        )
    }

    /// Promote a `BoundaryOnly` span to `EmptyCovering` once a point query at
    /// `byte` observes zero covering overlays.
    #[inline]
    fn mark_empty_at(self, byte: EmacsBytePos) -> Self {
        match self {
            Self::BoundaryOnly {
                anchor_byte,
                end_byte,
                end_char,
            } if anchor_byte <= byte && byte < end_byte => Self::EmptyCovering {
                anchor_byte,
                empty_from_byte: byte,
                end_byte,
                end_char,
            },
            Self::EmptyCovering {
                anchor_byte,
                empty_from_byte,
                end_byte,
                end_char,
            } if anchor_byte <= byte && byte < empty_from_byte => Self::EmptyCovering {
                anchor_byte,
                empty_from_byte: byte,
                end_byte,
                end_char,
            },
            other => other,
        }
    }
}

pub(crate) struct BufferTextSourceCursor<'a, B: LayoutBufferView + ?Sized> {
    buffer_id: BufferId,
    buffer: &'a B,
    /// The window this cursor lays out for, so overlay `window` properties are
    /// honored (`overlay_applies_to_window`): faces, `display`, and `mouse-face`
    /// contributed by a windowed overlay (e.g. hl-line non-sticky) apply only in
    /// that window. `None` for non-window contexts (unrestricted, matching GNU).
    window_id: Option<u64>,
    point_charpos: Option<CharPos0>,
    char_pos: CharPos0,
    end: CharPos0,
    /// Absolute ordinary-run allocation limit for this exclusive query walk.
    /// Complete composition/display elements still use the real semantic end.
    /// No Lisp state or mutable cache is shared between independent mutators.
    ordinary_run_horizon: Option<CharPos0>,
    /// Per-scan ordinary-run allowance in characters, the live window walk's
    /// mirror of the GNU display-line bound: how many source characters one
    /// display row can possibly consume — window columns plus one past the
    /// edge for the continuation/truncation decision and composition slack
    /// (`move_it_in_display_line_to`, src/xdisp.c:10109, stops a row against
    /// `it->last_visible_x` at src/xdisp.c:10422-10451; see
    /// `WindowParams::display_line_scan_budget_chars`). Each run scan from
    /// `start` may reach at most `start + budget`, so a newline-less tail
    /// cannot make every visible row walk the remaining buffer the way GNU's
    /// iterator never does. Unlike the absolute horizon this is relative, so
    /// progress is structural — a budget of at least one character always
    /// advances — and no retry machinery is needed. Splitting a run early is
    /// a pure re-chunking: rows wrap and truncate mid-run today, and a row
    /// that still has columns left simply pulls the next chunk, so the
    /// produced stream only coarsens its batching.
    /// `None` (query walks, which own their own absolute horizon) keeps scans
    /// unbounded. Walk-owned allowance; no shared Lisp state.
    ordinary_run_scan_budget: Option<CharLen>,
    // Absolute mappings within this immutable view. Decoding establishes the
    // current and next byte positions; a separate lookup slot keeps distant
    // property boundaries from displacing that sequential pair. Rewinds may
    // miss, but all cached mappings remain valid until the view is dropped.
    decoded_byte_positions: Cell<[(CharPos0, EmacsBytePos); 2]>,
    looked_up_byte_position: Cell<(CharPos0, EmacsBytePos)>,
    /// While the cursor sits before this position, plain text runs are produced
    /// ONE CHARACTER AT A TIME.
    ///
    /// The multi-character `TextRun` is a batching optimization over GNU's
    /// strictly one-element-at-a-time producer; the renderer declines it for the
    /// rest of a run it has already refused, because it will render that run
    /// character by character anyway (overflow, cursor capture and the word-wrap
    /// candidate hook are all per character). Without this the renderer re-reads
    /// — and re-measures — the whole remaining run once per character: measured
    /// at 79x the run measurements and 77x the measured characters on a
    /// 2000-character wrapped line.
    ///
    /// It is a HINT, not state the output depends on: losing it costs run
    /// batching and nothing else, which is what separates it from the pending
    /// queue it replaces. It expires by position, so a skip past `end` (the
    /// truncation or invisible skip) self-heals.
    char_granularity_end: Option<CharPos0>,
    /// The position whose overlay strings have already been produced.
    ///
    /// The overlay-strings element carries INSERTION semantics, so producing it
    /// does not advance the cursor: without this marker the same anchor would be
    /// surfaced again on the very next production and the strings would repeat
    /// forever. It is the minimal form of GNU's `push_it (it, NULL)` frame —
    /// pushed at a position, popped when its content is exhausted, resuming at
    /// exactly the position it was pushed at.
    ///
    /// A word-wrap retry clears this marker when its checkpoint precedes the
    /// string, replaying the complete insertion element like GNU RESTORE_IT.
    /// A character-wrap retry preserves it because the already-drawn string is
    /// not part of the overflowing buffer character.
    overlay_strings_produced_at: Option<CharPos0>,
    base_face: RenderFaceRef,
    has_display_table: bool,
    tty_glyphless_char_display: crate::neovm_bridge::TtyGlyphlessCharDisplay,
    replacement_strings: LispStringSourceStack,
    mouse_faces: MouseFaceRuns<'a, B>,
    /// Stop position within this immutable view. Valid only for queries in
    /// [start, end): wrap rewinds and replacement lookahead may query elsewhere.
    property_boundary_run: Cell<Option<(CharPos0, CharPos0)>>,
    /// Cached overlay endpoint boundary & empty-covering span so frequent
    /// text-property face/display/mouse-face/string checks skip repeated
    /// overlay B+ tree walks inside overlay-free spans.
    overlay_boundary_run: Cell<Option<OverlaySpanCache>>,
    /// Cached resolved face over a property/overlay-invariant span `[start, end)`
    /// on this immutable buffer view. Within `[start, end)`, neither text
    /// properties nor overlays change, so consecutive runs and trailing newlines
    /// reuse the resolved `RenderFaceRef` in O(1).
    resolved_face_run: Cell<Option<(CharPos0, CharPos0, RenderFaceRef)>>,
    #[cfg(test)]
    property_boundary_queries: Cell<usize>,
    #[cfg(test)]
    overlay_boundary_queries: Cell<usize>,
    #[cfg(test)]
    text_slice_queries: Cell<usize>,
    #[cfg(test)]
    byte_position_queries: Cell<usize>,
    face_property: LayoutCharPropertyLookup,
    charset_property: LayoutCharPropertyLookup,
    display_property: LayoutCharPropertyLookup,
    /// The walk's evaluated `(when FORM . SPEC)` results (from the view).
    display_when: crate::display_when::DisplayWhenConditions,
    line_height_property: LayoutCharPropertyLookup,
    line_spacing_property: LayoutCharPropertyLookup,
}

impl<'a, B: LayoutBufferView + ?Sized> BufferTextSourceCursor<'a, B> {
    pub(crate) fn buffer(&self) -> &'a B {
        self.buffer
    }

    /// Cursor with no window context (overlay `window` properties unrestricted).
    /// The redisplay path uses [`new_for_window`](Self::new_for_window), so only
    /// focused tests seat a cursor this way.
    #[cfg(test)]
    pub(crate) fn new(
        buffer_id: BufferId,
        buffer: &'a B,
        start: CharPos0,
        end: CharPos0,
        base_face: RenderFaceRef,
    ) -> Self {
        Self::new_for_window(
            buffer_id,
            buffer,
            None,
            start,
            end,
            base_face,
            crate::string_property_snapshot::StringSourceRootScope::CallbackFree,
            LispStringInvisibility::capture_without_callbacks(buffer),
        )
    }

    /// Cursor scoped to `window_id`, so overlay `window` properties are honored
    /// (a windowed overlay's face / `display` / `mouse-face` applies only there).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_for_window(
        buffer_id: BufferId,
        buffer: &'a B,
        window_id: Option<u64>,
        start: CharPos0,
        end: CharPos0,
        base_face: RenderFaceRef,
        string_roots: crate::string_property_snapshot::StringSourceRootScope,
        string_invisibility: LispStringInvisibility,
    ) -> Self {
        let accessible_end = buffer.layout_point_max_char_pos();
        let start = start.min(accessible_end);
        let end = end.min(accessible_end).max(start);
        let start_byte = buffer.layout_char_pos_to_emacs_byte_pos(start);
        let end_byte = buffer.layout_char_pos_to_emacs_byte_pos(end);
        let has_display_table = crate::neovm_bridge::active_buffer_display_table(buffer).is_some();
        let tty_glyphless_char_display =
            crate::neovm_bridge::TtyGlyphlessCharDisplay::capture(buffer);
        Self {
            buffer_id,
            buffer,
            window_id,
            point_charpos: None,
            char_pos: start,
            end,
            ordinary_run_horizon: None,
            ordinary_run_scan_budget: None,
            decoded_byte_positions: Cell::new([(start, start_byte); 2]),
            looked_up_byte_position: Cell::new((end, end_byte)),
            char_granularity_end: None,
            overlay_strings_produced_at: None,
            base_face,
            has_display_table,
            tty_glyphless_char_display,
            replacement_strings: LispStringSourceStack::empty(1, string_roots)
                .with_tty_glyphless_char_display(tty_glyphless_char_display)
                .with_display_when(buffer.layout_display_when_conditions())
                .with_invisibility(string_invisibility),
            display_when: buffer.layout_display_when_conditions(),
            mouse_faces: MouseFaceRuns::new(
                buffer,
                EmacsByteRange::new(start_byte, end_byte),
                window_id,
            ),
            property_boundary_run: Cell::new(None),
            overlay_boundary_run: Cell::new(None),
            resolved_face_run: Cell::new(None),
            #[cfg(test)]
            property_boundary_queries: Cell::new(0),
            #[cfg(test)]
            overlay_boundary_queries: Cell::new(0),
            #[cfg(test)]
            text_slice_queries: Cell::new(0),
            #[cfg(test)]
            byte_position_queries: Cell::new(0),
            face_property: LayoutCharPropertyLookup::new(
                buffer,
                Value::symbol(&crate::fixed_symbols::FACE),
            ),
            charset_property: LayoutCharPropertyLookup::new(
                buffer,
                Value::symbol(crate::fixed_symbols::CHARSET),
            ),
            display_property: LayoutCharPropertyLookup::new(
                buffer,
                Value::symbol(&crate::fixed_symbols::DISPLAY),
            ),
            line_height_property: LayoutCharPropertyLookup::new(
                buffer,
                Value::symbol(&crate::fixed_symbols::LINE_HEIGHT),
            ),
            line_spacing_property: LayoutCharPropertyLookup::new(
                buffer,
                Value::symbol(&crate::fixed_symbols::LINE_SPACING),
            ),
        }
    }

    /// The buffer view the cursor walks — for callers that must consult
    /// buffer state (e.g. the hscroll skip resolving a `display` spec's
    /// width) without routing through the producer.
    pub(crate) fn layout_buffer(&self) -> &B {
        self.buffer
    }

    pub(crate) fn window_id(&self) -> Option<u64> {
        self.window_id
    }

    pub(crate) fn set_point_charpos(&mut self, point: Option<CharPos0>) {
        self.point_charpos = point;
    }

    pub(crate) fn point_charpos(&self) -> Option<CharPos0> {
        self.point_charpos
    }

    pub(crate) fn set_ordinary_run_horizon(&mut self, end: CharPos0) {
        self.ordinary_run_horizon = Some(end);
    }

    /// Bound every ordinary-run scan to `budget` characters past its own
    /// start — see [`Self::ordinary_run_scan_budget`]. The live window walk
    /// sets this from `WindowParams::narrowed_width_chars`; a budget of zero
    /// is clamped to one so a scan can never fail to advance.
    pub(crate) fn set_ordinary_run_scan_budget(&mut self, budget: CharLen) {
        self.ordinary_run_scan_budget = Some(CharLen::new(budget.get().max(1)));
    }

    pub(crate) fn current_char_pos(&self) -> CharPos0 {
        self.char_pos
    }

    /// The overlay strings anchored at `char_pos`, GNU-ordered and filtered to
    /// this cursor's window, or `None` when the position anchors none.
    ///
    /// GNU collects overlay strings in `handle_stop` before the buffer character
    /// at the same position, which is why this runs ahead of every other handler
    /// in [`next_cursor_item`](Self::next_cursor_item).
    fn overlay_strings_at(&self, char_pos: CharPos0) -> Option<Vec<OverlayDisplayString>> {
        let overlays = self.buffer.layout_overlays();
        if overlays.is_empty() {
            return None;
        }
        let bytepos = self.byte_pos(char_pos);
        if self
            .overlay_boundary_run
            .get()
            .is_some_and(|span| span.has_no_overlay_endpoints_at(bytepos))
        {
            overlays.note_query_at_emacs_byte_pos(bytepos.saturating_sub_len(EmacsByteLen::new(1)));
            return None;
        }
        let strings = RustTextPropAccess::new_for_optional_window(self.buffer, self.window_id)
            .overlay_strings_at(char_pos.get() as i64);
        (!strings.is_empty()).then_some(strings)
    }

    /// Whether the next element at `char_pos` is an overlay-string insertion.
    ///
    /// The invisible-text checkpoint uses this narrow query before it advances
    /// over a hidden run.  GNU's `handle_invisible_prop` preserves strings
    /// anchored at the run's entry position; without asking the producer first,
    /// advancing the buffer cursor would make that insertion unreachable.
    pub(crate) fn has_pending_overlay_strings_at(&self, char_pos: CharPos0) -> bool {
        self.overlay_strings_produced_at != Some(char_pos)
            && self.overlay_strings_at(char_pos).is_some()
    }

    /// A fresh buffer cursor seated here produces the same next source item.
    /// This is used only after an ordinary consumed newline; source anchors
    /// alone cannot certify a restart in pushed replacement text.
    pub(crate) fn can_restart_after_buffer_newline(&self, char_pos: CharPos0) -> bool {
        if self.char_pos != char_pos {
            return false;
        }
        self.can_restart_at_post_newline_anchor(char_pos)
    }

    /// Certify a clean source-line restart after right-truncation skipped past
    /// the rest of a line and its terminating buffer `'\n'` (`progress` has
    /// advanced ahead of `self.char_pos` to `char_pos`).
    pub(crate) fn can_restart_after_truncation_newline(&self, char_pos: CharPos0) -> bool {
        if char_pos <= self.char_pos {
            return false;
        }
        let newline_pos = char_pos.get() - 1;
        let newline_byte = self
            .buffer
            .layout_char_pos_to_emacs_byte_pos(CharPos0::new(newline_pos));
        if self.buffer.layout_emacs_byte_at_pos(newline_byte) != Some(b'\n') {
            return false;
        }
        if RustTextPropAccess::new(self.buffer)
            .has_display_row_collapse_between(newline_pos as i64, char_pos.get() as i64)
        {
            return false;
        }
        self.can_restart_at_post_newline_anchor(char_pos)
    }

    fn can_restart_at_post_newline_anchor(&self, char_pos: CharPos0) -> bool {
        if char_pos >= self.buffer.layout_point_max_char_pos()
            || crate::neovm_bridge::buffer_selective_display(self.buffer) != 0
            || !self.replacement_strings.is_empty()
            || self.overlay_strings_produced_at == Some(char_pos)
            || self.produces_single_chars_at(char_pos)
        {
            return false;
        }
        // The invisible checkpoint precedes face acquisition. A hidden prefix
        // can draw an ellipsis or reach EOB using the preceding newline's face,
        // unlike a fresh cursor. Use the checkpoint's visibility context here
        // and classify only this anchor, without scanning the entire fold.
        if RustTextPropAccess::new(self.buffer)
            .invisible_status_at(char_pos.get() as i64)
            .hidden()
        {
            return false;
        }
        let properties = RustTextPropAccess::new_for_optional_window(self.buffer, self.window_id);
        [WellKnown::LinePrefix, WellKnown::WrapPrefix]
            .iter()
            .all(|symbol| {
                properties
                    .get_property(char_pos.get() as i64, Value::symbol(symbol))
                    .is_none_or(|value| value.is_nil())
            })
    }

    /// A produced run must never CROSS an overlay-string anchor: anchors are
    /// surfaced as their own element at the position they anchor, and the
    /// producer only looks for them at a run's START, so a run that swallowed
    /// one would drop its strings entirely.
    ///
    /// The invariant holds structurally — `next_property_change` bounds every
    /// run at every overlay boundary (this engine's compute_stop_pos) and an
    /// anchor IS an overlay boundary — so this is the debug-build statement of
    /// the property the frame entry relies on. It moved here from the renderer's
    /// whole-run guard when P4.6 made the producer emit the strings.
    fn debug_assert_no_overlay_string_anchor_inside(&self, start: CharPos0, end: CharPos0) {
        if !cfg!(debug_assertions) || self.buffer.layout_overlays().is_empty() {
            return;
        }
        let text_props = RustTextPropAccess::new_for_optional_window(self.buffer, self.window_id);
        let mut charpos = start.get() as i64;
        let end_charpos = end.get() as i64;
        while let Some(next) = text_props.next_overlay_boundary_charpos_after(charpos) {
            if next <= charpos || next >= end_charpos {
                return;
            }
            debug_assert!(
                text_props.overlay_strings_at(next).is_empty(),
                "a produced run crossed the overlay-string anchor at {next} \
                 (run {start:?}..{end:?}); the anchor's strings would never be \
                 emitted"
            );
            charpos = next;
        }
    }

    /// Decline run batching until `end_charpos`: see
    /// [`char_granularity_end`](Self::char_granularity_end).
    pub(crate) fn request_char_granularity_until(&mut self, end_charpos: CharPos0) {
        self.char_granularity_end = Some(match self.char_granularity_end {
            Some(current) => current.max(end_charpos),
            None => end_charpos,
        });
    }

    /// The live batching-decline extent, read only by the producer's
    /// `#[cfg(test)]` snapshot.
    #[cfg(test)]
    pub(crate) fn char_granularity_end(&self) -> Option<CharPos0> {
        self.char_granularity_end
    }

    /// Reinstate (or drop) the batching decline — used by the producer's
    /// snapshot/restore and by the row-transition retry, which resumes with runs
    /// batched again because the continuation row re-measures from a fresh pen.
    pub(crate) fn set_char_granularity_end(&mut self, end_charpos: Option<CharPos0>) {
        self.char_granularity_end = end_charpos;
    }

    pub(crate) fn produces_single_chars_at(&self, char_pos: CharPos0) -> bool {
        self.char_granularity_end.is_some_and(|end| char_pos < end)
    }

    pub(crate) fn reset_to(&mut self, char_pos: CharPos0) {
        let accessible_end = self.buffer.layout_point_max_char_pos();
        self.char_pos = char_pos.min(self.end).min(accessible_end);
    }

    /// Restore both the text position and the saved insertion phase.
    /// Strings retained by an AFTER checkpoint must not be produced again,
    /// even if the cursor has visited a later insertion since that checkpoint.
    pub(crate) fn rewind_for_word_wrap_to(&mut self, cursor: DisplaySourceResumeCursor) {
        self.reset_to(CharPos0::new(cursor.position().charpos().max(0) as usize));
        self.overlay_strings_produced_at = match cursor {
            DisplaySourceResumeCursor::BeforeOverlayStrings(_) => None,
            // The marker also determines box terminals: an empty insertion
            // stop must not claim that an overlay string was actually emitted.
            DisplaySourceResumeCursor::AfterOverlayStrings(_) => self
                .overlay_strings_at(self.char_pos)
                .map(|_| self.char_pos),
        };
    }

    #[cfg(test)]
    pub(crate) fn byte_position_queries(&self) -> usize {
        self.byte_position_queries.get()
    }

    fn byte_pos(&self, char_pos: CharPos0) -> EmacsBytePos {
        for (position, byte) in self.decoded_byte_positions.get() {
            if position == char_pos {
                return byte;
            }
        }
        let (position, byte) = self.looked_up_byte_position.get();
        if position == char_pos {
            return byte;
        }
        #[cfg(test)]
        self.byte_position_queries
            .set(self.byte_position_queries.get() + 1);
        let byte = self.buffer.layout_char_pos_to_emacs_byte_pos(char_pos);
        self.looked_up_byte_position.set((char_pos, byte));
        byte
    }

    pub(crate) fn char_at(&self, char_pos: CharPos0) -> Option<EmacsChar> {
        if char_pos >= self.end {
            return None;
        }
        let start = self.byte_pos(char_pos);
        let first = self.buffer.layout_emacs_byte_at_pos(start)?;
        let storage = if self.buffer.layout_is_multibyte() {
            EmacsTextStorage::Multibyte
        } else {
            EmacsTextStorage::Unibyte
        };
        let (character, decoded_len) = if first.is_ascii() || storage == EmacsTextStorage::Unibyte {
            decode_emacs_char(&[first], storage)?
        } else {
            // A single Emacs character needs at most five bytes. Its decoded
            // length supplies the next absolute byte anchor, including raw
            // byte and non-Unicode characters that have no Rust UTF-8 length.
            let mut bytes = [0; neovm_core::emacs_core::emacs_char::MAX_MULTIBYTE_LENGTH];
            let end = EmacsBytePos::new(
                start
                    .get()
                    .saturating_add(bytes.len())
                    .min(self.buffer.layout_point_max_emacs_byte_pos().get()),
            );
            let mut len = 0;
            let _: Result<(), std::convert::Infallible> =
                self.buffer.layout_try_for_each_emacs_byte_range_chunk(
                    EmacsByteRange::new(start, end),
                    |chunk| {
                        bytes[len..len + chunk.len()].copy_from_slice(chunk);
                        len += chunk.len();
                        Ok(())
                    },
                );
            decode_emacs_char(&bytes[..len], storage)?
        };
        self.decoded_byte_positions.set([
            (char_pos, start),
            (
                char_pos.add_len(CharLen::new(1)),
                EmacsBytePos::new(start.get() + decoded_len),
            ),
        ]);
        Some(character)
    }

    #[cfg(test)]
    pub(crate) fn text_slice_queries(&self) -> usize {
        self.text_slice_queries.get()
    }

    fn text_slice(&self, start: CharPos0, end: CharPos0) -> String {
        #[cfg(test)]
        self.text_slice_queries
            .set(self.text_slice_queries.get() + 1);
        let start_byte = self.byte_pos(start);
        let end_byte = self.byte_pos(end);
        let byte_len = end_byte.get().saturating_sub(start_byte.get());
        // Valid UTF-8 multibyte chunks (both ASCII and Unicode scalars) copy
        // directly into `String` without an intermediate `Vec<u8>` or
        // per-character `decode_emacs_char` loop. Overlong Emacs raw bytes and
        // non-Unicode extended chars are rejected by `from_utf8`, falling back
        // to the full Emacs multibyte decoder below.
        if self.buffer.layout_is_multibyte() {
            let mut text = String::with_capacity(byte_len);
            let mut all_utf8 = true;
            let _: Result<(), std::convert::Infallible> =
                self.buffer.layout_try_for_each_emacs_byte_range_chunk(
                    EmacsByteRange::new(start_byte, end_byte),
                    |chunk| {
                        if all_utf8 {
                            match std::str::from_utf8(chunk) {
                                Ok(valid) => text.push_str(valid),
                                Err(_) => all_utf8 = false,
                            }
                        }
                        Ok(())
                    },
                );
            if all_utf8 {
                return text;
            }
        }
        let mut bytes = Vec::with_capacity(byte_len);
        self.buffer
            .layout_copy_emacs_byte_range_to(EmacsByteRange::new(start_byte, end_byte), &mut bytes);
        let mut text = String::with_capacity(bytes.len());
        let mut offset = 0usize;
        while offset < bytes.len() {
            let Some((character, len)) = decode_emacs_char(
                &bytes[offset..],
                if self.buffer.layout_is_multibyte() {
                    EmacsTextStorage::Multibyte
                } else {
                    EmacsTextStorage::Unibyte
                },
            ) else {
                break;
            };
            let TextSourceCharClassification::Text(ch) = classify_text_source_char(character)
            else {
                debug_assert!(false, "special Emacs character entered a plain text run");
                break;
            };
            text.push(ch);
            offset += len;
        }
        text
    }

    fn span(&self, start: CharPos0, end: CharPos0) -> SourceSpan {
        SourceSpan::new(
            DisplaySourcePosition::buffer(self.buffer_id, start, self.byte_pos(start)),
            DisplaySourcePosition::buffer(self.buffer_id, end, self.byte_pos(end)),
        )
    }

    #[cfg(test)]
    pub(crate) fn property_boundary_queries(&self) -> usize {
        self.property_boundary_queries.get()
    }

    #[cfg(test)]
    pub(crate) fn overlay_boundary_queries(&self) -> usize {
        self.overlay_boundary_queries.get()
    }

    /// neomacs equivalent of GNU `compute_stop_pos`: the next position at which
    /// the face/display can change, i.e. where the current text run must end.
    /// GNU folds the next text-property change AND the next *overlay* change
    /// (`next_overlay_change`) into `it->stop_charpos` (src/xdisp.c
    /// compute_stop_pos). We mirror both: without the overlay-change bound, a
    /// face-only overlay (isearch current-match, lazy-highlight, region) that
    /// begins or ends *inside* a text-property run would not split the run, so
    /// the run would keep the face resolved at its start and the overlay would
    /// never paint (or would paint over the whole run).
    fn next_property_change(&self, char_pos: CharPos0) -> CharPos0 {
        if let Some((start, end)) = self.property_boundary_run.get()
            && start <= char_pos
            && char_pos < end
        {
            return end;
        }
        #[cfg(test)]
        self.property_boundary_queries
            .set(self.property_boundary_queries.get() + 1);
        let byte = self.byte_pos(char_pos);
        let prop_change = self
            .buffer
            .layout_next_text_prop_boundary_after_char_pos(char_pos)
            .unwrap_or(self.end);
        let overlay_change = if let Some(cached_end_char) = self
            .overlay_boundary_run
            .get()
            .and_then(|span| span.boundary_for(byte, char_pos))
        {
            cached_end_char
        } else {
            #[cfg(test)]
            self.overlay_boundary_queries
                .set(self.overlay_boundary_queries.get() + 1);
            let (next_overlay_byte, next_overlay) = match self
                .buffer
                .layout_overlays()
                .next_boundary_after_emacs_byte_pos(byte)
            {
                Some(byte_pos) => {
                    let char_end = self
                        .buffer
                        .layout_emacs_byte_pos_to_char_pos(byte_pos)
                        .min(self.end);
                    (byte_pos, char_end)
                }
                None => (self.buffer.layout_point_max_emacs_byte_pos(), self.end),
            };
            self.overlay_boundary_run
                .set(Some(OverlaySpanCache::BoundaryOnly {
                    anchor_byte: byte,
                    end_byte: next_overlay_byte,
                    end_char: next_overlay,
                }));
            next_overlay
        };
        let end = prop_change.min(overlay_change).min(self.end);
        self.property_boundary_run.set(Some((char_pos, end)));
        end
    }

    fn display_prop_at(&self, char_pos: CharPos0) -> Option<Value> {
        // GNU `get_char_property` (src/textprop.c): an overlay `display` property
        // overrides the text property (highest-priority overlay wins). Several
        // common features attach `display` to an OVERLAY covering a region rather
        // than to a text property — notably `org-display-inline-images`, which
        // overlays the link with `(image …)`. Reading only the text property here
        // left those rendered as raw text. The run is already bounded at every
        // overlay boundary by `compute_stop_pos`, so the replacement spans the
        // overlay's extent.
        // The single-winner policy, from the shared core primitive: the
        // highest-precedence window-visible overlay carrying `display` wins and
        // shadows the text property. Ordering is GNU `compare_overlays` (priority,
        // containment, secondary priority, stable tiebreak); the previous
        // `max_by_key` on a bare `priority` integer read a `(PRIMARY . SECONDARY)`
        // priority as 0, ignored containment, and broke ties arbitrarily.
        self.display_prop_source_at(char_pos)
            .map(|source| source.value)
    }

    /// The winning `display` value AND its source, which decides how far the
    /// replacement reaches — see [`ReplacementCoveredSpan::for_property_source`].
    fn display_prop_source_at(
        &self,
        char_pos: CharPos0,
    ) -> Option<crate::neovm_bridge::CharPropertySource> {
        let bytepos = self.byte_pos(char_pos);
        if self
            .overlay_boundary_run
            .get()
            .is_some_and(|span| span.has_no_covering_overlays_at(bytepos))
        {
            self.buffer
                .layout_overlays()
                .note_query_at_emacs_byte_pos(bytepos);
            return self
                .display_property
                .text_value_at_char_pos(self.buffer, char_pos)
                .map(|value| crate::neovm_bridge::CharPropertySource {
                    value,
                    overlay: None,
                });
        }
        self.display_property
            .overlay_or_text_source_at(self.buffer, bytepos, self.window_id)
    }

    fn display_replacement_source(
        &self,
        start: CharPos0,
        end: CharPos0,
    ) -> BufferDisplayReplacementSource {
        BufferDisplayReplacementSource::spanning(
            self.buffer_id,
            start,
            self.byte_pos(start),
            end,
            self.byte_pos(end),
        )
    }

    fn display_replacement_item(
        &self,
        value: Value,
        classification: DisplayPropertyClassification,
        covered: ReplacementCoveredSpan,
    ) -> BufferDisplayPropertyReplacementItem {
        let (start, end) = (covered.start(), covered.resume());
        BufferDisplayPropertyReplacementItem::new(
            value,
            classification,
            self.display_replacement_source(start, end),
            self.byte_pos(start),
            self.byte_pos(end),
            covered,
        )
    }

    /// Resolve the face for the run beginning at `char_pos`, mirroring GNU
    /// `face_at_buffer_position` (src/xfaces.c): merge the `face` text property
    /// (with `font-lock-face` fallback) FIRST, then overlay faces in ascending
    /// priority order (higher priority wins). Resolving overlay faces here — not
    /// only into the row's base face (which is resolved once at column 0) — is
    /// what lets a face-only overlay (isearch current-match, lazy-highlight,
    /// region) that begins mid-run actually paint: the run is already bounded at
    /// every overlay boundary by `next_property_change` (our compute_stop_pos),
    /// so each piece carries its own overlay-merged face into the glyph.
    fn face_at(&self, char_pos: CharPos0, context: &mut DisplaySourceContext<'_>) -> RenderFaceRef {
        let bytepos = self.byte_pos(char_pos);
        if let Some((run_start, run_end, cached_face)) = self.resolved_face_run.get()
            && run_start <= char_pos
            && char_pos < run_end
        {
            self.buffer
                .layout_overlays()
                .note_query_at_emacs_byte_pos(bytepos);
            return cached_face;
        }
        let text_face = self
            .face_property
            .text_value_at_char_pos(self.buffer, char_pos);
        // Overlay faces come from the shared ascending-priority collector.
        // Preserve the complete logical source stack so the resolver merges
        // every lface attribute before realizing inverse-video once.
        let sources = if self
            .overlay_boundary_run
            .get()
            .is_some_and(|span| span.has_no_covering_overlays_at(bytepos))
        {
            self.buffer
                .layout_overlays()
                .note_query_at_emacs_byte_pos(bytepos);
            crate::neovm_bridge::OrderedFaceSources::from_text_and_overlays(text_face, Vec::new())
        } else {
            let overlay_faces =
                self.face_property
                    .overlay_faces_at(self.buffer, bytepos, self.window_id);
            if overlay_faces.is_absent()
                && let Some(span) = self.overlay_boundary_run.get()
            {
                self.overlay_boundary_run
                    .set(Some(span.mark_empty_at(bytepos)));
            }
            overlay_faces.into_sources(text_face)
        };
        let face = context.resolve_face_sources(self.base_face, &sources);
        let charset_prop = if self.charset_property.may_exist_at(self.buffer, bytepos) {
            self.charset_property
                .overlay_or_text_value_at(self.buffer, bytepos, None)
        } else {
            None
        };
        let resolved = context.resolve_charset_property_ref(face, charset_prop);
        if let Some((prop_start, prop_end)) = self.property_boundary_run.get()
            && prop_start <= char_pos
            && char_pos < prop_end
        {
            self.resolved_face_run
                .set(Some((prop_start, prop_end, resolved)));
        }
        resolved
    }

    /// GNU box-run terminals are properties of adjacent source faces, not of
    /// visible glyph adjacency or face identity.  A transition between two
    /// different boxed faces therefore stays open at the join.
    fn box_vertical_edges_for_range(
        &self,
        start: CharPos0,
        end: CharPos0,
        face: RenderFaceRef,
        context: &mut DisplaySourceContext<'_>,
    ) -> BoxVerticalEdges {
        if !context.face_has_box(face) {
            return BoxVerticalEdges::Neither;
        }
        let boundaries = self.source_box_boundaries(start, end, context);
        BoxVerticalEdges::from_ownership(
            !boundaries.before_is_boxed(false),
            !boundaries.after_is_boxed(false),
        )
    }

    fn source_box_boundaries(
        &self,
        start: CharPos0,
        end: CharPos0,
        context: &mut DisplaySourceContext<'_>,
    ) -> DisplayStringBoxBoundaries {
        let point_min = self
            .buffer
            .layout_emacs_byte_pos_to_char_pos(self.buffer.layout_point_min_emacs_byte_pos());
        let point_max = self.buffer.layout_point_max_char_pos();
        let before_boxed = if self.overlay_strings_produced_at == Some(start) {
            // The insertion was emitted immediately before this source item.
            // A propertyless overlay string returns with the anchor face, so
            // the pending source terminal has already been consumed there.
            // Keeping this state in the producer prevents the following
            // buffer glyph from publishing a duplicate left cap.
            let face = self.face_at(start, context);
            context.face_has_box(face)
        } else if start > point_min {
            let face = self.face_at(CharPos0::new(start.get().saturating_sub(1)), context);
            context.face_has_box(face)
        } else {
            false
        };
        let after_boxed = if end < point_max {
            let face = self.face_at(end, context);
            context.face_has_box(face)
        } else {
            false
        };
        DisplayStringBoxBoundaries::known(before_boxed, after_boxed)
    }

    /// GNU computes a pending start terminal against the face before the
    /// insertion before it pushes the overlay-string iterator. The string then
    /// returns to the anchor face, so these two outside facts are intentionally
    /// asymmetric.
    fn overlay_string_box_boundaries(
        &self,
        anchor: CharPos0,
        context: &mut DisplaySourceContext<'_>,
    ) -> DisplayStringBoxBoundaries {
        let point_min = self
            .buffer
            .layout_emacs_byte_pos_to_char_pos(self.buffer.layout_point_min_emacs_byte_pos());
        let point_max = self.buffer.layout_point_max_char_pos();
        let before_boxed = if anchor > point_min {
            let face = self.face_at(CharPos0::new(anchor.get().saturating_sub(1)), context);
            context.face_has_box(face)
        } else {
            false
        };
        let after_boxed = if anchor < point_max {
            let face = self.face_at(anchor, context);
            context.face_has_box(face)
        } else {
            false
        };
        DisplayStringBoxBoundaries::known(before_boxed, after_boxed)
    }

    fn bind_box_run_topology(
        &self,
        item: DisplayItem,
        start: CharPos0,
        end: CharPos0,
        face: RenderFaceRef,
        context: &mut DisplaySourceContext<'_>,
    ) -> DisplayItem {
        let boxed = context.face_has_box(face);
        item.with_box_run_topology(
            boxed,
            self.box_vertical_edges_for_range(start, end, face, context),
        )
    }

    /// GNU `get_char_property_and_overlay` semantics for `mouse-face`: the
    /// highest-priority overlay which supplies a non-nil property wins over
    /// the buffer text property.  Run production is already stopped at every
    /// overlay boundary, so the selected value is stable for this item.
    fn mouse_face_at(
        &mut self,
        char_pos: CharPos0,
        stable_until: CharPos0,
    ) -> Option<ResolvedMouseFace> {
        let bytepos = self.byte_pos(char_pos);
        if !self.mouse_faces.text_property_may_exist()
            && self
                .overlay_boundary_run
                .get()
                .is_some_and(|span| span.has_no_covering_overlays_at(bytepos))
        {
            self.buffer
                .layout_overlays()
                .note_query_at_emacs_byte_pos(bytepos);
            return None;
        }
        let stable = MouseFaceStableRun::starting_at(bytepos, self.byte_pos(stable_until));
        self.mouse_faces.resolve(char_pos, bytepos, stable)
    }

    fn pointer_appearance_at(
        &mut self,
        start: CharPos0,
        property_end: CharPos0,
        face: RenderFaceRef,
        context: &mut DisplaySourceContext<'_>,
    ) -> Option<DisplayPointerAppearance> {
        let mouse_face = self.mouse_face_at(start, property_end)?;
        let pointer_face = context.resolve_pointer_face_ref(face, mouse_face.value())?;
        let source = DisplayPointerSourceRange::effective(
            DisplaySourcePosition::buffer(
                self.buffer_id,
                CharPos0::ZERO,
                self.byte_pos(CharPos0::ZERO),
            ),
            self.buffer
                .layout_emacs_byte_pos_to_char_pos(mouse_face.range().start())
                .get(),
            self.buffer
                .layout_emacs_byte_pos_to_char_pos(mouse_face.range().end())
                .get(),
            mouse_face.overlay_owner(),
        );
        Some(DisplayPointerAppearance::new(source, pointer_face))
    }

    fn next_text_run_end(&self, start: CharPos0, limit: CharPos0) -> NonEmptyRunEnd {
        let limit = self
            .ordinary_run_horizon
            .map_or(limit, |end| limit.min(end));
        // The per-scan allowance is relative to THIS scan's start, so every
        // run a row needs is bounded by the row, while a wrap or truncation
        // split simply resumes the remainder under a fresh allowance.
        let limit = self
            .ordinary_run_scan_budget
            .map_or(limit, |budget| start.add_len(budget).min(limit));
        let limit = self
            .buffer
            .layout_next_automatic_composition_start(start, limit)
            .unwrap_or(limit);
        let mut end = start;
        if !self.has_display_table && self.buffer.layout_is_multibyte() && start < limit {
            const MAX_MB: usize = neovm_core::emacs_core::emacs_char::MAX_MULTIBYTE_LENGTH;
            let max_chars = limit.get() - start.get();
            let start_byte = self.byte_pos(start);
            let max_byte = EmacsBytePos::new(
                start_byte
                    .get()
                    .saturating_add(max_chars.saturating_mul(MAX_MB))
                    .min(self.buffer.layout_point_max_emacs_byte_pos().get()),
            );
            let no_ascii_glyphless = self.tty_glyphless_char_display.has_no_ascii_entries();
            let mut chars_scanned = 0usize;
            let mut bytes_scanned = 0usize;
            let mut carry = [0u8; MAX_MB];
            let mut carry_len = 0usize;
            let scan_res: Result<(), ()> = self.buffer.layout_try_for_each_emacs_byte_range_chunk(
                EmacsByteRange::new(start_byte, max_byte),
                |chunk| {
                    let mut idx = 0usize;
                    if carry_len > 0 {
                        if carry_len + chunk.len() < MAX_MB {
                            carry[carry_len..carry_len + chunk.len()].copy_from_slice(chunk);
                            carry_len += chunk.len();
                            return Ok(());
                        }
                        let old_carry_len = carry_len;
                        let take = MAX_MB - old_carry_len;
                        carry[old_carry_len..MAX_MB].copy_from_slice(&chunk[..take]);
                        let mut carry_off = 0usize;
                        while carry_off < old_carry_len && chars_scanned < max_chars {
                            let Some((ch, len)) = decode_emacs_char(
                                &carry[carry_off..MAX_MB],
                                EmacsTextStorage::Multibyte,
                            ) else {
                                carry_len = 0;
                                return Err(());
                            };
                            if !matches!(
                                classify_text_source_char(ch),
                                TextSourceCharClassification::Text(_)
                            ) || self.tty_glyphless_char_display.method_for(ch).is_some()
                            {
                                carry_len = 0;
                                return Err(());
                            }
                            chars_scanned += 1;
                            bytes_scanned += len;
                            carry_off += len;
                        }
                        carry_len = 0;
                        if chars_scanned == max_chars {
                            return Err(());
                        }
                        idx = carry_off - old_carry_len;
                    }
                    while idx < chunk.len() && chars_scanned < max_chars {
                        let byte = chunk[idx];
                        if byte < 0x80 {
                            if ((0x20..0x7f).contains(&byte) || byte == b'\t')
                                && (no_ascii_glyphless
                                    || self
                                        .tty_glyphless_char_display
                                        .method_for(EmacsChar::from_char(byte as char))
                                        .is_none())
                            {
                                chars_scanned += 1;
                                bytes_scanned += 1;
                                idx += 1;
                            } else {
                                return Err(());
                            }
                        } else {
                            let remaining = chunk.len() - idx;
                            if remaining < MAX_MB {
                                carry[..remaining].copy_from_slice(&chunk[idx..]);
                                carry_len = remaining;
                                return Ok(());
                            }
                            let Some((ch, len)) =
                                decode_emacs_char(&chunk[idx..], EmacsTextStorage::Multibyte)
                            else {
                                return Err(());
                            };
                            if !matches!(
                                classify_text_source_char(ch),
                                TextSourceCharClassification::Text(_)
                            ) || self.tty_glyphless_char_display.method_for(ch).is_some()
                            {
                                return Err(());
                            }
                            chars_scanned += 1;
                            bytes_scanned += len;
                            idx += len;
                        }
                    }
                    if chars_scanned == max_chars {
                        Err(())
                    } else {
                        Ok(())
                    }
                },
            );
            if scan_res.is_ok() && carry_len > 0 {
                let mut carry_off = 0usize;
                while carry_off < carry_len && chars_scanned < max_chars {
                    let Some((ch, len)) = decode_emacs_char(
                        &carry[carry_off..carry_len],
                        EmacsTextStorage::Multibyte,
                    ) else {
                        break;
                    };
                    if !matches!(
                        classify_text_source_char(ch),
                        TextSourceCharClassification::Text(_)
                    ) || self.tty_glyphless_char_display.method_for(ch).is_some()
                    {
                        break;
                    }
                    chars_scanned += 1;
                    bytes_scanned += len;
                    carry_off += len;
                }
            }
            if chars_scanned > 0 {
                end = start.add_len(CharLen::new(chars_scanned));
                let end_byte = EmacsBytePos::new(start_byte.get() + bytes_scanned);
                self.decoded_byte_positions
                    .set([(start, start_byte), (end, end_byte)]);
            }
            return NonEmptyRunEnd::past(start, end, limit);
        }
        while end < limit {
            let Some(ch) = self.char_at(end) else {
                break;
            };
            if !matches!(
                classify_text_source_char(ch),
                TextSourceCharClassification::Text(_)
            ) {
                break;
            }
            // A char that the active display table remaps to a glyph vector must
            // break the plain text run so it is emitted as its own item (GNU
            // `DISP_CHAR_VECTOR` is consulted per character in the producer).
            if self.has_display_table
                && crate::neovm_bridge::buffer_display_table_glyph_vector_p(self.buffer, ch)
            {
                break;
            }
            if self.tty_glyphless_char_display.method_for(ch).is_some() {
                break;
            }
            end = end.add_len(CharLen::new(1));
        }
        NonEmptyRunEnd::past(start, end, limit)
    }

    /// Resolve the active display table's glyph vector for `ch`, returning the
    /// decoded glyph characters and their run-length encoded GNU Lisp face
    /// identities (`DISP_CHAR_VECTOR`). `None` is the hot path (no table / no
    /// entry / not a vector) and leaves `ch` to render literally.
    fn display_table_glyphs(
        &self,
        character: EmacsChar,
    ) -> Option<crate::neovm_bridge::BufferDisplayTableGlyphs> {
        crate::neovm_bridge::buffer_display_table_glyphs(self.buffer, character)
    }

    fn display_property_cursor_action(
        &self,
        context: &mut DisplaySourceContext<'_>,
        display_property: &DisplayPropertySourcePlan,
        face: RenderFaceRef,
        span: SourceSpan,
        source_char: EmacsChar,
    ) -> DisplayPropertySourceCursorAction {
        display_property.cursor_action(
            context,
            span,
            DisplayPropertySourceFaces::Buffer { effective: face },
            source_char,
        )
    }

    fn push_display_replacement_string(
        &mut self,
        value: Value,
        base_face: RenderFaceRef,
        start: CharPos0,
        end: CharPos0,
        context: &mut DisplaySourceContext<'_>,
    ) {
        let box_boundaries = self.source_box_boundaries(start, end, context);
        // GNU `xdisp.c:8714-8733` + `fontset.c:991`: a display replacement
        // string resolves `charset` from the string itself, never from the
        // covered buffer anchor's `charset` property.
        let base_face = context.resolve_preferred_charset_ref(base_face, None);
        self.replacement_strings.push_with_replacement_source(
            value,
            base_face,
            Some(self.display_replacement_source(start, end)),
            box_boundaries,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn next_text_item_with_layout(
        &mut self,
        start: CharPos0,
        character: EmacsChar,
        property_end: CharPos0,
        face: RenderFaceRef,
        layout: DisplayItemLayout,
        context: &mut DisplaySourceContext<'_>,
        dpvec_index: usize,
    ) -> Option<DisplayItem> {
        if dpvec_index == 0
            && let Some(composition) = crate::neovm_bridge::valid_static_composition_at(
                self.buffer,
                start,
                self.point_charpos,
                true,
            )
        {
            let consumed_end = composition.end_char.min(self.end);
            if consumed_end > start {
                self.char_pos = consumed_end;
                return Some(
                    self.bind_box_run_topology(
                        DisplayItem::new(
                            self.span(start, consumed_end),
                            face,
                            DisplayItemKind::SourceMappedText(DisplaySourceMappedText::new(
                                composition.display.text().to_owned(),
                            )),
                        )
                        .with_layout(layout),
                        start,
                        consumed_end,
                        face,
                        context,
                    ),
                );
            }
        }

        if dpvec_index == 0
            && let Some(composition) = self.buffer.layout_automatic_composition_starting_at(start)
        {
            let end = composition.end();
            // A text-property boundary INSIDE the span does not split it: GNU
            // composes the character sequence and stamps the composed glyph
            // with the base character's face (`handle_stop` never re-seats a
            // composition on a face change), and the pipeline writer's
            // cross-segment merge rule keeps the base glyph's face. Gating on
            // `property_end` here used to drop the span whenever a face seam
            // cut it, and the plain-run scan below then clamped onto the
            // span's start position and emitted an EMPTY run — the walk
            // aborted and the row was committed blank (issue #445: ibuffer
            // group headers like "🛠\u{FE0F}\u{FE0F} …" with an underline face
            // starting on the selector blanked every row below).
            // Actual narrowing (`self.end` = real `ZV`) bounds the complete
            // element. A `TextExtent` measurement stop (`ordinary_run_horizon`)
            // bounds ordinary runs, never decomposing a complete composition.
            if end <= self.end {
                self.char_pos = end;
                return Some(
                    self.bind_box_run_topology(
                        DisplayItem::new(
                            self.span(start, end),
                            face,
                            DisplayItemKind::TextRun(DisplayTextRun::automatic_with_advance(
                                self.text_slice(start, end),
                                self.buffer.layout_automatic_composition_advance_px(start),
                            )),
                        )
                        .with_layout(layout),
                        start,
                        end,
                        face,
                        context,
                    ),
                );
            }
        }

        // GNU `get_next_display_element` (`src/xdisp.c:8488-8513`): before the
        // control-char / glyphless / tab arms, consult the active display
        // table. Emit the vector (sliced from `dpvec_index`, GNU
        // `it->current.dpvec_index`) as a `SourceMappedText` over
        // `[start, start+1)`. `DisplayItemSegmentSource` and
        // `render_display_table_vector_and_apply` iterate its glyphs and split
        // rows at any `?\n` element (leading, embedded, or trailing), resuming
        // remaining suffix glyphs on subsequent rows at the same buffer charpos.
        if let Some(glyphs) = self.display_table_glyphs(character) {
            let crate::neovm_bridge::BufferDisplayTableGlyphs {
                text,
                lisp_face_runs,
            } = glyphs;
            let mapped_text = DisplaySourceMappedText::new(text)
                .with_lisp_face_runs(lisp_face_runs)
                .into_display_vector_suffix(dpvec_index);
            self.char_pos = start.add_len(CharLen::new(1));
            return Some(
                self.bind_box_run_topology(
                    DisplayItem::new(
                        self.span(start, self.char_pos),
                        face,
                        DisplayItemKind::SourceMappedText(mapped_text),
                    )
                    .with_layout(layout),
                    start,
                    self.char_pos,
                    face,
                    context,
                ),
            );
        }

        // GNU consults `glyphless-char-display` after the active display
        // table and before falling through to the ordinary character path.
        // Resolve the TTY branch into a closed method here so the row writer
        // never needs to interpret Lisp values.
        if let Some(mut kind) = display_item_kind_for_text_source_char_with_tty_mapping(
            character,
            self.tty_glyphless_char_display.method_for(character),
        ) {
            if let DisplayItemKind::RowBreak(row_break) = &mut kind {
                let bytepos = self.byte_pos(start);
                *row_break = row_break
                    .with_line_height(DisplayLineHeightPolicy::from_property(
                        self.line_height_property.overlay_or_text_value_at(
                            self.buffer,
                            bytepos,
                            self.window_id,
                        ),
                    ))
                    .with_line_spacing(DisplayLineSpacingPolicy::from_property(
                        self.line_spacing_property.overlay_or_text_value_at(
                            self.buffer,
                            bytepos,
                            self.window_id,
                        ),
                    ));
            }
            self.char_pos = start.add_len(CharLen::new(1));
            return Some(self.bind_box_run_topology(
                DisplayItem::new(self.span(start, self.char_pos), face, kind).with_layout(layout),
                start,
                self.char_pos,
                face,
                context,
            ));
        }

        let end = if self.produces_single_chars_at(start) {
            start.add_len(CharLen::new(1)).min(property_end)
        } else {
            self.next_text_run_end(start, property_end).get()
        };
        self.debug_assert_no_overlay_string_anchor_inside(start, end);
        self.char_pos = end;
        // The ordinary single-character path has already decoded and classified
        // this character. Avoid copying its buffer range and decoding it again.
        let text = if end == start.add_len(CharLen::new(1))
            && let TextSourceCharClassification::Text(ch) = classify_text_source_char(character)
        {
            let mut encoded = [0; 4];
            Box::<str>::from(&*ch.encode_utf8(&mut encoded))
        } else {
            self.text_slice(start, end).into_boxed_str()
        };
        Some(
            self.bind_box_run_topology(
                DisplayItem::new(
                    self.span(start, end),
                    face,
                    DisplayItemKind::TextRun(DisplayTextRun::independent(text)),
                )
                .with_layout(layout),
                start,
                end,
                face,
                context,
            ),
        )
    }

    fn next_text_item(
        &mut self,
        start: CharPos0,
        character: EmacsChar,
        property_end: CharPos0,
        face: RenderFaceRef,
        context: &mut DisplaySourceContext<'_>,
        dpvec_index: usize,
    ) -> Option<DisplayItem> {
        self.next_text_item_with_layout(
            start,
            character,
            property_end,
            face,
            DisplayItemLayout::default(),
            context,
            dpvec_index,
        )
    }

    #[cfg(test)]
    pub(crate) fn source_position(&self) -> DisplaySourcePosition {
        if !self.replacement_strings.is_empty() {
            return self.replacement_strings.source_position();
        }
        DisplaySourcePosition::buffer(self.buffer_id, self.char_pos, self.byte_pos(self.char_pos))
    }

    #[cfg(test)]
    pub(crate) fn next_cursor_item(
        &mut self,
        context: &mut DisplaySourceContext<'_>,
        replacement_mode: BufferTextDisplayReplacementMode,
    ) -> Option<BufferTextCursorItem> {
        self.next_cursor_item_at_dpvec_index(context, replacement_mode, 0)
    }

    pub(crate) fn next_cursor_item_at_dpvec_index(
        &mut self,
        context: &mut DisplaySourceContext<'_>,
        replacement_mode: BufferTextDisplayReplacementMode,
        dpvec_index: usize,
    ) -> Option<BufferTextCursorItem> {
        loop {
            if dpvec_index == 0
                && let Some(item) = self.replacement_strings.next_item(context)
            {
                return Some(BufferTextCursorItem::Item(item));
            }

            if self.char_pos >= self.end {
                return None;
            }

            let start = self.char_pos;
            let source_char = self.char_at(start)?;
            if dpvec_index == 0
                && self.overlay_strings_produced_at != Some(start)
                && let Some(strings) = self.overlay_strings_at(start)
            {
                // INSERTION: the cursor stays put, so the buffer character at
                // this position is produced next and the strings render ahead of
                // it (GNU handle_stop order).
                self.overlay_strings_produced_at = Some(start);
                return Some(BufferTextCursorItem::OverlayStrings(
                    BufferOverlayStringsItem {
                        anchor_charpos: start,
                        strings,
                        box_boundaries: self.overlay_string_box_boundaries(start, context),
                    },
                ));
            }
            let start_byte = self.byte_pos(start);
            let plain_newline = source_char == EmacsChar::from_char('\n')
                && dpvec_index == 0
                && !self.display_property.may_exist_at(self.buffer, start_byte)
                && !self.mouse_faces.may_exist_at(start_byte);
            let property_end = if plain_newline {
                start.add_len(CharLen::new(1)).min(self.end)
            } else {
                self.next_property_change(start)
                    .max(start.add_len(CharLen::new(1)))
                    .min(self.end)
            };
            let face = self.face_at(start, context);
            let pointer_appearance = if plain_newline {
                None
            } else {
                self.pointer_appearance_at(start, property_end, face, context)
            };

            if dpvec_index == 0
                && !plain_newline
                && let Some(display_source) = self.display_prop_source_at(start)
            {
                let span = self.span(start, property_end);
                let display_prop = display_source.value;
                let display_property = DisplayPropertySourcePlan::new_at(
                    display_prop,
                    &self.display_when,
                    crate::display_property::DisplayPropertyObject::Buffer,
                    context.display_target(),
                    crate::display_when::DisplayWhenLookup::buffer_at_char_pos(start.get() as i64),
                );
                if replacement_mode.consumes_typed_replacements()
                    && display_property.replacement().is_some()
                {
                    // GNU renders a display REPLACEMENT once over the full extent
                    // of the display value (next_single_char_property_change(pos,
                    // Qdisplay)). The general run breaks at any text-prop/overlay
                    // boundary, so an overlay `display` (e.g. an org inline image)
                    // covering text with internal face/invisible changes would
                    // otherwise replay the replacement once per sub-run.
                    let covered = ReplacementCoveredSpan::for_property_source(
                        display_source,
                        start,
                        property_end,
                        self,
                    );
                    let replacement_edges =
                        self.box_vertical_edges_for_range(start, covered.resume(), face, context);
                    let replacement_box_boundaries =
                        self.source_box_boundaries(start, covered.resume(), context);
                    self.char_pos = covered.resume();
                    return Some(BufferTextCursorItem::DisplayPropertyReplacement(
                        self.display_replacement_item(
                            display_prop,
                            display_property.into_classification(),
                            covered,
                        )
                        .with_box_vertical_edges(replacement_edges)
                        .with_box_boundaries(replacement_box_boundaries)
                        .with_pointer_appearance(pointer_appearance),
                    ));
                }
                self.char_pos = property_end;
                let (item_layout, item_min_width) = match self.display_property_cursor_action(
                    context,
                    &display_property,
                    face,
                    span,
                    source_char,
                ) {
                    DisplayPropertySourceCursorAction::PushReplacement { value, base_face } => {
                        if replacement_mode.inlines_replacement_strings() {
                            self.push_display_replacement_string(
                                value,
                                base_face,
                                start,
                                property_end,
                                context,
                            );
                            continue;
                        }
                        let replacement_edges =
                            self.box_vertical_edges_for_range(start, property_end, face, context);
                        return Some(BufferTextCursorItem::DisplayPropertyReplacement(
                            self.display_replacement_item(
                                value,
                                display_property.into_classification(),
                                ReplacementCoveredSpan::for_single_property_run(
                                    start,
                                    property_end,
                                ),
                            )
                            .with_box_vertical_edges(replacement_edges)
                            .with_pointer_appearance(pointer_appearance),
                        ));
                    }
                    DisplayPropertySourceCursorAction::Emit(item) => {
                        let item_face = item.face;
                        let item = self.bind_box_run_topology(
                            item,
                            start,
                            property_end,
                            item_face,
                            context,
                        );
                        return Some(BufferTextCursorItem::Item(
                            item.with_pointer_appearance(pointer_appearance),
                        ));
                    }
                    DisplayPropertySourceCursorAction::Skip => {
                        // `(left-fringe …)`: covered text already consumed
                        // (char_pos advanced to property_end); emit no glyph.
                        continue;
                    }
                    DisplayPropertySourceCursorAction::FallThrough { layout, min_width } => {
                        (layout, min_width)
                    }
                };
                return self
                    .next_text_item_with_layout(
                        start,
                        source_char,
                        property_end,
                        face,
                        item_layout,
                        context,
                        dpvec_index,
                    )
                    .map(|item| {
                        item.with_min_width(item_min_width)
                            .with_pointer_appearance(pointer_appearance)
                    })
                    .map(BufferTextCursorItem::Item);
            }

            return self
                .next_text_item(start, source_char, property_end, face, context, dpvec_index)
                .map(|item| item.with_pointer_appearance(pointer_appearance))
                .map(BufferTextCursorItem::Item);
        }
    }

    pub(crate) fn next_display_item(
        &mut self,
        context: &mut DisplaySourceContext<'_>,
        replacement_mode: BufferTextDisplayReplacementMode,
    ) -> Option<DisplayItem> {
        match self.next_cursor_item_at_dpvec_index(context, replacement_mode, 0)? {
            BufferTextCursorItem::Item(item) => Some(item),
            BufferTextCursorItem::DisplayPropertyReplacement(_) => {
                debug_assert!(false, "display item cursor surfaced a buffer replacement");
                None
            }
            BufferTextCursorItem::OverlayStrings(_) => {
                debug_assert!(false, "display item cursor surfaced overlay strings");
                None
            }
        }
    }
}

impl<B: LayoutBufferView + ?Sized> DisplayItemSource for BufferTextSourceCursor<'_, B> {
    fn next_item(&mut self, context: &mut DisplaySourceContext<'_>) -> Option<DisplayItem> {
        self.next_display_item(context, BufferTextDisplayReplacementMode::InlineSourceItems)
    }

    fn min_width_scope(&self) -> crate::display_min_width::MinWidthSourceScope {
        crate::display_min_width::MinWidthSourceScope::Buffer
    }
}

/// The producer's cursor is what [`ReplacementCoveredSpan::for_property_source`]
/// asks about the buffer; the rule itself lives with the span, so the covered
/// end cannot be derived anywhere else.
impl<B: LayoutBufferView + ?Sized> DisplayReplacementExtentLookup
    for BufferTextSourceCursor<'_, B>
{
    fn extent_scan_end(&self) -> CharPos0 {
        self.end
    }

    fn extent_overlay_end(&self, overlay: Value) -> Option<CharPos0> {
        self.buffer
            .layout_overlays()
            .overlay_end_emacs_byte_pos(overlay)
            .map(|end| self.buffer.layout_emacs_byte_pos_to_char_pos(end))
    }

    fn extent_display_prop_at(&self, at: CharPos0) -> Option<Value> {
        self.display_prop_at(at)
    }

    fn extent_next_property_change(&self, at: CharPos0) -> CharPos0 {
        self.next_property_change(at)
    }
}
