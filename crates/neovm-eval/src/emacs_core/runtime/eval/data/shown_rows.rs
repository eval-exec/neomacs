//! The glyph rows a window shows, and the one reading of them that answers a
//! coordinate.
//!
//! GNU fills a `posn` for a mouse event and for `posn-at-x-y` in one function,
//! `make_lispy_position` (src/keyboard.c), from the display iterator
//! (`buffer_posn_from_coords`, src/dispnew.c) and the window's current matrix
//! (`marginal_area_string`, same file). [`ShownRows`] is that matrix: the rows
//! of the layout that produced the snapshot, shared by reference count with
//! the presentation. [`WindowDisplaySnapshot::window_posn`] reads it, and
//! both callers use nothing else.
//!
//! On a terminal GNU stores one glyph for each cell (`append_glyph`,
//! src/term.c), so a tab or a wide character is several display elements
//! there. [`TextLine`] makes that difference and nothing else does.

use std::sync::Arc;

use neomacs_display_protocol::glyph_matrix::GlyphType;
use neomacs_display_protocol::glyph_matrix::{
    Glyph, GlyphArea, GlyphProvenance, GlyphRow, MatrixRow, TextGeometryUnits,
};
use neovm_edit::buffer::LispCharPos1;
use neovm_value::tagged::transport::SharedRoot;

use super::image_map::ImageSpecRoot;
use super::window_state::{
    DisplayPointSnapshot, DisplayRowEndSource, FringePlacement, MarginBlanks,
    PresentedDisplayStringGlyph, ScrolledLineStart, TextAreaCoordinate, WindowDisplaySnapshot,
    WindowPart,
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
    line_breaks: LineBreaks,
}

/// Where a line too long for its row is broken: the buffer's `word-wrap`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineBreaks {
    #[default]
    AtEdge,
    BetweenWords,
}

impl ShownRows {
    pub fn new(
        rows: &[MatrixRow],
        column_width: f32,
        line_height: f32,
        units: TextGeometryUnits,
        line_breaks: LineBreaks,
    ) -> Self {
        Self {
            units,
            line_breaks,
            first_row: 0,
            rows: rows.into(),
            column_width: column_width.max(1.0),
            line_height: line_height.max(1.0),
        }
    }

    /// Other rows of the same window, measured in the same units.
    pub fn with_rows(&self, rows: &[MatrixRow]) -> Self {
        Self::new(
            rows,
            self.column_width,
            self.line_height,
            self.units,
            self.line_breaks,
        )
    }

    /// The same rows after the window's rows moved down by `row_delta`.
    pub fn translated(&self, row_delta: i64) -> Option<Self> {
        Some(Self {
            first_row: self.first_row.checked_add(row_delta)?,
            ..self.clone()
        })
    }

    /// Whether these are the very rows of `rows`, not merely equal ones,
    /// broken at LINE_BREAKS.
    pub fn shares(&self, rows: &[MatrixRow], line_breaks: LineBreaks) -> bool {
        self.first_row == 0
            && self.line_breaks == line_breaks
            && self.rows.len() == rows.len()
            && self.rows.iter().zip(rows).all(|(a, b)| a.is_same_row(b))
    }

    /// How many display elements a glyph ADVANCE wide is: one, or on a
    /// terminal one for each cell.
    fn elements_in(&self, advance: f32) -> i64 {
        match self.units {
            TextGeometryUnits::Pixels => 1,
            TextGeometryUnits::TerminalCells => px(advance / self.column_width),
        }
    }

    /// The blanks a margin MARGIN_WIDTH wide is filled with. A terminal's have
    /// no width, so a click in the margin is always behind them
    /// (`space_glyph`, src/dispnew.c).
    fn blanks_in_margin(&self, margin_width: f32) -> i64 {
        match self.units {
            TextGeometryUnits::Pixels => 0,
            TextGeometryUnits::TerminalCells => px(margin_width / self.column_width),
        }
    }

    /// The size of the terminal cell HPOS cells into a text row.
    ///
    /// GNU's terminal glyphs have a width and no ascent or descent, and every
    /// row is filled with them to the window's edge
    /// (`extend_face_to_end_of_line`, src/xdisp.c). What lies beyond has the
    /// row's height and no width.
    fn terminal_extent(&self, hpos: i64, text_width: f32) -> (i64, i64) {
        if (hpos as f32) * self.column_width < text_width {
            (px(self.column_width), 0)
        } else {
            (0, px(self.line_height))
        }
    }

    fn row(&self, output_row: i64) -> Option<&GlyphRow> {
        let index = usize::try_from(output_row.checked_sub(self.first_row)?).ok()?;
        self.rows
            .get(index)
            .map(|row| &**row)
            .filter(|row| row.enabled)
    }

    /// The enabled chrome row matching `role` (`ModeLine`, `HeaderLine`, or
    /// `TabLine`), if layout populated one in this snapshot's glyph matrix.
    pub(crate) fn chrome_row(
        &self,
        role: neomacs_display_protocol::frame_glyphs::GlyphRowRole,
    ) -> Option<&GlyphRow> {
        self.rows
            .iter()
            .map(|row| &**row)
            .find(|row| row.enabled && row.role == role)
    }

    /// GNU `mode_line_string` glyph walk (`src/dispnew.c:6464-6498`) for
    /// `window_x` in a chrome row.
    ///
    /// Reads each displayed glyph's actual advance and height from the laid-out
    /// [`GlyphRow`] instead of assuming fixed-width cells, so variable-pitch
    /// faces, stretch spaces, wide characters, and terminal cells all match
    /// GNU's current-matrix lookup.
    pub(crate) fn chrome_glyph_at<'a>(
        &self,
        row: &'a GlyphRow,
        window_x: i64,
        row_height: i64,
    ) -> ChromeGlyphHit<'a> {
        let mut x = window_x as f32;
        let mut col = 0i64;
        // The number of cells of a trailing fill.
        let trailing_fill_cells = |glyph: &Glyph| match (&glyph.glyph_type, &glyph.provenance) {
            (
                neomacs_display_protocol::glyph_matrix::GlyphType::Stretch { width_cols },
                GlyphProvenance::LineEnd,
            ) => Some(i64::from(*width_cols)),
            _ => None,
        };
        let mut glyphs = row.glyphs[GlyphArea::Text.index()]
            .iter()
            .filter(|glyph| !glyph.padding);
        let under = glyphs.find(|glyph| {
            let advance = glyph.materialized_pixel_advance(self.column_width);
            let found = x < advance;
            if !found {
                x -= advance;
                col += if trailing_fill_cells(glyph).is_some() {
                    px(advance / self.column_width)
                } else {
                    self.elements_in(advance)
                };
            }
            found
        });
        match under {
            Some(_) if self.units == TextGeometryUnits::TerminalCells => {
                let cells = if x >= 0.0 {
                    (x / self.column_width) as i64
                } else {
                    0
                };
                x -= cells as f32 * self.column_width;
                ChromeGlyphHit {
                    col: col + cells,
                    dx: px(x),
                    width: px(self.column_width),
                    height: 0,
                    image: None,
                }
            }
            Some(glyph) => {
                // Neomacs compresses the trailing face fill of a chrome row
                // (`RowTrailingFaceFill`) into a single `Stretch` glyph with
                // `GlyphProvenance::LineEnd`, whereas GNU `display_mode_line`
                // appends repeated `column_width` fill glyphs. Split that
                // trailing fill back into cell-sized steps so clicks in the
                // fill area match GNU's `mode_line_string` column, offset, and
                // width. The last cell also covers the right line of a box.
                let height = if glyph.pixel_height > 0.0 {
                    px(glyph.pixel_height)
                } else {
                    row_height
                };
                if let Some(cells) = trailing_fill_cells(glyph) {
                    let last_cell = (cells - 1).max(0);
                    let cell = ((x.max(0.0) / self.column_width) as i64).min(last_cell);
                    let cell_x = cell as f32 * self.column_width;
                    let cell_width = if cell == last_cell {
                        let rest = glyph.materialized_pixel_advance(self.column_width) - cell_x;
                        rest.max(self.column_width)
                    } else {
                        self.column_width
                    };
                    ChromeGlyphHit {
                        col: col + cell,
                        dx: px(x - cell_x),
                        width: px(cell_width),
                        height,
                        image: None,
                    }
                } else {
                    ChromeGlyphHit {
                        col,
                        dx: px(x),
                        width: px(glyph.materialized_pixel_advance(self.column_width)),
                        height,
                        image: ImageGlyph::of(row, glyph),
                    }
                }
            }
            None => {
                let extra = (x / self.column_width) as i64;
                ChromeGlyphHit {
                    col: col + extra,
                    dx: px(x),
                    width: 0,
                    height: row_height,
                    image: None,
                }
            }
        }
    }
}

/// The glyph of a chrome row that is under a click, and where in it.
pub(crate) struct ChromeGlyphHit<'a> {
    pub(crate) col: i64,
    pub(crate) dx: i64,
    pub(crate) width: i64,
    pub(crate) height: i64,
    pub(crate) image: Option<ImageGlyph<'a>>,
}

/// An image that a glyph shows, or shows a slice of.
#[derive(Clone, Copy)]
pub(crate) struct ImageGlyph<'a> {
    pub(crate) spec: &'a ImageSpecRoot,
    /// The size of the whole image, without its margins.
    width: i64,
    height: i64,
    /// What takes a click from the left end of the glyph and the top of its
    /// row to the image: the start of the slice, and the room the row leaves
    /// above the glyph.
    pub(crate) dx: i64,
    pub(crate) dy: i64,
}

impl<'a> ImageGlyph<'a> {
    fn of(row: &'a GlyphRow, glyph: &Glyph) -> Option<Self> {
        let GlyphType::Image {
            row_image,
            source_rect,
            ..
        } = &glyph.glyph_type
        else {
            return None;
        };
        let shown = row.image(*row_image)?.shown.as_ref()?;
        Some(Self {
            spec: ImageSpecRoot::of_glyph(&shown.spec)?,
            width: px(shown.width),
            height: px(shown.height),
            dx: px(source_rect.x() * shown.width),
            dy: px(source_rect.y() * shown.height) - px(row.ascent_px - glyph.pixel_ascent),
        })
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

/// What a `posn` says about a click on a window, apart from the
/// window, the area and the reported `(X . Y)`.
#[derive(Clone, Copy, Debug)]
pub struct WindowPosn<'a> {
    pub point: LispCharPos1,
    pub col: i64,
    pub row: i64,
    pub dx: i64,
    pub dy: i64,
    pub width: i64,
    pub height: i64,
    /// The display string under a text click, and the index in it.
    pub string: Option<(&'a SharedRoot, u32)>,
    /// The image under the click, which `dx` and `dy` are relative to.
    pub image: Option<&'a ImageSpecRoot>,
    /// The entry of the window's matrix whose size GNU reports: the output
    /// row, and the index in its text area.
    pub matrix_entry: (i64, i64),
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
    /// Where the row shows it. [`ScrolledLineStart`] tells when this is not `x`.
    shown_x: f32,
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
    /// Set when the line begins left of the text area.
    scrolled_start: Option<ScrolledLineStart>,
    /// `it.current_x` behind the last element.
    end_x: f32,
}

impl<'row> TextLine<'row> {
    fn new(
        row: &'row GlyphRow,
        scrolled_start: Option<ScrolledLineStart>,
        line_number_cols: i64,
        shown: &ShownRows,
    ) -> Self {
        // Redisplay's own fill after the line end is no display element.
        let mut drawn: Vec<_> = row.glyphs[GlyphArea::Text.index()]
            .iter()
            .filter(|glyph| !glyph.padding && !matches!(glyph.provenance, GlyphProvenance::LineEnd))
            .collect();
        // A right-to-left row stores its glyphs from left to right too, but
        // the iterator starts at the right edge.
        if row.reversed_p {
            drawn.reverse();
        }
        let line_number_cols = usize::try_from(line_number_cols).unwrap_or(0);
        let numbers_line = |glyph: &Glyph| {
            matches!(
                glyph.provenance,
                GlyphProvenance::Mark | GlyphProvenance::LeftTruncation
            )
        };

        let mut elements = Vec::with_capacity(drawn.len());
        let mut line_number = 0;
        let mut in_number = line_number_cols > 0;
        let mut x = row.pixel_x;
        let mut shown_x = row.pixel_x;
        for glyph in drawn {
            let advance = glyph.materialized_pixel_advance(shown.column_width);
            let mut width = match shown.units {
                TextGeometryUnits::Pixels => advance,
                TextGeometryUnits::TerminalCells => shown.column_width,
            };
            in_number &= line_number < line_number_cols && numbers_line(glyph);
            // A mark in place of the first character is where the row has it.
            let first = scrolled_start
                .filter(|_| !in_number && elements.len() == line_number)
                .filter(|_| !matches!(glyph.provenance, GlyphProvenance::LeftTruncation));
            if let Some(start) = first {
                // The row may keep the hidden part of the character or not.
                match shown.units {
                    TextGeometryUnits::Pixels => {
                        x = start.first_x as f32;
                        width = start.first_end as f32 - x;
                    }
                    TextGeometryUnits::TerminalCells => x = start.first_end as f32 - advance,
                }
            }
            let mut is_at_edge = first.is_some();
            for _ in 0..shown.elements_in(advance) {
                // The iterator counts no cell left of the window, also when
                // the character it belongs to reaches into it.
                if x + width > 0.0 {
                    let hpos = if std::mem::take(&mut is_at_edge) {
                        0
                    } else {
                        elements.len() as i64
                    };
                    elements.push(Element {
                        glyph,
                        hpos,
                        x,
                        shown_x,
                        width,
                    });
                }
                x += width;
                shown_x += width;
            }
            if in_number {
                line_number = elements.len().min(line_number_cols);
            }
            if let Some(start) = first {
                shown_x = start.rest_shown_x as f32;
                x = shown_x - start.lag as f32;
            }
        }
        if row.hidden_line_end.is_some() {
            // The mark of such a line covers no element.
            elements.truncate(line_number);
        }
        Self {
            row,
            elements,
            line_number,
            scrolled_start,
            end_x: x,
        }
    }

    /// `it.current_x` when the iterator is asked for ELEMENT's position. It
    /// numbers the line first when the text starts right at the edge.
    fn x_of_position(&self, element: &Element<'_>) -> f32 {
        let is_first = self
            .text()
            .first()
            .is_some_and(|first| std::ptr::eq(first.glyph, element.glyph));
        match self.scrolled_start {
            Some(start) if is_first && start.first_x < 0 => start.first_x as f32,
            Some(_) if is_first => element.shown_x,
            Some(_) | None => element.x,
        }
    }

    fn text(&self) -> &[Element<'row>] {
        &self.elements[self.line_number..]
    }

    /// The mark in the last cell of a terminal row whose line goes on. It
    /// covers the character the iterator goes on with.
    fn continuation_mark(&self) -> Option<Element<'row>> {
        self.text()
            .last()
            .filter(|last| matches!(last.glyph.provenance, GlyphProvenance::Mark))
            .copied()
    }

    /// The element a line that is broken between words ends with.
    /// `move_it_in_display_line` returns there from the next row's first word.
    fn last_before_word_break(&self) -> Option<Element<'row>> {
        self.text()
            .iter()
            .rfind(|element| !matches!(element.glyph.provenance, GlyphProvenance::Mark))
            .copied()
    }

    /// Where the iterator stops when the row has nothing under the click.
    fn end(&self, ending: LineEnding) -> Stop<'row> {
        let last = match ending {
            LineEnding::Ends => None,
            LineEnding::GoesOn(LineBreaks::BetweenWords) => {
                self.last_before_word_break().map(Stop::On)
            }
            LineEnding::GoesOn(LineBreaks::AtEdge) => self
                .continuation_mark()
                .map(Stop::On)
                .or_else(|| self.text().last().copied().map(Stop::RowEnd)),
        };
        if let Some(last) = last {
            return last;
        }
        let hidden = self.row.hidden_line_end;
        let pixel_width = if self.row.ends_at_zv && !self.row.ends_in_newline_from_string {
            self.text()
                .last()
                .map(|last| last.width)
                .or(hidden.map(|end| end.last_advance_px))
                .unwrap_or(0.0)
        } else {
            0.0
        };
        // The iterator numbers a scrolled line when it comes to the first
        // visible column, which this line does not reach.
        let (hpos, x) = match hidden {
            Some(end) => (0, -end.gap_px),
            None => (self.elements.len() as i64, self.end_x),
        };
        Stop::LineEnd {
            hpos,
            x,
            pixel_width,
        }
    }

    /// GNU `move_it_in_display_line_to (it, ZV, to_x, MOVE_TO_X)`.
    fn stop_at(&self, to_x: f32, ending: LineEnding) -> Stop<'row> {
        self.text()
            .iter()
            .find(|element| to_x < element.end())
            .filter(|element| {
                ending != LineEnding::GoesOn(LineBreaks::BetweenWords)
                    || !matches!(element.glyph.provenance, GlyphProvenance::Mark)
            })
            .map_or_else(|| self.end(ending), |element| Stop::On(*element))
    }

    /// The character under the mark of a right-to-left row, for a text that
    /// runs on in that direction.
    fn position_under_mark(&self, mark: &Element<'_>) -> Option<LispCharPos1> {
        let before = usize::try_from(mark.hpos).ok()?.checked_sub(1)?;
        match self.elements.get(before)?.glyph.provenance {
            GlyphProvenance::Buffer { charpos } if self.row.reversed_p => {
                Some(LispCharPos1::new(charpos as i64 + 2))
            }
            _ => None,
        }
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
        let used = self
            .elements
            .last()
            .map_or(0.0, |last| last.shown_x + last.width);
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
    GoesOn(LineBreaks),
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
    /// `x2`/`y2`. `None` when the snapshot keeps no rows (a measurement that
    /// drew nothing), or `part` is a chrome line.
    pub fn window_posn(
        &self,
        part: WindowPart,
        window_x: i64,
        at: TextAreaCoordinate,
        choice: GlyphChoice,
    ) -> Option<WindowPosn<'_>> {
        let shown = self.shown_rows.as_ref()?;
        let mut posn = self.text_posn(shown, at, choice)?;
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
    /// counted in buffer order; [`ScrolledLineStart`] and a line that ends left of the
    /// edge change it. A row that shows its text in another order has
    /// the position where its glyph is, and in a right-to-left paragraph GNU
    /// counts from the right edge and mirrors the result.
    pub fn visual_x(&self, output_row: i64, pos: Option<LispCharPos1>, logical_x: i64) -> i64 {
        let scrolled_start = self
            .row_metrics(output_row)
            .and_then(|row| row.scrolled_start);
        let logical_x = scrolled_start.map_or(logical_x, |start| start.iterator_x(logical_x));
        let Some(shown) = self.shown_rows.as_ref() else {
            return logical_x;
        };
        let Some(row) = shown.row(output_row) else {
            return logical_x;
        };
        let logical_x = match row.hidden_line_end {
            // The layout has no place left of the edge for the line's end.
            Some(end) if logical_x >= 0 && end.gap_px > 0.0 => -px(end.gap_px),
            _ => logical_x,
        };
        let is_reordered = row.reversed_p
            || row.glyphs[GlyphArea::Text.index()]
                .iter()
                .any(|glyph| glyph.bidi_level % 2 == 1);
        if !is_reordered {
            return logical_x;
        }
        let line = TextLine::new(row, scrolled_start, self.line_number_cols, shown);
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
            .map_or(logical_x, |element| px(line.x_of_position(element)));
        if row.reversed_p {
            px(self.regions.text_body.width) - from_edge - 1
        } else {
            from_edge
        }
    }

    /// GNU `buffer_posn_from_coords`.
    fn text_posn<'a>(
        &'a self,
        shown: &'a ShownRows,
        at: TextAreaCoordinate,
        choice: GlyphChoice,
    ) -> Option<WindowPosn<'a>> {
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
        let line = TextLine::new(
            row,
            metrics.and_then(|row| row.scrolled_start),
            self.line_number_cols,
            shown,
        );
        let ending = match metrics.map(|row| row.end_source) {
            _ if row.ends_at_zv || row.ends_in_newline_from_string => LineEnding::Ends,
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
            ) => LineEnding::GoesOn(shown.line_breaks),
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
        // A line that ends before that column has its place left of it.
        let before_number = line.line_number > 0
            && to_x == 0.0
            && line.scrolled_start.is_none()
            && row.hidden_line_end.is_none_or(|end| end.gap_px <= 0.0)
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
        let (width, height) = match shown.units {
            TextGeometryUnits::Pixels => (
                px(extent.width),
                match extent.height {
                    GlyphHeight::Measured(height) => px(height),
                    GlyphHeight::Row => walked.height.max(1),
                    GlyphHeight::RowEnd => line_end
                        .as_ref()
                        .map_or(walked.height, |end| end.height)
                        .max(1),
                },
            ),
            TextGeometryUnits::TerminalCells => shown.terminal_extent(hpos, text_width),
        };
        let (point, string) = match stop {
            Stop::On(element) => match element.glyph.provenance {
                GlyphProvenance::Mark => (
                    line.position_under_mark(&element)
                        .unwrap_or(walked.buffer_pos),
                    None,
                ),
                _ => self.element_source(row, walked.row, &element, &walked),
            },
            Stop::LineEnd { .. } => {
                if row.ends_in_newline_from_string
                    && let Some(last) = line
                        .text()
                        .last()
                        .filter(|el| matches!(el.glyph.provenance, GlyphProvenance::Str { .. }))
                {
                    let (point, string) = self.element_source(row, walked.row, last, &walked);
                    (point, string.map(|(string, index)| (string, index + 1)))
                } else {
                    (
                        line_end
                            .as_ref()
                            .map_or(walked.buffer_pos, |end| end.buffer_pos),
                        None,
                    )
                }
            }
            Stop::RowEnd(last) => match last.glyph.provenance {
                GlyphProvenance::Buffer { charpos } => {
                    (LispCharPos1::new(charpos as i64 + 2), None)
                }
                _ => self.element_source(row, walked.row, &last, &walked),
            },
        };
        // `buffer_posn_from_coords` reports the whole image, also for a slice.
        let image = match stop {
            Stop::On(element) => ImageGlyph::of(row, element.glyph),
            Stop::LineEnd { .. } | Stop::RowEnd(_) => None,
        };
        let (width, height) = image.map_or((width, height), |image| (image.width, image.height));
        Some(WindowPosn {
            point,
            col: hpos + past_end,
            row: body_row,
            dx: px(to_x - stop_x) + image.map_or(0, |image| image.dx),
            dy: at.text_area_y() - body_y + image.map_or(0, |image| image.dy),
            width,
            height,
            string,
            image: image.map(|image| image.spec),
            matrix_entry: (walked.row, hpos),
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
                let left = px(element.shown_x);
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
            // The mark covers what the iterator is at, which may be a string.
            GlyphProvenance::LeftTruncation => {
                let left = px(element.shown_x);
                let covered = self
                    .display_strings
                    .glyphs()
                    .iter()
                    .find(|glyph| glyph.row == output_row && glyph.x == left);
                (
                    walked.buffer_pos,
                    covered.and_then(|glyph| self.string_of(glyph)),
                )
            }
            GlyphProvenance::LineEnd | GlyphProvenance::Mark => (walked.buffer_pos, None),
        }
    }

    fn string_of(&self, glyph: &PresentedDisplayStringGlyph) -> Option<(&SharedRoot, u32)> {
        self.display_strings
            .strings()
            .get(usize::try_from(glyph.string_index).ok()?)
            .map(|root| (root, glyph.charpos))
    }

    /// GNU `marginal_area_string`.
    fn margin_posn<'a>(
        &'a self,
        shown: &'a ShownRows,
        part: WindowPart,
        window_x: i64,
        at: TextAreaCoordinate,
        posn: &mut WindowPosn<'a>,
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
        // The image of the text area stays when the margin shows none.
        let mut image = None;
        let text_rows = || {
            self.rows
                .iter()
                .filter(|row| shown.row(row.row).is_some_and(|row| !row.role.is_chrome()))
        };
        let is_filler = |glyph: &Glyph| match glyph.provenance {
            GlyphProvenance::LineEnd => true,
            GlyphProvenance::Mark => shown.units == TextGeometryUnits::TerminalCells,
            _ => false,
        };
        // On a terminal the border beside the window is one more glyph of the
        // right margin (`fake_current_matrices`, src/dispnew.c).
        let has_border = shown.rows.iter().any(|row| {
            row.glyphs[area.index()]
                .iter()
                .any(|glyph| is_filler(glyph) && matches!(glyph.provenance, GlyphProvenance::Mark))
        });
        let blanks = shown.blanks_in_margin(margin.width) + i64::from(has_border);
        if let Some((row, metrics)) = text_rows()
            .find(|row| {
                let (_, top) = self.text_body_position(row.row, row.y);
                top <= y && y < top + row.height.max(1)
            })
            .and_then(|metrics| Some((shown.row(metrics.row)?, metrics)))
        {
            let (body_row, top) = self.text_body_position(metrics.row, metrics.y);
            let drawn = || {
                row.glyphs[area.index()]
                    .iter()
                    .filter(|glyph| !glyph.padding)
            };
            let mut glyphs = drawn().filter(|glyph| !is_filler(glyph));
            let mut col = 0;
            let mut used = 0.0;
            let under = glyphs.find(|glyph| {
                let width = glyph.materialized_pixel_advance(shown.column_width);
                let found = x < width;
                if !found {
                    x -= width;
                    used += width;
                    col += shown.elements_in(width);
                }
                found
            });
            image = under.and_then(|glyph| ImageGlyph::of(row, glyph));
            posn.string = under.and_then(|glyph| {
                let (source, index) = glyph.provenance.string_index()?;
                let string = self.display_strings.margin_string(metrics.row, source)?;
                Some((string, u32::try_from(index).ok()?))
            });
            (posn.col, posn.width, posn.height) = match under {
                Some(_) if shown.units == TextGeometryUnits::TerminalCells => {
                    let cells = (x / shown.column_width) as i64;
                    x -= cells as f32 * shown.column_width;
                    (col + cells, px(shown.column_width), 0)
                }
                Some(glyph) => (
                    col,
                    px(glyph.materialized_pixel_advance(shown.column_width)),
                    if glyph.pixel_height > 0.0 {
                        px(glyph.pixel_height)
                    } else {
                        metrics.height
                    },
                ),
                // One stretch glyph fills the rest of a graphical margin.
                None if shown.units == TextGeometryUnits::Pixels
                    && self.margin_blanks == MarginBlanks::Filled
                    && x < margin.width - used =>
                {
                    (col, px(margin.width - used), metrics.height)
                }
                None => (
                    col.max(blanks) + (x / shown.column_width) as i64,
                    0,
                    metrics.height,
                ),
            };
            posn.row = body_row;
            posn.dy = y - top;
        } else {
            let (next_row, bottom) = text_rows()
                .map(|row| {
                    let (body_row, top) = self.text_body_position(row.row, row.y);
                    (body_row + 1, top + row.height)
                })
                .max()
                .unwrap_or((0, 0));
            let line_height = px(shown.line_height).max(1);
            let below = (y - bottom).max(0);
            posn.row = next_row + below / line_height;
            posn.dy = below % line_height;
            // GNU always fills the rows below the text, unless they show the
            // blanks of a line number: such a row counts as one with text.
            let is_filled = shown.units == TextGeometryUnits::Pixels
                && (self.line_number_cols == 0 || self.margin_blanks == MarginBlanks::Filled);
            (posn.col, posn.width) = if is_filled {
                (0, px(margin.width))
            } else {
                (blanks + (x / shown.column_width) as i64, 0)
            };
            posn.height = line_height;
        }
        posn.dx = px(x);
        if let Some(image) = image {
            posn.image = Some(image.spec);
            posn.dx += image.dx;
            posn.dy += image.dy;
        }
    }
}

#[cfg(test)]
#[path = "tests/shown_rows_test.rs"]
mod tests;
