use crate::display_row::builder::{
    DisplayGeometryBackend, DisplayGlyphMeasurer, DisplayRowLayout, FixedTerminalCellAdvances,
};
use crate::display_row::metrics::{DisplayRowFallbackMetrics, DisplayRowMeasuredFaceMetrics};
use crate::display_row::width::DisplayRowCharWidthPolicy;
use crate::display_text_run_measurement::{
    ComplexTextRunAdvancePolicy, ComplexTextRunAdvanceResolver, DisplayTextRunAdvance,
    DisplayTextRunAdvancePolicy, DisplayTextRunMeasurement, DisplayTextRunMeasurementGeometry,
    DisplayTextRunMeasurementPlan,
};
use crate::font::frame_fonts::FrameFonts;
use crate::font::metrics::{FontMetrics, FontMetricsService};
use crate::glyph_advance::GlyphAdvanceQuantization;
use crate::neovm_bridge::ResolvedFace;
use crate::unicode::EmacsTextSlice;
use neomacs_display_protocol::DeviceScale;
use neomacs_display_protocol::TerminalColor;
use neomacs_display_protocol::face::{
    BoxBorderStyle, BoxLineWidth, BoxType, Face, FaceAttributes, UnderlinePosition, UnderlineStyle,
};
use neomacs_display_protocol::types::Color;
use neomacs_display_protocol::types::FaceId;

#[cfg(test)]
thread_local! {
    pub(crate) static GLYPH_MEASURE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn underline_style_from_code(code: u8) -> UnderlineStyle {
    UnderlineStyle::from_gnu_code(code).unwrap_or_default()
}

/// Shared render-facing face state for display rows.
#[derive(Debug, Clone)]
pub(crate) struct DisplayRowFace {
    pub(crate) face_id: FaceId,
    pub(crate) tty_space_identity: neomacs_display_protocol::face::TtySpaceIdentity,
    pub(crate) foreground: Color,
    pub(crate) background: Color,
    /// The realized terminal colours, carried beside the pixels the GUI paints:
    /// GNU's `face->foreground`/`face->background` on a tty frame
    /// (`map_tty_color`, src/xfaces.c:6620-6694).
    pub(crate) terminal_foreground: Option<TerminalColor>,
    pub(crate) terminal_background: Option<TerminalColor>,
    pub(crate) extend: bool,
    pub(crate) use_default_foreground: bool,
    pub(crate) use_default_background: bool,
    pub(crate) font_family: neomacs_display_protocol::face::FaceString,
    pub(crate) font_foundry: Option<neomacs_display_protocol::face::FaceString>,
    pub(crate) font_fontset: Option<neomacs_display_protocol::face::FaceString>,
    pub(crate) preferred_charset: Option<neovm_core::emacs_core::SymId>,
    pub(crate) font_file_path: Option<neomacs_display_protocol::face::FaceString>,
    pub(crate) font_weight: u16,
    pub(crate) font_slant: neovm_core::face::FontSlant,
    pub(crate) font_width: neovm_core::face::FontWidth,
    pub(crate) font_size: f32,
    pub(crate) underline_style: u8,
    pub(crate) underline_color: Option<Color>,
    /// The realized terminal underline colour, carried beside the pixel the
    /// GUI paints: GNU's `face->underline_color` on a tty frame
    /// (`map_tty_color`, src/xfaces.c:6748, :6777).
    pub(crate) terminal_underline_color: Option<TerminalColor>,
    pub(crate) strike_through: bool,
    pub(crate) strike_through_color: Option<Color>,
    pub(crate) overline: bool,
    pub(crate) overline_color: Option<Color>,
    pub(crate) box_type: BoxType,
    pub(crate) box_color: Option<Color>,
    pub(crate) box_line_width: BoxLineWidth,
    pub(crate) box_corner_radius: i32,
    pub(crate) box_border_style: BoxBorderStyle,
    pub(crate) box_border_speed: f32,
    pub(crate) box_color2: Option<Color>,
    pub(crate) terminal_inverse_video: bool,
    pub(crate) metrics: DisplayRowFaceMetrics,
    pub(crate) underline_position: UnderlinePosition,
    pub(crate) underline_thickness: i32,
    pub(crate) lisp_name: Option<neomacs_display_protocol::face::FaceString>,
    /// Realized `:stipple` bitmap tiled behind the face's glyphs, if any.
    pub(crate) stipple: Option<std::sync::Arc<neomacs_display_protocol::StipplePattern>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct DisplayRowFaceMetrics {
    char_width_px: f32,
    ascent_px: f32,
    /// Exact non-negative descent in logical pixels. Keeping `descent_px` in
    /// `f32` alongside `ascent_px` prevents fractional ascents (such as
    /// `font_size * 0.8` or fractional font metrics) from double-counting
    /// `frac(ascent_px)` when `ceil(row_height - ascent_px)` is added back to
    /// `ascent_px` (`ascent + ceil(H - ascent) = H + frac(ascent) -> ceil = H + 1`),
    /// which otherwise inflated chrome rows by +1px per distinct face and forced
    /// a second `mode-line-format` / `header-line-format` / `tab-line-format`
    /// evaluation per redisplay.
    descent_px: f32,
}

impl DisplayRowFaceMetrics {
    pub(crate) fn new(char_width_px: f32, ascent_px: f32, descent_px: f32) -> Self {
        Self {
            char_width_px,
            ascent_px,
            descent_px: descent_px.max(0.0),
        }
    }

    pub(crate) fn from_resolved(face: &ResolvedFace) -> Self {
        let descent_px = if face.font_line_height > 0.0 && face.font_ascent > 0.0 {
            (face.font_line_height - face.font_ascent).max(0.0)
        } else {
            0.0
        };
        Self::new(face.measured_char_width_px(), face.font_ascent, descent_px)
    }

    pub(crate) fn from_font_metrics(metrics: FontMetrics) -> Self {
        Self::new(metrics.char_width, metrics.ascent, metrics.descent.max(0.0))
    }

    pub(crate) fn ascent_px(self) -> f32 {
        self.ascent_px
    }

    /// Integer descent for protocol `Face::font_descent`, paired with
    /// `font_ascent = ascent_px.max(0.0).floor() as i32` so
    /// `font_ascent + font_descent == (ascent_px + descent_px).ceil()`.
    pub(crate) fn descent_px(self) -> i32 {
        if self.descent_px <= 0.0 {
            return 0;
        }
        let ascent = self.ascent_px.max(0.0);
        let total = (ascent + self.descent_px).ceil();
        (total - ascent.floor()).max(0.0) as i32
    }

    pub(crate) fn descent_px_f32(self) -> f32 {
        self.descent_px
    }

    pub(crate) fn set_char_width_px(&mut self, char_width_px: f32) {
        self.char_width_px = char_width_px;
    }

    pub(crate) fn set_ascent_px(&mut self, ascent_px: f32) {
        self.ascent_px = ascent_px;
    }

    pub(crate) fn set_descent_px(&mut self, descent_px: f32) {
        self.descent_px = descent_px.max(0.0);
    }

    pub(crate) fn line_height_px(self) -> f32 {
        (self.ascent_px + self.descent_px).max(1.0)
    }

    pub(crate) fn has_char_width(self, fallback_char_width: f32) -> bool {
        DisplayRowCharWidthPolicy::new(fallback_char_width).has_width(self.char_width_px)
    }

    pub(crate) fn char_width_px(self, fallback_char_width: f32) -> f32 {
        DisplayRowCharWidthPolicy::new(fallback_char_width).width(self.char_width_px)
    }

    pub(crate) fn char_width_for_mode(
        self,
        fallback_char_width: f32,
        mode: DisplayRowMeasurementMode,
    ) -> f32 {
        DisplayRowMeasurementPolicy::for_mode(mode)
            .face_char_width(self.char_width_px, fallback_char_width)
    }

    pub(crate) fn char_width_or_measured_px(
        self,
        fallback_char_width: f32,
        measured_width: Option<f32>,
    ) -> f32 {
        DisplayRowCharWidthPolicy::new(fallback_char_width)
            .width_or_measured(self.char_width_px, measured_width)
    }

    pub(crate) fn normalize_char_width(&mut self, fallback_char_width: f32) {
        // Realization records font facts. A narrower valid font must survive
        // capture; the consumer's measurement policy decides whether to use
        // its concrete pixels or the logical frame grid.
        if !self.has_char_width(fallback_char_width) {
            self.set_char_width_px(DisplayRowCharWidthPolicy::new(fallback_char_width).fallback());
        }
    }

    pub(crate) fn include_in_layout(self, layout: &mut DisplayRowLayout) {
        let glyph_ascent = self.ascent_px().max(0.0);
        let glyph_height = self.line_height_px();
        let glyph_descent = (glyph_height - glyph_ascent).max(0.0);
        let row_descent = (layout.height_px - layout.ascent_px).max(0.0);
        layout.ascent_px = layout
            .ascent_px
            .max(glyph_ascent)
            .min(glyph_height.max(layout.height_px));
        layout.height_px = (layout.ascent_px + row_descent.max(glyph_descent)).max(glyph_height);
    }
}

impl DisplayRowFace {
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn is_italic(&self) -> bool {
        self.font_slant.is_italic()
    }

    pub(crate) fn font_selection(&self) -> crate::font::metrics::RealizedFaceFontSelection<'_> {
        crate::font::metrics::RealizedFaceFontSelection::new(
            &self.font_family,
            self.font_weight,
            self.font_slant.is_italic(),
            self.font_size.max(1.0),
        )
        .with_foundry(self.font_foundry.as_deref())
        .with_fontset_name(self.font_fontset.as_deref())
        .with_preferred_charset(self.preferred_charset)
        .with_slant(self.font_slant)
        .with_width(self.font_width)
    }

    pub(crate) fn from_resolved(face_id: FaceId, face: &ResolvedFace) -> Self {
        let box_type = BoxType::from_gnu_code(face.box_type).unwrap_or_default();
        let font_family = if face.font_family.is_empty() {
            neomacs_display_protocol::face::default_font_family()
        } else {
            std::sync::Arc::clone(&face.font_family)
        };
        Self {
            face_id,
            tty_space_identity: face.tty_space_identity,
            foreground: Color::from_pixel(face.fg),
            background: Color::from_pixel(face.bg),
            terminal_foreground: face.terminal_fg,
            terminal_background: face.terminal_bg,
            terminal_underline_color: face.terminal_underline_color,
            extend: face.extend,
            use_default_foreground: face.use_default_foreground,
            use_default_background: face.use_default_background,
            font_family,
            font_foundry: face.font_foundry.clone(),
            font_fontset: face.font_fontset.clone(),
            preferred_charset: face.preferred_charset,
            font_file_path: None,
            font_weight: face.font_weight,
            font_slant: face.font_slant,
            font_width: face.font_width,
            font_size: face.font_size,
            underline_style: face.underline_style,
            underline_color: (face.underline_style > 0)
                .then(|| Color::from_pixel(face.underline_color)),
            strike_through: face.strike_through,
            strike_through_color: face
                .strike_through
                .then(|| Color::from_pixel(face.strike_through_color)),
            overline: face.overline,
            overline_color: face
                .overline
                .then(|| Color::from_pixel(face.overline_color)),
            box_type,
            // `ResolvedFace` has already resolved GNU's unspecified box
            // color to the face foreground.  Pixel zero is therefore an
            // explicit black color, not an absence sentinel.
            box_color: (box_type != BoxType::None).then(|| Color::from_pixel(face.box_color)),
            box_line_width: face.box_line_width,
            box_corner_radius: 0,
            box_border_style: BoxBorderStyle::Solid,
            box_border_speed: 1.0,
            box_color2: None,
            terminal_inverse_video: face.terminal_inverse_video,
            lisp_name: face.lisp_name.clone(),
            metrics: DisplayRowFaceMetrics::from_resolved(face),
            underline_position: match face.underline_position {
                neovm_core::face::UnderlinePosition::FontMetric => UnderlinePosition::FontMetric {
                    offset_from_baseline: 1,
                },
                neovm_core::face::UnderlinePosition::DescentLine { pixels_above } => {
                    UnderlinePosition::DescentLine { pixels_above }
                }
            },
            underline_thickness: 1,
            stipple: face.stipple.clone(),
        }
    }

    pub(crate) fn has_char_width(&self, fallback_char_width: f32) -> bool {
        self.metrics.has_char_width(fallback_char_width)
    }

    pub(crate) fn char_width_px(&self, fallback_char_width: f32) -> f32 {
        self.metrics.char_width_px(fallback_char_width)
    }

    pub(crate) fn char_width_or_measured_px(
        &self,
        fallback_char_width: f32,
        measured_width: Option<f32>,
    ) -> f32 {
        self.metrics
            .char_width_or_measured_px(fallback_char_width, measured_width)
    }

    pub(crate) fn normalize_char_width(&mut self, fallback_char_width: f32) {
        self.metrics.normalize_char_width(fallback_char_width);
    }

    pub(crate) fn render_face(&self) -> Face {
        let underline_style = underline_style_from_code(self.underline_style);
        let mut attrs = FaceAttributes::empty();
        if self.font_weight >= 700 {
            attrs |= FaceAttributes::BOLD;
        }
        if self.font_slant.is_italic() {
            attrs |= FaceAttributes::ITALIC;
        }
        if underline_style != UnderlineStyle::None {
            attrs |= FaceAttributes::UNDERLINE;
        }
        if self.strike_through {
            attrs |= FaceAttributes::STRIKE_THROUGH;
        }
        if self.overline {
            attrs |= FaceAttributes::OVERLINE;
        }
        if !matches!(self.box_type, BoxType::None) {
            attrs |= FaceAttributes::BOX;
        }
        if self.terminal_inverse_video {
            attrs |= FaceAttributes::INVERSE;
        }
        Face {
            id: self.face_id,
            tty_space_identity: self.tty_space_identity,
            foreground: self.foreground,
            background: self.background,
            terminal_foreground: self.terminal_foreground,
            terminal_background: self.terminal_background,
            use_default_foreground: self.use_default_foreground,
            use_default_background: self.use_default_background,
            underline_color: self.underline_color,
            terminal_underline_color: self.terminal_underline_color,
            overline_color: self.overline_color,
            strike_through_color: self.strike_through_color,
            box_color: self.box_color,
            font_family: self.font_family.clone(),
            font_size: self.font_size,
            font_weight: self.font_weight,
            attributes: attrs,
            underline_style,
            box_type: self.box_type,
            box_line_width: self.box_line_width,
            box_corner_radius: self.box_corner_radius,
            box_border_style: self.box_border_style,
            box_border_speed: self.box_border_speed,
            box_color2: self.box_color2,
            font_file_path: self.font_file_path.clone(),
            font_ascent: self.metrics.ascent_px() as i32,
            font_descent: self.metrics.descent_px(),
            underline_position: match self.underline_position {
                UnderlinePosition::FontMetric {
                    offset_from_baseline,
                } => offset_from_baseline.max(1),
                UnderlinePosition::DescentLine { .. } => 1,
            },
            underline_thickness: self.underline_thickness.max(1),
            background_gradient: None,
            default_resolved_font_id: None,
            lisp_name: self.lisp_name.clone().or_else(|| {
                neomacs_display_protocol::face::BasicFaceId::from_gnu_code(self.face_id.get())
                    .map(|basic| basic.name_shared())
            }),
            stipple: self.stipple.clone(),
            underline_placement: self.underline_position,
            font_foundry: self.font_foundry.clone(),
            font_fontset: self.font_fontset.clone(),
            font_slant: Some(self.font_slant.gnu_numeric()),
            font_width: Some(self.font_width.gnu_numeric()),
            preferred_charset: self
                .preferred_charset
                .map(|sym| std::sync::Arc::from(neovm_core::emacs_core::intern::resolve_sym(sym))),
        }
    }
}

pub(crate) fn resolved_display_row_face(
    face_id: FaceId,
    face: &ResolvedFace,
    metrics: Option<FontMetrics>,
) -> DisplayRowFace {
    let mut render_face = DisplayRowFace::from_resolved(face_id, face);
    if let Some(metrics) = metrics {
        render_face.metrics = DisplayRowFaceMetrics::from_font_metrics(metrics);
    }
    render_face
}

/// Content-addressed dynamic face id for a resolved face.
///
/// The realization identity is computed by the SAME pipeline that later
/// builds the published face (`resolved_display_row_face(..).render_face()`
/// canonicalized by `face_realization_identity`), so the id key can never
/// drift from the published content — publish() debug-asserts exactly that.
/// Metrics are enrichment: the identity projection strips every
/// metrics-derived field, so keying with `None` here matches the
/// metrics-filled face published after font realization.
pub(crate) fn stable_face_id_for_resolved(
    face_ids: &mut crate::frame_face_arena::FrameFaceAttempt,
    face: &ResolvedFace,
) -> FaceId {
    face_ids.face_id_for_resolved(face, || {
        // The placeholder id must not collide with a basic face id:
        // render_face's lisp_name fallback names the face after its basic
        // id, and a basic name injected here would differ from the published
        // face (which carries the real dynamic id and therefore no
        // basic-name fallback).
        crate::frame_face_arena::face_realization_identity(
            &resolved_display_row_face(FaceId::new(u32::MAX), face, None).render_face(),
        )
    })
}

/// Per-edge vertical row expansion from a positive GNU `:box :line-width`,
/// matching GNU `IT_APPLY_FACE_BOX` (`src/xdisp.c:33565-33575`): positive
/// widths add `thick` to both ascent and descent (`+2 * thick` total height),
/// while negative widths paint inside the glyph box (`0.0` expansion).
fn positive_box_edge_px_for_parts(
    box_type: BoxType,
    box_line_width: neomacs_display_protocol::face::BoxLineWidth,
    device_scale: DeviceScale,
) -> f32 {
    if box_type != BoxType::None {
        box_line_width
            .logical_geometry(device_scale)
            .row_expansion_per_edge()
            .get()
    } else {
        0.0
    }
}

fn positive_box_edge_px(face: &DisplayRowFace, device_scale: DeviceScale) -> f32 {
    positive_box_edge_px_for_parts(face.box_type, face.box_line_width, device_scale)
}

/// Extra vertical ascent in logical pixels from GNU `overline-margin` when
/// `face->overline_p` is set (`src/xdisp.c:33715-33716, 34271-34272, 34315-34316`).
/// Uses the same `device_scale` division as [`positive_box_edge_px_for_parts`].
fn positive_overline_margin_px(
    overline: bool,
    overline_margin: crate::types::OverlineMargin,
    device_scale: DeviceScale,
) -> f32 {
    if overline {
        overline_margin.logical_px(device_scale)
    } else {
        0.0
    }
}

fn resolve_ascii_vertical_metrics(
    resolved_vertical: crate::font::metrics::CachedAsciiVerticalMetrics,
    mode: DisplayRowMeasurementMode,
    box_edge: f32,
    overline_margin: f32,
) -> Option<Option<crate::display_row::builder::DisplayRowVerticalMetrics>> {
    if !mode.uses_concrete_font_geometry() {
        return Some(None);
    }
    match resolved_vertical {
        crate::font::metrics::CachedAsciiVerticalMetrics::Unresolved => None,
        crate::font::metrics::CachedAsciiVerticalMetrics::Resolved(opt) => {
            Some(opt.and_then(|metrics| {
                (metrics.line_height > 0.0).then(|| {
                    crate::display_row::builder::DisplayRowVerticalMetrics::new(
                        metrics.line_height + 2.0 * box_edge + overline_margin,
                        metrics.ascent + box_edge + overline_margin,
                    )
                })
            }))
        }
    }
}

pub(crate) struct DisplayRowFaceRealizer<'a> {
    font_metrics: FrameFonts<'a>,
    device_scale: DeviceScale,
}

impl<'a> DisplayRowFaceRealizer<'a> {
    pub(crate) fn new(font_metrics: FrameFonts<'a>) -> Self {
        let device_scale = font_metrics
            .as_ref()
            .map(FontMetricsService::device_scale)
            .unwrap_or(DeviceScale::ONE);
        Self {
            font_metrics,
            device_scale,
        }
    }

    #[cfg(test)]
    pub(crate) fn new_with_device_scale(
        font_metrics: FrameFonts<'a>,
        device_scale: DeviceScale,
    ) -> Self {
        Self {
            font_metrics,
            device_scale,
        }
    }

    pub(crate) fn font_metrics_service(&mut self) -> Option<&mut FontMetricsService> {
        self.font_metrics.as_mut()
    }

    pub(crate) fn has_font_metrics(&self) -> bool {
        self.font_metrics.is_some()
    }

    pub(crate) fn realize_face(
        &mut self,
        face_id: FaceId,
        face: &ResolvedFace,
        char_w: f32,
        ascent: f32,
        row_height: f32,
    ) -> DisplayRowFace {
        let mut face = DisplayRowFace::from_resolved(face_id, face);
        self.ensure_face_metrics(&mut face, char_w, ascent, row_height);
        face
    }

    pub(crate) fn row_metrics_for_face(
        &mut self,
        face: &ResolvedFace,
        fallback: DisplayRowFallbackMetrics,
        overline_margin: crate::types::OverlineMargin,
        mode: DisplayRowMeasurementMode,
    ) -> DisplayRowFallbackMetrics {
        // A terminal frame's rows are its character cells: GUI font metrics,
        // boxes and overlines never make a terminal row taller.
        if mode == DisplayRowMeasurementMode::LogicalCells {
            return fallback;
        }
        // GNU's early redisplay path falls back to the frame font until the
        // chrome face has a realized font.  A zero/invalid size is that same
        // unresolved state, not a request for a one-pixel font.
        if !face.font_size.is_finite() || face.font_size <= 0.0 {
            return fallback;
        }
        let face = self.realize_face(
            FaceId::new(0),
            face,
            fallback.char_width(),
            fallback.ascent(),
            fallback.row_height(),
        );
        let line_height = face.metrics.line_height_px().ceil();
        let box_edge = positive_box_edge_px(&face, self.device_scale);
        let overline_margin =
            positive_overline_margin_px(face.overline, overline_margin, self.device_scale);
        let row_height = (line_height + 2.0 * box_edge + overline_margin).max(1.0);
        DisplayRowFallbackMetrics::from_default_face_extents(
            face.metrics.char_width_px(fallback.char_width()),
            row_height,
            (face.metrics.ascent_px() + box_edge + overline_margin).min(row_height),
        )
    }

    #[cfg(test)]
    pub(crate) fn row_height_for_face(
        &mut self,
        face: &ResolvedFace,
        char_w: f32,
        fallback_ascent: f32,
        fallback_row_height: f32,
        overline_margin: crate::types::OverlineMargin,
    ) -> f32 {
        self.row_metrics_for_face(
            face,
            DisplayRowFallbackMetrics::from_default_face_extents(
                char_w,
                fallback_row_height,
                fallback_ascent,
            ),
            overline_margin,
            DisplayRowMeasurementMode::ConcreteFont,
        )
        .row_height()
    }

    pub(crate) fn char_width(&mut self, face: &DisplayRowFace, fallback_char_width: f32) -> f32 {
        let metrics = self.measured_font_metrics_for_face(face);
        face.char_width_or_measured_px(
            fallback_char_width,
            metrics.map(|metrics| metrics.char_width),
        )
    }

    fn measured_font_metrics_for_face(&mut self, face: &DisplayRowFace) -> Option<FontMetrics> {
        self.font_metrics
            .as_mut()
            .map(|svc| svc.font_metrics_for_selection(face.font_selection()))
    }

    pub(crate) fn font_metrics_service_mut(&mut self) -> Option<&mut FontMetricsService> {
        self.font_metrics.as_mut()
    }

    pub(crate) fn font_metrics_mut(&mut self) -> FrameFonts<'_> {
        self.font_metrics.reborrow()
    }

    fn ensure_face_metrics(
        &mut self,
        face: &mut DisplayRowFace,
        fallback_char_width: f32,
        fallback_ascent: f32,
        row_height: f32,
    ) {
        let needs_metrics = !face.has_char_width(fallback_char_width)
            || face.metrics.ascent_px() <= 0.0
            || face.metrics.descent_px_f32() <= 0.0;

        if needs_metrics && let Some(metrics) = self.measured_font_metrics_for_face(face) {
            if !face.has_char_width(fallback_char_width) {
                face.metrics.set_char_width_px(metrics.char_width);
            }
            if face.metrics.ascent_px() <= 0.0 && metrics.ascent > 0.0 {
                face.metrics.set_ascent_px(metrics.ascent);
            }
            if face.metrics.descent_px_f32() <= 0.0 && metrics.descent > 0.0 {
                face.metrics.set_descent_px(metrics.descent.max(0.0));
            }
        }

        face.normalize_char_width(fallback_char_width);
        if face.metrics.ascent_px() <= 0.0 {
            face.metrics.set_ascent_px(fallback_ascent.max(1.0));
        }
        if face.metrics.descent_px_f32() <= 0.0 && row_height > face.metrics.ascent_px() {
            face.metrics
                .set_descent_px((row_height - face.metrics.ascent_px()).max(0.0));
        }
    }
}

/// Selects the source of truth for display geometry.
///
/// Paint and face-run boundaries never participate in this choice.  GUI rows
/// use the concrete font selected for each character, matching GNU redisplay;
/// logical-cell rows retain column-based lower bounds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DisplayRowMeasurementMode {
    ConcreteFont,
    LogicalCells,
}

impl DisplayRowMeasurementMode {
    /// A window-system frame measures with concrete fonts; a terminal frame
    /// in character cells (`src/frame.c:1184-1185`, `realize_tty_face`),
    /// whatever else the process can display.
    pub(crate) fn of_frame(frame: &neovm_core::window::Frame) -> Self {
        Self::from_frame_window_system(frame.effective_window_system().is_some())
    }

    pub(crate) fn from_frame_window_system(window_system: bool) -> Self {
        if window_system {
            Self::ConcreteFont
        } else {
            Self::LogicalCells
        }
    }

    pub(crate) fn uses_concrete_font_geometry(self) -> bool {
        matches!(self, Self::ConcreteFont)
    }

    pub(crate) fn resolve_ascii_byte_advance_px(
        self,
        measured: f32,
        fallback_adv: f32,
        face_char_w: f32,
    ) -> f32 {
        let measured = Some(measured);
        let minimum = self.minimum_glyph_advance_px(measured, face_char_w);
        self.quantization().resolve(measured, fallback_adv, minimum)
    }

    fn minimum_glyph_advance_px(self, measured: Option<f32>, logical_advance_px: f32) -> f32 {
        match self {
            // GNU GUI redisplay takes an ordinary character's width from the
            // concrete font's per-character metric.  Logical columns are only
            // the fallback when no font measurement exists.
            Self::ConcreteFont if measured.is_some() => 1.0,
            Self::ConcreteFont | Self::LogicalCells => logical_advance_px,
        }
    }

    fn quantization(self) -> GlyphAdvanceQuantization {
        match self {
            Self::ConcreteFont => GlyphAdvanceQuantization::PreserveLogicalPixels,
            Self::LogicalCells => GlyphAdvanceQuantization::SnapToIntegerPixels,
        }
    }
}

/// Outcome of measuring a printable-ASCII buffer segment directly for
/// [`neovm_core::window::SnapshotContentKind::GUI_ROW_GEOMETRY_ONLY`] without
/// allocating `DisplayRowGlyphSlot`s, `Glyph`s, or `TextOutputSpan`s.
pub(crate) enum GuiAsciiSegmentMeasure {
    Fit {
        end_pos: crate::display_row::builder::DisplayRowPosition,
        metrics: Option<crate::display_row::builder::DisplayRowVerticalMetrics>,
    },
    Overflow,
    Fallback,
}

fn realized_selection_for_resolved_face<'face>(
    service: Option<&crate::font::metrics::FontMetricsService>,
    face_id: FaceId,
    face: &'face ResolvedFace,
    default_family: &'face str,
) -> crate::font::metrics::RealizedFaceFontSelection<'face> {
    let (frame, face_epoch) = service
        .map(crate::font::metrics::FontMetricsService::realized_fontset_context)
        .unwrap_or((0, 0));
    let font_family: &'face str = if face.font_family.is_empty() {
        default_family
    } else {
        face.font_family.as_ref()
    };
    crate::font::metrics::RealizedFaceFontSelection::new(
        font_family,
        face.font_weight,
        face.font_slant.is_italic(),
        face.font_size.max(1.0),
    )
    .with_foundry(face.font_foundry.as_deref())
    .with_fontset_name(face.font_fontset.as_deref())
    .with_preferred_charset(face.preferred_charset)
    .with_slant(face.font_slant)
    .with_width(face.font_width)
    .with_fontset(frame, face_id.get(), face_epoch)
}

/// Resolved per-byte printable-ASCII advances and uniform vertical metrics for
/// one concrete GUI face.
///
/// Shared by [`measure_gui_ascii_segment`] and direct `TextExtentGeometry`
/// measurement so both use the exact same `resolved_face_ascii_metrics`,
/// `:box`, and `overline-margin` vertical metric rules.
pub(crate) struct ResolvedGuiAsciiFaceMetrics {
    pub(crate) ascii_widths: [f32; 128],
    pub(crate) vertical: Option<crate::display_row::builder::DisplayRowVerticalMetrics>,
}

pub(crate) fn resolve_gui_ascii_face_metrics(
    service: &mut FontMetricsService,
    face_id: FaceId,
    face: &ResolvedFace,
    mode: DisplayRowMeasurementMode,
    overline_margin: crate::types::OverlineMargin,
) -> Option<ResolvedGuiAsciiFaceMetrics> {
    let device_scale = service.device_scale();
    let default_family = neomacs_display_protocol::face::default_font_family();
    let selection = realized_selection_for_resolved_face(
        Some(&*service),
        face_id,
        face,
        default_family.as_ref(),
    );
    let resolved = service.resolved_face_ascii_metrics(selection);
    let box_type = BoxType::from_gnu_code(face.box_type).unwrap_or_default();
    let box_edge = positive_box_edge_px_for_parts(box_type, face.box_line_width, device_scale);
    let overline_margin = positive_overline_margin_px(face.overline, overline_margin, device_scale);
    let vertical =
        resolve_ascii_vertical_metrics(resolved.ascii_vertical, mode, box_edge, overline_margin)?;
    Some(ResolvedGuiAsciiFaceMetrics {
        ascii_widths: resolved.ascii_widths,
        vertical,
    })
}

/// Zero-allocation printable-ASCII measurement for `GUI_ROW_GEOMETRY_ONLY` on
/// classified plain-text segments (`!has_tab && !has_wide && composed.is_empty()`).
///
/// Shares the exact same `resolved_face_ascii_metrics`, `quantization`,
/// `minimum_glyph_advance_px`, `resolve_ascii_vertical_metrics`, and
/// `positive_box_edge_px_for_parts` rules as [`DisplayRowGlyphMeasurer`] so
/// pixel widths, column counts, and row heights match `FullPresentation`
/// bit-for-bit.
#[allow(clippy::too_many_arguments)]
pub(crate) fn measure_gui_ascii_segment<B: crate::neovm_bridge::LayoutBufferView + ?Sized>(
    buffer: &B,
    range: neovm_core::buffer::EmacsByteRange,
    face_id: FaceId,
    face: &ResolvedFace,
    fallback: DisplayRowMeasuredFaceMetrics,
    row_char_width: f32,
    mode: DisplayRowMeasurementMode,
    overline_margin: crate::types::OverlineMargin,
    mut font_metrics: FrameFonts<'_>,
    start: crate::display_row::builder::DisplayRowPosition,
    right_edge: f32,
) -> GuiAsciiSegmentMeasure {
    let fallback_char_w = row_char_width.max(1.0);
    let face_char_w = fallback.char_width().max(0.0);
    let quantization = mode.quantization();

    let (ascii_widths, vertical) = if let Some(service) = font_metrics.as_mut() {
        let Some(resolved) =
            resolve_gui_ascii_face_metrics(service, face_id, face, mode, overline_margin)
        else {
            // Heterogeneous per-character ASCII vertical metrics (e.g. mixed
            // fallback fonts): defer to the canonical per-character path.
            return GuiAsciiSegmentMeasure::Fallback;
        };
        (Some(resolved.ascii_widths), resolved.vertical)
    } else {
        (None, None)
    };

    let mut x_px = start.x_px();
    let mut col = start.col();
    let fallback_adv = fallback_char_w.max(face_char_w);
    let fixed_adv = ascii_widths.is_none().then(|| {
        let minimum = mode.minimum_glyph_advance_px(None, face_char_w);
        quantization.resolve(None, fallback_adv, minimum)
    });

    enum StopReason {
        Overflow,
        NonPrintableAscii,
    }

    let walk = buffer.layout_try_for_each_emacs_byte_range_chunk(range, |chunk| {
        if let Some(widths) = ascii_widths {
            for &b in chunk {
                if !(0x20..0x7f).contains(&b) {
                    return Err(StopReason::NonPrintableAscii);
                }
                let measured = Some(widths[b as usize]);
                let minimum = mode.minimum_glyph_advance_px(measured, face_char_w);
                let adv = quantization.resolve(measured, fallback_adv, minimum);
                x_px += adv;
                if x_px > right_edge {
                    return Err(StopReason::Overflow);
                }
                // Matches `glyph_column_width` (`builder.rs`): every ordinary
                // printable ASCII glyph contributes exactly 1 column.
                col += 1;
            }
        } else {
            let adv = fixed_adv.unwrap_or(fallback_char_w);
            for &b in chunk {
                if !(0x20..0x7f).contains(&b) {
                    return Err(StopReason::NonPrintableAscii);
                }
                x_px += adv;
                if x_px > right_edge {
                    return Err(StopReason::Overflow);
                }
                col += 1;
            }
        }
        Ok(())
    });

    match walk {
        Ok(()) => GuiAsciiSegmentMeasure::Fit {
            end_pos: crate::display_row::builder::DisplayRowPosition::new(x_px, col),
            metrics: vertical,
        },
        Err(StopReason::Overflow) => GuiAsciiSegmentMeasure::Overflow,
        Err(StopReason::NonPrintableAscii) => GuiAsciiSegmentMeasure::Fallback,
    }
}

fn realized_selection<'face>(
    service: Option<&crate::font::metrics::FontMetricsService>,
    face: &'face DisplayRowFace,
) -> crate::font::metrics::RealizedFaceFontSelection<'face> {
    let (frame, face_epoch) = service
        .map(crate::font::metrics::FontMetricsService::realized_fontset_context)
        .unwrap_or((0, 0));
    face.font_selection()
        .with_fontset(frame, face.face_id.get(), face_epoch)
}

struct CachedFaceRunMetrics {
    face_id: FaceId,
    face_char_width: f32,
    ascii_widths: [f32; 128],
    ascii_vertical: Option<Option<crate::display_row::builder::DisplayRowVerticalMetrics>>,
    /// Undecorated ASCII vertical metrics for `\t`, which GNU
    /// (`src/xdisp.c:33852-33947`) measures without `:box` or `overline-margin`.
    tab_vertical: Option<Option<crate::display_row::builder::DisplayRowVerticalMetrics>>,
}

pub(crate) struct DisplayRowGlyphMeasurer<'a> {
    faces: &'a [DisplayRowFace],
    font_metrics: Option<&'a mut FontMetricsService>,
    fallback_char_width: f32,
    quantization: GlyphAdvanceQuantization,
    mode: DisplayRowMeasurementMode,
    overline_margin: crate::types::OverlineMargin,
    cached_face_run: Option<CachedFaceRunMetrics>,
}

struct DisplayRowTextRunAdvancePolicy<'measurer, 'fonts> {
    measurer: &'measurer mut DisplayRowGlyphMeasurer<'fonts>,
    /// Borrowed from the measurer's realized-face slice, as GNU's
    /// `FACE_FROM_ID` hands out a `struct face *` into the frame's face
    /// cache.  `DisplayRowFace` owns four `String`s, so copying one per
    /// glyph cost more than the measurement it fed.
    face: &'fonts DisplayRowFace,
    fallback_char_width_px: f32,
}

impl DisplayTextRunAdvancePolicy for DisplayRowTextRunAdvancePolicy<'_, '_> {
    fn ordinary_advance_px(&mut self, ch: char) -> f32 {
        let columns = crate::composition::base_width_cols(ch).max(1);
        self.measurer
            .glyph_advance_for_face(self.face, ch, columns, self.fallback_char_width_px)
    }

    fn shape_span(&mut self, text: &str) -> Vec<crate::font::metrics::ShapedGlyph> {
        let selection = realized_selection(self.measurer.font_metrics.as_deref(), self.face);
        self.measurer
            .font_metrics
            .as_mut()
            .map(|font_metrics| font_metrics.shape_run_for_realized_face(text, selection))
            .unwrap_or_default()
    }
}

impl<'a> DisplayRowGlyphMeasurer<'a> {
    #[cfg(test)]
    pub(crate) fn new(
        faces: &'a [DisplayRowFace],
        font_metrics: Option<&'a mut FontMetricsService>,
        fallback_char_width: f32,
    ) -> Self {
        Self::with_quantization(
            faces,
            font_metrics,
            fallback_char_width,
            GlyphAdvanceQuantization::PreserveLogicalPixels,
        )
    }

    pub(crate) fn with_mode(
        faces: &'a [DisplayRowFace],
        font_metrics: Option<&'a mut FontMetricsService>,
        fallback_char_width: f32,
        quantization: GlyphAdvanceQuantization,
        mode: DisplayRowMeasurementMode,
        overline_margin: crate::types::OverlineMargin,
    ) -> Self {
        Self {
            faces,
            font_metrics,
            fallback_char_width,
            quantization,
            mode,
            overline_margin,
            cached_face_run: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_quantization(
        faces: &'a [DisplayRowFace],
        font_metrics: Option<&'a mut FontMetricsService>,
        fallback_char_width: f32,
        quantization: GlyphAdvanceQuantization,
    ) -> Self {
        Self::with_mode(
            faces,
            font_metrics,
            fallback_char_width,
            quantization,
            DisplayRowMeasurementMode::LogicalCells,
            crate::types::OverlineMargin::GNU_DEFAULT,
        )
    }

    fn face(&self, face_id: FaceId) -> Option<&'a DisplayRowFace> {
        if let Some(face) = self.faces.get(face_id.get() as usize)
            && face.face_id == face_id
        {
            return Some(face);
        }
        self.faces.iter().find(|face| face.face_id == face_id)
    }

    fn face_run_metrics(&mut self, face: &DisplayRowFace) -> Option<&CachedFaceRunMetrics> {
        let hit = self
            .cached_face_run
            .as_ref()
            .is_some_and(|cached| cached.face_id == face.face_id);
        if !hit {
            let service = self.font_metrics.as_mut()?;
            let selection = realized_selection(Some(&*service), face);
            let device_scale = service.device_scale();
            let resolved = service.resolved_face_ascii_metrics(selection);
            let box_edge = positive_box_edge_px(face, device_scale);
            let overline_margin =
                positive_overline_margin_px(face.overline, self.overline_margin, device_scale);
            let ascii_vertical = resolve_ascii_vertical_metrics(
                resolved.ascii_vertical,
                self.mode,
                box_edge,
                overline_margin,
            );
            let tab_vertical =
                resolve_ascii_vertical_metrics(resolved.ascii_vertical, self.mode, 0.0, 0.0);
            self.cached_face_run = Some(CachedFaceRunMetrics {
                face_id: face.face_id,
                face_char_width: face.char_width_px(self.fallback_char_width),
                ascii_widths: resolved.ascii_widths,
                ascii_vertical,
                tab_vertical,
            });
        }
        self.cached_face_run.as_ref()
    }

    fn glyph_advance_for_face(
        &mut self,
        face: &DisplayRowFace,
        ch: char,
        columns: u8,
        fallback_advance_px: f32,
    ) -> f32 {
        #[cfg(test)]
        GLYPH_MEASURE_CALLS.with(|calls| calls.set(calls.get() + 1));
        if (ch as u32) < 128 {
            let mode = self.mode;
            let quantization = self.quantization;
            if let Some(cached) = self.face_run_metrics(face) {
                let measured = Some(cached.ascii_widths[ch as usize]);
                let column_advance = f32::from(columns) * cached.face_char_width;
                let minimum = mode.minimum_glyph_advance_px(measured, column_advance);
                return quantization.resolve(
                    measured,
                    fallback_advance_px.max(column_advance),
                    minimum,
                );
            }
        }
        let face_char_width = face.char_width_px(self.fallback_char_width);
        let column_advance = f32::from(columns) * face_char_width;
        let selection = realized_selection(self.font_metrics.as_deref(), face);
        let measured = self
            .font_metrics
            .as_mut()
            .map(|service| service.char_width_for_realized_face(ch, selection));
        let minimum = self.mode.minimum_glyph_advance_px(measured, column_advance);
        self.quantization
            .resolve(measured, fallback_advance_px.max(column_advance), minimum)
    }
}

impl DisplayGlyphMeasurer for DisplayRowGlyphMeasurer<'_> {
    fn face_image_font_context(
        &mut self,
        face_id: FaceId,
    ) -> Result<neomacs_display_protocol::ImageFaceFont, crate::font::metrics::ImageFontUnavailable>
    {
        let face = self
            .face(face_id)
            .ok_or(crate::font::metrics::ImageFontUnavailable::MissingFace)?;
        self.font_metrics
            .as_mut()
            .ok_or(crate::font::metrics::ImageFontUnavailable::MissingService)?
            .image_font_context_for_selection(face.font_selection())
    }

    fn fixed_terminal_cell_advances(
        &self,
        face_id: FaceId,
        fallback_char_width_px: f32,
    ) -> Option<FixedTerminalCellAdvances> {
        if self.mode != DisplayRowMeasurementMode::LogicalCells || self.font_metrics.is_some() {
            return None;
        }
        let face = self.face(face_id)?;
        let face_width = face.char_width_px(self.fallback_char_width);
        let advance = |columns: u8| {
            let column_advance = f32::from(columns) * face_width;
            let fallback = fallback_char_width_px.max(1.0) * f32::from(columns);
            self.quantization
                .resolve(None, fallback.max(column_advance), column_advance)
        };
        FixedTerminalCellAdvances::new(advance(1), advance(2))
    }

    fn glyph_advance_px(
        &mut self,
        ch: char,
        face_id: FaceId,
        columns: u8,
        fallback_advance_px: f32,
    ) -> Option<f32> {
        if columns == 0 {
            return Some(0.0);
        }
        if (ch as u32) < 128
            && let Some(cached) = self.cached_face_run.as_ref()
            && cached.face_id == face_id
        {
            #[cfg(test)]
            GLYPH_MEASURE_CALLS.with(|calls| calls.set(calls.get() + 1));
            let measured = Some(cached.ascii_widths[ch as usize]);
            let column_advance = f32::from(columns) * cached.face_char_width;
            let minimum = self.mode.minimum_glyph_advance_px(measured, column_advance);
            return Some(self.quantization.resolve(
                measured,
                fallback_advance_px.max(column_advance),
                minimum,
            ));
        }

        let face = self.face(face_id)?;
        Some(self.glyph_advance_for_face(face, ch, columns, fallback_advance_px))
    }

    fn glyph_vertical_metrics_px(
        &mut self,
        ch: char,
        face_id: FaceId,
    ) -> Option<crate::display_row::builder::DisplayRowVerticalMetrics> {
        if !self.mode.uses_concrete_font_geometry() {
            return None;
        }
        // GNU `gui_produce_glyphs` (`src/xdisp.c:33715-33716, 33754-33947`):
        // `\t` takes neither `:box` nor `overline-margin` (and hits the cached
        // `tab_vertical` slot without an extra font lookup); `\n` takes no
        // `overline-margin`.
        if ch == '\t' {
            if let Some(cached) = self.cached_face_run.as_ref()
                && cached.face_id == face_id
                && let Some(vertical) = cached.tab_vertical
            {
                return vertical;
            }
            let face = self.face(face_id)?;
            if let Some(cached) = self.face_run_metrics(face)
                && let Some(vertical) = cached.tab_vertical
            {
                return vertical;
            }
            let selection = realized_selection(self.font_metrics.as_deref(), face);
            let vertical = self
                .font_metrics
                .as_mut()?
                .vertical_metrics_for_realized_face_char(ch, selection)
                .and_then(|metrics| {
                    (metrics.line_height > 0.0).then(|| {
                        crate::display_row::builder::DisplayRowVerticalMetrics::new(
                            metrics.line_height,
                            metrics.ascent,
                        )
                    })
                });
            if let Some(cached) = &mut self.cached_face_run
                && cached.face_id == face_id
            {
                cached.tab_vertical = Some(vertical);
            }
            return vertical;
        }
        let applies_overline = ch != '\n';
        if ch.is_ascii() && applies_overline {
            if let Some(cached) = self.cached_face_run.as_ref()
                && cached.face_id == face_id
                && let Some(vertical) = cached.ascii_vertical
            {
                return vertical;
            }
            let face = self.face(face_id)?;
            if let Some(cached) = self.face_run_metrics(face)
                && let Some(vertical) = cached.ascii_vertical
            {
                return vertical;
            }
            let device_scale = self
                .font_metrics
                .as_deref()
                .map(FontMetricsService::device_scale)
                .unwrap_or(DeviceScale::ONE);
            let selection = realized_selection(self.font_metrics.as_deref(), face);
            let vertical = self
                .font_metrics
                .as_mut()?
                .vertical_metrics_for_realized_face_char(ch, selection)
                .and_then(|metrics| {
                    (metrics.line_height > 0.0).then(|| {
                        let box_edge = positive_box_edge_px(face, device_scale);
                        let overline_margin = positive_overline_margin_px(
                            face.overline,
                            self.overline_margin,
                            device_scale,
                        );
                        crate::display_row::builder::DisplayRowVerticalMetrics::new(
                            metrics.line_height + 2.0 * box_edge + overline_margin,
                            metrics.ascent + box_edge + overline_margin,
                        )
                    })
                });
            if let Some(cached) = &mut self.cached_face_run
                && cached.face_id == face_id
            {
                cached.ascii_vertical = Some(vertical);
            }
            return vertical;
        }
        let face = self.face(face_id)?;
        let device_scale = self
            .font_metrics
            .as_deref()
            .map(FontMetricsService::device_scale)
            .unwrap_or(DeviceScale::ONE);
        let selection = realized_selection(self.font_metrics.as_deref(), face);
        let metrics = self
            .font_metrics
            .as_mut()?
            .vertical_metrics_for_realized_face_char(ch, selection)?;
        (metrics.line_height > 0.0).then(|| {
            let box_edge = positive_box_edge_px(face, device_scale);
            let overline_margin = if applies_overline {
                positive_overline_margin_px(face.overline, self.overline_margin, device_scale)
            } else {
                0.0
            };
            crate::display_row::builder::DisplayRowVerticalMetrics::new(
                metrics.line_height + 2.0 * box_edge + overline_margin,
                metrics.ascent + box_edge + overline_margin,
            )
        })
    }

    fn face_fallback_vertical_metrics_px(&self, face_id: FaceId) -> Option<(f32, f32)> {
        let face = self.face(face_id)?;
        let ascent = (face.metrics.ascent_px() as i32).max(0) as f32;
        let height = ascent + face.metrics.descent_px().max(0) as f32;
        (height > 0.0).then_some((height, ascent))
    }

    fn face_vertical_metrics_px(
        &mut self,
        face_id: FaceId,
    ) -> Option<crate::display_row::builder::DisplayRowVerticalMetrics> {
        if !self.mode.uses_concrete_font_geometry() {
            return None;
        }
        let face = self.face(face_id)?;
        let metrics = self
            .font_metrics
            .as_mut()?
            .font_metrics_for_selection(face.font_selection());
        (metrics.line_height > 0.0).then(|| {
            crate::display_row::builder::DisplayRowVerticalMetrics::new(
                metrics.line_height,
                metrics.ascent,
            )
        })
    }

    fn space_width_vertical_metrics_px(
        &mut self,
        face_id: FaceId,
    ) -> Option<crate::display_row::builder::DisplayRowVerticalMetrics> {
        self.face_capture_metrics_px(face_id).2
    }

    fn face_capture_metrics_px(
        &mut self,
        face_id: FaceId,
    ) -> (
        Option<f32>,
        Option<crate::display_row::builder::DisplayRowVerticalMetrics>,
        Option<crate::display_row::builder::DisplayRowVerticalMetrics>,
    ) {
        if !self.mode.uses_concrete_font_geometry() {
            return (None, None, None);
        }
        let Some(face) = self.face(face_id) else {
            return (None, None, None);
        };
        let device_scale = self
            .font_metrics
            .as_deref()
            .map(FontMetricsService::device_scale)
            .unwrap_or(DeviceScale::ONE);
        let Some(metrics) = self
            .font_metrics
            .as_mut()
            .map(|service| service.font_metrics_for_selection(face.font_selection()))
        else {
            return (None, None, None);
        };
        let space_width = (metrics.space_width.is_finite() && metrics.space_width > 0.0)
            .then_some(metrics.space_width);
        let base_vertical = (metrics.line_height > 0.0).then(|| {
            crate::display_row::builder::DisplayRowVerticalMetrics::new(
                metrics.line_height,
                metrics.ascent,
            )
        });
        let space_vertical = base_vertical.map(|base| {
            let box_edge = positive_box_edge_px(face, device_scale);
            let overline_margin =
                positive_overline_margin_px(face.overline, self.overline_margin, device_scale);
            crate::display_row::builder::DisplayRowVerticalMetrics::new(
                base.height_px() + 2.0 * box_edge + overline_margin,
                base.ascent_px() + box_edge + overline_margin,
            )
        });
        (space_width, base_vertical, space_vertical)
    }

    fn face_space_width_px(&mut self, face_id: FaceId) -> Option<f32> {
        if !self.mode.uses_concrete_font_geometry() {
            return None;
        }
        let face = self.face(face_id)?;
        let metrics = self
            .font_metrics
            .as_mut()?
            .font_metrics_for_selection(face.font_selection());
        (metrics.space_width.is_finite() && metrics.space_width > 0.0)
            .then_some(metrics.space_width)
    }

    fn display_geometry_backend(&self) -> DisplayGeometryBackend {
        match self.mode {
            DisplayRowMeasurementMode::ConcreteFont => DisplayGeometryBackend::WindowSystemPixels,
            DisplayRowMeasurementMode::LogicalCells => DisplayGeometryBackend::TerminalCells,
        }
    }

    fn printable_ascii_uses_per_char_advances(&self) -> bool {
        true
    }

    fn printable_ascii_face_metrics(
        &mut self,
        face_id: FaceId,
        fallback_char_width_px: f32,
    ) -> Option<crate::display_row::builder::PrintableAsciiFaceMetrics> {
        use crate::display_row::builder::{
            PRINTABLE_ASCII_COUNT, PRINTABLE_ASCII_START, PrintableAsciiAdvances,
            PrintableAsciiFaceMetrics,
        };
        #[cfg(test)]
        GLYPH_MEASURE_CALLS.with(|calls| calls.set(calls.get() + 1));
        let fallback_w = fallback_char_width_px.max(1.0);
        if self.font_metrics.is_none() {
            let face = self.face(face_id)?;
            let column_advance = face.char_width_px(self.fallback_char_width);
            let minimum = self.mode.minimum_glyph_advance_px(None, column_advance);
            let adv = self
                .quantization
                .resolve(None, fallback_w.max(column_advance), minimum);
            return Some(PrintableAsciiFaceMetrics {
                advances: PrintableAsciiAdvances::Uniform(adv),
                vertical: None,
            });
        }
        let face = self.face(face_id)?;
        let mode = self.mode;
        let quantization = self.quantization;
        let overline_margin_setting = self.overline_margin;
        let column_advance = face.char_width_px(self.fallback_char_width);
        let fallback = fallback_w.max(column_advance);
        let advance_key = crate::font::metrics::PrintableAsciiAdvanceKey::new(
            column_advance,
            fallback_w,
            mode,
            quantization,
        );
        let service = self.font_metrics.as_mut()?;
        let selection = realized_selection(Some(&*service), face);
        let device_scale = service.device_scale();
        let (advances, raw_vertical) = service.resolved_face_printable_ascii_advances(
            selection,
            advance_key,
            |ascii_widths| {
                let mut table = [0.0f32; PRINTABLE_ASCII_COUNT];
                for (i, slot) in table.iter_mut().enumerate() {
                    let measured = Some(ascii_widths[usize::from(PRINTABLE_ASCII_START) + i]);
                    let minimum = mode.minimum_glyph_advance_px(measured, column_advance);
                    *slot = quantization.resolve(measured, fallback, minimum);
                }
                let first = table[0];
                if table[1..].iter().all(|&w| w.to_bits() == first.to_bits()) {
                    PrintableAsciiAdvances::Uniform(first)
                } else {
                    PrintableAsciiAdvances::PerByte(table)
                }
            },
        );
        let box_edge = positive_box_edge_px(face, device_scale);
        let overline_margin =
            positive_overline_margin_px(face.overline, overline_margin_setting, device_scale);
        let vertical =
            resolve_ascii_vertical_metrics(raw_vertical, mode, box_edge, overline_margin)?;
        Some(PrintableAsciiFaceMetrics { advances, vertical })
    }

    fn text_run_advances_px(
        &mut self,
        text: &str,
        face_id: FaceId,
        fallback_char_width_px: f32,
    ) -> DisplayTextRunMeasurement {
        if text.is_empty() {
            return DisplayTextRunMeasurement::PerChar;
        }

        let Some(face) = self.face(face_id) else {
            return DisplayTextRunMeasurement::PerChar;
        };
        if self.font_metrics.is_none() {
            return DisplayTextRunMeasurement::PerChar;
        }

        let face_char_width = face
            .char_width_px(self.fallback_char_width)
            .max(DisplayRowCharWidthPolicy::new(fallback_char_width_px).fallback());
        let geometry = DisplayTextRunMeasurementGeometry::new(
            face_char_width,
            DisplayRowCharWidthPolicy::new(fallback_char_width_px).fallback(),
            self.quantization,
            !self.mode.uses_concrete_font_geometry(),
        );
        let mut policy = DisplayRowTextRunAdvancePolicy {
            measurer: self,
            face,
            fallback_char_width_px,
        };
        DisplayTextRunMeasurementPlan::for_mixed_text(text, &mut policy, geometry)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DisplayRowMeasurementPolicy {
    mode: DisplayRowMeasurementMode,
}

impl DisplayRowMeasurementPolicy {
    pub(crate) fn for_mode(mode: DisplayRowMeasurementMode) -> Self {
        Self { mode }
    }

    fn face_char_width(self, measured_width: f32, fallback_char_width: f32) -> f32 {
        let policy = DisplayRowCharWidthPolicy::new(fallback_char_width);
        if self.uses_concrete_font_geometry() && policy.has_width(measured_width) {
            measured_width
        } else {
            policy.width(measured_width)
        }
    }

    pub(crate) fn uses_concrete_font_geometry(self) -> bool {
        self.mode.uses_concrete_font_geometry()
    }

    pub(crate) fn mode(self) -> DisplayRowMeasurementMode {
        self.mode
    }

    pub(crate) fn measurement_face(
        self,
        face_id: FaceId,
        face: &ResolvedFace,
        metrics: Option<FontMetrics>,
        fallback_char_width: f32,
    ) -> DisplayRowGlyphMeasurementFace {
        DisplayRowGlyphMeasurementFace::with_mode(
            resolved_display_row_face(face_id, face, metrics),
            self.mode,
            fallback_char_width,
            self.mode.quantization(),
        )
    }

    pub(crate) fn measured_face(
        self,
        face_id: FaceId,
        face: &ResolvedFace,
        metrics: Option<FontMetrics>,
        fallback_char_width: f32,
        fallback_metrics: DisplayRowFallbackMetrics,
        font_metrics: FrameFonts<'_>,
    ) -> DisplayRowMeasuredFace {
        let measurement_width_policy = DisplayRowCharWidthPolicy::new(fallback_char_width);
        let fallback_width_policy = DisplayRowCharWidthPolicy::new(fallback_metrics.char_width);
        let measurement_face =
            self.measurement_face(face_id, face, metrics, measurement_width_policy.fallback());
        let space_width =
            measurement_face.advance_for_char(font_metrics, ' ', fallback_width_policy.fallback());
        let (char_width, row_height, ascent) = metrics
            .map(|metrics| {
                // A concrete font can be narrower than the frame grid after
                // face remapping. The grid width is only its missing-metrics
                // fallback; flooring it here widens captured text/newline
                // cursors even though shaping uses the smaller font advances.
                let char_width =
                    self.face_char_width(metrics.char_width, fallback_width_policy.fallback());
                (char_width, metrics.line_height, metrics.ascent)
            })
            .unwrap_or((
                fallback_width_policy.fallback(),
                fallback_metrics.row_height,
                fallback_metrics.ascent,
            ));
        DisplayRowMeasuredFace {
            measurement_face,
            metrics: DisplayRowMeasuredFaceMetrics::new(
                char_width,
                row_height,
                ascent,
                space_width,
            ),
        }
    }

    pub(crate) fn resolved_measured_face(
        self,
        face: crate::frame_face_arena::ResolvedFrameFace,
        metrics: Option<FontMetrics>,
        fallback_char_width: f32,
        fallback_metrics: DisplayRowFallbackMetrics,
        mut font_metrics: FrameFonts<'_>,
    ) -> DisplayRowResolvedMeasuredFace {
        let measured_face = self.measured_face(
            face.face_id(),
            face.resolved(),
            metrics,
            fallback_char_width,
            fallback_metrics,
            font_metrics.reborrow(),
        );
        DisplayRowResolvedMeasuredFace {
            face,
            metrics,
            measured_face,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DisplayRowGlyphMeasurementFace {
    face: DisplayRowFace,
    mode: DisplayRowMeasurementMode,
    fallback_char_width: f32,
    quantization: GlyphAdvanceQuantization,
}

impl DisplayRowGlyphMeasurementFace {
    pub(crate) fn face_id(&self) -> FaceId {
        self.face.face_id
    }

    pub(crate) fn with_mode(
        face: DisplayRowFace,
        mode: DisplayRowMeasurementMode,
        fallback_char_width: f32,
        quantization: GlyphAdvanceQuantization,
    ) -> Self {
        let width_policy = DisplayRowCharWidthPolicy::new(fallback_char_width);
        Self {
            face,
            mode,
            fallback_char_width: width_policy.fallback(),
            quantization,
        }
    }

    pub(crate) fn glyph_advance_px(
        &self,
        mut font_metrics: FrameFonts<'_>,
        ch: char,
        columns: u8,
        fallback_advance_px: f32,
    ) -> f32 {
        let faces = std::slice::from_ref(&self.face);
        let font_metrics = if self.mode.uses_concrete_font_geometry() {
            font_metrics.as_mut()
        } else {
            None
        };
        let mut measurer = DisplayRowGlyphMeasurer::with_mode(
            faces,
            font_metrics,
            self.fallback_char_width,
            self.quantization,
            self.mode,
            crate::types::OverlineMargin::ZERO,
        );
        measurer
            .glyph_advance_px(ch, self.face.face_id, columns, fallback_advance_px)
            .unwrap_or(fallback_advance_px)
    }

    pub(crate) fn advance_for_char(
        &self,
        font_metrics: FrameFonts<'_>,
        ch: char,
        fallback_advance_px: f32,
    ) -> f32 {
        let columns = crate::composition::base_width_cols(ch);
        if columns == 0 {
            return 0.0;
        }
        self.glyph_advance_px(font_metrics, ch, columns, fallback_advance_px)
    }

    fn shaped_text_run_measurement(
        &self,
        mut font_metrics: FrameFonts<'_>,
        text: &str,
    ) -> DisplayTextRunMeasurement {
        if !self.mode.uses_concrete_font_geometry() {
            return DisplayTextRunMeasurement::PerChar;
        }
        let faces = std::slice::from_ref(&self.face);
        let mut measurer = DisplayRowGlyphMeasurer::with_mode(
            faces,
            font_metrics.as_mut(),
            self.fallback_char_width,
            self.quantization,
            self.mode,
            crate::types::OverlineMargin::ZERO,
        );
        measurer.text_run_advances_px(text, self.face.face_id, self.fallback_char_width)
    }

    fn fallback_text_run_measurement(
        &self,
        mut font_metrics: FrameFonts<'_>,
        text: &str,
    ) -> DisplayTextRunMeasurement {
        let advances = text
            .char_indices()
            .enumerate()
            .map(|(char_offset, (byte_offset, ch))| {
                let columns = crate::composition::base_width_cols(ch).max(1);
                let fallback_advance_px = DisplayRowCharWidthPolicy::new(self.fallback_char_width)
                    .advance_for_columns(columns);
                DisplayTextRunAdvance::new(
                    char_offset,
                    byte_offset,
                    self.advance_for_char(font_metrics.reborrow(), ch, fallback_advance_px),
                )
            })
            .collect();
        DisplayTextRunMeasurement::Measured(advances)
    }

    pub(crate) fn text_run_measurement(
        &self,
        mut font_metrics: FrameFonts<'_>,
        text: &str,
    ) -> DisplayTextRunMeasurement {
        let measurement = self.shaped_text_run_measurement(font_metrics.reborrow(), text);
        if measurement.measured_advances().is_some() {
            return measurement;
        }
        self.fallback_text_run_measurement(font_metrics, text)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DisplayRowMeasuredFace {
    measurement_face: DisplayRowGlyphMeasurementFace,
    metrics: DisplayRowMeasuredFaceMetrics,
}

impl DisplayRowMeasuredFace {
    pub(crate) fn face_id(&self) -> FaceId {
        self.measurement_face.face_id()
    }

    pub(crate) fn into_measurement_face(self) -> DisplayRowGlyphMeasurementFace {
        self.measurement_face
    }

    pub(crate) fn metrics(&self) -> DisplayRowMeasuredFaceMetrics {
        self.metrics
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DisplayRowResolvedMeasuredFace {
    face: crate::frame_face_arena::ResolvedFrameFace,
    metrics: Option<FontMetrics>,
    measured_face: DisplayRowMeasuredFace,
}

impl DisplayRowResolvedMeasuredFace {
    pub(crate) fn binding(&self) -> &crate::frame_face_arena::ResolvedFrameFace {
        &self.face
    }

    pub(crate) fn face_id(&self) -> FaceId {
        self.measured_face.face_id()
    }

    pub(crate) fn resolved_face(&self) -> &ResolvedFace {
        self.face.resolved()
    }

    pub(crate) fn into_active_face_state(self) -> DisplayRowActiveFaceState {
        DisplayRowActiveFaceState::new(self.face.into_resolved(), self.measured_face)
    }

    /// Build an active-face state without cloning the arena's
    /// `RealizedFrameFace` handle (used when reusing a shared
    /// `Rc<DisplayRowResolvedMeasuredFace>` from the walk cache).
    pub(crate) fn to_active_face_state(&self) -> DisplayRowActiveFaceState {
        DisplayRowActiveFaceState::new(self.face.resolved().clone(), self.measured_face.clone())
    }

    pub(crate) fn font_metrics(&self) -> Option<FontMetrics> {
        self.metrics
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DisplayRowActiveFaceRenderState {
    pub(crate) face_id: FaceId,
    pub(crate) background: Color,
    resolved_face: ResolvedFace,
}

impl DisplayRowActiveFaceRenderState {
    pub(crate) fn resolved_face(&self) -> &ResolvedFace {
        &self.resolved_face
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DisplayRowActiveFaceMeasurementState {
    measurement_face: DisplayRowGlyphMeasurementFace,
    metrics: DisplayRowMeasuredFaceMetrics,
}

impl DisplayRowActiveFaceMeasurementState {
    pub(crate) fn metrics(&self) -> DisplayRowMeasuredFaceMetrics {
        self.metrics
    }

    pub(crate) fn advance_for_char(
        &self,
        font_metrics: FrameFonts<'_>,
        ch: char,
        fallback_advance_px: f32,
    ) -> f32 {
        self.measurement_face
            .advance_for_char(font_metrics, ch, fallback_advance_px)
    }

    pub(crate) fn text_run_measurement(
        &self,
        font_metrics: FrameFonts<'_>,
        text: &str,
    ) -> DisplayTextRunMeasurement {
        self.measurement_face
            .text_run_measurement(font_metrics, text)
    }
}

#[cfg_attr(not(test), derive(Clone))]
#[derive(Debug)]
pub(crate) struct DisplayRowActiveFaceState {
    render: DisplayRowActiveFaceRenderState,
    measurement: DisplayRowActiveFaceMeasurementState,
}

#[cfg(test)]
thread_local! {
    static ACTIVE_FACE_CLONES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_active_face_clone_count() -> usize {
    ACTIVE_FACE_CLONES.with(|count| count.replace(0))
}

#[cfg(test)]
impl Clone for DisplayRowActiveFaceState {
    fn clone(&self) -> Self {
        ACTIVE_FACE_CLONES.with(|count| count.set(count.get() + 1));
        Self {
            render: self.render.clone(),
            measurement: self.measurement.clone(),
        }
    }
}

struct DisplayRowComplexTextRunAdvancePolicy<'a> {
    active_face_state: &'a DisplayRowActiveFaceState,
    font_metrics: FrameFonts<'a>,
}

impl<'a> DisplayRowComplexTextRunAdvancePolicy<'a> {
    fn new(active_face_state: &'a DisplayRowActiveFaceState, font_metrics: FrameFonts<'a>) -> Self {
        Self {
            active_face_state,
            font_metrics,
        }
    }
}

impl ComplexTextRunAdvancePolicy for DisplayRowComplexTextRunAdvancePolicy<'_> {
    fn text_run_measurement(&mut self, text: &str) -> DisplayTextRunMeasurement {
        self.active_face_state
            .text_run_measurement(self.font_metrics.reborrow(), text)
    }

    fn advance_for_columns(&mut self, ch: char, columns: usize) -> f32 {
        self.active_face_state
            .advance_for_columns(self.font_metrics.reborrow(), ch, columns)
    }
}

impl DisplayRowActiveFaceState {
    pub(crate) fn new(resolved_face: ResolvedFace, measured_face: DisplayRowMeasuredFace) -> Self {
        let face_id = measured_face.face_id();
        let background = Color::from_pixel(resolved_face.bg);
        let metrics = measured_face.metrics();
        Self {
            render: DisplayRowActiveFaceRenderState {
                face_id,
                background,
                resolved_face,
            },
            measurement: DisplayRowActiveFaceMeasurementState {
                measurement_face: measured_face.into_measurement_face(),
                metrics,
            },
        }
    }

    pub(crate) fn face_id(&self) -> FaceId {
        self.render.face_id
    }

    pub(crate) fn background(&self) -> Color {
        self.render.background
    }

    pub(crate) fn resolved_face(&self) -> &ResolvedFace {
        self.render.resolved_face()
    }

    pub(crate) fn row_extend_fill(&self) -> Option<DisplayRowExtendFace> {
        self.resolved_face()
            .extend
            .then(|| DisplayRowExtendFace::new(self.background(), self.face_id(), self.metrics()))
    }

    pub(crate) fn metrics(&self) -> DisplayRowMeasuredFaceMetrics {
        self.measurement.metrics()
    }

    pub(crate) fn advance_for_char(
        &self,
        font_metrics: FrameFonts<'_>,
        ch: char,
        fallback_advance_px: f32,
    ) -> f32 {
        self.measurement
            .advance_for_char(font_metrics, ch, fallback_advance_px)
    }

    pub(crate) fn advance_for_columns(
        &self,
        mut font_metrics: FrameFonts<'_>,
        ch: char,
        columns: usize,
    ) -> f32 {
        if columns == 0 {
            return 0.0;
        }
        let fallback_advance_px = self.metrics().char_width() * columns as f32;
        self.advance_for_char(font_metrics.reborrow(), ch, fallback_advance_px)
    }

    pub(crate) fn display_replacement_string_cursor_slot_width(
        &self,
        font_metrics: FrameFonts<'_>,
        replacement: &neovm_core::heap_types::LispString,
    ) -> f32 {
        let face_metrics = self.metrics();
        // Only the first displayed character sizes this cursor slot. The source
        // renders raw-byte and other non-Unicode characters as octal escapes,
        // whose first glyph is '\\'.
        EmacsTextSlice::from_lisp_string(replacement)
            .decode_first()
            .map(|(character, _)| character.as_rust_char().unwrap_or('\\'))
            .map(|ch| self.advance_for_char(font_metrics, ch, face_metrics.char_width()))
            .unwrap_or_else(|| face_metrics.char_width().max(1.0))
    }

    pub(crate) fn display_replacement_stretch_source_char_width(
        &self,
        font_metrics: FrameFonts<'_>,
        source_char: char,
    ) -> f32 {
        self.advance_for_char(font_metrics, source_char, self.metrics().char_width())
    }

    pub(crate) fn complex_text_run_advance(
        &self,
        font_metrics: FrameFonts<'_>,
        resolver: &mut ComplexTextRunAdvanceResolver,
        text: EmacsTextSlice<'_>,
        byte_idx: usize,
        ch: char,
        is_cluster_continuation: bool,
    ) -> f32 {
        let mut policy = DisplayRowComplexTextRunAdvancePolicy::new(self, font_metrics);
        resolver.advance_for_char(text, byte_idx, ch, is_cluster_continuation, &mut policy)
    }

    pub(crate) fn text_run_measurement(
        &self,
        font_metrics: FrameFonts<'_>,
        text: &str,
    ) -> DisplayTextRunMeasurement {
        self.measurement.text_run_measurement(font_metrics, text)
    }
}

/// Complete realized face state needed to replay GNU's end-of-line `:extend`
/// fill. Keeping metrics with the paint identity prevents a later item from
/// supplying its face metrics after word-wrap rewinds to an earlier source
/// boundary.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayRowExtendFace {
    background: Color,
    face_id: FaceId,
    metrics: DisplayRowMeasuredFaceMetrics,
}

impl DisplayRowExtendFace {
    pub(crate) const fn new(
        background: Color,
        face_id: FaceId,
        metrics: DisplayRowMeasuredFaceMetrics,
    ) -> Self {
        Self {
            background,
            face_id,
            metrics,
        }
    }

    pub(crate) const fn background(self) -> Color {
        self.background
    }

    pub(crate) const fn face_id(self) -> FaceId {
        self.face_id
    }

    pub(crate) const fn metrics(self) -> DisplayRowMeasuredFaceMetrics {
        self.metrics
    }
}
