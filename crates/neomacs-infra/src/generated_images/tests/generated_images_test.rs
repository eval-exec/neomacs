use super::*;

fn png_dimensions(bytes: &[u8]) -> (u32, u32) {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let reader = decoder.read_info().expect("valid PNG header");
    (reader.info().width, reader.info().height)
}

/// JPEG frame dimensions and whether the first SOF marker is progressive
/// (SOF2) or baseline (SOF0).
fn jpeg_frame(bytes: &[u8]) -> (u16, u16, bool) {
    assert_eq!(&bytes[..2], &[0xFF, 0xD8], "JPEG SOI marker");
    let mut at = 2usize;
    while at + 4 <= bytes.len() {
        assert_eq!(bytes[at], 0xFF, "marker prefix at {at}");
        while at < bytes.len() && bytes[at] == 0xFF {
            at += 1;
        }
        let marker = bytes[at];
        at += 1;
        if matches!(marker, 0xD8 | 0xD9) {
            continue;
        }
        let length = usize::from(u16::from_be_bytes([bytes[at], bytes[at + 1]]));
        if matches!(marker, 0xC0..=0xC2) {
            let height = u16::from_be_bytes([bytes[at + 3], bytes[at + 4]]);
            let width = u16::from_be_bytes([bytes[at + 5], bytes[at + 6]]);
            return (width, height, marker == 0xC2);
        }
        at += length;
    }
    panic!("JPEG has no SOF marker");
}

#[test]
fn generated_png_has_the_requested_dimensions_and_is_deterministic() {
    for (width, height) in [(1, 1), (37, 23), (64, 48)] {
        let spec = GeneratedImageSpec::new(width, height, GeneratedImageFormat::Png);
        let first = encode_generated_image(spec).expect("PNG encodes");
        let second = encode_generated_image(spec).expect("second PNG encodes");
        assert_eq!(first, second, "same spec must produce identical PNG bytes");
        assert_eq!(&first[..8], b"\x89PNG\r\n\x1a\n", "PNG signature");
        assert_eq!(png_dimensions(&first), (width, height));
    }
}

#[test]
fn generated_jpegs_have_the_requested_dimensions_and_scan_kind() {
    for (format, progressive) in [
        (GeneratedImageFormat::JpegBaseline, false),
        (GeneratedImageFormat::JpegProgressive, true),
    ] {
        let spec = GeneratedImageSpec::new(37, 23, format);
        let first = encode_generated_image(spec).expect("JPEG encodes");
        let second = encode_generated_image(spec).expect("second JPEG encodes");
        assert_eq!(first, second, "same spec must produce identical JPEG bytes");
        assert_eq!(jpeg_frame(&first), (37, 23, progressive));
    }
    assert!(
        encode_generated_image(GeneratedImageSpec::new(
            37,
            23,
            GeneratedImageFormat::JpegBaseline
        ))
        .expect("baseline encodes")
            != encode_generated_image(GeneratedImageSpec::new(
                37,
                23,
                GeneratedImageFormat::JpegProgressive
            ))
            .expect("progressive encodes"),
        "progressive and baseline encodings must not be identical"
    );
}

#[test]
fn pattern_depends_on_coordinates_and_seed() {
    let base = GeneratedImageSpec::new(16, 9, GeneratedImageFormat::Png);
    let seeded = base.with_seed(7);
    let base_bytes = encode_generated_image(base).expect("base encodes");
    let seeded_bytes = encode_generated_image(seeded).expect("seeded encodes");
    assert_ne!(base_bytes, seeded_bytes);
    assert_eq!(png_dimensions(&seeded_bytes), (16, 9));

    // A flat single-colour image would compress to a tiny payload with no
    // texture; the varying pattern must carry more than its header does.
    let pixels = generated_rgb_pixels(&base);
    let distinct: std::collections::HashSet<(u8, u8, u8)> = pixels
        .as_chunks::<3>()
        .0
        .iter()
        .map(|chunk| (chunk[0], chunk[1], chunk[2]))
        .collect();
    assert!(distinct.len() > 10, "pattern has low texture");
}

#[test]
fn write_generated_image_reports_the_written_bytes() {
    let temporary = tempfile::tempdir().expect("temporary directory");
    let spec = GeneratedImageSpec::new(19, 11, GeneratedImageFormat::Png);
    let path = temporary.path().join("generated.png");
    let summary = write_generated_image(&path, spec).expect("write generated PNG");
    let bytes = std::fs::read(&path).expect("read written image");
    assert_eq!(summary.width, 19);
    assert_eq!(summary.height, 11);
    assert_eq!(summary.format, GeneratedImageFormat::Png);
    assert_eq!(summary.size_bytes, bytes.len() as u64);
    assert_eq!(summary.sha256, sha256_hex(&bytes));
    assert_eq!(png_dimensions(&bytes), (19, 11));
}

#[test]
fn invalid_dimensions_are_rejected_before_allocating() {
    for (width, height) in [(0, 4), (4, 0), (0, 0)] {
        let error = encode_generated_image(GeneratedImageSpec::new(
            width,
            height,
            GeneratedImageFormat::Png,
        ))
        .expect_err("zero dimension must fail");
        assert!(
            matches!(error, GeneratedImageError::ZeroDimension { .. }),
            "{error}"
        );
    }
    for format in [
        GeneratedImageFormat::Png,
        GeneratedImageFormat::JpegBaseline,
        GeneratedImageFormat::JpegProgressive,
    ] {
        let error = encode_generated_image(GeneratedImageSpec::new(
            MAX_GENERATED_DIMENSION + 1,
            1,
            format,
        ))
        .expect_err("oversized dimension must fail");
        assert!(
            matches!(error, GeneratedImageError::DimensionTooLarge { .. }),
            "{error}"
        );
    }
}

#[test]
fn format_names_extensions_and_emacs_types_are_explicit() {
    for (format, name, extension, emacs_type) in [
        (GeneratedImageFormat::Png, "png", "png", "png"),
        (
            GeneratedImageFormat::JpegBaseline,
            "jpeg-baseline",
            "jpg",
            "jpeg",
        ),
        (
            GeneratedImageFormat::JpegProgressive,
            "jpeg-progressive",
            "jpg",
            "jpeg",
        ),
    ] {
        assert_eq!(format.name(), name);
        assert_eq!(format.extension(), extension);
        assert_eq!(format.emacs_type(), emacs_type);
    }
}
