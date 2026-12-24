use std::cell::RefCell;
use std::sync::Arc;

use cosmic_text::FontSystem;
use neomacs_display_protocol::DesktopFontRenderOptions;
use neomacs_display_protocol::font::{FontBackendKind, ResolvedFontIdentity};
use neomacs_font_materializer::{FontFileCache, GlyphTextMetrics};

use super::super::{LayoutFontHandle, macos_round_advance_px};
use super::{ASCII_PRINTABLE, ascii_advances_from_glyph_metrics};
use crate::font::probe::{DeviceAsciiAdvances, FontPxMetrics};
use crate::font::resolver::FontResolver;
use crate::font_backend::CoreTextFaceCache;

#[derive(Default)]
pub(in super::super) struct PlatformFaceCache {
    coretext_faces: RefCell<CoreTextFaceCache>,
}

impl PlatformFaceCache {
    pub(in super::super) fn len(&mut self) -> usize {
        self.coretext_faces.get_mut().len()
    }

    pub(in super::super) fn clear(&mut self) {
        self.coretext_faces.get_mut().clear();
    }

    pub(in super::super) fn glyph_text_metrics(
        &mut self,
        _resolver: &FontResolver,
        _desktop_render_options: Option<DesktopFontRenderOptions>,
        identity: &ResolvedFontIdentity,
        font_size: f32,
        characters: &[u32],
    ) -> Result<Vec<Option<GlyphTextMetrics>>, String> {
        self.coretext_faces
            .get_mut()
            .glyph_text_metrics(identity, font_size, characters)
    }

    /// GNU `src/macfont.m:macfont_glyph_extents` (`1229-1310`) computes every
    /// CoreText glyph advance as an integer pixel (`lround`, with monospace
    /// multi-cell snapping via `macfont_monospace_width_multiplier`). Query the
    /// same `CoreTextFaceCache` used by `font_glyph_metrics_in_identity` so
    /// layout advances agree with opened-font metrics.
    pub(in super::super) fn direct_glyph_advance(
        &self,
        _resolver: &FontResolver,
        _desktop_render_options: Option<DesktopFontRenderOptions>,
        materialized: &LayoutFontHandle,
        ch: char,
    ) -> Option<f32> {
        if materialized.font.identity.backend != FontBackendKind::CoreText {
            return None;
        }
        self.coretext_faces
            .borrow_mut()
            .glyph_advance_for_char(
                &materialized.font.identity,
                materialized.font.pixel_size,
                ch,
            )
            .ok()
            .flatten()
    }

    pub(in super::super) fn refine_swash_glyph_advance(
        &self,
        resolver: &FontResolver,
        desktop_render_options: Option<DesktopFontRenderOptions>,
        materialized: &LayoutFontHandle,
        ch: char,
        swash_advance: f32,
    ) -> f32 {
        self.direct_glyph_advance(resolver, desktop_render_options, materialized, ch)
            .unwrap_or_else(|| macos_round_advance_px(swash_advance))
    }

    pub(in super::super) fn directwrite_glyph_advance(
        &mut self,
        _materialized: &LayoutFontHandle,
        _ch: char,
    ) -> Option<f32> {
        None
    }

    /// Batched ASCII (0..128) advance table from `CoreTextFaceCache` mirroring
    /// GNU `src/macfont.m:macfont_open` + `macfont_glyph_extents`.
    pub(in super::super) fn native_ascii_advances(
        &mut self,
        materialized: &LayoutFontHandle,
        font_size: f32,
    ) -> Option<[f32; 128]> {
        if materialized.font.identity.backend != FontBackendKind::CoreText {
            return None;
        }
        let measured = self
            .coretext_faces
            .get_mut()
            .glyph_text_metrics(
                &materialized.font.identity,
                materialized.font.pixel_size,
                &ASCII_PRINTABLE,
            )
            .ok()?;
        Some(ascii_advances_from_glyph_metrics(
            measured,
            materialized,
            macos_round_advance_px(font_size * 0.6),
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

pub(in super::super) fn round_shaped_ascii_advance(width: f32) -> f32 {
    macos_round_advance_px(width)
}
