//! Hands each window's finished glyph rows to its snapshot.
//!
//! The rows are shared with the presentation by reference count. A window
//! whose rows are the ones its snapshot already names is left alone, so a
//! reused snapshot keeps its allocation.

use neomacs_display_protocol::DisplayWindowId;
use neomacs_display_protocol::glyph_matrix::{FrameDisplayState, MatrixRow, TextGeometryUnits};
use neovm_core::window::{LineBreaks, ShownRows, WindowPresentationSnapshot};

use crate::types::{FrameParams, WindowParams};

fn line_breaks(window: Option<&WindowParams>) -> LineBreaks {
    if window.is_some_and(|window| window.word_wrap) {
        LineBreaks::BetweenWords
    } else {
        LineBreaks::AtEdge
    }
}

pub(super) fn of_window(
    rows: &[MatrixRow],
    frame: &FrameParams,
    window: Option<&WindowParams>,
) -> ShownRows {
    let units = if frame.window_system {
        TextGeometryUnits::Pixels
    } else {
        TextGeometryUnits::TerminalCells
    };
    ShownRows::new(
        rows,
        frame.char_width,
        frame.char_height,
        units,
        line_breaks(window),
    )
}

pub(super) fn publish(
    state: &FrameDisplayState,
    frame: &FrameParams,
    windows: &[WindowParams],
    publications: &mut [WindowPresentationSnapshot],
) {
    for publication in publications {
        let id = publication.window_id().0 as i64;
        let params = windows.iter().find(|params| params.window_id == id);
        let window = DisplayWindowId::new(id);
        let rows = state
            .window_matrices
            .iter()
            .find(|entry| entry.window_id == window)
            .map(|entry| entry.matrix.rows.as_slice());
        let current = publication.display_snapshot().shown_rows.as_ref();
        let unchanged = match (rows, current) {
            (Some(rows), Some(current)) => current.shares(rows, line_breaks(params)),
            (None, None) => true,
            (Some(_), None) | (None, Some(_)) => false,
        };
        if !unchanged {
            publication.display_snapshot_mut().shown_rows =
                rows.map(|rows| of_window(rows, frame, params));
        }
    }
}
