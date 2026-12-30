//! Hands each window's finished glyph rows to its snapshot.
//!
//! The rows are shared with the presentation by reference count. A window
//! whose rows are the ones its snapshot already names is left alone, so a
//! reused snapshot keeps its allocation.

use neomacs_display_protocol::DisplayWindowId;
use neomacs_display_protocol::glyph_matrix::{FrameDisplayState, MatrixRow, TextGeometryUnits};
use neovm_core::window::{ShownRows, WindowPresentationSnapshot};

use crate::types::FrameParams;

pub(super) fn of_window(rows: &[MatrixRow], frame: &FrameParams) -> ShownRows {
    let units = if frame.window_system {
        TextGeometryUnits::Pixels
    } else {
        TextGeometryUnits::TerminalCells
    };
    ShownRows::new(rows, frame.char_width, frame.char_height, units)
}

pub(super) fn publish(
    state: &FrameDisplayState,
    frame: &FrameParams,
    publications: &mut [WindowPresentationSnapshot],
) {
    for publication in publications {
        let window = DisplayWindowId::new(publication.window_id().0 as i64);
        let rows = state
            .window_matrices
            .iter()
            .find(|entry| entry.window_id == window)
            .map(|entry| entry.matrix.rows.as_slice());
        let current = publication.display_snapshot().shown_rows.as_ref();
        let unchanged = match (rows, current) {
            (Some(rows), Some(current)) => current.shares(rows),
            (None, None) => true,
            (Some(_), None) | (None, Some(_)) => false,
        };
        if !unchanged {
            publication.display_snapshot_mut().shown_rows = rows.map(|rows| of_window(rows, frame));
        }
    }
}
