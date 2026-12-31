//! Remove left-hidden output after canonical shaping and metric resolution.
//!
//! GNU moves the same iterator with glyph output disabled, retaining anything
//! whose right edge crosses `first_visible_x` (xdisp.c:10382). The working row
//! here retains those primitives until shaping is complete. Source traversal,
//! point projection, truncation markers, and line-number placement are owned
//! by the caller, which applies this crop before finalizing or caching a row.

use neomacs_display_protocol::glyph_matrix::{
    Glyph, GlyphArea, GlyphProvenance, GlyphRow, GlyphType, HiddenLineEnd,
};
use std::ops::Range;

/// An admitted logical advance that produced no TEXT primitive. Boundaries
/// address the working row, including any protected line-number prefix.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayRowGlyphlessAdvance {
    pub(crate) before_text_glyph: usize,
    pub(crate) width_px: f32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct GraphicalHscrollRowClip {
    scroll_px: f32,
    protected_text_glyphs: usize,
    char_width: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GraphicalHscrollCrop {
    pub(crate) fully_hidden_text_range: Range<usize>,
    pub(crate) removed_advance_px: f32,
    pub(crate) first_retained_hidden_px: f32,
    /// Set when no text of the line stays visible.
    pub(crate) hidden_line_end: Option<HiddenLineEnd>,
}

impl GraphicalHscrollRowClip {
    /// `scroll_px` is nonnegative and `char_width` is a realized positive
    /// advance. Protected glyphs precede source content, such as line numbers.
    pub(crate) fn new(scroll_px: f32, protected_text_glyphs: usize, char_width: f32) -> Self {
        Self {
            scroll_px,
            protected_text_glyphs,
            char_width,
        }
    }

    pub(crate) fn plan(
        self,
        row: &GlyphRow,
        glyphless_advances: &[DisplayRowGlyphlessAdvance],
    ) -> GraphicalHscrollCrop {
        let text = &row.glyphs[GlyphArea::Text.index()];
        let start = self.protected_text_glyphs.min(text.len());
        // What redisplay puts after the line's end is no text of the line.
        let text_end = start
            + text[start..]
                .iter()
                .take_while(|glyph| !follows_line_end(glyph))
                .count();
        let mut end = start;
        let mut advance = 0.0;
        let mut last_advance = 0.0;
        let mut gaps = glyphless_advances
            .iter()
            .filter(|gap| gap.before_text_glyph >= start)
            .peekable();
        for (index, glyph) in text[..text_end].iter().enumerate().skip(start) {
            while let Some(gap) = gaps.next_if(|gap| gap.before_text_glyph <= index) {
                advance += gap.width_px;
            }
            // A padding cell belongs to the preceding primitive and consumes
            // no additional graphical advance. Keep or remove the pair alike.
            if glyph.padding {
                end = index + 1;
                continue;
            }
            let glyph_advance = glyph.materialized_pixel_advance(self.char_width);
            let next = advance + glyph_advance;
            if next > self.scroll_px {
                break;
            }
            advance = next;
            last_advance = glyph_advance;
            end = index + 1;
        }
        if end == text_end {
            for gap in gaps.filter(|gap| gap.before_text_glyph <= text_end) {
                advance += gap.width_px;
            }
        }
        GraphicalHscrollCrop {
            fully_hidden_text_range: start..end,
            removed_advance_px: advance,
            first_retained_hidden_px: if end < text_end {
                (self.scroll_px - advance).max(0.0)
            } else {
                0.0
            },
            hidden_line_end: (end == text_end).then(|| HiddenLineEnd {
                gap_px: (self.scroll_px - advance).max(0.0),
                last_advance_px: last_advance,
            }),
        }
    }

    /// Apply once to the working row, before bidi/pointer/hash finalization.
    /// Dependency-table tokens remain valid because their tables are retained.
    pub(crate) fn apply(
        self,
        row: &mut GlyphRow,
        glyphless_advances: &[DisplayRowGlyphlessAdvance],
    ) -> GraphicalHscrollCrop {
        let crop = self.plan(row, glyphless_advances);
        if self.scroll_px == 0.0 {
            return crop;
        }
        let text = &mut row.glyphs[GlyphArea::Text.index()];
        text.drain(crop.fully_hidden_text_range.clone());
        if let Some(line_end) = crop.hidden_line_end {
            // GNU takes the end of such a line for the first visible column
            // (src/xdisp.c:25923-25935), so its fill starts there.
            self.trim_fill(text, line_end.gap_px);
        }
        if self.protected_text_glyphs == 0 {
            // A logical advance with no primitive does not paint a blank gap.
            // GNU only offsets a retained glyph that intersects the boundary.
            row.pixel_x = -crop.first_retained_hidden_px;
            // A row whose first glyph came after a jump over hidden text was
            // started at that glyph's column.
            row.start_col = 0;
        }
        // The caller finalizes this working row after cropping; preserve
        // physical metrics and source bounds, and recompute its content hash.
        row.hash = 0;
        crop
    }

    /// Take `hidden_px` off the start of what follows the line's end.
    fn trim_fill(self, text: &mut Vec<Glyph>, mut hidden_px: f32) {
        let start = self.protected_text_glyphs;
        while hidden_px > 0.0 {
            let Some(first) = text.get_mut(start) else {
                return;
            };
            let advance = first.materialized_pixel_advance(self.char_width);
            if advance > hidden_px
                && let GlyphType::Stretch { width_cols } = &mut first.glyph_type
            {
                let hidden_cols = (hidden_px / self.char_width).round() as u16;
                *width_cols = width_cols.saturating_sub(hidden_cols).max(1);
                first.pixel_width = advance - hidden_px;
                return;
            }
            hidden_px -= advance;
            text.remove(start);
        }
    }
}

/// Whether redisplay put `glyph` after the end of the line: the cell of the
/// newline and the fill of an extended face.
fn follows_line_end(glyph: &Glyph) -> bool {
    matches!(
        glyph.provenance,
        GlyphProvenance::LineEnd | GlyphProvenance::EmptyLineNewline { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
    use neomacs_display_protocol::glyph_matrix::{
        Glyph, GlyphStringId, GlyphStringSource, GlyphType,
    };
    use neomacs_display_protocol::image::{
        ImageGlyphPresentation, ImageMargins, ImageOpaqueBackground, ImageSourceRect,
    };
    use neomacs_display_protocol::types::FaceId;

    fn row_with_advances(advances: &[f32]) -> GlyphRow {
        let mut row = GlyphRow::new(GlyphRowRole::Text);
        for (position, width) in advances.iter().enumerate() {
            row.glyphs[GlyphArea::Text.index()]
                .push(Glyph::char('x', FaceId::new(0), position).with_pixel_width(*width));
        }
        row
    }

    #[test]
    fn retains_the_intersecting_primitive_and_removes_exact_boundary_predecessors() {
        for (width, scroll, expected_hidden) in [
            (8.0, 8.0, 0.0),
            (14.0, 8.0, 8.0),
            (20.0, 8.0, 8.0),
            (25.0, 8.0, 8.0),
        ] {
            let mut row = row_with_advances(&[width, 8.0]);
            let crop = GraphicalHscrollRowClip::new(scroll, 0, 8.0).apply(&mut row, &[]);
            let removed = usize::from(width == scroll);
            assert_eq!(crop.fully_hidden_text_range, 0..removed);
            assert_eq!(crop.first_retained_hidden_px, expected_hidden);
            assert_eq!(row.glyphs[GlyphArea::Text.index()].len(), 2 - removed);
            assert_eq!(row.pixel_x, -expected_hidden);
        }
    }

    #[test]
    fn protected_prefix_is_neither_consumed_nor_shifted() {
        let mut row = row_with_advances(&[16.0, 8.0, 14.0, 8.0]);
        row.pixel_x = 3.0;
        let protected = row.glyphs[GlyphArea::Text.index()][0].clone();
        let crop = GraphicalHscrollRowClip::new(16.0, 1, 8.0).apply(&mut row, &[]);
        assert_eq!(crop.fully_hidden_text_range, 1..2);
        assert_eq!(crop.removed_advance_px, 8.0);
        assert_eq!(crop.first_retained_hidden_px, 8.0);
        assert_eq!(row.glyphs[GlyphArea::Text.index()][0], protected);
        assert_eq!(row.glyphs[GlyphArea::Text.index()][1].pixel_width, 14.0);
        assert_eq!(row.pixel_x, 3.0);
    }

    #[test]
    fn crop_preserves_metrics_margins_and_string_occurrence_tokens() {
        let mut row = row_with_advances(&[8.0, 25.0]);
        let margins = row
            .intern_image(ImageMargins::new(2.0, 3.0).into())
            .unwrap();
        let string = row
            .push_string_source(GlyphStringSource::new(GlyphStringId::new(42)))
            .unwrap();
        row.glyphs[GlyphArea::Text.index()][1].glyph_type = GlyphType::Image {
            image_id: 9,
            width_cols: 4,
            source_rect: ImageSourceRect::FULL,
            row_image: margins,
            opaque_background: ImageOpaqueBackground::new(None),
            presentation: ImageGlyphPresentation::Texture,
        };
        row.height_px = 33.0;
        row.ascent_px = 26.0;
        row.start_charpos = 1;
        row.end_charpos = 300;
        row.hash = 99;
        let left_margin = Glyph::char('m', FaceId::new(0), 0);
        row.glyphs[GlyphArea::LeftMargin.index()].push(left_margin.clone());
        let crop = GraphicalHscrollRowClip::new(16.0, 0, 8.0).apply(&mut row, &[]);
        assert_eq!(crop.fully_hidden_text_range, 0..1);
        assert_eq!(crop.first_retained_hidden_px, 8.0);
        assert!(matches!(
            row.glyphs[GlyphArea::Text.index()][0].glyph_type,
            GlyphType::Image { .. }
        ));
        assert_eq!(
            row.image(margins).map(|image| &image.margins),
            Some(&ImageMargins::new(2.0, 3.0))
        );
        assert_eq!(
            row.string_source(string).unwrap().string(),
            GlyphStringId::new(42)
        );
        assert_eq!((row.height_px, row.ascent_px), (33.0, 26.0));
        assert_eq!((row.start_charpos, row.end_charpos), (1, 300));
        assert_eq!(row.glyphs[GlyphArea::LeftMargin.index()], [left_margin]);
        assert_eq!(row.hash, 0);
    }

    #[test]
    fn padding_follows_its_primitive_without_adding_graphical_advance() {
        let mut row = row_with_advances(&[14.0]);
        row.glyphs[GlyphArea::Text.index()].push(Glyph::padding_for(FaceId::new(0), 0));
        row.glyphs[GlyphArea::Text.index()]
            .push(Glyph::char('x', FaceId::new(0), 1).with_pixel_width(8.0));
        let crop = GraphicalHscrollRowClip::new(14.0, 0, 8.0).apply(&mut row, &[]);
        assert_eq!(crop.fully_hidden_text_range, 0..2);
        assert_eq!(crop.removed_advance_px, 14.0);
        assert_eq!(row.glyphs[GlyphArea::Text.index()].len(), 1);
    }

    #[test]
    fn glyphless_advances_keep_their_absolute_shaped_row_boundaries() {
        // Positive logical motion need not leave a painted primitive. Retain
        // the next real glyph while the boundary lies within that motion.
        for (protected, boundary, scroll, expected_range) in
            [(0, 0, 8.0, 0..0), (0, 1, 16.0, 0..1), (1, 2, 16.0, 1..2)]
        {
            let mut row = row_with_advances(&[8.0, 8.0, 8.0, 8.0]);
            if protected == 0 {
                row.start_col = 12;
            }
            let gaps = [DisplayRowGlyphlessAdvance {
                before_text_glyph: boundary,
                width_px: 100.0,
            }];
            let crop = GraphicalHscrollRowClip::new(scroll, protected, 8.0).apply(&mut row, &gaps);
            assert_eq!(crop.fully_hidden_text_range, expected_range);
            assert_eq!(crop.first_retained_hidden_px, 0.0);
            assert_eq!((row.pixel_x, row.start_col), (0.0, 0));
        }

        // A later gap must not affect a primitive intersecting the boundary.
        let mut row = row_with_advances(&[14.0, 8.0]);
        let crop = GraphicalHscrollRowClip::new(8.0, 0, 8.0).apply(
            &mut row,
            &[DisplayRowGlyphlessAdvance {
                before_text_glyph: 1,
                width_px: 100.0,
            }],
        );
        assert_eq!(crop.fully_hidden_text_range, 0..0);
        assert_eq!(row.pixel_x, -8.0);
    }

    #[test]
    fn the_fill_of_a_hidden_line_starts_at_the_window_edge() {
        let mut row = row_with_advances(&[8.0, 8.0]);
        let text = &mut row.glyphs[GlyphArea::Text.index()];
        let mut newline = Glyph::char(' ', FaceId::new(0), 2).with_pixel_width(8.0);
        newline.provenance = GlyphProvenance::LineEnd;
        let mut fill = newline.clone();
        fill.glyph_type = GlyphType::Stretch { width_cols: 10 };
        fill.pixel_width = 80.0;
        text.extend([newline, fill]);
        let crop = GraphicalHscrollRowClip::new(40.0, 0, 8.0).apply(&mut row, &[]);
        assert_eq!(
            crop.hidden_line_end,
            Some(HiddenLineEnd {
                gap_px: 24.0,
                last_advance_px: 8.0
            })
        );
        let text = &row.glyphs[GlyphArea::Text.index()];
        assert_eq!(text.len(), 1);
        assert_eq!(text[0].glyph_type, GlyphType::Stretch { width_cols: 8 });
        assert_eq!(text[0].pixel_width, 64.0);
        assert_eq!(row.pixel_x, 0.0);
    }

    #[test]
    fn empty_and_unscrolled_rows_are_well_defined() {
        let empty = GlyphRow::new(GlyphRowRole::Text);
        assert_eq!(
            GraphicalHscrollRowClip::new(8.0, 0, 8.0)
                .plan(&empty, &[])
                .fully_hidden_text_range,
            0..0
        );
        let mut row = row_with_advances(&[8.0]);
        row.pixel_x = 5.0;
        row.hash = 99;
        let before = row.clone();
        let crop = GraphicalHscrollRowClip::new(0.0, 0, 8.0).apply(&mut row, &[]);
        assert_eq!(crop.fully_hidden_text_range, 0..0);
        assert_eq!(row, before);
    }
}
