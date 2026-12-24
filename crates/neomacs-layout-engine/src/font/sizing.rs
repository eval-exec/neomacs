//! Platform display rules for converting Emacs face heights to layout units.
//!
//! Font catalogs answer which font exists. They do not own frame DPI or the
//! conversion between GNU printer points, logical coordinates, and device
//! pixels. Keeping this module independent prevents X11 policy from leaking
//! into the CoreText and DirectWrite catalogs.

use neomacs_display_protocol::{DisplayObservation, Dpi, XServerKind};
use neovm_core::emacs_core::display_host::{
    FontOpeningSize, FrameFontSize, NonPositivePixelSize, PositiveFontScalar,
};
use neovm_core::face::{Face, FaceHeight};

pub use super::frame_metrics::GraphicFontSizePx;

/// GNU uses the printer's point rather than the desktop-publishing 72 DPI
/// point for its `POINT_TO_PIXEL` conversion (`src/font.h`).
pub const GNU_POINTS_PER_INCH: f64 = 72.27;

/// GNU's fallback when an X display provides no usable physical height.
pub const GNU_X11_FALLBACK_DPI: f32 = 100.0;

/// The size a Lisp font query opens, before backing scale.
///
/// GNU hands a pixel size of zero or less to the native driver unchanged
/// (`font_open_entity`, `src/font.c:2935-2985`); what it opens is the driver's
/// decision, so this type keeps that case distinct from an exact size rather
/// than substituting any one platform's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpeningPx {
    Exact(std::num::NonZeroU32),
    DriverChosen(NonPositivePixelSize),
}

impl OpeningPx {
    /// GNU `POINT_TO_PIXEL` can round a tiny point size to 0, which reaches
    /// the driver like an unsized request.
    fn from_layout_pixels(pixels: f32) -> Self {
        match std::num::NonZeroU32::new(pixels as u32) {
            Some(pixels) => Self::Exact(pixels),
            None => Self::DriverChosen(NonPositivePixelSize::ZERO),
        }
    }
}

/// Typed opening-size decision for a frame font specification.
///
/// Separates concrete positive logical pixel sizes (which undergo
/// `face-font-rescale-alist` scaling) from GNU's non-positive driver-chosen
/// opening (where scaling zero still yields zero and CoreText chooses its
/// default size).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FrameFontOpening {
    /// Open at a concrete logical pixel size (subject to `face-font-rescale-alist`).
    Sized(GraphicFontSizePx),
    /// Let the matched native font driver choose the size without rescaling.
    DriverChosen(NonPositivePixelSize),
}

/// The logical-coordinate rule selected by the active display frontend.
///
/// Device/backing scale is deliberately absent: it is applied later when a
/// realized logical size becomes a raster request.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum LogicalFontScale {
    /// GNU NS sets frame resolution to 72.27 so Emacs points map to Cocoa
    /// logical units before Retina backing scale is applied.
    GnuCocoaPoint,
    /// DirectWrite sizes are device-independent pixels at 96 logical DPI.
    WindowsDip,
    /// Neomacs's Wayland logical-coordinate policy, independently named so it
    /// cannot be confused with DirectWrite merely because both currently use
    /// 96 logical DPI.
    WaylandLogical,
    /// X11 uses the frame/display's effective Xft DPI.
    X11 { effective_dpi: f32 },
    /// Explicit frontend/test value.
    ExplicitDpi(f32),
}

impl LogicalFontScale {
    fn layout_dpi_f64(self) -> f64 {
        let dpi = match self {
            Self::GnuCocoaPoint => GNU_POINTS_PER_INCH,
            Self::WindowsDip | Self::WaylandLogical => 96.0,
            Self::X11 { effective_dpi } | Self::ExplicitDpi(effective_dpi) => {
                f64::from(effective_dpi)
            }
        };
        if dpi.is_finite() && dpi > 0.0 {
            dpi
        } else {
            96.0
        }
    }

    fn layout_dpi(self) -> f32 {
        self.layout_dpi_f64() as f32
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FontSizing {
    scale: LogicalFontScale,
}

/// Policy for converting native display observations into logical font scale.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum FrameFontScalePolicy {
    /// Preserve GNU X11 behavior except for reliably identified Xwayland,
    /// whose physical-size report is not a stable logical-DPI authority.
    Automatic,
    /// Follow GNU's X11 resource/geometry fallback for every X server.
    StrictGnu,
    /// Ignore display-reported font DPI.
    Explicit(Dpi),
}

/// Provenance of the logical font DPI in a resolved frame font rule.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum FrameFontScaleSource {
    ExplicitPolicy,
    DesktopTextSettings,
    XftResource,
    X11Geometry,
    GnuX11Fallback,
    XwaylandLogicalFallback,
    PlatformLogical,
}

/// A frame's logical font rule resolved before its native window exists.
///
/// Device/backing scale is intentionally absent. It becomes a known fact only
/// after winit realizes a particular window and remains frame-local.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedFrameFontScale {
    font_sizing: FontSizing,
    source: FrameFontScaleSource,
}

impl ResolvedFrameFontScale {
    #[must_use]
    pub const fn font_sizing(self) -> FontSizing {
        self.font_sizing
    }

    #[must_use]
    pub const fn source(self) -> FrameFontScaleSource {
        self.source
    }
}

/// Resolve native display facts without performing platform I/O.
///
/// An explicit Xft resource remains authoritative, matching GNU Emacs. In
/// automatic mode only a positively identified Xwayland server receives the
/// 96-DPI logical fallback; native and unknown X servers retain GNU's raw
/// geometry calculation, including unusual values used by remote displays.
#[must_use]
pub fn resolve_frame_font_scale(
    observation: DisplayObservation,
    policy: FrameFontScalePolicy,
) -> ResolvedFrameFontScale {
    if let FrameFontScalePolicy::Explicit(dpi) = policy {
        return ResolvedFrameFontScale {
            font_sizing: FontSizing::for_layout_dpi(dpi.get()),
            source: FrameFontScaleSource::ExplicitPolicy,
        };
    }

    match observation {
        DisplayObservation::X11(observation) => {
            let (dpi, source) = if let Some(dpi) = observation.xft_dpi() {
                (dpi.get(), FrameFontScaleSource::XftResource)
            } else if matches!(policy, FrameFontScalePolicy::Automatic)
                && matches!(observation.server(), XServerKind::Xwayland)
            {
                (96.0, FrameFontScaleSource::XwaylandLogicalFallback)
            } else if let Some(geometry) = observation.geometry() {
                (
                    geometry.height_px() as f32 * 25.4 / geometry.height_mm() as f32,
                    FrameFontScaleSource::X11Geometry,
                )
            } else {
                (GNU_X11_FALLBACK_DPI, FrameFontScaleSource::GnuX11Fallback)
            };
            ResolvedFrameFontScale {
                font_sizing: FontSizing::for_layout_dpi(dpi),
                source,
            }
        }
        DisplayObservation::Wayland => ResolvedFrameFontScale {
            font_sizing: FontSizing::wayland(),
            source: FrameFontScaleSource::PlatformLogical,
        },
        DisplayObservation::WaylandWithTextDpi(dpi) => ResolvedFrameFontScale {
            font_sizing: FontSizing::for_layout_dpi(dpi.get()),
            source: FrameFontScaleSource::DesktopTextSettings,
        },
        DisplayObservation::Cocoa => ResolvedFrameFontScale {
            font_sizing: FontSizing::gnu_cocoa(),
            source: FrameFontScaleSource::PlatformLogical,
        },
        DisplayObservation::Windows => ResolvedFrameFontScale {
            font_sizing: FontSizing::windows_dip(),
            source: FrameFontScaleSource::PlatformLogical,
        },
        _ => ResolvedFrameFontScale {
            font_sizing: FontSizing::logical(),
            source: FrameFontScaleSource::PlatformLogical,
        },
    }
}

impl FontSizing {
    pub const fn new(scale: LogicalFontScale) -> Self {
        Self { scale }
    }

    /// Compatibility constructor for X11 call sites. New GUI code should
    /// resolve a typed display observation through [`resolve_frame_font_scale`].
    /// This pure fallback deliberately performs no native display I/O.
    pub const fn gnu_x11_fallback() -> Self {
        Self::new(LogicalFontScale::X11 {
            effective_dpi: GNU_X11_FALLBACK_DPI,
        })
    }

    /// Compatibility name for the existing 96-DPI logical rule.
    pub const fn logical() -> Self {
        Self::new(LogicalFontScale::WaylandLogical)
    }

    pub const fn gnu_cocoa() -> Self {
        Self::new(LogicalFontScale::GnuCocoaPoint)
    }

    pub const fn windows_dip() -> Self {
        Self::new(LogicalFontScale::WindowsDip)
    }

    pub const fn wayland() -> Self {
        Self::new(LogicalFontScale::WaylandLogical)
    }

    pub const fn for_layout_dpi(layout_dpi: f32) -> Self {
        Self::new(LogicalFontScale::ExplicitDpi(layout_dpi))
    }

    pub fn native_gui() -> Self {
        std::cfg_select! {
            target_os = "macos" => Self::gnu_cocoa(),
            windows => Self::windows_dip(),
            target_os = "linux" => Self::gnu_x11_fallback(),
            _ => Self::logical(),
        }
    }

    pub fn layout_dpi(self) -> f32 {
        self.scale.layout_dpi()
    }

    pub fn face_height_to_layout_pixels(self, tenths: i32) -> f32 {
        points_to_layout_pixels(tenths as f32 / 10.0, self.layout_dpi())
    }

    pub fn font_size_px_for_face(self, face: &Face) -> f32 {
        self.font_size_px_for_face_height(face.height.as_ref())
    }

    /// [`Self::font_size_px_for_face`] from the face's height alone.
    pub fn font_size_px_for_face_height(
        self,
        height: Option<&neovm_core::emacs_core::eval::data::face::FaceHeight>,
    ) -> f32 {
        let default_font_size = self.face_height_to_layout_pixels(100);
        match height {
            Some(FaceHeight::Absolute(tenths)) => self.face_height_to_layout_pixels(*tenths),
            Some(FaceHeight::Relative(scale)) => default_font_size * (*scale as f32),
            None => default_font_size,
        }
    }

    /// Convert a typed frame-font request to the logical pixel size consumed
    /// by the native font selector. Pixel requests deliberately bypass DPI;
    /// point and relative requests use this frame's frontend policy.
    pub fn font_size_px_for_request(self, request: FrameFontSize) -> Option<GraphicFontSizePx> {
        let pixels = match request {
            FrameFontSize::Default => self.face_height_to_layout_pixels(100),
            FrameFontSize::Pixels(pixels) => pixels.get() as f32,
            FrameFontSize::Points(points) => {
                points_to_layout_pixels_f64(points.get(), self.scale.layout_dpi_f64())
            }
            FrameFontSize::Relative(scale) => {
                self.face_height_to_layout_pixels(100) * scale.get() as f32
            }
        };
        GraphicFontSizePx::new(pixels)
    }

    /// Resolve the opening decision for a frame font specification
    /// (`FrameFontSelection::FontSpecification`).
    ///
    /// GNU NS opens an unsized font specification at height 0, falls back to
    /// the frame's positive `fontsize` parameter (still 0 when absent or when
    /// it rounds to 0), and hands 0 directly to CoreText so the driver chooses
    /// its default size without rescaling (`font_open_by_spec`,
    /// `font_open_for_lface`, `macfont_open`). Rounding runs in `f64` against
    /// `layout_dpi_f64()` so `0.5` rounds to `1` on 72.27 DPI Cocoa just as in
    /// GNU's `POINT_TO_PIXEL`. Other frontends keep the default 10 pt height.
    pub fn font_specification_opening(
        self,
        size: FrameFontSize,
        frame_fontsize: Option<PositiveFontScalar>,
    ) -> Option<FrameFontOpening> {
        if size == FrameFontSize::Default && self.scale == LogicalFontScale::GnuCocoaPoint {
            return match frame_fontsize {
                Some(points) => {
                    let pixels =
                        points_to_layout_pixels_f64(points.get(), self.scale.layout_dpi_f64());
                    if !pixels.is_finite() {
                        return None;
                    }
                    match GraphicFontSizePx::new(pixels) {
                        Some(px) => Some(FrameFontOpening::Sized(px)),
                        None => Some(FrameFontOpening::DriverChosen(NonPositivePixelSize::ZERO)),
                    }
                }
                None => Some(FrameFontOpening::DriverChosen(NonPositivePixelSize::ZERO)),
            };
        }
        self.font_size_px_for_request(size)
            .map(FrameFontOpening::Sized)
    }

    /// Resolve a query's opening size without consulting the frame font or
    /// applying backing scale (GNU font.c font_pixel_size/font_open_entity).
    pub fn font_opening_size(self, size: FontOpeningSize) -> OpeningPx {
        match size {
            FontOpeningSize::DriverChosen(size) => OpeningPx::DriverChosen(size),
            FontOpeningSize::Pixels(pixels) => OpeningPx::Exact(pixels),
            FontOpeningSize::NamedDefault { frame_fontsize } => {
                let points = match self.scale {
                    // GNU NS opens an unsized name at height 0 and falls back
                    // to the frame's `fontsize`, which defaults to 0
                    // (`font_open_by_spec`, `font_open_for_lface`,
                    // `src/nsfns.m:1326-1328`): the driver then chooses.
                    LogicalFontScale::GnuCocoaPoint => match frame_fontsize {
                        Some(size) => size.get(),
                        None => return OpeningPx::DriverChosen(NonPositivePixelSize::ZERO),
                    },
                    LogicalFontScale::WindowsDip
                    | LogicalFontScale::WaylandLogical
                    | LogicalFontScale::X11 { .. }
                    | LogicalFontScale::ExplicitDpi(_) => 12.0,
                };
                // font_open_for_lface keeps the frame's fractional DPI.
                OpeningPx::from_layout_pixels(points_to_layout_pixels_f64(
                    points,
                    self.scale.layout_dpi_f64(),
                ))
            }
            FontOpeningSize::Points { size, dpi } => {
                OpeningPx::from_layout_pixels(points_to_layout_pixels_f64(
                    size.get(),
                    // font_pixel_size stores FRAME_RES in an integer first.
                    dpi.map(|dpi| f64::from(dpi.get()))
                        .unwrap_or_else(|| self.scale.layout_dpi_f64().trunc()),
                ))
            }
        }
    }

    /// GNU `Fopen_font` (`src/font.c:5257`): `POINT_TO_PIXEL(XFLOAT_DATA(size),
    /// FRAME_RES(f))` with `PT_PER_INCH = 72.27` (`src/font.h:563,572`), keeping
    /// the frame's floating-point `FRAME_RES(f)` (unlike `font_pixel_size`,
    /// which truncates `dpi` to `int` first) and C truncation toward zero before
    /// the caller's zero-to-120 rule.
    pub fn open_font_point_pixels(self, points: f64) -> Option<i64> {
        if !points.is_finite() {
            return None;
        }
        let dpi = self.scale.layout_dpi_f64();
        let pixels = (points * dpi / GNU_POINTS_PER_INCH + 0.5).trunc();
        if !pixels.is_finite() || pixels < i64::MIN as f64 || pixels > i64::MAX as f64 {
            return None;
        }
        Some(pixels as i64)
    }

    /// GNU `PIXEL_TO_POINT(pixel_size * 10, FRAME_RES(frame))` for one
    /// realized logical pixel size. This is the inverse representation stored
    /// in a Lisp face's absolute `:height` slot.
    pub fn face_height_tenths_for_layout_pixels(self, pixels: u32) -> i32 {
        let tenths = f64::from(pixels) * 10.0 * GNU_POINTS_PER_INCH / f64::from(self.layout_dpi());
        tenths.round().clamp(1.0, f64::from(i32::MAX)) as i32
    }
}

fn points_to_layout_pixels_f64(points: f64, dpi: f64) -> f32 {
    (points * dpi / GNU_POINTS_PER_INCH).round() as f32
}

pub fn points_to_layout_pixels(points: f32, dpi: f32) -> f32 {
    points_to_layout_pixels_f64(f64::from(points), f64::from(dpi))
}

/// GNU `font_pixel_size` for a float `:size` (`src/font.c`, `src/font.h`).
///
/// `dpi` is truncated to an integer first (`FRAME_RES` or `FONT_DPI_INDEX`
/// stored in an `int`). `POINT_TO_PIXEL` is `(points * dpi / 72.27 + 0.5)`
/// assigned to `int`, which truncates toward zero. This helper returns
/// `None` for a non-positive result. A true zero is not "keep the face":
/// `font_open_entity` increments from 0, and `fontset_entry_open_size` turns
/// that zero into 1 px. `font_find_for_lface`'s `pixel_size == 0` arm only
/// selects the entity.
pub fn font_pixel_size_from_points(points: f64, dpi: f64) -> Option<i64> {
    if !points.is_finite() || points <= 0.0 {
        return None;
    }
    let dpi = dpi.trunc();
    if !dpi.is_finite() || dpi <= 0.0 {
        return None;
    }
    let pixels = (points * dpi / GNU_POINTS_PER_INCH + 0.5).trunc();
    if pixels.is_finite() && pixels > 0.0 && pixels <= i64::MAX as f64 {
        Some(pixels as i64)
    } else {
        None
    }
}

/// Compatibility helper for GNU X11 callers.
pub fn points_to_gnu_x11_fallback_pixels(points: f32) -> f32 {
    points_to_layout_pixels(points, gnu_x11_fallback_dpi())
}

/// Compatibility helper for a face height in tenths of a point.
pub fn face_height_to_gnu_x11_fallback_pixels(tenths: i32) -> f32 {
    points_to_gnu_x11_fallback_pixels(tenths as f32 / 10.0)
}

pub const fn gnu_x11_fallback_dpi() -> f32 {
    GNU_X11_FALLBACK_DPI
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn fallback_frame_res_y(display_height_px: i32, display_height_mm: i32) -> f32 {
    if display_height_mm < 1 {
        GNU_X11_FALLBACK_DPI
    } else {
        display_height_px as f32 * 25.4 / display_height_mm as f32
    }
}

#[cfg(test)]
#[path = "sizing/tests/sizing_test.rs"]
mod tests;
