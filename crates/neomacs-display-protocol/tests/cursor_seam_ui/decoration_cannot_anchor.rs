use neomacs_display_protocol::glyph_matrix::{RenderCellId, RowSlotPlan};

fn anchor_decoration(plan: &RowSlotPlan<'_>, render: RenderCellId) {
    let _ = plan.content_anchor(render);
}

fn main() {}
