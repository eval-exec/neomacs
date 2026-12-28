//! Header-only image geometry, for images whose pixels do not exist yet.
//!
//! Layout has to place a large image before its decode finishes: the encoded
//! header already carries the native extent that `:width`/`:max-*`, the frame
//! realization and `:rotation` are resolved against, and reading it costs a
//! bounded prefix of the file instead of the whole decode.
//!
//! The extent reported here is the extent the same source's full decode
//! reports, because both are the decoder's own dimensions (raster frames of an
//! animated source are composited to the same canvas the header names, and the
//! byte-oriented formats below read the same header fields their decoders do).
//! A pending layout built from it therefore cannot move when the pixels land —
//! which is the whole point: a layout that resolves late is survivable, a
//! layout that resolves *wrongly* is worse than waiting.
//!
//! Vector documents are deliberately absent. An SVG's intrinsic extent comes
//! from a document parse whose bounding-box fallback depends on resolved
//! resources and colors, so it is not a header and cannot be guaranteed to
//! agree with the rasterized result.

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use neomacs_display_protocol::{
    ImageFrameIndex, ImageIntrinsicExtent, ImageLayoutExtent, ImageNativeExtent, ImageRealization,
    ImageRotation, ImageSizeLimit, ImageSizeSpec, OversizedImage,
};

/// Encoded image to measure without decoding it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageProbeSource<'a> {
    /// A resolved filesystem path (preserving non-UTF-8 OS path bytes on Unix).
    File(&'a Path),
    /// Encoded bytes, as held by an image `:data` spec.
    Data(&'a [u8]),
}

/// Both TIFF header versions supported by the selected-directory decoder.
/// `image::guess_format` recognizes classic TIFF only, even though its TIFF
/// decoder supports BigTIFF too. Admission and decoding must share this gate.
pub(crate) fn has_tiff_signature(data: &[u8]) -> bool {
    data.get(..4)
        .is_some_and(|signature| matches!(signature, b"II*\0" | b"MM\0*" | b"II+\0" | b"MM\0+"))
}

/// GNU `check_image_size` (`src/image.c:1811-1836`) at the point this port can
/// ask it having allocated nothing.
///
/// The header read that resolves geometry carries the dimensions the bound is
/// compared against, so a source over `limit` is refused here — before the
/// decoder is asked for a pixel, and before it could allocate one. That is what
/// makes this the seam for the rule: GNU refuses inside each loader, against the
/// size it has just read from the file and before it creates an image, and this
/// is the same moment in this port's lifecycle.
///
/// `Ok(())` also covers a source this crate cannot measure — an SVG, whose
/// extent comes from a document parse whose result depends on resolved
/// resources. The only honest answer for an unknown extent is "not known to be
/// over the limit", so such a source is admitted here and left to the decoder.
/// GNU checks those after parsing them; this port has no post-parse check of its
/// own to make.
///
/// # Errors
///
/// Returns the measurement that exceeded the limit, as [`OversizedImage`].
pub fn admit(source: ImageProbeSource<'_>, limit: ImageSizeLimit) -> Result<(), OversizedImage> {
    admit_frame(source, ImageFrameIndex::new(0), limit)
}

/// Apply GNU's size bound to the selected TIFF directory before decoding it.
pub fn admit_frame(
    source: ImageProbeSource<'_>,
    frame: ImageFrameIndex,
    limit: ImageSizeLimit,
) -> Result<(), OversizedImage> {
    let Some(intrinsic) = probe_frame_intrinsic_extent(source, frame) else {
        return Ok(());
    };
    let native = intrinsic.native_ceiling();
    if limit.permits(native) {
        return Ok(());
    }
    Err(OversizedImage::new(native, limit))
}

/// Intrinsic (pre-realization) extent read from the encoded header alone.
///
/// `None` means the source carries no extent this crate can read without
/// decoding it; the caller keeps whatever placeholder it would have used.
pub(crate) fn probe_intrinsic_extent(source: ImageProbeSource<'_>) -> Option<ImageIntrinsicExtent> {
    // A decoder that panics on malformed input must not take the prober thread
    // down with it: one thread serves every image a session ever displays, and
    // a dead prober would silently leave every later image on its placeholder.
    catch_unwind(AssertUnwindSafe(|| match source {
        ImageProbeSource::File(path) => file_intrinsic_extent(path),
        ImageProbeSource::Data(data) => data_intrinsic_extent(data),
    }))
    .ok()
    .flatten()
}

fn probe_frame_intrinsic_extent(
    source: ImageProbeSource<'_>,
    frame: ImageFrameIndex,
) -> Option<ImageIntrinsicExtent> {
    if frame.is_first()
        && let Some(intrinsic) = probe_intrinsic_extent(source)
    {
        return Some(intrinsic);
    }
    // A readable TIFF page can have a corrupt next link which the generic
    // decoder rejects while opening its header. The selected-page adapter
    // isolates that link, and must still enforce admission before allocation.
    catch_unwind(AssertUnwindSafe(|| match source {
        ImageProbeSource::Data(data) => {
            if has_tiff_signature(data) {
                crate::image_sequence::probe_tiff_frame(data, frame).map(Into::into)
            } else {
                data_intrinsic_extent(data)
            }
        }
        ImageProbeSource::File(path) => {
            let mut reader = BufReader::new(File::open(path).ok()?);
            #[cfg(target_os = "macos")]
            if crate::heic::has_signature(reader.fill_buf().ok()?) {
                return file_intrinsic_extent(path);
            }
            if has_tiff_signature(reader.fill_buf().ok()?) {
                let data = std::fs::read(path).ok()?;
                crate::image_sequence::probe_tiff_frame(&data, frame).map(Into::into)
            } else {
                let mut decoder = image::ImageReader::new(reader);
                // Preserve ImageReader::open's extension fallback for formats
                // without a recognizable magic signature.
                if let Ok(format) = image::ImageFormat::from_path(path) {
                    decoder.set_format(format);
                }
                let (width, height) = decoder.with_guessed_format().ok()?.into_dimensions().ok()?;
                Some(ImageNativeExtent::new(width, height).into())
            }
        }
    }))
    .ok()
    .flatten()
}

/// Layout extent for `source` resolved from its encoded header alone.
///
/// The caller may place an image with this before any pixel exists. It must
/// equal the `layout` of the metadata the same request's full decode
/// publishes: both are [`ImageRealization::resolve_geometry`] over the same
/// native extent, so agreement reduces to the two extents being equal.
#[must_use]
pub fn probe_image_layout(
    source: ImageProbeSource<'_>,
    size: ImageSizeSpec,
    rotation: ImageRotation,
    realization: ImageRealization,
) -> Option<ImageLayoutExtent> {
    probe_image_layout_for_frame(source, ImageFrameIndex::new(0), size, rotation, realization)
}

/// Provisional geometry follows the same selected TIFF page as its decoder.
#[must_use]
pub fn probe_image_layout_for_frame(
    source: ImageProbeSource<'_>,
    frame: ImageFrameIndex,
    size: ImageSizeSpec,
    rotation: ImageRotation,
    realization: ImageRealization,
) -> Option<ImageLayoutExtent> {
    let intrinsic = probe_frame_intrinsic_extent(source, frame)?;
    Some(
        realization
            .resolve_geometry(size, intrinsic, rotation)
            .layout(),
    )
}

/// Raster formats read only their header. Animated sources composite to the
/// canvas the header names, so frame selection cannot change the extent.
fn file_intrinsic_extent(path: &Path) -> Option<ImageIntrinsicExtent> {
    let file = File::open(path).ok()?;
    let reader = BufReader::new(file);
    #[cfg(target_os = "macos")]
    let reader = {
        let mut reader = reader;
        if crate::heic::has_signature(reader.fill_buf().ok()?) {
            return crate::heic::extent(&std::fs::read(path).ok()?).map(Into::into);
        }
        reader
    };
    let dimensions = image::ImageReader::new(reader)
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    Some(ImageNativeExtent::new(dimensions.0, dimensions.1).into())
}

/// Raster headers, then the byte-oriented formats `image` cannot read at all.
fn data_intrinsic_extent(data: &[u8]) -> Option<ImageIntrinsicExtent> {
    #[cfg(target_os = "macos")]
    if crate::heic::has_signature(data) {
        return crate::heic::extent(data).map(Into::into);
    }
    let cursor = std::io::Cursor::new(data);
    if let Ok(dimensions) = image::ImageReader::new(BufReader::new(cursor))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
    {
        return Some(ImageNativeExtent::new(dimensions.0, dimensions.1).into());
    }

    // Fallback: try XPM header
    if let Some((width, height)) = crate::xpm::query_xpm_dimensions(data) {
        return Some(ImageNativeExtent::new(width, height).into());
    }

    // Fallback: try XBM header
    if let Some((width, height)) = crate::xbm::query_xbm_dimensions(data) {
        return Some(ImageNativeExtent::new(width, height).into());
    }

    None
}
