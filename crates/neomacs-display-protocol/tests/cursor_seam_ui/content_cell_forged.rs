use neomacs_display_protocol::glyph_matrix::{
    ContentCellId, RenderCellId, RowIndex, VisualCol,
};
use neomacs_display_protocol::types::DisplayWindowId;

fn main() {
    let render = RenderCellId::new(
        DisplayWindowId::new(1),
        RowIndex::new(0),
        VisualCol::new(0),
    );
    let _ = ContentCellId::from_verified_cell(render);
    let _ = ContentCellId { render };
}
