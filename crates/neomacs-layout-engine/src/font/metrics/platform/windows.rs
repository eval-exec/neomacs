use std::sync::Arc;

use cosmic_text::FontSystem;
use neomacs_display_protocol::DesktopFontRenderOptions;
use neomacs_display_protocol::font::{
    FontBackendKind, ResolvedFontIdentity, round_integer_advance_px,
};
use neomacs_font_materializer::{FontFileCache, GlyphTextMetrics};

use super::super::LayoutFontHandle;
use super::{ASCII_PRINTABLE, ascii_advances_from_glyph_metrics};
use crate::font::probe::{DeviceAsciiAdvances, FontPxMetrics};
use crate::font::resolver::FontResolver;
use crate::font_backend::DirectWriteFaceCache;

#[derive(Default)]
pub(in super::super) struct PlatformFaceCache {
    directwrite_faces: DirectWriteFaceCache,
}

impl PlatformFaceCache {
    pub(in super::super) fn len(&mut self) -> usize {
        self.directwrite_faces.len()
    }

    pub(in super::super) fn clear(&mut self) {
        self.directwrite_faces.clear();
    }

    pub(in super::super) fn glyph_text_metrics(
        &mut self,
        _resolver: &FontResolver,
        _desktop_render_options: Option<DesktopFontRenderOptions>,
        identity: &ResolvedFontIdentity,
        font_size: f32,
        characters: &[u32],
    ) -> Result<Vec<Option<GlyphTextMetrics>>, String> {
        self.directwrite_faces
            .glyph_text_metrics(identity, font_size, characters)
    }

    pub(in super::super) fn direct_glyph_advance(
        &self,
        _resolver: &FontResolver,
        _desktop_render_options: Option<DesktopFontRenderOptions>,
        _materialized: &LayoutFontHandle,
        _ch: char,
    ) -> Option<f32> {
        None
    }

    /// GNU `w32font_text_extents` prefers `w32_dwrite_text_extents`. The value
    /// is already `round` of the unrounded DirectWrite advance, so layout must
    /// not pass it through the monospace cell snap.
    pub(in super::super) fn directwrite_glyph_advance(
        &mut self,
        materialized: &LayoutFontHandle,
        ch: char,
    ) -> Option<f32> {
        if materialized.font.identity.backend != FontBackendKind::DirectWrite {
            return None;
        }
        let measured = self
            .directwrite_faces
            .glyph_text_metrics(
                &materialized.font.identity,
                materialized.font.pixel_size,
                &[u32::from(ch)],
            )
            .ok()?;
        let advance = measured.first()?.as_ref()?.extents.advance_px;
        advance
            .is_finite()
            .then_some(advance)
            .filter(|advance| *advance >= 0.0)
    }

    /// Printable ASCII advances from the same DirectWrite face as
    /// [`Self::directwrite_glyph_advance`].
    pub(in super::super) fn native_ascii_advances(
        &mut self,
        materialized: &LayoutFontHandle,
        font_size: f32,
    ) -> Option<[f32; 128]> {
        if materialized.font.identity.backend != FontBackendKind::DirectWrite {
            return None;
        }
        let measured = self
            .directwrite_faces
            .glyph_text_metrics(
                &materialized.font.identity,
                materialized.font.pixel_size,
                &ASCII_PRINTABLE,
            )
            .ok()?;
        Some(ascii_advances_from_glyph_metrics(
            measured,
            materialized,
            round_integer_advance_px(font_size * 0.6),
        ))
    }
}

#[cfg(not(test))]
pub(in super::super) fn foundry_for_file(_file: &str) -> Option<String> {
    None
}

pub(in super::super) fn sync_resolver_desktop_render_options(
    _resolver: &mut FontResolver,
    _options: Option<DesktopFontRenderOptions>,
) {
}

pub(in super::super) fn prime_family_font_file(
    font_file_cache: &mut FontFileCache,
    font_system: &mut FontSystem,
    font_file_path: Option<&str>,
) {
    if let Some(path) = font_file_path {
        let _ = font_file_cache.prime_file(font_system, path);
    }
}

pub(in super::super) fn probe_font_px_metrics(
    _resolver: &FontResolver,
    _desktop_render_options: Option<DesktopFontRenderOptions>,
    file: &str,
    selector: u32,
    size: u32,
    weight: Option<f32>,
) -> Option<FontPxMetrics> {
    crate::font::probe::probe_font_px_metrics(file, selector, size, weight)
}

pub(in super::super) fn probe_opened_font_ascii_advances(
    _resolver: &FontResolver,
    _desktop_render_options: Option<DesktopFontRenderOptions>,
    _identity: &ResolvedFontIdentity,
    _metric_size: crate::font_backend::FontSelectionSize,
) -> Option<Arc<DeviceAsciiAdvances>> {
    None
}

/// DirectWrite rasterizes with its own rendering parameters; records carry no pattern policy.
pub(in super::super) fn face_raster_policy(
    _resolver: &FontResolver,
    _identity: &ResolvedFontIdentity,
    _size: crate::font_backend::FontSelectionSize,
) -> neomacs_display_protocol::FaceRasterPolicy {
    neomacs_display_protocol::FaceRasterPolicy::Unmatched
}
