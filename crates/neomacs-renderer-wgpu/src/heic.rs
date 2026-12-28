//! HEIC decoding through ImageIO.
//!
//! GNU's NS build hands `heic` images to `NSImage` (`src/nsimage.m:151-204`,
//! `allocInitFromFile:` at 273-300): the size is the pixel size of the first
//! representation, after the orientation stored in the file, and the file's
//! resolution is ignored.

use std::path::Path;

use image::RgbaImage;
use neomacs_display_protocol::ImageNativeExtent;
use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType, CFURL, CGPoint,
    CGRect, CGSize,
};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo, kCGColorSpaceSRGB,
};
use objc2_image_io::{
    CGImageSource, kCGImagePropertyOrientation, kCGImagePropertyPixelHeight,
    kCGImagePropertyPixelWidth, kCGImageSourceCreateThumbnailFromImageAlways,
    kCGImageSourceCreateThumbnailWithTransform, kCGImageSourceThumbnailMaxPixelSize,
};

/// Whether DATA starts like a HEIF file, by the brands that GNU's
/// `image-type-header-regexps` (`lisp/image.el`) gives the type `heic`.
pub(crate) fn has_signature(data: &[u8]) -> bool {
    data.get(4..8) == Some(b"ftyp")
        && matches!(
            data.get(8..12),
            Some(
                b"heic"
                    | b"heix"
                    | b"hevc"
                    | b"heim"
                    | b"heis"
                    | b"hevm"
                    | b"hevs"
                    | b"mif1"
                    | b"msf1"
            )
        )
}

/// The size of the image as displayed, read from the file's metadata.
pub(crate) fn extent(data: &[u8]) -> Option<ImageNativeExtent> {
    let source = image_source(data)?;
    source_extent(&source)
}

/// The same for the file at PATH. ImageIO reads the metadata from the file
/// without loading the pictures.
pub(crate) fn file_extent(path: &Path) -> Option<ImageNativeExtent> {
    let url = CFURL::from_file_path(path)?;
    // SAFETY: no options are passed.
    let source = unsafe { CGImageSource::with_url(&url, None) }?;
    source_extent(&source)
}

/// Decode the primary image to straight sRGB pixels, oriented for display.
pub(crate) fn decode(data: &[u8]) -> Option<RgbaImage> {
    let source = image_source(data)?;
    let extent = source_extent(&source)?;
    // Reserve the destination RGBA buffer before asking ImageIO to materialize
    // a full-size oriented thumbnail, so oversized dimensions fail cleanly
    // without triggering an unnecessary ImageIO allocation.
    let pixels = allocate_rgba_buffer(extent)?;
    let image = oriented_image(&source, extent)?;
    draw(&image, pixels)
}

fn image_source(data: &[u8]) -> Option<CFRetained<CGImageSource>> {
    let data = CFData::from_bytes(data);
    // SAFETY: no options are passed.
    unsafe { CGImageSource::with_data(&data, None) }
}

fn source_extent(source: &CGImageSource) -> Option<ImageNativeExtent> {
    // SAFETY: no options are passed, and ImageIO's property dictionaries map
    // `CFString` keys to Core Foundation objects.
    let properties: CFRetained<CFDictionary<CFString, CFType>> = unsafe {
        CFRetained::cast_unchecked(source.properties_at_index(source.primary_image_index(), None)?)
    };
    let number = |key: &CFString| {
        properties
            .get(key)?
            .downcast_ref::<CFNumber>()?
            .as_i64()
            .and_then(|value| u32::try_from(value).ok())
    };
    // SAFETY: ImageIO initializes these constants before `main`.
    let (width, height, orientation) = unsafe {
        (
            number(kCGImagePropertyPixelWidth)?,
            number(kCGImagePropertyPixelHeight)?,
            number(kCGImagePropertyOrientation),
        )
    };
    // EXIF orientations 5 to 8 swap the axes.
    Some(if matches!(orientation, Some(5..=8)) {
        ImageNativeExtent::new(height, width)
    } else {
        ImageNativeExtent::new(width, height)
    })
}

/// The full-size image with the file's orientation applied. ImageIO applies
/// it only to thumbnails, so this asks for one as large as the image.
fn oriented_image(
    source: &CGImageSource,
    extent: ImageNativeExtent,
) -> Option<CFRetained<CGImage>> {
    let max_size = CFNumber::new_i64(i64::from(extent.width().max(extent.height())));
    let yes = CFBoolean::new(true);
    // SAFETY: the keys are ImageIO constants, and the values have the types
    // their documentation asks for.
    unsafe {
        let options = CFDictionary::<CFString, CFType>::from_slices(
            &[
                kCGImageSourceCreateThumbnailFromImageAlways,
                kCGImageSourceCreateThumbnailWithTransform,
                kCGImageSourceThumbnailMaxPixelSize,
            ],
            &[yes.as_ref(), yes.as_ref(), max_size.as_ref()],
        );
        source.thumbnail_at_index(source.primary_image_index(), Some(options.as_opaque()))
    }
}

fn allocate_rgba_buffer(extent: ImageNativeExtent) -> Option<RgbaImage> {
    let (width, height) = (
        usize::try_from(extent.width()).ok()?,
        usize::try_from(extent.height()).ok()?,
    );
    // `max-image-size` may be disabled, so the size can be more than there is
    // memory for. That must fail the image and not abort.
    let length = width.checked_mul(height)?.checked_mul(4)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(length).ok()?;
    bytes.resize(length, 0);
    RgbaImage::from_raw(extent.width(), extent.height(), bytes)
}

fn draw(image: &CGImage, mut pixels: RgbaImage) -> Option<RgbaImage> {
    let (width, height) = (
        usize::try_from(pixels.width()).ok()?,
        usize::try_from(pixels.height()).ok()?,
    );
    let bytes_per_row = width.checked_mul(4)?;
    // SAFETY: Core Graphics initializes this constant before `main`.
    let color_space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    // SAFETY: the buffer holds `height` rows of `width * 4` bytes and outlives
    // the context.
    let context = unsafe {
        CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(),
            width,
            height,
            8,
            bytes_per_row,
            Some(&color_space),
            CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0,
        )
    }?;
    let bounds = CGRect::new(
        CGPoint::new(0.0, 0.0),
        CGSize::new(f64::from(pixels.width()), f64::from(pixels.height())),
    );
    CGContext::draw_image(Some(&context), bounds, Some(image));
    drop(context);
    for pixel in pixels.pixels_mut() {
        let alpha = u32::from(pixel[3]);
        if alpha != 0 && alpha != 255 {
            for channel in &mut pixel.0[..3] {
                *channel = u8::try_from((u32::from(*channel) * 255 + alpha / 2) / alpha)
                    .unwrap_or(u8::MAX);
            }
        }
    }
    Some(pixels)
}

#[cfg(test)]
#[path = "heic/tests/heic_test.rs"]
mod tests;
