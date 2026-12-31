//! TTY rendering backend -- reads GlyphMatrix, outputs ANSI escape sequences.
//!
//! This implements a terminal display backend matching the approach of
//! GNU Emacs's term.c. It maintains two character grids (current and desired),
//! rasterizes `FrameDisplayState` into the desired grid, then diffs against
//! current to produce minimal ANSI output.
//!
//! Runs on the evaluator thread (single-threaded, no channel needed).

use neomacs_display_protocol::FrameFaceMap;
use neomacs_display_protocol::TerminalColor;
use neomacs_display_protocol::face::UnderlineStyle;
use neomacs_display_protocol::frame_chrome::FrameChromeContent;
use neomacs_display_protocol::frame_glyphs::{CursorStyle, GlyphRowRole};
use neomacs_display_protocol::glyph_matrix::*;
use neomacs_display_protocol::tty_capabilities::{
    ColorGround, TtyAttributeCapabilities, TtyAttributeExit, TtyFaceAppearance, TtyItalicRendition,
};
use neomacs_display_protocol::types::{DisplayWindowId, FaceId, Rect, ResolvedBidiDirection};

#[path = "diagnostic_knobs.rs"]
mod diagnostic_knobs;

#[path = "painter.rs"]
pub mod painter;

#[path = "damage.rs"]
pub mod damage;

#[path = "layers.rs"]
pub mod layers;

pub use layers::{TerminalCursorState, TtyOverlayLayer, TtyOverlayPlane, TtyOverlayRow};

// ---------------------------------------------------------------------------
// Cell attributes
// ---------------------------------------------------------------------------

pub use neomacs_display_protocol::terminal_attributes::CellAttrs;

// ---------------------------------------------------------------------------
// TtyCell
// ---------------------------------------------------------------------------

#[path = "cell.rs"]
mod cell;
use cell::{PackedCellAttrs, PackedTtyCellValue};
pub use cell::{TtyCell, TtyCellValue};
// Ephemeral named raster inputs; no new field is stored in TtyRif or TtyGrid.
#[derive(Debug)]
struct PackedScalarCell {
    ch: char,
    attrs: PackedCellAttrs,
    padding: bool,
    blank_erase: BlankErase,
}

#[derive(Debug)]
struct PackedClusterCell<'a> {
    ch: char,
    extenders: &'a str,
    attrs: PackedCellAttrs,
    padding: bool,
}

/// Provenance of the cursor advance caused by one logical terminal cell.
///
/// GNU plans redisplay in glyph columns even when the terminal later advances
/// by a different amount. Keeping that distinction in the cell type lets the
/// planner retain GNU's cursor-contiguous write spans where absolute cursor
/// moves would otherwise change the physical result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TerminalAdvance {
    /// An ASCII scalar with no extenders: exactly one terminal column.
    OneColumn,
    /// Unicode width or cluster layout is resolved by the terminal emulator.
    TerminalResolved,
}

impl TerminalAdvance {
    const fn for_scalar(ch: char, padding: bool) -> Self {
        if ch.is_ascii() && !padding {
            Self::OneColumn
        } else {
            Self::TerminalResolved
        }
    }
}

/// Logical erase eligibility of one cell.
///
/// This is separate from [`CellMaterialization`]: `DefaultFace` says an EL
/// operation is semantically allowed, while materialization records whether
/// the real terminal cell was most recently erased or written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlankErase {
    /// A default-face space: GNU may omit it from the logical row tail.
    DefaultFace,
    /// Nonblank content or a space carrying non-default logical face identity.
    Explicit,
}

/// Physical provenance of a terminal cell.
///
/// This is deliberately an enum rather than an `explicit_space` flag: every
/// cell has exactly one physical state, and new planner operations must choose
/// one exhaustively when they update the screen model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CellMaterialization {
    /// The terminal created this cell by clearing/erasing the row.
    Erased,
    /// A glyph (including an ordinary space glyph) was written here.
    Written,
}

/// The frame-matrix owner whose row is currently being projected.
///
/// GNU composes leaf matrices in tree order, so a blank cell belongs to the
/// leaf that writes it; it never inherits a face from an earlier overlapping
/// leaf.  Keeping frame chrome and leaf windows as disjoint variants prevents
/// callers from accidentally using a window-owned face fill for frame chrome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TtyGlyphRowOwner {
    FrameChrome,
    Window(DisplayWindowId),
}

/// A half-open rectangle in terminal-cell coordinates.
///
/// The display protocol deliberately remains pixel-based because GUI and TTY
/// consume the same sealed presentation.  Projecting bounds and clips once
/// into this type makes it impossible to compare a cell coordinate directly
/// with an unprojected pixel coordinate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TtyCellRect {
    left: i64,
    top: i64,
    right: i64,
    bottom: i64,
}

impl TtyCellRect {
    fn project(bounds: Rect, char_width: f32, char_height: f32) -> Self {
        let char_width = char_width.max(1.0);
        let char_height = char_height.max(1.0);
        let left = (bounds.x / char_width).round() as i64;
        let top = (bounds.y / char_height).round() as i64;
        let width = (bounds.width / char_width).ceil().max(0.0) as i64;
        let height = (bounds.height / char_height).ceil().max(0.0) as i64;
        Self {
            left,
            top,
            right: left.saturating_add(width),
            bottom: top.saturating_add(height),
        }
    }

    fn intersection(self, other: Self) -> Option<Self> {
        let intersection = Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        };
        (intersection.left < intersection.right && intersection.top < intersection.bottom)
            .then_some(intersection)
    }

    fn translated(self, col: i64, row: i64) -> Self {
        Self {
            left: self.left.saturating_add(col),
            top: self.top.saturating_add(row),
            right: self.right.saturating_add(col),
            bottom: self.bottom.saturating_add(row),
        }
    }

    fn contains(self, col: i64, row: i64) -> bool {
        col >= self.left && col < self.right && row >= self.top && row < self.bottom
    }

    fn contains_row(self, row: i64) -> bool {
        row >= self.top && row < self.bottom
    }

    fn width(self) -> usize {
        usize::try_from(self.right.saturating_sub(self.left)).unwrap_or(usize::MAX)
    }

    fn height(self) -> usize {
        usize::try_from(self.bottom.saturating_sub(self.top)).unwrap_or(usize::MAX)
    }
}

fn projected_face_fill_rect(
    fill: &FaceFillItem,
    char_width: f32,
    char_height: f32,
) -> Option<TtyCellRect> {
    let bounds = TtyCellRect::project(fill.bounds, char_width, char_height);
    match fill.clip_rect {
        Some(clip) => bounds.intersection(TtyCellRect::project(clip, char_width, char_height)),
        None => (bounds.left < bounds.right && bounds.top < bounds.bottom).then_some(bounds),
    }
}

// ---------------------------------------------------------------------------
// TtyGrid
// ---------------------------------------------------------------------------

/// Terminal character grid.
#[derive(Clone, Debug)]
pub struct TtyGrid {
    pub width: usize,
    pub height: usize,
    pub cells: Vec<TtyCell>,
    /// Rows written through `set`/`set_cluster` this frame. Reset by `clear`.
    /// Together with `row_carried` this proves a row identical to the screen:
    /// a carried, unwritten row was copied verbatim from the current grid and
    /// then never touched by any painter.
    row_written: Vec<bool>,
    /// Rows carried verbatim from the previous frame's grid (the
    /// `RowDamage::Reused` fast path) instead of being re-rasterized.
    row_carried: Vec<bool>,
}

impl TtyGrid {
    pub fn new(width: usize, height: usize) -> Self {
        let cells = vec![TtyCell::default(); width * height];
        Self {
            width,
            height,
            cells,
            row_written: vec![false; height],
            row_carried: vec![false; height],
        }
    }

    /// Clear all cells to spaces with the given background color.
    pub fn clear(&mut self, bg: Option<TerminalColor>) {
        let blank = TtyCell::new(TtyCellValue {
            ch: ' ',
            attrs: CellAttrs {
                bg,
                ..CellAttrs::default()
            },
            blank_erase: BlankErase::DefaultFace,
            materialization: CellMaterialization::Erased,
            padding: false,
            extenders: None,
            terminal_advance: TerminalAdvance::OneColumn,
        });
        for cell in &mut self.cells {
            *cell = blank.clone();
        }
        self.row_written.iter_mut().for_each(|w| *w = false);
        self.row_carried.iter_mut().for_each(|c| *c = false);
    }

    /// Whether this row is PROVABLY identical to the previous frame's grid:
    /// carried verbatim from it and never subsequently written by any
    /// painter. The planner may skip such rows without comparing cells.
    pub fn row_provably_unchanged(&self, row: usize) -> bool {
        self.row_carried.get(row).copied().unwrap_or(false)
            && !self.row_written.get(row).copied().unwrap_or(true)
    }

    /// Copy `[col, col+len)` of `row` verbatim from `source` (the previous
    /// frame's grid) and mark the row carried. Does NOT mark it written —
    /// carries are invisible to the write tracking so a later real painter
    /// on the same row cancels the provably-unchanged claim, not the copy.
    /// Returns false (copying nothing) when out of bounds or shape-mismatched.
    pub fn carry_row_span_from(
        &mut self,
        source: &TtyGrid,
        row: usize,
        col: usize,
        len: usize,
    ) -> bool {
        if self.width != source.width
            || self.height != source.height
            || row >= self.height
            || col.saturating_add(len) > self.width
        {
            return false;
        }
        let start = row * self.width + col;
        self.cells[start..start + len].clone_from_slice(&source.cells[start..start + len]);
        if let Some(flag) = self.row_carried.get_mut(row) {
            *flag = true;
        }
        true
    }

    /// Set a cell at (row, col). No-op if out of bounds.
    pub fn set(&mut self, row: usize, col: usize, ch: char, attrs: CellAttrs, padding: bool) {
        let blank_erase = if ch == ' ' && !padding {
            BlankErase::DefaultFace
        } else {
            BlankErase::Explicit
        };
        self.set_with_blank_erase(row, col, ch, attrs, padding, blank_erase);
    }

    fn set_with_blank_erase(
        &mut self,
        row: usize,
        col: usize,
        ch: char,
        attrs: CellAttrs,
        padding: bool,
        blank_erase: BlankErase,
    ) {
        if row < self.height && col < self.width {
            if let Some(written) = self.row_written.get_mut(row) {
                *written = true;
            }
            if !padding {
                self.neutralize_overwrite(row, col);
            }
            let idx = row * self.width + col;
            self.cells[idx] = TtyCell::new(TtyCellValue {
                ch,
                attrs,
                blank_erase,
                materialization: CellMaterialization::Written,
                padding,
                extenders: None,
                terminal_advance: TerminalAdvance::for_scalar(ch, padding),
            });
        }
    }

    /// Same ordered scalar write/neutralization, with attributes already encoded.
    #[inline]
    fn set_packed(&mut self, row: usize, col: usize, value: PackedTtyCellValue) {
        if row < self.height && col < self.width {
            if let Some(written) = self.row_written.get_mut(row) {
                *written = true;
            }
            if !value.padding {
                self.neutralize_overwrite(row, col);
            }
            self.cells[row * self.width + col] = TtyCell::from_packed(value);
        }
    }

    fn set_packed_cluster(&mut self, row: usize, col: usize, value: PackedClusterCell<'_>) {
        if row < self.height && col < self.width {
            if let Some(written) = self.row_written.get_mut(row) {
                *written = true;
            }
            let idx = row * self.width + col;
            let extenders = if value.extenders.is_empty() {
                None
            } else {
                Some(Box::<str>::from(value.extenders))
            };
            if !value.padding {
                self.neutralize_overwrite(row, col);
            }
            self.cells[idx] = TtyCell::from_packed(PackedTtyCellValue {
                ch: value.ch,
                attrs: value.attrs,
                blank_erase: BlankErase::Explicit,
                materialization: CellMaterialization::Written,
                padding: value.padding,
                extenders,
                terminal_advance: TerminalAdvance::TerminalResolved,
            });
        }
    }

    /// Copy a contiguous overlay span (`cells`) into `(row, col..col + len)`,
    /// neutralizing any root wide-character pairs straddling the left or right
    /// edges of the span BEFORE writing the overlay cells. Doing boundary
    /// neutralization up front prevents stale destination padding inside the
    /// span from clobbering the overlay's own newly written wide glyphs.
    pub(super) fn write_overlay_span(&mut self, row: usize, col: usize, cells: &[TtyCell]) {
        if row >= self.height || col >= self.width || cells.is_empty() {
            return;
        }
        let len = cells.len().min(self.width - col);
        if len == 0 {
            return;
        }
        if let Some(written) = self.row_written.get_mut(row) {
            *written = true;
        }
        self.neutralize_overwrite(row, col);
        if len > 1 {
            self.neutralize_overwrite(row, col + len - 1);
        }
        let row_start = row * self.width + col;
        for (offset, cell) in cells[..len].iter().enumerate() {
            let mut copied = cell.clone();
            copied.set_materialization(CellMaterialization::Written);
            self.cells[row_start + offset] = copied;
        }
    }

    /// GNU's neutralize_wide_char (dispnew.c): overwriting one half of a
    /// wide base+padding pair must space-fill the surviving half, or the
    /// terminal blanks it while the model keeps it — a divergence no later
    /// diff can see. Called before every non-padding single-cell write
    /// (child borders, frame-rect clears, face fills, menus); a padding
    /// write needs no neutralization because its base was written
    /// immediately before it and already cleaned both sides.
    fn neutralize_overwrite(&mut self, row: usize, col: usize) {
        let row_start = row * self.width;
        let blank = |cell: &mut TtyCell| {
            cell.set_ch(' ');
            cell.set_blank_erase(BlankErase::Explicit);
            cell.set_materialization(CellMaterialization::Written);
            cell.set_padding(false);
            cell.set_extenders(None);
            cell.set_terminal_advance(TerminalAdvance::OneColumn);
        };
        // The old cell is a padding half: blank leftward through its base.
        if self.cells[row_start + col].padding() {
            let mut base = col;
            while base > 0 && self.cells[row_start + base].padding() {
                base -= 1;
            }
            for cell in &mut self.cells[row_start + base..row_start + col] {
                blank(cell);
            }
        }
        // Any padding run to the right belonged to the overwritten cell's
        // pair (a padding cell is always preceded by base-or-padding):
        // blank the orphans.
        for offset in col + 1..self.width {
            if !self.cells[row_start + offset].padding() {
                break;
            }
            blank(&mut self.cells[row_start + offset]);
        }
    }

    /// Set a cluster cell at (row, col): a base character `ch` plus
    /// `extenders` (combining marks / ZWJ sequence) to be emitted in
    /// the same terminal cell. No-op if out of bounds.
    pub fn set_cluster(
        &mut self,
        row: usize,
        col: usize,
        ch: char,
        extenders: &str,
        attrs: CellAttrs,
        padding: bool,
    ) {
        if row < self.height && col < self.width {
            if let Some(written) = self.row_written.get_mut(row) {
                *written = true;
            }
            let idx = row * self.width + col;
            let ext = if extenders.is_empty() {
                None
            } else {
                Some(Box::<str>::from(extenders))
            };
            if !padding {
                self.neutralize_overwrite(row, col);
            }
            self.cells[idx] = TtyCell::new(TtyCellValue {
                ch,
                attrs,
                blank_erase: BlankErase::Explicit,
                materialization: CellMaterialization::Written,
                padding,
                extenders: ext,
                terminal_advance: TerminalAdvance::TerminalResolved,
            });
        }
    }

    /// Resize the grid, filling new cells with blanks.
    pub fn resize(&mut self, width: usize, height: usize) {
        self.width = width;
        self.height = height;
        self.cells.resize(width * height, TtyCell::default());
        self.row_written = vec![false; height];
        self.row_carried = vec![false; height];
    }
}

// ---------------------------------------------------------------------------
// TtyRif
// ---------------------------------------------------------------------------

/// TTY Redisplay Interface implementation.
///
/// Usage pattern:
/// 1. `rasterize(&state)` -- convert FrameDisplayState into the desired grid
/// 2. `diff_and_render()` -- diff desired vs current, emit ANSI sequences
/// 3. `take_output()` -- get the buffered bytes to write to stdout
#[derive(Clone)]
pub struct TtyRif {
    /// What is currently displayed on the terminal.
    current: TtyGrid,
    /// What we want to display.
    desired: TtyGrid,
    /// Buffered output bytes (ANSI sequences).
    output: Vec<u8>,
    /// Hardware cursor state after compositing the frame and active overlays.
    cursor: TerminalCursorState,
    /// Lisp `visible-cursor' as of this frame: GNU `tty_show_cursor` follows
    /// the entry's `ve` with its `vs` only when it is non-nil
    /// (src/term.c:362-372).  Its C default is 1.
    very_visible_cursor: bool,
    /// What this session has told the terminal about its cursor shape
    /// (DECSCUSR), which is terminal state, not screen state: a redraw or a
    /// resize does not undo it.
    terminal_cursor_shape: TerminalCursorShapeMemory,
    /// Face lookup table (face_id -> Face).
    faces: FrameFaceMap,
    /// The default face's realized terminal background.
    default_bg: Option<TerminalColor>,
    /// The default face's realized terminal foreground.
    default_fg: Option<TerminalColor>,
    /// What the connected terminal can do; see [`TermCaps`].
    caps: TermCaps,
    /// Accounting for the most recent encoded frame.
    frame_stats: TtyFrameStats,
    /// Semantic scroll seed for the next diff: the layout engine's own
    /// verdict that rows shifted by this many lines (from
    /// RowDamage::ReusedShifted; TTY char metrics are 1x1, so the pixel
    /// dvpos IS the line delta). Only a SEED: detect_scroll verifies the
    /// hinted delta cell-by-cell before trusting it and falls back to hash
    /// voting, because the hint's coverage is narrower than the grid diff
    /// (selected window only, forward scroll only, invalid under
    /// overlapping child frames).
    scroll_seed: Option<isize>,
    /// Force the next render to repaint every terminal cell.
    force_full_render: bool,
    /// Resize invalidates physical wrap history as well as the cell matrices.
    pending_physical_clear: PendingPhysicalClear,
    /// P3.5 stage-B knobs and what they remember between frames.
    damage: damage::DamageState,
    /// Layered overlays (`ChildFrame < Tooltip < Menu`) composited over the
    /// root frame matrix before the single terminal writer runs.
    overlays: layers::TtyOverlayStack,
    /// Reused scratch grid for rasterizing [`layers::TtyOverlayLayer::ChildFrame`]
    /// planes without allocating a terminal-sized grid on every redisplay.
    child_scratch: Option<TtyGrid>,
}

/// Physical terminal obligation owned by one RIF and observed by its output
/// owner. This copied value holds no Lisp roots or shared mutable state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use = "the output owner must preserve the physical-clear obligation"]
pub enum PendingPhysicalClear {
    None,
    AfterResize,
}

const _: () = assert!(std::mem::size_of::<PendingPhysicalClear>() == 1);
const _: fn() = || {
    fn require_copy_send_sync<T: Copy + Send + Sync>() {}
    require_copy_send_sync::<PendingPhysicalClear>();
};

fn terminal_cursor_cell(x: f32, y: f32, char_width: f32, char_height: f32) -> (u16, u16) {
    let char_width = char_width.max(1.0);
    let char_height = char_height.max(1.0);
    ((x / char_width) as u16, (y / char_height) as u16)
}

/// Terminal capabilities the update PLANNER is allowed to rely on.
///
/// Constructed once by the frontend from the terminal environment and handed
/// to [`TtyRif`]; the planner never proposes an operation the terminal
/// cannot execute, which keeps the encoder total (every planned op always
/// encodes). Defaults are the capabilities of every modern terminal;
/// synchronized output is additionally safe to over-claim (an unknown DEC
/// private mode is ignored), while scroll regions are not (a terminal
/// without DECSTBM would delete lines down to the screen bottom), hence the
/// split.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TermCaps {
    /// How output behaves at the physical right margin.  GNU keeps `am' and
    /// `xn' distinct because they produce different cursor states: ordinary
    /// autowrap advances logically, while magic wrap first enters a phantom
    /// column that must be normalized with CRLF.
    pub right_margin: RightMarginBehavior,
    /// How region scrolls may be encoded, or `None` to refuse them. The
    /// method is chosen here, at capability time, and carried inside the
    /// planned op, so the encoder never consults a capability it might
    /// disagree with (the SU/SD-on-vt220 trap: `cs` attests DECSTBM but
    /// says nothing about CSI S/T).
    pub scroll_region: Option<RegionScrollMethod>,
    /// Parameterized insert/delete character (ANSI ICH/DCH): in-line
    /// horizontal shifts for the typing-echo case. True only when the
    /// terminfo entry's own insert/delete strings ARE the ANSI forms the
    /// encoder emits, not merely present (tvi955 has `ic`, but it is not
    /// `ESC[@`).
    pub insert_delete_char: bool,
    /// How GNU's row updater must materialize trailing default-face blanks.
    /// This combines termcap `in` (spaces must be written) with the exact
    /// ANSI `ce` capability the encoder supports, so the planner cannot
    /// accidentally claim both mutually exclusive paths.
    pub blank_tail: BlankTailMethod,
    /// DECSET 2026 synchronized-output bracketing.
    pub synchronized_output: bool,
}

impl Default for TermCaps {
    /// The capabilities of every modern terminal emulator; used directly by
    /// tests and by callers that already know the terminal. Real TTY startup
    /// resolves from terminfo instead, and unreadable terminfo falls back to
    /// [`TermCaps::unknown_terminal`], not to this.
    fn default() -> Self {
        Self {
            right_margin: RightMarginBehavior::MagicWrap,
            scroll_region: Some(RegionScrollMethod::DeleteInsertLines),
            insert_delete_char: true,
            blank_tail: BlankTailMethod::EraseToEol {
                back_color_erase: true,
            },
            synchronized_output: true,
        }
    }
}

impl TermCaps {
    /// The safe floor for a terminal we know nothing about (unset TERM,
    /// unreadable terminfo): refuse every optimization whose bytes an
    /// arbitrary terminal may not implement, keep only synchronized output,
    /// which is spec-safe to over-claim (an unknown DEC private mode is
    /// ignored). Costs nothing but bytes: every refusal falls back to the
    /// ordinary write path.
    pub fn unknown_terminal() -> Self {
        Self {
            right_margin: RightMarginBehavior::NoAutoWrap,
            scroll_region: None,
            insert_delete_char: false,
            blank_tail: BlankTailMethod::WriteSpaces,
            synchronized_output: true,
        }
    }
}

/// GNU's closed set of right-margin terminal behaviors (`am' / `xn').
///
/// Keeping this as one enum prevents an impossible capability combination
/// such as magic wrap without autowrap and makes the encoder handle every
/// cursor transition exhaustively.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RightMarginBehavior {
    /// Neither termcap `am' nor `xn': output remains in the last column.
    NoAutoWrap,
    /// Termcap `am' without `xn': GNU advances its logical cursor directly to
    /// column zero of the next row.
    AutoWrap,
    /// Termcap `xn': the terminal has a phantom right-margin state, which GNU
    /// resolves with CRLF in `cmcheckmagic'.
    MagicWrap,
}

/// How trailing default-face blanks are put on the terminal.
///
/// GNU derives this choice from `must_write_spaces` (`tgetflag ("in")`) and
/// clear-to-EOL support.  Keeping it closed makes the row planner handle the
/// two behaviors exhaustively instead of coordinating independent booleans.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlankTailMethod {
    /// The terminal requires real space glyphs, or Neomacs cannot encode its
    /// clear-to-EOL capability.
    WriteSpaces,
    /// ANSI EL (`ESC[K`) may replace a uniform blank tail.  BCE records
    /// whether EL uses the active SGR background for colored blank tails.
    EraseToEol { back_color_erase: bool },
}

impl BlankTailMethod {
    fn can_erase(self, background: Option<TerminalColor>) -> bool {
        match self {
            Self::WriteSpaces => false,
            Self::EraseToEol { back_color_erase } => background.is_none() || back_color_erase,
        }
    }
}

/// GNU's effective `glyph_row::used[TEXT_AREA]` after `write_row` trims the
/// default-face blank suffix.
///
/// This is a logical glyph-grid length, not the terminal emulator's observed
/// cursor advance.  Keeping it as a distinct type prevents Unicode-width
/// disagreement from leaking into the decision to erase an old row tail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct LogicalRowLength(usize);

impl LogicalRowLength {
    fn from_cells(cells: &[TtyCell], blank_tail: BlankTailMethod) -> Self {
        let length = match uniform_erasable_tail(cells, 0) {
            Some((split, bg)) if blank_tail.can_erase(bg) => split,
            _ => cells.len(),
        };
        Self(length)
    }

    fn tail_update_to(self, desired: Self) -> LogicalTailUpdate {
        if self > desired {
            LogicalTailUpdate::EraseFrom(desired)
        } else {
            LogicalTailUpdate::Preserve
        }
    }

    const fn as_usize(self) -> usize {
        self.0
    }
}

/// The exhaustive tail decision from GNU's old/new logical row lengths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LogicalTailUpdate {
    /// Equal-length and growing rows do not erase their physical tail.
    Preserve,
    /// A shrinking logical row clears from its new effective end.
    EraseFrom(LogicalRowLength),
}

/// How a region scroll is put on the wire. Chosen at capability-resolution
/// time from what the terminfo entry actually attests, in the order GNU
/// `tty_ins_del_lines` tries its capabilities (src/term.c:1041-1092), and
/// carried in the planned op — the encoder is total over this enum.
///
/// GNU never scrolls with SU/SD (`indn`/`rin`): it deletes or inserts
/// lines at the cursor row inside the scroll region.  Emitting CSI S/T
/// instead was not a visible difference on a modern emulator, but it is a
/// different control repertoire -- the pinned pyte 0.8.2 of the TTY
/// differential harness implements DL/IL and not SU/SD, so every region
/// scroll (the `invisible` scene's hidden lines) left the shifted rows
/// stale in its legacy frames while GNU's deletes replayed exactly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionScrollMethod {
    /// DECSTBM + cursor to the region's top row + one parameterized DL/IL
    /// (`CSI n M` / `CSI n L`): GNU's first choice, termcap `DL`/`AL`
    /// (`TS_del_multi_lines`/`TS_ins_multi_lines`, src/term.c:4524,4539).
    DeleteInsertLines,
    /// DECSTBM + cursor to the region's top row + n single-line DL/IL
    /// (`CSI M` / `CSI L`): GNU's second choice, termcap `dl`/`al`
    /// (`TS_del_line`/`TS_ins_line`, src/term.c:4523,4538).
    DeleteInsertLine,
    /// DECSTBM + cursor to the region edge + n single-line index/reverse
    /// index controls (IND `ESC D` / RI `ESC M`) — GNU term.c's
    /// `tty_ins_del_lines` last fallback (`TS_fwd_scroll`/`TS_rev_scroll`),
    /// the form every vt100-class entry attests via `cs` + `sr`.
    Index,
}

/// Vertical scroll direction and magnitude. Zero is unrepresentable: a
/// "scroll by nothing" cannot be planned, encoded, or replayed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScrollDir {
    /// Content moves up (the viewport scrolled down through the buffer).
    Up(std::num::NonZeroU16),
    /// Content moves down.
    Down(std::num::NonZeroU16),
}

/// One planned terminal-update operation.
///
/// The planner (grid diff) decides WHAT changes; [`TtyRif::encode_ops`] is
/// the single place deciding HOW (escape selection, SGR dedup) and the
/// single place producing bytes — which also makes per-frame byte
/// accounting a fold over the op stream. Golden tests can assert on the
/// plan structurally instead of pattern-matching escape strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TermOp {
    /// Scroll grid rows `top..=bottom`: encoded as one balanced
    /// DECSTBM + scroll + reset sequence, so an unbalanced region cannot be
    /// expressed. The wire form is the capability-resolved `method`.
    ScrollRows {
        top: u16,
        bottom: u16,
        dir: ScrollDir,
        method: RegionScrollMethod,
    },
    /// Move the cursor and rewrite desired cells `start..end` of `row`.
    WriteRun { row: u16, start: u16, end: u16 },
    /// Erase from `from` to the physical end of `row` (ESC[K), filling with
    /// `bg` via back-color-erase. Plannable only when every desired cell of
    /// that tail is an erasable blank of that background — see
    /// `erasable_blank` for what "erasable" excludes and why.
    EraseToEol {
        row: u16,
        from: u16,
        bg: Option<TerminalColor>,
    },
    /// Shift the tail of `row` right by `count` from column `at` (ICH,
    /// ESC[n@): the typing-echo case. The planner replays the shift on the
    /// screen model and poisons the opened gap, so the ordinary span diff
    /// writes exactly the inserted cells; the terminal's pushed-off tail
    /// matches the model's dropped tail by the planner's full-suffix
    /// equality check.
    InsertCells {
        row: u16,
        at: u16,
        count: std::num::NonZeroU16,
    },
    /// Shift the tail of `row` left by `count` at column `at` (DCH,
    /// ESC[nP) — the in-line deletion case. The revealed right-edge cells
    /// are poisoned in the model and repainted by the span diff.
    DeleteCells {
        row: u16,
        at: u16,
        count: std::num::NonZeroU16,
    },
}

/// What the encoder knows about the terminal's logical cursor while folding a
/// typed operation stream.
///
/// This is deliberately local to one frame update.  The first content op is
/// addressed absolutely; after that, GNU-compatible right-margin transitions
/// can carry cursor provenance between adjacent row operations.  A raw pair
/// of row/column integers could accidentally represent the phantom column as
/// an ordinary address, whereas this enum makes that state explicit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EncodedCursorState {
    Unknown,
    At { row: u16, col: u16 },
    RightMargin { row: u16 },
}

impl EncodedCursorState {
    fn move_to(&mut self, output: &mut Vec<u8>, row: u16, col: u16) {
        if *self != (Self::At { row, col }) {
            write_cursor_goto(output, row + 1, col + 1);
            *self = Self::At { row, col };
        }
    }

    fn finish_write(
        &mut self,
        output: &mut Vec<u8>,
        row: u16,
        end: u16,
        width: u16,
        height: u16,
        right_margin: RightMarginBehavior,
    ) {
        if end < width {
            *self = Self::At { row, col: end };
            return;
        }

        debug_assert_eq!(end, width, "a terminal write run must stay within its row");
        let Some(next_row) = row.checked_add(1).filter(|next| *next < height) else {
            *self = Self::RightMargin { row };
            return;
        };

        match right_margin {
            RightMarginBehavior::NoAutoWrap => {
                *self = Self::At {
                    row,
                    col: width.saturating_sub(1),
                };
            }
            RightMarginBehavior::AutoWrap => {
                *self = Self::At {
                    row: next_row,
                    col: 0,
                };
            }
            RightMarginBehavior::MagicWrap => {
                // GNU cmcheckmagic: leave the terminal in a known state after
                // its phantom right-margin column.  Besides cursor placement,
                // this retains real soft-wrap provenance when the terminal's
                // Unicode width differs from Emacs's logical glyph width.
                output.extend_from_slice(b"\r\n");
                *self = Self::At {
                    row: next_row,
                    col: 0,
                };
            }
        }
    }
}

/// Byte/op accounting for the most recent frame, folded during encoding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TtyFrameStats {
    pub scroll_ops: u32,
    pub write_runs: u32,
    pub erase_ops: u32,
    pub cells_written: u32,
    pub bytes: u32,
    /// Layout's semantic scroll hint was verified against real cell
    /// content and used (skipping delta voting).
    pub scroll_seed_accepted: u32,
    /// The hint was present but failed cell verification (stale or
    /// conflicting); the voting fallback ran instead.
    pub scroll_seed_rejected: u32,
    /// The frame was a damage frame (`NEOMACS_TTY_DAMAGE`): only the rows
    /// whose painters changed were rasterized and planned.
    pub damage_frame: bool,
    /// Rows rasterized and planned: every row for a full frame.
    pub rows_repainted: u32,
    /// Why the frame was full under `NEOMACS_TTY_DAMAGE=on`/`verify`.
    pub full_reason: Option<damage::TtyFullFrameReason>,
    /// Scroll detection reused this many screen-model row signatures (B3).
    pub row_signatures_reused: u32,
    /// `NEOMACS_TTY_DAMAGE=verify`: this frame's comparison (`frames` is 1
    /// when the frame was verified).
    pub verify: damage::TtyDamageVerifyTotals,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalCursorShape {
    Block,
    Underline,
    Bar,
}

/// What the terminal's cursor shape is, as far as this session has set it.
///
/// GNU never sets a cursor shape on a text terminal -- term.c emits no
/// DECSCUSR, and `cursor-type' is a window-system property there -- so the
/// default `box' cursor must leave the terminal's own configured cursor
/// alone (the ttykey differential scenes recorded GNU's cursor as the
/// terminal default at every checkpoint while this port wrote `CSI 2 SP q`,
/// a steady block, at session start and after every redraw).  A bar or
/// underline cursor is a neomacs
/// addition beyond GNU; once one has been set, going back to `box' restores
/// the terminal's default with DECSCUSR 0 rather than imposing a steady block.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TerminalCursorShapeMemory {
    /// The shape last set, `None` when unknown (never set, or forgotten by a
    /// redraw: the terminal may have been reset underneath).
    last_set: Option<TerminalCursorShape>,
    /// Whether this session ever set a shape other than the default: only
    /// then can a `box' cursor have something to restore.
    touched: bool,
}

impl TerminalCursorShapeMemory {
    /// The DECSCUSR parameter a frame must write so the terminal shows
    /// `wanted`, or `None` when nothing is to be written.  `resend` re-sends
    /// a non-default shape even when it is already set (the non-silent
    /// framing, which writes its cursor every frame).
    pub(crate) fn control_for(self, wanted: TerminalCursorShape, resend: bool) -> Option<u8> {
        match wanted {
            TerminalCursorShape::Block => {
                let set_elsewhere = match self.last_set {
                    Some(TerminalCursorShape::Block) => false,
                    Some(_) => true,
                    None => self.touched,
                };
                set_elsewhere.then_some(0)
            }
            TerminalCursorShape::Underline => {
                (resend || self.last_set != Some(wanted)).then_some(4)
            }
            TerminalCursorShape::Bar => (resend || self.last_set != Some(wanted)).then_some(6),
        }
    }

    /// Record that `wanted` was written (as the control from
    /// [`Self::control_for`]).
    pub(crate) fn note_written(&mut self, wanted: TerminalCursorShape) {
        if wanted != TerminalCursorShape::Block {
            self.touched = true;
        }
        self.last_set = Some(wanted);
    }

    /// A redraw or resize repaints the screen, not the terminal's cursor
    /// shape; but another program may have reset it meanwhile, so what is
    /// set becomes unknown while the knowledge that something was set stays.
    pub(crate) fn forget_after_redraw(&mut self) {
        self.last_set = None;
    }
}

impl TtyRif {
    /// Create a new TtyRif for a terminal of the given dimensions.
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            current: TtyGrid::new(width, height),
            desired: TtyGrid::new(width, height),
            output: Vec::with_capacity(4096),
            cursor: TerminalCursorState::Hidden,
            very_visible_cursor: true,
            terminal_cursor_shape: TerminalCursorShapeMemory::default(),
            faces: rustc_hash::FxHashMap::default(),
            default_bg: None,
            default_fg: None,
            caps: TermCaps::default(),
            frame_stats: TtyFrameStats::default(),
            scroll_seed: None,
            force_full_render: true,
            pending_physical_clear: PendingPhysicalClear::None,
            damage: damage::DamageState::from_knobs(),
            overlays: layers::TtyOverlayStack::default(),
            child_scratch: None,
        }
    }

    /// Create a TtyRif for a terminal with known capabilities.
    pub fn new_with_caps(width: usize, height: usize, caps: TermCaps) -> Self {
        let mut rif = Self::new(width, height);
        rif.caps = caps;
        rif
    }

    /// Declare what the connected terminal can do. The planner consults this
    /// before proposing operations; see [`TermCaps`].
    /// Publish Lisp `visible-cursor' for the next frame: whether showing the
    /// cursor also emits the entry's `vs` (GNU `tty_show_cursor`,
    /// src/term.c:362-372).  One bool per redisplay from the frontend; the
    /// encoder never reads Lisp itself.
    pub fn set_very_visible_cursor(&mut self, very_visible: bool) {
        self.very_visible_cursor = very_visible;
    }

    pub fn set_caps(&mut self, caps: TermCaps) {
        self.caps = caps;
    }

    /// Accounting for the most recently rendered frame.
    pub fn frame_stats(&self) -> TtyFrameStats {
        self.frame_stats
    }

    /// Resize the terminal grids. Clears both grids (forces full redraw).
    pub fn resize(&mut self, width: usize, height: usize) {
        if self.width() != width || self.height() != height {
            self.pending_physical_clear = PendingPhysicalClear::AfterResize;
        }
        self.current = TtyGrid::new(width, height);
        self.desired = TtyGrid::new(width, height);
        self.overlays.clear_base();
        self.child_scratch = None;
        self.force_full_render = true;
        self.damage.forget_terminal();
        self.damage.forget_painters();
        self.terminal_cursor_shape.forget_after_redraw();
    }

    /// The physical terminal obligation the next output must preserve.
    #[inline]
    pub fn physical_clear_requirement(&self) -> PendingPhysicalClear {
        self.pending_physical_clear
    }

    /// Retain the resize obligation when its encoded output could not be written.
    pub fn retry_physical_clear(&mut self) {
        self.pending_physical_clear = PendingPhysicalClear::AfterResize;
        self.force_full_render = true;
    }

    /// Force the next [`diff_and_render`](Self::diff_and_render) call to emit
    /// every cell.  This matches GNU TTY menus' saved-matrix restore path:
    /// transient terminal writes outside the normal redisplay grid must be
    /// overwritten even when the logical desired grid did not change.
    pub fn force_redraw(&mut self) {
        self.force_full_render = true;
        self.damage.forget_terminal();
        self.terminal_cursor_shape.forget_after_redraw();
    }

    /// Set the face table for resolving face_ids.
    pub fn set_faces(&mut self, faces: FrameFaceMap) {
        self.faces = faces;
        self.damage.faces_generation = self.damage.faces_generation.wrapping_add(1);
    }

    /// Width of the terminal grid.
    pub fn width(&self) -> usize {
        self.desired.width
    }

    /// Height of the terminal grid.
    pub fn height(&self) -> usize {
        self.desired.height
    }

    fn install_state_faces(&mut self, state: &FrameDisplayState) {
        self.install_face_map(state);
        let default_attrs = self
            .faces
            .get(&FaceId::new(0))
            .map(neomacs_display_protocol::face::Face::resolved_terminal_attrs);
        // Both come from the DEFAULT FACE's realized terminal colours, not from
        // the frame's pixels: the number the writer emits has to be the one
        // `tty-color-desc` answered for that very colour. A face that specifies
        // none, or whose colour the palette could not resolve, leaves `None` --
        // GNU's `FACE_TTY_DEFAULT_*_COLOR`, emitted as no colour at all.
        self.default_bg = default_attrs.and_then(|attrs| attrs.bg);
        self.default_fg = default_attrs.and_then(|attrs| attrs.fg);
    }

    /// Rasterize a `FrameDisplayState` into the desired grid.
    ///
    /// Converts each window's `GlyphMatrix` rows into `TtyGrid` cells by
    /// iterating over glyph areas (left margin, text, right margin) and
    /// resolving face attributes.
    pub fn rasterize(&mut self, state: &FrameDisplayState) {
        self.rasterize_frame_tree(state, &[]);
    }

    /// Rasterize a root TTY frame and its visible child frames.
    ///
    /// This mirrors GNU's `combine_updates_for_frame`: the root frame is
    /// painted first, then child frame matrices are copied over it in
    /// bottom-to-top z-order.  Decorated TTY children get the same single-cell
    /// ASCII box that GNU draws around non-`undecorated` children.
    pub fn rasterize_frame_tree(
        &mut self,
        root: &FrameDisplayState,
        children_bottom_to_top: &[FrameDisplayState],
    ) {
        self.rasterize_frame_tree_states(root, children_bottom_to_top.iter());
    }

    /// Rasterize only frames that crossed the immutable presentation boundary.
    /// This is the production TTY adapter; it consumes the same sealed revision
    /// as the GUI runtime instead of accepting mutable layout state.
    pub fn rasterize_presentations(
        &mut self,
        root: &neomacs_display_protocol::SealedFramePresentation,
        children_bottom_to_top: &[neomacs_display_protocol::SealedFramePresentation],
    ) {
        self.rasterize_frame_tree_states(
            root.state(),
            children_bottom_to_top.iter().map(|child| child.state()),
        );
    }

    fn rasterize_frame_tree_states<'a>(
        &mut self,
        root: &FrameDisplayState,
        children_bottom_to_top: impl IntoIterator<Item = &'a FrameDisplayState>,
    ) {
        let children: Vec<&FrameDisplayState> = children_bottom_to_top
            .into_iter()
            .filter(|child| child.frame_placement.parent() == Some(root.frame_placement.frame()))
            .collect();
        if self.damage.mode != damage::TtyDamageMode::Off {
            self.rasterize_frame_tree_damaged(root, &children);
            if diagnostic_knobs::dump_tty_glyphs_enabled() {
                self.dump_tty_glyphs_to_log();
            }
            return;
        }
        self.note_frame_children(!children.is_empty());
        self.install_state_faces(root);
        self.desired.clear(self.default_bg);
        self.cursor = TerminalCursorState::Hidden;

        self.rasterize_state_at(root, 0, 0, false);
        self.install_child_frame_overlays(&children);
        self.overlays
            .sync_after_root_rasterize(&mut self.desired, &mut self.cursor);

        if diagnostic_knobs::dump_tty_glyphs_enabled() {
            self.dump_tty_glyphs_to_log();
        }
    }

    /// Rasterize each visible child frame into a [`TtyOverlayLayer::ChildFrame`]
    /// plane and install them in bottom-to-top z-order on `self.overlays`.
    pub(super) fn install_child_frame_overlays(&mut self, children: &[&FrameDisplayState]) {
        if children.is_empty() {
            self.overlays.clear_child_frames();
            return;
        }
        let planes = children
            .iter()
            .map(|child| self.rasterize_child_frame_plane(child))
            .collect();
        self.overlays.set_child_frames(planes);
    }

    /// Rasterize a single TTY child frame (plus its optional 1-cell border)
    /// into a standalone [`layers::TtyOverlayPlane`] clipped to the root grid.
    fn rasterize_child_frame_plane(
        &mut self,
        child: &FrameDisplayState,
    ) -> layers::TtyOverlayPlane {
        let outer = child.frame_placement.outer_in_parent();
        let origin_col = outer.x().round() as i64;
        let origin_row = outer.y().round() as i64;
        let grid_width = self.desired.width;
        let grid_height = self.desired.height;
        let inner_rows = visible_cell_range(origin_row, child.frame_rows, grid_height);
        let inner_cols = visible_cell_range(origin_col, child.frame_cols, grid_width);
        if inner_rows.is_empty() || inner_cols.is_empty() {
            return layers::TtyOverlayPlane::child_frame(Vec::new(), None);
        }

        let (min_row, max_row_excl, min_col, max_col_excl) = if child.undecorated {
            (
                inner_rows.start,
                inner_rows.end,
                inner_cols.start,
                inner_cols.end,
            )
        } else {
            let frame_rows = usize_to_i64_saturating(child.frame_rows);
            let frame_cols = usize_to_i64_saturating(child.frame_cols);
            let top =
                visible_cell(origin_row.saturating_sub(1), grid_height).unwrap_or(inner_rows.start);
            let bottom_excl = visible_cell(origin_row.saturating_add(frame_rows), grid_height)
                .map_or(inner_rows.end, |row| row + 1);
            let left =
                visible_cell(origin_col.saturating_sub(1), grid_width).unwrap_or(inner_cols.start);
            let right_excl = visible_cell(origin_col.saturating_add(frame_cols), grid_width)
                .map_or(inner_cols.end, |col| col + 1);
            (top, bottom_excl, left, right_excl)
        };

        let mut scratch = self
            .child_scratch
            .take()
            .filter(|grid| grid.width == grid_width && grid.height == grid_height)
            .unwrap_or_else(|| TtyGrid::new(grid_width, grid_height));
        let blank_cell = TtyCell::default();
        for row in min_row..max_row_excl {
            let start = row * grid_width + min_col;
            let end = row * grid_width + max_col_excl;
            scratch.cells[start..end].fill(blank_cell.clone());
        }

        let saved_desired = std::mem::replace(&mut self.desired, scratch);
        let saved_cursor = std::mem::replace(&mut self.cursor, TerminalCursorState::Hidden);
        self.draw_child_border(child, origin_col, origin_row);
        self.rasterize_state_at(child, origin_col, origin_row, true);
        let child_cursor = child.phys_cursor.as_ref().map(|_| self.cursor);
        let scratch = std::mem::replace(&mut self.desired, saved_desired);
        self.cursor = saved_cursor;

        let mut rows = Vec::with_capacity(max_row_excl.saturating_sub(min_row));
        for row in min_row..max_row_excl {
            let start = row * grid_width + min_col;
            let end = row * grid_width + max_col_excl;
            rows.push(layers::TtyOverlayRow {
                row,
                col: min_col,
                cells: scratch.cells[start..end].to_vec(),
            });
        }
        self.child_scratch = Some(scratch);
        layers::TtyOverlayPlane::child_frame(rows, child_cursor)
    }

    fn rasterize_state_at(
        &mut self,
        state: &FrameDisplayState,
        origin_col: i64,
        origin_row: i64,
        clear_frame_rect: bool,
    ) {
        self.install_state_faces(state);

        if diagnostic_knobs::dump_tty_glyphs_enabled() {
            self.dump_frame_display_state_to_log(state, origin_col, origin_row);
        }

        if clear_frame_rect {
            let attrs = CellAttrs {
                bg: self.default_bg,
                ..CellAttrs::default()
            };
            let visible_rows =
                visible_cell_range(origin_row, state.frame_rows, self.desired.height);
            let visible_cols = visible_cell_range(origin_col, state.frame_cols, self.desired.width);
            for row in visible_rows {
                for col in visible_cols.clone() {
                    self.desired.set(row, col, ' ', attrs, false);
                }
            }
        }

        self.install_state_cursor(state, origin_col, origin_row);

        for fill in &state.face_fills {
            self.rasterize_face_fill(origin_col, origin_row, state, fill, None);
        }

        self.rasterize_frame_chrome_bands(state, origin_col, origin_row);

        for entry in &state.window_matrices {
            let char_w = state.char_width.max(1.0);
            let char_h = state.char_height.max(1.0);
            for (row_idx, glyph_row) in entry.matrix.rows.iter().enumerate() {
                if let neomacs_display_protocol::glyph_matrix::RowDamage::ReusedShifted { dvpos } =
                    entry.matrix.row_damage(row_idx)
                    && char_h == 1.0
                {
                    // dvpos is the uniform pixel shift (negative = content
                    // moved up); at 1x1 TTY metrics it is the line delta.
                    let delta = -(dvpos.get().round() as isize);
                    if delta != 0 {
                        self.scroll_seed = Some(delta);
                    }
                }
                let anchor = WindowRowAnchor::new(
                    state,
                    entry,
                    glyph_row.role,
                    WindowMatrixRowIndex(row_idx),
                    TerminalGridRow(origin_row),
                );
                let WindowRowPlacement {
                    row_bounds,
                    area_layout,
                    row_col,
                    grid_row,
                } = WindowRowPlacement::new(anchor, TerminalGridColumn(origin_col));
                let row_col = row_col.get();
                let grid_row = grid_row.get();
                // Damage-aware carry (GNU dispnew: update_window never touches
                // rows the desired matrix left disabled). A row the layout
                // engine reused VERBATIM rasterizes to exactly what the
                // previous frame rasterized, which is exactly what the current
                // grid holds — so copy the cells instead of re-resolving faces
                // and re-writing glyphs, and mark the row carried so the
                // planner can skip it without a cell compare (unless another
                // painter writes to it afterwards). Only at 1x1 TTY metrics
                // (grid row indices == matrix row indices) and never on a
                // forced full render (the current grid may be stale).
                if matches!(
                    entry.matrix.row_damage(row_idx),
                    neomacs_display_protocol::glyph_matrix::RowDamage::Reused
                ) && char_h == 1.0
                    && !self.force_full_render
                    && glyph_row.enabled
                    && grid_row >= 0
                    && self.carry_permitted(grid_row as usize)
                {
                    let coverage = area_layout.structural_coverage().unwrap_or(row_bounds);
                    let carry_col = origin_col + (coverage.x / char_w).round() as i64;
                    if carry_col >= 0 {
                        let span_cols = (coverage.width / char_w).round().max(0.0) as usize;
                        if self.desired.carry_row_span_from(
                            &self.current,
                            grid_row as usize,
                            carry_col as usize,
                            span_cols,
                        ) {
                            continue;
                        }
                    }
                }
                self.rasterize_glyph_row(
                    state,
                    TtyGlyphRowOwner::Window(entry.window_id),
                    origin_col,
                    origin_row,
                    row_col,
                    grid_row,
                    glyph_row,
                    area_layout,
                    char_w,
                );
            }
        }

        // GNU's TTY redisplay does not paint a cursor glyph into the
        // frame matrix.  It writes ordinary glyph cells, then
        // `tty_set_cursor` moves the hardware cursor and
        // `tty_update_end` shows it.  Keep cursor state separate from
        // cell attributes so blank cells retain the terminal-default
        // background.
    }

    /// The hardware cursor a state asks for, relative to its frame origin.
    fn install_state_cursor(
        &mut self,
        state: &FrameDisplayState,
        origin_col: i64,
        origin_row: i64,
    ) {
        if let Some(cursor) = state.phys_cursor.as_ref() {
            let (cursor_col, cursor_row) =
                terminal_cursor_cell(cursor.x, cursor.y, state.char_width, state.char_height);
            let cursor_row = origin_row.saturating_add(i64::from(cursor_row));
            let cursor_col = origin_col.saturating_add(i64::from(cursor_col));
            let visible = visible_cell(cursor_row, self.desired.height).is_some()
                && visible_cell(cursor_col, self.desired.width).is_some();
            self.cursor = if visible {
                let shape = match cursor.style {
                    CursorStyle::FilledBox | CursorStyle::Hollow => TerminalCursorShape::Block,
                    CursorStyle::Bar(_) => TerminalCursorShape::Bar,
                    CursorStyle::Hbar(_) => TerminalCursorShape::Underline,
                };
                TerminalCursorState::Visible {
                    row: u16::try_from(cursor_row).unwrap_or(u16::MAX),
                    col: u16::try_from(cursor_col).unwrap_or(u16::MAX),
                    shape,
                }
            } else {
                TerminalCursorState::Hidden
            };
        }
    }

    /// Paint the frame-level chrome bands (tab bar, menu bar).
    fn rasterize_frame_chrome_bands(
        &mut self,
        state: &FrameDisplayState,
        origin_col: i64,
        origin_row: i64,
    ) {
        let char_w = state.char_width.max(1.0);
        let char_h = state.char_height.max(1.0);
        for band in state.frame_chrome.bands() {
            let bounds = band.bounds().raw();
            let band_col = origin_col + (bounds.x / char_w).round() as i64;
            let band_row = origin_row + (bounds.y / char_h).round() as i64;
            match band.content() {
                FrameChromeContent::DisplayRow(content) => {
                    self.rasterize_glyph_row(
                        state,
                        TtyGlyphRowOwner::FrameChrome,
                        origin_col,
                        origin_row,
                        band_col,
                        band_row,
                        content.row(),
                        GlyphRowAreaLayout::unpartitioned(bounds, bounds),
                        char_w,
                    );
                }
                FrameChromeContent::MenuBar(content) => {
                    let cols = (band.bounds().width() / char_w).round().max(0.0) as usize;
                    let rows = (band.bounds().height() / char_h).round().max(1.0) as usize;
                    self.rasterize_frame_menu_content(content, band_col, band_row, cols, rows);
                }
                FrameChromeContent::ToolBar(_) | FrameChromeContent::CompactBar(_) => {}
            }
        }
    }

    fn draw_child_border(&mut self, child: &FrameDisplayState, origin_col: i64, origin_row: i64) {
        if child.undecorated {
            return;
        }
        self.install_state_faces(child);
        let attrs = self.resolve_attrs(FaceId::new(0));
        let width = child.frame_cols;
        let height = child.frame_rows;
        if width == 0 || height == 0 {
            return;
        }

        let width = usize_to_i64_saturating(width);
        let height = usize_to_i64_saturating(height);
        let left = origin_col.saturating_sub(1);
        let right = origin_col.saturating_add(width);
        let top = origin_row.saturating_sub(1);
        let bottom = origin_row.saturating_add(height);
        let visible_cols = visible_cell_range(origin_col, child.frame_cols, self.desired.width);
        let visible_rows = visible_cell_range(origin_row, child.frame_rows, self.desired.height);
        if visible_cols.is_empty() || visible_rows.is_empty() {
            return;
        }

        if let Some(top) = visible_cell(top, self.desired.height) {
            for col in visible_cols.clone() {
                self.desired.set(top, col, '-', attrs, false);
            }
            if let Some(left) = visible_cell(left, self.desired.width) {
                self.desired.set(top, left, '+', attrs, false);
            }
            if let Some(right) = visible_cell(right, self.desired.width) {
                self.desired.set(top, right, '+', attrs, false);
            }
        }

        if let Some(bottom) = visible_cell(bottom, self.desired.height) {
            for col in visible_cols {
                self.desired.set(bottom, col, '-', attrs, false);
            }
            if let Some(left) = visible_cell(left, self.desired.width) {
                self.desired.set(bottom, left, '+', attrs, false);
            }
            if let Some(right) = visible_cell(right, self.desired.width) {
                self.desired.set(bottom, right, '+', attrs, false);
            }
        }

        for row in visible_rows {
            if let Some(left) = visible_cell(left, self.desired.width) {
                self.desired.set(row, left, '|', attrs, false);
            }
            if let Some(right) = visible_cell(right, self.desired.width) {
                self.desired.set(row, right, '|', attrs, false);
            }
        }
    }

    /// Paint positioned menu items into the published frame-chrome band.
    ///
    /// Layout matches GNU `display_menu_bar`:
    ///
    /// * Each item label is followed by its published spacing (see GNU's
    ///   `display_string (NULL, string, Qnil, 0, 0, &it, SCHARS (string) + 1, ...)`
    ///   pattern).
    /// * Remainder of the row filled with spaces using the `menu` face,
    ///   matching GNU's `display_string ("", Qnil, ...)` tail call.
    /// * Items past the visible width are silently clipped to the band.
    fn rasterize_frame_menu_content(
        &mut self,
        menu: &neomacs_display_protocol::frame_chrome::MenuBarContent,
        origin_col: i64,
        origin_row: i64,
        frame_cols: usize,
        lines: usize,
    ) {
        // Without a published terminal style there is no realized terminal
        // colour for the band, and the GUI pixels it does carry are not one --
        // GNU would emit no colour there either.
        let attrs = menu.terminal_style().unwrap_or_default();
        let visible_rows = visible_cell_range(origin_row, lines, self.desired.height);
        let visible_cols = visible_cell_range(origin_col, frame_cols, self.desired.width);
        if visible_rows.is_empty() || visible_cols.is_empty() {
            return;
        }
        for row in visible_rows {
            for col in visible_cols.clone() {
                self.desired.set(row, col, ' ', attrs, false);
            }
        }
        let mut col = 0;
        for positioned in menu.items() {
            for ch in positioned.item().label.chars() {
                if col >= frame_cols {
                    return;
                }
                if let (Some(row), Some(screen_col)) = (
                    visible_cell(origin_row, self.desired.height),
                    visible_cell(
                        origin_col.saturating_add(usize_to_i64_saturating(col)),
                        self.desired.width,
                    ),
                ) {
                    self.desired.set(row, screen_col, ch, attrs, false);
                }
                col += 1;
            }
            if col < frame_cols {
                col += 1;
            }
        }
    }

    /// Resolve face_id into terminal cell attributes.
    fn resolve_attrs(&self, face_id: FaceId) -> CellAttrs {
        if let Some(face) = self.faces.get(&face_id) {
            face.resolved_terminal_attrs()
        } else {
            CellAttrs {
                fg: self.default_fg,
                bg: self.default_bg,
                ..CellAttrs::default()
            }
        }
    }

    /// One value for the current consumed face run, scoped to one area/row call.
    #[inline]
    fn packed_attrs_for_run(
        &self,
        face_id: FaceId,
        run: &mut Option<(FaceId, PackedCellAttrs)>,
    ) -> PackedCellAttrs {
        if let Some((previous, attrs)) = *run
            && previous == face_id
        {
            return attrs;
        }
        let attrs = PackedCellAttrs::new(self.resolve_attrs(face_id));
        *run = Some((face_id, attrs));
        attrs
    }

    /// Classify a resolved face for GNU's TTY trailing-space rule.
    ///
    /// Arena ids and terminal paint do not identify GNU's default cache slot:
    /// an equal-attribute forced margin slot is still non-default. The layout
    /// producer carries that distinction into the existing cell erase class.
    fn blank_erase_for_packed(
        &self,
        face_id: FaceId,
        attrs: PackedCellAttrs,
        default_face: &mut Option<PackedCellAttrs>,
    ) -> BlankErase {
        use neomacs_display_protocol::face::TtySpaceIdentity;
        match self
            .faces
            .get(&face_id)
            .map_or(TtySpaceIdentity::Unknown, |face| face.tty_space_identity)
        {
            TtySpaceIdentity::Unknown | TtySpaceIdentity::OtherRealized => {
                return BlankErase::Explicit;
            }
            TtySpaceIdentity::CanonicalDefault => {}
        }
        let default = *default_face
            .get_or_insert_with(|| PackedCellAttrs::new(self.resolve_attrs(FaceId::new(0))));
        if attrs == default {
            BlankErase::DefaultFace
        } else {
            BlankErase::Explicit
        }
    }

    /// GNU's `nlen` for a desired row: the column past the last cell
    /// `write_row` still considers content.
    ///
    /// `write_row` trims trailing `CHAR_GLYPH_SPACE_P` cells only when it may
    /// leave them to `ce` (`src/dispnew.c:6019-6022`, guarded by
    /// `write_spaces_p`); everything before that column is content, blank or
    /// not.  A row whose right window margin reaches the last column has no
    /// such tail at all, so `nlen` stays the full row and its interior gap is
    /// content GNU writes.  Returning a single column keeps that one decision
    /// in one place for every caller that needs it.
    fn desired_row_content_end(&self, row: &[TtyCell], search_start: usize) -> usize {
        match uniform_erasable_tail(row, search_start) {
            Some((split, bg)) if self.caps.blank_tail.can_erase(bg) => split,
            _ => row.len(),
        }
    }

    /// Install one logical glyph cell while preserving the real terminal's
    /// erased/written state when GNU considers a default-face blank implicit.
    /// Non-default blanks are always written, even when their SGR attributes
    /// happen to equal the terminal defaults.
    fn set_desired_packed_glyph_cell(&mut self, row: usize, col: usize, value: PackedScalarCell) {
        let materialization =
            (value.blank_erase == BlankErase::DefaultFace && value.ch == ' ' && !value.padding)
                .then(|| self.current.cells.get(row * self.current.width + col))
                .flatten()
                .and_then(|current| current.preserved_blank_materialization(value.attrs))
                .unwrap_or(CellMaterialization::Written);
        self.desired.set_packed(
            row,
            col,
            PackedTtyCellValue {
                ch: value.ch,
                attrs: value.attrs,
                blank_erase: value.blank_erase,
                materialization,
                padding: value.padding,
                extenders: None,
                terminal_advance: TerminalAdvance::for_scalar(value.ch, value.padding),
            },
        );
    }

    /// Write one grapheme into the cell at `*col` (advancing it), as a base
    /// character plus combining extenders. Zero-width format joiners/selectors
    /// (ZWJ, ZWNJ, variation selectors) that the GUI shaper would consume are
    /// dropped — a terminal would otherwise show them as their own mark.
    fn write_grapheme_cell(
        &mut self,
        row: usize,
        col: &mut i64,
        text: &str,
        attrs: PackedCellAttrs,
    ) {
        let mut chars = text.chars().filter(|c| !is_tty_skippable_format(*c));
        let base = chars.next().unwrap_or(' ');
        let rest: String = chars.collect();
        if let Some(col) = visible_cell(*col, self.desired.width) {
            self.desired.set_packed_cluster(
                row,
                col,
                PackedClusterCell {
                    ch: base,
                    extenders: &rest,
                    attrs,
                    padding: false,
                },
            );
        }
        *col = col.saturating_add(1);
    }

    /// Diff the desired grid against the current grid and generate ANSI escape
    /// sequences for the changed cells.
    ///
    /// After this call, `current` is swapped to reflect what is now on screen.
    /// Retrieve the buffered output with [`take_output`].
    pub fn diff_and_render(&mut self) {
        self.diff_and_render_with_clear_screen(|output| {
            with_capabilities(|caps| write_clear_screen_with(output, caps));
        });
    }

    fn diff_and_render_with_clear_screen(&mut self, emit_clear: impl FnOnce(&mut Vec<u8>)) {
        self.output.clear();
        self.frame_stats = TtyFrameStats::default();

        // Plan first (pure decision + screen-model replay), then encode (the
        // only place bytes are produced). The planner consults `self.caps`,
        // so every planned op is encodable on the connected terminal.
        let ops = if self.damage.frame == damage::FrameKind::Damage {
            self.plan_damage_frame()
        } else {
            self.plan_frame()
        };
        if self.damage.mode != damage::TtyDamageMode::Off {
            self.note_op_rows(&ops);
        }

        if self.write_quiet_frame(&ops) {
            self.frame_stats.bytes = self.output.len() as u32;
            self.commit_frame();
            self.finish_verified_frame();
            return;
        }

        if self.caps.synchronized_output {
            // Synchronized output (DECSET 2026): the terminal buffers
            // everything between h/l and presents it atomically. Supported
            // by kitty/ghostty/wezterm/tmux/Windows Terminal and ignored as
            // an unknown private mode elsewhere; GNU's terminal update has
            // no equivalent.
            self.output.extend_from_slice(b"\x1b[?2026h");
        }
        // Hide cursor during update to avoid flicker (GNU `tty_hide_cursor`
        // before the frame's glyphs are written, src/term.c:763).
        write_hide_cursor(&mut self.output);

        match self.physical_clear_requirement() {
            PendingPhysicalClear::None => {}
            PendingPhysicalClear::AfterResize => {
                // GNU clear_frame clears a garbaged/resized terminal before the
                // fresh glyph matrix. Repainting alone cannot remove soft wraps
                // left by an old-width update already in flight at resize.
                emit_clear(&mut self.output);
            }
        }
        self.encode_ops(&ops);

        // The desired grid begins as logical GNU glyph content. Reconcile the
        // physical side effects of the chosen operations before it becomes the
        // next current-screen model: writing an erased-looking blank makes it
        // written, while EL makes even a previously written blank erased.
        self.reconcile_desired_materialization(&ops);

        // No reset here: `encode_ops` ends with GNU's `turn_off_face` for the
        // face still on (src/term.c:812), so the terminal is already at
        // no-appearance/default-pair.  The literal that used to sit here was
        // the same defect one level up -- a reset this port spelled itself
        // where GNU emits the entry's `me` and `op`, or nothing (ledger 188).

        // Position cursor and show it if visible (or park it hidden on an
        // overlay target such as an active TTY menu item).
        match self.cursor {
            TerminalCursorState::Hidden => {}
            TerminalCursorState::HiddenAt { row, col } => {
                write_cursor_goto(&mut self.output, row + 1, col + 1);
            }
            TerminalCursorState::Visible { row, col, shape } => {
                write_cursor_goto(&mut self.output, row + 1, col + 1);
                // GNU writes no cursor shape on a terminal; see
                // `TerminalCursorShapeMemory`.  The non-silent framing re-sends a
                // non-default shape every frame, as it always did.
                if let Some(ps) = self
                    .terminal_cursor_shape
                    .control_for(shape, !self.damage.silent)
                {
                    write_cursor_shape_control(&mut self.output, ps);
                    self.terminal_cursor_shape.note_written(shape);
                }
                // GNU `tty_update_end` -> `tty_show_cursor` (src/term.c:258):
                // the entry's `ve`, then `vs` for a very visible cursor.
                write_show_cursor(&mut self.output, self.very_visible_cursor);
            }
        }
        self.note_framed_cursor();

        if self.caps.synchronized_output {
            // End synchronized update: present the frame atomically.
            self.output.extend_from_slice(b"\x1b[?2026l");
        }

        self.frame_stats.bytes = self.output.len() as u32;

        // Swap: current now reflects what is on screen (a damage frame
        // copies only its repainted rows).
        self.commit_frame();
        self.force_full_render = false;
        self.pending_physical_clear = PendingPhysicalClear::None;
        self.finish_verified_frame();
    }

    /// Plan a frame without encoding, for structural tests: what would be
    /// done, as typed operations. Mutates the screen model exactly like a
    /// real render's planning stage.
    #[cfg(test)]
    fn plan_for_test(&mut self) -> Vec<TermOp> {
        self.frame_stats = TtyFrameStats::default();
        if self.damage.frame == damage::FrameKind::Damage {
            self.plan_damage_frame()
        } else {
            self.plan_frame()
        }
    }

    #[cfg(test)]
    pub(crate) fn set_scroll_seed_for_test(&mut self, seed: Option<isize>) {
        self.scroll_seed = seed;
    }

    /// Decide the frame's update operations and replay their effects on the
    /// screen model (`self.current`), so the per-row diff below each
    /// decision sees the post-op screen.
    fn plan_frame(&mut self) -> Vec<TermOp> {
        let mut ops = Vec::new();

        // A zero-area grid (TIOCGWINSZ reporting 0, mid-resize race) has no
        // cells; every op references at least one, so the empty plan is the
        // only correct plan — and the indexing below assumes area > 0.
        if self.desired.width == 0 || self.desired.height == 0 {
            return ops;
        }

        self.normalize_desired_blank_tails();

        // Vertical scroll: when a run of rows merely shifted, move them with
        // the terminal (one region scroll) instead of retransmitting every
        // row - the issue-206 case where one scroll step redrew the whole
        // frame. See detect_scroll for the design.
        let seed = self.scroll_seed.take();
        if let Some(method) = self.caps.scroll_region
            && !self.force_full_render
            // A region scroll would take an active overlay (tooltip/menu) with it.
            && !self.overlays.has_transient_overlays()
            && let Some(scroll) = {
                let signatures = (self.damage.mode != damage::TtyDamageMode::Off)
                    .then_some(&mut self.damage.signatures);
                let scroll = detect_scroll(&self.current, &self.desired, seed, signatures);
                // Seed disposition is observable: a stale or conflicting
                // layout hint must show up as rejected, not silently ride
                // the voting fallback.
                if let Some(delta) = seed.filter(|delta| *delta != 0) {
                    match &scroll {
                        Some(found) if found.delta == delta => {
                            self.frame_stats.scroll_seed_accepted += 1;
                        }
                        _ => self.frame_stats.scroll_seed_rejected += 1,
                    }
                }
                scroll
            }
        {
            let n = scroll.delta.unsigned_abs();
            let dir = std::num::NonZeroU16::new(n as u16).map(|n| {
                if scroll.delta > 0 {
                    ScrollDir::Up(n)
                } else {
                    ScrollDir::Down(n)
                }
            });
            if let Some(dir) = dir {
                ops.push(TermOp::ScrollRows {
                    top: scroll.top as u16,
                    bottom: scroll.bottom as u16,
                    dir,
                    method,
                });
                // Mirror the terminal-side move in the screen model, and
                // poison the exposed rows so the row diff repaints them (the
                // terminal filled them with blank cells whose exact
                // attributes we choose not to depend on).
                let w = self.current.width;
                let poison = {
                    let mut cell = TtyCell::default();
                    cell.set_ch('\0');
                    cell
                };
                if scroll.delta > 0 {
                    for i in scroll.top..=scroll.bottom - n {
                        let (dst, src) = (i * w, (i + n) * w);
                        for col in 0..w {
                            self.current.cells[dst + col] = self.current.cells[src + col].clone();
                        }
                    }
                    for i in scroll.bottom + 1 - n..=scroll.bottom {
                        self.current.cells[i * w..(i + 1) * w].fill(poison.clone());
                    }
                } else {
                    for i in (scroll.top + n..=scroll.bottom).rev() {
                        let (dst, src) = (i * w, (i - n) * w);
                        for col in 0..w {
                            self.current.cells[dst + col] = self.current.cells[src + col].clone();
                        }
                    }
                    for i in scroll.top..scroll.top + n {
                        self.current.cells[i * w..(i + 1) * w].fill(poison.clone());
                    }
                }
            }
        }

        // Rows the scroll replay mutated in the model: their current-grid
        // content no longer matches what a carry copied earlier this frame.
        let model_touched = ops
            .iter()
            .filter_map(|op| match op {
                TermOp::ScrollRows { top, bottom, .. } => Some(*top as usize..=*bottom as usize),
                _ => None,
            })
            .collect::<Vec<_>>();

        // GNU `write_matrix` (`src/dispnew.c:5775-5785`) updates the bottom
        // row first (making echo-area messages visible immediately), then
        // rows `0..last_row` in top-to-bottom order. This order is also
        // observable when `FrameRows` exceeds the physical terminal height
        // and the penultimate row's magic-wrap `\r\n` scrolls the screen.
        let last_row = self.desired.height - 1;
        self.plan_row(last_row, &model_touched, &mut ops);
        for row in 0..last_row {
            self.plan_row(row, &model_touched, &mut ops);
        }

        ops
    }

    /// Plan one row: the per-row half of [`Self::plan_frame`], shared with
    /// the damage path (`damage.rs`), which plans only the rows whose
    /// painters changed. `model_touched` names the rows a scroll replay
    /// already rewrote in the screen model this frame.
    #[inline]
    fn plan_row(
        &mut self,
        row: usize,
        model_touched: &[std::ops::RangeInclusive<usize>],
        ops: &mut Vec<TermOp>,
    ) {
        // Damage-aware skip: a carried, unwritten row is byte-identical
        // to the screen model by construction — no cell compare needed.
        if !self.force_full_render
            && self.desired.row_provably_unchanged(row)
            && !model_touched.iter().any(|range| range.contains(&row))
        {
            return;
        }
        let row_start = row * self.desired.width;
        let desired_row = &self.desired.cells[row_start..row_start + self.desired.width];
        let current_row = &self.current.cells[row_start..row_start + self.desired.width];
        let current_logical_length =
            LogicalRowLength::from_cells(current_row, self.caps.blank_tail);
        let desired_logical_length =
            LogicalRowLength::from_cells(desired_row, self.caps.blank_tail);
        let logical_tail_update = current_logical_length.tail_update_to(desired_logical_length);

        let Some(first_changed) = (if self.force_full_render {
            Some(0)
        } else {
            desired_row
                .iter()
                .zip(current_row.iter())
                .position(|(desired, current)| !desired.padding() && desired != current)
        }) else {
            return;
        };

        let mut last_changed = if self.force_full_render {
            desired_row.len().saturating_sub(1)
        } else {
            desired_row
                .iter()
                .zip(current_row.iter())
                .rposition(|(desired, current)| !desired.padding() && desired != current)
                .expect("row with first changed cell must also have a last changed cell")
        };

        if self.force_full_render {
            // GNU dispnew.c:5991-6013 trims trailing default-face spaces
            // when termcap `in` is absent, writes the meaningful prefix,
            // then clears the rest with `ce`.  The erased-vs-written
            // distinction is observable in a raw terminal snapshot.
            if let Some((split, bg)) = uniform_erasable_tail(desired_row, 0)
                && self.caps.blank_tail.can_erase(bg)
            {
                if split > 0 {
                    ops.push(TermOp::WriteRun {
                        row: row as u16,
                        start: 0,
                        end: split as u16,
                    });
                }
                ops.push(TermOp::EraseToEol {
                    row: row as u16,
                    from: split as u16,
                    bg,
                });
            } else {
                ops.push(TermOp::WriteRun {
                    row: row as u16,
                    start: 0,
                    end: desired_row.len() as u16,
                });
            }
            return;
        }

        // GNU dispnew.c:6062-6079 treats an enabled row whose effective
        // old length is zero uniformly: skip implicit leading blanks and
        // write everything from there to `nlen` in ONE run, then return.
        // Content provenance is irrelevant, and so is whether the interior
        // happens to match the blank row already on screen: the run is not
        // a cell-by-cell diff.  Only the trailing blanks trimmed off
        // `nlen` stay erased.
        let current_row_is_erased = current_row
            .iter()
            .all(|cell| cell.materialization() == CellMaterialization::Erased);
        if current_row_is_erased {
            let write_end = self.desired_row_content_end(desired_row, first_changed);
            if first_changed < write_end {
                ops.push(TermOp::WriteRun {
                    row: row as u16,
                    start: first_changed as u16,
                    end: write_end as u16,
                });
            }
            return;
        }

        // GNU's row updater emits one cursor-contiguous logical glyph run.
        // Splitting that run is visually equivalent only when every cell
        // has a known one-column advance. Once Unicode width or cluster
        // layout is terminal-resolved, an absolute move between sub-runs
        // changes the physical result. Preserve GNU's single span for
        // those rows and apply any logical shrink erase afterwards.
        let terminal_resolves_advance = row_has_terminal_resolved_advance(desired_row)
            || row_has_terminal_resolved_advance(current_row);
        if terminal_resolves_advance {
            let erase_tail =
                logical_tail_erase(desired_row, logical_tail_update, self.caps.blank_tail);
            let write_limit = erase_tail
                .map(|(from, _)| from)
                .unwrap_or_else(|| desired_logical_length.as_usize());
            let write_end = (last_changed + 1).min(write_limit);
            if first_changed < write_end {
                ops.push(TermOp::WriteRun {
                    row: row as u16,
                    start: first_changed as u16,
                    end: write_end as u16,
                });
            }
            if let Some((from, bg)) = erase_tail {
                ops.push(TermOp::EraseToEol {
                    row: row as u16,
                    from: from as u16,
                    bg,
                });
            }
            return;
        }

        // In-line horizontal shift (ICH/DCH): one char typed or deleted
        // mid-line shifts the whole tail; detecting it turns a
        // tail-rewrite into one escape plus the changed cells. The
        // shift must match to the PHYSICAL end of the row (a split
        // window's divider breaks the suffix equality and correctly
        // refuses), and any wide-char padding in the row refuses
        // outright: a wide base landing on the right edge with its
        // padding pushed off is blanked by the terminal while the model
        // keeps it — a divergence no later diff can see. The model
        // replays the shift and poisons the opened/revealed cells, so
        // the ordinary span diff below emits exactly the fresh content.
        let phys_width = self.desired.width;
        // At or beyond the logical end, the old row is uniform erasable
        // blanks. Without a background, every candidate suffix would fail
        // carries_shiftable_content, so refuse without comparing its cells.
        let tail_can_carry_content = current_logical_length.as_usize() > first_changed
            || current_row
                .last()
                .is_some_and(|cell| cell.attrs().bg.is_some());
        if self.caps.insert_delete_char
            && tail_can_carry_content
            && let Some((op, shifted_row)) = detect_row_shift(
                row as u16,
                &self.desired.cells[row_start..row_start + phys_width],
                &self.current.cells[row_start..row_start + phys_width],
                first_changed,
            )
        {
            ops.push(op);
            self.current.cells[row_start..row_start + phys_width].clone_from_slice(&shifted_row);
            let desired_row = &self.desired.cells[row_start..row_start + phys_width];
            let current_row = &self.current.cells[row_start..row_start + phys_width];
            let Some(fresh_first) = desired_row
                .iter()
                .zip(current_row.iter())
                .position(|(desired, current)| !desired.padding() && desired != current)
            else {
                return;
            };
            let fresh_last = desired_row
                .iter()
                .zip(current_row.iter())
                .rposition(|(desired, current)| !desired.padding() && desired != current)
                .expect("shift left at least the poisoned cells changed");
            ops.push(TermOp::WriteRun {
                row: row as u16,
                start: fresh_first as u16,
                end: fresh_last as u16 + 1,
            });
            return;
        }

        // GNU bases tail erasure on logical glyph-grid lengths, not on the
        // terminal emulator's Unicode width table: `write_row` calls
        // `clear_end_of_line` only when trimmed `olen > nlen`
        // (`src/dispnew.c:6234-6238`). Equal-length and growing rows must
        // preserve their physical tail. A shrinking row may use EL only
        // when the desired tail is uniformly erasable with this
        // terminal's BCE behavior.
        let mut erase_from: Option<usize> = None;
        {
            if let Some((split, bg)) =
                logical_tail_erase(desired_row, logical_tail_update, self.caps.blank_tail)
                && split <= last_changed + 1
            {
                erase_from = Some(split);
                last_changed = split.saturating_sub(1).max(first_changed);
                if split <= first_changed {
                    // The whole changed range is the erase.
                    ops.push(TermOp::EraseToEol {
                        row: row as u16,
                        from: split as u16,
                        bg,
                    });
                    return;
                }
            }
        }

        // Multi-span emission (issue 206): a row with two separate
        // change regions used to be rewritten from the first to the
        // last changed cell in one span, retransmitting the untouched
        // middle. Split the [first, last] range into changed runs and
        // coalesce runs whose gap is cheaper to retransmit than a
        // cursor motion (a goto costs ~8 bytes; an unchanged text cell
        // usually 1).
        //
        // GNU emits ONE span here: `write_glyphs (f, nbody + nsp +
        // begmatch, nlen - tem)` (`src/dispnew.c:6180-6186`), which
        // physically writes every cell of the span whether or not it
        // changed. Skipping an unchanged interior cell is invisible only
        // when the terminal already has a glyph there; a cell the
        // terminal ERASED stays unwritten, which a raw cell capture sees
        // as empty where GNU has a space. So physical materialization,
        // not just logical equality, decides what the run must cover —
        // the byte-cost rule may only skip already-written cells.
        const GOTO_COST_CELLS: usize = 8;
        let changed = |col: usize| {
            !desired_row[col].padding()
                && (desired_row[col] != current_row[col]
                    || current_row[col].materialization() == CellMaterialization::Erased)
        };
        let mut col = first_changed;
        let row_op_floor = ops.len();
        while col <= last_changed {
            if changed(col) {
                let start = col;
                while col <= last_changed && changed(col) {
                    col += 1;
                }
                let coalesced = ops.len() > row_op_floor
                    && matches!(ops.last(), Some(TermOp::WriteRun { end, .. })
                        if start - *end as usize <= GOTO_COST_CELLS);
                if coalesced {
                    if let Some(TermOp::WriteRun { end, .. }) = ops.last_mut() {
                        *end = col as u16;
                    }
                } else {
                    ops.push(TermOp::WriteRun {
                        row: row as u16,
                        start: start as u16,
                        end: col as u16,
                    });
                }
            } else {
                col += 1;
            }
        }
        if let Some(from) = erase_from {
            let bg = desired_row[from].attrs().bg;
            ops.push(TermOp::EraseToEol {
                row: row as u16,
                from: from as u16,
                bg,
            });
        }
    }

    /// Apply GNU's logical-row trimming to the physical desired model.
    ///
    /// Rasterization deliberately creates written space glyphs for the full
    /// window-matrix slice. Only the final uniform default-face blank suffix of
    /// the complete frame row is implicit and may remain erased.
    fn normalize_desired_blank_tails(&mut self) {
        if matches!(self.caps.blank_tail, BlankTailMethod::WriteSpaces) {
            return;
        }
        for row in self.desired.cells.chunks_mut(self.desired.width) {
            normalize_row_blank_tail(row, self.caps.blank_tail);
        }
    }

    /// Make the desired grid describe what the encoded operations physically
    /// leave on the terminal. The exhaustive operation match is a compile-time
    /// reminder to model the physical effect of every future operation.
    fn reconcile_desired_materialization(&mut self, ops: &[TermOp]) {
        for op in ops {
            match *op {
                TermOp::WriteRun { row, start, end } => {
                    let row = row as usize;
                    let start = row * self.desired.width + start as usize;
                    let end = row * self.desired.width + end as usize;
                    for cell in &mut self.desired.cells[start..end] {
                        cell.set_materialization(CellMaterialization::Written);
                    }
                }
                TermOp::EraseToEol { row, from, .. } => {
                    let row = row as usize;
                    let start = row * self.desired.width + from as usize;
                    let end = (row + 1) * self.desired.width;
                    for cell in &mut self.desired.cells[start..end] {
                        cell.set_materialization(CellMaterialization::Erased);
                    }
                }
                TermOp::ScrollRows { .. }
                | TermOp::InsertCells { .. }
                | TermOp::DeleteCells { .. } => {
                    // Planning already replayed the move in `current` and
                    // verified the retained cells against desired, including
                    // their materialization. Fresh cells are covered by a
                    // following write/erase operation.
                }
            }
        }
    }

    /// Encode planned operations into escape bytes. The single place bytes
    /// are produced for grid content; owns the cross-run SGR dedup state and
    /// folds the per-frame accounting.
    fn encode_ops(&mut self, ops: &[TermOp]) {
        let mut last_attrs: Option<CellAttrs> = None;
        let mut cursor = EncodedCursorState::Unknown;
        for op in ops {
            match *op {
                TermOp::ScrollRows {
                    top,
                    bottom,
                    dir,
                    method,
                } => {
                    self.frame_stats.scroll_ops += 1;
                    // Balanced by construction: region set, scroll, reset in
                    // one atomic encoding.
                    self.output
                        .extend_from_slice(format!("\x1b[{};{}r", top + 1, bottom + 1).as_bytes());
                    // Turn the current face off first: the exposed lines fill
                    // with the current background (BCE), and GNU's state
                    // between runs is the default pair, which `turn_off_face`
                    // is what establishes.
                    write_face_off(&mut self.output, &mut last_attrs);
                    match (method, dir) {
                        // GNU tty_ins_del_lines `multi`: cursor to the row
                        // the lines leave from (`raw_cursor_to (f, vpos, 0)`),
                        // then one parameterized delete/insert.  The lines
                        // below move inside the region DECSTBM bounded, so
                        // the rows past `bottom` stay where they are.
                        (RegionScrollMethod::DeleteInsertLines, ScrollDir::Up(n)) => {
                            write_cursor_goto(&mut self.output, top + 1, 1);
                            self.output
                                .extend_from_slice(format!("\x1b[{n}M").as_bytes());
                        }
                        (RegionScrollMethod::DeleteInsertLines, ScrollDir::Down(n)) => {
                            write_cursor_goto(&mut self.output, top + 1, 1);
                            self.output
                                .extend_from_slice(format!("\x1b[{n}L").as_bytes());
                        }
                        // GNU tty_ins_del_lines `single`: the same, n times.
                        (RegionScrollMethod::DeleteInsertLine, ScrollDir::Up(n)) => {
                            write_cursor_goto(&mut self.output, top + 1, 1);
                            for _ in 0..n.get() {
                                self.output.extend_from_slice(b"\x1b[M");
                            }
                        }
                        (RegionScrollMethod::DeleteInsertLine, ScrollDir::Down(n)) => {
                            write_cursor_goto(&mut self.output, top + 1, 1);
                            for _ in 0..n.get() {
                                self.output.extend_from_slice(b"\x1b[L");
                            }
                        }
                        // GNU tty_ins_del_lines fallback: cursor to the
                        // region edge, then n single-line index controls.
                        // IND/RI are core VT100, attested by the
                        // DECSTBM-shaped cs that put us here.
                        (RegionScrollMethod::Index, ScrollDir::Up(n)) => {
                            write_cursor_goto(&mut self.output, bottom + 1, 1);
                            for _ in 0..n.get() {
                                self.output.extend_from_slice(b"\x1bD");
                            }
                        }
                        (RegionScrollMethod::Index, ScrollDir::Down(n)) => {
                            write_cursor_goto(&mut self.output, top + 1, 1);
                            for _ in 0..n.get() {
                                self.output.extend_from_slice(b"\x1bM");
                            }
                        }
                    }
                    // GNU `tty_set_terminal_window (f, 0)` restores the
                    // region as the explicit whole screen
                    // (`tty_set_scroll_region (f, 0, FRAME_TOTAL_LINES)`,
                    // src/term.c:267-275), not DECSTBM's parameterless form.
                    let rows = self.desired.height.clamp(1, usize::from(u16::MAX));
                    self.output
                        .extend_from_slice(format!("\x1b[1;{rows}r").as_bytes());
                    cursor = EncodedCursorState::Unknown;
                }
                TermOp::WriteRun { row, start, end } => {
                    self.encode_write_run(row, start, end, &mut last_attrs, &mut cursor);
                }
                TermOp::InsertCells { row, at, count } => {
                    cursor.move_to(&mut self.output, row, at);
                    self.output
                        .extend_from_slice(format!("\x1b[{count}@").as_bytes());
                }
                TermOp::DeleteCells { row, at, count } => {
                    cursor.move_to(&mut self.output, row, at);
                    self.output
                        .extend_from_slice(format!("\x1b[{count}P").as_bytes());
                }
                TermOp::EraseToEol { row, from, bg } => {
                    self.frame_stats.erase_ops += 1;
                    cursor.move_to(&mut self.output, row, from);
                    // Establish the BCE fill color: the transition turns the
                    // previous face off and this one on, so the erase paints
                    // exactly the tail's background and nothing else.
                    let attrs = CellAttrs {
                        bg,
                        ..CellAttrs::default()
                    };
                    write_face_transition(&mut self.output, &mut last_attrs, &attrs);
                    self.output.extend_from_slice(b"\x1b[K");
                }
            }
        }
        // GNU turns the face off after the LAST run too (src/term.c:812), so
        // the terminal is left at no-appearance/default-pair rather than
        // carrying the final run's colours into whatever writes next.  It is
        // also what lets the next frame start from `None` and trust it.
        write_face_off(&mut self.output, &mut last_attrs);
    }

    fn encode_write_run(
        &mut self,
        row: u16,
        start: u16,
        end: u16,
        last_attrs: &mut Option<CellAttrs>,
        cursor: &mut EncodedCursorState,
    ) {
        self.frame_stats.write_runs += 1;
        cursor.move_to(&mut self.output, row, start);
        let row_start = row as usize * self.desired.width;
        for col in start as usize..end as usize {
            let desired = &self.desired.cells[row_start + col];
            if desired.padding() {
                continue;
            }
            write_face_transition(&mut self.output, last_attrs, &desired.attrs());
            let cell = desired.clone();
            write_cell_contents(&mut self.output, &cell);
            self.frame_stats.cells_written += 1;
        }
        // GNU `tty_write_glyphs` turns off the active face before
        // `cmcheckmagic` emits `\r\n` (src/term.c:812-816). Leaving a
        // colored background active across `\r\n` smears it onto the newly
        // scrolled-in line on BCE terminals when logical FrameRows exceeds
        // the physical terminal height.
        let width = u16::try_from(self.desired.width).unwrap_or(u16::MAX);
        let height = u16::try_from(self.desired.height).unwrap_or(u16::MAX);
        if end == width
            && row.checked_add(1).is_some_and(|next| next < height)
            && self.caps.right_margin == RightMarginBehavior::MagicWrap
        {
            write_face_off(&mut self.output, last_attrs);
        }
        cursor.finish_write(
            &mut self.output,
            row,
            end,
            width,
            height,
            self.caps.right_margin,
        );
    }

    /// Take the buffered output bytes. The caller writes these to stdout.
    ///
    /// After calling this, the internal buffer is empty.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output)
    }

    /// Paint one face fill; with `rows`, only the rows it marks (the damage
    /// path's touched rows).
    fn rasterize_face_fill(
        &mut self,
        origin_col: i64,
        origin_row: i64,
        state: &FrameDisplayState,
        fill: &FaceFillItem,
        rows: Option<&[bool]>,
    ) {
        let char_w = state.char_width.max(1.0);
        let char_h = state.char_height.max(1.0);
        let Some(cell_rect) = projected_face_fill_rect(fill, char_w, char_h)
            .map(|rect| rect.translated(origin_col, origin_row))
        else {
            return;
        };

        let attrs = PackedCellAttrs::new(self.resolve_attrs(fill.face_id));
        let visible_rows =
            visible_cell_range(cell_rect.top, cell_rect.height(), self.desired.height);
        let visible_cols =
            visible_cell_range(cell_rect.left, cell_rect.width(), self.desired.width);
        for row in visible_rows {
            if rows.is_some_and(|rows| !rows.get(row).copied().unwrap_or(false)) {
                continue;
            }
            for col in visible_cols.clone() {
                self.desired.set_packed(
                    row,
                    col,
                    PackedTtyCellValue {
                        ch: ' ',
                        attrs,
                        blank_erase: BlankErase::DefaultFace,
                        materialization: CellMaterialization::Written,
                        padding: false,
                        extenders: None,
                        terminal_advance: TerminalAdvance::OneColumn,
                    },
                );
            }
        }
    }

    /// Resolve the background face of an implicit blank from its semantic
    /// owner, never from whatever an earlier matrix happened to paint into the
    /// shared desired grid.
    fn blank_cell_face(
        &self,
        state: &FrameDisplayState,
        owner: TtyGlyphRowOwner,
        role: GlyphRowRole,
        local_col: i64,
        local_row: i64,
    ) -> FaceId {
        let TtyGlyphRowOwner::Window(window_id) = owner else {
            return FaceId::new(0);
        };
        state
            .face_fills
            .iter()
            .rev()
            .find(|fill| {
                fill.window_id == window_id
                    && fill.row_role == role
                    && projected_face_fill_rect(fill, state.char_width, state.char_height)
                        .is_some_and(|rect| rect.contains(local_col, local_row))
            })
            .map_or_else(|| FaceId::new(0), |fill| fill.face_id)
    }

    /// Fill `[from_col, to_col)` of a TEXT_AREA row with extend-face blanks.
    ///
    /// Shared by the forward tail after the glyphs and the reversed row's
    /// prepended lead, so the two cannot resolve a different face or erase
    /// rule.  A published FaceFillItem owns the background behind each matrix
    /// slot; sampling the shared desired grid instead would inherit a
    /// previous overlapping leaf's face, which GNU's frame-matrix copy never
    /// does.
    #[allow(clippy::too_many_arguments)]
    fn fill_text_area_blanks(
        &mut self,
        state: &FrameDisplayState,
        owner: TtyGlyphRowOwner,
        role: GlyphRowRole,
        screen_row: usize,
        frame_origin_col: i64,
        local_row: i64,
        from_col: i64,
        to_col: i64,
        blank_erase: BlankErase,
    ) -> i64 {
        let mut fill_col = from_col;
        let screen_width = usize_to_i64_saturating(self.desired.width);
        let mut face_run = None;
        while fill_col < to_col && fill_col < screen_width {
            if let Some(visible_col) = visible_cell(fill_col, self.desired.width) {
                let local_col = fill_col.saturating_sub(frame_origin_col);
                let face_id = self.blank_cell_face(state, owner, role, local_col, local_row);
                let attrs = self.packed_attrs_for_run(face_id, &mut face_run);
                self.set_desired_packed_glyph_cell(
                    screen_row,
                    visible_col,
                    PackedScalarCell {
                        ch: ' ',
                        attrs,
                        padding: false,
                        blank_erase,
                    },
                );
            }
            fill_col = fill_col.saturating_add(1);
        }
        fill_col
    }

    fn rasterize_glyph_row(
        &mut self,
        state: &FrameDisplayState,
        owner: TtyGlyphRowOwner,
        frame_origin_col: i64,
        frame_origin_row: i64,
        screen_col_start: i64,
        screen_row: i64,
        glyph_row: &GlyphRow,
        area_layout: GlyphRowAreaLayout,
        char_width: f32,
    ) {
        let Some(screen_row) = visible_cell(screen_row, self.desired.height) else {
            return;
        };
        if !glyph_row.enabled {
            return;
        }

        // The protocol may carry surplus matrix rows for GUI partial-row
        // rasterization.  GNU's TTY matrices are exactly WINDOW_TOTAL_LINES;
        // project the row's explicit clip before touching any glyph area so a
        // surplus text row (including its reserved right border) cannot escape
        // into the next leaf window.
        let local_row = i64::try_from(screen_row)
            .unwrap_or(i64::MAX)
            .saturating_sub(frame_origin_row);
        if let GlyphAreaPlacement::Structural(text_geometry) =
            area_layout.placement(GlyphArea::Text)
            && !TtyCellRect::project(text_geometry.clip(), char_width, state.char_height)
                .contains_row(local_row)
        {
            return;
        }

        // A row's horizontal start and source slot are one authoritative
        // placement.  TTY cells have no sub-cell positioning, so project the
        // pixel offset to its already-resolved display column.
        let mut col = screen_col_start.saturating_add(i64::from(glyph_row.start_col));
        let screen_width = usize_to_i64_saturating(self.desired.width);

        for area in GlyphArea::ALL {
            let area_glyphs = &glyph_row.glyphs[area.index()];
            let mut text_area_origin = None;
            if let GlyphAreaPlacement::Structural(geometry) = area_layout.placement(area) {
                col = frame_origin_col
                    .saturating_add((geometry.bounds().x / char_width).round() as i64);
                if area == GlyphArea::Text {
                    let area_left = col;
                    // GNU's reversed rows prepend every glyph
                    // (src/term.c:1563-1585, 1796, 1899), and the blanks that
                    // push the text to the right margin are produced by the
                    // terminal branch of `extend_face_to_end_of_line`
                    // (src/xdisp.c:24698-24827): in a reversed row each of
                    // those extend-face blanks is prepended too, so the LEFT
                    // side of a short R2L row carries the end-of-line extend
                    // face.  A terminal grid has no sub-cell positioning, so
                    // start the text area at the same right-aligned origin the
                    // GUI derives from `reversed_p` and fill the lead cells
                    // below.
                    if glyph_row.reversed_p {
                        // The border of a window beside another one takes the
                        // last cell of its text area.
                        let text_right = match area_layout.placement(GlyphArea::RightMargin) {
                            GlyphAreaPlacement::Structural(margin)
                                if !glyph_row.glyphs[GlyphArea::RightMargin.index()].is_empty() =>
                            {
                                geometry.bounds().right().min(margin.bounds().x)
                            }
                            GlyphAreaPlacement::Structural(_)
                            | GlyphAreaPlacement::FollowingPreviousArea => {
                                geometry.bounds().right()
                            }
                        };
                        let area_cells = ((text_right - geometry.bounds().x) / char_width)
                            .round()
                            .max(0.0) as i64;
                        let used_cells = text_area_terminal_cells(area_glyphs) as i64;
                        col = col.saturating_add((area_cells - used_cells).max(0));
                    }
                    col = col.saturating_add(i64::from(glyph_row.start_col));
                    text_area_origin = Some((area_left, col));
                }
            }
            let glyphs = area_glyphs;
            let mut glyph_idx = 0;
            let mut preceding_wide_base_visible = None;
            let mut face_run = None;
            let mut default_face = None;
            while glyph_idx < glyphs.len() {
                let glyph = &glyphs[glyph_idx];
                if col >= screen_width {
                    break;
                }

                if glyph.padding {
                    let attrs = self.packed_attrs_for_run(glyph.face_id, &mut face_run);
                    if let Some(col) = visible_cell(col, self.desired.width) {
                        self.set_desired_packed_glyph_cell(
                            screen_row,
                            col,
                            PackedScalarCell {
                                ch: ' ',
                                attrs,
                                padding: preceding_wide_base_visible.take().unwrap_or(true),
                                blank_erase: BlankErase::Explicit,
                            },
                        );
                    }
                    col = col.saturating_add(1);
                    glyph_idx += 1;
                    continue;
                }

                let attrs = self.packed_attrs_for_run(glyph.face_id, &mut face_run);
                let base_visible = visible_cell(col, self.desired.width).is_some();
                // Composite glyphs (base char + grapheme-cluster
                // extenders) occupy one cell whose content is the full
                // cluster string, mirroring GNU's COMPOSITE_GLYPH.
                match &glyph.glyph_type {
                    GlyphType::AutomaticComposite { text, terminal } => {
                        let direction = glyph.resolved_bidi_direction();
                        for visual_offset in 0..terminal.cells.len() {
                            let cell = terminal
                                .visual_cell(direction, visual_offset)
                                .expect("visual terminal-cell offset is in bounds");
                            if col >= screen_width {
                                break;
                            }
                            let base_col = col;
                            if let Some(visible_col) = visible_cell(col, self.desired.width) {
                                self.desired.set_packed_cluster(
                                    screen_row,
                                    visible_col,
                                    PackedClusterCell {
                                        ch: cell.base,
                                        extenders: &cell.extenders,
                                        attrs,
                                        padding: false,
                                    },
                                );
                            }
                            col = col.saturating_add(1);
                            for _ in 1..cell.width_cols {
                                if col >= screen_width {
                                    break;
                                }
                                if let Some(visible_col) = visible_cell(col, self.desired.width) {
                                    self.set_desired_packed_glyph_cell(
                                        screen_row,
                                        visible_col,
                                        PackedScalarCell {
                                            ch: ' ',
                                            attrs,
                                            padding: visible_cell(base_col, self.desired.width)
                                                .is_some(),
                                            blank_erase: BlankErase::Explicit,
                                        },
                                    );
                                }
                                col = col.saturating_add(1);
                            }
                        }

                        // Layout retains one source-position padding glyph per
                        // remaining character.  The terminal plan above owns
                        // their cells, so consume those metadata-only members.
                        let source_paddings = text.chars().count().saturating_sub(1);
                        let present_paddings = glyphs[glyph_idx + 1..]
                            .iter()
                            .take(source_paddings)
                            .take_while(|next| is_run_member_padding_cell(next))
                            .count();
                        glyph_idx += present_paddings;
                    }
                    GlyphType::Composite { text } => {
                        // A contextual-shaping run (Arabic, Indic) is the base
                        // Composite followed by one per-letter grapheme padding
                        // cell per following letter. The GUI shapes the whole
                        // run from the base Composite, but a terminal cannot —
                        // so lay the run out one grapheme per column, visually
                        // reversed for right-to-left, mirroring GNU's term.c.
                        // A plain grapheme cluster (emoji, base+combining) has no
                        // such grapheme paddings and stays a single cell.
                        let run_paddings: Vec<String> = glyphs[glyph_idx + 1..]
                            .iter()
                            .take_while(|g| is_run_member_padding_cell(g))
                            .map(cell_grapheme_string)
                            .collect();
                        if run_paddings.is_empty() {
                            self.write_grapheme_cell(screen_row, &mut col, text, attrs);
                        } else {
                            // Paddings hold the run's letters after the base, in
                            // logical order; the base cell's own grapheme is the
                            // run text with that suffix removed.
                            let tail: String = run_paddings.concat();
                            let g0 = text.strip_suffix(tail.as_str()).unwrap_or(text);
                            let mut graphemes: Vec<&str> =
                                Vec::with_capacity(run_paddings.len() + 1);
                            graphemes.push(g0);
                            graphemes.extend(run_paddings.iter().map(String::as_str));
                            match glyph.resolved_bidi_direction() {
                                ResolvedBidiDirection::LeftToRight => {}
                                ResolvedBidiDirection::RightToLeft => graphemes.reverse(),
                            }
                            let consumed = graphemes.len() - 1;
                            for grapheme in graphemes {
                                if col >= screen_width {
                                    break;
                                }
                                self.write_grapheme_cell(screen_row, &mut col, grapheme, attrs);
                            }
                            glyph_idx += consumed;
                        }
                    }
                    GlyphType::Stretch { width_cols } => {
                        let width_cols = usize::from((*width_cols).max(1));
                        for _ in 0..width_cols {
                            if col >= screen_width {
                                break;
                            }
                            if let Some(col) = visible_cell(col, self.desired.width) {
                                self.set_desired_packed_glyph_cell(
                                    screen_row,
                                    col,
                                    PackedScalarCell {
                                        ch: ' ',
                                        attrs,
                                        padding: false,
                                        blank_erase: self.blank_erase_for_packed(
                                            glyph.face_id,
                                            attrs,
                                            &mut default_face,
                                        ),
                                    },
                                );
                            }
                            col = col.saturating_add(1);
                        }
                    }
                    GlyphType::Surface { width_cols, .. } => {
                        // A shader surface is GPU-only; a terminal cannot draw
                        // it. Fill its reserved columns with a visible labeled
                        // placeholder instead of blank space (surfaces are a
                        // neomacs extension, so there is no GNU TTY behavior to
                        // match). This also occupies the full width_cols, which
                        // the single-char fallthrough arm would not.
                        let width_cols = usize::from((*width_cols).max(1));
                        for ch in surface_tty_placeholder(width_cols).chars() {
                            if col >= screen_width {
                                break;
                            }
                            if let Some(col) = visible_cell(col, self.desired.width) {
                                self.set_desired_packed_glyph_cell(
                                    screen_row,
                                    col,
                                    PackedScalarCell {
                                        ch,
                                        attrs,
                                        padding: false,
                                        blank_erase: BlankErase::Explicit,
                                    },
                                );
                            }
                            col = col.saturating_add(1);
                        }
                    }
                    GlyphType::Glyphless { presentation, .. } => {
                        use neomacs_display_protocol::glyph_matrix::GlyphlessPresentation;
                        match presentation {
                            // GNU term.c `produce_glyphless_glyph`: graphical
                            // thin-space is one pixel, but a terminal has no
                            // sub-cell space and emits one canonical blank.
                            GlyphlessPresentation::ThinSpace => {
                                if let Some(col) = visible_cell(col, self.desired.width) {
                                    self.set_desired_packed_glyph_cell(
                                        screen_row,
                                        col,
                                        PackedScalarCell {
                                            ch: ' ',
                                            attrs,
                                            padding: false,
                                            blank_erase: BlankErase::Explicit,
                                        },
                                    );
                                }
                                col = col.saturating_add(1);
                            }
                            // These presentations retain their source scalar
                            // and method in the protocol. Their complete boxed
                            // terminal lowering is intentionally centralized
                            // here rather than inferred from pixel width.
                            GlyphlessPresentation::EmptyBox | GlyphlessPresentation::HexCode => {
                                let ch = glyph_to_char(glyph);
                                if let Some(col) = visible_cell(col, self.desired.width) {
                                    self.set_desired_packed_glyph_cell(
                                        screen_row,
                                        col,
                                        PackedScalarCell {
                                            ch,
                                            attrs,
                                            padding: false,
                                            blank_erase: BlankErase::Explicit,
                                        },
                                    );
                                }
                                col = col.saturating_add(1);
                            }
                        }
                    }
                    GlyphType::Char { ch } if neovm_core::encoding::char_width(*ch) == 0 => {
                        // GNU `append_glyph` appends no terminal glyph for an
                        // ordinary zero-width character.  Only a character
                        // captured inside an automatic composition can acquire
                        // a base cell or extend the previous composed cell.
                    }
                    _ => {
                        // A wide base in the final screen column has no room
                        // for its padding half: the terminal blanks it while
                        // the model would keep it. GNU never emits a
                        // partially visible multi-column glyph; write the
                        // space it would show instead.
                        let ch = if glyph.wide && col + 1 >= screen_width {
                            ' '
                        } else {
                            glyph_to_char(glyph)
                        };
                        if let Some(col) = visible_cell(col, self.desired.width) {
                            self.set_desired_packed_glyph_cell(
                                screen_row,
                                col,
                                PackedScalarCell {
                                    ch,
                                    attrs,
                                    padding: false,
                                    blank_erase: if ch == ' ' {
                                        self.blank_erase_for_packed(
                                            glyph.face_id,
                                            attrs,
                                            &mut default_face,
                                        )
                                    } else {
                                        BlankErase::Explicit
                                    },
                                },
                            );
                        }
                        col = col.saturating_add(1);

                        let next_is_explicit_padding = glyph.wide
                            && glyphs
                                .get(glyph_idx + 1)
                                .is_some_and(|next_glyph| next_glyph.padding);
                        if glyph.wide && !next_is_explicit_padding && col < screen_width {
                            if let Some(col) = visible_cell(col, self.desired.width) {
                                self.set_desired_packed_glyph_cell(
                                    screen_row,
                                    col,
                                    PackedScalarCell {
                                        ch: ' ',
                                        attrs,
                                        padding: base_visible,
                                        blank_erase: BlankErase::Explicit,
                                    },
                                );
                            }
                            col = col.saturating_add(1);
                        }
                    }
                }
                preceding_wide_base_visible = glyph.wide.then_some(base_visible);
                glyph_idx += 1;
            }

            if area == GlyphArea::Text {
                let right_edge = if neovm_core::window::posn_object_extent_mode().enabled() {
                    neomacs_display_protocol::posn_object_extent::tty_text_fill_right_edge(
                        area_layout,
                        !glyph_row.glyphs[GlyphArea::RightMargin.index()].is_empty(),
                        char_width,
                        frame_origin_col,
                        screen_width,
                    )
                } else {
                    if glyph_row.glyphs[GlyphArea::RightMargin.index()].is_empty() {
                        match area_layout.placement(GlyphArea::Text) {
                            GlyphAreaPlacement::Structural(geometry) => frame_origin_col
                                .saturating_add(
                                    (geometry.bounds().right() / char_width).round() as i64
                                ),
                            GlyphAreaPlacement::FollowingPreviousArea => screen_width,
                        }
                    } else {
                        match area_layout.placement(GlyphArea::RightMargin) {
                            GlyphAreaPlacement::Structural(geometry) => frame_origin_col
                                .saturating_add((geometry.bounds().x / char_width).round() as i64),
                            GlyphAreaPlacement::FollowingPreviousArea => frame_origin_col
                                .saturating_add(
                                    (area_layout
                                        .structural_coverage()
                                        .map(|coverage| coverage.right())
                                        .unwrap_or(self.desired.width as f32)
                                        / char_width)
                                        .round() as i64,
                                ),
                        }
                    }
                };
                // GNU's terminal branch of `extend_face_to_end_of_line`
                // materializes the whole remaining text area. Without an
                // explicit `:extend` face, its attr-filtered face LOOKS
                // default. It is nevertheless a non-default logical face when
                // the newline/source face was non-default, and thus fails
                // CHAR_GLYPH_SPACE_P (the font-lock comment case).
                //
                // The logical end of a reversed row is its visually LEFT-most
                // glyph (the row array is in visual order), so the
                // end-of-line face is taken from there, not from `rfind`.
                let end_glyph = if glyph_row.reversed_p {
                    glyphs.iter().find(|glyph| !glyph.padding)
                } else {
                    glyphs.iter().rfind(|glyph| !glyph.padding)
                };
                let blank_erase = if glyph_row.ends_at_zv {
                    BlankErase::DefaultFace
                } else {
                    end_glyph
                        .map(|glyph| {
                            self.blank_erase_for_packed(
                                glyph.face_id,
                                PackedCellAttrs::new(self.resolve_attrs(glyph.face_id)),
                                &mut default_face,
                            )
                        })
                        .unwrap_or(BlankErase::DefaultFace)
                };
                // A reversed row's lead cells are the prepended extend-face
                // blanks; paint them exactly like the forward tail.
                if let Some((area_left, glyph_start)) = text_area_origin
                    && glyph_row.reversed_p
                    && glyph_start > area_left
                {
                    let _ = self.fill_text_area_blanks(
                        state,
                        owner,
                        glyph_row.role,
                        screen_row,
                        frame_origin_col,
                        local_row,
                        area_left,
                        glyph_start,
                        blank_erase,
                    );
                }
                if col < right_edge {
                    // Keep the pre-refactor contract: the text-area tail
                    // advances the pen, so a FollowingPreviousArea right
                    // margin starts where the filled text area ended.
                    col = self.fill_text_area_blanks(
                        state,
                        owner,
                        glyph_row.role,
                        screen_row,
                        frame_origin_col,
                        local_row,
                        col,
                        right_edge,
                        blank_erase,
                    );
                }
            }
        }

        // On TTY frames GNU has one terminal cursor, positioned after
        // glyph output by `tty_set_cursor`; row cursor markers do not
        // become painted cell attributes.
    }
}

/// An index obtained while enumerating one window's matrix rows.
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
struct WindowMatrixRowIndex(usize);

/// A signed terminal row coordinate, before clipping to the visible grid.
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
struct TerminalGridRow(i64);

impl TerminalGridRow {
    #[inline]
    const fn get(self) -> i64 {
        self.0
    }

    #[inline]
    fn visible_index(self, height: TerminalGridHeight) -> Option<usize> {
        visible_cell(self.0, height.0)
    }
}

/// A signed terminal column coordinate, including a child frame's origin.
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
struct TerminalGridColumn(i64);

impl TerminalGridColumn {
    #[inline]
    const fn get(self) -> i64 {
        self.0
    }
}

/// The number of rows in the terminal grid, distinct from a matrix index.
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
struct TerminalGridHeight(usize);

const _: () = {
    assert!(std::mem::size_of::<TerminalGridRow>() == std::mem::size_of::<i64>());
    assert!(std::mem::size_of::<TerminalGridColumn>() == std::mem::size_of::<i64>());
    assert!(std::mem::size_of::<TerminalGridHeight>() == std::mem::size_of::<usize>());
    assert!(std::mem::size_of::<WindowMatrixRowIndex>() == std::mem::size_of::<usize>());
};

/// Vertical placement borrowed from one immutable frame and window entry.
///
/// The rasterizer and painter keys use this single projection. Keeping the
/// source borrows and role with its result prevents horizontal placement from
/// accidentally using a different source. Nothing is retained between frames.
#[derive(Clone, Copy, Debug)]
struct WindowRowAnchor<'frame> {
    state: &'frame FrameDisplayState,
    entry: &'frame WindowMatrixEntry,
    role: GlyphRowRole,
    row_bounds: Rect,
    grid_row: TerminalGridRow,
}

impl<'frame> WindowRowAnchor<'frame> {
    #[inline]
    fn new(
        state: &'frame FrameDisplayState,
        entry: &'frame WindowMatrixEntry,
        role: GlyphRowRole,
        row: WindowMatrixRowIndex,
        origin: TerminalGridRow,
    ) -> Self {
        let char_h = state.char_height.max(1.0);
        let row_bounds = entry.row_pixel_bounds(role);
        let row_base = origin.get() + (row_bounds.y / char_h).round().max(0.0) as i64;
        // VPOS is a matrix index on a terminal. GUI pixel_y/height_px must
        // neither stretch nor skip terminal rows.
        let grid_row = TerminalGridRow(row_base.saturating_add(usize_to_i64_saturating(row.0)));
        Self {
            state,
            entry,
            role,
            row_bounds,
            grid_row,
        }
    }
}

/// Full placement, needed only when a row will be painted or keyed.
#[derive(Clone, Copy, Debug)]
struct WindowRowPlacement {
    row_bounds: Rect,
    area_layout: GlyphRowAreaLayout,
    /// The screen column the row's glyphs start from.
    row_col: TerminalGridColumn,
    /// The terminal row the row is written to.
    grid_row: TerminalGridRow,
}

impl WindowRowPlacement {
    #[inline]
    fn new(anchor: WindowRowAnchor<'_>, origin_col: TerminalGridColumn) -> Self {
        let char_w = anchor.state.char_width.max(1.0);
        // Mirror FrameDisplayState::materialize(): buffer text rows are
        // laid out relative to the GNU TEXT_AREA, while mode-line,
        // header-line, tab-line, and minibuffer chrome remain
        // window-wide.  This is the TTY side of GNU's glyph matrix
        // margin reservation in dispnew.c: text-area glyph pointers are
        // offset past left margin columns, chrome rows are not.
        let area_layout = anchor
            .state
            .glyph_row_area_layout(anchor.entry, anchor.role);
        let row_col = TerminalGridColumn(
            origin_col.get() + (anchor.row_bounds.x / char_w).round().max(0.0) as i64,
        );
        Self {
            row_bounds: anchor.row_bounds,
            area_layout,
            row_col,
            grid_row: anchor.grid_row,
        }
    }
}

fn usize_to_i64_saturating(value: usize) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn visible_cell(value: i64, limit: usize) -> Option<usize> {
    usize::try_from(value).ok().filter(|value| *value < limit)
}

fn visible_cell_range(start: i64, extent: usize, limit: usize) -> std::ops::Range<usize> {
    let limit = usize_to_i64_saturating(limit);
    let end = start.saturating_add(usize_to_i64_saturating(extent));
    let visible_start = start.clamp(0, limit);
    let visible_end = end.clamp(visible_start, limit);
    visible_start as usize..visible_end as usize
}

/// Hash of one grid row, used only to ACCELERATE scroll matching; equality
/// of the actual cells is always verified before a match is trusted, so a
/// collision can cost time but never correctness.
fn row_hash(row: &[TtyCell]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    for c in row {
        h.write_u32(c.ch() as u32);
        c.attrs().fg.hash(&mut h);
        c.attrs().bg.hash(&mut h);
        h.write_u8(
            (c.attrs().bold as u8)
                | ((c.attrs().italic as u8) << 1)
                | ((c.attrs().strikethrough as u8) << 2)
                | ((c.attrs().inverse as u8) << 3)
                | ((c.padding() as u8) << 4),
        );
        h.write_u8(match c.blank_erase() {
            BlankErase::DefaultFace => 0,
            BlankErase::Explicit => 1,
        });
        h.write_u8(match c.materialization() {
            CellMaterialization::Erased => 0,
            CellMaterialization::Written => 1,
        });
        h.write_u8(match c.terminal_advance() {
            TerminalAdvance::OneColumn => 0,
            TerminalAdvance::TerminalResolved => 1,
        });
        h.write_u8(c.attrs().underline);
        if let Some(e) = c.extenders() {
            h.write(e.as_bytes());
        }
    }
    h.finish()
}

/// A vertical scroll detected between the current and desired grids:
/// desired row `i` equals current row `i + delta` for every `i` in
/// `rows.start .. rows.end - delta.max(0)` (and symmetrically for negative
/// delta). Emitting a terminal region scroll makes those rows identical
/// without retransmitting them.
struct DetectedScroll {
    top: usize,
    bottom: usize, // inclusive
    delta: isize,  // >0: content moves up (scroll down through the buffer)
}

/// Find the single dominant vertical shift between the grids, if any.
///
/// GNU infers scrolls with an O(rows^2) dynamic program over
/// baud-rate-based insert/delete-line cost matrices (scroll.c
/// calculate_scrolling), a design for terminals where IL/DL had per-line
/// padding costs. Modern terminals all support region scrolls (DECSTBM +
/// SU/SD), so the decision collapses to "is there a shift with a long
/// matching run": vote for candidate deltas by row-hash equality, verify
/// the best run cell-by-cell, done in O(rows) hashes + one run of row
/// comparisons. (Neovim receives scroll deltas semantically from its core;
/// a layout-provided hint can replace the inference here the same way
/// later.)
fn detect_scroll(
    current: &TtyGrid,
    desired: &TtyGrid,
    seed: Option<isize>,
    signatures: Option<&mut damage::RowSignatures>,
) -> Option<DetectedScroll> {
    const MIN_RUN: usize = 4;
    let (w, h) = (desired.width, desired.height);
    if w != current.width || h != current.height || h < MIN_RUN + 1 {
        return None;
    }
    // A carried, unwritten desired row is byte-identical to the current row
    // at the same index by construction: give BOTH sides a per-row sentinel
    // instead of hashing 2x row cells. Default blank rows get the same
    // stationary treatment. Moving them saves no output (EL already clears a
    // whole row), and counting a large blank band as a shifted content run
    // makes us scroll where GNU's cost model chooses a repaint. Row-unique
    // sentinels keep both kinds stationary (old == new at r) while never
    // matching across rows.
    if let Some(signatures) = signatures {
        let (old_hash, new_hash) = signatures.scroll_hashes(current, desired);
        return detect_scroll_from_hashes(current, desired, seed, &old_hash, &new_hash);
    }
    let carried_sentinel = |r: usize| desired.row_provably_unchanged(r).then_some(r as u64);
    let default_blank_sentinel = |grid: &TtyGrid, r: usize| {
        let row = &grid.cells[r * w..(r + 1) * w];
        row.iter()
            .all(|cell| cell == &TtyCell::default())
            .then_some(DEFAULT_BLANK_SENTINEL | r as u64)
    };
    let old_hash: Vec<u64> = (0..h)
        .map(|r| {
            carried_sentinel(r)
                .map(|row| CARRIED_SENTINEL | row)
                .or_else(|| default_blank_sentinel(current, r))
                .unwrap_or_else(|| row_hash(&current.cells[r * w..(r + 1) * w]))
        })
        .collect();
    let new_hash: Vec<u64> = (0..h)
        .map(|r| {
            carried_sentinel(r)
                .map(|row| CARRIED_SENTINEL | row)
                .or_else(|| default_blank_sentinel(desired, r))
                .unwrap_or_else(|| row_hash(&desired.cells[r * w..(r + 1) * w]))
        })
        .collect();
    detect_scroll_from_hashes(current, desired, seed, &old_hash, &new_hash)
}

/// Row-identity sentinels of [`detect_scroll`]: a carried, unwritten desired
/// row and a default blank row stay stationary (old == new at r) and never
/// match across rows.
pub(super) const CARRIED_SENTINEL: u64 = 1 << 63;
pub(super) const DEFAULT_BLANK_SENTINEL: u64 = 1 << 62;

/// The rest of [`detect_scroll`], given both grids' row hashes.
fn detect_scroll_from_hashes(
    current: &TtyGrid,
    desired: &TtyGrid,
    seed: Option<isize>,
    old_hash: &[u64],
    new_hash: &[u64],
) -> Option<DetectedScroll> {
    const MIN_RUN: usize = 4;
    let h = desired.height;
    // Changed band: rows outside it already match in place.
    let top = (0..h).find(|&r| old_hash[r] != new_hash[r])?;
    let bottom = (0..h).rfind(|&r| old_hash[r] != new_hash[r])?;

    // The layout engine's own scroll verdict, when present, names the delta
    // outright: verify it with the same run machinery and skip the voting.
    // A wrong or stale seed simply fails verification and costs nothing.
    if let Some(delta) = seed
        && delta != 0
        && let Some(found) = verify_delta(current, desired, old_hash, new_hash, top, bottom, delta)
    {
        return Some(found);
    }

    // Vote for deltas using positions of equal hashes inside the band.
    let mut by_hash: rustc_hash::FxHashMap<u64, Vec<usize>> = rustc_hash::FxHashMap::default();
    for (r, &hash) in old_hash.iter().enumerate().take(bottom + 1).skip(top) {
        by_hash.entry(hash).or_default().push(r);
    }
    let mut votes: rustc_hash::FxHashMap<isize, usize> = rustc_hash::FxHashMap::default();
    for (i, hash) in new_hash.iter().enumerate().take(bottom + 1).skip(top) {
        if let Some(js) = by_hash.get(hash) {
            for &j in js {
                if i != j {
                    *votes.entry(j as isize - i as isize).or_default() += 1;
                }
            }
        }
    }
    let (&delta, &n) = votes.iter().max_by_key(|entry| *entry.1)?;
    if n < MIN_RUN || delta == 0 {
        return None;
    }
    verify_delta(current, desired, old_hash, new_hash, top, bottom, delta)
}

/// Verify a candidate scroll delta: find the longest contiguous run where
/// desired row `i` equals current row `i + delta` with REAL cell equality
/// (hashes only route; a collision can cost time, never correctness), and
/// return the covering region when the run is long enough to pay for a
/// region scroll. Rows with terminal-resolved advances are excluded: moving
/// their logical cells cannot prove where an emulator physically placed them.
fn verify_delta(
    current: &TtyGrid,
    desired: &TtyGrid,
    old_hash: &[u64],
    new_hash: &[u64],
    top: usize,
    bottom: usize,
    delta: isize,
) -> Option<DetectedScroll> {
    const MIN_RUN: usize = 4;
    let (w, h) = (desired.width, desired.height);
    let row_eq = |i: usize| -> bool {
        let j = i as isize + delta;
        if j < 0 || j as usize >= h {
            return false;
        }
        let j = j as usize;
        if new_hash[i] != old_hash[j] {
            return false;
        }
        let d = &desired.cells[i * w..(i + 1) * w];
        let c = &current.cells[j * w..(j + 1) * w];
        d == c && !row_has_terminal_resolved_advance(d)
    };
    let (mut best_lo, mut best_len) = (0usize, 0usize);
    let mut run_lo: Option<usize> = None;
    for i in top..=bottom + 1 {
        if i <= bottom && row_eq(i) {
            run_lo.get_or_insert(i);
        } else if let Some(lo) = run_lo.take()
            && i - lo > best_len
        {
            best_lo = lo;
            best_len = i - lo;
        }
    }
    if best_len < MIN_RUN {
        return None;
    }
    // The region covers the matched run plus the rows the scroll exposes.
    let (top, bottom) = if delta > 0 {
        (best_lo, best_lo + best_len - 1 + delta as usize)
    } else {
        (
            best_lo.checked_sub((-delta) as usize)?,
            best_lo + best_len - 1,
        )
    };
    if bottom >= h {
        return None;
    }
    Some(DetectedScroll { top, bottom, delta })
}

/// Detect an in-line horizontal shift of the row tail (one insertion or
/// deletion of up to MAX_SHIFT cells at `first_changed`), returning the op
/// and the post-shift model row (shifted content with the fresh cells
/// poisoned). Refusal rules — each one load-bearing:
/// - any padding cell in either row: a wide base pushed against or off the
///   right edge is blanked by the terminal but kept by the model, and no
///   later diff can see the difference (both grids agree);
/// - any terminal-resolved cell: Unicode/cluster width bookkeeping differs per
///   emulator (the same exclusion every cursor-addressing optimization uses);
/// - the suffix equality runs to the PHYSICAL row end, never a sub-span, so
///   vertically split windows (divider glyphs) refuse naturally.
fn detect_row_shift(
    row: u16,
    desired_row: &[TtyCell],
    current_row: &[TtyCell],
    first_changed: usize,
) -> Option<(TermOp, Vec<TtyCell>)> {
    const MAX_SHIFT: usize = 8;
    const MIN_SAVED_CELLS: usize = 8;
    let width = desired_row.len();
    if row_has_terminal_resolved_advance(desired_row)
        || row_has_terminal_resolved_advance(current_row)
    {
        return None;
    }
    let poison = {
        let mut cell = TtyCell::default();
        cell.set_ch('\0');
        cell
    };
    for d in 1..=MAX_SHIFT.min(width.saturating_sub(first_changed + 1)) {
        // Insertion: desired[first+d..] == current[first..width-d].
        let suffix = width - first_changed - d;
        if suffix >= MIN_SAVED_CELLS
            && desired_row[first_changed + d..] == current_row[first_changed..width - d]
            && carries_shiftable_content(&current_row[first_changed..width - d])
        {
            let mut shifted = current_row.to_vec();
            // TtyCell is not Copy (cluster extenders); rotate moves.
            shifted[first_changed..].rotate_right(d);
            shifted[first_changed..first_changed + d].fill(poison.clone());
            let count = std::num::NonZeroU16::new(d as u16)?;
            return Some((
                TermOp::InsertCells {
                    row,
                    at: first_changed as u16,
                    count,
                },
                shifted,
            ));
        }
        // Deletion: desired[first..width-d] == current[first+d..].
        if suffix >= MIN_SAVED_CELLS
            && desired_row[first_changed..width - d] == current_row[first_changed + d..]
            && carries_shiftable_content(&current_row[first_changed + d..])
        {
            let mut shifted = current_row.to_vec();
            shifted[first_changed..].rotate_left(d);
            shifted[width - d..].fill(poison.clone());
            let count = std::num::NonZeroU16::new(d as u16)?;
            return Some((
                TermOp::DeleteCells {
                    row,
                    at: first_changed as u16,
                    count,
                },
                shifted,
            ));
        }
    }
    None
}

/// A desired cell that erase-to-EOL may paint instead of writing.
///
/// The erased cell a terminal produces is "space in the current background":
/// Exact terminal parity preserves more than visible pixels: EL creates an
/// unwritten cell in the active background, so it cannot replace a space whose
/// foreground or attributes were explicitly written even when those settings
/// are visually inert on a blank. The background must match the erase's BCE
/// fill, which the caller guarantees by grouping the tail by one uniform bg.
fn erasable_blank(cell: &TtyCell) -> bool {
    cell.ch() == ' '
        && cell.blank_erase() == BlankErase::DefaultFace
        && !cell.padding()
        && cell.extenders().is_none()
        && cell.attrs().fg.is_none()
        && !cell.attrs().bold
        && !cell.attrs().italic
        && cell.attrs().underline == 0
        && !cell.attrs().strikethrough
        && !cell.attrs().inverse
}

/// Whether a run a horizontal shift would preserve is worth preserving.
///
/// GNU's `update_frame_line` (dispnew.c) strips trailing spaces from both the
/// old and the new row before it computes `begmatch`/`endmatch`, so blanks past
/// a row's logical end never count toward what an insert/delete-char saves. A
/// run of default blanks trivially matches any other run of default blanks, so
/// without this the detector "saves" a suffix carrying nothing: a row going
/// wholly blank matches as a left shift of exactly its old content's width.
/// That costs more bytes than the erase GNU emits and leaves a physically
/// different terminal — DCH shifts written blanks in, EL leaves cells
/// unwritten. A space that carries a background is real content and still
/// shifts, matching GNU's `colored_spaces_p`.
fn carries_shiftable_content(run: &[TtyCell]) -> bool {
    run.iter()
        .any(|cell| !erasable_blank(cell) || cell.attrs().bg.is_some())
}

/// Return the start and background of the physical row's uniform erasable
/// blank tail, without scanning before `search_start`.
fn uniform_erasable_tail(
    row: &[TtyCell],
    search_start: usize,
) -> Option<(usize, Option<TerminalColor>)> {
    let mut cells = row.get(search_start..)?.iter().enumerate().rev();
    let (last_offset, last) = cells.next()?;
    if !erasable_blank(last) {
        return None;
    }

    let background = last.attrs().bg;
    let mut split = search_start + last_offset;
    for (offset, cell) in cells {
        if !erasable_blank(cell) || cell.attrs().bg != background {
            break;
        }
        split = search_start + offset;
    }
    Some((split, background))
}

/// Mark one desired row's uniform erasable blank tail erased (see
/// [`TtyRif::normalize_desired_blank_tails`]).
fn normalize_row_blank_tail(row: &mut [TtyCell], blank_tail: BlankTailMethod) {
    let Some((split, bg)) = uniform_erasable_tail(row, 0) else {
        return;
    };
    if !blank_tail.can_erase(bg) {
        return;
    }
    for cell in &mut row[split..] {
        cell.set_materialization(CellMaterialization::Erased);
    }
}

/// Resolve GNU's typed logical shrink into a capability-safe terminal erase.
/// Equal-length and growing rows cannot produce an erase through this seam.
fn logical_tail_erase(
    desired_row: &[TtyCell],
    update: LogicalTailUpdate,
    blank_tail: BlankTailMethod,
) -> Option<(usize, Option<TerminalColor>)> {
    let LogicalTailUpdate::EraseFrom(from) = update else {
        return None;
    };
    let (split, background) = uniform_erasable_tail(desired_row, 0)?;
    (split == from.as_usize() && blank_tail.can_erase(background)).then_some((split, background))
}

fn row_has_terminal_resolved_advance(row: &[TtyCell]) -> bool {
    row.iter()
        .any(|cell| cell.terminal_advance() == TerminalAdvance::TerminalResolved)
}

// ---------------------------------------------------------------------------
// ANSI helper functions
// ---------------------------------------------------------------------------

/// Write an ANSI CUP (cursor position) escape sequence.
/// Row and col are 1-based.
fn write_cursor_goto(buf: &mut Vec<u8>, row: u16, col: u16) {
    use std::io::Write;
    let _ = write!(buf, "\x1b[{};{}H", row, col);
}

/// GNU `tty_hide_cursor` (src/term.c:345-357): the entry's `vi`, or nothing
/// for an entry without one (its cursor then stays where it is drawn, as on
/// GNU).
fn write_hide_cursor(buf: &mut Vec<u8>) {
    with_capabilities(|caps| write_hide_cursor_with(buf, caps));
}

/// GNU `tty_clear_frame` emits `TS_clr_frame` from the entry's `cl`.
/// The padded-control renderer handles entries requiring tputs delays.
fn write_clear_screen_with(buf: &mut Vec<u8>, caps: &TtyAttributeCapabilities) {
    if let Some(sequence) = &caps.clear_screen {
        buf.extend_from_slice(sequence);
    }
}

fn write_hide_cursor_with(buf: &mut Vec<u8>, caps: &TtyAttributeCapabilities) {
    if let Some(vi) = caps.cursor_invisible.as_deref() {
        buf.extend_from_slice(vi);
    }
}

/// GNU `tty_show_cursor` (src/term.c:362-372): the entry's `ve`, then its
/// `vs` when `visible-cursor' is non-nil.  Both are optional in the entry
/// and emitted only when present (`OUTPUT_IF`).
fn write_show_cursor(buf: &mut Vec<u8>, very_visible: bool) {
    with_capabilities(|caps| write_show_cursor_with(buf, caps, very_visible));
}

fn write_show_cursor_with(buf: &mut Vec<u8>, caps: &TtyAttributeCapabilities, very_visible: bool) {
    if let Some(ve) = caps.cursor_normal.as_deref() {
        buf.extend_from_slice(ve);
    }
    if very_visible && let Some(vs) = caps.cursor_visible.as_deref() {
        buf.extend_from_slice(vs);
    }
}

/// DECSCUSR (`CSI Ps SP q`) with the parameter
/// [`TerminalCursorShapeMemory::control_for`] chose: 0 restores the
/// terminal's default cursor, 4 and 6 are the steady underline and bar.
fn write_cursor_shape_control(buf: &mut Vec<u8>, ps: u8) {
    use std::io::Write;
    let _ = write!(buf, "\x1b[{ps} q");
}

// --- Terminal color depth (issue #154) ------------------------------------
//
// GNU emits a colour only when the terminal has colours at all -- `turn_on_face`
// guards the whole colour block with `if (tty->TN_max_colors > 0)`
// (src/term.c:2092) -- and then emits the number the realized face carries.
// There is no quantizer here and there cannot be one: the palette that number
// was searched in is `tty-color-alist`, registered per terminal by
// `lisp/term/<TERM>.el` and modifiable by `tty-color-define`, so a table held
// here could only ever be a guess at Lisp data. Ledgers 108 and 153 each
// removed one such guess; this removes the last one by removing the question.

/// This terminal's capabilities, as GNU keeps them on `struct tty_display_info`.
///
/// One record, read by every emission path, so the color depth and the attribute
/// capabilities cannot be answered from two different places. Defaults to
/// [`TtyAttributeCapabilities::full`] so an uninitialised path (a test, a
/// terminfo entry that cannot be read) keeps the previous behavior instead of
/// silently dropping highlighting.
static CAPABILITIES: std::sync::LazyLock<std::sync::RwLock<TtyAttributeCapabilities>> =
    std::sync::LazyLock::new(|| std::sync::RwLock::new(TtyAttributeCapabilities::full()));

/// Register what this terminal can render — the terminfo answers GNU reads in
/// `init_tty`. Called once at TTY init from the frontend.
pub fn set_capabilities(caps: TtyAttributeCapabilities) {
    if let Ok(mut slot) = CAPABILITIES.write() {
        *slot = caps;
    }
}

/// Whether this terminal has colours at all -- GNU's
/// `if (tty->TN_max_colors > 0)` around the whole colour block of `turn_on_face`
/// (src/term.c:2092). It is the only thing the writer still asks about colour
/// depth: WHICH colour to write was decided at face realization.
fn terminal_has_colors(caps: &TtyAttributeCapabilities) -> bool {
    caps.color_cells() > 0
}

/// The fixed ANSI spelling of a palette index -- `\E[3Nm` below 8,
/// `\E[9(N-8)m` through 15, `\E[38;5;Nm` above.
///
/// This is NOT what a terminal with a readable entry gets any more: GNU spells
/// a colour with `tparam (tty->TS_set_foreground, ...)`, i.e. with the entry's
/// own `setaf`, and so does [`write_terminal_color`] whenever the record
/// carries one.  It survives as the fallback for a terminal whose terminfo
/// entry could not be read at all, where GNU exits with "terminal type not
/// defined" (src/term.c:4880-4890) and this port keeps running -- the same
/// shape GNU installs itself for `tty-color-mode` 8,
/// `tty->TS_set_foreground = "\033[3%p1%dm"` (src/term.c:2300-2301).
///
/// Ledger 188 measured what applying it everywhere cost: of the 927 terminfo
/// entries this port will start on, 406 have colours and **45 spell `setaf` or
/// `setab` differently from this rule for an index inside their own palette**
/// -- 20 `*-direct` entries, 17 that have only SVr4 `setf`/`setb` (whose colour
/// ORDER is not ANSI's: `qansi` index 1 is `\E[34m`, blue, where this wrote
/// `\E[31m`, red), and 8 more including `foot` (`\E[38:5:Nm`) and
/// `linux-16color` (`\E[3N;22m`).
fn write_indexed_color(buf: &mut Vec<u8>, index: u16, background: bool) {
    use std::io::Write;
    let base = if background { 10 } else { 0 };
    let _ = if index < 8 {
        write!(buf, "\x1b[{}m", 30 + base + index)
    } else if index < 16 {
        write!(buf, "\x1b[{}m", 90 + base + index - 8)
    } else {
        write!(buf, "\x1b[{}8;5;{index}m", 3 + u16::from(background))
    };
}

/// Emit one realized terminal colour, GNU `turn_on_face`'s
/// `tparam (ts, NULL, 0, fg, 0, 0, 0)` / `tparam (ts, NULL, 0, fg >> 16,
/// (fg >> 8) & 0xFF, fg & 0xFF, 0)` (src/term.c:2096-2117).
///
/// `ts` is the terminal's OWN `setaf`/`setab` and the choice between the two
/// call shapes is `tty->TF_rgb_separate`; both live in the capability record's
/// [`TtyColorCapabilities`], which also carries the expander, so this function
/// makes neither decision.  The literal-rule branch below is the
/// no-terminfo-entry fallback documented on [`write_indexed_color`].
fn write_terminal_color(
    buf: &mut Vec<u8>,
    caps: &TtyAttributeCapabilities,
    color: TerminalColor,
    ground: ColorGround,
) {
    use std::io::Write;
    if let Some(colors) = caps.colors.entry() {
        if let Some(sequence) = colors.ground_sequence(ground, color) {
            buf.extend_from_slice(&sequence);
        }
        return;
    }
    // The two remaining states are NOT the same, which is why they are an enum
    // and not an `Option`: `Absent` is GNU rendering the terminal monochrome
    // for want of `op`, and painting it from a rule here would be inventing a
    // colour GNU does not emit.
    if !caps.colors.allows_ansi_fallback() {
        return;
    }
    let background = ground == ColorGround::Background;
    match color {
        TerminalColor::Indexed(index) => write_indexed_color(buf, index, background),
        TerminalColor::Direct { r, g, b } => {
            let _ = write!(buf, "\x1b[{}8;2;{r};{g};{b}m", 3 + u16::from(background));
        }
    }
}

/// The face transition GNU makes between two runs of glyphs:
/// `turn_off_face (OLD)` then `turn_on_face (NEW)` (src/term.c:781-813).
///
/// GNU emits that pair around EVERY run, even when the two runs share a face;
/// skipping it when `current == next` changes no terminal state and only saves
/// bytes, which is why the dedup is here and not in the two halves.
///
/// The read lock is held across the write rather than cloned out of: every
/// capability is now carried as its own bytes, so a getter that cloned the
/// record would allocate six `Vec`s per call, and this is the TTY writer's
/// inner loop.  The `pub fn capabilities()` that did exactly that had no
/// caller left once the writer stopped needing an owned copy, and was deleted:
/// it was `pub`, so the dead-code lint could never have said so (ledger 158's
/// own finding, met again).
fn write_face_transition(buf: &mut Vec<u8>, current: &mut Option<CellAttrs>, next: &CellAttrs) {
    if current.as_ref() == Some(next) {
        return;
    }
    with_capabilities(|caps| {
        if let Some(previous) = current.as_ref() {
            write_turn_off_face(buf, previous, caps);
        }
        write_turn_on_face(buf, next, caps);
    });
    *current = Some(*next);
}

/// GNU's `turn_off_face` for whatever face is still on, leaving the terminal in
/// the state GNU leaves it in after every run: no appearance, default colours.
fn write_face_off(buf: &mut Vec<u8>, current: &mut Option<CellAttrs>) {
    let Some(previous) = current.take() else {
        return;
    };
    with_capabilities(|caps| write_turn_off_face(buf, &previous, caps));
}

/// Run `emit` against the capabilities registered for this terminal.
fn with_capabilities(emit: impl FnOnce(&TtyAttributeCapabilities)) {
    match CAPABILITIES.read() {
        Ok(caps) => emit(&caps),
        Err(_) => emit(&TtyAttributeCapabilities::full()),
    }
}

/// What `turn_off_face` asks about the face it is turning off
/// (src/term.c:2140-2144, :2155, :2160-2164).
fn face_appearance(attrs: &CellAttrs) -> TtyFaceAppearance {
    TtyFaceAppearance {
        any_appearance: attrs.bold
            || attrs.italic
            || attrs.inverse
            || attrs.underline != 0
            || attrs.strikethrough,
        underline: attrs.underline != 0,
        non_default_color: attrs.fg.is_some() || attrs.bg.is_some(),
    }
}

/// GNU `turn_off_face` (src/term.c:2133-2166), emitted where GNU emits it:
/// AFTER the run it belongs to, not before the next one.
///
/// This replaced an unconditional `\E[0m` at the head of every SGR run, which
/// was two divergences at once -- the bytes and the point.  Both halves are
/// measured in ledger 188.  The point: GNU emits nothing at all for a face that
/// carried no appearance and no colour, and emits `me` only for the appearance
/// half; captured from GNU 31.0.90 in a pty on TERM=linux,
///
/// ```text
///   ESC[31m PW188RED ESC[39;49m                     <- colour only: `op`, no `me`
///   ESC[1m ESC[31m PW188BOLDRED ESC[m ^O ESC[39;49m <- bold: `me` = ESC[m^O, then `op`
/// ```
///
/// The bytes: of the 927 entries this port will start on, 460 spell `me`
/// exactly `\E[0m`; 305 spell it `\E[m`; 30 have only padding and 20 have no
/// `me` at all, for both of which GNU emits NOTHING; and 112 spell it other
/// bytes entirely -- `linux` and ten of its variants (`\E[m\017`), the
/// `aixterm`, `vt220`/`vt420`/`vt520`, `prism` and `scoansi` families.
fn write_turn_off_face(buf: &mut Vec<u8>, attrs: &CellAttrs, caps: &TtyAttributeCapabilities) {
    let appearance = face_appearance(attrs);
    // GNU tracks standout separately from face attributes. Our runs are
    // self-contained, so close the paired mode before the following run.
    if caps.exit_attribute_mode.is_none()
        && attrs.inverse
        && let Some(sequence) = &caps.exit_standout_mode
    {
        buf.extend_from_slice(sequence);
    }
    match caps.attribute_exit(appearance) {
        TtyAttributeExit::ExitAttributeMode(sequence)
        | TtyAttributeExit::ExitUnderlineMode(sequence) => buf.extend_from_slice(sequence),
        TtyAttributeExit::Nothing => {}
    }
    if let Some(sequence) = caps.orig_pair(appearance) {
        buf.extend_from_slice(sequence);
    }
}

/// GNU `turn_on_face` (src/term.c:2045-2127): emit each attribute's OWN control
/// sequence, and only when the terminal has one, with GNU's fallbacks — a slant
/// becomes `dim` where there is no `sitm`, and a styled underline becomes a
/// plain one where there is no `Smulx`.
///
/// Every arm here used to spell its sequence as an ANSI literal while asking
/// the capability record only whether the terminal HAD the attribute.  GNU has
/// no such split: `OUTPUT1_IF (tty, tty->TS_enter_bold_mode)` is one field
/// answering both questions, and the split disagreed with the terminal on the
/// database ncurses ships (ledger 186).
///
/// There is no reset step: GNU turns attributes ON here and OFF in
/// [`write_turn_off_face`], and a default colour is spelled by the ABSENCE of a
/// `setaf` rather than by a `\E[39m` this port used to write (ledger 188).
fn write_turn_on_face(buf: &mut Vec<u8>, attrs: &CellAttrs, caps: &TtyAttributeCapabilities) {
    if attrs.bold
        && let Some(sequence) = caps.bold()
    {
        buf.extend_from_slice(sequence);
    }
    if attrs.italic {
        match caps.italic_rendition() {
            TtyItalicRendition::Italic(sequence) => buf.extend_from_slice(sequence),
            // GNU: "Italics not supported, use dim instead."
            TtyItalicRendition::Dim(sequence) => buf.extend_from_slice(sequence),
            TtyItalicRendition::None => {}
        }
    }
    if attrs.underline != 0 {
        // GNU: `if (face->underline == FACE_UNDERLINE_SINGLE
        //           || !tty->TF_set_underline_style)
        //         OUTPUT1_IF (tty, tty->TS_enter_underline_mode);
        //       else ... tparam (tty->TF_set_underline_style, ..., face->underline)'
        // (src/term.c:2076-2085).  The styled expansions come from `Smulx`
        // itself; without it GNU emits the plain `smul` sequence rather than a
        // parameter the terminal cannot read.
        let styled = UnderlineStyle::from_gnu_code(attrs.underline)
            .and_then(|style| caps.styled_underline_sequence(style));
        match styled {
            Some(sequence) => buf.extend_from_slice(sequence),
            None => {
                if let Some(sequence) = caps.underline() {
                    buf.extend_from_slice(sequence);
                }
            }
        }
    }
    if attrs.strikethrough
        && let Some(sequence) = caps.strike_through()
    {
        buf.extend_from_slice(sequence);
    }
    if attrs.inverse
        && let Some(sequence) = caps.standout()
    {
        buf.extend_from_slice(sequence);
    }

    // GNU term.c only emits color SGR for specified TTY colors.
    // `None` mirrors FACE_TTY_DEFAULT_FG_COLOR/BG_COLOR, whose guard is
    // `face_tty_specified_color (fg)` (src/term.c:2099) -- an unspecified
    // colour emits NOTHING here, because the terminal is already at its default
    // pair: `turn_off_face` put it there with `op`.  The whole block is skipped
    // on a terminal with no colours (`TN_max_colors > 0`, src/term.c:2092).
    let colored = terminal_has_colors(caps);
    if let Some(color) = attrs.fg.filter(|_| colored) {
        write_terminal_color(buf, caps, color, ColorGround::Foreground);
    }
    if let Some(color) = attrs.bg.filter(|_| colored) {
        write_terminal_color(buf, caps, color, ColorGround::Background);
    }
    // Last, and inside the same colour block: GNU's `TF_set_underline_color`
    // (src/term.c:2119-2126).  It is installed only alongside
    // `TF_set_underline_style` (src/term.c:4705-4708), so `Smulx` gates it too.
    //
    // The gate is the PRESENCE of `Smulx`, not `supports`: GNU's guard here is
    // `if (ts && face->underline_color)` with no `MAY_USE_WITH_COLORS_P` term,
    // unlike every arm above it.  So a terminal whose `ncv` forbids underline
    // on a colour frame gets no underline from GNU and a colour for it anyway.
    // No entry ncurses ships has both `Smulx` and an `ncv`, so the difference
    // is unobservable; the literal reading is kept because inventing the ncv
    // term here would be inventing a rule GNU does not have.
    if colored
        && caps.styled_underline.is_some()
        && let Some(color) = attrs.underline_color
    {
        write_underline_color(buf, color);
    }
}

/// GNU's `TF_set_underline_color`, which is one fixed string GNU installs
/// itself rather than a capability it reads (src/term.c:4708):
///
/// ```text
///   \e[58:2::%p1%{65536}%/%d:%p1%{256}%/%{255}%&%d:%p1%{255}%&%dm
/// ```
///
/// One parameter -- the realized slot, whole -- divided into three channels.
/// `turn_on_face` guards it with `if (ts && face->underline_color)`, and a
/// realized 0 is therefore indistinguishable from "no underline colour": GNU
/// emits nothing for an explicit black.  Measured on a pty against GNU 31.0.90,
/// TERM=tmux-256color:
///
/// ```text
///   (:underline (:color "red"  :style wave))   \e[4:3m \e[58:2::0:0:1m
///   (:underline (:color "black" :style wave))  \e[4:3m          (no 58)
///   with COLORTERM=truecolor, "red"            \e[4:3m \e[58:2::205:0:0m
/// ```
///
/// so the conflation below 24-bit colour is reproduced deliberately, not
/// inherited by accident.
fn write_underline_color(buf: &mut Vec<u8>, color: TerminalColor) {
    use std::io::Write;
    let pixel = color.realized_pixel();
    if pixel == 0 {
        return;
    }
    let _ = write!(
        buf,
        "\x1b[58:2::{}:{}:{}m",
        pixel >> 16,
        (pixel >> 8) & 0xFF,
        pixel & 0xFF
    );
}

fn write_cell_contents(buf: &mut Vec<u8>, cell: &TtyCell) {
    let mut bytes = [0u8; 4];
    let s = cell.ch().encode_utf8(&mut bytes);
    buf.extend_from_slice(s.as_bytes());
    if let Some(ext) = cell.extenders() {
        buf.extend_from_slice(ext.as_bytes());
    }
}

/// Convert a `Glyph` to its display character.
/// Terminal cells the TEXT_AREA loop will write for `glyphs`.
///
/// The consumption rules live beside the glyph in the display protocol
/// (`terminal_text_area_cells`), because the cursor geometry right-aligns a
/// `reversed_p` row with the same number. The TTY only injects GNU's
/// `CHARACTER_WIDTH` (neovm_core), which the protocol deliberately does not
/// link.
fn text_area_terminal_cells(glyphs: &[Glyph]) -> usize {
    usize::from(terminal_text_area_cells(
        glyphs,
        TerminalCharWidths::new(neovm_core::encoding::char_width),
    ))
}

/// The per-cell grapheme text carried by a run-member padding cell.
fn cell_grapheme_string(glyph: &Glyph) -> String {
    match &glyph.glyph_type {
        GlyphType::Char { ch } => ch.to_string(),
        GlyphType::Composite { text } | GlyphType::AutomaticComposite { text, .. } => {
            text.to_string()
        }
        _ => String::new(),
    }
}

/// Zero-width format joiners/selectors a terminal should not draw as their own
/// glyph: ZWJ, ZWNJ, and the variation selectors (incl. the supplement).
fn is_tty_skippable_format(ch: char) -> bool {
    matches!(
        ch as u32,
        0x200C | 0x200D | 0xFE00..=0xFE0F | 0xE0100..=0xE01EF
    )
}

fn glyph_to_char(glyph: &Glyph) -> char {
    match &glyph.glyph_type {
        GlyphType::Char { ch } => *ch,
        GlyphType::Composite { text } | GlyphType::AutomaticComposite { text, .. } => {
            text.chars().next().unwrap_or(' ')
        }
        GlyphType::Stretch { .. } => ' ',
        GlyphType::Image { .. }
        | GlyphType::Video { .. }
        | GlyphType::Xwidget { .. }
        | GlyphType::Surface { .. } => ' ',
        GlyphType::Glyphless { ch, .. } => *ch,
    }
}

/// A `width_cols`-wide TTY placeholder for a shader surface: `[shader]`
/// centered in a light-shade fill, or just the fill when the reserved width is
/// too narrow for the label. Surfaces are GPU-only, so a terminal shows this
/// marker rather than the blank space the reserved columns would otherwise be.
fn surface_tty_placeholder(width_cols: usize) -> String {
    const LABEL: &str = "[shader]";
    let label_len = LABEL.chars().count();
    if width_cols >= label_len {
        let fill = width_cols - label_len;
        let left = fill / 2;
        let right = fill - left;
        let mut s = String::with_capacity(width_cols + LABEL.len());
        s.extend(std::iter::repeat_n('░', left));
        s.push_str(LABEL);
        s.extend(std::iter::repeat_n('░', right));
        s
    } else {
        std::iter::repeat_n('░', width_cols).collect()
    }
}

#[cfg(test)]
#[path = "rif/tests/rif_test.rs"]
mod tests;

impl TtyRif {
    /// Debug: dump the desired grid content as plain text lines.
    pub fn dump_desired(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for row in 0..self.desired.height {
            let mut line = String::new();
            for col in 0..self.desired.width {
                let idx = row * self.desired.width + col;
                line.push(self.desired.cells[idx].ch());
            }
            lines.push(line);
        }
        lines
    }

    fn dump_tty_glyphs_to_log(&self) {
        tracing::info!(
            target: "neomacs_display_protocol::tty_rif",
            "tty glyph dump: cursor={:?} default_bg={:?} default_face={:?} blank_tail={:?}",
            self.cursor,
            self.default_bg,
            self.faces.get(&FaceId::new(0)).map(|face| (
                face.use_default_foreground,
                face.use_default_background,
            )),
            self.caps.blank_tail,
        );
        for (row, line) in self.dump_desired().iter().enumerate() {
            tracing::info!(
                target: "neomacs_display_protocol::tty_rif",
                "tty row {:03}: {:?}",
                row,
                line
            );
        }
    }

    fn dump_frame_display_state_to_log(
        &self,
        state: &FrameDisplayState,
        origin_col: i64,
        origin_row: i64,
    ) {
        tracing::info!(
            target: "neomacs_display_protocol::tty_rif",
            "tty matrix dump: frame={} origin=({}, {}) windows={}",
            state.frame_placement.frame(),
            origin_col,
            origin_row,
            state.window_matrices.len()
        );
        for entry in &state.window_matrices {
            tracing::info!(
                target: "neomacs_display_protocol::tty_rif",
                "tty matrix window={} selected={} bounds=({:.1},{:.1},{:.1},{:.1}) text_bounds=({:.1},{:.1},{:.1},{:.1}) rows={}",
                entry.window_id,
                entry.selected,
                entry.pixel_bounds.x,
                entry.pixel_bounds.y,
                entry.pixel_bounds.width,
                entry.pixel_bounds.height,
                entry.text_pixel_bounds.x,
                entry.text_pixel_bounds.y,
                entry.text_pixel_bounds.width,
                entry.text_pixel_bounds.height,
                entry.matrix.rows.len()
            );
            for (row_idx, row) in entry.matrix.rows.iter().enumerate() {
                if !row.enabled && row.total_glyphs() == 0 {
                    continue;
                }
                tracing::info!(
                    target: "neomacs_display_protocol::tty_rif",
                    "tty matrix row window={} idx={} role={:?} enabled={} ends_at_zv={} pixel_y={:.1} height={:.1} ascent={:.1} used=({},{},{}) last_text={:?} text={:?}",
                    entry.window_id,
                    row_idx,
                    row.role,
                    row.enabled,
                    row.ends_at_zv,
                    row.pixel_y,
                    row.height_px,
                    row.ascent_px,
                    row.used(GlyphArea::LeftMargin),
                    row.used(GlyphArea::Text),
                    row.used(GlyphArea::RightMargin),
                    row.glyphs[GlyphArea::Text.index()].last().map(|glyph| (
                        glyph.face_id,
                        glyph.legacy_charpos(),
                        &glyph.glyph_type,
                    )),
                    glyph_row_debug_text(row)
                );
            }
        }
    }
}

fn glyph_row_debug_text(row: &GlyphRow) -> String {
    let mut text = String::new();
    for area in &row.glyphs {
        for glyph in area {
            match &glyph.glyph_type {
                GlyphType::Composite { text: cluster }
                | GlyphType::AutomaticComposite { text: cluster, .. } => text.push_str(cluster),
                GlyphType::Stretch { width_cols } => {
                    text.extend(std::iter::repeat_n(' ', usize::from((*width_cols).max(1))));
                }
                _ => text.push(glyph_to_char(glyph)),
            }
        }
    }
    text
}

#[cfg(test)]
#[path = "rif/tests/packed_raster_test.rs"]
mod packed_raster_tests;

#[cfg(test)]
#[path = "rif/tests/window_row_anchor_test.rs"]
mod window_row_anchor_tests;
