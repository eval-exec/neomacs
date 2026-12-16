//! Deterministic raster images synthesized by code.
//!
//! Performance and compatibility fixtures need large, realistic image files
//! (multi-megapixel photos whose decode and rescale take measurable time), but
//! binary image fixtures must not be checked into the repository. Callers name
//! a dimension and an encoded format; this module fills an RGB buffer from a
//! fixed arithmetic pattern and encodes it with the same `png` and
//! `jpeg-encoder` versions the renderer tests use.
//!
//! Every pixel is a pure function of its coordinates, the image seed and the
//! dimensions, and both encoders are deterministic, so the same spec produces
//! byte-identical output on every host with the same locked crate versions.
//! The pattern mixes a horizontal/vertical gradient with a high-frequency
//! hash and a diagonal wave so the encoded file is neither trivially flat nor
//! incompressible: it exercises the same decode, filter and resample paths as
//! a real photo without shipping one.

use std::fs;
use std::io;
use std::path::Path;

use thiserror::Error;

use crate::inventory::sha256_hex;

/// JPEG quality used by both JPEG variants.
///
/// The renderer's own JPEG fixtures use 85: below the encoder's 90 default it
/// selects 2x2 chroma subsampling (4:2:0), the shape real camera files have.
pub const GENERATED_JPEG_QUALITY: u8 = 85;

/// Largest dimension either encoder accepts here.
///
/// JPEG stores dimensions as 16-bit fields; keeping the PNG arm under the same
/// bound makes the dimension validation one rule for every format.
pub const MAX_GENERATED_DIMENSION: u32 = u16::MAX as u32;

/// Encoded format of a generated image.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GeneratedImageFormat {
    /// An 8-bit RGB PNG.
    Png,
    /// An 8-bit RGB baseline JPEG (SOF0).
    JpegBaseline,
    /// An 8-bit RGB progressive JPEG (SOF2).
    JpegProgressive,
}

impl GeneratedImageFormat {
    /// File-name extension for this format.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::JpegBaseline | Self::JpegProgressive => "jpg",
        }
    }

    /// Stable name recorded in fixtures and provenance manifests.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::JpegBaseline => "jpeg-baseline",
            Self::JpegProgressive => "jpeg-progressive",
        }
    }

    /// Emacs image type symbol used in `(create-image ...)`.
    #[must_use]
    pub const fn emacs_type(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::JpegBaseline | Self::JpegProgressive => "jpeg",
        }
    }

    const fn is_progressive_jpeg(self) -> bool {
        matches!(self, Self::JpegProgressive)
    }
}

/// What image to generate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GeneratedImageSpec {
    pub width: u32,
    pub height: u32,
    pub format: GeneratedImageFormat,
    /// Multiplier mixed into the pixel pattern; distinct seeds give distinct
    /// pixels at the same dimensions.
    pub seed: u32,
}

impl GeneratedImageSpec {
    /// A spec with the default seed (`0`).
    #[must_use]
    pub const fn new(width: u32, height: u32, format: GeneratedImageFormat) -> Self {
        Self {
            width,
            height,
            format,
            seed: 0,
        }
    }

    /// Return this spec with a different pattern seed.
    #[must_use]
    pub const fn with_seed(mut self, seed: u32) -> Self {
        self.seed = seed;
        self
    }

    fn validate(self) -> Result<(), GeneratedImageError> {
        if self.width == 0 || self.height == 0 {
            return Err(GeneratedImageError::ZeroDimension {
                width: self.width,
                height: self.height,
            });
        }
        if self.width > MAX_GENERATED_DIMENSION || self.height > MAX_GENERATED_DIMENSION {
            return Err(GeneratedImageError::DimensionTooLarge {
                width: self.width,
                height: self.height,
                maximum: MAX_GENERATED_DIMENSION,
            });
        }
        let pixels = u64::from(self.width)
            .checked_mul(u64::from(self.height))
            .and_then(|count| count.checked_mul(3))
            .ok_or(GeneratedImageError::DimensionTooLarge {
                width: self.width,
                height: self.height,
                maximum: MAX_GENERATED_DIMENSION,
            })?;
        usize::try_from(pixels).map_err(|_| GeneratedImageError::DimensionTooLarge {
            width: self.width,
            height: self.height,
            maximum: MAX_GENERATED_DIMENSION,
        })?;
        Ok(())
    }
}

/// What was written to disk, for provenance and test assertions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GeneratedImageSummary {
    pub width: u32,
    pub height: u32,
    pub format: GeneratedImageFormat,
    /// Length of the encoded file in bytes.
    pub size_bytes: u64,
    /// Lowercase hex SHA-256 of the encoded bytes.
    pub sha256: String,
}

/// Why a generated image could not be produced.
#[derive(Debug, Error)]
pub enum GeneratedImageError {
    #[error("generated image dimensions must be nonzero, got {width}x{height}")]
    ZeroDimension { width: u32, height: u32 },
    #[error("generated image {width}x{height} exceeds the {maximum}-pixel dimension limit")]
    DimensionTooLarge {
        width: u32,
        height: u32,
        maximum: u32,
    },
    #[error("failed to encode generated {format} image: {message}")]
    Encode {
        format: &'static str,
        message: String,
    },
    #[error("failed to write generated image to {path}: {source}")]
    Write {
        path: String,
        #[source]
        source: io::Error,
    },
}

/// Encode one deterministic RGB image into memory.
pub fn encode_generated_image(spec: GeneratedImageSpec) -> Result<Vec<u8>, GeneratedImageError> {
    spec.validate()?;
    let pixels = generated_rgb_pixels(&spec);
    match spec.format {
        GeneratedImageFormat::Png => encode_png(spec, &pixels),
        GeneratedImageFormat::JpegBaseline | GeneratedImageFormat::JpegProgressive => {
            encode_jpeg(spec, &pixels)
        }
    }
}

/// Write one deterministic RGB image to `path`, returning its content summary.
pub fn write_generated_image(
    path: &Path,
    spec: GeneratedImageSpec,
) -> Result<GeneratedImageSummary, GeneratedImageError> {
    let bytes = encode_generated_image(spec)?;
    let summary = GeneratedImageSummary {
        width: spec.width,
        height: spec.height,
        format: spec.format,
        size_bytes: bytes.len() as u64,
        sha256: sha256_hex(&bytes),
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "Generated fixture input: writes a caller-provided fixture path, not a published artifact."
    )]
    fs::write(path, &bytes).map_err(|source| GeneratedImageError::Write {
        path: path.display().to_string(),
        source,
    })?;
    Ok(summary)
}

/// Deterministic RGB pixels for `spec`, row-major.
fn generated_rgb_pixels(spec: &GeneratedImageSpec) -> Vec<u8> {
    let width = spec.width;
    let height = spec.height;
    let seed = spec.seed;
    let capacity = width as usize * height as usize * 3;
    let mut pixels = Vec::with_capacity(capacity);
    let width_div = width.max(1);
    let height_div = height.max(1);
    for y in 0..height {
        let v = y.saturating_mul(255) / height_div;
        for x in 0..width {
            let u = x.saturating_mul(255) / width_div;
            // A cheap coordinate hash gives every pixel a distinct low-bit
            // texture: enough high-frequency detail that neither encoder sees
            // long runs of duplicate bytes, while staying cheap to generate.
            let mut mixed = x.wrapping_mul(0x9E37_79B1)
                ^ y.wrapping_mul(0x85EB_CA77)
                ^ seed.wrapping_mul(0xC2B2_AE3D);
            mixed ^= mixed >> 15;
            mixed = mixed.wrapping_mul(0x27D4_EB2D);
            mixed ^= mixed >> 13;
            let detail = mixed as u8;
            let wave = ((x + y * 3 + seed) & 0xFF) as u8;
            let r = ((u + u32::from(detail >> 3)) & 0xFF) as u8;
            let g = ((v + u32::from(wave >> 2)) & 0xFF) as u8;
            let b = (detail ^ wave).wrapping_add((x ^ y) as u8);
            pixels.extend_from_slice(&[r, g, b]);
        }
    }
    pixels
}

fn encode_png(spec: GeneratedImageSpec, pixels: &[u8]) -> Result<Vec<u8>, GeneratedImageError> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, spec.width, spec.height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        // Preparation runs once per perf invocation; `Fast` (fdeflate) keeps
        // multi-megapixel fixtures quick to synthesize while still producing a
        // realistic compressed PNG stream.
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder
            .write_header()
            .map_err(|error| GeneratedImageError::Encode {
                format: spec.format.name(),
                message: error.to_string(),
            })?;
        writer
            .write_image_data(pixels)
            .map_err(|error| GeneratedImageError::Encode {
                format: spec.format.name(),
                message: error.to_string(),
            })?;
        writer
            .finish()
            .map_err(|error| GeneratedImageError::Encode {
                format: spec.format.name(),
                message: error.to_string(),
            })?;
    }
    Ok(bytes)
}

fn encode_jpeg(spec: GeneratedImageSpec, pixels: &[u8]) -> Result<Vec<u8>, GeneratedImageError> {
    let mut bytes = Vec::new();
    let mut encoder = jpeg_encoder::Encoder::new(&mut bytes, GENERATED_JPEG_QUALITY);
    encoder.set_progressive(spec.format.is_progressive_jpeg());
    let width = u16::try_from(spec.width).map_err(|_| GeneratedImageError::DimensionTooLarge {
        width: spec.width,
        height: spec.height,
        maximum: MAX_GENERATED_DIMENSION,
    })?;
    let height =
        u16::try_from(spec.height).map_err(|_| GeneratedImageError::DimensionTooLarge {
            width: spec.width,
            height: spec.height,
            maximum: MAX_GENERATED_DIMENSION,
        })?;
    encoder
        .encode(pixels, width, height, jpeg_encoder::ColorType::Rgb)
        .map_err(|error| GeneratedImageError::Encode {
            format: spec.format.name(),
            message: error.to_string(),
        })?;
    Ok(bytes)
}

#[cfg(test)]
#[path = "generated_images/tests/generated_images_test.rs"]
mod tests;
