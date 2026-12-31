use crate::display_row::finalizer::RowTrailingFaceFill;
use crate::display_row::metrics::DisplayRowFallbackMetrics;
use crate::display_row::render_state::{DisplayRowOutputProgress, RenderedDisplayRow};
use neomacs_display_protocol::face::{BoxLineGeometry, BoxRunMembership};
use neomacs_display_protocol::glyph_matrix::GlyphRow;
use neomacs_display_protocol::types::{FaceId, Rect};
use neovm_core::emacs_core::intern::WellKnown;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
// The shared `Line` suffix is domain-meaningful (tab/header/mode LINES); renaming
// the variants would obscure intent, so the naming lint is allowed here.
#[allow(clippy::enum_variant_names)]
pub(crate) enum WindowChromeKind {
    TabLine,
    HeaderLine,
    ModeLine,
}

impl WindowChromeKind {
    /// The fixed GNU chrome format variable this kind is rendered from.
    pub(crate) const fn format_var(self) -> WellKnown {
        match self {
            Self::TabLine => WellKnown::TabLineFormat,
            Self::HeaderLine => WellKnown::HeaderLineFormat,
            Self::ModeLine => WellKnown::ModeLineFormat,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FrameChromeKind {
    TabBar,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DisplayRowOwner {
    WindowChrome {
        window_id: u64,
        kind: WindowChromeKind,
    },
    FrameChrome {
        kind: FrameChromeKind,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DisplayRowBoundsPolicy {
    /// Legacy allocation behavior retained only by lifecycle unit fixtures.
    #[cfg(test)]
    PreserveAllocatedMinimum,
    /// Use the row produced by shaping, including its face metrics, display
    /// properties, and media.  A previous window allocation is not intrinsic
    /// content and must not prevent a chrome row from shrinking.
    MeasureIntrinsic,
    /// Ignore row layout metrics and fit only the materialized glyph/media
    /// content.  Frame chrome uses this while converging its reserved band.
    MeasureContent,
}

pub(crate) struct MeasuredDisplayRow {
    owner: DisplayRowOwner,
    row_index: u32,
    bounds: Rect,
    rendered: RenderedDisplayRow,
}

/// The two coordinate-space views of media embedded in a measured display row.
///
/// Display-row shaping starts at a row-local horizontal origin, while its
/// vertical baseline is expressed in the render attempt's coordinate space.
/// Row owners can subsequently move the measured row (most notably a tall,
/// bottom-anchored mode line).  Keeping this conversion here makes the measured
/// row the single authority for placing both its glyph row and its media.
fn stable_pixel_ceil(px: f32) -> f32 {
    if !px.is_finite() {
        return 1.0;
    }
    let px = px.max(1.0);
    let rounded = px.round();
    if (px - rounded).abs() <= 0.01 {
        rounded.max(1.0)
    } else {
        px.ceil().max(1.0)
    }
}

fn rendered_display_row_content_height(rendered: &RenderedDisplayRow) -> f32 {
    let mut max_ascent = 0.0_f32;
    let mut max_descent = 0.0_f32;
    for glyph in rendered.row().glyphs.iter().flatten() {
        if glyph.padding {
            continue;
        }
        let glyph_metrics = (glyph.pixel_height > 0.0).then_some((
            glyph.pixel_ascent.max(0.0).min(glyph.pixel_height),
            (glyph.pixel_height - glyph.pixel_ascent).max(0.0),
        ));
        let face_metrics = rendered
            .faces()
            .iter()
            .map(|face| face.face())
            .find(|face| face.id == glyph.face_id)
            .map(|face| {
                (
                    face.font_ascent.max(0) as f32,
                    face.font_descent.max(0) as f32,
                )
            });
        if let Some((ascent, descent)) = glyph_metrics.or(face_metrics) {
            // GNU records a raised/lowered glyph as baseline-relative ascent
            // and descent, then takes the maxima independently.  Adding the
            // absolute offset to a scalar height over-counts the side that
            // moved back inside the row.
            max_ascent = max_ascent.max((ascent - glyph.vertical_offset_px).max(0.0));
            max_descent = max_descent.max((descent + glyph.vertical_offset_px).max(0.0));
        }
    }
    (max_ascent + max_descent).max(1.0)
}

/// Compute the row height a `MeasuredDisplayRow` would resolve for the given
/// rendered row, fallback height, and bounds policy — without consuming the
/// rendered row. The chrome render uses this to learn a row's real height the
/// moment it is built (before wrapping it for install), so the bottom-anchored
/// mode line can be pinned to the window bottom and its measured height reported
/// as `window-mode-line-height`. Sharing this helper with `MeasuredDisplayRow`
/// guarantees the reported height equals the height the installed row renders
/// at.
pub(crate) fn measured_display_row_height(
    rendered: &RenderedDisplayRow,
    fallback_height: f32,
    bounds_policy: DisplayRowBoundsPolicy,
) -> f32 {
    let content_height = stable_pixel_ceil(rendered_display_row_content_height(rendered));
    #[cfg(test)]
    let allocated_height = stable_pixel_ceil(
        fallback_height
            .max(rendered.row().height_px)
            .max(rendered.progress().height())
            .max(content_height),
    );
    #[cfg(not(test))]
    let _ = fallback_height;
    match bounds_policy {
        #[cfg(test)]
        DisplayRowBoundsPolicy::PreserveAllocatedMinimum => allocated_height,
        DisplayRowBoundsPolicy::MeasureIntrinsic => stable_pixel_ceil(
            rendered
                .row()
                .height_px
                .max(rendered.progress().height())
                .max(content_height),
        ),
        DisplayRowBoundsPolicy::MeasureContent => content_height,
    }
    .max(1.0)
}

impl MeasuredDisplayRow {
    pub(crate) fn new(
        owner: DisplayRowOwner,
        row_index: u32,
        fallback_bounds: Rect,
        rendered: RenderedDisplayRow,
        bounds_policy: DisplayRowBoundsPolicy,
    ) -> Self {
        let height = measured_display_row_height(&rendered, fallback_bounds.height, bounds_policy);
        Self {
            owner,
            row_index,
            bounds: Rect::new(
                fallback_bounds.x,
                fallback_bounds.y,
                fallback_bounds.width,
                height,
            ),
            rendered,
        }
    }

    pub(crate) fn owner(&self) -> DisplayRowOwner {
        self.owner
    }

    pub(crate) fn row_index(&self) -> u32 {
        self.row_index
    }

    pub(crate) fn bounds(&self) -> Rect {
        self.bounds
    }

    pub(crate) fn rendered(&self) -> &RenderedDisplayRow {
        &self.rendered
    }

    pub(crate) fn row_height(&self) -> f32 {
        if self.bounds.height > 0.0 {
            self.bounds.height
        } else {
            1.0
        }
    }

    pub(crate) fn row_ascent(&self) -> f32 {
        self.rendered
            .row()
            .ascent_px
            .max(0.0)
            .min(self.row_height())
    }

    /// Fill the row in the face of its owner through the right edge, and end a
    /// box of that face there. This runs after the row is measured: it updates
    /// the output progress, but cannot change the height of the row.
    ///
    /// GNU fills with spaces up to where the right line of the box begins, and
    /// then widens the last glyph of the row for that line, but not beyond the
    /// edge (`init_iterator` and `display_mode_line`, src/xdisp.c:3540-3557,
    /// 28289-28318). A space is as high as its face, also in a row that an
    /// image makes higher; the background covers the row in any case.
    pub(crate) fn fill_trailing_background(
        &mut self,
        face_id: FaceId,
        box_line: Option<BoxLineGeometry>,
        space: DisplayRowFallbackMetrics,
    ) {
        let remaining_width = (self.bounds.width - self.rendered.progress().end_x()).max(0.0);
        let line_px = box_line.map_or(0.0, |line| line.advance_expansion_per_edge().get());
        if box_line.is_some() && remaining_width <= line_px {
            self.rendered.end_box_run_at_last_glyph(remaining_width);
            return;
        }
        self.rendered.apply_trailing_face_fill(
            RowTrailingFaceFill::new(
                face_id,
                remaining_width,
                space.row_height().min(self.row_height()),
                space.ascent().min(self.row_ascent()),
                space.char_width(),
            )
            .with_box_vertical_edges(
                self.rendered
                    .trailing_fill_box_edges(BoxRunMembership::from_boxed(box_line.is_some())),
            )
            .with_line_in_last_cell(line_px),
        );
    }

    pub(crate) fn reanchor_y(&mut self, y: f32) {
        self.bounds.y = y;
    }

    /// Constrain this measured row vertically so it remains strictly inside
    /// an already-committed semantic chrome band when retry is impossible
    /// (`ExhaustionSnapshot`, issue #1317).
    pub(crate) fn clamp_vertical_band(&mut self, y: f32, height: f32) {
        self.bounds.y = y;
        self.bounds.height = height.max(0.0);
    }

    pub(crate) fn output_progress(&self) -> DisplayRowOutputProgress {
        self.rendered
            .progress()
            .with_y(self.bounds.y)
            .with_height(self.bounds.height)
    }

    pub(crate) fn frame_chrome_output_row(&self) -> GlyphRow {
        self.rendered
            .materialize_output_row(0.0, self.row_height(), self.row_ascent())
    }

    pub(crate) fn into_window_relative_output_row(self, window_bounds: Rect) -> GlyphRow {
        let pixel_y = self.bounds.y - window_bounds.y;
        let height = self.row_height();
        let ascent = self.row_ascent();
        self.rendered
            .into_materialized_output_row(pixel_y, height, ascent)
    }

    #[cfg(test)]
    pub(crate) fn window_relative_output_row(&self, window_bounds: Rect) -> GlyphRow {
        self.rendered.materialize_output_row(
            self.bounds.y - window_bounds.y,
            self.row_height(),
            self.row_ascent(),
        )
    }
}

#[cfg(test)]
#[path = "measured_state/tests/measured_state_test.rs"]
mod tests;
