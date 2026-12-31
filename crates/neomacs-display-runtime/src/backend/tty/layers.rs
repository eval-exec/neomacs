//! Layered overlay composition over the TTY frame cell matrix.
//!
//! Instead of separate ad-hoc screen writers for menus, tooltips, and child
//! frames, `TtyRif` composites ordered overlay planes onto a single `desired`
//! cell matrix and writes diffs through one terminal writer (`diff_and_render`
//! or `paint`).
//!
//! Bottom-to-top z-order:
//! 1. Root frame (`FrameDisplayState`)
//! 2. [`TtyOverlayLayer::ChildFrame`] (decorated / undecorated TTY child frames)
//! 3. [`TtyOverlayLayer::Tooltip`] (transient terminal tooltips)
//! 4. [`TtyOverlayLayer::Menu`] (interactive terminal popup menus)
//!
//! While any transient overlay (`Tooltip` or `Menu`) is active, `TtyOverlayStack`
//! preserves the underlying base frame (`root` + `ChildFrame`s) and its cursor.
//! Updating or closing a pane re-composites from that base so uncovered cells
//! return cleanly without a separate glass diff or writer.

use super::{
    BlankErase, CellMaterialization, TerminalAdvance, TerminalCursorShape, TtyCell, TtyCellValue,
    TtyGrid, TtyRif,
};
use neomacs_display_protocol::menu::{TerminalMenuPicture, TerminalMenuRow};

/// Explicit z-order of overlay layers above the root TTY frame grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TtyOverlayLayer {
    /// TTY child frames (bottom-to-top in child z-order).
    ChildFrame,
    /// Transient terminal tooltip overlays above child frames.
    Tooltip,
    /// Interactive terminal popup menus (topmost layer).
    Menu,
}

/// Hardware cursor state produced after compositing all active layers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TerminalCursorState {
    /// Cursor hidden (`vi`), no parked cell.
    #[default]
    Hidden,
    /// Cursor hidden (`vi`) and parked at `(row, col)` (for example on the
    /// active TTY menu item for screen readers, matching GNU
    /// `update_frame_with_menu` in `src/dispnew.c`).
    HiddenAt { row: u16, col: u16 },
    /// Cursor visible (`ve`) at `(row, col)` with `shape`.
    Visible {
        row: u16,
        col: u16,
        shape: TerminalCursorShape,
    },
}

impl TerminalCursorState {
    #[inline]
    pub const fn is_visible(self) -> bool {
        matches!(self, Self::Visible { .. })
    }

    #[inline]
    pub const fn position(self) -> Option<(u16, u16)> {
        match self {
            Self::Hidden => None,
            Self::HiddenAt { row, col } | Self::Visible { row, col, .. } => Some((row, col)),
        }
    }

    #[inline]
    pub const fn visible_shape(self) -> Option<TerminalCursorShape> {
        match self {
            Self::Visible { shape, .. } => Some(shape),
            Self::Hidden | Self::HiddenAt { .. } => None,
        }
    }
}

/// One positioned run of cells inside a [`TtyOverlayPlane`].
#[derive(Clone, Debug)]
pub struct TtyOverlayRow {
    pub row: usize,
    pub col: usize,
    pub cells: Vec<TtyCell>,
}

/// A compositable plane of styled terminal cells and an optional cursor
/// override drawn at a specific [`TtyOverlayLayer`].
#[derive(Clone, Debug)]
pub struct TtyOverlayPlane {
    pub layer: TtyOverlayLayer,
    pub rows: Vec<TtyOverlayRow>,
    pub cursor: Option<TerminalCursorState>,
}

impl TtyOverlayPlane {
    /// Build a [`TtyOverlayLayer::Menu`] plane from a resolved menu picture.
    pub fn from_menu_picture(picture: &TerminalMenuPicture) -> Self {
        let rows = picture.rows.iter().map(menu_row_to_overlay_row).collect();
        let cursor = Some(TerminalCursorState::HiddenAt {
            row: u16::try_from(picture.cursor.row).unwrap_or(u16::MAX),
            col: u16::try_from(picture.cursor.column).unwrap_or(u16::MAX),
        });
        Self {
            layer: TtyOverlayLayer::Menu,
            rows,
            cursor,
        }
    }

    /// Build a [`TtyOverlayLayer::ChildFrame`] plane from positioned rows and
    /// an optional cursor override (when the child frame owns the active cursor).
    pub fn child_frame(rows: Vec<TtyOverlayRow>, cursor: Option<TerminalCursorState>) -> Self {
        Self {
            layer: TtyOverlayLayer::ChildFrame,
            rows,
            cursor,
        }
    }

    /// Build a [`TtyOverlayLayer::Tooltip`] plane from positioned rows.
    pub fn tooltip(rows: Vec<TtyOverlayRow>) -> Self {
        Self {
            layer: TtyOverlayLayer::Tooltip,
            rows,
            cursor: None,
        }
    }

    /// Composite this plane onto `grid`, preserving wide-character boundary
    /// invariants and cell metadata whenever a cell overwrites an existing
    /// cell.
    pub fn composite_onto(&self, grid: &mut TtyGrid) {
        for span in &self.rows {
            for (offset, cell) in span.cells.iter().enumerate() {
                let col = span.col + offset;
                if span.row >= grid.height || col >= grid.width {
                    break;
                }
                grid.write_cell(span.row, col, cell);
            }
        }
    }
}

fn menu_row_to_overlay_row(row: &TerminalMenuRow) -> TtyOverlayRow {
    let mut cells = Vec::new();
    for glyph in &row.glyphs {
        let extenders = if glyph.marks.is_empty() {
            None
        } else {
            Some(Box::<str>::from(glyph.marks.as_str()))
        };
        let advance = if extenders.is_some() {
            TerminalAdvance::TerminalResolved
        } else {
            TerminalAdvance::OneColumn
        };
        cells.push(TtyCell::new(TtyCellValue {
            ch: glyph.base,
            attrs: row.attrs,
            blank_erase: BlankErase::Explicit,
            materialization: CellMaterialization::Written,
            padding: false,
            extenders,
            terminal_advance: advance,
        }));
        for _ in 1..glyph.columns {
            cells.push(TtyCell::new(TtyCellValue {
                ch: ' ',
                attrs: row.attrs,
                blank_erase: BlankErase::Explicit,
                materialization: CellMaterialization::Written,
                padding: true,
                extenders: None,
                terminal_advance: TerminalAdvance::OneColumn,
            }));
        }
    }
    TtyOverlayRow {
        row: row.start.row,
        col: row.start.column,
        cells,
    }
}

/// Active overlay stack owned by [`TtyRif`].
///
/// Layers composite strictly bottom-to-top according to [`TtyOverlayLayer`]:
/// `ChildFrame` < `Tooltip` < `Menu`.
#[derive(Clone, Debug, Default)]
pub(super) struct TtyOverlayStack {
    /// Snapshot of the base frame (`root` + `ChildFrame`s) behind transient
    /// overlays (`Tooltip`, `Menu`).
    base_grid: Option<TtyGrid>,
    /// Cursor state of the base frame behind transient overlays.
    base_cursor: Option<TerminalCursorState>,
    /// Active [`TtyOverlayLayer::ChildFrame`] planes in bottom-to-top child
    /// z-order.
    child_frames: Vec<TtyOverlayPlane>,
    /// Active [`TtyOverlayLayer::Tooltip`] plane, if any.
    tooltip: Option<TtyOverlayPlane>,
    /// Active [`TtyOverlayLayer::Menu`] plane, if any.
    menu: Option<TtyOverlayPlane>,
}

impl TtyOverlayStack {
    #[inline]
    pub(super) fn has_transient_overlays(&self) -> bool {
        self.tooltip.is_some() || self.menu.is_some()
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn child_frame_count(&self) -> usize {
        self.child_frames.len()
    }

    pub(super) fn set_child_frames(&mut self, mut planes: Vec<TtyOverlayPlane>) {
        for plane in &mut planes {
            plane.layer = TtyOverlayLayer::ChildFrame;
        }
        self.child_frames = planes;
    }

    pub(super) fn clear_child_frames(&mut self) {
        self.child_frames.clear();
    }

    pub(super) fn clear_base(&mut self) {
        self.base_grid = None;
        self.base_cursor = None;
    }

    /// Composite all [`TtyOverlayLayer::ChildFrame`] planes in bottom-to-top
    /// order onto `target` and apply any child-frame cursor override.
    fn composite_child_frames(&self, target: &mut TtyGrid, cursor: &mut TerminalCursorState) {
        for plane in &self.child_frames {
            plane.composite_onto(target);
            if let Some(overlay_cursor) = plane.cursor {
                *cursor = overlay_cursor;
            }
        }
    }

    /// Composite all active transient overlays (`Tooltip`, then `Menu`) in
    /// z-order onto `target` and apply the topmost overlay cursor override.
    fn composite_transients(&self, target: &mut TtyGrid, cursor: &mut TerminalCursorState) {
        for plane in [self.tooltip.as_ref(), self.menu.as_ref()]
            .into_iter()
            .flatten()
        {
            plane.composite_onto(target);
            if let Some(overlay_cursor) = plane.cursor {
                *cursor = overlay_cursor;
            }
        }
    }

    /// After redisplay rasterizes the root frame into `desired` and `cursor`,
    /// composite [`TtyOverlayLayer::ChildFrame`] planes, refresh the saved
    /// base snapshot when transient overlays are active, and re-apply
    /// [`TtyOverlayLayer::Tooltip`] and [`TtyOverlayLayer::Menu`] on top.
    pub(super) fn sync_after_root_rasterize(
        &mut self,
        desired: &mut TtyGrid,
        cursor: &mut TerminalCursorState,
    ) {
        self.composite_child_frames(desired, cursor);
        if !self.has_transient_overlays() {
            self.base_grid = None;
            self.base_cursor = None;
            return;
        }
        self.base_grid = Some(desired.clone());
        self.base_cursor = Some(*cursor);
        self.composite_transients(desired, cursor);
    }
}

impl TtyRif {
    /// Re-flatten the base screen plus active transient overlays into
    /// `self.desired` and `self.cursor`, ready for the single terminal writer
    /// (`diff_and_render` or `paint`).
    fn flatten_transient_overlays(&mut self) {
        let Some(base) = self.overlays.base_grid.as_ref() else {
            return;
        };
        if base.width == self.desired.width && base.height == self.desired.height {
            self.desired = base.clone();
        } else {
            self.desired = self.current.clone();
        }
        self.cursor = self.overlays.base_cursor.unwrap_or_default();
        self.overlays
            .composite_transients(&mut self.desired, &mut self.cursor);
        // Transient overlays span arbitrary rows; let the planner diff the
        // whole composite matrix against `self.current`.
        self.damage.frame = super::damage::FrameKind::Full;
        self.damage.forget_painters();
    }

    /// Install or update the [`TtyOverlayLayer::Menu`] plane over the current
    /// screen. The caller then flushes through the single terminal writer
    /// (`diff_and_render` or `paint`).
    pub fn set_menu_overlay(&mut self, picture: &TerminalMenuPicture) {
        if self.overlays.base_grid.is_none() {
            self.overlays.base_grid = Some(self.current.clone());
            self.overlays.base_cursor = Some(self.cursor);
        }
        self.overlays.menu = Some(TtyOverlayPlane::from_menu_picture(picture));
        self.flatten_transient_overlays();
    }

    /// Remove the [`TtyOverlayLayer::Menu`] plane. If another transient
    /// overlay remains active (e.g. a tooltip), it stays composited over the
    /// base screen; otherwise the base screen and cursor are restored and a
    /// full redraw is scheduled so the next frame cleanly restores everything.
    pub fn close_menu(&mut self) {
        self.overlays.menu = None;
        if self.overlays.has_transient_overlays() {
            self.flatten_transient_overlays();
        } else {
            if let Some(base) = self.overlays.base_grid.take()
                && base.width == self.desired.width
                && base.height == self.desired.height
            {
                self.desired = base;
            }
            if let Some(cursor) = self.overlays.base_cursor.take() {
                self.cursor = cursor;
            }
            self.damage.frame = super::damage::FrameKind::Full;
            self.force_redraw();
        }
    }

    /// Install or update the [`TtyOverlayLayer::Tooltip`] plane (composited
    /// above child frames and below any open popup menu).
    pub fn set_tooltip_overlay(&mut self, mut plane: TtyOverlayPlane) {
        plane.layer = TtyOverlayLayer::Tooltip;
        if self.overlays.base_grid.is_none() {
            self.overlays.base_grid = Some(self.current.clone());
            self.overlays.base_cursor = Some(self.cursor);
        }
        self.overlays.tooltip = Some(plane);
        self.flatten_transient_overlays();
    }

    /// Remove the [`TtyOverlayLayer::Tooltip`] plane.
    pub fn clear_tooltip_overlay(&mut self) {
        self.overlays.tooltip = None;
        if self.overlays.has_transient_overlays() {
            self.flatten_transient_overlays();
        } else {
            if let Some(base) = self.overlays.base_grid.take()
                && base.width == self.desired.width
                && base.height == self.desired.height
            {
                self.desired = base;
            }
            if let Some(cursor) = self.overlays.base_cursor.take() {
                self.cursor = cursor;
            }
            self.damage.frame = super::damage::FrameKind::Full;
            self.damage.forget_painters();
        }
    }
}

#[cfg(test)]
#[path = "layers/tests/layers_test.rs"]
mod tests;
