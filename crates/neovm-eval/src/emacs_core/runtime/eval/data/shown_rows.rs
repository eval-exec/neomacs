//! The glyph rows a window shows, and for a graphical window the one reading of them that
//! answers a coordinate.
//!
//! GNU fills a `posn` for a mouse event and for `posn-at-x-y` in one function,
//! `make_lispy_position` (src/keyboard.c), from the display iterator
//! (`buffer_posn_from_coords`, src/dispnew.c) and the window's current matrix
//! (`marginal_area_string`, same file). [`ShownRows`] is that matrix: the rows
//! of the layout that produced the snapshot, shared by reference count with
//! the presentation. [`WindowDisplaySnapshot::graphical_posn`] reads it, and
//! both callers use nothing else.
//!
//! A terminal frame answers a coordinate from its own cell provenance
//! ([`super::posn_object_extent`]). Its rows are here for
//! [`WindowDisplaySnapshot::visual_x`].

use std::sync::Arc;

use neomacs_display_protocol::glyph_matrix::{
    Glyph, GlyphArea, GlyphProvenance, GlyphRow, MatrixRow, TextGeometryUnits,
};
use neovm_edit::buffer::LispCharPos1;
use neovm_value::tagged::transport::SharedRoot;

use super::window_state::{
    DisplayPointSnapshot, DisplayRowEndSource, FringePlacement, PresentedDisplayStringGlyph,
    TextAreaCoordinate, WindowDisplaySnapshot, WindowPart,
};

/// The final glyph rows of one laid-out window.
///
/// Immutable; cloning shares the rows. A row's place comes from the
/// snapshot's own row metrics, so moving a snapshot's rows only changes
/// [`Self::translated`]'s offset.
#[derive(Clone, Debug)]
pub struct ShownRows {
    /// Output row that `rows[0]` is.
    first_row: i64,
    rows: Arc<[MatrixRow]>,
    /// `FRAME_COLUMN_WIDTH` in the layout's pixels.
    column_width: f32,
    /// `FRAME_LINE_HEIGHT`: the height of a row below the text.
    line_height: f32,
    units: TextGeometryUnits,
}

impl ShownRows {
    pub fn new(
        rows: &[MatrixRow],
        column_width: f32,
        line_height: f32,
        units: TextGeometryUnits,
    ) -> Self {
        Self {
            units,
            first_row: 0,
            rows: rows.into(),
            column_width: column_width.max(1.0),
            line_height: line_height.max(1.0),
        }
    }

    /// Other rows of the same window, measured in the same units.
    pub fn with_rows(&self, rows: &[MatrixRow]) -> Self {
        Self::new(rows, self.column_width, self.line_height, self.units)
    }

    /// The same rows after the window's rows moved down by `row_delta`.
    pub fn translated(&self, row_delta: i64) -> Option<Self> {
        Some(Self {
            first_row: self.first_row.checked_add(row_delta)?,
            ..self.clone()
        })
    }

    /// Whether these are the very rows of `rows`, not merely equal ones.
    pub fn shares(&self, rows: &[MatrixRow]) -> bool {
        self.first_row == 0
            && self.rows.len() == rows.len()
            && self.rows.iter().zip(rows).all(|(a, b)| a.is_same_row(b))
    }

    fn row(&self, output_row: i64) -> Option<&GlyphRow> {
        let index = usize::try_from(output_row.checked_sub(self.first_row)?).ok()?;
        self.rows
            .get(index)
            .map(|row| &**row)
            .filter(|row| row.enabled)
    }
}

/// Which display element a click between two of them means:
/// `mouse-prefer-closest-glyph`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GlyphChoice {
    /// The element under the click.
    #[default]
    Under,
    /// The element whose left edge is closest to the click.
    Closest,
}

/// What a `posn` says about a click on a graphical window, apart from the
/// window, the area and the reported `(X . Y)`.
#[derive(Clone, Copy, Debug)]
pub struct GraphicalPosn<'a> {
    pub point: LispCharPos1,
    pub col: i64,
    pub row: i64,
    pub dx: i64,
    pub dy: i64,
    pub width: i64,
    pub height: i64,
    /// The display string under a text click, and the index in it.
    pub string: Option<(&'a SharedRoot, u32)>,
}

/// One display element, in the order and the coordinates of GNU's iterator:
/// from the edge the paragraph starts at.
#[derive(Clone, Copy)]
struct Element<'row> {
    glyph: &'row Glyph,
    /// `it.hpos`.
    hpos: i64,
    /// `it.current_x`, relative to the first visible column.
    x: f32,
    width: f32,
}

impl Element<'_> {
    fn end(&self) -> f32 {
        self.x + self.width
    }
}

/// Where the iterator stops for a click.
#[derive(Clone, Copy)]
enum Stop<'row> {
    On(Element<'row>),
    /// At the end of the line, which draws nothing.
    LineEnd {
        hpos: i64,
        x: f32,
        /// `it.pixel_width`, still the last glyph's when the line ends
        /// without a newline.
        pixel_width: f32,
    },
    /// Behind the last element of a line that goes on in the next row or
    /// under the window's edge.
    RowEnd(Element<'row>),
}

impl Stop<'_> {
    fn hpos(&self) -> i64 {
        match self {
            Self::On(element) => element.hpos,
            Self::RowEnd(last) => last.hpos + 1,
            Self::LineEnd { hpos, .. } => *hpos,
        }
    }

    fn x(&self) -> f32 {
        match self {
            Self::On(element) => element.x,
            Self::RowEnd(last) => last.end(),
            Self::LineEnd { x, .. } => *x,
        }
    }

    /// `it.current_x + it.pixel_width`.
    fn end(&self) -> f32 {
        match self {
            Self::On(element) | Self::RowEnd(element) => element.end(),
            Self::LineEnd { x, pixel_width, .. } => x + pixel_width,
        }
    }
}

/// One row's text area as the iterator produced it.
struct TextLine<'row> {
    row: &'row GlyphRow,
    elements: Vec<Element<'row>>,
    /// Leading elements that number the line.
    line_number: usize,
}

impl<'row> TextLine<'row> {
    fn new(row: &'row GlyphRow, line_number_cols: i64, column_width: f32) -> Self {
        // Redisplay's own fill after the line end is no display element.
        let drawn = row.glyphs[GlyphArea::Text.index()].iter().filter(|glyph| {
            !glyph.padding && !matches!(glyph.provenance, GlyphProvenance::LineEnd)
        });
        let mut x = row.pixel_x;
        let mut elements = Vec::with_capacity(drawn.clone().count());
        let mut push = |glyph: &'row Glyph| {
            let width = glyph.materialized_pixel_advance(column_width);
            elements.push(Element {
                glyph,
                hpos: elements.len() as i64,
                x,
                width,
            });
            x += width;
        };
        // A right-to-left row stores its glyphs from left to right too, but
        // the iterator starts at the right edge.
        if row.reversed_p {
            drawn.rev().for_each(&mut push);
        } else {
            drawn.for_each(&mut push);
        }
        let line_number = elements
            .iter()
            .take(usize::try_from(line_number_cols).unwrap_or(0))
            .take_while(|element| {
                matches!(
                    element.glyph.provenance,
                    GlyphProvenance::Mark | GlyphProvenance::LeftTruncation
                )
            })
            .count();
        Self {
            row,
            elements,
            line_number,
        }
    }

    fn text(&self) -> &[Element<'row>] {
        &self.elements[self.line_number..]
    }

    /// Where the iterator stops when the row has nothing under the click.
    fn end(&self, ending: LineEnding) -> Stop<'row> {
        if ending == LineEnding::GoesOn
            && let Some(last) = self.text().last()
        {
            return Stop::RowEnd(*last);
        }
        let hidden = self.row.hidden_line_end;
        let pixel_width = if self.row.ends_at_zv {
            self.text()
                .last()
                .map_or(hidden.last_advance_px, |last| last.width)
        } else {
            0.0
        };
        Stop::LineEnd {
            hpos: self.elements.len() as i64,
            x: self.elements.last().map_or(0.0, Element::end) - hidden.gap_px,
            pixel_width,
        }
    }

    /// GNU `move_it_in_display_line_to (it, ZV, to_x, MOVE_TO_X)`.
    fn stop_at(&self, to_x: f32, ending: LineEnding) -> Stop<'row> {
        self.text()
            .iter()
            .find(|element| to_x < element.end())
            .map_or_else(|| self.end(ending), |element| Stop::On(*element))
    }

    /// `row->glyphs[TEXT_AREA][hpos]`: the glyph whose extent GNU reports.
    ///
    /// The iterator counts HPOS from the paragraph's edge while the array runs
    /// from left to right. GNU indexes it all the same, so in a right-to-left
    /// row the extent is that of the glyph HPOS entries from the LEFT. Such a
    /// row starts with the stretch that pushes it to the right
    /// (`extend_face_to_end_of_line`) and the newline's blank
    /// (`append_space_for_newline`); any other row ends with that blank.
    fn stored_extent(&self, hpos: i64, text_width: f32, shown: &ShownRows) -> StoredExtent {
        let index = usize::try_from(hpos).unwrap_or(0);
        let blank = StoredExtent {
            width: shown.column_width,
            height: GlyphHeight::RowEnd,
        };
        let of = |element: &Element<'_>| StoredExtent {
            width: element.width,
            height: if element.glyph.pixel_height > 0.0 {
                GlyphHeight::Measured(element.glyph.pixel_height)
            } else {
                GlyphHeight::Row
            },
        };
        if !self.row.reversed_p {
            return self.elements.get(index).map_or(blank, of);
        }
        let used = self.elements.last().map_or(0.0, Element::end);
        let default_face = GlyphHeight::Measured(shown.line_height);
        match index {
            0 => StoredExtent {
                width: (text_width - used - shown.column_width).max(0.0),
                height: default_face,
            },
            1 => StoredExtent {
                height: default_face,
                ..blank
            },
            _ => self
                .elements
                .len()
                .checked_sub(index - 1)
                .and_then(|from_right| self.elements.get(from_right))
                .map_or(blank, of),
        }
    }
}

/// How a row's source goes on after its last element.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LineEnding {
    /// At a newline or the end of the buffer.
    Ends,
    /// In the next row, or hidden by truncation.
    GoesOn,
}

struct StoredExtent {
    width: f32,
    height: GlyphHeight,
}

enum GlyphHeight {
    Measured(f32),
    /// The glyph keeps no height of its own.
    Row,
    /// The blank after the line's end.
    RowEnd,
}

fn px(value: f32) -> i64 {
    value.round() as i64
}

impl WindowDisplaySnapshot {
    /// GNU `make_lispy_position`'s window branch for the text area, the
    /// fringes, the margins, the border, the scroll bars and the dividers.
    ///
    /// `window_x` is relative to the window's left edge and `at` is GNU's
    /// `x2`/`y2`. `None` on a terminal, when the snapshot keeps no rows (a
    /// measurement that drew nothing), or `part` is a chrome line.
    pub fn graphical_posn(
        &self,
        part: WindowPart,
        window_x: i64,
        at: TextAreaCoordinate,
        choice: GlyphChoice,
    ) -> Option<GraphicalPosn<'_>> {
        let shown = self
            .shown_rows
            .as_ref()
            .filter(|shown| shown.units == TextGeometryUnits::Pixels)?;
        let mut posn = self.graphical_text_posn(shown, at, choice)?;
        let regions = &self.regions;
        let width_of =
            |rect: Option<neomacs_display_protocol::Rect>| rect.map_or(0, |rect| px(rect.width));
        match part {
            WindowPart::Text => {}
            WindowPart::ModeLine | WindowPart::HeaderLine | WindowPart::TabLine => return None,
            WindowPart::LeftFringe | WindowPart::RightFringe => {
                let left_margin = width_of(regions.left_margin);
                let placement = FringePlacement::of_regions(regions);
                posn.string = None;
                posn.col = 0;
                posn.dy = at.text_area_y();
                posn.dx = match (part, placement) {
                    (WindowPart::LeftFringe, FringePlacement::InsideMargins) => {
                        window_x - left_margin
                    }
                    (WindowPart::LeftFringe, FringePlacement::OutsideMargins { .. }) => window_x,
                    // GNU leaves the left fringe out of these sums.
                    (_, FringePlacement::InsideMargins) => {
                        window_x - left_margin - px(regions.text_body.width)
                    }
                    (_, FringePlacement::OutsideMargins { .. }) => {
                        window_x
                            - left_margin
                            - px(regions.text_body.width)
                            - width_of(regions.right_margin)
                    }
                };
            }
            WindowPart::LeftMargin | WindowPart::RightMargin => {
                self.margin_posn(shown, part, window_x, at, &mut posn);
            }
            WindowPart::VerticalBorder => {
                posn.string = None;
                posn.width = 1;
                posn.dx = 0;
                posn.dy = at.window_y();
            }
            WindowPart::VerticalScrollBar
            | WindowPart::HorizontalScrollBar
            | WindowPart::RightDivider
            | WindowPart::BottomDivider => {
                posn.string = None;
                posn.dx = window_x;
                posn.dy = at.window_y();
                posn.width = match part {
                    WindowPart::HorizontalScrollBar => regions
                        .horizontal_scroll_bar
                        .map_or(0, |rect| px(rect.height)),
                    WindowPart::RightDivider => width_of(regions.right_divider),
                    WindowPart::BottomDivider => {
                        regions.bottom_divider.map_or(0, |rect| px(rect.height))
                    }
                    _ => width_of(regions.left_scroll_bar) + width_of(regions.right_scroll_bar),
                };
            }
        }
        Some(posn)
    }

    /// The X `pos_visible_p` (src/xdisp.c) reports for a position on
    /// OUTPUT_ROW, relative to the text area.
    ///
    /// LOGICAL_X is how far the layout had come when it reached the position,
    /// counted in buffer order. A row that shows its text in another order has
    /// the position where its glyph is, and in a right-to-left paragraph GNU
    /// counts from the right edge and mirrors the result.
    pub fn visual_x(&self, output_row: i64, pos: Option<LispCharPos1>, logical_x: i64) -> i64 {
        let Some(shown) = self.shown_rows.as_ref() else {
            return logical_x;
        };
        let Some(row) = shown.row(output_row) else {
            return logical_x;
        };
        let is_reordered = row.reversed_p
            || row.glyphs[GlyphArea::Text.index()]
                .iter()
                .any(|glyph| glyph.bidi_level % 2 == 1);
        if !is_reordered {
            return logical_x;
        }
        let line = TextLine::new(row, self.line_number_cols, shown.column_width);
        let from_edge = pos
            .and_then(|pos| {
                let charpos = usize::try_from(pos.as_i64() - 1).ok()?;
                line.text()
                    .iter()
                    .find(|element| match element.glyph.provenance {
                        GlyphProvenance::Buffer { charpos: shown }
                        | GlyphProvenance::EmptyLineNewline { charpos: shown } => shown == charpos,
                        // Every position a string replaces is where the
                        // string begins.
                        GlyphProvenance::Str { source, .. } => row
                            .string_source(source)
                            .is_some_and(|string| string.covers_buffer_charpos(charpos)),
                        GlyphProvenance::LineEnd
                        | GlyphProvenance::Mark
                        | GlyphProvenance::LeftTruncation => false,
                    })
            })
            .map_or(logical_x, |element| px(element.x));
        if row.reversed_p {
            px(self.regions.text_body.width) - from_edge - 1
        } else {
            from_edge
        }
    }

    /// GNU `buffer_posn_from_coords`.
    fn graphical_text_posn<'a>(
        &'a self,
        shown: &'a ShownRows,
        at: TextAreaCoordinate,
        choice: GlyphChoice,
    ) -> Option<GraphicalPosn<'a>> {
        // The walk goes no further down than the text area. GNU's goes on into
        // the lines the window does not show.
        let last_y = (px(self.regions.text_body.height) - 1).max(0);
        let row_at = TextAreaCoordinate::new(
            at.text_area_x(),
            at.window_y() - (at.text_area_y() - last_y).max(0),
            at.window_y() - at.text_area_y(),
        );
        // The row, and the position and the extent of a line's end, are the
        // layout's own records.
        let walked = self.point_at_coords(row_at)?;
        let row = shown.row(walked.row)?;
        let metrics = self.row_metrics(walked.row);
        let (body_row, body_y) =
            self.text_body_position(walked.row, metrics.map_or(walked.y, |row| row.y));
        let height = metrics.map_or(walked.height, |row| row.height).max(1);
        let below_text = row_at.text_area_y() >= body_y.saturating_add(height);

        let text_width = self.regions.text_body.width;
        let to_x = if row.reversed_p {
            text_width - at.text_area_x() as f32 - 1.0
        } else {
            at.text_area_x() as f32
        };
        let line = TextLine::new(row, self.line_number_cols, shown.column_width);
        let ending = match metrics.map(|row| row.end_source) {
            _ if row.ends_at_zv => LineEnding::Ends,
            None
            | Some(
                DisplayRowEndSource::BufferNewline | DisplayRowEndSource::DisplayStringNewline,
            ) => LineEnding::Ends,
            Some(
                DisplayRowEndSource::Buffer
                | DisplayRowEndSource::DisplayStringWrap
                | DisplayRowEndSource::OverlayBeforeString
                | DisplayRowEndSource::OverlayAfterString
                | DisplayRowEndSource::OverlayBeforeStringReplacement
                | DisplayRowEndSource::OverlayAfterStringReplacement,
            ) => LineEnding::GoesOn,
        };
        let mut stop = if below_text {
            line.end(ending)
        } else {
            line.stop_at(to_x, ending)
        };
        if choice == GlyphChoice::Closest && to_x - stop.x() > stop.end() - to_x {
            stop = line.stop_at(stop.end(), ending);
        }

        // The iterator has not produced the line number yet when it is asked
        // for the first visible column (`move_it_in_display_line_to`), nor
        // when the row it stops in is empty.
        let before_number = line.line_number > 0
            && at.text_area_x() == 0
            && (!below_text || line.text().is_empty());
        let (hpos, stop_x, past_end) = if before_number {
            (0, 0.0, 0)
        } else {
            let past_end = (to_x - stop.end()).max(0.0) / shown.column_width;
            (stop.hpos(), stop.x(), past_end as i64)
        };

        let line_end = metrics.and_then(|row| self.row_end_point(row));
        let extent = match stop {
            Stop::RowEnd(_) => StoredExtent {
                width: 0.0,
                height: GlyphHeight::RowEnd,
            },
            Stop::On(_) | Stop::LineEnd { .. } => line.stored_extent(hpos, text_width, shown),
        };
        let (point, string) = match stop {
            Stop::On(element) => self.element_source(row, walked.row, &element, &walked),
            Stop::LineEnd { .. } => (
                line_end
                    .as_ref()
                    .map_or(walked.buffer_pos, |end| end.buffer_pos),
                None,
            ),
            Stop::RowEnd(last) => match last.glyph.provenance {
                GlyphProvenance::Buffer { charpos } => {
                    (LispCharPos1::new(charpos as i64 + 2), None)
                }
                _ => self.element_source(row, walked.row, &last, &walked),
            },
        };
        Some(GraphicalPosn {
            point,
            col: hpos + past_end,
            row: body_row,
            dx: px(to_x - stop_x),
            dy: at.text_area_y() - body_y,
            width: px(extent.width),
            height: match extent.height {
                GlyphHeight::Measured(height) => px(height),
                GlyphHeight::Row => walked.height.max(1),
                GlyphHeight::RowEnd => line_end.map_or(walked.height, |end| end.height).max(1),
            },
            string,
        })
    }

    /// The buffer position of a display element, and its string.
    fn element_source<'a>(
        &'a self,
        row: &GlyphRow,
        output_row: i64,
        element: &Element<'_>,
        walked: &DisplayPointSnapshot,
    ) -> (LispCharPos1, Option<(&'a SharedRoot, u32)>) {
        match element.glyph.provenance {
            GlyphProvenance::Buffer { charpos } | GlyphProvenance::EmptyLineNewline { charpos } => {
                (LispCharPos1::new(charpos as i64 + 1), None)
            }
            GlyphProvenance::Str { source, index } => {
                // The producer recorded each string glyph at its place in the
                // line's logical order; a line without right-to-left text is
                // in that order on the screen too.
                let left = px(element.x);
                let recorded = self
                    .display_strings
                    .glyphs()
                    .iter()
                    .filter(|glyph| {
                        glyph.row == output_row
                            && usize::try_from(glyph.charpos).is_ok_and(|pos| pos == index)
                    })
                    .min_by_key(|glyph| glyph.x.abs_diff(left));
                let covered = row
                    .string_source(source)
                    .and_then(|source| source.covered_buffer_range())
                    .map(|range| LispCharPos1::new(range.start() as i64 + 1));
                match recorded {
                    Some(glyph) => (glyph.buffer_pos, self.string_of(glyph)),
                    None => (covered.unwrap_or(walked.buffer_pos), None),
                }
            }
            GlyphProvenance::LineEnd | GlyphProvenance::Mark | GlyphProvenance::LeftTruncation => {
                (walked.buffer_pos, None)
            }
        }
    }

    fn string_of(&self, glyph: &PresentedDisplayStringGlyph) -> Option<(&SharedRoot, u32)> {
        self.display_strings
            .strings()
            .get(usize::try_from(glyph.string_index).ok()?)
            .map(|root| (root, glyph.charpos))
    }

    /// GNU `marginal_area_string`, for everything but the string.
    fn margin_posn(
        &self,
        shown: &ShownRows,
        part: WindowPart,
        window_x: i64,
        at: TextAreaCoordinate,
        posn: &mut GraphicalPosn<'_>,
    ) {
        let (area, margin) = match part {
            WindowPart::LeftMargin => (GlyphArea::LeftMargin, self.regions.left_margin),
            _ => (GlyphArea::RightMargin, self.regions.right_margin),
        };
        let Some(margin) = margin else { return };
        posn.string = None;
        let mut x = window_x as f32 - (margin.x - self.regions.outer.x);
        if part == WindowPart::RightMargin {
            // GNU's sum for this side leaves a scroll bar on the left out.
            x += self.regions.left_scroll_bar.map_or(0.0, |bar| bar.width);
        }
        let y = at.text_area_y();
        let text_rows = || {
            self.rows
                .iter()
                .filter(|row| shown.row(row.row).is_some_and(|row| !row.role.is_chrome()))
        };
        if let Some((row, metrics)) = text_rows()
            .find(|row| {
                let (_, top) = self.text_body_position(row.row, row.y);
                top <= y && y < top + row.height.max(1)
            })
            .and_then(|metrics| Some((shown.row(metrics.row)?, metrics)))
        {
            let (body_row, top) = self.text_body_position(metrics.row, metrics.y);
            let mut glyphs = row.glyphs[area.index()]
                .iter()
                .filter(|glyph| !glyph.padding);
            let mut col = 0;
            let under = glyphs.find(|glyph| {
                let width = glyph.materialized_pixel_advance(shown.column_width);
                let found = x < width;
                if !found {
                    x -= width;
                    col += 1;
                }
                found
            });
            (posn.col, posn.width, posn.height) = match under {
                Some(glyph) => (
                    col,
                    px(glyph.materialized_pixel_advance(shown.column_width)),
                    if glyph.pixel_height > 0.0 {
                        px(glyph.pixel_height)
                    } else {
                        metrics.height
                    },
                ),
                None => (col + (x / shown.column_width) as i64, 0, metrics.height),
            };
            posn.row = body_row;
            posn.dy = y - top;
        } else {
            // A row below the text is one blank as wide as the margin.
            let (next_row, bottom) = text_rows()
                .map(|row| {
                    let (body_row, top) = self.text_body_position(row.row, row.y);
                    (body_row + 1, top + row.height)
                })
                .max()
                .unwrap_or((0, 0));
            let line_height = px(shown.line_height).max(1);
            let below = (y - bottom).max(0);
            posn.col = 0;
            posn.row = next_row + below / line_height;
            posn.dy = below % line_height;
            posn.width = px(margin.width);
            posn.height = line_height;
        }
        posn.dx = px(x);
    }
}

#[cfg(test)]
#[path = "tests/shown_rows_test.rs"]
mod tests;
