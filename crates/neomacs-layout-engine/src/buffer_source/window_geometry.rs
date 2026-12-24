use crate::buffer_source::row_prelude::BufferSourceRowPreludeRequestContext;
use crate::display_row::lisp_string::DisplayRowPrefixValues;
use crate::display_row::walk_state::{LineNumberFieldLayout, LineNumberRenderState};
use crate::display_row::width::DisplayRowCharWidthPolicy;
use crate::neovm_bridge::LayoutVar;
use crate::neovm_bridge::{
    LayoutBufferView, RustBufferAccess, buffer_local_bool, buffer_local_int, buffer_local_value,
};
#[cfg(test)]
use crate::types::LineWrapMode;
use crate::types::{DisplayLineNumbersMode, WindowKind, WindowParams};
use crate::window_layout::WindowLayoutBox;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BufferWindowGeometryRequest {
    text_x: f32,
    text_y: f32,
    text_width: f32,
    text_height: f32,
    vscroll: f32,
    kind: WindowKind,
    /// GUI (window-system) frame.  The GNU vscroll content-up shift is a
    /// graphical, sub-pixel concept; TTY frames are a char-cell grid and keep
    /// the historical behavior (vscroll shrinks the visible area, if set at all),
    /// so the shift is applied only when this is true.
    window_system: bool,
    glyph_matrix_body_height_px: i64,
    glyph_matrix_vscroll_px: i32,
    glyph_matrix_row_scale: std::num::NonZeroU32,
    glyph_matrix_rows: Option<usize>,
    smallest_opened_font_height: Option<u32>,
    top_chrome_rows: usize,
    bottom_chrome_rows: usize,
    char_width: f32,
    char_height: f32,
    /// Ceiling (in display rows) from `max-mini-window-height` for a
    /// minibuffer window.  `None` for ordinary windows; set via
    /// `with_max_mini_window_rows`.  GNU `resize_mini_window` measures the
    /// mini-window's content height with `move_it_to(ZV)` UNCLAMPED and only
    /// clips the result to this ceiling, so the walk must be allowed to emit
    /// up to this many rows even when the window is currently one row tall.
    max_mini_window_rows: Option<usize>,
    matrix_width: f32,
    measurement_rows: Option<std::num::NonZeroUsize>,
    source_extent: crate::types::WindowSourceExtent,
    measurement_pixels: Option<std::num::NonZeroUsize>,
}

/// Frame-absolute origin of the body row walk.
///
/// Separating walk origin from immutable physical viewport `text_y` ensures
/// `text_y` and [`BufferWindowGeometry::physical_text_bottom_y`] (used by EOB
/// empty-line fillers, cursor visibility checks, `edit_sync`, and retry bounds)
/// are never mutated by partial scroll/edit replays.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum WindowWalkOrigin {
    /// Full window walk starting at `text_y - vscroll_px` (GNU `w->vscroll`
    /// content-up shift; zero for minibuffer/TTY windows).
    Full { vscroll_px: f32 },
    /// Partial scroll/edit replay starting at an explicit frame-absolute Y
    /// (`params.bounds.y + scroll.exposed_text_y`), which already incorporates
    /// any active `vscroll`.
    PartialReplay { start_y: f32 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BufferWindowGeometry {
    pub(crate) text_x: f32,
    pub(crate) text_y: f32,
    pub(crate) text_width: f32,
    pub(crate) text_height: f32,
    /// Origin of the body row walk (full walk with optional vscroll shift, or
    /// an explicit partial-replay origin that leaves physical `text_y` intact).
    pub(crate) walk_origin: WindowWalkOrigin,
    pub(crate) char_width: f32,
    pub(crate) char_height: f32,
    pub(crate) max_rows: usize,
    /// Owned body storage, independent of physical viewport row budgets.
    /// GUI storage reserves the semantic desired-matrix capacity; a shorter
    /// realized face may additionally widen an attempt. Scroll margin keeps
    /// using `max_rows`.
    pub(crate) matrix_body_rows: usize,
    /// Semantic total desired-matrix rows for an ordinary GUI viewport.
    pub(crate) desired_matrix_rows: Option<usize>,
    pub(crate) display_text_row_base: usize,
    /// Matrix row index of the first body row (equal to `top_chrome_rows`),
    /// preserved even when a partial scroll/edit replay shifts
    /// `display_text_row_base` to `exposed_row_base`.
    pub(crate) body_text_row_base: usize,
    pub(crate) display_text_rows: usize,
    pub(crate) bottom_chrome_rows: usize,
    pub(crate) mode_line_display_row: usize,
    /// Capacity of GNU's complete TEXT_AREA, including the line-number prefix.
    ///
    /// This is deliberately not a bare `usize`: buffer-content capacity is
    /// smaller when line numbers are enabled, and passing that value to the
    /// glyph matrix caused presentation to reset ordinary text onto the prefix.
    pub(crate) matrix_columns: GlyphMatrixColumnCapacity,
    pub(crate) line_number_pixel_width: f32,
    pub(crate) content_x: f32,
    /// Frame-absolute Y at which the body row walk stops emitting rows.
    ///
    /// Distinct from [`Self::physical_text_bottom_y`] (`text_y + text_height`):
    /// for an ordinary window with active `vscroll`, this is lifted to the
    /// shifted bottom edge `(text_y - vscroll) + max_rows * char_height` so the
    /// walk can emit the extra partially-visible bottom row; for a minibuffer it
    /// is lifted to span `max_rows` for GNU `resize_mini_window` measurement.
    /// Physical visibility / cursor clipping / `edit_sync` must always use
    /// [`Self::physical_text_bottom_y`].
    pub(crate) walk_bottom_y: f32,
}

#[cfg(test)]
impl BufferWindowGeometry {
    pub(crate) fn for_capacity_test(max_rows: usize, text_height: f32) -> Self {
        Self {
            text_x: 0.0,
            text_y: 0.0,
            text_width: 800.0,
            text_height,
            walk_origin: WindowWalkOrigin::Full { vscroll_px: 0.0 },
            char_width: 8.0,
            char_height: 16.0,
            max_rows,
            matrix_body_rows: max_rows,
            desired_matrix_rows: Some(max_rows),
            display_text_row_base: 0,
            body_text_row_base: 0,
            display_text_rows: max_rows,
            bottom_chrome_rows: 0,
            mode_line_display_row: max_rows,
            matrix_columns: GlyphMatrixColumnCapacity(80),
            line_number_pixel_width: 0.0,
            content_x: 0.0,
            walk_bottom_y: text_height,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GlyphMatrixColumnCapacity(usize);

impl GlyphMatrixColumnCapacity {
    fn for_text_area(width_policy: DisplayRowCharWidthPolicy, text_width: f32) -> Self {
        Self(width_policy.columns_for_width(text_width))
    }

    pub(crate) const fn get(self) -> usize {
        self.0
    }
}

pub(crate) struct BufferWindowGeometryPlan {
    pub(crate) geometry: BufferWindowGeometry,
    pub(crate) line_number_field: LineNumberFieldLayout,
}

impl BufferWindowGeometry {
    /// Absolute frame Y at which the body row-walk begins.  For a full walk on
    /// an ordinary window with an active vscroll this is `text_y - vscroll_px`
    /// (top-clipped first row); for a partial scroll/edit replay this is the
    /// exposed region's explicit origin while `text_y` stays fixed at the
    /// physical text-area top.
    pub(crate) fn row_origin_y(&self) -> f32 {
        match self.walk_origin {
            WindowWalkOrigin::Full { vscroll_px } => self.text_y - vscroll_px,
            WindowWalkOrigin::PartialReplay { start_y } => start_y,
        }
    }

    /// Physical frame-absolute bottom of the text area (`text_y + text_height`),
    /// independent of any vscroll-lifted `walk_bottom_y` or partial replay.
    pub(crate) fn physical_text_bottom_y(&self) -> f32 {
        self.text_y + self.text_height
    }

    /// Switch the walk origin to a partial scroll/edit replay without mutating
    /// the immutable physical viewport `text_y`.
    pub(crate) fn set_partial_replay_origin(&mut self, start_y: f32) {
        self.walk_origin = WindowWalkOrigin::PartialReplay { start_y };
    }

    /// Unapplied full-walk vscroll shift (`0.0` once switched to
    /// [`WindowWalkOrigin::PartialReplay`], where vscroll is already baked into
    /// `start_y`).
    pub(crate) fn vscroll_px(&self) -> f32 {
        match self.walk_origin {
            WindowWalkOrigin::Full { vscroll_px } => vscroll_px,
            WindowWalkOrigin::PartialReplay { .. } => 0.0,
        }
    }

    /// Matrix index of the mode line when a shorter face grew the body.
    ///
    /// A partial edit overwrites `display_text_row_base` with the exposed
    /// row. The mode line stays on the full-window index from `into_geometry`
    /// unless the body slot count itself grew.
    pub(crate) fn allocated_mode_line_row(self) -> usize {
        self.mode_line_display_row + self.matrix_body_rows.saturating_sub(self.display_text_rows)
    }

    /// Remaining body matrix slots available to a walk starting at
    /// `display_text_row_base`. Equals `matrix_body_rows` on a full walk and
    /// subtracts the reused prefix rows (`display_text_row_base -
    /// body_text_row_base`) on a partial scroll/edit replay so the walk cannot
    /// spill into `allocated_mode_line_row()` on fractional-height windows.
    pub(crate) fn remaining_body_rows(self) -> usize {
        let reused_prefix = self
            .display_text_row_base
            .saturating_sub(self.body_text_row_base);
        self.matrix_body_rows.saturating_sub(reused_prefix)
    }

    /// Reserve body slots when `face_line_px` is a shorter realized line box.
    ///
    /// GNU `required_matrix_height` (src/dispnew.c) divides the pixel box by
    /// the smallest font on the window. Two extra slots cover a partial row
    /// at the top and the bottom. The frame-font count stays the floor, and
    /// a face at least as tall as that font does not move the mode line.
    pub(crate) fn widen_body_for_shorter_face(&mut self, face_line_px: f32) {
        if !(face_line_px >= 1.0 && face_line_px + 1.0 <= self.char_height) {
            return;
        }
        let span = self.vscroll_px() + self.text_height;
        if span <= 0.0 {
            return;
        }
        let pixel_rows = (span / face_line_px).ceil() as usize + 2;
        self.matrix_body_rows = self.matrix_body_rows.max(pixel_rows);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BufferWindowLocalDisplayPolicy {
    line_number_mode: DisplayLineNumbersMode,
    line_number_offset: i64,
    line_number_major_tick: i32,
    line_number_current_absolute: bool,
    line_number_widen: bool,
    line_number_min_width: Option<i64>,
    prefix_values: DisplayRowPrefixValues,
}

impl BufferWindowGeometryRequest {
    pub(crate) fn new(
        params: &WindowParams,
        layout_box: &WindowLayoutBox,
        char_width: f32,
        char_height: f32,
    ) -> Self {
        let body = layout_box.body();
        let chrome = layout_box.chrome();
        let text_x = body.x;
        let text_y = body.y;
        let text_width = params
            .measurement_width
            .map_or(body.width, |width| width as f32);
        let text_height = body.height;

        // In Emacs, w->vscroll is negative when content is shifted up.
        let vscroll = (-params.vscroll).max(0) as f32;
        // GNU vscroll content-up shift applies to ordinary GUI windows only.
        // Minibuffer windows repurpose vscroll to *hide* content by shrinking the
        // visible area (e.g. vertico-posframe), and TTY frames are a char-cell
        // grid; both keep the historical shrink. Ordinary GUI windows shift the
        // content UP by `vscroll` pixels while retaining the full text height (the
        // offset is applied to the row-walk origin in `into_geometry`).
        let uses_shift = params.window_system && !params.kind.is_minibuffer();
        let text_height = if uses_shift {
            text_height
        } else {
            (text_height - vscroll).max(0.0)
        };

        Self {
            text_x,
            text_y,
            text_width,
            text_height,
            vscroll,
            kind: params.kind,
            window_system: params.window_system,
            glyph_matrix_body_height_px: body.height.round() as i64,
            glyph_matrix_vscroll_px: params.vscroll,
            glyph_matrix_row_scale: params.glyph_matrix_row_scale,
            glyph_matrix_rows: params.glyph_matrix_rows,
            smallest_opened_font_height: params.smallest_opened_font_height,
            top_chrome_rows: usize::from(chrome.tab_line_height > 0.0)
                + usize::from(chrome.header_line_height > 0.0),
            bottom_chrome_rows: usize::from(chrome.mode_line_height > 0.0),
            char_width,
            char_height,
            max_mini_window_rows: None,
            matrix_width: body.width,
            measurement_rows: params.measurement_rows,
            source_extent: params.source_extent,
            measurement_pixels: params.measurement_pixels,
        }
    }

    /// Whether this window applies the GNU vscroll content-up shift (the fix for
    /// task #64): ordinary GUI windows with an active vscroll.  Minibuffers and
    /// TTY frames keep the historical shrink-based behavior.
    fn uses_vscroll_shift(self) -> bool {
        self.window_system && !self.kind.is_minibuffer() && self.vscroll > 0.0
    }

    /// Record the `max-mini-window-height` ceiling (in display rows) so the
    /// minibuffer walk measures its full content height up to that ceiling,
    /// the way GNU `resize_mini_window` does.  No-op for non-minibuffer
    /// windows.
    pub(crate) fn with_max_mini_window_rows(mut self, max_mini_window_rows: usize) -> Self {
        if self.kind.is_minibuffer() {
            self.max_mini_window_rows = Some(max_mini_window_rows.max(1));
        }
        self
    }

    pub(crate) fn line_number_row_capacity(self) -> usize {
        // GNU maybe_produce_line_number uses the complete desired matrix,
        // including its partial/chrome reserve, even for a tiny buffer.
        // Viewport rows and source measurement budgets remain independent.
        if self.window_system {
            match self.smallest_opened_font_height {
                // Only a frame with a graphical connection divides pixels by
                // its display's smallest opened font height. Without one, GNU
                // `required_matrix_height` falls back to WINDOW_TOTAL_LINES
                // (src/dispnew.c:1758-1772); dividing by the pre-open sentinel
                // 1 would reserve one row per body pixel.
                Some(smallest_opened_font_height) => self.glyph_matrix_rows.unwrap_or_else(|| {
                    // Pure geometry fixtures have no live window allocation.
                    // Production snapshots always use the owner's allocated N.
                    neomacs_display_protocol::required_gui_glyph_matrix_rows(
                        self.glyph_matrix_body_height_px,
                        self.glyph_matrix_vscroll_px,
                        smallest_opened_font_height,
                        self.glyph_matrix_row_scale,
                    )
                }),
                None => self.base_max_rows(),
            }
        } else {
            self.base_max_rows()
        }
    }

    /// Row capacity of the physical viewport for this window, i.e. the
    /// `max_rows` a presentation walk can emit — GNU's
    /// `window_box_height / frame_line_height` basis for `window_scroll_margin`
    /// (src/window.c:6216), including a partially visible GUI bottom row.
    ///
    /// This is deliberately independent of how many rows a walk actually
    /// emitted: near end-of-buffer a window may hold fewer rows than its
    /// viewport can display, and the scroll margin must not shrink with them.
    pub(crate) fn viewport_rows(params: &WindowParams, layout_box: &WindowLayoutBox) -> usize {
        Self::new(params, layout_box, params.char_width, params.char_height).visible_max_rows()
    }

    pub(crate) fn into_geometry(
        self,
        line_number_field: LineNumberFieldLayout,
    ) -> BufferWindowGeometry {
        let font_rows = self.visible_max_rows();
        // Scroll margin and the pinned viewport row count stay on the frame
        // font (`window_box_height / frame_line_height`).
        let max_rows = font_rows;
        let width_policy = DisplayRowCharWidthPolicy::new(self.char_width);
        let line_number_pixel_width = line_number_field.extent().get();
        let display_text_row_base = self.top_chrome_rows;
        let display_text_rows =
            if self.source_extent == crate::types::WindowSourceExtent::AccessibleEnd {
                // Allocate one row initially; the typed growing grid owns rows as
                // the canonical producer emits them. Never preallocate MAX rows.
                1
            } else if let Some(height) = self.measurement_pixels {
                // `measurement_pixels` is in frame geometry units (the same
                // coordinate space as `char_height` and `visibility_bottom_y`;
                // production TTY frames have `char_height = 1.0`, so the
                // division is a no-op there). Pixel-budget queries keep
                // `max_rows = height` as a 1-unit logical ceiling, but must not
                // preallocate one matrix row per pixel (e.g. 1,581 rows per
                // backward scroll) or OOM on huge geometric pixel budgets.
                // Reserve the expected row count up to a bounded initial slab
                // and let the typed `Growing` row grid extend on demand if more
                // rows are actually emitted.
                const MAX_INITIAL_GROWING_MEASUREMENT_ROWS: usize = 4096;
                let min_row_h = self
                    .smallest_opened_font_height
                    .map(|h| (h as f32).min(self.char_height.max(1.0)))
                    .unwrap_or_else(|| self.char_height.max(1.0))
                    .max(1.0);
                let initial_cap = max_rows.max(1).min(MAX_INITIAL_GROWING_MEASUREMENT_ROWS);
                ((height.get() as f32 / min_row_h).ceil() as usize).clamp(1, initial_cap)
            } else {
                max_rows.max(1)
            };
        // GUI allocation follows the complete desired-matrix capacity. Keep
        // physical scroll/visibility rows and the nominal mode-line position
        // on the frame-font geometry; capacity is not a viewport budget.
        // A frame without a graphical connection has no pixel-division
        // capacity: its walk keeps the line-count budget, and no semantic
        // exhaustion can arise (GNU WINDOW_TOTAL_LINES branch).
        let desired_matrix_rows = (self.window_system
            && self.smallest_opened_font_height.is_some()
            && !self.kind.is_minibuffer()
            && self.source_extent == crate::types::WindowSourceExtent::Viewport
            && self.measurement_rows.is_none()
            && self.measurement_pixels.is_none())
        .then(|| self.line_number_row_capacity());
        let matrix_body_rows = desired_matrix_rows
            .map(|rows| {
                rows.saturating_sub(self.top_chrome_rows + self.bottom_chrome_rows)
                    .max(display_text_rows)
            })
            .unwrap_or(display_text_rows);
        let mode_line_display_row = display_text_row_base + display_text_rows;
        // GNU appends line-number glyphs to TEXT_AREA, then advances current_x
        // before producing buffer text.  The matrix therefore spans the whole
        // text area; only the buffer append surface subtracts the prefix width.
        let matrix_columns =
            GlyphMatrixColumnCapacity::for_text_area(width_policy, self.matrix_width);
        let content_x = self.text_x + line_number_pixel_width;

        // Content-up shift applied to the body row-walk origin. Minibuffers and
        // TTY frames keep vscroll baked into `text_height` (the shrink above), so
        // their origin is not shifted; ordinary GUI windows shift up by `vscroll`.
        let row_shift = if self.uses_vscroll_shift() {
            self.vscroll
        } else {
            0.0
        };

        // For a minibuffer measured with the GNU `move_it_to(ZV)` policy, lift
        // the visibility bottom to span `max_rows` so the walk can emit content
        // rows past the window's current physical height; `max_rows` (the
        // ceiling) still hard caps the count.  An ordinary window with an active
        // vscroll walks from the shifted origin (`text_y - vscroll`) and must be
        // allowed to emit the extra, partially-visible bottom row, so lift its
        // walk bottom to that shifted last-row edge; the render is still clipped
        // to the real text area (`text_y .. text_y + text_height`).  Otherwise the
        // physical text-area bottom is the limit.
        let physical_bottom_y = self.text_y + self.text_height;
        let walk_bottom_y = if let Some(height) = self.measurement_pixels {
            self.text_y + height.get() as f32
        } else if self.source_extent == crate::types::WindowSourceExtent::AccessibleEnd {
            f32::INFINITY
        } else if self.measurement_rows.is_some() {
            // A tall image is still one row. A pixel-height estimate cannot
            // bound a row query; the independent row budget bounds this walk.
            f32::INFINITY
        } else if self.kind.is_minibuffer() {
            physical_bottom_y.max(self.text_y + max_rows as f32 * self.char_height)
        } else if row_shift > 0.0 {
            (self.text_y - row_shift) + max_rows as f32 * self.char_height
        } else {
            physical_bottom_y
        };

        BufferWindowGeometry {
            text_x: self.text_x,
            text_y: self.text_y,
            text_width: self.text_width,
            text_height: self.text_height,
            walk_origin: WindowWalkOrigin::Full {
                vscroll_px: row_shift,
            },
            char_width: self.char_width,
            char_height: self.char_height,
            max_rows,
            matrix_body_rows,
            desired_matrix_rows,
            display_text_row_base,
            body_text_row_base: display_text_row_base,
            display_text_rows,
            bottom_chrome_rows: self.bottom_chrome_rows,
            mode_line_display_row,
            matrix_columns,
            line_number_pixel_width,
            content_x,
            walk_bottom_y,
        }
    }

    fn base_max_rows(self) -> usize {
        (self.text_height / self.char_height).floor() as usize
    }

    fn visible_max_rows(self) -> usize {
        if self.measurement_pixels.is_none()
            && self.source_extent == crate::types::WindowSourceExtent::AccessibleEnd
        {
            return usize::MAX;
        }
        if let Some(height) = self.measurement_pixels {
            // A canonical row occupies at least one pixel.
            return height.get();
        }
        if let Some(count) = self.measurement_rows {
            return count.get();
        }
        // GNU `resize_mini_window` measures the mini-window's full content
        // height with an unclamped `move_it_to(ZV)` and clips it only to the
        // `max-mini-window-height` ceiling.  Mirror that: when the ceiling is
        // known, let the walk emit up to that many rows (not just the rows that
        // physically fit the current, often one-row, window).  vscroll != 0
        // means content is intentionally hidden (e.g. vertico-posframe), so
        // fall back to the physical row count there.
        if self.kind.is_minibuffer()
            && self.vscroll == 0.0
            && self.text_height > 0.0
            && let Some(ceiling) = self.max_mini_window_rows
        {
            return ceiling.max(1);
        }

        // Ordinary GUI windows include the partially visible bottom row,
        // even at zero vscroll. Rounding down there leaves a blank strip that
        // flashes as a pixel gesture crosses a whole-row boundary.
        if self.window_system && !self.kind.is_minibuffer() && self.text_height > 0.0 {
            return ((self.vscroll + self.text_height) / self.char_height).ceil() as usize;
        }

        let max_rows = self.base_max_rows();
        // The minibuffer must always render at least 1 row.  Its pixel
        // height may be fractionally smaller than char_height (e.g. 24px vs
        // 24.15 with line-spacing) causing floor() to yield 0.  Exception:
        // when vscroll is active, don't force 1 row -- vscroll is used (e.g.
        // by vertico-posframe) to intentionally hide content.
        if self.kind.is_minibuffer()
            && max_rows == 0
            && self.text_height > 0.0
            && self.vscroll == 0.0
        {
            1
        } else {
            max_rows
        }
    }

    pub(crate) fn into_window_plan<B: LayoutBufferView>(
        self,
        local_display_policy: &BufferWindowLocalDisplayPolicy,
        buffer_access: &RustBufferAccess<'_, B>,
        window_start: i64,
        point_charpos: i64,
        line_number_cell_width_px: f32,
    ) -> BufferWindowGeometryPlan {
        let row_capacity = self.line_number_row_capacity();
        let line_number_columns = local_display_policy.line_number_columns(
            buffer_access,
            row_capacity,
            window_start,
            point_charpos,
            (self.text_width / self.char_width.max(1.0))
                .floor()
                .max(0.0) as i64,
        );
        let line_number_field = LineNumberFieldLayout::with_row_capacity(
            line_number_columns,
            line_number_cell_width_px,
            row_capacity,
        );
        let geometry = self.into_geometry(line_number_field);
        BufferWindowGeometryPlan {
            geometry,
            line_number_field,
        }
    }
}

impl BufferWindowLocalDisplayPolicy {
    /// Build buffer-local display policy under the window snapshot's semantic
    /// gates.
    ///
    /// The displayed buffer owns offsets, faces, and prefix variables, but the
    /// typed window snapshot is the sole authority for whether line numbers
    /// are allowed at all.  In particular, GNU forbids them in minibuffers even
    /// when an echo-area buffer has `display-line-numbers` enabled.
    pub(crate) fn from_window(buffer: &impl LayoutBufferView, params: &WindowParams) -> Self {
        Self {
            line_number_mode: params.display_line_numbers,
            line_number_offset: buffer_local_int(buffer, LayoutVar::DisplayLineNumbersOffset, 0),
            line_number_major_tick: buffer_local_int(
                buffer,
                LayoutVar::DisplayLineNumbersMajorTick,
                0,
            ) as i32,
            line_number_current_absolute: buffer_local_bool(
                buffer,
                LayoutVar::DisplayLineNumbersCurrentAbsolute,
            ),
            line_number_widen: buffer_local_bool(buffer, LayoutVar::DisplayLineNumbersWiden),
            line_number_min_width: buffer_local_value(buffer, LayoutVar::DisplayLineNumbersWidth)
                .and_then(|value| value.as_fixnum())
                .filter(|width| *width >= 0),
            prefix_values: DisplayRowPrefixValues::default_values(
                buffer_local_value(buffer, LayoutVar::LinePrefix),
                buffer_local_value(buffer, LayoutVar::WrapPrefix),
            ),
        }
    }

    pub(crate) fn line_number_columns<B: LayoutBufferView>(
        self,
        access: &RustBufferAccess<'_, B>,
        max_rows: usize,
        window_start: i64,
        point_charpos: i64,
        canonical_columns: i64,
    ) -> i32 {
        if !self.line_numbers_enabled() {
            return 0;
        }
        // GNU maybe_produce_line_number bounds the number by the viewport's
        // matrix rows, even when the buffer ends before that bound. Logical
        // indices here are zero-based, matching its this_line and pt_lnum.
        let rows = i64::try_from(max_rows.max(1)).unwrap_or(i64::MAX);
        let relative = matches!(
            self.line_number_mode,
            DisplayLineNumbersMode::Relative | DisplayLineNumbersMode::Visual
        );
        let max_number = if relative && !self.line_number_current_absolute {
            rows.saturating_sub(2)
        } else {
            let position = if self.line_number_mode == DisplayLineNumbersMode::Visual {
                point_charpos
            } else {
                window_start
            };
            let index = access.count_lines(
                self.line_number_count_begin(access),
                access.charpos_to_bytepos(position),
            );
            index.saturating_add(rows).saturating_sub(1)
        };
        let digits = max_number.max(1).to_string().len() as i64;
        let minimum = self
            .line_number_min_width
            .map(|width| width.clamp(1, canonical_columns.saturating_sub(7).max(1)))
            .unwrap_or(0);
        i32::try_from(digits.max(minimum))
            .unwrap_or(i32::MAX)
            .saturating_add(2)
    }

    fn line_number_count_begin<B: LayoutBufferView>(self, access: &RustBufferAccess<'_, B>) -> i64 {
        if self.line_number_widen
            || (self.line_number_mode == DisplayLineNumbersMode::Absolute
                && self.line_number_offset != 0)
        {
            0
        } else {
            access.begv()
        }
    }

    pub(crate) fn initial_line_numbers<B: LayoutBufferView>(
        self,
        access: &RustBufferAccess<'_, B>,
        window_start: i64,
        point_charpos: i64,
    ) -> LineNumberRenderState {
        let window_start_byte = access.charpos_to_bytepos(window_start);
        let begin_byte = self.line_number_count_begin(access);
        let current_line = if self.line_numbers_enabled() {
            access.count_lines(begin_byte, window_start_byte) + 1
        } else {
            1
        };
        // `point_line` is needed for TWO things: relative line numbers
        // (`current_line - point_line`) AND the `line-number-current-line` face on
        // the current line (`is_current_line` == `current_line == point_line`).
        // GNU highlights the current line number in EVERY mode (xdisp.c
        // maybe_produce_line_number uses `lnum_face_id` when the row holds point),
        // so compute point_line whenever line numbers are on — not only in
        // relative/visual mode (>= 2). Gating it on `>= 2` left point_line at 0 in
        // absolute mode, so `is_current_line` was never true and the current line's
        // number rendered in the plain `line-number` face instead of
        // `line-number-current-line`.
        let point_line = if self.line_numbers_enabled() {
            let pt_byte = access.charpos_to_bytepos(point_charpos);
            access.count_lines(begin_byte, pt_byte) + 1
        } else {
            0
        };
        LineNumberRenderState::new(self.line_numbers_enabled(), current_line, point_line)
    }

    pub(crate) fn row_prelude_context(
        self,
        line_number_field: LineNumberFieldLayout,
        fallback_metrics: crate::display_row::metrics::DisplayRowFallbackMetrics,
    ) -> BufferSourceRowPreludeRequestContext {
        BufferSourceRowPreludeRequestContext::new(
            self.line_number_mode,
            self.line_number_current_absolute,
            self.line_number_offset,
            self.line_number_major_tick,
            line_number_field,
            self.prefix_values,
            fallback_metrics,
        )
    }

    pub(crate) fn has_prefix(self) -> bool {
        self.prefix_values.has_default_prefix()
    }

    pub(crate) fn has_line_default_prefix(self) -> bool {
        self.prefix_values.has_line_default_prefix()
    }

    fn line_numbers_enabled(self) -> bool {
        self.line_number_mode.enabled()
    }

    #[cfg(test)]
    pub(crate) fn from_parts(
        line_number_mode: DisplayLineNumbersMode,
        line_number_widen: bool,
        line_number_min_width: i32,
        prefix_values: DisplayRowPrefixValues,
    ) -> Self {
        Self {
            line_number_mode,
            line_number_offset: 0,
            line_number_major_tick: 0,
            line_number_current_absolute: false,
            line_number_widen,
            line_number_min_width: (line_number_min_width >= 0)
                .then_some(i64::from(line_number_min_width)),
            prefix_values,
        }
    }
}

#[cfg(test)]
#[path = "window_geometry/tests/window_geometry_test.rs"]
mod tests;
