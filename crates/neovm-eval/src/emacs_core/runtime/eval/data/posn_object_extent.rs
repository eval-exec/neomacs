//! The extents GNU reports for what is drawn at a terminal position. They
//! come from the retained current matrix. Physical layout metrics are separate.
use super::window_state::{WindowDisplaySnapshot, WindowPart};
use neomacs_display_protocol::glyph_matrix::GlyphArea;
pub use neomacs_display_protocol::posn_object_extent::PosnObjectExtent;

/// Read accepted matrix state at the live walk's row/index. Snapshot freshness
/// does not apply: GNU intentionally reads the current matrix even while the
/// iterator sees different live text. Missing accepted rows are Undrawn.
#[inline]
pub fn retained_posn_extent(
    retained: Option<&WindowDisplaySnapshot>,
    row: i64,
    column: i64,
    area: GlyphArea,
) -> PosnObjectExtent {
    retained
        .and_then(|snapshot| snapshot.posn_matrix.as_deref())
        .map_or(PosnObjectExtent::Undrawn, |matrix| {
            matrix.at(row, column, area)
        })
}

pub fn window_part_of_region(
    kind: neomacs_display_protocol::PresentedRegionKind,
) -> Option<WindowPart> {
    use neomacs_display_protocol::PresentedRegionKind as Kind;
    match kind {
        Kind::TextBody => Some(WindowPart::Text),
        Kind::LeftMargin => Some(WindowPart::LeftMargin),
        Kind::RightMargin => Some(WindowPart::RightMargin),
        Kind::LeftFringe => Some(WindowPart::LeftFringe),
        Kind::RightFringe => Some(WindowPart::RightFringe),
        // GNU has one vertical scroll bar part; which side it is drawn on is a
        // frame parameter, not a different posn.
        Kind::LeftScrollBar | Kind::RightScrollBar => Some(WindowPart::VerticalScrollBar),
        Kind::HorizontalScrollBar => Some(WindowPart::HorizontalScrollBar),
        Kind::TabLine => Some(WindowPart::TabLine),
        Kind::HeaderLine => Some(WindowPart::HeaderLine),
        Kind::ModeLine => Some(WindowPart::ModeLine),
        Kind::RightDivider => Some(WindowPart::RightDivider),
        Kind::BottomDivider => Some(WindowPart::BottomDivider),
        Kind::MenuBar | Kind::ToolBar | Kind::CompactBar | Kind::TabBar => None,
    }
}
