use neomacs_display_protocol::frame_chrome::FrameChromeKind;
use neomacs_display_protocol::frame_glyphs::{
    GlyphRowRole, PresentedCellOrigin, PresentedWindowGeometry, PresentedWindowRegions,
};
use neomacs_display_protocol::glyph_matrix::{
    FrameDisplayState, GlyphArea, GlyphProvenance, RowIndex, RowSlotPlan,
};
use neomacs_display_protocol::{
    DisplayWindowId, FrameRect, PresentedHitError, PresentedHitIndex, PresentedHitRegion,
    PresentedRegionKind, PresentedResizeAxis, PresentedResizeEdge, PresentedResizeHandle,
    PresentedStringPosition, PresentedTextPosition, PresentedWindowChromeArea,
};
use neovm_core::window::{WindowDisplaySnapshot, WindowPresentationSnapshot};

mod row_text;

/// All spatial products compiled from one completed redisplay snapshot.
///
/// The plan is deliberately not a transport object: it can only be consumed
/// by [`Self::seal`], which installs window metadata and hit-test geometry as
/// one validated operation.
pub(crate) struct PresentationSpatialPlan {
    windows: Vec<(DisplayWindowId, PresentedWindowGeometry)>,
    hit_index: PresentedHitIndex,
}

impl PresentationSpatialPlan {
    pub(crate) fn compile(
        state: &FrameDisplayState,
        snapshots: &[WindowPresentationSnapshot],
        zero_width_vertical_border_edge: PresentedResizeEdge,
    ) -> Result<Self, PresentedHitError> {
        let mut windows = Vec::new();
        let mut regions = Vec::new();
        let mut resize_handles = Vec::new();
        let mut positions = Vec::new();
        let point_rows_enabled = neovm_core::window::display_point_rows_mode().enabled();
        let text_positions_mode = if point_rows_enabled {
            PresentedTextPositionsMode::Lazy
        } else {
            presented_text_positions_mode()
        };
        let mut deferred_text = Vec::new();

        for (window_z, info) in state.window_infos.iter().enumerate() {
            let Some(snapshot) = snapshots
                .iter()
                .map(WindowPresentationSnapshot::display_snapshot)
                .find(|snapshot| snapshot.window_id.0 as i64 == info.window_id.get())
            else {
                continue;
            };
            let cell_origin = PresentedCellOrigin {
                column: snapshot.cell_origin.column().get(),
                line: snapshot.cell_origin.line().get(),
            };
            let geometry = if snapshot.regions_materialized {
                PresentedWindowGeometry::Complete {
                    cell_origin,
                    regions: snapshot.regions,
                }
            } else {
                PresentedWindowGeometry::Skipped {
                    cell_origin,
                    outer: snapshot.regions.outer,
                }
            };
            windows.push((info.window_id, geometry));

            if !snapshot.regions_materialized {
                continue;
            }
            let window_regions = snapshot.regions;
            let base_z = i32::try_from(window_z)
                .unwrap_or(i32::MAX)
                .saturating_mul(100);
            push_zero_width_horizontal_resize_handles(
                &mut resize_handles,
                info.window_id,
                info.is_minibuffer,
                snapshot,
                snapshots,
                state.char_width,
                zero_width_vertical_border_edge,
            )?;
            let window = Some(info.window_id);
            push_region(
                &mut regions,
                window,
                PresentedRegionKind::TextBody,
                window_regions.text_body,
                base_z,
            )?;
            for (kind, rect, priority) in [
                (
                    PresentedRegionKind::LeftMargin,
                    window_regions.left_margin,
                    10,
                ),
                (
                    PresentedRegionKind::RightMargin,
                    window_regions.right_margin,
                    10,
                ),
                (
                    PresentedRegionKind::LeftFringe,
                    window_regions.left_fringe,
                    10,
                ),
                (
                    PresentedRegionKind::RightFringe,
                    window_regions.right_fringe,
                    10,
                ),
                (
                    PresentedRegionKind::LeftScrollBar,
                    window_regions.left_scroll_bar,
                    20,
                ),
                (
                    PresentedRegionKind::RightScrollBar,
                    window_regions.right_scroll_bar,
                    20,
                ),
                (
                    PresentedRegionKind::HorizontalScrollBar,
                    window_regions.horizontal_scroll_bar,
                    20,
                ),
                (PresentedRegionKind::TabLine, window_regions.tab_line, 20),
                (
                    PresentedRegionKind::HeaderLine,
                    window_regions.header_line,
                    20,
                ),
                (PresentedRegionKind::ModeLine, window_regions.mode_line, 20),
                (
                    PresentedRegionKind::RightDivider,
                    window_regions.right_divider,
                    30,
                ),
                (
                    PresentedRegionKind::BottomDivider,
                    window_regions.bottom_divider,
                    30,
                ),
            ] {
                if let Some(rect) = rect {
                    push_region(&mut regions, window, kind, rect, base_z + priority)?;
                }
            }

            match text_positions_mode {
                PresentedTextPositionsMode::Eager => push_window_text_positions(
                    &mut positions,
                    info.window_id,
                    snapshot,
                    window_regions.text_body,
                )?,
                PresentedTextPositionsMode::Lazy => {
                    if let Some(shared) = snapshots
                        .iter()
                        .find(|publication| {
                            publication.display_snapshot().window_id.0 as i64
                                == info.window_id.get()
                        })
                        .map(WindowPresentationSnapshot::shared_display_snapshot)
                    {
                        let row_text = if point_rows_enabled {
                            row_text::RowWindowText::new(
                                info.window_id,
                                shared.clone(),
                                window_regions.text_body,
                            )?
                        } else {
                            None
                        };
                        deferred_text.push(DeferredWindowText {
                            window: info.window_id,
                            snapshot: shared.clone(),
                            text_body: window_regions.text_body,
                            row_text,
                        });
                    }
                }
            }
        }

        for band in state.frame_chrome.bands() {
            let kind = match band.kind() {
                FrameChromeKind::MenuBar => PresentedRegionKind::MenuBar,
                FrameChromeKind::ToolBar => PresentedRegionKind::ToolBar,
                FrameChromeKind::CompactBar => PresentedRegionKind::CompactBar,
                FrameChromeKind::TabBar => PresentedRegionKind::TabBar,
            };
            regions.push(PresentedHitRegion::new(None, kind, band.bounds(), i32::MAX));
        }

        let string_positions = window_chrome_string_positions(state)?;

        let mut hit_index = PresentedHitIndex::from_parts_with_strings(
            state.presentation_id,
            regions,
            positions,
            string_positions,
        )?
        .with_resize_handles(resize_handles)?;
        if text_positions_mode == PresentedTextPositionsMode::Lazy {
            hit_index = hit_index.with_deferred_text(std::sync::Arc::new(DeferredFrameText {
                windows: deferred_text,
            }));
        }
        Ok(Self { windows, hit_index })
    }

    #[cfg(test)]
    pub(crate) fn hit_index(&self) -> &PresentedHitIndex {
        &self.hit_index
    }

    pub(crate) fn install_for_seal(self, state: &mut FrameDisplayState) {
        for (window, geometry) in self.windows {
            let Some(info) = state
                .window_infos
                .iter_mut()
                .find(|info| info.window_id == window)
            else {
                continue;
            };
            info.geometry = geometry;
            match geometry {
                PresentedWindowGeometry::Complete { regions, .. } => {
                    info.bounds = regions.outer;
                    info.tab_line_height = regions.tab_line.map_or(0.0, |rect| rect.height);
                    info.header_line_height = regions.header_line.map_or(0.0, |rect| rect.height);
                    info.mode_line_height = regions.mode_line.map_or(0.0, |rect| rect.height);
                }
                PresentedWindowGeometry::Skipped { outer, .. } => {
                    info.bounds = outer;
                    info.tab_line_height = 0.0;
                    info.header_line_height = 0.0;
                    info.mode_line_height = 0.0;
                }
            }
        }
        state.presented_hit_index = self.hit_index;
    }

    #[cfg(test)]
    pub(crate) fn seal(self, state: &mut FrameDisplayState) -> Result<(), PresentedHitError> {
        self.install_for_seal(state);
        state.validate_spatial_projections()
    }
}

/// Publish GNU's interaction geometry for a zero-pixel vertical divider.
///
/// A vertical scroll bar suppresses the body-side handle, but tab, header,
/// and mode lines retain one at the applicable edge.  A horizontal scroll bar
/// is an interaction band in its own right and splits, rather than joins, the
/// otherwise continuous resize target.
fn push_zero_width_horizontal_resize_handles(
    handles: &mut Vec<PresentedResizeHandle>,
    window: DisplayWindowId,
    is_minibuffer: bool,
    snapshot: &WindowDisplaySnapshot,
    snapshots: &[WindowPresentationSnapshot],
    char_width: f32,
    edge: PresentedResizeEdge,
) -> Result<(), PresentedHitError> {
    let regions = snapshot.regions;
    if is_minibuffer || regions.right_divider.is_some() {
        return Ok(());
    }

    if !has_adjacent_window(snapshot, snapshots, edge) {
        return Ok(());
    }

    let width = char_width.max(1.0).min(regions.outer.width);
    let has_vertical_scroll_bar =
        regions.left_scroll_bar.is_some() || regions.right_scroll_bar.is_some();
    if has_vertical_scroll_bar {
        for line in [regions.tab_line, regions.header_line, regions.mode_line]
            .into_iter()
            .flatten()
        {
            push_horizontal_resize_handle(
                handles,
                window,
                edge,
                regions,
                width,
                line.y,
                line.height,
            )?;
        }
        return Ok(());
    }

    let content_bottom = regions
        .bottom_divider
        .map_or_else(|| regions.outer.bottom(), |divider| divider.y);
    if let Some(scroll_bar) = regions.horizontal_scroll_bar {
        push_horizontal_resize_handle(
            handles,
            window,
            edge,
            regions,
            width,
            regions.outer.y,
            scroll_bar.y - regions.outer.y,
        )?;
        push_horizontal_resize_handle(
            handles,
            window,
            edge,
            regions,
            width,
            scroll_bar.bottom(),
            content_bottom - scroll_bar.bottom(),
        )?;
    } else {
        push_horizontal_resize_handle(
            handles,
            window,
            edge,
            regions,
            width,
            regions.outer.y,
            content_bottom - regions.outer.y,
        )?;
    }
    Ok(())
}

fn push_horizontal_resize_handle(
    handles: &mut Vec<PresentedResizeHandle>,
    window: DisplayWindowId,
    edge: PresentedResizeEdge,
    regions: PresentedWindowRegions,
    width: f32,
    y: f32,
    height: f32,
) -> Result<(), PresentedHitError> {
    if width <= 0.0 || height <= 0.0 {
        return Ok(());
    }
    let x = match edge {
        PresentedResizeEdge::Leading => regions.outer.x,
        PresentedResizeEdge::Trailing => regions.outer.right() - width,
    };
    let bounds = FrameRect::new(x, y, width, height)
        .map_err(|_| PresentedHitError::InvalidResizeHandleGeometry)?;
    handles.push(PresentedResizeHandle::new(
        window,
        PresentedResizeAxis::Horizontal,
        edge,
        bounds,
    ));
    Ok(())
}

fn has_adjacent_window(
    snapshot: &WindowDisplaySnapshot,
    snapshots: &[WindowPresentationSnapshot],
    edge: PresentedResizeEdge,
) -> bool {
    const EDGE_EPSILON: f32 = 0.01;
    let outer = snapshot.regions.outer;
    snapshots
        .iter()
        .map(WindowPresentationSnapshot::display_snapshot)
        .filter(|candidate| {
            candidate.regions_materialized && candidate.window_id != snapshot.window_id
        })
        .any(|candidate| {
            let candidate_outer = candidate.regions.outer;
            let shares_edge = match edge {
                PresentedResizeEdge::Leading => {
                    (candidate_outer.right() - outer.x).abs() <= EDGE_EPSILON
                }
                PresentedResizeEdge::Trailing => {
                    (candidate_outer.x - outer.right()).abs() <= EDGE_EPSILON
                }
            };
            let overlaps_vertically =
                outer.y < candidate_outer.bottom() && candidate_outer.y < outer.bottom();
            shares_edge && overlaps_vertically
        })
}

/// Where [`window_chrome_string_positions`] finds its glyphs' bounds
/// (`NEOMACS_PRESENT_CHROME_POS`, P3.5 C1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChromePositionSource {
    /// Materialize every glyph of the frame and keep the chrome ones (the
    /// old path: about 0.3M instructions per 40x120 frame).
    Frame,
    /// Materialize only the enabled tab-line, header-line and mode-line rows,
    /// through the same per-row code, so the bounds are identical.
    Rows,
}

#[cfg(test)]
thread_local! {
    static CHROME_POSITION_SOURCE_OVERRIDE: std::cell::Cell<Option<ChromePositionSource>> =
        const { std::cell::Cell::new(None) };
}

/// Force SOURCE on this thread (tests only).
#[cfg(test)]
pub(crate) fn set_chrome_position_source_for_test(source: Option<ChromePositionSource>) {
    CHROME_POSITION_SOURCE_OVERRIDE.with(|cell| cell.set(source));
}

/// The knob, read once per process: `rows`/`on`/`1`/`true`/`yes` select rows;
/// unset selects rows; explicit off or any other value keeps [`ChromePositionSource::Frame`].
fn chrome_position_source() -> ChromePositionSource {
    #[cfg(test)]
    if let Some(source) = CHROME_POSITION_SOURCE_OVERRIDE.with(|cell| cell.get()) {
        return source;
    }
    static SOURCE: std::sync::OnceLock<ChromePositionSource> = std::sync::OnceLock::new();
    *SOURCE.get_or_init(|| {
        parse_chrome_position_source(std::env::var("NEOMACS_PRESENT_CHROME_POS").ok().as_deref())
    })
}

/// Pure numeric policy; concurrent callers retain no Lisp or mutable state.
fn parse_chrome_position_source(value: Option<&str>) -> ChromePositionSource {
    match value
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("rows" | "on" | "1" | "true" | "yes") => ChromePositionSource::Rows,
        _ => ChromePositionSource::Frame,
    }
}

#[cfg(test)]
#[path = "tests/spatial_boolean_policy_test.rs"]
mod boolean_policy_tests;

pub(crate) fn window_chrome_string_positions(
    state: &FrameDisplayState,
) -> Result<Vec<PresentedStringPosition>, PresentedHitError> {
    match chrome_position_source() {
        ChromePositionSource::Rows => Ok(row_chrome_string_positions(state)),
        ChromePositionSource::Frame => frame_chrome_string_positions(state),
    }
}

/// Stream the enabled chrome rows once, straight from each glyph's own
/// provenance.
///
/// A non-padding grid glyph advances the slot column by at least one, so every
/// materialized glyph's slot is unique and its row glyph's `Str` provenance is
/// the source that a slot table would have recorded for it.  The per-row
/// staging buffer and the slot table are therefore both redundant here.
/// (GNU consumes retained matrix rows the same way: no per-frame row copy and
/// no per-frame source table.)
/// Compute the hit-testing bounds for a string-sourced chrome glyph (GNU
/// `mode_line_string`, `src/dispnew.c:6468-6470`).
///
/// Uses the full row-band `box_rect()` (so images with `:margin`, `:ascent`,
/// or `raise` have no dead zones and never poke vertically outside the chrome
/// row band) intersected with `clip_rect()` (so oversized images clipped to a
/// narrow header/mode/tab line stay strictly inside the semantic region).
fn chrome_string_glyph_bounds(
    frame_glyph: &neomacs_display_protocol::frame_glyphs::FrameGlyph,
) -> Option<FrameRect> {
    let mut bounds = frame_glyph.box_rect()?;
    if let Some(clip) = frame_glyph.clip_rect() {
        let left = bounds.x.max(clip.x);
        let top = bounds.y.max(clip.y);
        let right = (bounds.x + bounds.width).min(clip.x + clip.width);
        let bottom = (bounds.y + bounds.height).min(clip.y + clip.height);
        bounds = neomacs_display_protocol::Rect::new(
            left,
            top,
            (right - left).max(0.0),
            (bottom - top).max(0.0),
        );
    }
    if bounds.width <= 0.0 || bounds.height <= 0.0 {
        return None;
    }
    FrameRect::new(bounds.x, bounds.y, bounds.width, bounds.height).ok()
}

fn row_chrome_string_positions(state: &FrameDisplayState) -> Vec<PresentedStringPosition> {
    let mut positions = Vec::with_capacity(chrome_string_glyph_count(state));
    state.for_each_window_matrix_row_materialized_glyph(
        |_, _, row| row.enabled && window_chrome_region(row.role).is_some(),
        |frame_glyph, glyph, row| {
            let Some(slot) = frame_glyph.slot_id() else {
                return;
            };
            let GlyphProvenance::Str { source, index } = glyph.provenance else {
                return;
            };
            let Some(source) = row.string_source(source) else {
                return;
            };
            let Some(region) = window_chrome_region(row.role) else {
                return;
            };
            let Some(bounds) = chrome_string_glyph_bounds(&frame_glyph) else {
                return;
            };
            positions.push(PresentedStringPosition::new(
                slot.window_id,
                region,
                bounds,
                source.string(),
                index as u64,
            ));
        },
    );
    positions
}

/// Capacity for [`row_chrome_string_positions`]: the exact number of enabled
/// chrome-row glyphs that carry a resolvable string source.  This is the count
/// the old slot table was keyed by.
fn chrome_string_glyph_count(state: &FrameDisplayState) -> usize {
    let mut count = 0usize;
    for entry in &state.window_matrices {
        for row in &entry.matrix.rows {
            if !row.enabled || window_chrome_region(row.role).is_none() {
                continue;
            }
            for area in GlyphArea::ALL {
                for glyph in &row.glyphs[area.index()] {
                    if glyph.padding {
                        continue;
                    }
                    if let GlyphProvenance::Str { source, .. } = glyph.provenance
                        && row.string_source(source).is_some()
                    {
                        count += 1;
                    }
                }
            }
        }
    }
    count
}

/// The legacy frame-wide walk (NEOMACS_PRESENT_CHROME_POS=off): build the
/// slot table from the chrome rows, then filter every materialized frame
/// glyph against it.
fn frame_chrome_string_positions(
    state: &FrameDisplayState,
) -> Result<Vec<PresentedStringPosition>, PresentedHitError> {
    let mut sources = rustc_hash::FxHashMap::default();
    for entry in &state.window_matrices {
        for (row_index, row) in entry.matrix.rows.iter().enumerate() {
            let Some(region) = window_chrome_region(row.role) else {
                continue;
            };
            if !row.enabled {
                continue;
            }
            let Ok(row_index) = u32::try_from(row_index) else {
                continue;
            };
            let row_index = RowIndex::new(row_index);
            let plan = match RowSlotPlan::try_new(row, entry.window_id, row_index) {
                Ok(plan) => plan,
                Err(error) => {
                    tracing::warn!(
                        %error,
                        window_id = entry.window_id.get(),
                        row = row_index.get(),
                        "chrome row slot columns overflow; skipping slot-keyed row"
                    );
                    continue;
                }
            };
            for cell in plan.cells() {
                if let GlyphProvenance::Str { source, index } = cell.glyph().provenance
                    && let Some(source) = row.string_source(source)
                {
                    sources.insert(cell.slot_id(), (region, source.string(), index as u64));
                }
            }
        }
    }

    let mut positions = Vec::with_capacity(sources.len());
    let push = |glyph: neomacs_display_protocol::frame_glyphs::FrameGlyph| {
        let Some(slot) = glyph.slot_id() else {
            return;
        };
        let Some(&(region, string, char_index)) = sources.get(&slot) else {
            return;
        };
        let Some(bounds) = chrome_string_glyph_bounds(&glyph) else {
            return;
        };
        positions.push(PresentedStringPosition::new(
            slot.window_id,
            region,
            bounds,
            string,
            char_index,
        ));
    };
    state.for_each_glyph(push);
    Ok(positions)
}

#[cfg(test)]
#[path = "tests/spatial_chrome_positions_test.rs"]
mod chrome_positions_tests;

fn window_chrome_region(role: GlyphRowRole) -> Option<PresentedWindowChromeArea> {
    match role {
        GlyphRowRole::TabLine => Some(PresentedWindowChromeArea::TabLine),
        GlyphRowRole::HeaderLine => Some(PresentedWindowChromeArea::HeaderLine),
        GlyphRowRole::ModeLine => Some(PresentedWindowChromeArea::ModeLine),
        GlyphRowRole::Text | GlyphRowRole::Minibuffer | GlyphRowRole::TabBar => None,
    }
}

/// When a frame's text hit positions are built (`NEOMACS_PRESENT_HIT`,
/// P3.5 C6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PresentedTextPositionsMode {
    /// While composing every frame: one position per visible character plus
    /// the row fallbacks, bucketed and sorted (the old path).
    Eager,
    /// On the first pointer query that needs them, from the frame's shared
    /// window snapshots, by the same code.
    Lazy,
}

#[cfg(test)]
thread_local! {
    static TEXT_POSITIONS_MODE_OVERRIDE: std::cell::Cell<Option<PresentedTextPositionsMode>> =
        const { std::cell::Cell::new(None) };
}

/// Force MODE on this thread (tests only).
#[cfg(test)]
pub(crate) fn set_presented_text_positions_mode_for_test(mode: Option<PresentedTextPositionsMode>) {
    TEXT_POSITIONS_MODE_OVERRIDE.with(|cell| cell.set(mode));
}

/// The knob, read once per process: `lazy`/`rows`/`on`/`1`/`true`/`yes` select
/// [`PresentedTextPositionsMode::Lazy`], as does unset; explicit off or any
/// other value keeps [`PresentedTextPositionsMode::Eager`].
fn presented_text_positions_mode() -> PresentedTextPositionsMode {
    #[cfg(test)]
    if let Some(mode) = TEXT_POSITIONS_MODE_OVERRIDE.with(std::cell::Cell::get) {
        return mode;
    }
    static MODE: std::sync::OnceLock<PresentedTextPositionsMode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        parse_presented_text_positions_mode(std::env::var("NEOMACS_PRESENT_HIT").ok().as_deref())
    })
}

/// Pure numeric policy; concurrent callers retain no Lisp or mutable state.
fn parse_presented_text_positions_mode(value: Option<&str>) -> PresentedTextPositionsMode {
    match value
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("lazy" | "rows" | "on" | "1" | "true" | "yes") => {
            PresentedTextPositionsMode::Lazy
        }
        _ => PresentedTextPositionsMode::Eager,
    }
}

/// One window's input to its text hit positions.
#[derive(Debug)]
struct DeferredWindowText {
    window: DisplayWindowId,
    snapshot: std::sync::Arc<WindowDisplaySnapshot>,
    text_body: neomacs_display_protocol::Rect,
    row_text: Option<row_text::RowWindowText>,
}

/// A frame's text hit positions, built on first use from its windows'
/// shared snapshots, in the order the eager path pushes them.
#[derive(Debug)]
struct DeferredFrameText {
    windows: Vec<DeferredWindowText>,
}

impl neomacs_display_protocol::PresentedTextPositionSource for DeferredFrameText {
    fn text_positions(&self) -> Result<Vec<PresentedTextPosition>, PresentedHitError> {
        let mut positions = Vec::new();
        for window in &self.windows {
            push_window_text_positions(
                &mut positions,
                window.window,
                &window.snapshot,
                window.text_body,
            )?;
        }
        Ok(positions)
    }

    fn hit_text_position(
        &self,
        window: DisplayWindowId,
        x: f32,
        y: f32,
    ) -> neomacs_display_protocol::PresentedTextPositionHit {
        use neomacs_display_protocol::PresentedTextPositionHit;
        // A legacy snapshot anywhere requires the legacy materializer, whose
        // validation rejects malformed geometry in unqueried windows too.
        if self.windows.iter().any(|window| window.row_text.is_none()) {
            return PresentedTextPositionHit::Unsupported;
        }
        for source in self.windows.iter().filter(|source| source.window == window) {
            match source
                .row_text
                .as_ref()
                .expect("checked row sources")
                .hit(x, y)
            {
                Ok(Some(position)) => {
                    return PresentedTextPositionHit::Resolved(Ok(Some(position)));
                }
                Ok(None) => {}
                Err(error) => return PresentedTextPositionHit::Resolved(Err(error)),
            }
        }
        PresentedTextPositionHit::Resolved(Ok(None))
    }

    fn validate_region(
        &self,
        window: DisplayWindowId,
        bounds: FrameRect,
        max_positions: usize,
    ) -> neomacs_display_protocol::PresentedTextRegionValidation {
        use neomacs_display_protocol::PresentedTextRegionValidation;
        let [source] = self.windows.as_slice() else {
            return PresentedTextRegionValidation::Unsupported;
        };
        if source.window != window || source.text_body != bounds.raw() {
            return PresentedTextRegionValidation::Unsupported;
        }
        source
            .row_text
            .as_ref()
            .map_or(PresentedTextRegionValidation::Unsupported, |rows| {
                rows.validate_region(window, bounds, max_positions)
            })
    }

    fn is_empty(&self) -> Option<bool> {
        if self.windows.iter().any(|window| window.row_text.is_none()) {
            None
        } else {
            self.windows.iter().try_fold(true, |empty, window| {
                window
                    .row_text
                    .as_ref()
                    .expect("checked row sources")
                    .is_empty()
                    .map(|window_empty| empty && window_empty)
            })
        }
    }
}

/// A window's text hit positions: one per display point, then the row
/// fallbacks ([`body_text_positions`]), appended to `positions`.
fn push_window_text_positions(
    positions: &mut Vec<PresentedTextPosition>,
    window: DisplayWindowId,
    snapshot: &WindowDisplaySnapshot,
    text_body: neomacs_display_protocol::Rect,
) -> Result<(), PresentedHitError> {
    positions.extend(body_text_positions(window, snapshot, text_body)?);
    Ok(())
}

/// Fill the source-position gaps that have no glyph rectangle of their own.
///
/// Newlines and empty display rows do not produce glyphs, while the area after
/// the last glyph on a row is still clickable.  These spans make the sealed
/// presentation's hit map total over every visible body row.  Exact glyph
/// positions are installed first and therefore win if a font's ink/advance
/// geometry overlaps one of these fallback spans.
fn push_row_fallback_positions(
    positions: &mut Vec<PresentedTextPosition>,
    window: DisplayWindowId,
    snapshot: &WindowDisplaySnapshot,
    text_body: neomacs_display_protocol::Rect,
) -> Result<(), PresentedHitError> {
    if text_body.width <= 0.0 || text_body.height <= 0.0 {
        return Ok(());
    }
    // Group the window's points by output row ONCE. The previous per-row
    // `points.iter().filter(...)` re-scanned every point for every row —
    // O(rows x points) per window per frame.
    let mut points_by_row: rustc_hash::FxHashMap<
        i64,
        Vec<neovm_core::window::DisplayPointSnapshot>,
    > = rustc_hash::FxHashMap::default();
    for point in snapshot.iter_points() {
        points_by_row.entry(point.row).or_default().push(point);
    }
    for row_points in points_by_row.values_mut() {
        row_points.sort_by_key(|point| (point.x, point.col, point.buffer_pos));
    }

    for row in &snapshot.rows {
        let row_points = points_by_row
            .get(&row.row)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        push_one_row_fallback_positions(positions, window, snapshot, text_body, row, row_points)?;
    }
    Ok(())
}

fn push_one_row_fallback_positions(
    positions: &mut Vec<PresentedTextPosition>,
    window: DisplayWindowId,
    snapshot: &WindowDisplaySnapshot,
    text_body: neomacs_display_protocol::Rect,
    row: &neovm_core::window::DisplayRowSnapshot,
    row_points: &[neovm_core::window::DisplayPointSnapshot],
) -> Result<(), PresentedHitError> {
    let body_left = text_body.x;
    let body_right = text_body.x + text_body.width;
    let Some(row_anchor) = row.start_buffer_pos.or(row.end_buffer_pos) else {
        return Ok(());
    };
    let (body_row, body_y) = snapshot.text_body_position(row.row, row.y);
    let top = (text_body.y + body_y as f32).max(text_body.y);
    let bottom = (text_body.y + body_y as f32 + row.height.max(1) as f32)
        .min(text_body.y + text_body.height);
    if bottom <= top {
        return Ok(());
    }

    let mut covered_right = body_left;
    let mut preceding = None;
    for point in row_points {
        let point_left = (text_body.x + point.x as f32).clamp(body_left, body_right);
        let point_right =
            (text_body.x + point.x as f32 + point.width.max(1) as f32).clamp(body_left, body_right);
        if point_left > covered_right {
            let (buffer_position, column) = preceding.map_or(
                (point.buffer_pos.as_i64(), point.col),
                |previous: &neovm_core::window::DisplayPointSnapshot| {
                    (previous.buffer_pos.as_i64(), previous.col)
                },
            );
            push_text_position_span(
                positions,
                window,
                covered_right,
                top,
                point_left - covered_right,
                bottom - top,
                buffer_position,
                body_row,
                column,
                #[cfg(any(test, feature = "redisplay-test-policy"))]
                snapshot.posn_object_extent_mode(),
            )?;
        }
        covered_right = covered_right.max(point_right);
        preceding = Some(point);
    }

    if covered_right < body_right {
        let (buffer_position, column) = preceding
            .map_or((row_anchor.as_i64(), row.start_col), |point| {
                (point.buffer_pos.as_i64(), point.col)
            });
        push_text_position_span(
            positions,
            window,
            covered_right,
            top,
            body_right - covered_right,
            bottom - top,
            buffer_position,
            body_row,
            column,
            #[cfg(any(test, feature = "redisplay-test-policy"))]
            snapshot.posn_object_extent_mode(),
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn push_text_position_span(
    positions: &mut Vec<PresentedTextPosition>,
    window: DisplayWindowId,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    buffer_position: i64,
    row: i64,
    column: i64,
    #[cfg(any(test, feature = "redisplay-test-policy"))]
    test_mode: neovm_core::window::PosnObjectExtentMode,
) -> Result<(), PresentedHitError> {
    if width <= 0.0 || height <= 0.0 {
        return Ok(());
    }
    let bounds = FrameRect::new(x, y, width, height)
        .map_err(|_| PresentedHitError::InvalidTextPositionGeometry)?;
    let mode = {
        #[cfg(any(test, feature = "redisplay-test-policy"))]
        {
            test_mode
        }
        #[cfg(not(any(test, feature = "redisplay-test-policy")))]
        {
            neovm_core::window::posn_object_extent_mode()
        }
    };
    positions.push(
        PresentedTextPosition::new(window, bounds, buffer_position, row, column).with_point_role(
            if mode.enabled() {
                neomacs_display_protocol::posn_object_extent::PosnPointRole::SyntheticBoundary
            } else {
                neomacs_display_protocol::posn_object_extent::PosnPointRole::Glyph
            },
        ),
    );
    Ok(())
}

fn push_region(
    regions: &mut Vec<PresentedHitRegion>,
    window: Option<DisplayWindowId>,
    kind: PresentedRegionKind,
    rect: neomacs_display_protocol::Rect,
    z_order: i32,
) -> Result<(), PresentedHitError> {
    if rect.width == 0.0 || rect.height == 0.0 {
        return Ok(());
    }
    let bounds = FrameRect::new(rect.x, rect.y, rect.width, rect.height)
        .map_err(|_| PresentedHitError::InvalidRegionGeometry)?;
    regions.push(PresentedHitRegion::new(window, kind, bounds, z_order));
    Ok(())
}

/// Build bounded coverage hits from the same immutable row source as visible
/// presentation hits. Legacy or ambiguous row descriptors retain eager
/// compilation, including its global error checks before publication.
pub(crate) fn coverage_hit_index(
    presentation: neomacs_display_protocol::PresentationId,
    window: DisplayWindowId,
    snapshot: std::sync::Arc<WindowDisplaySnapshot>,
    text_body: neomacs_display_protocol::Rect,
) -> Result<PresentedHitIndex, PresentedHitError> {
    let row_text = if row_text::has_unique_ordered_point_rows(&snapshot) {
        row_text::RowWindowText::new(window, snapshot.clone(), text_body)?
    } else {
        None
    };
    let positions = if row_text.is_some() {
        Vec::new()
    } else {
        body_text_positions(window, &snapshot, text_body)?
    };
    let bounds = FrameRect::new(text_body.x, text_body.y, text_body.width, text_body.height)
        .map_err(|_| PresentedHitError::InvalidRegionGeometry)?;
    let index = PresentedHitIndex::from_parts(
        presentation,
        vec![PresentedHitRegion::new(
            Some(window),
            PresentedRegionKind::TextBody,
            bounds,
            0,
        )],
        positions,
    )?;
    Ok(if let Some(row_text) = row_text {
        index.with_deferred_text(std::sync::Arc::new(DeferredFrameText {
            windows: vec![DeferredWindowText {
                window,
                snapshot,
                text_body,
                row_text: Some(row_text),
            }],
        }))
    } else {
        index
    })
}

/// Shared body source geometry for visible rows and bounded scroll coverage.
/// The caller supplies its own body extent; this grants no query freshness.
pub(crate) fn body_text_positions(
    window: DisplayWindowId,
    snapshot: &WindowDisplaySnapshot,
    text_body: neomacs_display_protocol::Rect,
) -> Result<Vec<PresentedTextPosition>, PresentedHitError> {
    let mut positions = Vec::new();
    // Points are ordered by buffer position, so consecutive points
    // almost always share a row: memoize the last hit in front of
    // the (sorted body_rows) binary search. The previous per-point
    // linear scan was O(points x rows) per window per frame.
    let mut last_body_row: Option<&neovm_core::window::PresentedBodyRowSnapshot> = None;
    for point in snapshot.iter_points() {
        let body_row = match last_body_row.filter(|row| row.output_row == point.row) {
            Some(row) => row,
            None => {
                let row = snapshot.body_row_for_output_row(point.row).ok_or(
                    PresentedHitError::MissingBodyRow {
                        window: window,
                        output_row: point.row,
                    },
                )?;
                last_body_row = Some(row);
                row
            }
        };
        let raw_x = text_body.x + point.x as f32;
        let raw_y = text_body.y + body_row.body_y as f32;
        let left = raw_x.max(text_body.x);
        let top = raw_y.max(text_body.y);
        let right = (raw_x + point.width.max(1) as f32).min(text_body.x + text_body.width);
        let bottom = (raw_y + point.height.max(1) as f32).min(text_body.y + text_body.height);
        if right <= left || bottom <= top {
            continue;
        }
        let bounds = FrameRect::new(left, top, right - left, bottom - top)
            .map_err(|_| PresentedHitError::InvalidTextPositionGeometry)?;
        positions.push(
            PresentedTextPosition::new(
                window,
                bounds,
                point.buffer_pos.as_i64(),
                body_row.body_row,
                point.col,
            )
            .with_point_role(if snapshot.posn_object_extent_mode().enabled() {
                point.role
            } else {
                neomacs_display_protocol::posn_object_extent::PosnPointRole::Glyph
            }),
        );
    }
    push_row_fallback_positions(&mut positions, window, snapshot, text_body)?;
    Ok(positions)
}

#[cfg(test)]
#[path = "tests/spatial_coverage_test.rs"]
mod coverage_tests;

#[cfg(test)]
#[path = "tests/spatial_visible_order_test.rs"]
mod visible_order_tests;
