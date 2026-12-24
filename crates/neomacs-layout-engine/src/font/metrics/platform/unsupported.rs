use std::sync::Arc;

use cosmic_text::FontSystem;
use neomacs_display_protocol::DesktopFontRenderOptions;
use neomacs_display_protocol::font::ResolvedFontIdentity;
use neomacs_font_materializer::{FontFileCache, GlyphTextMetrics};

use super::super::LayoutFontHandle;
use crate::font::probe::{DeviceAsciiAdvances, FontPxMetrics};
use crate::font::resolver::FontResolver;

#[derive(Default)]
pub(in super::super) struct PlatformFaceCache;

impl PlatformFaceCache {
    pub(in super::super) fn len(&mut self) -> usize {
        0
    }

    pub(in super::super) fn clear(&mut self) {}

    pub(in super::super) fn glyph_text_metrics(
        &mut self,
        _resolver: &FontResolver,
        _desktop_render_options: Option<DesktopFontRenderOptions>,
        _identity: &ResolvedFontIdentity,
        _font_size: f32,
        _characters: &[u32],
    ) -> Result<Vec<Option<GlyphTextMetrics>>, String> {
        Err("this target has no exact opened-font glyph metric backend".to_owned())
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

    pub(in super::super) fn refine_swash_glyph_advance(
        &self,
        _resolver: &FontResolver,
        _desktop_render_options: Option<DesktopFontRenderOptions>,
        _materialized: &LayoutFontHandle,
        _ch: char,
        swash_advance: f32,
    ) -> f32 {
        swash_advance
    }

    pub(in super::super) fn directwrite_glyph_advance(
        &mut self,
        _materialized: &LayoutFontHandle,
        _ch: char,
    ) -> Option<f32> {
        None
    }

    pub(in super::super) fn native_ascii_advances(
        &mut self,
        _materialized: &LayoutFontHandle,
        _font_size: f32,
    ) -> Option<[f32; 128]> {
        None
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

pub(in super::super) const fn round_shaped_ascii_advance(width: f32) -> f32 {
    width
}
