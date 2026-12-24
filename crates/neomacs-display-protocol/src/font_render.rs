//! Owned desktop font-opening preferences. DEFAULT retains the font pattern's
//! policy; no native settings or font handles cross this boundary.

#[derive(
    Clone, Copy, Debug, Default, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize,
)]
pub enum DesktopFontAntialias {
    #[default]
    Default,
    None,
    Grayscale,
    Subpixel,
}

#[derive(
    Clone, Copy, Debug, Default, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize,
)]
pub enum DesktopFontHinting {
    #[default]
    Default,
    None,
    Slight,
    Medium,
    Full,
}

#[derive(
    Clone, Copy, Debug, Default, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize,
)]
pub enum DesktopFontSubpixelOrder {
    #[default]
    Default,
    Rgb,
    Bgr,
    VRgb,
    VBgr,
}

#[derive(
    Clone, Copy, Debug, Default, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize,
)]
pub struct DesktopFontRenderOptions {
    pub antialias: DesktopFontAntialias,
    pub hinting: DesktopFontHinting,
    pub subpixel_order: DesktopFontSubpixelOrder,
}

/// Fontconfig `hintstyle` of one face's match pattern.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum PatternHintStyle {
    None,
    Slight,
    Medium,
    Full,
}

/// Fontconfig `rgba` of one face's match pattern, as far as rendering reads
/// it: RGB and BGR (and VRGB and VBGR) select the same LCD layout.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum PatternLcdLayout {
    /// `FC_RGBA_UNKNOWN`.
    Unknown,
    /// `FC_RGBA_RGB` or `FC_RGBA_BGR`.
    Horizontal,
    /// `FC_RGBA_VRGB` or `FC_RGBA_VBGR`.
    Vertical,
    /// `FC_RGBA_NONE`.
    None,
}

/// Fontconfig `lcdfilter` of one face's match pattern.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum PatternLcdFilter {
    None,
    Default,
    Light,
    Legacy,
}

/// One exact face's rendering policy as its Fontconfig match states it,
/// before any surface (desktop settings, Xft resources) merge. The surface
/// merge belongs to whoever draws: layout applies it for metrics, the
/// renderer for masks, each exactly once.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FontconfigPatternPolicy {
    pub hint_style: PatternHintStyle,
    pub antialias: bool,
    pub autohint: bool,
    pub lcd_layout: PatternLcdLayout,
    pub lcd_filter: PatternLcdFilter,
}

/// How a layout-resolved face's outlines are rasterized.
///
/// GNU opens a font once and draws with the options its match produced
/// (`ftcrfont_open` builds the cairo face from that match). Layout resolves
/// the same policy when it measures the face, so the record carries it and
/// the renderer never asks again.
#[derive(
    Clone, Copy, Debug, Default, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize,
)]
pub enum FaceRasterPolicy {
    /// The policy layout measured this face with (Linux Fontconfig).
    Fontconfig(FontconfigPatternPolicy),
    /// No pattern policy: a platform whose rasterizer owns its options
    /// (CoreText, DirectWrite), a bitmap replay, a face without an exact
    /// file, or a pattern Fontconfig refuses to replay. On Linux the outline
    /// is drawn by Swash, the same tables layout measured it with.
    #[default]
    Unmatched,
}
