use std::cell::RefCell;
use std::sync::Arc;

use cosmic_text::FontSystem;
use neomacs_display_protocol::font::{ResolvedFontAdvance, ResolvedFontIdentity};
use neomacs_display_protocol::geometry::DeviceScale;
use neomacs_display_protocol::{DesktopFontRenderOptions, FaceRasterPolicy};
use neomacs_font_materializer::fontconfig::{FontRenderOptions, PolicyLookup};
use neomacs_font_materializer::{FontFileCache, GlyphTextMetrics};

use super::super::{FontMetricsService, LayoutFontHandle};
use crate::font::probe::{
    DeviceAsciiAdvances, DeviceFaceCache, DeviceFontProbeError, DeviceGlyphProbe,
    ExactDeviceFontRequest, FontPxMetrics, LinuxDeviceProbeError,
};
use crate::font::resolver::FontResolver;
use crate::font_backend::FontSelectionSize;

#[derive(Default)]
pub(in super::super) struct PlatformFaceCache {
    device_faces: RefCell<DeviceFaceCache>,
}

impl PlatformFaceCache {
    pub(in super::super) fn len(&mut self) -> usize {
        self.device_faces.get_mut().len()
    }

    pub(in super::super) fn clear(&mut self) {
        self.device_faces.get_mut().clear();
    }

    pub(in super::super) fn glyph_text_metrics(
        &mut self,
        resolver: &FontResolver,
        desktop_render_options: Option<DesktopFontRenderOptions>,
        identity: &ResolvedFontIdentity,
        font_size: f32,
        characters: &[u32],
    ) -> Result<Vec<Option<GlyphTextMetrics>>, String> {
        if !font_size.is_finite() || font_size <= 0.0 {
            return Err("opened font pixel size must be finite and positive".to_owned());
        }
        let scale = DeviceScale::ONE;
        let size = FontMetricsService::opened_font_metric_size(font_size);
        let request =
            ExactDeviceFontRequest::new(identity, size).map_err(|error| error.to_string())?;
        let options =
            exact_metric_render_options(resolver, desktop_render_options, identity, size, &request)
                .map_err(|error| error.to_string())?;
        self.device_faces
            .get_mut()
            .glyph_text_metrics(&request.with_render_options(options), characters, scale)
            .map_err(|error| error.to_string())
    }

    /// GNU `ftcrfont_glyph_extents` uses the opened identity-CTM metric for
    /// ordinary non-ASCII glyphs too. The existing character/cluster caches
    /// own the final answer. This service retains the sized native faces.
    #[cold]
    #[inline(never)]
    pub(in super::super) fn direct_glyph_advance(
        &self,
        resolver: &FontResolver,
        desktop_render_options: Option<DesktopFontRenderOptions>,
        materialized: &LayoutFontHandle,
        ch: char,
    ) -> Option<f32> {
        match materialized.font.glyph_advance {
            ResolvedFontAdvance::IntegerPerGlyph => {}
            ResolvedFontAdvance::FixedCell(_) | ResolvedFontAdvance::MonospaceCells(_) => {
                return None;
            }
        }
        let size = FontMetricsService::opened_font_metric_size(materialized.font.pixel_size);
        let measured =
            ExactDeviceFontRequest::new(&materialized.font.identity, size).and_then(|request| {
                let options = exact_metric_render_options(
                    resolver,
                    desktop_render_options,
                    &materialized.font.identity,
                    size,
                    &request,
                )?;
                self.device_faces
                    .borrow_mut()
                    .glyph_advance(&request.with_render_options(options), ch)
            });
        match measured {
            Ok(DeviceGlyphProbe::Present(advance)) => {
                Some(advance.logical_advance(DeviceScale::ONE))
            }
            Ok(DeviceGlyphProbe::MissingGlyph) => None,
            Err(error) => {
                tracing::debug!(
                    target: "font_boundary",
                    identity = %materialized.font.identity.stable_key,
                    character = %ch.escape_unicode(),
                    %error,
                    "exact device glyph probe refused; retaining the existing outline path"
                );
                None
            }
        }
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
pub(in super::super) fn foundry_for_file(file: &str) -> Option<String> {
    crate::font::fontconfig::foundry_for_file(file)
}

pub(in super::super) fn sync_resolver_desktop_render_options(
    resolver: &mut FontResolver,
    options: Option<DesktopFontRenderOptions>,
) {
    resolver.set_desktop_render_options(options);
}

/// Linux's native-filtered catalog already admits the approved collection
/// members. Loading the whole file here would reintroduce rejected siblings.
pub(in super::super) fn prime_family_font_file(
    _font_file_cache: &mut FontFileCache,
    _font_system: &mut FontSystem,
    _font_file_path: Option<&str>,
) {
}

pub(in super::super) fn probe_font_px_metrics(
    resolver: &FontResolver,
    desktop_render_options: Option<DesktopFontRenderOptions>,
    file: &str,
    selector: u32,
    size: u32,
    weight: Option<f32>,
) -> Option<FontPxMetrics> {
    crate::font::probe::probe_font_px_metrics_with_policy(file, selector, size, weight, |size| {
        resolver
            .render_options(file, selector, size as f32, weight)
            .map(|options| {
                crate::font::resolver::apply_desktop_font_render_options(
                    options,
                    desktop_render_options,
                )
            })
    })
}

pub(in super::super) fn probe_opened_font_ascii_advances(
    resolver: &FontResolver,
    desktop_render_options: Option<DesktopFontRenderOptions>,
    identity: &ResolvedFontIdentity,
    metric_size: FontSelectionSize,
) -> Option<Arc<DeviceAsciiAdvances>> {
    let request = ExactDeviceFontRequest::for_ascii(identity, metric_size).ok()?;
    let request = request.with_render_options(
        exact_metric_render_options(
            resolver,
            desktop_render_options,
            identity,
            metric_size,
            &request,
        )
        .ok()?,
    );
    crate::font::probe::probe_device_ascii_advances_for_request(&request)
        .ok()
        .map(Arc::new)
}

#[cfg(test)]
pub(in super::super) fn native_render_options(
    resolver: &FontResolver,
    desktop_render_options: Option<DesktopFontRenderOptions>,
    identity: &ResolvedFontIdentity,
    size: FontSelectionSize,
) -> Option<FontRenderOptions> {
    native_render_policy(resolver, identity, size)
        .ok()?
        .into_options()
        .map(|options| {
            crate::font::resolver::apply_desktop_font_render_options(
                options,
                desktop_render_options,
            )
        })
}

fn native_render_policy(
    resolver: &FontResolver,
    identity: &ResolvedFontIdentity,
    size: FontSelectionSize,
) -> Result<PolicyLookup, DeviceFontProbeError> {
    Ok(resolver.render_policy(
        identity
            .file_path
            .as_deref()
            .ok_or(DeviceFontProbeError::MissingFile)?,
        identity
            .freetype_selector()
            .ok_or(DeviceFontProbeError::UnsupportedBackend(identity.backend))?,
        size.rounded_device_px() as f32,
        identity
            .variation_coords
            .iter()
            .find(|coord| coord.tag() == u32::from_be_bytes(*b"wght"))
            .map(|coord| coord.value()),
    ))
}

/// The pattern policy one exact realization is measured with, before desktop
/// overrides. Only unavailable policy permits a system retry; a native
/// refusal remains final.
fn exact_pattern_render_options(
    resolver: &FontResolver,
    identity: &ResolvedFontIdentity,
    size: FontSelectionSize,
    request: &ExactDeviceFontRequest<'_>,
) -> Result<FontRenderOptions, DeviceFontProbeError> {
    match native_render_policy(resolver, identity, size)? {
        PolicyLookup::Provided(options) => Ok(options),
        PolicyLookup::Unavailable => match request.system_render_policy() {
            PolicyLookup::Provided(options) => Ok(options),
            PolicyLookup::Unavailable | PolicyLookup::Refused(_) => {
                Err(LinuxDeviceProbeError::RenderOptionsUnavailable.into())
            }
        },
        PolicyLookup::Refused(_) => Err(LinuxDeviceProbeError::RenderOptionsUnavailable.into()),
    }
}

/// The same exact realization and policy drive public glyph metrics and
/// ordinary layout advances; desktop overrides apply on top.
pub(in super::super) fn exact_metric_render_options(
    resolver: &FontResolver,
    desktop_render_options: Option<DesktopFontRenderOptions>,
    identity: &ResolvedFontIdentity,
    size: FontSelectionSize,
    request: &ExactDeviceFontRequest<'_>,
) -> Result<FontRenderOptions, DeviceFontProbeError> {
    Ok(crate::font::resolver::apply_desktop_font_render_options(
        exact_pattern_render_options(resolver, identity, size, request)?,
        desktop_render_options,
    ))
}

/// The policy an outline face's record carries to the renderer: the pattern
/// policy its ASCII advances are measured with, before the surface merge the
/// renderer applies itself.
pub(in super::super) fn face_raster_policy(
    resolver: &FontResolver,
    identity: &ResolvedFontIdentity,
    size: FontSelectionSize,
) -> FaceRasterPolicy {
    ExactDeviceFontRequest::for_ascii(identity, size)
        .ok()
        .and_then(|request| exact_pattern_render_options(resolver, identity, size, &request).ok())
        .and_then(FontRenderOptions::pattern_policy)
        .map_or(FaceRasterPolicy::Unmatched, FaceRasterPolicy::Fontconfig)
}
