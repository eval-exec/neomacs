//! Display-owned layout vocabulary and pure metrics shared with the edit layer.
//!
//! Stage 3 places the edit layer below display. Everything here is plain data
//! or a pure function over value/buffer types — line-wrap modes, the motion
//! engine selector, the invisible-run context, packed display-glyph decoding,
//! and the line-number gutter width — so it lives with edit and the display
//! layer reads it downward. Live display state (frames, windows, retained
//! glyph rows) is reached only through the `EditHost` display queries.

use crate::buffer::{Buffer, BufferId, EmacsBytePos, LispCharPos1};
use crate::emacs_core::edit_host::EditVariableRead;
use neovm_value::display_vocab::WindowLayoutVariable;
use neovm_value::emacs_char::EmacsChar;
use neovm_value::value::{Value, ValueKind};

// ---------------------------------------------------------------------------
// Window identity
// ---------------------------------------------------------------------------

/// Opaque window identifier.
///
/// Plain data: an id owns no display state. It lives here so the edit layer can
/// name a window designator without reaching into the display crate; the window
/// module re-exports it under its historical public path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowId(pub u64);

// ---------------------------------------------------------------------------
// Window geometry
// ---------------------------------------------------------------------------

/// Pixel-based rectangle for window placement.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }
}

// ---------------------------------------------------------------------------
// Line layout vocabulary
// ---------------------------------------------------------------------------

/// How a display line ends in one window -- GNU `enum line_wrap_method`
/// (src/dispextern.h), the `it->line_wrap` that `init_iterator` resolves once
/// per window+buffer pair (src/xdisp.c:3413-3426):
///
/// ```c
///   if (TRUNCATE != 0)
///     it->line_wrap = TRUNCATE;
///   if (base_face_id == DEFAULT_FACE_ID
///       && !it->w->hscroll
///       && (WINDOW_FULL_WIDTH_P (it->w)
///           || NILP (Vtruncate_partial_width_windows)
///           || (FIXNUMP (Vtruncate_partial_width_windows)
///               && (XFIXNUM (Vtruncate_partial_width_windows)
///                   <= WINDOW_TOTAL_COLS (it->w))))
///       && NILP (BVAR (current_buffer, truncate_lines)))
///     it->line_wrap = NILP (BVAR (current_buffer, word_wrap))
///       ? WINDOW_WRAP : WORD_WRAP;
/// ```
///
/// Every screen-line question downstream -- `vertical-motion`,
/// `beginning-of-visual-line`, `end-of-visual-line`, `next-line` /
/// `previous-line` under `line-move-visual`, `move-to-window-line`,
/// `count-screen-lines` -- is answered against this one value.
///
/// It is an enum rather than a `truncate: bool` on purpose.  A boolean can
/// spell only two of GNU's three methods, so a scanner taking one had no way
/// to represent "break at the last word boundary" and silently answered
/// `WindowWrap` instead; and "not truncated" read as a single bit made it easy
/// for the truncation half of the decision to be computed from the GLOBAL
/// `truncate-partial-width-windows` while its sibling `truncate-lines` was
/// read buffer-locally.  With the three methods in the type, a new consumer
/// must say what it does for `WordWrap`, and the value can only be produced by
/// the one function that reads every input the way GNU does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LineWrap {
    /// GNU `TRUNCATE`: the display line is the whole logical line; text past
    /// the right edge is not shown and never starts a new screen line.
    Truncate,
    /// GNU `WINDOW_WRAP`: continuation at the right edge, mid-word.
    WindowWrap,
    /// GNU `WORD_WRAP`: continuation at the last position on the row where a
    /// wrap is allowed (`char_can_wrap_before` after `char_can_wrap_after`,
    /// src/xdisp.c:577-617), falling back to `WindowWrap` when the row offers
    /// no such position.
    WordWrap,
}

/// GNU's `skip_invisible` gives ellipsis-bearing invisibility different
/// semantics depending on its WINDOW argument: display motion elides the
/// source and realizes an ellipsis, while `current-column`/`move-to-column`
/// pass nil and count the underlying source text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvisibleRunContext {
    DisplayMotion,
    ColumnScan,
}

/// Which of GNU's TWO screen-line engines answers a motion question.
///
/// `Fvertical_motion` is not one algorithm with a display switch inside it:
/// its body is an `if` over `noninteractive` choosing between two
/// implementations that share no code (`src/indent.c:2280-2287`):
///
/// ```c
///   if (noninteractive)
///     {
///       struct position pos;
///       pos = *vmotion (PT, PT_BYTE, XFIXNUM (lines), w);
///       SET_PT_BOTH (pos.bufpos, pos.bytepos);
///       it.vpos = pos.vpos;
///     }
///   else
///     { ... start_display / move_it_by_lines / move_it_in_display_line ... }
/// ```
///
/// The batch arm is `vmotion` -> `compute_motion` (`src/indent.c:1963-1964`,
/// `:1253-1254`).  Two things follow from that being a different program rather
/// than a different setting:
///
/// * `compute_motion` has **no word-wrap concept at all**.  Its only line-end
///   decision is truncate-or-continue at `width` (`src/indent.c:1474-1527`);
///   the identifier `word_wrap` does not occur anywhere in `src/indent.c`.
///   So `LineWrap::WordWrap` is not reachable from the batch engine.
/// * The `(COLS . LINES)` goal column is never applied: the `lcols` walk lives
///   inside the `else` (`src/indent.c:2528-2558`), so a batch
///   `vertical-motion` answers a cons argument using only its cdr.
///
/// Measured under GNU Emacs 31.0.90 over one 201-character line carrying a
/// single space at column 100, in an 80-column terminal:
///
/// ```text
///   emacs --batch        word-wrap nil -> rows 1 80 159      count-screen-lines 3
///                        word-wrap t   -> rows 1 80 159      count-screen-lines 3
///   emacs -nw in a pty   word-wrap nil -> rows 1 80 159      count-screen-lines 3
///                        word-wrap t   -> rows 1 80 102 181  count-screen-lines 4
/// ```
///
/// and, for the goal column, `(vertical-motion '(40 . 0))` from the start of a
/// long line answers point 1 under `--batch` and point 41 in a terminal.
///
/// This is a type rather than a condition spelled at each site because the two
/// engines are not interchangeable and their difference is invisible in a
/// value: ledger 191 gated the goal column on `noninteractive` correctly and
/// missed that the very same branch also decides whether `word-wrap` exists at
/// all, which made every batch `count-screen-lines` over a wrapped word answer
/// one screen line too many.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MotionEngine {
    /// GNU `vmotion` -> `compute_motion` (`src/indent.c:1963-1964`): the engine
    /// `Fvertical_motion` uses under `noninteractive`.
    ComputeMotion,
    /// GNU's display iterator (`start_display` / `move_it_by_lines` /
    /// `move_it_in_display_line`): the engine `Fvertical_motion` uses when a
    /// terminal or window system is live.
    DisplayIterator,
}

impl MotionEngine {
    /// The wrap method a NON-truncating display line uses under this engine.
    ///
    /// This is the ONLY producer of [`LineWrap::WordWrap`] in the port.
    /// `init_iterator` reaches `WORD_WRAP` from the buffer's `word-wrap`
    /// (`src/xdisp.c:3425-3426`), and `init_iterator` runs only in the
    /// interactive arm; `compute_motion` continues at `width` whatever the
    /// buffer asks for.
    pub fn continuation_wrap(self, word_wrap: bool) -> LineWrap {
        match self {
            Self::ComputeMotion => LineWrap::WindowWrap,
            Self::DisplayIterator if word_wrap => LineWrap::WordWrap,
            Self::DisplayIterator => LineWrap::WindowWrap,
        }
    }

    /// Whether `(COLS . LINES)`'s COLS is applied at all
    /// (`src/indent.c:2528-2558`, inside the interactive arm).
    pub(crate) fn honors_goal_column(self) -> bool {
        matches!(self, Self::DisplayIterator)
    }

    /// Whether realized display rows may answer the question.  GNU's batch
    /// engine walks buffer text and never consults a glyph matrix, so a
    /// retained redisplay snapshot is not an input to it.
    pub fn uses_display_rows(self) -> bool {
        matches!(self, Self::DisplayIterator)
    }
}

/// A settled display-row motion result, in source coordinates.
#[derive(Clone, Copy, Debug)]
pub struct MeasuredMotion {
    pub target: LispCharPos1,
    pub moved: i64,
}

/// One window's text-area geometry, in columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowGeometry {
    pub body_width: i64,
    pub hscroll: i64,
}

// ---------------------------------------------------------------------------
// Packed display glyphs (GNU dispextern.h:389,1973,2040-2050)
// ---------------------------------------------------------------------------

/// GNU's widest character code (`MAX_CHAR` domain used by packed glyphs).
const MAX_CHAR_CODE: i64 = 0x3F_FFFF;

/// A validated GNU packed display glyph (dispextern.h:389,1973,2040-2050).
///
/// The low 22 bits contain a character and the next 20 bits a face ID. This
/// immutable scalar owns no Lisp state and may be copied between mutators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
struct PackedDisplayGlyph(i64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
enum PackedDisplayGlyphError {
    #[error("packed display glyph exceeds the character and face domains")]
    OutOfRange,
}

impl PackedDisplayGlyph {
    const CHARACTER_BITS: u32 = 22;
    const CHARACTER_MASK: i64 = EmacsChar::MAX as i64;
    const FACE_ID_MAX: i64 = (1 << 20) - 1;
    const FACE_MASK: i64 = Self::FACE_ID_MAX << Self::CHARACTER_BITS;
    const MAX: i64 = Self::FACE_MASK | Self::CHARACTER_MASK;

    #[inline]
    fn character(self) -> Option<EmacsChar> {
        EmacsChar::from_code((self.0 & Self::CHARACTER_MASK) as u32)
    }
}

const _: () = {
    assert!(PackedDisplayGlyph::CHARACTER_MASK == (1 << PackedDisplayGlyph::CHARACTER_BITS) - 1);
    assert!(PackedDisplayGlyph::CHARACTER_MASK & PackedDisplayGlyph::FACE_MASK == 0);
    assert!(PackedDisplayGlyph::MAX <= Value::MOST_POSITIVE_FIXNUM);
    assert!(std::mem::size_of::<PackedDisplayGlyph>() == std::mem::size_of::<i64>());
};
static_assertions::assert_impl_all!(PackedDisplayGlyph: Send, Sync);

impl TryFrom<i64> for PackedDisplayGlyph {
    type Error = PackedDisplayGlyphError;

    #[inline]
    fn try_from(code: i64) -> Result<Self, Self::Error> {
        if (0..=Self::MAX).contains(&code) {
            Ok(Self(code))
        } else {
            Err(PackedDisplayGlyphError::OutOfRange)
        }
    }
}

/// Decode one valid GNU display glyph (dispextern.h:389,2040-2050).
/// Face IDs occupy 20 bits; packed characters occupy the low 22 bits.
/// Cons glyphs carry the same validated character and face domains separately.
#[inline]
pub fn display_glyph_character(value: Value) -> Option<EmacsChar> {
    match value.kind() {
        ValueKind::Fixnum(code) => PackedDisplayGlyph::try_from(code).ok()?.character(),
        ValueKind::Cons => {
            let code = value.cons_car().as_fixnum()?;
            let face = value.cons_cdr().as_fixnum()?;
            if !(0..=MAX_CHAR_CODE).contains(&code)
                || !(0..=PackedDisplayGlyph::FACE_ID_MAX).contains(&face)
            {
                return None;
            }
            EmacsChar::from_code(code as u32)
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Line-number display target
// ---------------------------------------------------------------------------

/// The selected window's line-number measurement, resolved by the display layer.
///
/// The edit layer owns the gutter metric but cannot inspect frames or window
/// geometry; a host query supplies the selected window's buffer and the frame
/// metrics the metric needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineNumberDisplayTarget {
    pub buffer: BufferId,
    pub char_width: i64,
    pub visible_lines: i64,
    pub window_start: LispCharPos1,
    /// Realized pixel width of the line-number field in the window's produced
    /// rows (GNU `it.lnum_pixel_width`); `None` when no redisplay has
    /// published one, in which case the nominal column width is used.
    pub displayed_pixel_width: Option<i64>,
}

// ---------------------------------------------------------------------------
// Line-number gutter metrics
// ---------------------------------------------------------------------------

/// Digit columns before the two display padding columns. GNU 31.1
/// `xdisp.c:maybe_produce_line_number` (25574-25605) reserves the largest
/// line number the window's row capacity can display, even beyond buffer end.
/// The display owner supplies that capacity and its actual window positions.
pub fn line_number_digit_width<'a>(
    buffer: &Buffer,
    vars: impl EditVariableRead<'a>,
    visible_lines: i64,
    window_start: LispCharPos1,
    window_point: EmacsBytePos,
    body_columns: i64,
) -> i64 {
    // Resolve locals, dynamic bindings and defaults through the existing
    // variable-read port, just as the layout buffer projection does.
    let value = |var: WindowLayoutVariable| vars.value_in_buffer(Some(buffer), var.sym_id());
    let mode = value(WindowLayoutVariable::DisplayLineNumbers)
        .and_then(|value| value.as_bare_symbol_name());
    let relative = mode.as_deref() == Some("relative");
    let visual = mode.as_deref() == Some("visual");
    let current_absolute = value(WindowLayoutVariable::DisplayLineNumbersCurrentAbsolute)
        .is_some_and(|value| value.is_truthy());
    let rows = visible_lines.max(1);
    let max_line = if (relative || visual) && !current_absolute {
        rows.saturating_sub(2)
    } else {
        // Cached boundary byte positions keep the common start-at-BEGV case
        // free of character-to-byte scans, including multibyte buffers.
        let start = if window_start.to_char_pos() > buffer.total_char_end_pos() {
            window_point
        } else if window_start == buffer.point_min_lisp_char_pos() {
            buffer.point_min_emacs_byte_pos()
        } else if window_start == buffer.point_max_lisp_char_pos() {
            buffer.point_max_emacs_byte_pos()
        } else if window_start == buffer.point_lisp_char_pos() {
            buffer.point_emacs_byte_pos()
        } else {
            buffer.lisp_pos_to_full_buffer_emacs_byte_pos(window_start)
        };
        let widen = value(WindowLayoutVariable::DisplayLineNumbersWiden)
            .is_some_and(|value| value.is_truthy());
        let offset = value(WindowLayoutVariable::DisplayLineNumbersOffset)
            .and_then(|value| value.as_fixnum())
            .unwrap_or(0);
        // GNU xdisp.c:25475-25485 chooses BEG for absolute offsets. The
        // getter also temporarily widens when window-start is outside BEGV/ZV
        // (indent.c:2119-2127); choosing the origin preserves restriction state.
        let whole = widen
            || (offset != 0 && !relative && !visual)
            || start < buffer.point_min_emacs_byte_pos()
            || start > buffer.point_max_emacs_byte_pos();
        let origin = if whole {
            EmacsBytePos::ZERO
        } else {
            buffer.point_min_emacs_byte_pos()
        };
        let end = if whole {
            buffer.total_emacs_byte_end_pos()
        } else {
            buffer.point_max_emacs_byte_pos()
        };
        let position = (if visual { window_point } else { start }).clamp(origin, end);
        (buffer.count_newlines_emacs_byte(origin, position) as i64)
            .saturating_add(rows)
            .saturating_sub(1)
    }
    .max(1);
    let digit_count = max_line.to_string().len() as i64;
    // GNU clips an explicit FIXNAT minimum before comparing it with the
    // natural width (xdisp.c:25553-25570). Zero is a valid explicit minimum.
    let min_width = value(WindowLayoutVariable::DisplayLineNumbersWidth)
        .and_then(|value| value.as_fixnum())
        .filter(|width| *width >= 0)
        .map(|width| width.clamp(1, body_columns.saturating_sub(7).max(1)))
        .unwrap_or(1);
    digit_count.max(min_width)
}

impl LineWrap {
    /// Whether a display line is a whole logical line.
    #[doc(hidden)]
    pub fn truncates(self) -> bool {
        matches!(self, Self::Truncate)
    }

    /// Whether a `(COLS . LINES)` goal past the row's content may stop at the
    /// row's own right EDGE -- the column a truncation `$` or continuation
    /// `\` covers -- or must stop at the last glyph the row drew.
    ///
    /// GNU decides this in `move_it_in_display_line`, which is the function
    /// `Fvertical_motion` calls for the goal (`src/indent.c:2540`) and is NOT
    /// the same function as the walk it wraps:
    ///
    /// ```c
    ///   if (it->line_wrap == WORD_WRAP && (op & MOVE_TO_X))
    ///     {
    ///       SAVE_IT (save_it, *it, save_data);
    ///       skip = move_it_in_display_line_to (it, to_charpos, to_x, op);
    ///       /* When word-wrap is on, TO_X may lie past the end of a wrapped
    ///          line.  Then it->current is the character on the next line, so
    ///          backtrack to the space before the wrap point.  */
    ///       if (skip == MOVE_LINE_CONTINUED)
    ///         {
    ///           int prev_x = max (it->current_x - 1, 0);
    ///           RESTORE_IT (it, &save_it, save_data);
    ///           move_it_in_display_line_to (it, -1, prev_x, MOVE_TO_X);
    ///         }
    ///     }
    ///   else
    ///     move_it_in_display_line_to (it, to_charpos, to_x, op);
    /// ```
    ///
    /// (`src/xdisp.c:10859-10888`).  So the WORD_WRAP difference is a
    /// backtrack in the CALLER, taken whenever the goal ran off the end of a
    /// continued row, and it does not depend on `wrap_it` at all.  Ledger 212
    /// residual 1 recorded a reading of `move_it_in_display_line_to`'s
    /// `it->line_wrap != WORD_WRAP || wrap_it.sp < 0` branch that its own
    /// measurement contradicted, and asked the next reader to start from the
    /// contradiction; this is where it goes.  A TRUNCATE row cannot reach the
    /// backtrack (it returns `MOVE_LINE_TRUNCATED`, and the wrapper is not
    /// entered anyway), and a row that ends at a newline or at ZV returns
    /// `MOVE_NEWLINE_OR_CR` / `MOVE_POS_MATCH_OR_ZV`, so only a CONTINUED row
    /// backs off -- which is exactly a row that carries a marker column.
    ///
    /// Measured, GNU Emacs 31.0.90, 80x24 pty, `truncate-lines' nil, ONE
    /// 300-character line of `x' with no wrap opportunity anywhere in it
    /// (`tmp/l216/wrapgoal-gnu-*.txt`), identical COLD and WARM:
    ///
    /// ```text
    ///   word-wrap nil   goal 78 -> 79   goal 79 -> 80   goal 80 -> 80
    ///   word-wrap t     goal 78 -> 79   goal 79 -> 80   goal 80 -> 79
    /// ```
    ///
    /// The two agree until the goal passes the row's edge, and only then does
    /// WORD_WRAP step back -- non-monotonically, which is the signature of a
    /// backtrack rather than of a different stop set.
    #[doc(hidden)]
    pub fn goal_stops_at_row_edge(self) -> bool {
        match self {
            Self::Truncate | Self::WindowWrap => true,
            Self::WordWrap => false,
        }
    }
}

// ---------------------------------------------------------------------------
// Character-cell metrics
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowBodyAxis {
    Width,
    Height,
}

/// Positive pixel metrics for one character cell.
///
/// Construction normalizes invalid backend/frame metrics at the boundary, so
/// body measurement never divides by zero, a negative value, or NaN.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowBodyCellSize {
    width: f32,
    height: f32,
}

impl WindowBodyCellSize {
    pub fn new(width: f32, height: f32) -> Self {
        Self {
            width: positive_or_one(width),
            height: positive_or_one(height),
        }
    }

    pub fn along(self, axis: WindowBodyAxis) -> f32 {
        match axis {
            WindowBodyAxis::Width => self.width,
            WindowBodyAxis::Height => self.height,
        }
    }

    /// GNU `FRAME_COLUMN_WIDTH` / `FRAME_LINE_HEIGHT` are ints. A fractional
    /// frame metric rounds to that column or line size before any multiply
    /// or divide (`src/frame.h` `FRAME_COLUMN_WIDTH`).
    pub fn along_whole_pixels(self, axis: WindowBodyAxis) -> i64 {
        let raw = self.along(axis);
        if raw.is_finite() && raw > 0.0 {
            raw.round().max(1.0) as i64
        } else {
            1
        }
    }
}

fn positive_or_one(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        1.0
    }
}

// ---------------------------------------------------------------------------
// Window margins and frame geometry hints
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowMargins {
    left: usize,
    right: usize,
}

impl WindowMargins {
    pub const ZERO: Self = Self { left: 0, right: 0 };

    pub const fn new(left: usize, right: usize) -> Self {
        Self { left, right }
    }

    pub const fn left(self) -> usize {
        self.left
    }

    pub const fn right(self) -> usize {
        self.right
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuiFrameGeometryHints {
    pub base_width: u32,
    pub base_height: u32,
    pub min_width: u32,
    pub min_height: u32,
    pub width_inc: u32,
    pub height_inc: u32,
}

/// GNU `FRAME_COLUMN_WIDTH` of a frame: its canonical cell width in whole
/// device pixels, 1 on a text terminal.
///
/// This type is the single source of the column-to-pixel conversion the
/// motion, auto-hscroll and line-number-gutter code share. GNU derives the
/// value once per frame; a bare `i64` allowed F1 and F2 (the clamped cursor x
/// used as an amount, and a gutter multiplied as columns) to type-check while
/// being pixels and columns at the same time. The value is non-zero by
/// construction, so no downstream division or multiplication can collapse the
/// grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameColumnWidth(std::num::NonZeroI64);

impl FrameColumnWidth {
    /// A whole-pixel cell width; zero and negative values clamp to one, GNU's
    /// floor for a terminal's single-column cell.
    pub fn new(px: i64) -> Self {
        Self(std::num::NonZeroI64::new(px.max(1)).expect("clamped to at least one pixel"))
    }

    /// The one place a frame's floating-point cell metric becomes
    /// `FRAME_COLUMN_WIDTH`: [`WindowBodyCellSize::along_whole_pixels`]'s
    /// whole-pixel rounding (`src/frame.h`).
    pub fn from_cell_size(cell: WindowBodyCellSize) -> Self {
        Self::new(cell.along_whole_pixels(WindowBodyAxis::Width))
    }

    /// `FRAME_COLUMN_WIDTH` from the frame's floating-point character width.
    pub fn from_char_width(char_width: f32) -> Self {
        Self::from_cell_size(WindowBodyCellSize::new(char_width, 1.0))
    }

    /// Pixels per canonical column.
    pub const fn px(self) -> i64 {
        self.0.get()
    }

    /// GNU `window_column_x` (`src/indent.c:2176-2186`): `col *
    /// FRAME_COLUMN_WIDTH + 0.5`, truncated toward zero by the `int` return.
    pub fn goal_x(self, col: f64) -> Option<GoalX> {
        GoalX::from_canonical_column(col, self)
    }
}

impl FrameColumnWidth {
    /// The pixel width of COLUMNS canonical columns (`cols * FRAME_COLUMN_WIDTH`).
    pub fn span(self, columns: TextColumns) -> i64 {
        i64::from(columns.0).saturating_mul(self.px())
    }
}

/// GNU `FRAME_LINE_HEIGHT` of a frame: its canonical line height in whole
/// device pixels, 1 on a text terminal.  The line counterpart of
/// [`FrameColumnWidth`], non-zero by construction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameLineHeight(std::num::NonZeroI64);

impl FrameLineHeight {
    /// [`WindowBodyCellSize::along_whole_pixels`]'s rounding of the frame's
    /// cell height, the one place it becomes `FRAME_LINE_HEIGHT`.
    pub fn from_cell_size(cell: WindowBodyCellSize) -> Self {
        let px = cell.along_whole_pixels(WindowBodyAxis::Height).max(1);
        Self(std::num::NonZeroI64::new(px).expect("clamped to at least one pixel"))
    }

    /// Pixels per canonical line.
    pub const fn px(self) -> i64 {
        self.0.get()
    }

    /// The pixel height of LINES canonical lines (`lines * FRAME_LINE_HEIGHT`).
    pub fn span(self, lines: TextLines) -> i64 {
        i64::from(lines.0).saturating_mul(self.px())
    }
}

/// A count of canonical text columns, as GNU's `FRAME_TEXT_COLS_TO_PIXEL_WIDTH`
/// takes; never a pixel width.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TextColumns(pub u32);

/// A count of canonical text lines, as GNU's `FRAME_TEXT_LINES_TO_PIXEL_HEIGHT`
/// takes; never a pixel height.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TextLines(pub u32);

/// A `vertical-motion` goal already converted to window-relative pixels.
///
/// GNU never carries the goal as a column through the motion walk:
///
/// ```c
/// /* src/indent.c:2176-2186 */
/// static int window_column_x (struct window *w, Lisp_Object window,
///                             double col, Lisp_Object column)
/// {
///   double x = col * FRAME_COLUMN_WIDTH (XFRAME (w->frame)) + 0.5;
///   if (! (INT_MIN <= x && x <= INT_MAX))
///     args_out_of_range (window, column);
///   return x;
/// }
/// ```
///
/// The fraction survives until that single `+ 0.5` rounding, so
/// `(vertical-motion (cons 12 1))` and `(vertical-motion (cons 12.11 1))` are
/// different goals. The field is private and
/// [`FrameColumnWidth::goal_x`] is the only constructor, so neither an
/// integer-column goal nor a bare pixel value can reappear on the motion path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GoalX(i64);

impl GoalX {
    /// GNU `window_column_x`: `col * FRAME_COLUMN_WIDTH + 0.5`, truncated
    /// toward zero by the `int` return.
    ///
    /// `None` when the result is outside the C `int` range (GNU signals
    /// `args-out-of-range`) or not finite. Private: a caller that already has
    /// pixels must pass a typed [`WindowX`] or [`LineX`], not re-enter through
    /// a fake width of one.
    fn from_canonical_column(col: f64, frame_column_width: FrameColumnWidth) -> Option<Self> {
        let x = col * frame_column_width.px() as f64 + 0.5;
        if !(f64::from(i32::MIN) <= x && x <= f64::from(i32::MAX)) {
            return None;
        }
        Some(Self(x.trunc() as i64))
    }

    /// The goal's window-relative pixel x.
    pub const fn px(self) -> i64 {
        self.0
    }
}

/// A WINDOW-relative x: pixels from the text area's left edge, as the desired
/// matrix produces it. This is the space of GNU `w->cursor.x` and of the
/// published `DisplayPointSnapshot::x` (line-number gutter included), and it
/// is CLAMPED to the window: a cursor past a truncated row's right edge sits
/// at that row's edge.
///
/// The trigger of `hscroll_window_tree` reads this coordinate
/// (src/xdisp.c:16745). The AMOUNT does not: it needs the unbounded
/// [`LineX`]. Keeping the two distinct is what makes that mistake a type
/// error instead of a wrong hscroll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowX(i64);

impl WindowX {
    pub const fn new(px: i64) -> Self {
        Self(px)
    }

    pub const fn px(self) -> i64 {
        self.0
    }
}

/// A LINE-relative x: pixels from the LOGICAL line start with no window
/// clamp. GNU's `it.current_x` under the infinite-width walk of STEP 7
/// (src/xdisp.c:16790-16824), with continuation widths accumulated and the
/// line-number gutter counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineX(i64);

impl LineX {
    pub const fn new(px: i64) -> Self {
        Self(px)
    }

    pub const fn px(self) -> i64 {
        self.0
    }
}

/// One measured-motion request: all coordinates are in the source buffer,
/// except the optional GNU window-relative goal, already in pixels. The
/// display resolver owns conversion to measured rows; the evaluator/EditHost
/// only fills it.
#[derive(Clone, Copy)]
pub struct MotionRequest {
    pub buffer: BufferId,
    pub window: Option<WindowId>,
    pub origin: LispCharPos1,
    pub rows: i64,
    /// GNU `to_x`'s canonical-column term, already converted by
    /// [`FrameColumnWidth::goal_x`].
    pub goal_x: Option<GoalX>,
    /// GNU `start_x`: the optional CUR-COL argument, converted by the same
    /// `window_column_x` rule (src/indent.c:2300-2304). With LINES = 0 a
    /// start at or before the goal makes GNU walk FORWARD from point instead
    /// of reseating at the screen line start (src/indent.c:2468-2473).
    pub start_x: Option<GoalX>,
    /// `FRAME_COLUMN_WIDTH` of the window's frame in pixels, 1 on a text
    /// terminal. The goal walk needs it to place the line-number gutter
    /// (`it.lnum_pixel_width`) in the same pixel space as the row stops.
    pub column_width_px: FrameColumnWidth,
}
