//! Unconstructible backend for targets without FreeType materialization (e.g. macOS).
//!
//! Wrapping [`std::convert::Infallible`] proves at compile time that neither
//! [`MaterializerBackend`] nor [`OpenedFace`] can be constructed on this target.

use crate::{
    FontCapability, FontFileAsset, FontMaterializationError, FontOpenRequest, FontReplay,
    GlyphTextExtents, GlyphTextMetrics, OpenedFont, RasterizedGlyph, ResolvedGlyphId,
};
use std::convert::Infallible;

#[derive(Clone)]
pub(crate) struct OpenedFace(Infallible);

impl OpenedFace {
    pub(crate) fn glyph_for_char(&self, _ch: char) -> Option<ResolvedGlyphId> {
        match self.0 {}
    }

    pub(crate) fn rasterize(
        &self,
        _glyph: ResolvedGlyphId,
        _device_scale: f32,
    ) -> Result<RasterizedGlyph, FontMaterializationError> {
        match self.0 {}
    }

    pub(crate) fn text_extents(
        &self,
        _glyph: ResolvedGlyphId,
        _device_scale: f32,
    ) -> Result<GlyphTextExtents, FontMaterializationError> {
        match self.0 {}
    }

    pub(crate) fn glyph_advance_px(
        &self,
        _glyph: ResolvedGlyphId,
        _device_scale: f32,
    ) -> Result<f32, FontMaterializationError> {
        match self.0 {}
    }
}

pub(crate) struct MaterializerBackend(Infallible);

impl MaterializerBackend {
    pub(crate) fn new() -> Result<Self, FontMaterializationError> {
        Err(FontMaterializationError::BackendUnavailable)
    }

    pub(crate) fn text_metrics_for_char(
        &self,
        _asset: &FontFileAsset,
        _requested_layout_px: f32,
        _device_scale: f32,
        _ch: char,
    ) -> Result<GlyphTextMetrics, FontMaterializationError> {
        match self.0 {}
    }

    pub(crate) fn open(
        &self,
        _request: FontOpenRequest<'_>,
    ) -> Result<OpenedFont, FontMaterializationError> {
        match self.0 {}
    }

    pub(crate) fn inspect(
        &self,
        _asset: &FontFileAsset,
    ) -> Result<FontCapability, FontMaterializationError> {
        match self.0 {}
    }

    pub(crate) fn reopen(
        &self,
        _request: FontOpenRequest<'_>,
        _replay: FontReplay,
    ) -> Result<OpenedFont, FontMaterializationError> {
        match self.0 {}
    }
}
