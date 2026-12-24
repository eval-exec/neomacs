use neomacs_display_protocol::font::{FontBackendKind, FontVariationCoord, ResolvedFontIdentity};

/// Physical realization size, never a logical layout size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DeviceFontPixelSize(std::num::NonZeroU32);

impl DeviceFontPixelSize {
    pub(crate) fn new(device_pixels: u32) -> Result<Self, DeviceFontProbeError> {
        std::num::NonZeroU32::new(device_pixels)
            .map(Self)
            .ok_or(DeviceFontProbeError::InvalidSize)
    }

    pub(crate) const fn get(self) -> u32 {
        self.0.get()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FreeTypeFaceSelector(pub(crate) u32);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DeviceFontWeight {
    Default,
    Explicit(f32),
    LegacyBestEffort(f32),
}

std::cfg_select! {
    target_os = "linux" => {
        #[derive(Clone, Copy, Debug, Default)]
        struct PlatformRenderOptions(
            Option<neomacs_font_materializer::fontconfig::FontRenderOptions>,
        );

        impl PlatformRenderOptions {
            const fn some(
                options: neomacs_font_materializer::fontconfig::FontRenderOptions,
            ) -> Self {
                Self(Some(options))
            }

            const fn get(
                self,
            ) -> Option<neomacs_font_materializer::fontconfig::FontRenderOptions> {
                self.0
            }

            #[cfg(test)]
            const fn is_some(self) -> bool {
                self.0.is_some()
            }
        }
    }
    _ => {
        #[derive(Clone, Copy, Debug, Default)]
        struct PlatformRenderOptions;

        impl PlatformRenderOptions {
            #[cfg(test)]
            const fn is_some(self) -> bool {
                false
            }
        }
    }
}

/// Exact selected face and physical size for a native glyph measurement.
/// Construction refuses native backends and coordinates this probe cannot replay.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ExactDeviceFontRequest<'a> {
    pub(crate) file: &'a str,
    pub(crate) selector: FreeTypeFaceSelector,
    pub(crate) size: DeviceFontPixelSize,
    pub(crate) weight: DeviceFontWeight,
    options: PlatformRenderOptions,
}

#[derive(Clone, Copy)]
enum DeviceVariationPolicy {
    ExactGlyph,
    ExistingAsciiBestEffort,
}

impl<'a> ExactDeviceFontRequest<'a> {
    pub(crate) fn new(
        identity: &'a ResolvedFontIdentity,
        size: crate::font_backend::FontSelectionSize,
    ) -> Result<Self, DeviceFontProbeError> {
        Self::from_identity(identity, size, DeviceVariationPolicy::ExactGlyph)
    }

    /// Preserve the existing ASCII probe's weight-only, best-effort replay.
    pub(crate) fn for_ascii(
        identity: &'a ResolvedFontIdentity,
        size: crate::font_backend::FontSelectionSize,
    ) -> Result<Self, DeviceFontProbeError> {
        Self::from_identity(
            identity,
            size,
            DeviceVariationPolicy::ExistingAsciiBestEffort,
        )
    }

    #[cfg(target_os = "linux")]
    pub(crate) const fn from_raw(
        file: &'a str,
        selector: FreeTypeFaceSelector,
        size: DeviceFontPixelSize,
        weight: DeviceFontWeight,
    ) -> Self {
        Self {
            file,
            selector,
            size,
            weight,
            options: PlatformRenderOptions(None),
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn with_render_options(
        mut self,
        options: neomacs_font_materializer::fontconfig::FontRenderOptions,
    ) -> Self {
        self.options = PlatformRenderOptions::some(options);
        self
    }

    #[cfg(test)]
    pub(crate) const fn has_render_options(&self) -> bool {
        self.options.is_some()
    }

    #[cfg(target_os = "linux")]
    pub(super) const fn render_options(
        &self,
    ) -> Option<neomacs_font_materializer::fontconfig::FontRenderOptions> {
        self.options.get()
    }

    /// Resolve policy for this exact file, selector, physical size and weight.
    /// The system match supplies rendering options; it cannot replace the face.
    #[cfg(target_os = "linux")]
    pub(crate) fn system_render_policy(
        &self,
    ) -> neomacs_font_materializer::fontconfig::PolicyLookup {
        use neomacs_font_materializer::fontconfig::{FontconfigContext, PolicyLookup};
        let Some(context) = FontconfigContext::system() else {
            return PolicyLookup::Unavailable;
        };
        context.policy_for_file_with_weight(
            std::path::Path::new(self.file),
            self.selector.0,
            self.size.get() as f32,
            match self.weight {
                DeviceFontWeight::Default => None,
                DeviceFontWeight::Explicit(weight) | DeviceFontWeight::LegacyBestEffort(weight) => {
                    Some(weight)
                }
            },
        )
    }

    fn from_identity(
        identity: &'a ResolvedFontIdentity,
        size: crate::font_backend::FontSelectionSize,
        policy: DeviceVariationPolicy,
    ) -> Result<Self, DeviceFontProbeError> {
        let selector = identity
            .freetype_selector()
            .ok_or(DeviceFontProbeError::UnsupportedBackend(identity.backend))?;
        let file = identity
            .file_path
            .as_deref()
            .ok_or(DeviceFontProbeError::MissingFile)?;
        let mut weight = DeviceFontWeight::Default;
        for coordinate in identity.variation_coords.iter().copied() {
            if coordinate.tag() != u32::from_be_bytes(*b"wght") {
                match policy {
                    DeviceVariationPolicy::ExactGlyph => {
                        return Err(DeviceFontProbeError::UnsupportedVariation(coordinate));
                    }
                    DeviceVariationPolicy::ExistingAsciiBestEffort => continue,
                }
            }
            weight = match policy {
                DeviceVariationPolicy::ExactGlyph => DeviceFontWeight::Explicit(coordinate.value()),
                DeviceVariationPolicy::ExistingAsciiBestEffort => {
                    DeviceFontWeight::LegacyBestEffort(coordinate.value())
                }
            };
        }
        let size = DeviceFontPixelSize::new(size.rounded_device_px())?;
        Ok(Self {
            file,
            selector: FreeTypeFaceSelector(selector),
            size,
            weight,
            options: PlatformRenderOptions::default(),
        })
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug, thiserror::Error)]
pub(crate) enum LinuxDeviceProbeError {
    #[error("native glyph advance is outside the supported nonnegative pixel range")]
    InvalidAdvance,
    #[error("selected FreeType face selector cannot be represented on this target")]
    InvalidSelector,
    #[error("selected font has no usable weight variation axis")]
    UnavailableWeightAxis,
    #[error("selected font rendering policy is unavailable")]
    RenderOptionsUnavailable,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum DeviceFontProbeError {
    #[error("device glyph probe does not support backend {0:?}")]
    UnsupportedBackend(FontBackendKind),
    #[error("device glyph probe cannot replay coordinate {0:?}")]
    UnsupportedVariation(FontVariationCoord),
    #[error("selected font has no local file")]
    MissingFile,
    #[error("device font pixel size must be positive")]
    InvalidSize,
    #[cfg(target_os = "linux")]
    #[error(transparent)]
    Linux(#[from] LinuxDeviceProbeError),
    #[cfg(target_os = "linux")]
    #[error(transparent)]
    FreeType(#[from] freetype::Error),
}

/// One selected glyph's native advance, in the physical domain of its opened font.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DeviceGlyphAdvance {
    pub(crate) device_pixel_size: DeviceFontPixelSize,
    pub(crate) advance_px: i32,
}

impl DeviceGlyphAdvance {
    /// Zero is meaningful for combining marks and must not become a missing glyph.
    pub(crate) fn logical_advance(
        self,
        scale: neomacs_display_protocol::geometry::DeviceScale,
    ) -> f32 {
        self.advance_px as f32 / scale.get()
    }
}
