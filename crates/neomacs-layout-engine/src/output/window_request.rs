//! Typed output window lifecycle requests.

use neomacs_display_protocol::types::Rect;

/// Owned numeric row-storage capacity. Full mini measurement grows only
/// emitted rows; presentation and ordinary query grids remain fixed.
/// One exclusive output builder owns each selector; independent mutators share no mutable state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum OutputWindowRowCapacity {
    #[default]
    Fixed,
    Growing,
}

/// Whether the last cell of the text area belongs to the `|` between this
/// window and the next one.
///
/// `text_pixel_bounds` counts that cell, as GNU's `window_box_width` does. No
/// text stands on it: GNU takes it from `it->last_visible_x` (src/xdisp.c).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TerminalBorderColumn {
    Absent,
    Reserved,
}

impl TerminalBorderColumn {
    pub(crate) const fn for_window(reserved: bool) -> Self {
        if reserved {
            Self::Reserved
        } else {
            Self::Absent
        }
    }

    /// The part of `text_bounds` that text can stand on.
    pub(crate) fn line_bounds(self, text_bounds: Rect, char_width: f32) -> Rect {
        match self {
            Self::Absent => text_bounds,
            Self::Reserved => Rect::new(
                text_bounds.x,
                text_bounds.y,
                (text_bounds.width - char_width).max(0.0),
                text_bounds.height,
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct OutputWindowBeginRequest {
    pub(crate) window_id: u64,
    pub(crate) nrows: usize,
    pub(crate) ncols: usize,
    pub(crate) row_capacity: OutputWindowRowCapacity,
    pub(crate) pixel_bounds: Rect,
    pub(crate) text_pixel_bounds: Rect,
    pub(crate) text_clip_bounds: Rect,
    pub(crate) selected: bool,
    /// The displayed buffer's paragraph direction (GNU
    /// `it->paragraph_embedding`). Defaults to UAX#9 automatic detection.
    pub(crate) bidi_paragraph_directions: crate::bidi::ParagraphDirections,
    /// Terminal cells or graphical pixels for cursor geometry.
    pub(crate) text_geometry_units: neomacs_display_protocol::glyph_matrix::TextGeometryUnits,
    pub(crate) terminal_border: TerminalBorderColumn,
    /// Output detail level (`FullPresentation` vs monospace TTY geometry-only).
    pub(crate) content_kind: neovm_core::window::SnapshotContentKind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum OutputWindowLifecycleRequest {
    Begin(OutputWindowBeginRequest),
    End,
}

impl OutputWindowBeginRequest {
    pub(crate) fn new(
        window_id: u64,
        nrows: usize,
        ncols: usize,
        pixel_bounds: Rect,
        text_pixel_bounds: Rect,
        text_clip_bounds: Rect,
        selected: bool,
    ) -> Self {
        Self {
            window_id,
            nrows,
            ncols,
            row_capacity: OutputWindowRowCapacity::Fixed,
            pixel_bounds,
            text_pixel_bounds,
            text_clip_bounds,
            selected,
            bidi_paragraph_directions: crate::bidi::ParagraphDirections::default(),
            text_geometry_units: neomacs_display_protocol::glyph_matrix::TextGeometryUnits::default(
            ),
            terminal_border: TerminalBorderColumn::Absent,
            content_kind: neovm_core::window::SnapshotContentKind::FullPresentation,
        }
    }

    pub(crate) fn with_bidi_paragraph_directions(
        mut self,
        direction: crate::bidi::ParagraphDirections,
    ) -> Self {
        self.bidi_paragraph_directions = direction;
        self
    }

    pub(crate) fn with_text_geometry_units(
        mut self,
        units: neomacs_display_protocol::glyph_matrix::TextGeometryUnits,
    ) -> Self {
        self.text_geometry_units = units;
        self
    }
}

impl OutputWindowLifecycleRequest {
    pub(crate) fn begin(
        window_id: u64,
        nrows: usize,
        ncols: usize,
        pixel_bounds: Rect,
        text_pixel_bounds: Rect,
        text_clip_bounds: Rect,
        selected: bool,
    ) -> Self {
        Self::Begin(OutputWindowBeginRequest::new(
            window_id,
            nrows,
            ncols,
            pixel_bounds,
            text_pixel_bounds,
            text_clip_bounds,
            selected,
        ))
    }

    pub(crate) fn with_bidi_paragraph_directions(
        self,
        direction: crate::bidi::ParagraphDirections,
    ) -> Self {
        match self {
            Self::Begin(request) => Self::Begin(request.with_bidi_paragraph_directions(direction)),
            Self::End => Self::End,
        }
    }

    pub(crate) fn with_text_geometry_units(
        self,
        units: neomacs_display_protocol::glyph_matrix::TextGeometryUnits,
    ) -> Self {
        match self {
            Self::Begin(request) => Self::Begin(request.with_text_geometry_units(units)),
            Self::End => Self::End,
        }
    }

    pub(crate) fn with_terminal_border(self, border: TerminalBorderColumn) -> Self {
        match self {
            Self::Begin(mut request) => {
                request.terminal_border = border;
                Self::Begin(request)
            }
            Self::End => Self::End,
        }
    }

    pub(crate) fn with_row_capacity(self, capacity: OutputWindowRowCapacity) -> Self {
        match self {
            Self::Begin(mut request) => {
                request.row_capacity = capacity;
                Self::Begin(request)
            }
            Self::End => Self::End,
        }
    }

    pub(crate) fn with_content_kind(
        self,
        content_kind: neovm_core::window::SnapshotContentKind,
    ) -> Self {
        match self {
            Self::Begin(mut request) => {
                request.content_kind = content_kind;
                Self::Begin(request)
            }
            Self::End => Self::End,
        }
    }

    pub(crate) fn end() -> Self {
        Self::End
    }
}
