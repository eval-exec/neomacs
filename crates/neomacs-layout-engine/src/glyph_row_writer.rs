use crate::bidi::{self, BidiDir, ParagraphDirection};
use neomacs_display_protocol::glyph_matrix::{
    Glyph, GlyphArea, GlyphProvenance, GlyphRow, GlyphType,
};
use neomacs_display_protocol::types::FaceId;

#[cfg(test)]
#[path = "glyph_row_writer/tests/glyph_row_writer_test.rs"]
mod tests;

#[cfg(test)]
#[path = "glyph_row_writer/tests/bidi_identity_differential_test.rs"]
mod bidi_identity_differential_tests;

#[derive(Clone, Copy)]
struct BidiGlyphUnit {
    ch: char,
    start: usize,
    len: usize,
    edges: neomacs_display_protocol::face::BoxVerticalEdges,
}

impl BidiGlyphUnit {
    fn cols(&self) -> std::ops::Range<usize> {
        self.start..self.start + self.len
    }
}

/// Attempt-local proof of the finalizer's existing all-LTR shortcut.
/// This borrows only immutable units from the current row; it retains no
/// buffer, scanner or callback-dependent state and creates no shared cache.
#[derive(Clone, Copy)]
struct LtrBidiUnits<'a> {
    units: &'a [BidiGlyphUnit],
}

/// True when `ch` cannot produce an odd UAX#9 embedding level under an even
/// (`LTR` or `Auto`) paragraph base direction: every character outside
/// `R | AL | AN` and the explicit bidi formatting controls resolves to an even
/// level (0 or 2), so rule L2 reverses nothing and L4 mirrors nothing.
#[inline]
fn is_guaranteed_even_ltr_char(ch: char) -> bool {
    ch < '\u{0590}'
        || !matches!(
            bidi::bidi_class(ch),
            bidi::BidiClass::R
                | bidi::BidiClass::AL
                | bidi::BidiClass::AN
                | bidi::BidiClass::LRE
                | bidi::BidiClass::LRO
                | bidi::BidiClass::RLE
                | bidi::BidiClass::RLO
                | bidi::BidiClass::PDF
                | bidi::BidiClass::LRI
                | bidi::BidiClass::RLI
                | bidi::BidiClass::FSI
                | bidi::BidiClass::PDI
        )
}

impl<'a> LtrBidiUnits<'a> {
    fn certify(units: &'a [BidiGlyphUnit]) -> Option<Self> {
        units
            .iter()
            .all(|unit| unit.ch < '\u{0590}')
            .then_some(Self { units })
    }

    fn remap_cursor(self, cursor: Option<u16>) -> Option<u16> {
        cursor.and_then(|col| {
            self.units
                .iter()
                .find(|unit| unit.cols().contains(&(col as usize)))
                .map(|unit| unit.start as u16)
        })
    }

    fn finish(self, row: &mut GlyphRow, phys_cursor_col: Option<u16>) -> Option<u16> {
        // Preserve the old zero-level writes, including padding belonging to
        // a unit. Excluded media/orphan padding remain untouched as before.
        for unit in self.units {
            for glyph in &mut row.glyphs[GlyphArea::Text.index()][unit.cols()] {
                glyph.bidi_level = 0;
            }
        }
        row.reversed_p = false;
        if let Some(col) = self.remap_cursor(row.cursor_col) {
            row.cursor_col = Some(col);
        }
        let remapped_phys_cursor = self.remap_cursor(phys_cursor_col);
        // Identity order still requires physical box-terminal restamping when
        // any unit carries box edges.
        if self
            .units
            .iter()
            .any(|unit| unit.edges != neomacs_display_protocol::face::BoxVerticalEdges::Unboxed)
        {
            restamp_visual_box_runs(row, self);
        }
        remapped_phys_cursor
    }
}

/// Private statically dispatched traversal of the same current-row units.
/// The single box-topology algorithm is instantiated for certified identity
/// and resolved order; no enum or dynamic dispatch is tested per glyph.
trait BidiVisualTraversal {
    fn units(&self) -> &[BidiGlyphUnit];
    fn len(&self) -> usize;
    fn logical_index(&self, visual_index: usize) -> usize;
    fn level(&self, logical_index: usize) -> u8;
    fn target_start(&self, logical_index: usize, next_col: usize) -> Option<usize>;
}

impl BidiVisualTraversal for LtrBidiUnits<'_> {
    #[inline]
    fn units(&self) -> &[BidiGlyphUnit] {
        self.units
    }
    #[inline]
    fn len(&self) -> usize {
        self.units.len()
    }
    #[inline]
    fn logical_index(&self, visual_index: usize) -> usize {
        visual_index
    }
    #[inline]
    fn level(&self, _logical_index: usize) -> u8 {
        0
    }
    #[inline]
    fn target_start(&self, logical_index: usize, _next_col: usize) -> Option<usize> {
        Some(self.units[logical_index].start)
    }
}

struct ResolvedBidiTraversal<'a> {
    units: &'a [BidiGlyphUnit],
    levels: &'a [u8],
    order: &'a [usize],
    available_cols: Vec<usize>,
}

impl<'a> ResolvedBidiTraversal<'a> {
    fn new(units: &'a [BidiGlyphUnit], levels: &'a [u8], order: &'a [usize]) -> Self {
        Self {
            units,
            levels,
            order,
            available_cols: units.iter().flat_map(BidiGlyphUnit::cols).collect(),
        }
    }
}

impl BidiVisualTraversal for ResolvedBidiTraversal<'_> {
    #[inline]
    fn units(&self) -> &[BidiGlyphUnit] {
        self.units
    }
    #[inline]
    fn len(&self) -> usize {
        self.order.len()
    }
    #[inline]
    fn logical_index(&self, visual_index: usize) -> usize {
        self.order[visual_index]
    }
    #[inline]
    fn level(&self, logical_index: usize) -> u8 {
        self.levels[logical_index]
    }
    #[inline]
    fn target_start(&self, _logical_index: usize, next_col: usize) -> Option<usize> {
        self.available_cols.get(next_col).copied()
    }
}

/// Recompute physical terminals from visual adjacency after UAX#9 reordering.
/// Swapping each odd glyph independently is insufficient: reordering can put
/// boxed glyphs from different logical runs next to one another, or separate
/// logical neighbors. GNU decides the physical terminals from visual
/// boxed/unboxed adjacency while preserving independently open viewport/row
/// boundaries. The explicit membership bit makes `Neither` unambiguous.
fn restamp_visual_box_runs(row: &mut GlyphRow, visual_order: impl BidiVisualTraversal) {
    let units = visual_order.units();
    let mut next_col = 0usize;
    let text = &mut row.glyphs[GlyphArea::Text.index()];
    for visual_index in 0..visual_order.len() {
        let logical_index = visual_order.logical_index(visual_index);
        let unit_len = units[logical_index].len;
        let Some(target_start) = visual_order.target_start(logical_index, next_col) else {
            return;
        };
        let membership = units[logical_index].edges.membership();
        for glyph in &mut text[target_start..target_start + units[logical_index].len] {
            glyph.box_vertical_edges = neomacs_display_protocol::face::BoxVerticalEdges::Neither
                .with_membership(membership);
        }

        if !membership.is_boxed() {
            next_col = next_col.saturating_add(unit_len);
            continue;
        }
        let source_edges = units[logical_index].edges;
        let physical_edges = if visual_order.level(logical_index) & 1 == 1 {
            source_edges.reversed()
        } else {
            source_edges
        };
        let previous_boxed = visual_index.checked_sub(1).is_some_and(|index| {
            units[visual_order.logical_index(index)]
                .edges
                .membership()
                .is_boxed()
        });
        let next_boxed = (visual_index + 1 < visual_order.len())
            .then(|| visual_order.logical_index(visual_index + 1))
            .is_some_and(|index| units[index].edges.membership().is_boxed());
        let owns_left = if visual_index == 0 {
            physical_edges.owns_left()
        } else {
            !previous_boxed
        };
        let owns_right = if visual_index + 1 == visual_order.len() {
            physical_edges.owns_right()
        } else {
            !next_boxed
        };
        if let Some(glyph) = text[target_start..target_start + units[logical_index].len]
            .iter_mut()
            .find(|glyph| !glyph.padding)
        {
            glyph.box_vertical_edges =
                neomacs_display_protocol::face::BoxVerticalEdges::from_ownership(
                    owns_left, owns_right,
                );
        }
        next_col = next_col.saturating_add(unit_len);
    }
}

fn bidi_char_for_glyph(glyph: &Glyph) -> Option<char> {
    if glyph.padding {
        return None;
    }

    match &glyph.glyph_type {
        GlyphType::Char { ch } | GlyphType::Glyphless { ch, .. } => Some(*ch),
        GlyphType::Composite { text } | GlyphType::AutomaticComposite { text, .. } => {
            text.chars().next()
        }
        GlyphType::Stretch { .. } => Some(' '),
        GlyphType::Image { .. }
        | GlyphType::Video { .. }
        | GlyphType::Xwidget { .. }
        | GlyphType::Surface { .. } => None,
    }
}

fn apply_bidi_mirroring(glyph: &mut Glyph, level: u8) {
    if level & 1 == 0 {
        return;
    }

    match &mut glyph.glyph_type {
        GlyphType::Char { ch } | GlyphType::Glyphless { ch, .. } => {
            if let Some(mirrored) = bidi::bidi_mirror(*ch) {
                *ch = mirrored;
            }
        }
        GlyphType::Composite { .. }
        | GlyphType::AutomaticComposite { .. }
        | GlyphType::Stretch { .. }
        | GlyphType::Image { .. }
        | GlyphType::Video { .. }
        | GlyphType::Xwidget { .. }
        | GlyphType::Surface { .. } => {}
    }
}

#[cfg(test)]
pub(crate) static BIDI_UNIT_VEC_ALLOCS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

fn collect_bidi_units(text: &[Glyph]) -> Vec<BidiGlyphUnit> {
    #[cfg(test)]
    BIDI_UNIT_VEC_ALLOCS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut units = Vec::with_capacity(text.len());
    let mut idx = 0;
    while idx < text.len() {
        let glyph = &text[idx];
        let Some(ch) = bidi_char_for_glyph(glyph) else {
            idx += 1;
            continue;
        };
        let start = idx;
        let edges = glyph.box_vertical_edges;
        idx += 1;
        // A base and its trailing padding remain one contiguous unit.
        while idx < text.len() && text[idx].padding {
            idx += 1;
        }
        units.push(BidiGlyphUnit {
            ch,
            start,
            len: idx - start,
            edges,
        });
    }
    units
}

fn rewrite_units_into_row(
    row: &mut GlyphRow,
    units: &[BidiGlyphUnit],
    levels: &[u8],
    visual_order: &[usize],
    cursor_logical_idx: Option<usize>,
    phys_cursor_logical_idx: Option<usize>,
) -> Option<u16> {
    let available_cols: Vec<usize> = units.iter().flat_map(BidiGlyphUnit::cols).collect();
    let text = &mut row.glyphs[GlyphArea::Text.index()];
    // Map each source slot to its destination. Excluded media/orphan padding
    // remain fixed. Validate every destination before changing any glyph.
    let mut destinations: Vec<usize> = (0..text.len()).collect();
    let mut next_col = 0usize;
    let mut visual_cursor_col = None;
    let mut remapped_phys_cursor_col = None;
    for &logical_idx in visual_order {
        let unit = &units[logical_idx];
        let target_cols = available_cols.get(next_col..next_col + unit.len)?;
        if !target_cols.windows(2).all(|w| w[1] == w[0] + 1) {
            return None;
        }
        let target_start = target_cols[0];
        for (offset, source) in unit.cols().enumerate() {
            destinations[source] = target_start + offset;
        }
        if cursor_logical_idx == Some(logical_idx) {
            visual_cursor_col = Some(target_start as u16);
        }
        if phys_cursor_logical_idx == Some(logical_idx) {
            remapped_phys_cursor_col = Some(target_start as u16);
        }
        next_col += unit.len;
    }
    for (unit, &level) in units.iter().zip(levels) {
        for glyph in &mut text[unit.cols()] {
            glyph.bidi_level = level;
        }
        apply_bidi_mirroring(&mut text[unit.start], level);
    }
    // Cycle swaps move owned payloads and sidecar tokens; no Glyph or string
    // is cloned, and the row keeps its existing allocation.
    for index in 0..destinations.len() {
        while destinations[index] != index {
            let target = destinations[index];
            text.swap(index, target);
            destinations.swap(index, target);
        }
    }
    if let Some(col) = visual_cursor_col {
        row.cursor_col = Some(col);
    }
    remapped_phys_cursor_col
}

/// Attach a cluster-extender char (combining mark / ZWJ / variation
/// selector) to the last non-padding glyph in `area`, upgrading a
/// `Char` glyph into `Composite` or appending to an existing
/// `Composite`. Returns true when the extender was merged; false when
/// there is no preceding base glyph (caller should fall back to
/// emitting a standalone glyph).
fn merge_extender_into_last_glyph(area: &mut [Glyph], ch: char) -> bool {
    // Walk back past padding cells (the right half of a preceding wide
    // char); the combining mark attaches to the wide base, not the
    // padding slot.
    for glyph in area.iter_mut().rev() {
        if glyph.padding {
            continue;
        }
        match &mut glyph.glyph_type {
            GlyphType::Char { ch: base } => {
                let mut s = String::with_capacity(base.len_utf8() + ch.len_utf8());
                s.push(*base);
                s.push(ch);
                glyph.glyph_type = GlyphType::Composite {
                    text: s.into_boxed_str(),
                };
                return true;
            }
            GlyphType::Composite { text } => {
                let mut s = String::with_capacity(text.len() + ch.len_utf8());
                s.push_str(text);
                s.push(ch);
                glyph.glyph_type = GlyphType::Composite {
                    text: s.into_boxed_str(),
                };
                return true;
            }
            GlyphType::AutomaticComposite { .. }
            | GlyphType::Glyphless { .. }
            | GlyphType::Stretch { .. }
            | GlyphType::Image { .. }
            | GlyphType::Video { .. }
            | GlyphType::Xwidget { .. }
            | GlyphType::Surface { .. } => {
                return false;
            }
        }
    }
    false
}

/// Append `ch` to a glyph's character/cluster text (Char -> Composite,
/// Composite grows). Used to extend the per-cell grapheme of a complex run's
/// member.
fn extend_glyph_grapheme(glyph: &mut Glyph, ch: char) {
    match &mut glyph.glyph_type {
        GlyphType::Char { ch: base } => {
            let mut s = String::with_capacity(base.len_utf8() + ch.len_utf8());
            s.push(*base);
            s.push(ch);
            glyph.glyph_type = GlyphType::Composite {
                text: s.into_boxed_str(),
            };
        }
        GlyphType::Composite { text } => {
            let mut s = String::with_capacity(text.len() + ch.len_utf8());
            s.push_str(text);
            s.push(ch);
            glyph.glyph_type = GlyphType::Composite {
                text: s.into_boxed_str(),
            };
        }
        _ => {}
    }
}

/// Whether `glyph` is a complex-run member's padding cell carrying its own
/// per-cell grapheme (a non-blank Char or a Composite), as opposed to a
/// blank wide-char padding slot. Such cells let the TTY decompose the run.
///
/// These cells must contribute 0 columns and 0 pixels to the rendered metric:
/// the run's base `Composite` already carries the whole run's width (GNU's
/// `cmp->width`, set once in `produce_composite_glyph`, src/term.c). See
/// `DisplayRowWriteMetrics::from_glyphs`.
pub(crate) fn is_run_member_padding(glyph: &Glyph) -> bool {
    glyph.padding
        && match &glyph.glyph_type {
            GlyphType::Char { ch } => *ch != ' ',
            GlyphType::Composite { .. } | GlyphType::AutomaticComposite { .. } => true,
            _ => false,
        }
}

fn mark_displays_text_if_text_area(row: &mut GlyphRow, area_index: usize) {
    if area_index == GlyphArea::Text.index() {
        row.displays_text = true;
    }
}

#[cfg(test)]
pub(crate) fn push_char_to_row(
    row: &mut GlyphRow,
    ch: char,
    face_id: FaceId,
    charpos: usize,
    pixel_width: f32,
) {
    push_char_to_area(
        row,
        GlyphArea::Text.index(),
        ch,
        face_id,
        GlyphProvenance::buffer(charpos),
        pixel_width,
    );
}

pub(crate) fn push_char_to_area(
    row: &mut GlyphRow,
    area_index: usize,
    ch: char,
    face_id: FaceId,
    provenance: GlyphProvenance,
    pixel_width: f32,
) {
    let area = &mut row.glyphs[area_index];
    if crate::unicode::is_cluster_extender(ch) && merge_extender_into_last_glyph(area, ch) {
        return;
    }
    area.push(Glyph::char_with_provenance(ch, face_id, provenance).with_pixel_width(pixel_width));
    mark_displays_text_if_text_area(row, area_index);
}

/// Append a character whose source semantics explicitly forbid Unicode
/// clustering.  In particular, a zero-width buffer character outside a
/// Lisp-selected automatic composition remains an independent glyph: GNU's
/// graphical redisplay may draw its ink at the current pen, while terminal
/// redisplay omits it without consuming a cell.
pub(crate) fn push_standalone_zero_width_char_to_area(
    row: &mut GlyphRow,
    area_index: usize,
    ch: char,
    face_id: FaceId,
    provenance: GlyphProvenance,
) {
    row.glyphs[area_index].push(Glyph::char_with_provenance(ch, face_id, provenance));
    mark_displays_text_if_text_area(row, area_index);
}

#[cfg(test)]
pub(crate) fn push_wide_char_to_row(
    row: &mut GlyphRow,
    ch: char,
    face_id: FaceId,
    charpos: usize,
    pixel_width: f32,
) {
    push_wide_char_to_area(
        row,
        GlyphArea::Text.index(),
        ch,
        face_id,
        GlyphProvenance::buffer(charpos),
        pixel_width,
    );
}

pub(crate) fn push_wide_char_to_area(
    row: &mut GlyphRow,
    area_index: usize,
    ch: char,
    face_id: FaceId,
    provenance: GlyphProvenance,
    pixel_width: f32,
) {
    let area = &mut row.glyphs[area_index];
    if crate::unicode::is_cluster_extender(ch) && merge_extender_into_last_glyph(area, ch) {
        return;
    }
    let mut glyph = Glyph::char_with_provenance(ch, face_id, provenance);
    glyph.wide = true;
    glyph.pixel_width = if pixel_width.is_finite() && pixel_width > 0.0 {
        pixel_width
    } else {
        0.0
    };
    area.push(glyph);
    area.push(Glyph::padding_with_provenance(face_id, provenance));
    mark_displays_text_if_text_area(row, area_index);
}

/// Append a grapheme-cluster continuation character — a ZWJ-joined emoji, the
/// second regional indicator of a flag, a combining mark, a variation selector,
/// etc. — to the last emitted text glyph, upgrading it to a `Composite` so the
/// renderer shapes the whole cluster as one unit. Falls back to a standalone
/// glyph when there is no mergeable base.
#[cfg(test)]
pub(crate) fn push_cluster_continuation_to_row(
    row: &mut GlyphRow,
    ch: char,
    face_id: FaceId,
    charpos: usize,
) {
    push_cluster_continuation_to_area(
        row,
        GlyphArea::Text.index(),
        ch,
        face_id,
        GlyphProvenance::buffer(charpos),
    );
}

pub(crate) fn push_cluster_continuation_to_area(
    row: &mut GlyphRow,
    area_index: usize,
    ch: char,
    face_id: FaceId,
    provenance: GlyphProvenance,
) {
    let area = &mut row.glyphs[area_index];
    if let Some(last) = area.last_mut()
        && is_run_member_padding(last)
    {
        extend_glyph_grapheme(last, ch);
    }
    if merge_extender_into_last_glyph(area, ch) {
        return;
    }
    area.push(Glyph::char_with_provenance(ch, face_id, provenance));
    mark_displays_text_if_text_area(row, area_index);
}

/// Grow a contextual-shaping run by appending `ch` to the last text glyph's
/// composed cluster and pushing a padding cell carrying `ch`'s own buffer
/// position.
#[cfg(test)]
pub(crate) fn push_run_member_to_row(
    row: &mut GlyphRow,
    ch: char,
    face_id: FaceId,
    charpos: usize,
    pixel_width: f32,
) {
    push_run_member_to_area(
        row,
        GlyphArea::Text.index(),
        ch,
        face_id,
        GlyphProvenance::buffer(charpos),
        pixel_width,
    );
}

pub(crate) fn push_run_member_to_area(
    row: &mut GlyphRow,
    area_index: usize,
    ch: char,
    face_id: FaceId,
    provenance: GlyphProvenance,
    pixel_width: f32,
) {
    let area = &mut row.glyphs[area_index];
    if merge_extender_into_last_glyph(area, ch) {
        let member_width = if pixel_width.is_finite() && pixel_width > 0.0 {
            pixel_width
        } else {
            0.0
        };
        if let Some(base) = area.iter_mut().rev().find(|g| !g.padding) {
            base.pixel_width += member_width;
        }
        let mut pad = Glyph::padding_with_provenance(face_id, provenance);
        pad.glyph_type = GlyphType::Char { ch };
        pad.pixel_width = member_width;
        area.push(pad);
        return;
    }
    area.push(Glyph::char_with_provenance(ch, face_id, provenance).with_pixel_width(pixel_width));
    mark_displays_text_if_text_area(row, area_index);
}

#[cfg(test)]
pub(crate) fn push_stretch_to_row(
    row: &mut GlyphRow,
    width_cols: u16,
    face_id: FaceId,
    pixel_width: f32,
    pixel_height: f32,
    pixel_ascent: f32,
    charpos: usize,
) {
    push_stretch_to_area(
        row,
        GlyphArea::Text.index(),
        width_cols,
        face_id,
        pixel_width,
        pixel_height,
        pixel_ascent,
        GlyphProvenance::buffer(charpos),
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn push_stretch_to_area(
    row: &mut GlyphRow,
    area_index: usize,
    width_cols: u16,
    face_id: FaceId,
    pixel_width: f32,
    pixel_height: f32,
    pixel_ascent: f32,
    provenance: GlyphProvenance,
) {
    let glyph = Glyph::stretch_with_provenance(width_cols, face_id, provenance)
        .with_pixel_geometry(pixel_width, pixel_height, pixel_ascent);
    row.glyphs[area_index].push(glyph);
    mark_displays_text_if_text_area(row, area_index);
}

/// Normalize a standalone row built outside the window-matrix walker.
///
/// This keeps the non-reorder bookkeeping (currently `displays_text`) that a
/// freshly built logical-order row needs. Bidi reordering is deliberately NOT
/// done here: it happens exactly once, at row install, via `reorder_row_bidi`
/// (see `display_row_finalizer`). GNU likewise commits a row in visual order a
/// single time when the row is appended to the matrix (src/xdisp.c).
pub(crate) fn normalize_external_row(row: &mut GlyphRow) {
    row.displays_text = !row.glyphs[GlyphArea::Text.index()].is_empty();
}

/// True once a row has already been reordered into visual order. Used only by a
/// debug assertion guarding against a second reorder; reordering is no longer
/// idempotent-by-early-return — every row reorders exactly once at install.
/// (Reachability of the install reorder is enforced at the lifecycle level via
/// `OutputWindowRowGrid::finalized_rows`.)
fn has_bidi_finalization(row: &GlyphRow) -> bool {
    row.reversed_p
        || row.glyphs[GlyphArea::Text.index()]
            .iter()
            .any(|glyph| glyph.bidi_level != 0)
}

#[cfg(test)]
pub(crate) fn reorder_row_bidi(row: &mut GlyphRow, phys_cursor_col: Option<u16>) -> Option<u16> {
    reorder_row_bidi_with_direction(row, phys_cursor_col, ParagraphDirection::Auto)
}

/// A resolved paragraph decision, independent of whether visual reordering ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResolvedRowParagraphDirection {
    Off,
    LeftToRight,
    RightToLeft,
}

impl ResolvedRowParagraphDirection {
    pub(crate) fn is_reversed(self) -> bool {
        self == Self::RightToLeft
    }

    pub(crate) fn paragraph_direction(self) -> ParagraphDirection {
        match self {
            Self::Off => ParagraphDirection::Off,
            Self::LeftToRight => ParagraphDirection::LeftToRight,
            Self::RightToLeft => ParagraphDirection::RightToLeft,
        }
    }
}

fn resolve_paragraph_direction_from_chars(
    chars: &str,
    configured: ParagraphDirection,
) -> ResolvedRowParagraphDirection {
    match configured {
        ParagraphDirection::Off => ResolvedRowParagraphDirection::Off,
        ParagraphDirection::LeftToRight => ResolvedRowParagraphDirection::LeftToRight,
        ParagraphDirection::RightToLeft => ResolvedRowParagraphDirection::RightToLeft,
        ParagraphDirection::Auto => {
            if bidi::paragraph_base_level(chars, BidiDir::Auto) & 1 == 1 {
                ResolvedRowParagraphDirection::RightToLeft
            } else {
                ResolvedRowParagraphDirection::LeftToRight
            }
        }
    }
}

/// Freeze Auto's decision before neutral row decorations replace source glyphs.
/// This inspects existing glyph representatives; it does not reorder the row.
pub(crate) fn resolve_row_paragraph_direction(
    row: &GlyphRow,
    configured: ParagraphDirection,
) -> ResolvedRowParagraphDirection {
    if configured != ParagraphDirection::Auto {
        return resolve_paragraph_direction_from_chars("", configured);
    }
    let text = &row.glyphs[GlyphArea::Text.index()];
    if bidi::paragraph_base_level_chars(text.iter().filter_map(bidi_char_for_glyph), BidiDir::Auto)
        & 1
        == 1
    {
        ResolvedRowParagraphDirection::RightToLeft
    } else {
        ResolvedRowParagraphDirection::LeftToRight
    }
}

fn remap_cursor_for_unboxed_ltr_row(text: &[Glyph], cursor: Option<u16>) -> Option<u16> {
    let col = cursor? as usize;
    if col >= text.len() {
        return None;
    }
    let mut base = col;
    while base > 0 && text[base].padding {
        base -= 1;
    }
    if text[base].padding || bidi_char_for_glyph(&text[base]).is_none() {
        return None;
    }
    Some(base as u16)
}

/// Rewrite the row into visual order under the buffer's requested paragraph
/// direction (GNU `it->paragraph_embedding`, `src/xdisp.c:3600-3611`).
pub(crate) fn reorder_row_bidi_with_direction(
    row: &mut GlyphRow,
    phys_cursor_col: Option<u16>,
    paragraph_direction: ParagraphDirection,
) -> Option<u16> {
    debug_assert!(
        !has_bidi_finalization(row),
        "reorder_row_bidi ran twice on the same row: rows must reorder exactly \
         once at install (reversed_p={}, has bidi levels)",
        row.reversed_p,
    );

    let text = &row.glyphs[GlyphArea::Text.index()];
    if text.is_empty() {
        // An empty line belongs to a paragraph too: its cursor and its fill
        // stand at that paragraph's edge.
        row.reversed_p = paragraph_direction == ParagraphDirection::RightToLeft;
        return None;
    }

    // Zero-allocation fast path for unboxed LTR rows (including wide CJK/emoji
    // characters with trailing padding cells, and excluding non-char media
    // glyphs or orphan leading padding). When `paragraph_direction` is Off or
    // every representative char is guaranteed even-LTR (no R/AL/AN or explicit
    // bidi controls), visual order is identity, every level is 0, and no box
    // restamping is required.
    let mut has_unit = false;
    let mut all_unboxed_ltr = paragraph_direction != ParagraphDirection::RightToLeft;
    if all_unboxed_ltr {
        for glyph in text {
            if glyph.padding {
                if !has_unit {
                    all_unboxed_ltr = false;
                    break;
                }
                continue;
            }
            let Some(ch) = bidi_char_for_glyph(glyph) else {
                all_unboxed_ltr = false;
                break;
            };
            if glyph.box_vertical_edges != neomacs_display_protocol::face::BoxVerticalEdges::Unboxed
                || (paragraph_direction != ParagraphDirection::Off
                    && !is_guaranteed_even_ltr_char(ch))
            {
                all_unboxed_ltr = false;
                break;
            }
            has_unit = true;
        }
    }
    if all_unboxed_ltr && has_unit {
        let text_mut = &mut row.glyphs[GlyphArea::Text.index()];
        for glyph in text_mut.iter_mut() {
            glyph.bidi_level = 0;
        }
        row.reversed_p = false;
        if let Some(col) = remap_cursor_for_unboxed_ltr_row(text_mut, row.cursor_col) {
            row.cursor_col = Some(col);
        }
        return remap_cursor_for_unboxed_ltr_row(text_mut, phys_cursor_col);
    }

    let units = collect_bidi_units(text);
    if units.is_empty() {
        // Only spaces and images: nothing to reorder, but the row still has the
        // direction of its paragraph.
        row.reversed_p = paragraph_direction == ParagraphDirection::RightToLeft;
        return None;
    }

    // GNU with `bidi-display-reordering` nil never runs the bidi iterator:
    // text keeps its logical order and every glyph is level 0, whatever the
    // buffer text contains (`src/xdisp.c:20330-20345`).
    let Some(base_dir) = paragraph_direction.base_dir() else {
        return LtrBidiUnits { units: &units }.finish(row, phys_cursor_col);
    };

    // Fast path: when every representative char is below U+0590 (the first RTL
    // block) the row has no R/AL/AN and no explicit bidi controls, so UAX#9
    // resolves all chars to even (LTR) levels with paragraph base 0 — visual
    // order is the identity and the row is not reversed. Skip BOTH resolver
    // passes (resolve_levels + paragraph_base_level), which otherwise run per row
    // on EVERY redisplay even for pure-ASCII/code buffers (the common case, and
    // the rank-1 redisplay-layout cost center). Soundness: I1 bumps European
    // digits to level 2, but 2 is even — every consumer tests `bidi_level & 1`,
    // and an all-even row has no odd run for rule L2 to reverse, so the result is
    // observably identical to a full resolve.
    // The identity shortcut is sound only when the paragraph base level is
    // even: with an explicit `right-to-left` direction GNU pins the base to
    // R2L (`bidi_paragraph_init`), so even an all-LTR row is reversed_p and
    // its L characters resolve at level 2.
    if matches!(base_dir, BidiDir::Auto | BidiDir::LTR)
        && let Some(identity) = LtrBidiUnits::certify(&units)
    {
        return identity.finish(row, phys_cursor_col);
    }
    let chars: Vec<char> = units.iter().map(|unit| unit.ch).collect();
    let (paragraph_level, levels) = bidi::resolve_paragraph_and_levels(&chars, base_dir);
    let reversed_p = (paragraph_level & 1) == 1;
    if levels.len() != units.len() {
        return None;
    }
    row.reversed_p = reversed_p;

    if !reversed_p && levels.iter().all(|&level| level == 0) {
        return LtrBidiUnits { units: &units }.finish(row, phys_cursor_col);
    }

    let cursor_logical_idx = row.cursor_col.and_then(|col| {
        units
            .iter()
            .position(|unit| unit.cols().contains(&(col as usize)))
    });
    let phys_cursor_logical_idx = phys_cursor_col.and_then(|col| {
        units
            .iter()
            .position(|unit| unit.cols().contains(&(col as usize)))
    });

    let visual_order = if levels.iter().all(|&level| level == 0) {
        (0..units.len()).collect()
    } else {
        bidi::reorder_visual(&levels)
    };

    let remapped_cursor = rewrite_units_into_row(
        row,
        &units,
        &levels,
        &visual_order,
        cursor_logical_idx,
        phys_cursor_logical_idx,
    );
    if units
        .iter()
        .any(|unit| unit.edges != neomacs_display_protocol::face::BoxVerticalEdges::Unboxed)
    {
        restamp_visual_box_runs(
            row,
            ResolvedBidiTraversal::new(&units, &levels, &visual_order),
        );
    }
    remapped_cursor
}
