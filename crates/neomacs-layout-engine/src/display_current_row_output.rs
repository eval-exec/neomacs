use crate::composition::last_text_cluster_tail_in_row;
#[cfg(test)]
use crate::display_rendered_row_output_install::install_rendered_display_row_fragment_assets;
#[cfg(test)]
use crate::display_row::builder::DisplayRowPosition;
#[cfg(test)]
use crate::display_row::render_state::RenderedDisplayRow;
#[cfg(test)]
use crate::display_row::text_output::TextRowOutput;
use crate::output::builder::DisplayOutputBuilder;
pub(crate) use crate::output::row_request::DisplayCurrentRowMutation;
#[cfg(test)]
use crate::window_output::WindowOutputEmitter;
use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
use neomacs_display_protocol::glyph_matrix::GlyphRow;
#[cfg(test)]
use neovm_core::emacs_core::Context;

#[cfg(test)]
thread_local! {
    pub(crate) static SCRATCH_GLYPHS_COPIED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) struct DisplayRowCurrentRowOutput<'builder> {
    builder: &'builder mut DisplayOutputBuilder,
}

#[cfg(test)]
struct AppendRenderedDisplayRowFragmentMutation<'a> {
    rendered: &'a RenderedDisplayRow,
}

#[cfg(test)]
impl DisplayCurrentRowMutation for AppendRenderedDisplayRowFragmentMutation<'_> {
    type Output = DisplayRowPosition;

    fn apply(self, row: &mut GlyphRow) -> Self::Output {
        self.rendered.append_fragment_to_current_row(row)
    }
}

impl<'builder> DisplayRowCurrentRowOutput<'builder> {
    pub(crate) fn from_output_builder(builder: &'builder mut DisplayOutputBuilder) -> Self {
        Self { builder }
    }

    pub(crate) fn reborrow(&mut self) -> DisplayRowCurrentRowOutput<'_> {
        DisplayRowCurrentRowOutput {
            builder: self.builder,
        }
    }

    pub(crate) fn current_row_vertical_metrics(&self) -> Option<(f32, f32)> {
        self.builder
            .current_row_for_render()
            .map(|row| (row.height_px, row.ascent_px))
    }

    pub(crate) fn current_row_for_render(&self) -> Option<&GlyphRow> {
        self.builder.current_row_for_render()
    }

    pub(crate) fn current_row_snapshot(&self) -> Option<GlyphRow> {
        self.builder.current_row_for_render().cloned()
    }

    pub(crate) fn apply_current_row_mutation<M>(&mut self, mutation: M) -> Option<M::Output>
    where
        M: DisplayCurrentRowMutation,
    {
        self.builder.apply_current_output_row_mutation(mutation)
    }

    pub(crate) fn apply_current_row_scratch_mutation<M>(&self, mutation: M) -> Option<M::Output>
    where
        M: DisplayCurrentRowMutation,
    {
        let mut row = self.current_row_snapshot()?;
        #[cfg(test)]
        SCRATCH_GLYPHS_COPIED.with(|count| count.set(count.get() + row.total_glyphs()));
        Some(mutation.apply(&mut row))
    }

    #[cfg(test)]
    fn append_rendered_fragment(
        &mut self,
        rendered: &RenderedDisplayRow,
    ) -> Option<DisplayRowPosition> {
        self.builder
            .apply_current_output_row_mutation(AppendRenderedDisplayRowFragmentMutation {
                rendered,
            })
    }

    /// Mark the current buffer-text row as the one that reached the end of the
    /// buffer (GNU `row->ends_at_zv_p`): the walk sets it when the source is
    /// exhausted, on the final text row or the empty EOB placeholder alike.
    /// A no-op when there is no current row or for chrome rows.
    pub(crate) fn mark_text_row_ends_at_zv(&mut self) {
        self.apply_current_row_mutation(MarkTextRowEndsAtZvMutation);
    }

    /// Mark the current buffer-text row as ended by a newline from a display
    /// or overlay string (GNU `row->ends_in_newline_from_string_p`,
    /// `src/xdisp.c:26543`).
    pub(crate) fn mark_text_row_ends_in_newline_from_string(&mut self) {
        self.apply_current_row_mutation(MarkTextRowEndsInNewlineFromStringMutation);
    }

    /// Mark the current buffer-text row as ending inside an invisible-text
    /// ellipsis (GNU `row->ends_in_ellipsis_p`, `src/xdisp.c:26806-26808`).
    pub(crate) fn mark_text_row_ends_in_ellipsis(&mut self) {
        self.apply_current_row_mutation(MarkTextRowEndsInEllipsisMutation);
    }

    /// Replace the current output row with a previously captured snapshot,
    /// dropping every glyph and row-state change an abandoned render made.
    ///
    /// The routed-row route renders a row ONCE through the real append writer
    /// and rewinds it on a refusal; GNU keeps the same ability by saving and
    /// restoring the display iterator around a row attempt (SAVE_IT /
    /// RESTORE_IT, src/xdisp.c:840-861). Returns `false` when no row is
    /// open — a checkpoint is only ever captured against an open row, so the
    /// false arm means the row was closed underneath it.
    pub(crate) fn restore_current_row_snapshot(&mut self, snapshot: GlyphRow) -> bool {
        self.apply_current_row_mutation(RestoreCurrentRowSnapshotMutation { snapshot })
            .is_some()
    }

    pub(crate) fn cluster_tail(&self) -> Option<(char, bool)> {
        // This is inspected before each source character. Borrow the row;
        // cloning its growing glyph vectors makes a line quadratic to walk.
        self.builder
            .current_row_for_render()
            .and_then(last_text_cluster_tail_in_row)
    }
}

/// Wholesale row restore for an abandoned render. Replacing the entire row —
/// rather than truncating glyph areas and patching known fields — is what
/// makes the restore TOTAL: a refusal can happen between any two appended
/// glyphs, and no future row-state field may silently escape the rewind.
struct RestoreCurrentRowSnapshotMutation {
    snapshot: GlyphRow,
}

impl DisplayCurrentRowMutation for RestoreCurrentRowSnapshotMutation {
    type Output = ();

    fn apply(self, row: &mut GlyphRow) {
        *row = self.snapshot;
    }
}

struct MarkTextRowEndsAtZvMutation;

impl DisplayCurrentRowMutation for MarkTextRowEndsAtZvMutation {
    type Output = ();

    fn apply(self, row: &mut GlyphRow) -> Self::Output {
        if row.role != GlyphRowRole::Text {
            return;
        }
        row.ends_at_zv = true;
    }
}

struct MarkTextRowEndsInNewlineFromStringMutation;

impl DisplayCurrentRowMutation for MarkTextRowEndsInNewlineFromStringMutation {
    type Output = ();

    fn apply(self, row: &mut GlyphRow) -> Self::Output {
        if row.role != GlyphRowRole::Text {
            return;
        }
        row.ends_in_newline_from_string = true;
    }
}

struct MarkTextRowEndsInEllipsisMutation;

impl DisplayCurrentRowMutation for MarkTextRowEndsInEllipsisMutation {
    type Output = ();

    fn apply(self, row: &mut GlyphRow) -> Self::Output {
        if row.role != GlyphRowRole::Text {
            return;
        }
        row.ends_in_ellipsis = true;
    }
}

#[cfg(test)]
pub(crate) fn append_rendered_display_row_fragment_to_current_row(
    builder: &mut DisplayOutputBuilder,
    rendered: &RenderedDisplayRow,
    _display_row_index: usize,
) -> DisplayRowPosition {
    for face in rendered.faces() {
        builder.publish_output_face(face);
    }
    let end = DisplayRowCurrentRowOutput::from_output_builder(builder)
        .append_rendered_fragment(rendered)
        .expect("current row");
    install_rendered_display_row_fragment_assets(builder, &[]);
    end
}

#[cfg(test)]
pub(crate) fn append_rendered_display_row_fragment_to_text_row_and_emit(
    builder: &mut DisplayOutputBuilder,
    output_emitter: &mut WindowOutputEmitter,
    evaluator: &mut Context,
    rendered: &RenderedDisplayRow,
    output: TextRowOutput,
) -> DisplayRowPosition {
    let end = append_rendered_display_row_fragment_to_current_row(builder, rendered, output.row());
    output_emitter.emit_text_output_spans(
        evaluator,
        output,
        output.spans_for_source_slots(rendered.source_slots()),
        end,
    );
    end
}
