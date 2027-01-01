//! WGPU renderer primitives shared by display backends.

// Renderer entry points and GPU-pipeline builders take many positional
// parameters (geometry, colors, atlas/pipeline handles); folding them into
// structs is a separate refactor, so this bulk category is allowed crate-wide.
#![allow(clippy::too_many_arguments)]

pub mod device_request;
pub mod dmabuf_validation;
pub mod external_buffer;
pub mod frame_post;
pub mod glyph_atlas;
#[cfg(feature = "video")]
mod gpu_frame_timing;
#[cfg(target_os = "macos")]
mod heic;
mod image_bands;
pub mod image_cache;
pub mod image_probe;
mod image_scale;
mod image_sequence;
pub mod media_budget;
pub mod native_presentation;
pub mod renderer;
pub mod shader_blob_cache;
pub mod shader_surface;
pub mod shader_surface_cache;
mod svg;
mod svg_animation;
#[cfg(test)]
#[path = "tests/texture_discipline_test.rs"]
mod texture_discipline_test;
pub mod tooltip_layout;
pub use image_bands::{BandPlacement, DecodedBand, RasterBand, RowRange, TextureRows};
pub use svg::SvgResourceContext;
pub mod vertex;
pub mod xbm;
pub mod xpm;

#[cfg(feature = "video")]
pub mod video_cache;

#[cfg(all(feature = "webview", target_os = "linux"))]
pub mod webview_cache;

#[cfg(all(feature = "webview", target_os = "linux"))]
mod submission_retirement;

#[cfg(all(
    any(feature = "video-dmabuf", feature = "webview"),
    target_os = "linux"
))]
pub mod vulkan_dmabuf;

pub use device_request::request_renderer_device;
#[cfg(target_os = "linux")]
pub use external_buffer::DmaBufBuffer;
pub use external_buffer::{BufferFormat, ExternalBuffer, PlatformBuffer, SharedMemoryBuffer};
#[cfg(target_os = "macos")]
pub use glyph_atlas::{AppKitTextRasterOptions, FontSmoothing, TextAntialias};
pub use glyph_atlas::{
    ComposedGlyphKey, GlyphAtlasHandle, GlyphKey, GlyphPixelKind, RasterizeResult, WgpuGlyphAtlas,
    allocator, pages, types,
};
pub use image_cache::{
    CachedImage, DecodedTerminal, FilledRows, ImageAdmissionTicket, ImageCache, ImageCacheEvent,
    ImageDecodeClient, ImageDecoder, ImageMetadata, ImageReconciliationEvent, ImageState,
    ImageUsageReconciliation,
};
pub use image_probe::{ImageProbeSource, admit, probe_image_layout};
pub use renderer::{
    BackdropBlurRegion, BackdropBlurStats, BackdropEpoch, BackdropSource, BudgetExceeded,
    CompileUrgency, CompositionRing, FrameRowDamage, FullFrameTexture, GpuBudget, GpuBudgetOwner,
    ModeLineChromePass, PaneBlit, PaneSource, RenderPipelineSet, RendererFrameEffects,
    RowDamageInfo, RowReuseStats, SnapshotId, SnapshotLease, SnapshotPool, SnapshotResources,
    SnapshotSize, UnpooledTexture, WgpuRenderer, WindowRowDamage, texture_bytes,
};
pub use shader_surface::{
    SURFACE_USER_UNIFORM_SLOTS, ShaderValidationError, SurfaceContract, SurfaceUniformInit,
    compose_surface_wgsl, validate_surface_wgsl,
};
pub use shader_surface_cache::{MAX_SURFACE_SIZE, ShaderSurfaceCache};
pub use tooltip_layout::TooltipLayout;
pub use vertex::{GlyphVertex, RectVertex, RoundedRectVertex, TextureVertex, Uniforms};
#[cfg(feature = "video")]
pub use video_cache::{CachedVideo, VideoCache, VideoRecoveryManifest, VideoState};
#[cfg(all(feature = "webview", target_os = "linux"))]
pub use webview_cache::{CachedWebView, WgpuWebViewCache};

/// Whether the WGPU backend has a concrete rendering path for a graphical
/// face feature.
///
/// Keep this match exhaustive: extending the shared capability domain should
/// fail this crate's build until the renderer makes an explicit decision.
pub const fn supports_graphical_face_attribute(
    attribute: neomacs_display_protocol::GraphicalFaceAttribute,
) -> bool {
    use neomacs_display_protocol::{GraphicalFaceAttribute, UnderlineStyle};

    match attribute {
        GraphicalFaceAttribute::Foreground
        | GraphicalFaceAttribute::Background
        | GraphicalFaceAttribute::DistantForeground
        | GraphicalFaceAttribute::Stipple
        | GraphicalFaceAttribute::Underline(
            UnderlineStyle::None
            | UnderlineStyle::Line
            | UnderlineStyle::Double
            | UnderlineStyle::Wave
            | UnderlineStyle::Dotted
            | UnderlineStyle::Dashed,
        )
        | GraphicalFaceAttribute::Overline
        | GraphicalFaceAttribute::StrikeThrough
        | GraphicalFaceAttribute::Box
        | GraphicalFaceAttribute::InverseVideo
        | GraphicalFaceAttribute::Extend => true,
    }
}

/// Re-exported effect configuration module for renderer internals and callers.
pub mod effect_config {
    pub use neomacs_display_protocol::effect_config::*;
}

/// Which GPU `NEOMACS_GPU` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuRequest {
    /// Unset (or unrecognised): the low-power GPU that drives the display.
    /// On Linux only the display GPUs' Vulkan drivers load, so a sleeping
    /// discrete GPU stays asleep.
    Default,
    /// `low` or `integrated`: as [`GpuRequest::Default`], and discrete
    /// adapters are skipped unless nothing else can present.
    Integrated,
    /// `high` or `discrete`: every driver loads and the discrete GPU ranks
    /// first.
    Discrete,
}

impl GpuRequest {
    /// Read `NEOMACS_GPU`.
    pub fn from_env() -> Self {
        let value = std::env::var("NEOMACS_GPU").ok();
        Self::parse(value.as_deref()).unwrap_or_else(|unrecognized| {
            tracing::warn!(
                value = unrecognized,
                "NEOMACS_GPU: unrecognized value (use low, integrated, high or discrete); \
                 using the default GPU"
            );
            Self::Default
        })
    }

    /// `Err` carries an unrecognised value.
    pub fn parse(value: Option<&str>) -> Result<Self, &str> {
        match value {
            None => Ok(Self::Default),
            Some("low" | "integrated") => Ok(Self::Integrated),
            Some("high" | "discrete") => Ok(Self::Discrete),
            Some(other) => Err(other),
        }
    }

    pub fn power_preference(self) -> wgpu::PowerPreference {
        match self {
            Self::Default | Self::Integrated => wgpu::PowerPreference::LowPower,
            Self::Discrete => wgpu::PowerPreference::HighPerformance,
        }
    }
}

/// GPU power preference from `NEOMACS_GPU` ([`GpuRequest`]).
pub fn gpu_power_preference() -> wgpu::PowerPreference {
    GpuRequest::from_env().power_preference()
}
