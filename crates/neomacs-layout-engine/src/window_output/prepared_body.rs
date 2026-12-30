//! Position future buffer rows with the same recorder used by synchronous
//! output. This stage grants neither freshness nor window publication rights.

use super::row_geometry::WindowRowGeometry;
use super::snapshot_rows::PreparedWindowRows;
use super::{DisplayRowTerminator, DisplayRowTerminatorCell, DisplayTextRowMetrics};
use crate::display_item::DisplaySourcePosition;
use crate::row_layout::program::{ComputedRow, ComputedRowEnd, RowProgramError};
use neomacs_display_protocol::glyph_matrix::GlyphRow;
use neovm_core::buffer::LispCharPos1;

pub(crate) struct PreparedBody {
    pub glyph_rows: Vec<GlyphRow>,
    pub geometry: PreparedWindowRows,
    pub display_string_glyphs: Vec<neovm_core::window::PresentedDisplayStringGlyph>,
}

/// All origins are in frame pixels, except returned row Y, which is relative
/// to the owning window. Natural buffer text, including visual continuations;
/// display strings require
/// their canonical source-slot projection before they can use this recorder.
#[allow(clippy::too_many_arguments)]
pub(crate) fn position_buffer_rows(
    computed: Vec<ComputedRow>,
    text_row_base: usize,
    text_x: f32,
    body_y: f32,
    window_top: f32,
    window_id: u64,
    window_bounds: neomacs_display_protocol::types::Rect,
    matrix_ncols: usize,
    directions: &crate::row_directions::RowDirections,
    #[cfg(any(test, feature = "redisplay-test-policy"))]
    mode: neovm_core::window::PosnObjectExtentMode,
) -> Result<PreparedBody, RowProgramError> {
    let mut geometry = WindowRowGeometry::new(text_row_base, text_x, window_top);
    #[cfg(any(test, feature = "redisplay-test-policy"))]
    {
        geometry.test_posn_object_extent_mode = Some(mode);
    }
    let mut glyph_rows = Vec::with_capacity(computed.len());
    let mut display_string_glyphs = Vec::new();
    let mut y = body_y;
    for (index, mut computed) in computed.into_iter().enumerate() {
        let (
            DisplaySourcePosition::Buffer {
                buffer_id,
                char_pos: start,
                ..
            },
            DisplaySourcePosition::Buffer {
                buffer_id: end_buffer,
                char_pos: end,
                ..
            },
        ) = (&computed.source.start, &computed.source.end)
        else {
            return Err(RowProgramError::Unsupported);
        };
        let allow_zero_buffer_advance =
            matches!(computed.end_kind, ComputedRowEnd::OverlayContinuation(_));
        if buffer_id != end_buffer || end < start || (end == start && !allow_zero_buffer_advance) {
            return Err(RowProgramError::Unsupported);
        }
        let row_index = (text_row_base + index) as i64;
        let relative_y = (y - window_top).round() as i64;
        geometry.begin_current_row_progress(Some(index), row_index, 0, relative_y, 0);
        geometry.note_row_walk_start(LispCharPos1::from_one_based_usize(start.get() + 1));
        if computed.slots.len() != computed.slot_heights.len()
            || computed.slots.len() != computed.slot_overlay_anchors.len()
        {
            return Err(RowProgramError::Unsupported);
        }
        for ((slot, slot_height), overlay_anchor) in computed
            .slots
            .into_iter()
            .zip(computed.slot_heights)
            .zip(computed.slot_overlay_anchors)
        {
            // Overlay insertions carry glyph provenance, do not consume buffer
            // positions or add ordinary buffer point cells, and publish
            // per-glyph `OverlayString` hit slots + `(STRING . CHARPOS)`
            // entries at their buffer anchor (sharing the same helpers as
            // `display_row/overlay_string.rs`).
            if matches!(slot.source(), DisplaySourcePosition::LispString { .. }) {
                if let Some(anchor) = overlay_anchor
                    && slot.width_px() > 0.0
                {
                    let buffer_pos = LispCharPos1::from_one_based_usize(anchor.get() + 1);
                    let string_pos = slot.overlay_string_glyph_pos(None);
                    if let Some(glyph) = geometry.push_text_overlay_string_point(
                        buffer_pos,
                        text_x + slot.x_px(),
                        y,
                        slot.width_px(),
                        slot_height,
                        index,
                        slot.col(),
                        string_pos,
                    ) {
                        display_string_glyphs.push(glyph);
                    }
                }
                continue;
            }
            if matches!(slot.source(), DisplaySourcePosition::Synthetic { source_id, .. }
                if source_id.get() == crate::display_row::source_append::SyntheticTextMarker::InvisibleEllipsis.source_id())
            {
                continue;
            }
            let DisplaySourcePosition::Buffer {
                buffer_id: slot_buffer,
                char_pos,
                ..
            } = slot.source()
            else {
                return Err(RowProgramError::Unsupported);
            };
            if slot_buffer != *buffer_id {
                return Err(RowProgramError::Unsupported);
            }
            let buffer_pos = LispCharPos1::from_one_based_usize(char_pos.get() + 1);
            geometry.push_text_display_point(
                buffer_pos,
                text_x + slot.x_px(),
                y,
                slot.width_px(),
                slot_height,
                index,
                slot.col(),
            );
            if let Some((source_id, charpos)) = slot.display_string_origin()
                && let Some(string_index) = source_id.checked_sub(1)
            {
                display_string_glyphs.push(neovm_core::window::PresentedDisplayStringGlyph {
                    row: row_index,
                    x: slot.x_px().round() as i64,
                    col: slot.col() as i64,
                    buffer_pos,
                    string_index,
                    charpos,
                });
            }
        }
        geometry.update_current_row_progress(
            row_index,
            computed.end.col() as i64,
            relative_y,
            computed.end.x_px().round() as i64,
        );
        // A complete physical line's last consumed character is its newline.
        match computed.end_kind {
            ComputedRowEnd::Newline => {
                geometry.note_row_terminator(DisplayRowTerminator::new(
                    LispCharPos1::from_one_based_usize(end.get()),
                    DisplayRowTerminatorCell::new(
                        computed.terminator_width,
                        computed.terminator_height,
                    )
                    .with_ascent(computed.terminator_ascent),
                ));
            }
            ComputedRowEnd::Continuation => {}
            ComputedRowEnd::OverlayContinuation(kind) => {
                geometry.note_overlay_string_row_end(
                    LispCharPos1::from_one_based_usize(end.get() + 1),
                    kind,
                    None,
                    false,
                );
            }
            ComputedRowEnd::Truncated { .. } => {
                geometry.note_truncated_end(LispCharPos1::from_one_based_usize(end.get()));
            }
        }
        geometry.push_text_row(DisplayTextRowMetrics {
            y,
            height: computed.row.height_px,
            ascent: computed.row.ascent_px,
            line_spacing: computed.row.line_spacing_px,
        });
        computed.row.pixel_y = y - window_top;
        computed.row.start_charpos = start.get();
        computed.row.end_charpos = match computed.end_kind {
            ComputedRowEnd::Newline => end.get() - 1,
            ComputedRowEnd::Continuation | ComputedRowEnd::OverlayContinuation(_) => end.get(),
            ComputedRowEnd::Truncated { visible_end } => visible_end,
        };
        crate::display_row::finalizer::GlyphRowFinalizationContext::new(
            window_id,
            text_row_base + index,
            window_bounds,
        )
        .with_bidi_paragraph_direction(directions.resolved_of_row(*start).paragraph_direction())
        .finalize_row(&mut computed.row, matrix_ncols, None);
        // Decoration depends on the finalized paragraph direction. Resolve
        // it after bidi, just as the visible window's fringe pass does.
        if let Some(fringe) = &computed.fringe {
            fringe.decorate_row(
                &mut computed.row,
                matches!(
                    computed.end_kind,
                    ComputedRowEnd::Continuation | ComputedRowEnd::OverlayContinuation(_)
                ),
                computed.continuation,
                matches!(computed.end_kind, ComputedRowEnd::Truncated { .. }),
            );
        }
        computed.row.hash = computed.row.compute_hash();
        y += computed.row.height_px;
        glyph_rows.push(computed.row);
    }
    Ok(PreparedBody {
        glyph_rows,
        geometry: geometry.finish((body_y - window_top).round() as i64),
        display_string_glyphs,
    })
}
