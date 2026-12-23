//! Classification scans: the per-character routability ladder and the line
//! scans that answer, in ONE pass over the row's text, properties and
//! overlays, what the planner is allowed to assume.
//!
//! Everything here REPORTS (offsets, extents, hazards) and refuses nothing
//! that depends on where the routed coverage ends -- that decision belongs to
//! the planner, which knows the fit.

use super::*;
use neovm_core::emacs_core::intern::WellKnown;

/// How a routed row char advances the pen. Only chars this classification
/// accepts may appear in a routed row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RoutedRowCharAdvance {
    /// TAB: expands to the next stop of the append surface's tab policy.
    Tab,
    /// A plain char occupying `1` or `2` unambiguous columns.
    Cols(u8),
}

/// Classify one STANDALONE char for the routed row class (the scan resolves
/// composition first: a char the pipeline would compose into the previous
/// glyph never reaches this ladder). Accepted: TAB, printable ASCII, and
/// printable non-ASCII chars whose display width is unambiguously 1 or 2
/// columns per the SAME width source the buffer pipeline advances by
/// (`neovm_core::encoding::char_width`, the GNU default `char-width-table`,
/// via `base_width_cols`). Refused (each has pipeline machinery the routed
/// render does not replicate):
/// * control chars other than TAB, and every non-Text classification
///   (`^X` caret runs, `\`+octal escapes, glyphless boxes — this arm also
///   catches the zero-width chars the glyphless policy does NOT preserve
///   for composition, e.g. ZWSP);
/// * regional indicators — the shared writer's width model
///   (`composition::base_width_cols`) forces them to 2 columns in
///   anticipation of flag-pair composition, diverging from the plain
///   `char_width` cell model this classifier fits with;
/// * contextual-shaping script chars (Arabic, Indic, …) — every such char
///   can START a run the pipeline shapes as a unit
///   (`composition::continues_complex_run` decides membership only at the
///   NEXT char), so run entry refuses here;
/// * nobreak spaces/hyphens — their display consults the
///   `nobreak-char-display` setting per char (GNU xdisp.c:8594);
/// * anything the shared width table does not size at exactly 1 or 2 cols
///   (which also refuses zero-width cluster extenders defensively — the
///   scan's compose branch normally intercepts them first).
pub(super) fn classify_routed_row_char(ch: char) -> Option<RoutedRowCharAdvance> {
    if ch == '\t' {
        return Some(RoutedRowCharAdvance::Tab);
    }
    if matches!(ch, '\x20'..='\x7E') {
        return Some(RoutedRowCharAdvance::Cols(1));
    }
    if ch.is_ascii() {
        return None;
    }
    if !matches!(
        classify_text_source_char(EmacsChar::from_char(ch)),
        TextSourceCharClassification::Text(_)
    ) {
        return None;
    }
    if is_regional_indicator(ch as u32)
        || needs_complex_shaping(ch)
        || nonascii_space_p(ch)
        || nonascii_hyphen_p(ch)
    {
        return None;
    }
    match neovm_core::encoding::char_width(ch) {
        1 => Some(RoutedRowCharAdvance::Cols(1)),
        2 => Some(RoutedRowCharAdvance::Cols(2)),
        _ => None,
    }
}

/// Whether the pipeline's shared writer would COMPOSE `ch` into the
/// previously produced glyph instead of appending a standalone one. This is
/// the actual seam predicate, not a parallel heuristic: the writer's advance
/// ladder (`DisplayRowTextNaturalAdvanceKind::for_tail`, display_row/
/// append_context.rs) routes a text char to `ClusterContinuation` /
/// `ComplexRunMember` — merging it into a `Composite` glyph — on exactly
/// these two checks, fed by the row's `last_text_cluster_tail_in_glyphs`
/// view, which the scan mirrors as `tail`.
pub(super) fn routed_char_would_compose(ch: char, tail: Option<(char, bool)>) -> bool {
    continues_cluster(ch, tail) || continues_complex_run(ch, tail)
}

/// Whether `ch` is an extender the routed composite class accepts: a
/// zero-width cluster extender (combining marks, variation selectors, the
/// enclosing keycap) that the shared writer merges into the previous glyph
/// WITHOUT advancing the pen. Grounded in the same width source the writer's
/// composed-cluster metric sums (`composed_cluster_cols` = `string_width`,
/// GNU `cmp->width`): a zero-width extender leaves the cluster at its base's
/// columns, so the scan's fit walk and the writer agree exactly. ZWJ/ZWNJ
/// are excluded — a joiner makes the FOLLOWING char compose too
/// (`continues_cluster`'s prev-is-ZWJ arm), an open-ended sequence shape
/// (emoji ZWJ sequences) that stays refused.
pub(super) fn routed_composable_extender(ch: char) -> bool {
    !matches!(ch as u32, 0x200C | 0x200D) && neovm_core::encoding::char_width(ch) == 0
}

/// What the last scanned char left in the row for a following extender to
/// merge into, mirroring the writer's merge targets: `Simple` is a 1-column
/// non-padding Char glyph (or a Composite already grown from one) — the ONLY
/// shape the routed class lets an extender merge into. A tab's stretch glyph
/// and a wide char's base+padding pair are not routable merge targets (the
/// writer would push an orphan glyph or merge into the padding cell), and at
/// the row start there is nothing to merge into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RoutedScanMergeTarget {
    None,
    Simple,
    Wide,
}

/// A scanned routable line: `byte_len` bytes / `char_len` chars of routed
/// chars terminated by a real `\n` inside `text`, fitting strictly inside
/// the row. `composed` are the CHAR offsets of extenders the shared writer
/// merges into their preceding base glyph (ascending).
#[derive(Clone, Debug)]
pub(super) struct RoutedLineScan {
    pub(super) byte_len: usize,
    pub(super) char_len: usize,
    pub(super) has_tab: bool,
    pub(super) has_wide: bool,
    pub(super) composed: Vec<usize>,
    pub(super) line_end: RoutedRowLineEnd,
}

/// Mutually exclusive inline decorations accepted by [`routed_line_scan`].
///
/// A routed row carries EITHER display replacements OR overlay-string anchors,
/// never both: encoding that exclusion in an enum makes passing both
/// unrepresentable at compile time.
#[derive(Clone, Copy)]
pub(super) enum RoutedLineDecorations<'a> {
    None,
    Replacements(&'a [RoutedRowReplacement]),
    OverlayStrings(&'a [RoutedRowOverlayStrings]),
}

impl<'a> RoutedLineDecorations<'a> {
    pub(super) fn from_scans(
        replacements: &'a [RoutedRowReplacement],
        overlay_strings: &'a [RoutedRowOverlayStrings],
    ) -> Result<Self, RouteRefusal> {
        match (replacements.is_empty(), overlay_strings.is_empty()) {
            (true, true) => Ok(Self::None),
            (false, true) => Ok(Self::Replacements(replacements)),
            (true, false) => Ok(Self::OverlayStrings(overlay_strings)),
            (false, false) => Err(RouteRefusal::Overlay),
        }
    }
}

/// Scan for a routable line at `byte_idx`: at least one char accepted by
/// the routed ladder, either terminated by a real `\n` inside `text` with
/// the pen walk ending STRICTLY inside the right edge
/// ([`RoutedRowLineEnd::Newline`]), or — phase 2f — overflowing the row, in
/// which case the scan covers the maximal fitting prefix and stops at the
/// first char whose advance would cross the right edge
/// ([`RoutedRowLineEnd::OverflowHandoff`]). The prefix cut mirrors the
/// pipeline's fit rule (`x + advance <= right_edge` fits), with one
/// deliberate conservatism: a TAB whose expansion crosses the edge ends the
/// prefix too (the pipeline treats a tab as always fitting and clips it;
/// handing the tab back keeps that clip on the pipeline's own append).
///
/// The walk advances the pen exactly as the pipeline's natural advance does
/// for uniform `char_width_px` cells — tabs through the append surface's
/// `DisplayTabPolicy::advance_from` (GNU `next_tab_x`), wide chars by two
/// cells — and mirrors the writer's composition ladder in decision order:
/// a Text-class char is first tested against the SAME compose predicate the
/// writer applies ([`routed_char_would_compose`] over the running `tail`,
/// the scan's mirror of `last_text_cluster_tail_in_glyphs`). A composing
/// char is accepted only in the rung-2 routed class — a zero-width extender
/// ([`routed_composable_extender`]) merging into a simple 1-col base in this
/// row ([`RoutedScanMergeTarget::Simple`]); it advances the pen by ZERO
/// (the writer's merge appends no glyph and the composed-cluster metric
/// `composed_cluster_cols` counts its width as 0). Every other composing
/// shape — joiners, 2-col extenders, shaped-script runs, extenders on
/// wide/tab/row-start tails — refuses, keeping those clusters on the buffer
/// pipeline deliberately. A line exactly filling the row keeps the buffer
/// pipeline too (continuation/truncation policy owns that edge); the routed
/// render re-verifies with the pipeline's own per-face natural measurement
/// before committing. `tail` evolves as the writer's row view would: a
/// pushed char becomes `(ch, lone-regional-indicator)`, a merged extender
/// becomes the cluster's last char, a tab's stretch glyph clears it.
pub(super) fn routed_line_scan(
    tty_glyphless: crate::neovm_bridge::TtyGlyphlessCharDisplay,
    text: EmacsTextSlice<'_>,
    byte_idx: usize,
    fit: RowRouteFit<'_>,
    decorations: RoutedLineDecorations<'_>,
    source_end: RowRouteSourceEnd,
) -> Result<RoutedLineScan, RouteRefusal> {
    let mut idx = byte_idx;
    let mut char_len = 0usize;
    let mut has_tab = false;
    let mut has_wide = false;
    let mut composed = Vec::new();
    let mut x_px = fit.start_position.x_px();
    let mut col = fit.start_position.col();
    let mut tail: Option<(char, bool)> = None;
    let mut merge_target = RoutedScanMergeTarget::None;
    let (replacements, overlay_strings) = match decorations {
        RoutedLineDecorations::None => (&[][..], &[][..]),
        RoutedLineDecorations::Replacements(repls) => (repls, &[][..]),
        RoutedLineDecorations::OverlayStrings(anchors) => (&[][..], anchors),
    };
    let mut next_replacement = replacements.iter().peekable();
    let mut next_anchor = overlay_strings.iter().peekable();
    // The maximal-fitting-prefix cut for an over-wide line: every scanned
    // char so far fits; the char at `idx` would cross the right edge, so the
    // routed coverage ends here and the pipeline resumes at `idx`.
    let overflow_prefix =
        |idx: usize, char_len: usize, has_tab: bool, has_wide: bool, composed: Vec<usize>| {
            if char_len == 0 {
                return Err(RouteRefusal::ScanNoFitFirstChar);
            }
            Ok(RoutedLineScan {
                byte_len: idx - byte_idx,
                char_len,
                has_tab,
                has_wide,
                composed,
                line_end: RoutedRowLineEnd::OverflowHandoff,
            })
        };
    let ascii_fast_path =
        matches!(decorations, RoutedLineDecorations::None) && tty_glyphless.has_no_ascii_entries();
    while idx < text.len() {
        if ascii_fast_path {
            // Newline and printable ASCII are single bytes in unibyte and
            // multibyte storage alike.
            let b = text.as_bytes()[idx];
            if b == b'\n' {
                if char_len > 0 && x_px >= fit.right_edge_px {
                    return Err(RouteRefusal::ScanExactFill);
                }
                return Ok(RoutedLineScan {
                    byte_len: idx - byte_idx,
                    char_len,
                    has_tab,
                    has_wide,
                    composed,
                    line_end: RoutedRowLineEnd::Newline,
                });
            }
            if matches!(b, 0x20..=0x7E) {
                // Printable ASCII with no active replacements, overlay-string
                // anchors, or ASCII glyphless entries: every byte is a
                // standalone 1-col Simple char (never composes with any
                // routable tail since ZWJ/RI/complex-script tails are refused).
                let next_x = x_px + fit.char_width_px;
                if next_x > fit.right_edge_px {
                    return overflow_prefix(idx, char_len, has_tab, has_wide, composed);
                }
                x_px = next_x;
                col += 1;
                tail = Some((b as char, false));
                merge_target = RoutedScanMergeTarget::Simple;
                char_len += 1;
                idx += 1;
                continue;
            }
        }
        // A replacement-covered span (increment 2i rung 2): the pen advances
        // by the REPLACEMENT string's predicted columns, not the covered
        // chars', and the covered chars are consumed without classification
        // (they are never rendered — any well-formed UTF-8 content is fine,
        // exactly like the pipeline's skip_chars_until over the covered
        // range). The session renders into the row, so a following extender
        // finds no routable merge target (tail = None) and refuses through
        // the ordinary ladder. A replacement whose advance crosses the right
        // edge refuses outright: replacement rows never route as overflow
        // prefixes (the handoff cut would not be the pipeline's overflow
        // point mid-replacement).
        if let Some(replacement) = next_replacement.peek()
            && char_len == replacement.start
        {
            let advance_px = replacement.advance_cols as f32 * fit.char_width_px;
            if x_px + advance_px > fit.right_edge_px {
                return Err(RouteRefusal::Replacement);
            }
            x_px += advance_px;
            col += replacement.advance_cols;
            tail = None;
            merge_target = RoutedScanMergeTarget::None;
            while char_len < replacement.end() {
                if idx >= text.len() || text.get_byte(idx) == Some(b'\n') {
                    return Err(RouteRefusal::Replacement);
                }
                let consumed = match text {
                    EmacsTextSlice::Unibyte(_) => 1,
                    EmacsTextSlice::Multibyte(_) => {
                        let (_, consumed) = text
                            .decode_routable_char_at(idx)
                            .ok_or(RouteRefusal::ScanChar)?;
                        consumed
                    }
                };
                char_len += 1;
                idx += consumed;
            }
            next_replacement.next();
            continue;
        }
        if text.get_byte(idx) == Some(b'\n') {
            // A bare-newline empty line routes with ZERO covered chars
            // (phase 2h rung 1): the production is RowBreak-only, driving
            // the shared line-end plan. A non-empty line exactly filling the
            // row keeps the pipeline (the line end interacts with
            // continuation policy); an empty line's pen never moved.
            if char_len > 0 && x_px >= fit.right_edge_px {
                return Err(RouteRefusal::ScanExactFill);
            }
            return Ok(RoutedLineScan {
                byte_len: idx - byte_idx,
                char_len,
                has_tab,
                has_wide,
                composed,
                line_end: RoutedRowLineEnd::Newline,
            });
        }
        // An overlay-string ANCHOR (P4.6): the producer surfaces its strings
        // BEFORE the buffer char at this position and does not advance (GNU
        // `push_it (it, NULL)` insertion semantics), so the pen gains the
        // strings' columns and no char is consumed. Strings that would cross
        // the right edge refuse outright rather than cutting a prefix here:
        // the append session clips and breaks rows on its own, so a cut
        // taken mid-anchor is not the pipeline's overflow point. The strings
        // append real glyphs, so a following extender finds no routable
        // merge target.
        if let Some(anchor) = next_anchor.peek()
            && char_len == anchor.at
        {
            let advance_px = anchor.advance_cols as f32 * fit.char_width_px;
            if x_px + advance_px > fit.right_edge_px {
                return Err(RouteRefusal::Overlay);
            }
            x_px += advance_px;
            col += anchor.advance_cols;
            tail = None;
            merge_target = RoutedScanMergeTarget::None;
            next_anchor.next();
            continue;
        }
        // Reject raw unibyte bytes >= 0x80 and malformed/non-Unicode multibyte
        // sequences: the canonical buffer pipeline owns their octal/glyphless
        // rendering.
        let (ch, consumed) = text
            .decode_routable_char_at(idx)
            .ok_or(RouteRefusal::ScanChar)?;
        // A glyphless-char-display entry changes both the emitted text and
        // its width.  Leave this row to the typed buffer pipeline, which has
        // the Lisp table and GNU's TTY-branch semantics.
        if tty_glyphless.method_for(EmacsChar::from_char(ch)).is_some() {
            return Err(RouteRefusal::ScanChar);
        }
        // Pipeline decision order: non-Text chars break the text run into
        // their own items BEFORE any composition (the classify arm below
        // refuses those), while a Text-class char consults the writer's
        // compose ladder first.
        if matches!(
            classify_text_source_char(EmacsChar::from_char(ch)),
            TextSourceCharClassification::Text(_)
        ) && routed_char_would_compose(ch, tail)
        {
            if !(routed_composable_extender(ch) && merge_target == RoutedScanMergeTarget::Simple) {
                return Err(RouteRefusal::ScanCompose);
            }
            // The merge appends no glyph and advances nothing; the cluster's
            // tail becomes the extender (writer: the Composite's last char).
            composed.push(char_len);
            tail = Some((ch, false));
            char_len += 1;
            idx += consumed;
            continue;
        }
        match classify_routed_row_char(ch).ok_or(RouteRefusal::ScanChar)? {
            RoutedRowCharAdvance::Tab => {
                let tab = fit.tab_policy.advance_from(
                    fit.start_position.at_screen_position(x_px, col),
                    fit.char_width_px,
                );
                // A tab crossing the right edge is clipped in place by the
                // pipeline (GNU xdisp.c:26390, tab never split): end the
                // routed prefix BEFORE it and let the pipeline append it.
                if x_px + tab.pixel_width > fit.right_edge_px {
                    return overflow_prefix(idx, char_len, has_tab, has_wide, composed);
                }
                has_tab = true;
                x_px += tab.pixel_width;
                col += tab.width_cols;
                // A tab renders a Stretch glyph: the writer's cluster-tail
                // view yields None over it.
                tail = None;
                merge_target = RoutedScanMergeTarget::None;
            }
            RoutedRowCharAdvance::Cols(cols) => {
                // The pipeline's fit rule: a char fits when its END lands at
                // or inside the right edge (`x + advance <= right_edge`,
                // DisplayRowTextOverflowDecision::for_char). The first char
                // crossing the edge — including a 2-col char straddling it —
                // ends the routed prefix; the pipeline's overflow machinery
                // consumes it (truncation skip / continuation transition).
                if x_px + f32::from(cols) * fit.char_width_px > fit.right_edge_px {
                    return overflow_prefix(idx, char_len, has_tab, has_wide, composed);
                }
                has_wide |= cols == 2;
                x_px += f32::from(cols) * fit.char_width_px;
                col += usize::from(cols);
                tail = Some((ch, is_regional_indicator(ch as u32)));
                merge_target = if cols == 1 {
                    RoutedScanMergeTarget::Simple
                } else {
                    RoutedScanMergeTarget::Wide
                };
            }
        }
        char_len += 1;
        idx += consumed;
    }
    // End of the source text without a newline (phase 2h rung 2): the tail
    // line ends at the accessible end — the read bound never cuts mid-line —
    // and routes as [`RoutedRowLineEnd::EndOfSource`]. Its end-of-buffer
    // finalization (appended default-face space, ends_at_zv, the ZV
    // placeholder) is post-loop pipeline machinery on both modes. The pen
    // may end exactly AT the right edge: with no following char there is no
    // continuation/truncation edge to interact with (every scanned char
    // individually satisfied the fit rule).
    if char_len == 0 {
        return Err(RouteRefusal::ScanEob);
    }
    // The slice can end INSIDE this line (a bounded viewport read's character
    // horizon): the buffer continues past it, so neither the line end nor the
    // continuation/truncation policy it decides is knowable here. Refuse
    // before any plan commits; the pipeline reports the horizon and the walk
    // re-acquires more source.
    if source_end == RowRouteSourceEnd::CharacterHorizon {
        return Err(RouteRefusal::ScanHorizon);
    }
    Ok(RoutedLineScan {
        byte_len: idx - byte_idx,
        char_len,
        has_tab,
        has_wide,
        composed,
        line_end: RoutedRowLineEnd::EndOfSource,
    })
}

/// Display-affecting overlay properties consulted by GNU Emacs 31.1
/// (`src/xdisp.c`, `src/xfaces.c`, `src/indent.c`) that `row_route` does not
/// replicate directly and therefore must refuse (`RouteRefusal::Overlay`).
///
/// Properties handled directly by `row_route`:
/// - `face` (and `char-property-alias-alist` aliases of `face`, e.g.
///   `font-lock-face`): merged through the canonical face resolver, and its
///   overlay endpoints cut face segments.
/// - `before-string` / `after-string`: collected and validated by
///   [`routed_row_overlay_string_scan`] on the direct overlay plist.
/// - `category` (`src/intervals.c:1722-1727`): resolved through
///   [`LayoutBufferView::layout_category_symbol_plist`] and validated with the
///   exact same display-affecting table (conservative refusal when uncaptured).
///
/// Everything outside these display-affecting properties (and outside active
/// `char-property-alias-alist` aliases of them) is package/editing metadata
/// (`magit-section`, `magit-hunk`, `magit-file`, `evaporate`, `priority`,
/// `flycheck-overlay`, hooks, keymaps, etc.) that GNU's display iterator never
/// reads, so metadata-only overlays neither refuse the route nor split face
/// segments.
pub(super) const ROUTE_REFUSED_DISPLAY_OVERLAY_PROPS: [&str; 14] = [
    "display",                      // xdisp.c:1018, 4557, 5763, 6776, 7629
    "invisible",                    // xdisp.c:1019, 3970, 5227, 7165
    "composition",                  // xdisp.c:1020
    "fontified",                    // xdisp.c:1014, 4685, 4785
    "mouse-face",                   // xfaces.c:6910, xdisp.c:37263
    "window",                       // xdisp.c:7158, 7598, xfaces.c:6993
    "line-prefix",                  // xdisp.c:22888, 25198
    "wrap-prefix",                  // xdisp.c:22891, 25191
    "line-height",                  // xdisp.c:24259, 33767
    "line-spacing",                 // xdisp.c:24294, 33840
    "display-line-numbers-disable", // xdisp.c:25786
    "cursor",                       // xdisp.c:18766, 18850, 19038
    "help-echo",                    // xdisp.c:36854, 37409
    "pointer",                      // xdisp.c:37473, 37496
];

/// Conservative fallback allow-list used only when `char-property-alias-alist`
/// is malformed or exceeds the bounded scan cap.
const ROUTE_FALLBACK_ALLOW_OVERLAY_PROPS: [&str; 5] = [
    "face",
    "priority",
    "evaporate",
    "before-string",
    "after-string",
];

const MAX_OVERLAY_PLIST_PAIRS: usize = 128;
const MAX_ALIAS_ALIST_ENTRIES: usize = 32;
const MAX_ALIAS_ALIST_ALIASES: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OverlayPropEffect {
    /// Affects face resolution (`face` or an alias of `face`).
    Face,
    /// Anchors an overlay display string (`before-string` / `after-string`).
    OverlayString,
    /// Indirects to a symbol plist (`category`, GNU `src/intervals.c:1722`).
    Category,
    /// Non-display metadata ignored by GNU's display iterator.
    Metadata,
    /// Display-affecting property not handled by `row_route` -> refuse.
    Refuse,
}

enum OverlayAliasPolicy {
    /// `char-property-alias-alist` is nil or GNU's default `((face font-lock-face))`.
    Standard { font_lock_face_is_face: bool },
    /// Custom bounded `char-property-alias-alist` entries.
    Custom {
        face_aliases: Vec<neovm_core::emacs_core::intern::SymId>,
        refused_aliases: Vec<neovm_core::emacs_core::intern::SymId>,
    },
    /// Malformed or oversized `char-property-alias-alist` -> fall back to strict allow-list.
    Unsupported,
}

impl OverlayAliasPolicy {
    fn from_buffer<B: LayoutBufferView + ?Sized>(buffer: &B) -> Self {
        let Some(alist) = buffer
            .layout_buffer_local_value(crate::neovm_bridge::LayoutVar::CharPropertyAliasAlist)
        else {
            return Self::Standard {
                font_lock_face_is_face: false,
            };
        };
        if alist.is_nil() {
            return Self::Standard {
                font_lock_face_is_face: false,
            };
        }
        // Fast path for GNU's standard single-entry `((face font-lock-face))`.
        if alist.is_cons() && alist.cons_cdr().is_nil() {
            let entry = alist.cons_car();
            if entry.is_cons()
                && entry.cons_car().as_bare_symbol_name() == Some("face")
                && entry.cons_cdr().is_cons()
                && entry.cons_cdr().cons_car().as_bare_symbol_name() == Some("font-lock-face")
                && entry.cons_cdr().cons_cdr().is_nil()
            {
                return Self::Standard {
                    font_lock_face_is_face: true,
                };
            }
        }
        let mut face_aliases = Vec::new();
        let mut refused_aliases = Vec::new();
        let mut tail = alist;
        let mut entry_count = 0usize;
        while !tail.is_nil() {
            if entry_count >= MAX_ALIAS_ALIST_ENTRIES || !tail.is_cons() {
                return Self::Unsupported;
            }
            entry_count += 1;
            let entry = tail.cons_car();
            if !entry.is_cons() {
                return Self::Unsupported;
            }
            let Some(canonical) = entry.cons_car().as_bare_symbol_name() else {
                return Self::Unsupported;
            };
            let is_face = canonical == "face" || canonical == "charset";
            let is_refused_canonical = ROUTE_REFUSED_DISPLAY_OVERLAY_PROPS.contains(&canonical)
                || canonical == "before-string"
                || canonical == "after-string"
                || canonical == "category";
            let mut rest = entry.cons_cdr();
            let mut alias_count = 0usize;
            while !rest.is_nil() {
                if alias_count >= MAX_ALIAS_ALIST_ALIASES || !rest.is_cons() {
                    return Self::Unsupported;
                }
                alias_count += 1;
                let Some(alias_id) = rest.cons_car().as_bare_symbol_id() else {
                    return Self::Unsupported;
                };
                if is_refused_canonical {
                    refused_aliases.push(alias_id);
                } else if is_face {
                    face_aliases.push(alias_id);
                }
                rest = rest.cons_cdr();
            }
            tail = tail.cons_cdr();
        }
        Self::Custom {
            face_aliases,
            refused_aliases,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct ClassifiedOverlayProp {
    effect: OverlayPropEffect,
    /// True when this property key can contribute a `face` value (directly or
    /// through `char-property-alias-alist`), tracked independently of string or
    /// category effects.
    affects_face: bool,
}

impl OverlayAliasPolicy {
    /// True when `char-property-alias-alist` was completely parsed so a
    /// `face`-free classification can soundly emit `LineOverlayFaceHint::NoFace`.
    #[inline]
    fn can_prove_no_face(&self) -> bool {
        !matches!(self, Self::Unsupported)
    }

    fn classify(&self, prop: Value) -> Option<ClassifiedOverlayProp> {
        let name = prop.as_bare_symbol_name()?;
        match self {
            Self::Unsupported => {
                if !ROUTE_FALLBACK_ALLOW_OVERLAY_PROPS.contains(&name) {
                    return Some(ClassifiedOverlayProp {
                        effect: OverlayPropEffect::Refuse,
                        affects_face: false,
                    });
                }
                Some(match name {
                    "face" => ClassifiedOverlayProp {
                        effect: OverlayPropEffect::Face,
                        affects_face: true,
                    },
                    "before-string" | "after-string" => ClassifiedOverlayProp {
                        effect: OverlayPropEffect::OverlayString,
                        affects_face: false,
                    },
                    _ => ClassifiedOverlayProp {
                        effect: OverlayPropEffect::Metadata,
                        affects_face: false,
                    },
                })
            }
            Self::Standard {
                font_lock_face_is_face,
            } => Some(match name {
                "face" | "charset" => ClassifiedOverlayProp {
                    effect: OverlayPropEffect::Face,
                    affects_face: true,
                },
                "font-lock-face" if *font_lock_face_is_face => ClassifiedOverlayProp {
                    effect: OverlayPropEffect::Face,
                    affects_face: true,
                },
                "before-string" | "after-string" => ClassifiedOverlayProp {
                    effect: OverlayPropEffect::OverlayString,
                    affects_face: false,
                },
                "category" => ClassifiedOverlayProp {
                    effect: OverlayPropEffect::Category,
                    affects_face: false,
                },
                _ if ROUTE_REFUSED_DISPLAY_OVERLAY_PROPS.contains(&name) => ClassifiedOverlayProp {
                    effect: OverlayPropEffect::Refuse,
                    affects_face: false,
                },
                _ => ClassifiedOverlayProp {
                    effect: OverlayPropEffect::Metadata,
                    affects_face: false,
                },
            }),
            Self::Custom {
                face_aliases,
                refused_aliases,
            } => {
                let id = prop.as_bare_symbol_id()?;
                if ROUTE_REFUSED_DISPLAY_OVERLAY_PROPS.contains(&name)
                    || refused_aliases.contains(&id)
                {
                    return Some(ClassifiedOverlayProp {
                        effect: OverlayPropEffect::Refuse,
                        affects_face: false,
                    });
                }
                let is_face_alias = face_aliases.contains(&id);
                Some(match name {
                    "face" | "charset" => ClassifiedOverlayProp {
                        effect: OverlayPropEffect::Face,
                        affects_face: true,
                    },
                    "before-string" | "after-string" => ClassifiedOverlayProp {
                        effect: OverlayPropEffect::OverlayString,
                        affects_face: is_face_alias,
                    },
                    "category" => ClassifiedOverlayProp {
                        effect: OverlayPropEffect::Category,
                        affects_face: is_face_alias,
                    },
                    _ if is_face_alias => ClassifiedOverlayProp {
                        effect: OverlayPropEffect::Face,
                        affects_face: true,
                    },
                    _ => ClassifiedOverlayProp {
                        effect: OverlayPropEffect::Metadata,
                        affects_face: false,
                    },
                })
            }
        }
    }
}

/// Inspect a `category` symbol's captured plist using the same display-property
/// policy. Returns `None` (refusing the route) if the category is uncaptured,
/// malformed, nested, or carries any display hazard or overlay string; returns
/// `Some(affects_face)` otherwise.
fn inspect_category_symbol_plist<B: LayoutBufferView + ?Sized>(
    buffer: &B,
    category: Value,
    aliases: &OverlayAliasPolicy,
) -> Option<bool> {
    if category.is_nil() {
        return Some(false);
    }
    let plist = buffer.layout_category_symbol_plist(category)?;
    let mut tail = plist;
    let mut pairs = 0usize;
    let mut affects_face = false;
    while !tail.is_nil() {
        if pairs >= MAX_OVERLAY_PLIST_PAIRS || !tail.is_cons() {
            return None;
        }
        pairs += 1;
        let prop = tail.cons_car();
        let rest = tail.cons_cdr();
        if !rest.is_cons() {
            return None;
        }
        let classified = aliases.classify(prop)?;
        affects_face |= classified.affects_face;
        match classified.effect {
            OverlayPropEffect::Face => affects_face = true,
            OverlayPropEffect::Metadata => {}
            // Overlay strings inside `category` are not collected by
            // `routed_row_overlay_string_scan`, and nested `category` or any
            // display hazard stays on the canonical buffer pipeline.
            OverlayPropEffect::OverlayString
            | OverlayPropEffect::Category
            | OverlayPropEffect::Refuse => return None,
        }
        tail = rest.cons_cdr();
    }
    Some(affects_face)
}

/// The overlay facts of a candidate row: whether any overlay intersects it,
/// the overlay start/end CHAR boundaries strictly inside the line, and the
/// overlapping [`crate::neovm_bridge::LineOverlay`] entries reused by segment
/// face probing so routed rows never re-walk the overlay B+ tree per segment.
pub(super) struct RoutedRowOverlayScan {
    pub(super) has_overlay: bool,
    pub(super) boundaries: Vec<usize>,
    pub(super) line_overlays: Vec<crate::neovm_bridge::LineOverlay>,
}

/// One overlay-string ANCHOR inside a routed row: the CHAR offset where the
/// producer surfaces its typed insertion element, and the strings collected
/// there in GNU `compare_overlay_entries` order.
///
/// An insertion consumes no buffer characters (GNU `push_it (it, NULL)`
/// resumes at the same position), so `at` is both the start and the end of
/// the part this becomes — which is exactly why the parts of a routed row
/// cannot be ordered by position alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RoutedRowOverlayStrings {
    /// CHAR offset of the anchor within the line.
    at: usize,
    /// The producer's collection at `at`, already GNU-ordered. The routed
    /// commit hands this slice to the SAME session `render.rs` drives, so
    /// content and order are the producer's, not a second derivation.
    strings: Vec<OverlayDisplayString>,
    /// The strings' combined logical-cell advance for the classifier's fit
    /// walk. The probe re-verifies it with the session's own base face.
    advance_cols: usize,
}

/// What [`routed_row_overlay_string_scan`] found on the line: the routable
/// anchors, and the offsets of the anchors whose strings are not routable.
/// Both are reported rather than decided, because whether either matters
/// depends on where the routed coverage ends.
#[derive(Default)]
pub(super) struct RoutedRowOverlayStringScan {
    pub(super) anchors: Vec<RoutedRowOverlayStrings>,
    /// CHAR offsets of anchors outside the routable string class. The caller
    /// refuses only for the ones the coverage reaches, mirroring how
    /// [`RoutedRowDisplayScan`] treats an unroutable `display` value.
    pub(super) hazards: Vec<usize>,
}

impl RoutedRowOverlayStrings {
    pub(crate) fn at(&self) -> usize {
        self.at
    }

    pub(crate) fn strings(&self) -> &[OverlayDisplayString] {
        &self.strings
    }

    pub(crate) fn advance_cols(&self) -> usize {
        self.advance_cols
    }
}

/// Single-pass overlay classification for one candidate line, produced by
/// [`routed_row_line_overlay_scan`] so the classifier walks the overlay
/// interval tree and each overlay's plist ONCE per row instead of twice.
pub(super) struct RoutedLineOverlayEntry {
    line_overlay: crate::neovm_bridge::LineOverlay,
    affects_face: bool,
    has_string_anchor: bool,
    refused: bool,
}

pub(super) struct RoutedLineOverlayScan {
    pub(super) strings: RoutedRowOverlayStringScan,
    entries: Vec<RoutedLineOverlayEntry>,
}

impl RoutedLineOverlayScan {
    /// Finalize the overlay classification against the actual routed coverage
    /// `[start_byte, coverage_end_byte]` without a second interval-tree walk
    /// or plist scan.
    pub(super) fn finish_for_coverage<B: LayoutBufferView + ?Sized>(
        &self,
        buffer: &B,
        row_charpos: i64,
        start_byte: usize,
        coverage_end_byte: usize,
    ) -> Option<RoutedRowOverlayScan> {
        let mut scan = RoutedRowOverlayScan {
            has_overlay: false,
            boundaries: Vec::new(),
            line_overlays: Vec::new(),
        };
        for entry in &self.entries {
            let range = entry.line_overlay.range();
            let (ov_start, ov_end) = (range.start().get(), range.end().get());
            if ov_start > coverage_end_byte || ov_end < start_byte {
                continue;
            }
            if entry.refused {
                return None;
            }
            scan.line_overlays.push(entry.line_overlay);
            if entry.affects_face {
                scan.has_overlay = true;
            }
            if entry.affects_face || entry.has_string_anchor {
                for boundary in entry.line_overlay.endpoints() {
                    let boundary_raw = boundary.get();
                    if boundary_raw > start_byte && boundary_raw < coverage_end_byte {
                        let char_offset = buffer
                            .layout_emacs_byte_pos_to_char_pos(boundary)
                            .get()
                            .checked_sub(row_charpos.max(0) as usize)?;
                        scan.boundaries.push(char_offset);
                    }
                }
            }
        }
        Some(scan)
    }
}

/// Presence of `before-string`/`after-string` properties in an overlay's plist.
///
/// Separates boundary-only nil properties from non-nil overlay strings so the
/// impossible state "has non-nil string without string property" is
/// unrepresentable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlayStringAnchorState {
    None,
    NilOnly,
    NonNil,
}

impl OverlayStringAnchorState {
    #[inline]
    fn note_property(&mut self, value: Value) {
        if !value.is_nil() {
            *self = Self::NonNil;
        } else if *self == Self::None {
            *self = Self::NilOnly;
        }
    }

    #[inline]
    fn has_boundary(self) -> bool {
        !matches!(self, Self::None)
    }

    #[inline]
    fn has_non_nil_string(self) -> bool {
        matches!(self, Self::NonNil)
    }
}

/// Classification of one overlay's plist under `row_route`'s display-property
/// policy, computed once per overlay per viewport walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlayPlistClass {
    /// Admitted by `row_route`'s property policy.
    Allowed {
        affects_face: bool,
        strings: OverlayStringAnchorState,
    },
    /// Refused (disallowed display property, malformed plist, or uncaptured
    /// category).
    Refused,
}

impl OverlayPlistClass {
    fn into_routed_entry(
        self,
        line_overlay: crate::neovm_bridge::LineOverlay,
    ) -> RoutedLineOverlayEntry {
        match self {
            Self::Allowed {
                affects_face,
                strings,
            } => RoutedLineOverlayEntry {
                line_overlay,
                affects_face,
                has_string_anchor: strings.has_boundary(),
                refused: false,
            },
            Self::Refused => RoutedLineOverlayEntry {
                line_overlay,
                affects_face: false,
                has_string_anchor: false,
                refused: true,
            },
        }
    }

    #[inline]
    fn has_non_nil_string(self) -> bool {
        matches!(self, Self::Allowed { strings, .. } if strings.has_non_nil_string())
    }

    #[inline]
    fn face_hint(self, aliases: &OverlayAliasPolicy) -> crate::neovm_bridge::LineOverlayFaceHint {
        if !aliases.can_prove_no_face() {
            return crate::neovm_bridge::LineOverlayFaceHint::MayAffectFace;
        }
        match self {
            Self::Allowed {
                affects_face: false,
                ..
            } => crate::neovm_bridge::LineOverlayFaceHint::NoFace,
            Self::Allowed {
                affects_face: true, ..
            }
            | Self::Refused => crate::neovm_bridge::LineOverlayFaceHint::MayAffectFace,
        }
    }
}

fn classify_overlay_plist<B: LayoutBufferView + ?Sized>(
    buffer: &B,
    overlays: crate::neovm_bridge::LayoutOverlays<'_>,
    overlay: Value,
    aliases: &OverlayAliasPolicy,
) -> OverlayPlistClass {
    let Some(plist) = overlays.overlay_plist(overlay) else {
        return OverlayPlistClass::Refused;
    };
    let mut tail = plist;
    let mut pairs = 0usize;
    let mut affects_face = false;
    let mut strings = OverlayStringAnchorState::None;
    while !tail.is_nil() {
        if pairs >= MAX_OVERLAY_PLIST_PAIRS || !tail.is_cons() {
            return OverlayPlistClass::Refused;
        }
        pairs += 1;
        let prop = tail.cons_car();
        let rest = tail.cons_cdr();
        if !rest.is_cons() {
            return OverlayPlistClass::Refused;
        }
        let val = rest.cons_car();
        let Some(classified) = aliases.classify(prop) else {
            return OverlayPlistClass::Refused;
        };
        affects_face |= classified.affects_face;
        match classified.effect {
            OverlayPropEffect::Face => affects_face = true,
            OverlayPropEffect::OverlayString => strings.note_property(val),
            OverlayPropEffect::Category => {
                match inspect_category_symbol_plist(buffer, val, aliases) {
                    Some(cat_face) => affects_face |= cat_face,
                    None => return OverlayPlistClass::Refused,
                }
            }
            OverlayPropEffect::Metadata => {}
            OverlayPropEffect::Refuse => return OverlayPlistClass::Refused,
        }
        tail = rest.cons_cdr();
    }
    OverlayPlistClass::Allowed {
        affects_face,
        strings,
    }
}

#[derive(Clone, Copy, Debug)]
struct LineOverlayScanQuery {
    window_id: Option<u64>,
    row_charpos: i64,
    range: EmacsByteRange,
}

fn collect_overlay_string_anchors<B: LayoutBufferView>(
    buffer: &B,
    query: LineOverlayScanQuery,
    anchor_bytes: &mut Vec<EmacsBytePos>,
) -> Result<RoutedRowOverlayStringScan, RouteRefusal> {
    let mut strings = RoutedRowOverlayStringScan::default();
    let Some(window_id) = query.window_id else {
        return Ok(strings);
    };
    if anchor_bytes.is_empty() {
        return Ok(strings);
    }
    anchor_bytes.sort_unstable();
    anchor_bytes.dedup();
    let props = crate::neovm_bridge::RustTextPropAccess::new_for_window(buffer, window_id);
    for &anchor_byte in anchor_bytes.iter() {
        if anchor_byte < query.range.start() || anchor_byte > query.range.end() {
            continue;
        }
        let anchor_charpos = buffer.layout_emacs_byte_pos_to_char_pos(anchor_byte).get();
        let collected = props.overlay_strings_at(anchor_charpos as i64);
        if collected.is_empty() {
            continue;
        }
        if anchor_byte == query.range.start() {
            return Err(RouteRefusal::Overlay);
        }
        let at = anchor_charpos
            .checked_sub(query.row_charpos.max(0) as usize)
            .ok_or(RouteRefusal::Boundary)?;
        let mut advance_cols = 0usize;
        let routable =
            collected.iter().all(
                |string| match routed_lisp_string_advance_cols(string.string) {
                    Some(cols) => {
                        advance_cols += cols;
                        true
                    }
                    None => false,
                },
            );
        if !routable {
            strings.hazards.push(at);
            continue;
        }
        strings.anchors.push(RoutedRowOverlayStrings {
            at,
            strings: collected,
            advance_cols,
        });
    }
    Ok(strings)
}

struct ViewportOverlayEntry {
    line_overlay: crate::neovm_bridge::LineOverlay,
    /// Cached plist classification, populated lazily on the first candidate row
    /// that intersects this overlay.
    plist_class: Option<OverlayPlistClass>,
}

impl ViewportOverlayEntry {
    fn classify<B: LayoutBufferView + ?Sized>(
        &mut self,
        buffer: &B,
        overlays: crate::neovm_bridge::LayoutOverlays<'_>,
        aliases: &OverlayAliasPolicy,
    ) -> OverlayPlistClass {
        if let Some(class) = self.plist_class {
            return class;
        }
        let class = classify_overlay_plist(buffer, overlays, self.line_overlay.overlay(), aliases);
        self.plist_class = Some(class);
        self.line_overlay = self.line_overlay.with_face_hint(class.face_hint(aliases));
        class
    }

    fn collect_if_intersecting<B: LayoutBufferView + ?Sized>(
        &mut self,
        buffer: &B,
        overlays: crate::neovm_bridge::LayoutOverlays<'_>,
        aliases: &OverlayAliasPolicy,
        query: LineOverlayScanQuery,
        line_entries: &mut Vec<RoutedLineOverlayEntry>,
        anchor_bytes: &mut Vec<EmacsBytePos>,
    ) {
        let range = self.line_overlay.range();
        if range.start() > query.range.end() || range.end() < query.range.start() {
            return;
        }
        let class = self.classify(buffer, overlays, aliases);
        if class.has_non_nil_string() && query.window_id.is_some() {
            anchor_bytes.push(range.start());
            anchor_bytes.push(range.end());
        }
        line_entries.push(class.into_routed_entry(self.line_overlay));
    }
}

struct SortedViewportOverlays {
    aliases: OverlayAliasPolicy,
    entries: Vec<ViewportOverlayEntry>,
    active: Vec<usize>,
    next_idx: usize,
    cursor_start: EmacsBytePos,
    checkpoint_scratch: Vec<crate::neovm_bridge::LineOverlay>,
}

impl SortedViewportOverlays {
    /// Advance the monotonic active set so it contains every entry with
    /// `start <= query.end() && end >= query.start()` in ascending index order.
    fn advance_active_window(&mut self, query: EmacsByteRange) {
        let query_start = query.start();
        let query_end = query.end();
        if query_start < self.cursor_start {
            self.active.clear();
            self.next_idx = 0;
            self.cursor_start = EmacsBytePos::new(0);
        }
        if query_start > self.cursor_start {
            let entries = &self.entries;
            self.active
                .retain(|&idx| entries[idx].line_overlay.range().end() >= query_start);
            self.cursor_start = query_start;
        }
        while self.next_idx < self.entries.len() {
            let range = self.entries[self.next_idx].line_overlay.range();
            if range.start() > query_end {
                break;
            }
            if range.end() >= query_start {
                self.active.push(self.next_idx);
            }
            self.next_idx += 1;
        }
    }

    fn checkpoint_window_at<B: LayoutBufferView>(
        &mut self,
        buffer: &B,
        bytepos: EmacsBytePos,
        viewport_end: EmacsBytePos,
    ) -> crate::neovm_bridge::LineOverlayWindow<'_> {
        self.advance_active_window(EmacsByteRange::new(bytepos, bytepos));
        self.checkpoint_scratch.clear();
        let overlays = buffer.layout_overlays();
        // `self.active` preserves ascending index order and `self.entries` is
        // sorted by `start` ascending, so every covering overlay (`start <=
        // bytepos`) precedes any future overlay (`start > bytepos`) left in
        // `self.active` by an earlier wider `scan_line`. Copy only covering
        // overlays plus the single earliest future overlay so `next_boundary_after`
        // finds the exact nearest boundary in O(covering + 1).
        let mut first_future = None;
        for &idx in &self.active {
            let entry = &mut self.entries[idx];
            if entry.line_overlay.range().start() <= bytepos {
                let _ = entry.classify(buffer, overlays, &self.aliases);
                self.checkpoint_scratch.push(entry.line_overlay);
            } else {
                first_future = Some(entry.line_overlay);
                break;
            }
        }
        if let Some(next_overlay) = first_future.or_else(|| {
            self.entries
                .get(self.next_idx)
                .map(|entry| entry.line_overlay)
        }) {
            self.checkpoint_scratch.push(next_overlay);
        }
        crate::neovm_bridge::LineOverlayWindow::new(&self.checkpoint_scratch, viewport_end)
    }

    fn scan_line<B: LayoutBufferView>(
        &mut self,
        buffer: &B,
        overlays: crate::neovm_bridge::LayoutOverlays<'_>,
        query: LineOverlayScanQuery,
        line_entries: &mut Vec<RoutedLineOverlayEntry>,
        anchor_bytes: &mut Vec<EmacsBytePos>,
    ) {
        self.advance_active_window(query.range);
        for &idx in &self.active {
            self.entries[idx].collect_if_intersecting(
                buffer,
                overlays,
                &self.aliases,
                query,
                line_entries,
                anchor_bytes,
            );
        }
    }
}

struct UnsortedViewportOverlays {
    aliases: OverlayAliasPolicy,
    entries: Vec<ViewportOverlayEntry>,
    raw_overlays: Vec<crate::neovm_bridge::LineOverlay>,
}

enum ViewportOverlayState {
    Empty,
    Sorted(SortedViewportOverlays),
    Unsorted(UnsortedViewportOverlays),
}

/// Walk-scoped cache of all overlays intersecting the visible text slice
/// `[viewport.start(), viewport.end()]`.
///
/// Replaces per-row `OrderedShiftTree` range queries, per-row `RwLock` locks,
/// repeated hunk-overlay plist walks, and per-row-start `overlay_faces_at`
/// tree descents with a single viewport range query + monotonic active-window
/// sweep.
pub(crate) struct ViewportOverlayCache {
    viewport: EmacsByteRange,
    state: ViewportOverlayState,
}

impl ViewportOverlayCache {
    pub(crate) fn capture<B: LayoutBufferView>(buffer: &B, viewport: EmacsByteRange) -> Self {
        let overlays = buffer.layout_overlays();
        if overlays.is_empty() {
            return Self {
                viewport,
                state: ViewportOverlayState::Empty,
            };
        }
        let raw_overlays =
            overlays_possibly_intersecting(overlays, viewport.start().get(), viewport.end().get());
        if raw_overlays.is_empty() {
            return Self {
                viewport,
                state: ViewportOverlayState::Empty,
            };
        }
        let is_start_sorted = raw_overlays
            .windows(2)
            .all(|w| w[0].range().start() <= w[1].range().start());
        let aliases = OverlayAliasPolicy::from_buffer(buffer);
        let entries = raw_overlays
            .iter()
            .copied()
            .map(|line_overlay| ViewportOverlayEntry {
                line_overlay,
                plist_class: None,
            })
            .collect();
        let state = if is_start_sorted {
            ViewportOverlayState::Sorted(SortedViewportOverlays {
                aliases,
                entries,
                active: Vec::new(),
                next_idx: 0,
                cursor_start: EmacsBytePos::new(0),
                checkpoint_scratch: Vec::new(),
            })
        } else {
            ViewportOverlayState::Unsorted(UnsortedViewportOverlays {
                aliases,
                entries,
                raw_overlays,
            })
        };
        Self { viewport, state }
    }

    /// Borrow a [`crate::neovm_bridge::LineOverlayWindow`] covering `bytepos`
    /// and the exact nearest overlay boundary in `(bytepos, viewport.end()]`, or
    /// `None` when `bytepos` lies outside the cached viewport range.
    pub(crate) fn checkpoint_window_at<B: LayoutBufferView>(
        &mut self,
        buffer: &B,
        bytepos: EmacsBytePos,
    ) -> Option<crate::neovm_bridge::LineOverlayWindow<'_>> {
        if bytepos < self.viewport.start() || bytepos > self.viewport.end() {
            return None;
        }
        let viewport_end = self.viewport.end();
        match &mut self.state {
            ViewportOverlayState::Empty => Some(crate::neovm_bridge::LineOverlayWindow::new(
                &[],
                viewport_end,
            )),
            ViewportOverlayState::Sorted(sorted) => {
                Some(sorted.checkpoint_window_at(buffer, bytepos, viewport_end))
            }
            ViewportOverlayState::Unsorted(unsorted) => Some(
                crate::neovm_bridge::LineOverlayWindow::new(&unsorted.raw_overlays, viewport_end),
            ),
        }
    }

    /// Same semantics as [`routed_row_line_overlay_scan`], reusing the
    /// viewport-wide overlay list and classifying each overlay's plist at most
    /// once across all rows in the viewport.
    pub(super) fn scan_line<B: LayoutBufferView>(
        &mut self,
        buffer: &B,
        window_id: Option<u64>,
        row_charpos: i64,
        start_byte: usize,
        line_end_byte: usize,
    ) -> Result<RoutedLineOverlayScan, RouteRefusal> {
        let query = LineOverlayScanQuery {
            window_id,
            row_charpos,
            range: EmacsByteRange::new(
                EmacsBytePos::new(start_byte),
                EmacsBytePos::new(line_end_byte),
            ),
        };
        if query.range.start() < self.viewport.start() || query.range.end() > self.viewport.end() {
            return routed_row_line_overlay_scan(
                buffer,
                window_id,
                row_charpos,
                start_byte,
                line_end_byte,
            );
        }
        let overlays = buffer.layout_overlays();
        let mut line_entries = Vec::new();
        let mut anchor_bytes: Vec<EmacsBytePos> = Vec::new();
        match &mut self.state {
            ViewportOverlayState::Empty => {
                return Ok(RoutedLineOverlayScan {
                    strings: RoutedRowOverlayStringScan::default(),
                    entries: Vec::new(),
                });
            }
            ViewportOverlayState::Sorted(sorted) => {
                sorted.scan_line(
                    buffer,
                    overlays,
                    query,
                    &mut line_entries,
                    &mut anchor_bytes,
                );
            }
            ViewportOverlayState::Unsorted(unsorted) => {
                for entry in &mut unsorted.entries {
                    entry.collect_if_intersecting(
                        buffer,
                        overlays,
                        &unsorted.aliases,
                        query,
                        &mut line_entries,
                        &mut anchor_bytes,
                    );
                }
            }
        }
        let strings = collect_overlay_string_anchors(buffer, query, &mut anchor_bytes)?;
        Ok(RoutedLineOverlayScan {
            strings,
            entries: line_entries,
        })
    }
}

/// Fused single-pass overlay scan over `[start_byte, line_end_byte]`: queries
/// the overlay interval tree ONCE, walks each intersecting overlay's plist
/// ONCE to classify face/string/category/refused properties, and collects
/// overlay-string anchors only for overlays that actually carry a non-nil
/// `before-string`/`after-string`.
pub(super) fn routed_row_line_overlay_scan<B: LayoutBufferView>(
    buffer: &B,
    window_id: Option<u64>,
    row_charpos: i64,
    start_byte: usize,
    line_end_byte: usize,
) -> Result<RoutedLineOverlayScan, RouteRefusal> {
    let overlays = buffer.layout_overlays();
    if overlays.is_empty() {
        return Ok(RoutedLineOverlayScan {
            strings: RoutedRowOverlayStringScan::default(),
            entries: Vec::new(),
        });
    }
    let query = LineOverlayScanQuery {
        window_id,
        row_charpos,
        range: EmacsByteRange::new(
            EmacsBytePos::new(start_byte),
            EmacsBytePos::new(line_end_byte),
        ),
    };
    let aliases = OverlayAliasPolicy::from_buffer(buffer);
    let mut entries = Vec::new();
    let mut anchor_bytes: Vec<EmacsBytePos> = Vec::new();
    for line_overlay in overlays_possibly_intersecting(overlays, start_byte, line_end_byte) {
        let range = line_overlay.range();
        if range.start() > query.range.end() || range.end() < query.range.start() {
            continue;
        }
        let class = classify_overlay_plist(buffer, overlays, line_overlay.overlay(), &aliases);
        if class.has_non_nil_string() && window_id.is_some() {
            anchor_bytes.push(range.start());
            anchor_bytes.push(range.end());
        }
        entries
            .push(class.into_routed_entry(line_overlay.with_face_hint(class.face_hint(&aliases))));
    }
    let strings = collect_overlay_string_anchors(buffer, query, &mut anchor_bytes)?;
    Ok(RoutedLineOverlayScan { strings, entries })
}

/// The routable Lisp-string class, shared by `display` replacements and
/// overlay strings: a plain, property-less string whose every char has an
/// unambiguous column width. Returns its total advance in columns.
///
/// A newline would end the row, a tab expands pen-dependently in the
/// session's own frame, and text properties re-face (or re-shape) the string
/// mid-flight — none of which the classifier's logical-cell fit walk can
/// predict, so all three refuse. This is ONE predicate deliberately: the two
/// callers must agree about what "plain enough to route" means, and a second
/// copy would drift.
pub(super) fn routed_lisp_string_advance_cols(value: Value) -> Option<usize> {
    let text = value.as_utf8_str()?;
    if text.is_empty() {
        return None;
    }
    if neovm_core::emacs_core::value::string_has_text_properties_for_value(value) {
        return None;
    }
    let mut advance_cols = 0usize;
    for ch in text.chars() {
        match classify_routed_row_char(ch) {
            Some(RoutedRowCharAdvance::Cols(cols)) => advance_cols += usize::from(cols),
            Some(RoutedRowCharAdvance::Tab) | None => return None,
        }
    }
    Some(advance_cols)
}

/// Find the overlay-string anchors on the line `[start_byte, line_end_byte]`
/// and collect the strings at each, refusing the route for anything the
/// routed row shape cannot express.
///
/// Anchor positions are the endpoints of the intersecting overlays that carry
/// a string property (before-string at the start, after-string at the end);
/// the CONTENT at each position comes from `overlay_strings_at`, the same
/// producer-side collection the pipeline renders, so the two can never
/// disagree about which strings are there, in which order, or whether a
/// position is an anchor at all (GNU drops empty strings at collection —
/// `STRINGP && SCHARS`, xdisp.c:7171-7182 — so an overlay whose only string
/// is `""` anchors nothing and must not refuse).
///
/// Refuses outright only for an anchor ON the row start: the visible loop
/// attempts the route BEFORE the pipeline step that would emit the strings
/// (loop_render.rs), so a routed row start would DROP them. That is a
/// correctness bound, and it needs no coverage knowledge — offset 0 is inside
/// every coverage.
///
/// Everything else this scan finds is REPORTED, not decided, because both
/// remaining questions turn on where the routed coverage ends and the fit
/// walk has not run yet. An anchor whose strings are outside the routable
/// class is recorded as a HAZARD at its offset, exactly as
/// [`routed_row_replacement_scan`] records an unroutable `display` value, and
/// the caller refuses only if the coverage reaches it. Deciding either here
/// instead cost real routing: refusing a line-end anchor lost every prefix
/// row of a long wrapped line, and refusing an unroutable string lost the
/// prefix rows of a line whose unroutable string sits in the unreached tail.
///
/// Anchors before `start_byte` are simply not this row's: they were emitted
/// on an earlier row.
/// The overlays that can intersect `[start_byte, end_byte]`, without walking
/// the whole buffer.
///
/// Both row scans used to iterate EVERY overlay in the buffer and look each
/// one's start and end up through the interval tree before discarding the ones
/// that miss the row. That is O(overlays x rows) with two tree lookups per
/// pair, and it dominated overlay cost: on a 200-diagnostic buffer it drove
/// 94,199 position lookups where GNU's redisplay -- which iterates its interval
/// tree over the row's range -- issued 1,155.
///
/// The window is widened by a byte on each side and the caller keeps its own
/// intersection test, so this returns a superset of what the scans previously
/// considered and the filtering decision is unchanged. An overlay ending
/// exactly at `start_byte` still reaches the caller, which the half-open query
/// alone would drop.
fn overlays_possibly_intersecting(
    overlays: crate::neovm_bridge::LayoutOverlays<'_>,
    start_byte: usize,
    end_byte: usize,
) -> Vec<crate::neovm_bridge::LineOverlay> {
    let scan_range = EmacsByteRange::new(
        EmacsBytePos::new(start_byte.saturating_sub(1)),
        EmacsBytePos::new(end_byte.saturating_add(1)),
    );
    let mut entries: Vec<crate::neovm_bridge::LineOverlay> = overlays
        .overlays_with_ranges_in_emacs_byte_range(scan_range)
        .into_iter()
        .map(|(overlay, range)| crate::neovm_bridge::LineOverlay::new(overlay, range))
        .collect();
    // Deduplicate by object identity (`eq`) while preserving the ascending
    // `OrderedShiftTree` traversal order so reused line overlays feed face
    // priority sorting in the exact same order as `overlays_at_emacs_byte_pos`.
    if entries.len() <= 16 {
        let mut write = 0usize;
        for read in 0..entries.len() {
            let bits = entries[read].overlay().bits();
            if !entries[..write]
                .iter()
                .any(|entry| entry.overlay().bits() == bits)
            {
                entries[write] = entries[read];
                write += 1;
            }
        }
        entries.truncate(write);
    } else {
        let mut seen =
            rustc_hash::FxHashSet::with_capacity_and_hasher(entries.len(), Default::default());
        entries.retain(|entry| seen.insert(entry.overlay().bits()));
    }
    entries
}

/// Scan the line `[start_byte, line_end_byte]` for `display` text properties
/// (increment 2i rung 2), walking property-change positions exactly like the
/// hazard walk. Every `display` value found must be a routable replacement
/// (a plain, property-less, single-line string of unambiguous-width chars,
/// anchored strictly inside the line and covering chars strictly before the
/// newline) or the row refuses. The covered extent is not mirrored from the
/// pipeline — it IS the pipeline's, taken from
/// [`ReplacementCoveredSpan::for_property_source`] through
/// [`RoutedScanExtentLookup`] (GNU `display_prop_end` /
/// `next_single_char_property_change(pos, Qdisplay)`: the range over which the
/// resolved value stays the SAME object). `line_end_byte` is the newline's
/// byte (or the source end for the tail line); a value covering it would
/// replace the line end and refuses.
///
/// Overlay-supplied `display` never reaches this scan: the overlay allow-list
/// refuses any intersecting overlay carrying `display`, so the text-property
/// read here resolves the same winner as the pipeline's
/// `get_char_property`-style overlay-or-text read.
/// Parse the rung-3 routable space shape: exactly `(space :width N)` with a
/// positive fixnum N, nothing else. Every other `(space …)` form —
/// `:align-to` (targets a column), `:relative-width` (consults the covered
/// char's font), extra vertical keys, float widths, expression operands
/// riding `calc_pixel_width_or_height` — keeps the buffer pipeline: their
/// widths are pen/metric-dependent in ways the classifier's logical-cell
/// pre-filter cannot predict. For the plain form GNU's width is N times the
/// canonical column width (xdisp.c calc_pixel_width_or_height, bare numbers
/// scale by FRAME_COLUMN_WIDTH on the horizontal axis), which is exactly N
/// advance columns for the fit walk; the probe re-verifies with the
/// session's own resolved stretch width.
pub(super) fn routed_space_width_cols(spec: Value) -> Option<usize> {
    use crate::display_spec::DisplaySpaceKey;
    if !crate::display_spec::is_display_space_spec(&spec) {
        return None;
    }
    let rest = spec.cons_cdr();
    if !rest.is_cons() {
        return None;
    }
    if DisplaySpaceKey::from_lisp_value(rest.cons_car()) != Some(DisplaySpaceKey::Width) {
        return None;
    }
    let tail = rest.cons_cdr();
    if !tail.is_cons() || !tail.cons_cdr().is_nil() {
        return None;
    }
    let cols = tail.cons_car().as_fixnum()?;
    (1..=512).contains(&cols).then_some(cols as usize)
}

/// First unroutable `display` property encountered along a line scan.
///
/// The scan stops at the first hazard, so storing `Option<RoutedDisplayHazard>`
/// instead of a `Vec` enforces the single-hazard invariant at compile time with
/// zero heap allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RoutedDisplayHazard {
    pub(super) offset: usize,
    pub(super) reason: RouteRefusal,
}

/// Outcome of the display-property line scan: the routable replacement
/// candidates in ascending order, plus the first unroutable `display` prop
/// (if any). The classifier refuses only when that hazard falls inside (or at
/// the end of) the ROUTED coverage — a prop in the unreached tail of an
/// overflow-prefix plan stays with the pipeline at resume, preserving the
/// phase-2f class exactly.
pub(super) struct RoutedRowDisplayScan {
    pub(super) replacements: Vec<RoutedRowReplacement>,
    pub(super) first_hazard: Option<RoutedDisplayHazard>,
}

/// The four lookups [`ReplacementCoveredSpan::for_property_source`] needs, as
/// the routed line scan can answer them: over the buffer view's TEXT
/// properties, bounded by the line end.
///
/// The scan reads only text properties, and that is sound rather than lucky:
/// `display` is in [`ROUTE_REFUSED_DISPLAY_OVERLAY_PROPS`], so an overlay carrying one
/// refuses the route outright, well before this scan runs. The source reaching
/// the constructor from here is therefore always `overlay: None`.
pub(super) struct RoutedScanExtentLookup<'a, B: ?Sized> {
    buffer: &'a B,
    /// The line end (the newline's position, or the source end for the tail
    /// line). Clipping the extent here rather than letting it run past is what
    /// lets the caller ask its one routability question — does the covered
    /// range reach the line end? — as a comparison instead of a second walk.
    line_end: CharPos0,
    /// Exclusive upper byte bound (`line_end_byte + 1`) for bounded
    /// single-property `display` scans inside covered extents.
    scan_limit: EmacsBytePos,
    display_prop: Value,
}

impl<B: LayoutBufferView + ?Sized> DisplayReplacementExtentLookup
    for RoutedScanExtentLookup<'_, B>
{
    fn extent_scan_end(&self) -> CharPos0 {
        self.line_end
    }

    fn extent_overlay_end(&self, _overlay: Value) -> Option<CharPos0> {
        // Unreachable by construction (see the struct doc): an overlay-sourced
        // `display` refuses the route before the scan runs. `None` is the
        // conservative answer if that ever stops holding — the constructor
        // falls back to the property run's own end, which cannot over-cover.
        debug_assert!(false, "the routed scan never resolves an overlay source");
        None
    }

    fn extent_display_prop_at(&self, at: CharPos0) -> Option<Value> {
        self.buffer.layout_text_prop_at_emacs_byte_pos(
            self.buffer.layout_char_pos_to_emacs_byte_pos(at),
            self.display_prop,
        )
    }

    fn extent_next_property_change(&self, at: CharPos0) -> CharPos0 {
        let byte = self.buffer.layout_char_pos_to_emacs_byte_pos(at);
        self.buffer
            .layout_next_single_text_prop_change_after_emacs_byte_pos_bounded(
                byte,
                self.display_prop,
                self.scan_limit,
            )
            .map(|change| change.get())
            .filter(|&change| change > byte.get())
            .map(|change| {
                self.buffer
                    .layout_emacs_byte_pos_to_char_pos(EmacsBytePos::new(change))
            })
            // No further `display` change within `scan_limit` means the
            // property holds to the line end (and possibly past it). Reporting
            // `line_end` lets the caller's line-end test check whether the
            // newline itself is covered.
            .unwrap_or(self.line_end)
    }
}

pub(super) fn routed_row_replacement_scan<B: LayoutBufferView>(
    buffer: &B,
    row_charpos: i64,
    start_byte: usize,
    line_end_byte: usize,
) -> Result<RoutedRowDisplayScan, RouteRefusal> {
    use crate::display_property::{
        DisplayPropertyObject, DisplayReplacementProperty, classify_display_property_at,
    };

    let display_prop = Value::symbol(crate::fixed_symbols::DISPLAY);
    let char_property_alias_alist =
        buffer.layout_buffer_local_value(crate::neovm_bridge::LayoutVar::CharPropertyAliasAlist);
    if crate::display_source_resolver::char_property_aliases_for(
        char_property_alias_alist,
        display_prop,
    )
    .into_iter()
    .any(|alias| buffer.layout_text_prop_present_anywhere(alias))
    {
        return Err(RouteRefusal::HazardProp);
    }
    if !buffer.layout_text_prop_present_anywhere(display_prop) {
        return Ok(RoutedRowDisplayScan {
            replacements: Vec::new(),
            first_hazard: None,
        });
    }

    let display_prop_at = |byte: usize| {
        buffer.layout_text_prop_at_emacs_byte_pos(EmacsBytePos::new(byte), display_prop)
    };
    let scan_limit = EmacsBytePos::new(line_end_byte.saturating_add(1));
    let next_display_change_after = |byte: usize| {
        buffer
            .layout_next_single_text_prop_change_after_emacs_byte_pos_bounded(
                EmacsBytePos::new(byte),
                display_prop,
                scan_limit,
            )
            .map(|change| change.get())
            .filter(|&change| change > byte)
    };

    let mut line_end_cache = None;
    let mut scan = RoutedRowDisplayScan {
        replacements: Vec::new(),
        first_hazard: None,
    };
    let mut probe_byte = start_byte;
    loop {
        if let Some(value) = display_prop_at(probe_byte) {
            let probe_char =
                buffer.layout_emacs_byte_pos_to_char_pos(EmacsBytePos::new(probe_byte));
            let probe_offset = probe_char
                .get()
                .checked_sub(row_charpos.max(0) as usize)
                .ok_or(RouteRefusal::Boundary)?;
            // The routable class: a plain, property-less, single-line string
            // of unambiguous-width chars, anchored strictly inside the line
            // (a row-start anchor replays into the loop's segment-0
            // checkpoint; a line-end anchor replaces the newline), covering
            // chars strictly before the line end. Everything else records a
            // hazard at its position: non-string display shapes keep the
            // historical HazardProp refusal, unroutable string shapes the
            // Replacement refusal.
            let classification = classify_display_property_at(
                value,
                &buffer.layout_display_when_conditions(),
                DisplayPropertyObject::Buffer,
                buffer.layout_display_target(),
                crate::display_when::DisplayWhenLookup::buffer_at_char_pos(
                    row_charpos.max(0) + probe_offset as i64,
                ),
            );
            let spec = classification.replacement_spec();
            // Parse the routable content shape, independent of anchoring:
            // rung 2 — a plain, property-less string whose chars are all
            // single-line unambiguous-width (a newline emits a row break, a
            // tab expands pen-dependently in the session's full-text-width
            // frame); rung 3 — a plain `(space :width N)` spec.
            let content: Option<(RoutedReplacementContent, usize)> = match classification
                .replacement()
            {
                Some(DisplayReplacementProperty::String) => routed_lisp_string_advance_cols(spec)
                    .and_then(|advance_cols| {
                        spec.as_utf8_str().map(|text| {
                            (
                                RoutedReplacementContent::String { text: text.into() },
                                advance_cols,
                            )
                        })
                    }),
                Some(DisplayReplacementProperty::Stretch(_)) => routed_space_width_cols(spec)
                    .map(|cols| (RoutedReplacementContent::SpaceWidth, cols)),
                _ => None,
            };
            // Hazard reasons keep their historic split: string display
            // values (and recognized space shapes) report Replacement;
            // everything else keeps HazardProp.
            let hazard_reason = if content.is_some()
                || matches!(
                    classification.replacement(),
                    Some(DisplayReplacementProperty::String)
                ) {
                RouteRefusal::Replacement
            } else {
                RouteRefusal::HazardProp
            };
            let candidate =
                content.filter(|_| probe_byte > start_byte && probe_byte < line_end_byte);
            let Some((content, advance_cols)) = candidate else {
                // Any later replacement or hazard on this line sits past
                // `probe_offset`: if routed coverage reaches `probe_offset`,
                // this first hazard already refuses; if coverage stops earlier,
                // later items are never reached.
                scan.first_hazard = Some(RoutedDisplayHazard {
                    offset: probe_offset,
                    reason: hazard_reason,
                });
                break;
            };
            let line_end = *line_end_cache.get_or_insert_with(|| {
                buffer.layout_emacs_byte_pos_to_char_pos(EmacsBytePos::new(line_end_byte))
            });
            // Covered extent: the producer's rule, not a second copy of it.
            // `ReplacementCoveredSpan` owns "how far does one display property
            // reach", and it takes the SOURCE so the overlay-vs-text branch
            // cannot be skipped; here the source is always a text property
            // (see `RoutedScanExtentLookup`), which is GNU's
            // `display_prop_end` — the run over which the value stays the same
            // object.
            let span = ReplacementCoveredSpan::for_property_source(
                CharPropertySource {
                    value,
                    overlay: None,
                },
                probe_char,
                next_display_change_after(probe_byte)
                    .map(|change| {
                        buffer.layout_emacs_byte_pos_to_char_pos(EmacsBytePos::new(change))
                    })
                    .unwrap_or(line_end),
                &RoutedScanExtentLookup {
                    buffer,
                    line_end,
                    scan_limit,
                    display_prop,
                },
            );
            // The one question the shared rule does not answer: routability.
            // The covered range must end strictly BEFORE the line end, since
            // an extent reaching the newline hides it — a line-structure
            // change. Reaching the bound is not itself disqualifying: a range
            // that merely ends there while some other value holds at the line
            // end covers no newline.
            let covers_line_end = span.resume() >= line_end
                && display_prop_at(line_end_byte).is_some_and(|next| next.bits() == value.bits());
            if covers_line_end {
                scan.first_hazard = Some(RoutedDisplayHazard {
                    offset: probe_offset,
                    reason: RouteRefusal::Replacement,
                });
                break;
            }
            scan.replacements.push(RoutedRowReplacement {
                start: probe_offset,
                covered: span,
                value,
                content,
                advance_cols,
            });
            probe_byte = buffer
                .layout_char_pos_to_emacs_byte_pos(span.resume())
                .get();
            if probe_byte > line_end_byte {
                break;
            }
            continue;
        }
        if probe_byte >= line_end_byte {
            break;
        }
        let Some(change) = next_display_change_after(probe_byte) else {
            break;
        };
        if change > line_end_byte {
            break;
        }
        probe_byte = change;
    }
    Ok(scan)
}

/// Text properties that influence acquisition or the line end beyond faces.
/// Any of these present anywhere on the line (or its newline) sends the row
/// to the buffer pipeline. Face-affecting properties (`face`,
/// `font-lock-face`, `fontified` boundaries) are NOT hazards: they only
/// segment the row and are handled by the routed face resolution. Properties
/// are constant between change positions, so probing each segment start (and
/// the newline, when a change lands on it) covers the whole row. `invisible`
/// is not on this list since phase 2d: the plain-elision sub-case is routed
/// and the inexpressible sub-cases (ellipsis, newline-spanning, row-start,
/// overlay-sourced) refuse through [`routed_row_elision_scan`]. `composition` is
/// not on this list since phase 2e: its refusal is grounded in the
/// pipeline's own replacement predicate ([`routed_composition_prop_replaces`]),
/// so an inert (unparseable) prop no longer refuses.
/// `display` is NOT probed here since increment 2i: the dedicated
/// [`routed_row_replacement_scan`] owns every display-prop decision (routable
/// string replacements become plan spans; everything else records a
/// positioned hazard the classifier applies against the routed coverage).
pub(super) const ROUTE_HAZARD_TEXT_PROPS: [WellKnown; 2] =
    [WellKnown::MouseFace, WellKnown::LineHeight];

/// Whether a static `composition` text property at `probe` can replace its
/// covered chars in the pipeline, routed through the same GNU-derived
/// `valid_static_composition_at` gate (`src/intervals.c:2135-2168`,
/// `src/composite.h:227-241`, `src/xdisp.c:6866-6874`) used by every other
/// display consumer. Point (`PT`) is deliberately omitted here so a valid
/// composition always routes to the full buffer pipeline where point-inside
/// decomposition is evaluated.
pub(super) fn routed_composition_prop_replaces<B: LayoutBufferView>(
    buffer: &B,
    probe: EmacsBytePos,
) -> bool {
    let char_pos = buffer.layout_emacs_byte_pos_to_char_pos(probe);
    crate::neovm_bridge::valid_static_composition_at(buffer, char_pos, None, false).is_some()
}

/// Scan the `[row_charpos, newline_charpos)` line for invisible text through
/// the SAME semantics the pipeline's invisible checkpoint consumes
/// (`RustTextPropAccess::check_invisible`: overlay value shadows the text
/// property, values judged against `buffer-invisibility-spec`, adjacent
/// hidden runs collapsed with the ENTRY run's ellipsis flag). Returns the
/// hidden CHAR-offset ranges — the expressible plain-elision class — or
/// `None`, refusing the route, when a hidden run:
/// * shows an ellipsis (the pipeline appends `...` glyphs with their own
///   face/provenance rules, GNU `setup_for_ellipsis`);
/// * starts AT the row start (the visible loop's invisible checkpoint
///   consumes it BEFORE the route attempt; the walk then resumes mid-line —
///   classifying it here keeps direct classification aligned with the
///   production ordering);
/// * covers the newline (hiding the line end joins buffer lines into one
///   display row — a line-structure change; a run ending exactly AT the
///   newline keeps it visible and is fine);
/// * fails to advance (defensive: a skip that does not move would loop).
///
/// The scan walks exactly the checkpoint cadence: probe, jump to the
/// returned `next_visible`, re-probe — the same positions the pipeline's
/// `InvisibleTextScanCheckpoint` re-checks at.
pub(super) fn routed_row_elision_scan<B: LayoutBufferView>(
    buffer: &B,
    row_charpos: i64,
    newline_charpos: i64,
) -> Option<Vec<(usize, usize)>> {
    // Overlay-sourced invisibility cannot reach this scan: any intersecting
    // overlay carrying `invisible` (or `category`) already refused through the
    // overlay allow-list in `line_overlays.finish_for_coverage`. When neither
    // text properties nor `default-text-properties` can supply `invisible`
    // anywhere in the buffer, no character on this row can be elided — skip
    // `check_invisible` and `next_invisible_boundary`'s overlay tree walk.
    let invisible_lookup = crate::neovm_bridge::LayoutCharPropertyLookup::new(
        buffer,
        Value::symbol(WellKnown::Invisible),
    );
    if !invisible_lookup.text_props_may_carry() && invisible_lookup.default_value().is_none() {
        return Some(Vec::new());
    }
    let text_props = crate::neovm_bridge::RustTextPropAccess::new(buffer);
    let mut elided = Vec::new();
    let mut pos = row_charpos;
    // Probe through the newline INCLUSIVE: a hidden run starting at the
    // newline itself covers the line end just as one running into it does.
    while pos <= newline_charpos {
        let (status, next_visible) = text_props.check_invisible(pos);
        if status.hidden() {
            if status.ellipsis()
                || pos == row_charpos
                || pos >= newline_charpos
                || next_visible > newline_charpos
                || next_visible <= pos
            {
                return None;
            }
            elided.push((
                (pos - row_charpos) as usize,
                (next_visible - row_charpos) as usize,
            ));
        }
        if next_visible <= pos {
            break;
        }
        pos = next_visible;
    }
    Some(elided)
}
