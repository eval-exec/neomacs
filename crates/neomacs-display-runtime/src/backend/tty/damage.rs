//! P3.5 stage B: terminal output that costs what changed.
//!
//! - **B1, silent frames** (`NEOMACS_TTY_SILENT=off|on`). A frame whose plan
//!   has no operation and whose cursor did not move writes nothing at all;
//!   GNU writes 0 bytes on an idle redisplay. A frame where only the cursor
//!   moved writes only the cursor motion, and the cursor shape is re-sent
//!   only when it changed (re-sending it resets the blink in several
//!   terminals); the default `box' cursor is never sent at all, as in GNU
//!   (`TerminalCursorShapeMemory`).
//! - **B2, painter keys** (`NEOMACS_TTY_DAMAGE=off|verify|on`). Every grid
//!   row remembers, as [`PainterKey`]s, what painted it last frame: the face
//!   fills over it and the window-matrix rows written to it, each by
//!   identity (a `MatrixRow`'s `Arc` pointer, which the renderer keeps alive
//!   so it cannot be reused) plus placement. The frame-wide inputs (grid
//!   size, cell metrics, default colours, face-map generation, terminal
//!   capabilities) form a [`FrameKey`]. When the frame key is unchanged, a
//!   row whose key list is unchanged rasterizes to exactly the cells the
//!   screen model already holds, so a *damage frame* clears, paints, and
//!   plans only the other rows, through the same per-row planner the full
//!   path uses. Frame chrome bands and the rows under child frames carry no
//!   identity and are repainted every frame. Child frames, a layout scroll
//!   hint (`ReusedShifted` rows), a forced repaint, or damage over a quarter
//!   of the rows take the full path, which also runs scroll detection; there
//!   the old path's carry of `RowDamage::Reused` rows is limited to rows
//!   whose painters are unchanged. (The old path carries every reused row,
//!   except while child frames are drawn or were drawn last frame: a moved
//!   child's reused rows would be copied from what the screen held at the
//!   new place, and a closed child would stay on the parent's reused rows.)
//!
//!   Under `on` and `verify`, a full frame's scroll detection also reuses
//!   the screen model's row signatures (**B3**, [`RowSignatures`]): a row's
//!   hash and default-blank test are computed once when the row is planned
//!   and kept until an operation or a damage frame rewrites it, instead of
//!   rehashing every row of both grids each frame. Hashes only route scroll
//!   candidates (`verify_delta` compares the cells), so a stale signature
//!   could only cost a missed scroll, never a wrong screen.
//!
//!   `verify` runs the full path (whose output reaches the terminal) and
//!   the damage path on a copy of the renderer, and compares the screen
//!   models they leave: a row the damage path skipped whose content (cells
//!   other than their erased/written materialization) differs from the full
//!   path's is a false negative, a stale screen. It also counts rows the full
//!   path rewrote without changing their content (its materialization churn:
//!   a colored blank tail written as spaces is re-marked erasable every frame
//!   and so rewritten every frame; GNU leaves an unchanged row alone, as the
//!   damage path does), materialization-only differences, and frames whose
//!   bytes differ; see [`TtyDamageVerifyTotals`]. With
//!   `NEOMACS_TTY_DAMAGE_REPORT_FILE` set, every verified frame appends one
//!   line there.
//!
//! Every knob is read once per process, when the first [`TtyRif`] is built.
//!
//! | Knob | Unset default | Explicit baseline |
//! | --- | --- | --- |
//! | `NEOMACS_TTY_SILENT` | `on` | `off` |
//! | `NEOMACS_TTY_DAMAGE` | `on` | `off` |
//! | `NEOMACS_TTY_ROW_IDENTITY` | `appearance` | `address` or `off` |
//!
//! `on`/`1`/`true`/`yes` select the enabled path for each knob.
//! Empty or unknown settings retain each knob's explicit baseline.

use super::*;
use std::sync::OnceLock;

/// The value `NEOMACS_TTY_SILENT` selects.
pub fn parse_tty_silent_knob(value: Option<&str>) -> bool {
    match value
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        None => true,
        Some("on" | "1" | "true" | "yes") => true,
        _ => false,
    }
}

/// Keep a present non-Unicode setting on the explicit baseline; only a
/// missing environment value selects the default.
fn parse_tty_silent_os_knob(value: Option<&std::ffi::OsStr>) -> bool {
    match value {
        None => parse_tty_silent_knob(None),
        Some(value) => value
            .to_str()
            .is_some_and(|value| parse_tty_silent_knob(Some(value))),
    }
}

pub(super) fn knob_silent_frames() -> bool {
    static SILENT: OnceLock<bool> = OnceLock::new();
    *SILENT
        .get_or_init(|| parse_tty_silent_os_knob(std::env::var_os("NEOMACS_TTY_SILENT").as_deref()))
}

/// How the renderer decides which rows to repaint (`NEOMACS_TTY_DAMAGE`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TtyDamageMode {
    /// Rasterize and plan every row every frame (the old path).
    #[default]
    Off,
    /// Write the old path's output, run the damage path beside it on a copy
    /// of the renderer, and count every disagreement.
    Verify,
    /// Rasterize and plan only the rows whose painters changed.
    On,
}

/// The mode a value of `NEOMACS_TTY_DAMAGE` selects; unset defaults to `on`.
pub fn parse_tty_damage_knob(value: Option<&str>) -> TtyDamageMode {
    match value
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("on" | "1" | "true" | "yes") => TtyDamageMode::On,
        Some("verify") => TtyDamageMode::Verify,
        None => TtyDamageMode::On,
        Some("" | "off" | "0" | "false" | "no") => TtyDamageMode::Off,
        Some(other) => {
            tracing::warn!(value = other, "NEOMACS_TTY_DAMAGE: unknown mode, using off");
            TtyDamageMode::Off
        }
    }
}

pub(super) fn knob_damage_mode() -> TtyDamageMode {
    static MODE: OnceLock<TtyDamageMode> = OnceLock::new();
    *MODE.get_or_init(|| parse_tty_damage_knob(std::env::var("NEOMACS_TTY_DAMAGE").ok().as_deref()))
}

/// What names a window-matrix row in its painter key
/// (`NEOMACS_TTY_ROW_IDENTITY`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TtyRowIdentity {
    /// The `MatrixRow`'s `Arc` allocation: any copy of a row is a new row.
    #[default]
    Address,
    /// The row's [`GlyphRow::appearance_id`]: a copy that only moved, shifted
    /// its buffer positions or dropped its cursor decoration is the same row
    /// (the rows below an edit, which layout copies to shift their
    /// positions, then no longer make every keystroke a wide-damage frame).
    Appearance,
}

/// The identity a value of `NEOMACS_TTY_ROW_IDENTITY` selects; unset defaults to `appearance`; `on`/`1`/`true`/`yes` select it too.
pub fn parse_tty_row_identity_knob(value: Option<&str>) -> TtyRowIdentity {
    match value
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("appearance" | "on" | "1" | "true" | "yes") => TtyRowIdentity::Appearance,
        None => TtyRowIdentity::Appearance,
        Some("" | "address" | "off" | "0") => TtyRowIdentity::Address,
        Some(other) => {
            tracing::warn!(
                value = other,
                "NEOMACS_TTY_ROW_IDENTITY: unknown identity, using address"
            );
            TtyRowIdentity::Address
        }
    }
}

pub(super) fn knob_row_identity() -> TtyRowIdentity {
    static IDENTITY: OnceLock<TtyRowIdentity> = OnceLock::new();
    *IDENTITY.get_or_init(|| {
        parse_tty_row_identity_knob(std::env::var("NEOMACS_TTY_ROW_IDENTITY").ok().as_deref())
    })
}

/// Where the terminal's cursor is known to be after the last frame written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EmittedCursor {
    /// Nothing is known (no frame yet, or a forced full repaint is due).
    Unknown,
    Hidden,
    HiddenAt {
        row: u16,
        col: u16,
    },
    Shown {
        row: u16,
        col: u16,
    },
}

/// What one painter contributes to one grid row.
///
/// Equal key lists (in paint order) for a row, under an equal [`FrameKey`],
/// rasterize that row to equal cells. Every input of the painters must be
/// here or in the frame key; a missing one is a stale screen, which
/// `NEOMACS_TTY_DAMAGE=verify` exists to catch.
#[derive(Clone, Debug)]
pub(super) enum PainterKey {
    /// A face fill over the row. Its window and role also select the
    /// background of a window row's implicit blanks (`blank_cell_attrs`).
    FaceFill {
        window: DisplayWindowId,
        role: GlyphRowRole,
        rect: TtyCellRect,
        attrs: CellAttrs,
    },
    /// A window-matrix row written to this grid row.
    WindowRow {
        window: DisplayWindowId,
        /// The row's content identity ([`TtyRowIdentity`]): its `MatrixRow`'s
        /// `Arc` allocation, or its appearance id. The renderer holds last
        /// frame's rows ([`DamageState::retained`]), so an address cannot be
        /// reused while it is being compared, and a painted row is shared, so
        /// layout can only change it by copying it (a fresh appearance).
        row: u64,
        col: i64,
        area: GlyphRowAreaLayout,
    },
    /// A painter with no content identity (frame chrome bands): never equal
    /// to anything, so its rows are repainted every frame.
    Volatile,
}

impl PartialEq for PainterKey {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::FaceFill {
                    window,
                    role,
                    rect,
                    attrs,
                },
                Self::FaceFill {
                    window: other_window,
                    role: other_role,
                    rect: other_rect,
                    attrs: other_attrs,
                },
            ) => {
                window == other_window
                    && role == other_role
                    && rect == other_rect
                    && attrs == other_attrs
            }
            (
                Self::WindowRow {
                    window,
                    row,
                    col,
                    area,
                },
                Self::WindowRow {
                    window: other_window,
                    row: other_row,
                    col: other_col,
                    area: other_area,
                },
            ) => {
                window == other_window && row == other_row && col == other_col && area == other_area
            }
            _ => false,
        }
    }
}

/// The frame-wide inputs of every painter.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct FrameKey {
    width: usize,
    height: usize,
    char_width: u32,
    char_height: u32,
    default_bg: Option<TerminalColor>,
    default_fg: Option<TerminalColor>,
    faces_generation: u64,
    caps: TermCaps,
}

/// Why a frame under `on` took the full path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TtyFullFrameReason {
    /// `verify`'s own side, which is always the full path.
    VerifyFullSide,
    /// A forced repaint (first frame, resize, `force_redraw`).
    Forced,
    /// Child frames are visible.
    ChildFrames,
    /// A transient overlay layer (tooltip or popup menu) is active.
    ActiveOverlay,
    /// A window reported a scroll (`ReusedShifted` rows).
    LayoutScroll,
    /// The screen model's painters are unknown (after a failure or a mode
    /// change).
    UnknownPainters,
    /// A frame-wide input changed (grid, metrics, default colours,
    /// capabilities).
    FrameGeometry,
    /// A face the rows may use changed or went away.
    FaceChange,
    /// A quarter of the rows or more changed painters.
    WideDamage,
}

/// How the frame being rendered was rasterized.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum FrameKind {
    /// Every row was rasterized; the planner diffs the whole grid.
    #[default]
    Full,
    /// Only [`DamageState::touched`] rows were rasterized; the others hold
    /// stale cells and must be neither planned nor committed.
    Damage,
}

/// Counts of `NEOMACS_TTY_DAMAGE=verify` since the renderer was built.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TtyDamageVerifyTotals {
    /// Frames verified.
    pub frames: u64,
    /// Of those, frames the damage path rendered as damage frames.
    pub damage_frames: u64,
    /// Rows the damage path skipped whose content the full path changed:
    /// stale rows. The premise of the damage path is that this is 0.
    pub false_negatives: u64,
    /// Rows whose content (all but materialization) differs after the frame,
    /// skipped or not.
    pub screen_diff_rows: u64,
    /// Rows equal in content whose erased/written materialization differs.
    pub materialization_diff_rows: u64,
    /// Rows the damage path skipped on which the full path planned an
    /// operation that left their content unchanged.
    pub redundant_rewrite_rows: u64,
    /// Frames whose output bytes differ.
    pub byte_diff_frames: u64,
}

/// B3: what scroll detection needs of one row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RowSignature {
    hash: u64,
    default_blank: bool,
}

impl RowSignature {
    fn of(row: &[TtyCell]) -> Self {
        Self {
            hash: row_hash(row),
            default_blank: row.iter().all(|cell| cell == &TtyCell::default()),
        }
    }

    /// The value `detect_scroll` votes with for row ROW.
    fn scroll_hash(self, row: usize) -> u64 {
        if self.default_blank {
            DEFAULT_BLANK_SENTINEL | row as u64
        } else {
            self.hash
        }
    }
}

/// B3: row signatures of the screen model, and of the desired rows this
/// frame's scroll detection computed (promoted when the frame commits).
#[derive(Clone, Debug, Default)]
pub(crate) struct RowSignatures {
    current: Vec<Option<RowSignature>>,
    desired: Vec<Option<RowSignature>>,
    /// Screen-model signatures reused rather than recomputed this frame.
    pub(super) reused: u32,
}

impl RowSignatures {
    /// `detect_scroll`'s per-row hashes of both grids, reusing the screen
    /// model's signatures where known.
    pub(super) fn scroll_hashes(
        &mut self,
        current: &TtyGrid,
        desired: &TtyGrid,
    ) -> (Vec<u64>, Vec<u64>) {
        let height = desired.height;
        self.reused = 0;
        self.current.resize(height, None);
        self.desired.clear();
        self.desired.resize(height, None);
        let mut old = Vec::with_capacity(height);
        let mut new = Vec::with_capacity(height);
        for row in 0..height {
            if desired.row_provably_unchanged(row) {
                old.push(CARRIED_SENTINEL | row as u64);
                new.push(CARRIED_SENTINEL | row as u64);
                continue;
            }
            let before = match self.current[row] {
                Some(known) => {
                    self.reused += 1;
                    known
                }
                None => *self.current[row].insert(RowSignature::of(current.row(row))),
            };
            old.push(before.scroll_hash(row));
            let now = RowSignature::of(desired.row(row));
            self.desired[row] = Some(now);
            new.push(now.scroll_hash(row));
        }
        (old, new)
    }

    fn clear(&mut self) {
        self.current.clear();
        self.desired.clear();
    }
}

/// Per-[`TtyRif`] state of the stage-B knobs.
#[derive(Clone)]
pub(super) struct DamageState {
    /// B1 is on for this renderer.
    pub(super) silent: bool,
    /// The cursor the terminal shows after the last frame written (B1).
    pub(super) cursor: EmittedCursor,
    /// B2 mode for this renderer.
    pub(super) mode: TtyDamageMode,
    /// What names a window-matrix row in a painter key.
    pub(super) row_identity: TtyRowIdentity,
    /// Why the last rasterized frame was full, under `on`/`verify`.
    pub(super) full_reason: Option<TtyFullFrameReason>,
    /// How the frame awaiting `diff_and_render`/`paint` was rasterized.
    pub(super) frame: FrameKind,
    /// The painters of every row of the screen model (`current`), or `None`
    /// when unknown.
    rows: Option<Vec<Vec<PainterKey>>>,
    frame_key: Option<FrameKey>,
    /// The painters of the frame awaiting commit.
    next_rows: Vec<Vec<PainterKey>>,
    next_frame_key: Option<FrameKey>,
    /// The matrix rows `rows` names by address, kept alive (see
    /// [`PainterKey::WindowRow`]).
    retained: Vec<MatrixRow>,
    next_retained: Vec<MatrixRow>,
    /// Rows whose painters changed since the screen model (all of them when
    /// that is unknown): the rows a damage frame repaints, and the rows a
    /// full frame must not carry.
    pub(super) touched: Vec<bool>,
    /// The full path carries every `RowDamage::Reused` row, as under `off`
    /// (and on `verify`'s full side); otherwise only untouched rows.
    pub(super) legacy_carry: bool,
    /// The frame being rasterized draws child frames.
    pub(super) children_in_frame: bool,
    /// The screen model (`current`) shows child frames.
    pub(super) children_on_screen: bool,
    /// Bumped whenever the installed face map changes content.
    pub(super) faces_generation: u64,
    /// The damage path's renderer beside this one, under `verify`.
    shadow: Option<Box<TtyRif>>,
    /// Rows this frame's plan writes to (`on` and `verify`).
    op_rows: Vec<bool>,
    op_rows_valid: bool,
    /// B3 row signatures.
    pub(super) signatures: RowSignatures,
    verify: TtyDamageVerifyTotals,
}

impl DamageState {
    pub(super) fn from_knobs() -> Self {
        Self {
            silent: knob_silent_frames(),
            cursor: EmittedCursor::Unknown,
            mode: knob_damage_mode(),
            row_identity: knob_row_identity(),
            full_reason: None,
            frame: FrameKind::Full,
            rows: None,
            frame_key: None,
            next_rows: Vec::new(),
            next_frame_key: None,
            retained: Vec::new(),
            next_retained: Vec::new(),
            touched: Vec::new(),
            legacy_carry: true,
            children_in_frame: false,
            children_on_screen: false,
            faces_generation: 0,
            shadow: None,
            op_rows: Vec::new(),
            op_rows_valid: false,
            signatures: RowSignatures::default(),
            verify: TtyDamageVerifyTotals::default(),
        }
    }

    /// Forget what the terminal shows: the next frame writes it all.
    pub(super) fn forget_terminal(&mut self) {
        self.cursor = EmittedCursor::Unknown;
    }

    /// Forget what painted the screen model: the next frame is a full one.
    pub(super) fn forget_painters(&mut self) {
        self.rows = None;
        self.frame_key = None;
        self.retained.clear();
        self.signatures.clear();
    }
}

/// Whether two faces rasterize alike on a terminal: their resolved terminal
/// [`CellAttrs`](neomacs_display_protocol::terminal_attributes::CellAttrs)
/// are identical.
pub(super) fn same_on_a_terminal(
    left: &neomacs_display_protocol::face::Face,
    right: &neomacs_display_protocol::face::Face,
) -> bool {
    left.resolved_terminal_attrs() == right.resolved_terminal_attrs()
}

/// Whether any glyph or face fill of STATE uses one of FACES.
fn references_any_face(state: &FrameDisplayState, faces: &[FaceId]) -> bool {
    let wanted = |face: FaceId| faces.contains(&face);
    let row_uses = |row: &GlyphRow| {
        row.glyphs
            .iter()
            .any(|area| area.iter().any(|glyph| wanted(glyph.face_id)))
    };
    state.face_fills.iter().any(|fill| wanted(fill.face_id))
        || state
            .window_matrices
            .iter()
            .any(|entry| entry.matrix.rows.iter().any(|row| row_uses(row)))
        || state
            .frame_chrome
            .bands()
            .iter()
            .any(|band| match band.content() {
                FrameChromeContent::DisplayRow(content) => row_uses(content.row()),
                _ => false,
            })
}

/// Whether two rows show the same thing: every cell field but the
/// erased/written materialization.
fn cells_same_content(left: &[TtyCell], right: &[TtyCell]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| left.same_damage_content(right))
}

/// The cell field that first makes two rows show different things.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CellField {
    Char,
    Attrs,
    BlankErase,
    Padding,
    Extenders,
    Advance,
}

impl CellField {
    fn as_str(self) -> &'static str {
        match self {
            Self::Char => "ch",
            Self::Attrs => "attrs",
            Self::BlankErase => "blank_erase",
            Self::Padding => "padding",
            Self::Extenders => "extenders",
            Self::Advance => "advance",
        }
    }
}

/// Where two rows first differ in content (see [`cells_same_content`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CellDifference {
    pub(super) col: usize,
    pub(super) field: CellField,
}

/// The first cell (and field) at which LEFT and RIGHT show different
/// things; `None` when they agree cell for cell or differ only in length.
pub(super) fn first_content_difference(
    left: &[TtyCell],
    right: &[TtyCell],
) -> Option<CellDifference> {
    left.iter()
        .zip(right)
        .enumerate()
        .find_map(|(col, (left, right))| {
            let field = if left.ch() != right.ch() {
                CellField::Char
            } else if left.attrs() != right.attrs() {
                CellField::Attrs
            } else if left.blank_erase() != right.blank_erase() {
                CellField::BlankErase
            } else if left.padding() != right.padding() {
                CellField::Padding
            } else if left.extenders() != right.extenders() {
                CellField::Extenders
            } else if left.terminal_advance() != right.terminal_advance() {
                CellField::Advance
            } else {
                return None;
            };
            Some(CellDifference { col, field })
        })
}

impl TtyGrid {
    /// [`Self::clear`] for one row.
    fn clear_row(&mut self, row: usize, bg: Option<TerminalColor>) {
        if row >= self.height {
            return;
        }
        let blank = {
            let mut cell = TtyCell::default();
            cell.set_attrs(CellAttrs {
                bg,
                ..CellAttrs::default()
            });
            cell
        };
        self.cells[row * self.width..(row + 1) * self.width].fill(blank);
        self.row_written[row] = false;
        self.row_carried[row] = false;
    }

    fn row(&self, row: usize) -> &[TtyCell] {
        &self.cells[row * self.width..(row + 1) * self.width]
    }
}

impl TtyRif {
    /// Turn B1 silent frames on or off for this renderer, overriding
    /// `NEOMACS_TTY_SILENT` (tests and embedders).
    pub fn set_silent_frames(&mut self, silent: bool) {
        self.damage.silent = silent;
        self.damage.forget_terminal();
    }

    /// Choose the B2 mode for this renderer, overriding `NEOMACS_TTY_DAMAGE`
    /// (tests and embedders).
    pub fn set_damage_mode(&mut self, mode: TtyDamageMode) {
        self.damage.mode = mode;
        self.damage.forget_painters();
        self.damage.shadow = None;
        self.damage.legacy_carry = true;
    }

    /// Choose what names a window-matrix row in a painter key, overriding
    /// `NEOMACS_TTY_ROW_IDENTITY` (tests and embedders).
    pub fn set_row_identity(&mut self, identity: TtyRowIdentity) {
        self.damage.row_identity = identity;
        self.damage.forget_painters();
        self.damage.shadow = None;
    }

    /// What `NEOMACS_TTY_DAMAGE=verify` counted so far.
    pub fn damage_verify_totals(&self) -> TtyDamageVerifyTotals {
        self.damage.verify
    }

    // -----------------------------------------------------------------------
    // B1
    // -----------------------------------------------------------------------

    /// The cursor this frame leaves on the terminal.
    fn frame_cursor(&self) -> EmittedCursor {
        match self.cursor {
            super::TerminalCursorState::Hidden => EmittedCursor::Hidden,
            super::TerminalCursorState::HiddenAt { row, col } => {
                EmittedCursor::HiddenAt { row, col }
            }
            super::TerminalCursorState::Visible { row, col, .. } => {
                EmittedCursor::Shown { row, col }
            }
        }
    }

    /// B1: write a frame whose plan is empty. Returns false when the frame
    /// needs the ordinary framing (B1 off, or a forced repaint).
    ///
    /// Nothing is written when the cursor is where the terminal already shows
    /// it; otherwise only the cursor motion is written: no synchronized-update
    /// bracket and no hide/show pair around a frame that writes no cell.
    pub(super) fn write_quiet_frame(&mut self, ops: &[TermOp]) -> bool {
        if !self.damage.silent || !ops.is_empty() || self.force_full_render {
            return false;
        }
        let now = self.frame_cursor();
        let before = self.damage.cursor;
        match now {
            EmittedCursor::Shown { row, col } => {
                let shape = self
                    .cursor
                    .visible_shape()
                    .unwrap_or(TerminalCursorShape::Block);
                if before != now {
                    write_cursor_goto(&mut self.output, row + 1, col + 1);
                }
                if let Some(ps) = self.terminal_cursor_shape.control_for(shape, false) {
                    write_cursor_shape_control(&mut self.output, ps);
                    self.terminal_cursor_shape.note_written(shape);
                }
                if !matches!(before, EmittedCursor::Shown { .. }) {
                    write_show_cursor(&mut self.output, self.very_visible_cursor);
                }
            }
            EmittedCursor::Hidden => {
                if !matches!(
                    before,
                    EmittedCursor::Hidden | EmittedCursor::HiddenAt { .. }
                ) {
                    write_hide_cursor(&mut self.output);
                }
            }
            EmittedCursor::HiddenAt { row, col } => {
                if !matches!(
                    before,
                    EmittedCursor::Hidden | EmittedCursor::HiddenAt { .. }
                ) {
                    write_hide_cursor(&mut self.output);
                }
                if before != now {
                    write_cursor_goto(&mut self.output, row + 1, col + 1);
                }
            }
            EmittedCursor::Unknown => unreachable!("a frame always knows its cursor"),
        }
        self.damage.cursor = now;
        true
    }

    /// Record the cursor an ordinarily framed frame left on the terminal.
    /// The cursor shape has its own memory (`terminal_cursor_shape`): it is
    /// terminal state that no frame or redraw repaints.
    pub(super) fn note_framed_cursor(&mut self) {
        self.damage.cursor = self.frame_cursor();
    }

    // -----------------------------------------------------------------------
    // B2: rasterize
    // -----------------------------------------------------------------------

    /// Install STATE's face map; outside `off`, only when its content changed.
    ///
    /// The generation the frame key carries moves only when a face the old
    /// map had changed what a terminal shows ([`same_on_a_terminal`]), or went
    /// away while something in the new frame still references it: a row keyed
    /// by identity references only faces that existed when it was laid out, so
    /// a face added since (the `region` face on the first `set-mark`) cannot
    /// change how it looks, neither can a GUI-only metric (the default face's
    /// `font_ascent` alternates between frames), and neither can a face no
    /// glyph or fill uses any more (per-window realizations come and go with
    /// the windows that were walked).
    pub(super) fn install_face_map(&mut self, state: &FrameDisplayState) {
        if self.damage.mode == TtyDamageMode::Off {
            self.faces = state.faces.clone();
            return;
        }
        if self.faces == state.faces {
            return;
        }
        let mut changed = false;
        let mut removed = Vec::new();
        for (id, face) in &self.faces {
            match state.faces.get(id) {
                None => removed.push(*id),
                Some(new) if !same_on_a_terminal(face, new) => changed = true,
                Some(_) => {}
            }
        }
        let invalidates = changed || (!removed.is_empty() && references_any_face(state, &removed));
        self.faces = state.faces.clone();
        if invalidates {
            self.damage.faces_generation = self.damage.faces_generation.wrapping_add(1);
        }
    }

    /// The rasterizer under `on` and `verify`.
    pub(super) fn rasterize_frame_tree_damaged(
        &mut self,
        root: &FrameDisplayState,
        children: &[&FrameDisplayState],
    ) {
        if self.damage.mode == TtyDamageMode::Verify {
            let mut shadow = self.clone_for_verify();
            shadow.damage.mode = TtyDamageMode::On;
            shadow.rasterize_frame(root, children, true);
            self.rasterize_frame(root, children, false);
            self.damage.shadow = Some(Box::new(shadow));
            return;
        }
        self.rasterize_frame(root, children, true);
    }

    fn clone_for_verify(&self) -> TtyRif {
        let mut copy = self.clone();
        copy.damage.shadow = None;
        copy.output.clear();
        copy
    }

    /// Rasterize one frame, as a damage frame when ALLOW_DAMAGE and the
    /// painters permit, else in full; either way record the painter keys the
    /// commit makes current.
    fn rasterize_frame(
        &mut self,
        root: &FrameDisplayState,
        children: &[&FrameDisplayState],
        allow_damage: bool,
    ) {
        self.note_frame_children(!children.is_empty());
        self.install_state_faces(root);
        let has_shift = self.build_painter_keys(root, children);
        let small = self.mark_touched_rows();
        let reason = if !allow_damage {
            Some(TtyFullFrameReason::VerifyFullSide)
        } else if self.force_full_render {
            Some(TtyFullFrameReason::Forced)
        } else if !children.is_empty() {
            Some(TtyFullFrameReason::ChildFrames)
        } else if self.overlays.has_transient_overlays() {
            Some(TtyFullFrameReason::ActiveOverlay)
        } else if has_shift {
            Some(TtyFullFrameReason::LayoutScroll)
        } else if self.damage.rows.is_none() {
            Some(TtyFullFrameReason::UnknownPainters)
        } else if let (Some(before), Some(now)) =
            (self.damage.frame_key, self.damage.next_frame_key)
            && before != now
        {
            Some(if before.faces_generation != now.faces_generation {
                TtyFullFrameReason::FaceChange
            } else {
                TtyFullFrameReason::FrameGeometry
            })
        } else if !small {
            Some(TtyFullFrameReason::WideDamage)
        } else {
            None
        };
        let damage = reason.is_none();
        self.damage.full_reason = reason;
        self.damage.legacy_carry = !allow_damage;
        self.cursor = super::TerminalCursorState::Hidden;
        if damage {
            self.damage.frame = FrameKind::Damage;
            let touched = std::mem::take(&mut self.damage.touched);
            self.rasterize_root_damaged(root, &touched);
            self.damage.touched = touched;
            self.overlays.clear_child_frames();
        } else {
            self.damage.frame = FrameKind::Full;
            self.desired.clear(self.default_bg);
            self.rasterize_state_at(root, 0, 0, false);
            self.install_child_frame_overlays(children);
        }
        self.overlays
            .sync_after_root_rasterize(&mut self.desired, &mut self.cursor);
        tracing::trace!(
            target: "neomacs::tty_damage",
            kind = ?self.damage.frame,
            touched = self.damage.touched.iter().filter(|touched| **touched).count(),
            "tty frame rasterized"
        );
    }

    /// Record every row's painters for the frame being rasterized. Returns
    /// whether a window reports a scroll (`ReusedShifted` rows), which only
    /// the full path's scroll detection handles.
    fn build_painter_keys(
        &mut self,
        state: &FrameDisplayState,
        children: &[&FrameDisplayState],
    ) -> bool {
        let (width, height) = (self.desired.width, self.desired.height);
        let mut rows = std::mem::take(&mut self.damage.next_rows);
        rows.resize_with(height, Vec::new);
        rows.iter_mut().for_each(Vec::clear);
        let mut retained = std::mem::take(&mut self.damage.next_retained);
        retained.clear();
        let char_w = state.char_width.max(1.0);
        let char_h = state.char_height.max(1.0);

        // Face fills, in paint order (`rasterize_face_fill`).
        for fill in &state.face_fills {
            let Some(rect) = projected_face_fill_rect(fill, char_w, char_h) else {
                continue;
            };
            if visible_cell_range(rect.left, rect.width(), width).is_empty() {
                continue;
            }
            let attrs = self.resolve_attrs(fill.face_id);
            for row in visible_cell_range(rect.top, rect.height(), height) {
                rows[row].push(PainterKey::FaceFill {
                    window: fill.window_id,
                    role: fill.row_role,
                    rect,
                    attrs,
                });
            }
        }

        // Frame chrome bands carry no identity: every row a band can reach
        // is repainted (`rasterize_frame_chrome_bands`).
        for band in state.frame_chrome.bands() {
            let bounds = band.bounds().raw();
            let band_row = (bounds.y / char_h).round() as i64;
            let painted_lines = match band.content() {
                FrameChromeContent::DisplayRow(_) => 1,
                FrameChromeContent::MenuBar(_) => {
                    (band.bounds().height() / char_h).round().max(1.0) as usize
                }
                FrameChromeContent::ToolBar(_) | FrameChromeContent::CompactBar(_) => 0,
            };
            let lines = painted_lines.max((bounds.height / char_h).ceil().max(0.0) as usize);
            for row in visible_cell_range(band_row, lines, height) {
                rows[row].push(PainterKey::Volatile);
            }
        }

        // Child frames (and their borders) paint over the root with no
        // identity of their own; the full path paints them.
        for child in children {
            let top = child.frame_placement.outer_in_parent().y().round() as i64;
            for row in visible_cell_range(top.saturating_sub(1), child.frame_rows + 2, height) {
                rows[row].push(PainterKey::Volatile);
            }
        }

        // Window-matrix rows (`rasterize_state_at`), by identity and placement.
        let mut has_shift = false;
        for entry in &state.window_matrices {
            for (row_idx, glyph_row) in entry.matrix.rows.iter().enumerate() {
                if let RowDamage::ReusedShifted { dvpos } = entry.matrix.row_damage(row_idx)
                    && char_h == 1.0
                    && dvpos.get().round() as isize != 0
                {
                    has_shift = true;
                }
                if !glyph_row.enabled {
                    // `rasterize_glyph_row` writes nothing for it.
                    continue;
                }
                let anchor = WindowRowAnchor::new(
                    state,
                    entry,
                    glyph_row.role,
                    WindowMatrixRowIndex(row_idx),
                    TerminalGridRow(0),
                );
                let placement = WindowRowPlacement::new(anchor, TerminalGridColumn(0));
                let Some(grid_row) = placement.grid_row.visible_index(TerminalGridHeight(height))
                else {
                    continue;
                };
                let row = match self.damage.row_identity {
                    TtyRowIdentity::Address => std::ptr::from_ref::<GlyphRow>(glyph_row) as u64,
                    TtyRowIdentity::Appearance => glyph_row.appearance_id(),
                };
                rows[grid_row].push(PainterKey::WindowRow {
                    window: entry.window_id,
                    row,
                    col: placement.row_col.get(),
                    area: placement.area_layout,
                });
                retained.push(glyph_row.clone());
            }
        }

        self.damage.next_rows = rows;
        self.damage.next_retained = retained;
        self.damage.next_frame_key = Some(FrameKey {
            width,
            height,
            char_width: state.char_width.to_bits(),
            char_height: state.char_height.to_bits(),
            default_bg: self.default_bg,
            default_fg: self.default_fg,
            faces_generation: self.damage.faces_generation,
            caps: self.caps,
        });
        has_shift
    }

    /// Mark the rows whose painters changed; every row when the screen
    /// model's painters or frame key are unknown or different. Returns
    /// whether few enough rows changed for a damage frame: fewer than a
    /// quarter (more may be a scroll, which only the full path detects).
    fn mark_touched_rows(&mut self) -> bool {
        let height = self.desired.height;
        let mut touched = std::mem::take(&mut self.damage.touched);
        touched.clear();
        let comparable = self.damage.frame_key.is_some()
            && self.damage.frame_key == self.damage.next_frame_key
            && self.damage.next_rows.len() == height;
        match self.damage.rows.as_ref() {
            Some(previous) if comparable && previous.len() == height => touched.extend(
                previous
                    .iter()
                    .zip(&self.damage.next_rows)
                    .map(|(before, now)| before != now),
            ),
            _ => touched.resize(height, true),
        }
        let count = touched.iter().filter(|touched| **touched).count();
        self.damage.touched = touched;
        comparable && count * 4 < height
    }

    /// Whether the full path may carry GRID_ROW from the screen model instead
    /// of rasterizing it (see [`DamageState::legacy_carry`]).
    ///
    /// The legacy carry trusts `RowDamage::Reused`: a row layout reused
    /// verbatim shows what the screen already holds at its place. Child
    /// frames break that trust. A child frame that only moved is not laid
    /// out again, so its reused rows would be copied from what the screen
    /// held at the NEW place (the parent's text); and the parent's reused
    /// rows under a child's OLD place would keep the child. So no row is
    /// carried while child frames are drawn, or were drawn on the screen the
    /// carry would copy from. (The painter keys make the damage path's own
    /// carry exact: rows under a child are never untouched.)
    #[inline]
    pub(super) fn carry_permitted(&self, grid_row: usize) -> bool {
        // Transient overlays composite into `self.current`, so carrying a
        // reused base row from `self.current` while an overlay is open would
        // bake overlay cells into the refreshed base snapshot.
        if self.overlays.has_transient_overlays() {
            return false;
        }
        if self.damage.legacy_carry {
            !(self.damage.children_in_frame || self.damage.children_on_screen)
        } else {
            !self.damage.touched.get(grid_row).copied().unwrap_or(true)
        }
    }

    /// Note whether the frame about to be rasterized draws child frames.
    #[inline]
    pub(super) fn note_frame_children(&mut self, has_children: bool) {
        self.damage.children_in_frame = has_children;
    }

    /// Paint the touched rows of the root frame: clear them, then run every
    /// painter over them, in the full path's order.
    fn rasterize_root_damaged(&mut self, state: &FrameDisplayState, touched: &[bool]) {
        for (row, _) in touched.iter().enumerate().filter(|(_, touched)| **touched) {
            self.desired.clear_row(row, self.default_bg);
        }
        if std::env::var_os("NEOMACS_DUMP_TTY_GLYPHS").is_some() {
            self.dump_frame_display_state_to_log(state, 0, 0);
        }
        self.install_state_cursor(state, 0, 0);
        for fill in &state.face_fills {
            self.rasterize_face_fill(0, 0, state, fill, Some(touched));
        }
        // Band rows are volatile, hence always touched.
        self.rasterize_frame_chrome_bands(state, 0, 0);
        let char_w = state.char_width.max(1.0);
        let height = TerminalGridHeight(self.desired.height);
        for entry in &state.window_matrices {
            for (row_idx, glyph_row) in entry.matrix.rows.iter().enumerate() {
                let anchor = WindowRowAnchor::new(
                    state,
                    entry,
                    glyph_row.role,
                    WindowMatrixRowIndex(row_idx),
                    TerminalGridRow(0),
                );
                if !anchor
                    .grid_row
                    .visible_index(height)
                    .is_some_and(|row| touched[row])
                {
                    continue;
                }
                let placement = WindowRowPlacement::new(anchor, TerminalGridColumn(0));
                self.rasterize_glyph_row(
                    state,
                    TtyGlyphRowOwner::Window(entry.window_id),
                    0,
                    0,
                    placement.row_col.get(),
                    placement.grid_row.get(),
                    glyph_row,
                    placement.area_layout,
                    char_w,
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // B2: plan and commit
    // -----------------------------------------------------------------------

    /// [`Self::plan_frame`] for a damage frame: the touched rows only, with
    /// no scroll detection.
    pub(super) fn plan_damage_frame(&mut self) -> Vec<TermOp> {
        let mut ops = Vec::new();
        self.scroll_seed = None;
        if self.desired.width == 0 || self.desired.height == 0 {
            return ops;
        }
        let touched = std::mem::take(&mut self.damage.touched);
        let width = self.desired.width;
        if !matches!(self.caps.blank_tail, BlankTailMethod::WriteSpaces) {
            for (row, _) in touched.iter().enumerate().filter(|(_, touched)| **touched) {
                normalize_row_blank_tail(
                    &mut self.desired.cells[row * width..(row + 1) * width],
                    self.caps.blank_tail,
                );
            }
        }
        // Match GNU `write_matrix` (`src/dispnew.c:5775-5785`) and `plan_frame`:
        // plan the bottom row first, then `0..last_row`.
        let last_row = self.desired.height - 1;
        if touched.get(last_row).copied().unwrap_or(false) {
            self.plan_row(last_row, &[], &mut ops);
        }
        for (row, _) in touched
            .iter()
            .enumerate()
            .take(last_row)
            .filter(|(_, touched)| **touched)
        {
            self.plan_row(row, &[], &mut ops);
        }
        self.damage.touched = touched;
        ops
    }

    /// Make the planned frame the screen model: swap the grids after a full
    /// frame, copy the touched rows after a damage frame. The frame's
    /// painter keys become those of the screen model.
    pub(super) fn commit_frame(&mut self) {
        self.promote_row_signatures();
        // A damage frame never draws child frames (they force a full frame),
        // and repaints every row a child left.
        self.damage.children_on_screen = self.damage.children_in_frame;
        match self.damage.frame {
            FrameKind::Full => std::mem::swap(&mut self.current, &mut self.desired),
            FrameKind::Damage => {
                let width = self.desired.width;
                for (row, _) in self
                    .damage
                    .touched
                    .iter()
                    .enumerate()
                    .filter(|(_, touched)| **touched)
                {
                    let range = row * width..(row + 1) * width;
                    self.current.cells[range.clone()].clone_from_slice(&self.desired.cells[range]);
                }
            }
        }
        self.frame_stats.damage_frame = self.damage.frame == FrameKind::Damage;
        self.frame_stats.full_reason = self.damage.full_reason.take();
        self.frame_stats.rows_repainted = match self.damage.frame {
            FrameKind::Full => self.desired.height as u32,
            FrameKind::Damage => self.damage.touched.iter().filter(|t| **t).count() as u32,
        };
        // A diff without a new rasterize (tests fill `desired` by hand) is a
        // full-grid diff whose painters nobody recorded.
        self.damage.frame = FrameKind::Full;
        match self.damage.next_frame_key.take() {
            Some(key) if self.damage.mode != TtyDamageMode::Off => {
                self.damage.frame_key = Some(key);
                let rows = std::mem::take(&mut self.damage.next_rows);
                // Reuse the old rows' allocations for the next frame.
                self.damage.next_rows = self.damage.rows.replace(rows).unwrap_or_default();
                std::mem::swap(&mut self.damage.retained, &mut self.damage.next_retained);
            }
            _ => self.damage.forget_painters(),
        }
    }

    /// B3: after the frame, a row's signature stays known unless an
    /// operation or a damage frame rewrites it; an unplanned frame (the
    /// painter path) forgets them all.
    fn promote_row_signatures(&mut self) {
        let op_rows_valid = std::mem::take(&mut self.damage.op_rows_valid);
        self.frame_stats.row_signatures_reused = std::mem::take(&mut self.damage.signatures.reused);
        if self.damage.mode == TtyDamageMode::Off {
            return;
        }
        let height = self.desired.height;
        let damage = &mut self.damage;
        damage.signatures.current.resize(height, None);
        match damage.frame {
            FrameKind::Full => {
                for row in 0..height {
                    let written =
                        !op_rows_valid || damage.op_rows.get(row).copied().unwrap_or(true);
                    damage.signatures.current[row] = if written {
                        None
                    } else {
                        damage.signatures.desired.get(row).copied().flatten()
                    };
                }
            }
            FrameKind::Damage => {
                for (row, touched) in damage.touched.iter().enumerate() {
                    if *touched && row < height {
                        damage.signatures.current[row] = None;
                    }
                }
            }
        }
        damage.signatures.desired.clear();
    }

    // -----------------------------------------------------------------------
    // B2: verify
    // -----------------------------------------------------------------------

    /// Record which rows this frame's plan writes (`on` and `verify`).
    pub(super) fn note_op_rows(&mut self, ops: &[TermOp]) {
        self.damage.op_rows_valid = true;
        let height = self.desired.height;
        let rows = &mut self.damage.op_rows;
        rows.clear();
        rows.resize(height, false);
        for op in ops {
            let span = match *op {
                TermOp::ScrollRows { top, bottom, .. } => top as usize..=bottom as usize,
                TermOp::WriteRun { row, .. }
                | TermOp::EraseToEol { row, .. }
                | TermOp::InsertCells { row, .. }
                | TermOp::DeleteCells { row, .. } => row as usize..=row as usize,
            };
            for row in span.filter(|row| *row < height) {
                rows[row] = true;
            }
        }
    }

    /// Render the damage path on the shadow after the full path rendered
    /// this frame, and count where they disagree.
    pub(super) fn finish_verified_frame(&mut self) {
        let Some(mut shadow) = self.damage.shadow.take() else {
            return;
        };
        let damage_frame = shadow.damage.frame == FrameKind::Damage;
        let touched = shadow.damage.touched.clone();
        shadow.diff_and_render();
        let mut frame = TtyDamageVerifyTotals {
            frames: 1,
            damage_frames: u64::from(damage_frame),
            ..TtyDamageVerifyTotals::default()
        };
        let comparable = self.current.width == shadow.current.width
            && self.current.height == shadow.current.height;
        let mut first_diff = None;
        for row in 0..self.current.height.min(shadow.current.height) {
            let skipped = damage_frame && !touched.get(row).copied().unwrap_or(false);
            let (full, damage) = (self.current.row(row), shadow.current.row(row));
            let same_content = comparable && cells_same_content(full, damage);
            if !same_content {
                frame.screen_diff_rows += 1;
                frame.false_negatives += u64::from(skipped);
                let difference = first_content_difference(full, damage);
                first_diff = first_diff.or(Some((row, difference)));
                tracing::debug!(
                    target: "neomacs::tty_damage",
                    frame = self.damage.verify.frames + 1,
                    row,
                    skipped,
                    ?difference,
                    full_cell = ?difference.and_then(|d| full.get(d.col)),
                    damage_cell = ?difference.and_then(|d| damage.get(d.col)),
                    full_text = %full.iter().map(|cell| cell.ch()).collect::<String>(),
                    damage_text = %damage.iter().map(|cell| cell.ch()).collect::<String>(),
                    "NEOMACS_TTY_DAMAGE=verify: row differs"
                );
            } else if full != damage {
                frame.materialization_diff_rows += 1;
            }
            if skipped && same_content && self.damage.op_rows.get(row).copied().unwrap_or(false) {
                frame.redundant_rewrite_rows += 1;
            }
        }
        frame.byte_diff_frames = u64::from(self.output != shadow.output);
        let totals = &mut self.damage.verify;
        totals.frames += frame.frames;
        totals.damage_frames += frame.damage_frames;
        totals.false_negatives += frame.false_negatives;
        totals.screen_diff_rows += frame.screen_diff_rows;
        totals.materialization_diff_rows += frame.materialization_diff_rows;
        totals.redundant_rewrite_rows += frame.redundant_rewrite_rows;
        totals.byte_diff_frames += frame.byte_diff_frames;
        self.frame_stats.verify = frame;
        if frame.false_negatives + frame.screen_diff_rows > 0 {
            tracing::error!(
                target: "neomacs::tty_damage",
                frame = totals.frames,
                damage_frame,
                false_negatives = frame.false_negatives,
                screen_diff_rows = frame.screen_diff_rows,
                "NEOMACS_TTY_DAMAGE=verify: the damage path left a different screen"
            );
        } else if frame.byte_diff_frames > 0 {
            tracing::debug!(
                target: "neomacs::tty_damage",
                frame = totals.frames,
                redundant_rewrite_rows = frame.redundant_rewrite_rows,
                materialization_diff_rows = frame.materialization_diff_rows,
                full_bytes = self.output.len(),
                damage_bytes = shadow.output.len(),
                "NEOMACS_TTY_DAMAGE=verify: same screen, different bytes"
            );
        }
        if let Some(path) = std::env::var_os("NEOMACS_TTY_DAMAGE_REPORT_FILE")
            && !path.is_empty()
        {
            let line = VerifyReportLine {
                frame: totals.frames,
                damage_frame,
                touched: touched.iter().filter(|touched| **touched).count(),
                verify: frame,
                full_bytes: self.output.len(),
                damage_bytes: shadow.output.len(),
                first_diff,
            }
            .render(
                std::process::id(),
                std::env::var("NEOMACS_TTY_DAMAGE_REPORT_TAG")
                    .ok()
                    .as_deref(),
            );
            append_report_line(std::path::Path::new(&path), &line);
        }
    }

    /// The painter path renders no shadow: drop it (and the knob's frame kind
    /// is honoured by `paint` itself).
    pub(super) fn drop_verify_shadow(&mut self) {
        self.damage.shadow = None;
    }

    /// Whether ROW is planned this frame (`paint`).
    pub(super) fn row_planned(&self, row: usize) -> bool {
        self.damage.frame == FrameKind::Full
            || self.damage.touched.get(row).copied().unwrap_or(true)
    }

    /// Mark the planned rows' cells written (`paint`).
    pub(super) fn mark_planned_rows_written(&mut self) {
        let width = self.desired.width;
        for row in 0..self.desired.height {
            if self.row_planned(row) {
                for cell in &mut self.desired.cells[row * width..(row + 1) * width] {
                    cell.set_materialization(CellMaterialization::Written);
                }
            }
        }
    }

    /// A failed write leaves the terminal unknown.
    pub(super) fn forget_painted_state(&mut self) {
        self.damage.forget_painters();
        self.damage.frame = FrameKind::Full;
    }
}

/// One frame of `NEOMACS_TTY_DAMAGE=verify`, as a line of
/// `NEOMACS_TTY_DAMAGE_REPORT_FILE`.
#[derive(Clone, Copy, Debug)]
pub(super) struct VerifyReportLine {
    pub(super) frame: u64,
    pub(super) damage_frame: bool,
    pub(super) touched: usize,
    pub(super) verify: TtyDamageVerifyTotals,
    pub(super) full_bytes: usize,
    pub(super) damage_bytes: usize,
    /// The first row whose content differs, and where in it.
    pub(super) first_diff: Option<(usize, Option<CellDifference>)>,
}

impl VerifyReportLine {
    /// The line, newline included. PID and TAG (`NEOMACS_TTY_DAMAGE_REPORT_TAG`,
    /// which the TUI harness sets to the test's name) say which process
    /// wrote it: every editor of a parallel test suite appends to one file.
    pub(super) fn render(&self, pid: u32, tag: Option<&str>) -> String {
        let mut line = format!(
            "frame={} kind={} touched={} false_negatives={} screen_diff_rows={} materialization_diff_rows={} redundant_rewrite_rows={} byte_diff={} full_bytes={} damage_bytes={} pid={}",
            self.frame,
            if self.damage_frame { "damage" } else { "full" },
            self.touched,
            self.verify.false_negatives,
            self.verify.screen_diff_rows,
            self.verify.materialization_diff_rows,
            self.verify.redundant_rewrite_rows,
            self.verify.byte_diff_frames,
            self.full_bytes,
            self.damage_bytes,
            pid,
        );
        if let Some((row, difference)) = self.first_diff {
            // `diff=ROW:COL:FIELD`, or `diff=ROW:width` when the rows differ
            // in length.
            match difference {
                Some(CellDifference { col, field }) => {
                    line.push_str(&format!(" diff={row}:{col}:{}", field.as_str()));
                }
                None => line.push_str(&format!(" diff={row}:width")),
            }
        }
        if let Some(tag) = tag.filter(|tag| !tag.is_empty()) {
            // One token: the line stays whitespace-separated `key=value`s.
            line.push_str(" test=");
            line.extend(
                tag.chars()
                    .map(|ch| if ch.is_whitespace() { '_' } else { ch }),
            );
        }
        line.push('\n');
        line
    }
}

/// Append LINE to the report at PATH with a single `write` on a file opened
/// with `O_APPEND`, so that lines from editors writing the same report
/// concurrently never interleave (`writeln!` on a `File` issues one `write`
/// per formatted piece).

pub(super) fn append_report_line(path: &std::path::Path, line: &str) {
    use std::io::Write as _;
    let Ok(mut file) = neomacs_atomic_publish::open_diagnostic_log(path) else {
        return;
    };
    if let Err(error) = file.write_all(line.as_bytes()) {
        tracing::debug!(
            target: "neomacs::tty_damage",
            %error,
            "NEOMACS_TTY_DAMAGE_REPORT_FILE: append failed"
        );
    }
}

/// How two renderers' screen models compare ([`TtyRif::compare_screen`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenMatch {
    /// Every cell equal, erased/written materialization included.
    Identical,
    /// Every cell shows the same thing; some materialization differs.
    SameContent,
    /// Some cell shows something else (or the grids differ in size).
    Different,
}

impl TtyRif {
    /// Compare this renderer's screen model with OTHER's.
    pub fn compare_screen(&self, other: &TtyRif) -> ScreenMatch {
        if self.current.width != other.current.width || self.current.height != other.current.height
        {
            return ScreenMatch::Different;
        }
        if self.current.cells == other.current.cells {
            return ScreenMatch::Identical;
        }
        if cells_same_content(&self.current.cells, &other.current.cells) {
            ScreenMatch::SameContent
        } else {
            ScreenMatch::Different
        }
    }
}

#[cfg(test)]
#[path = "damage/tests/damage_test.rs"]
mod tests;
