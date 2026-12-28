//! The files are 64x32 before orientation. `opaque`, `dpi144` and `rotated`
//! are red on the left and blue on the right. `alpha` is transparent on the
//! left and green on the right.

use super::*;

const OPAQUE: &[u8] = include_bytes!("../../../tests/fixtures/heic/opaque.heic");
const ALPHA: &[u8] = include_bytes!("../../../tests/fixtures/heic/alpha.heic");
const DPI_144: &[u8] = include_bytes!("../../../tests/fixtures/heic/dpi144.heic");
const ROTATED: &[u8] = include_bytes!("../../../tests/fixtures/heic/rotated.heic");
const TRUNCATED: &[u8] = include_bytes!("../../../tests/fixtures/heic/truncated.heic");

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

#[track_caller]
fn assert_near(image: &RgbaImage, (x, y): (u32, u32), expected: [u8; 4]) {
    let actual = image.get_pixel(x, y).0;
    assert!(
        actual
            .iter()
            .zip(expected)
            .all(|(actual, expected)| actual.abs_diff(expected) <= 12),
        "pixel at {x},{y} is {actual:?}, not {expected:?}"
    );
}

#[test]
fn signature_is_a_heif_brand() {
    assert!(has_signature(OPAQUE));
    assert!(has_signature(b"\0\0\0\x18ftypmif1"));
    assert!(!has_signature(b"\0\0\0\x18ftypisom"));
    assert!(!has_signature(b"\0\0\0\x18ftyp"));
    assert!(!has_signature(b""));
}

#[test]
fn decoded_size_is_the_probed_size() {
    for (data, size) in [
        (OPAQUE, (64, 32)),
        (ALPHA, (64, 32)),
        (DPI_144, (64, 32)),
        (ROTATED, (32, 64)),
    ] {
        assert_eq!(extent(data), Some(ImageNativeExtent::new(size.0, size.1)));
        assert_eq!(decode(data).expect("decodes").dimensions(), size);
    }
}

#[test]
fn file_size_is_the_size_of_its_bytes() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/heic");
    for (name, data) in [("opaque", OPAQUE), ("rotated", ROTATED)] {
        let path = fixtures.join(name).with_extension("heic");
        assert_eq!(file_extent(&path), extent(data));
    }
    assert_eq!(file_extent(&fixtures.join("missing.heic")), None);
}

#[test]
fn colors_are_srgb() {
    let image = decode(OPAQUE).expect("decodes");
    assert_near(&image, (8, 16), RED);
    assert_near(&image, (56, 16), BLUE);
}

#[test]
fn orientation_is_applied() {
    // Orientation 6 turns the stored image a quarter turn clockwise, so its
    // left side is at the top.
    let image = decode(ROTATED).expect("decodes");
    assert_near(&image, (16, 8), RED);
    assert_near(&image, (16, 56), BLUE);
}

#[test]
fn alpha_channel_is_kept() {
    let image = decode(ALPHA).expect("decodes");
    assert_eq!(image.get_pixel(8, 16)[3], 0);
    assert_near(&image, (56, 16), GREEN);
}

#[test]
fn broken_files_do_not_decode() {
    assert_eq!(decode(TRUNCATED), None);
    assert_eq!(decode(b"\0\0\0\x18ftypheic"), None);
    assert_eq!(decode(b"junk"), None);
}
