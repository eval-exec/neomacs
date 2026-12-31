//! Simulated accepted TTY matrix
//! facts for the eight existing posn fixtures. Full live GNU expectations stay
//! in neomacs-tui-tests::posn_object_extent_oracle; these assertions isolate
//! the dimension cell without changing any fake fixture's physical geometry.
use super::*;
use crate::window::DisplayFrameTestExt;
use crate::window::{FrameId, WindowId};
use neomacs_display_protocol::posn_object_extent::{PosnMatrixRow, PosnMatrixSnapshot};

/// Attach explicitly accepted numeric TTY rows to an already retained fixture.
/// ROW is the raw output-matrix row, including chrome, not the body-relative
/// row reported to Lisp. USED is an explicit materialized TEXT glyph count,
/// never inferred from point width, rectangle extents, or source length.
/// Other slots are disabled. A stored TTY glyph has width1/ascent+descent0;
/// row height is1 (GNU term.c append_glyph and dispnew.c buffer_posn_from_coords).
/// The old physical geometry remains unchanged to test that distinction.
/// These immutable numeric snapshots belong to this test Context only.
pub(super) fn install_accepted_tty_fixture_rows(
    eval: &mut Context,
    frame_id: FrameId,
    windows: &[(WindowId, usize, usize)],
) {
    let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
    let snapshots = windows
        .iter()
        .map(|&(window, row, used)| {
            let mut snapshot = frame
                .redisplay_snapshot(window)
                .expect("retained fixture")
                .clone();
            snapshot.posn_matrix = Some(accepted_tty_rows(row, used));
            snapshot
        })
        .collect();
    frame.replace_redisplay_cache_for_test(snapshots);
}

/// A terminal matrix with USED cells in output ROW, and nothing else drawn.
pub(super) fn accepted_tty_rows(row: usize, used: usize) -> std::sync::Arc<PosnMatrixSnapshot> {
    let mut rows = (0..=row)
        .map(|index| PosnMatrixRow {
            enabled: false,
            y: index as i64,
            height: 1,
            areas: [0; 3],
        })
        .collect::<Vec<_>>();
    rows[row].enabled = true;
    rows[row].areas[neomacs_display_protocol::glyph_matrix::GlyphArea::Text.index()] = used;
    std::sync::Arc::new(PosnMatrixSnapshot { rows })
}
