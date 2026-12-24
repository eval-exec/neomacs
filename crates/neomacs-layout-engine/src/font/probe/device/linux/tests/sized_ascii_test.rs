#![expect(
    clippy::disallowed_methods,
    reason = "test font fixtures under scratch"
)]

use freetype::Library;
use freetype::face::LoadFlag;

use super::super::{device_advance_px, px_metrics};
use super::*;
use crate::font::probe::FontPxMetrics;

/// The per-call loop `probe_font_px_metrics` ran before records were shared.
fn legacy_px_metrics(
    face: &freetype::Face,
    pixel_size: u32,
    load_flags: LoadFlag,
) -> Option<FontPxMetrics> {
    face.set_pixel_sizes(pixel_size, pixel_size).ok()?;
    let mut max_width = 0i32;
    let mut space_width = 0i32;
    let mut average_width = 0i64;
    let mut n = 0i64;
    for c in 32u8..127 {
        if face.load_char(c as usize, load_flags).is_err()
            && face.load_glyph(0, load_flags).is_err()
        {
            continue;
        }
        let advance = face.glyph().advance().x;
        let this_width = ((advance + 32) >> 6) as i32;
        if this_width > 0 {
            max_width = max_width.max(this_width);
            if c == 32 {
                space_width = this_width;
            }
            average_width += this_width as i64;
            n += 1;
        }
    }
    if n > 0 {
        average_width /= n;
    }
    let size_metrics = face.size_metrics()?;
    let ascent = ((size_metrics.ascender + 32) >> 6) as i32;
    let descent = ((-size_metrics.descender + 32) >> 6) as i32;
    Some(FontPxMetrics {
        pixel_size,
        height: ascent + descent,
        ascent,
        descent,
        max_width,
        space_width,
        average_width: average_width as i32,
    })
}

/// The per-call loop `probe_device_ascii_advances_for_request` ran.
fn legacy_device_widths(face: &freetype::Face, pixel_size: u32, flags: LoadFlag) -> [i32; 128] {
    face.set_pixel_sizes(pixel_size, pixel_size).unwrap();
    let hinted = |glyph: u32| {
        face.load_glyph(glyph, flags).ok()?;
        let rounded = face.glyph().advance().x.checked_add(32)? >> 6;
        i32::try_from(rounded).ok().filter(|advance| *advance >= 0)
    };
    let mut widths = [0; 128];
    for byte in 32u8..127 {
        let glyph = face.get_char_index(usize::from(byte)).unwrap_or(0);
        if let Some(advance) = hinted(glyph).or_else(|| hinted(0)) {
            widths[usize::from(byte)] = advance;
        }
    }
    widths
}

fn derived_device_widths(record: &SizedAsciiRecord) -> [i32; 128] {
    let mut widths = [0; 128];
    for byte in PRINTABLE {
        if let Some(advance) =
            device_advance_px(record.printable(byte)).or_else(|| device_advance_px(record.notdef()))
        {
            widths[usize::from(byte)] = advance;
        }
    }
    widths
}

fn assert_record_reproduces_legacy(face: &freetype::Face, label: &str) {
    for flags in [
        LoadFlag::TARGET_NORMAL,
        LoadFlag::TARGET_LIGHT,
        LoadFlag::NO_HINTING,
    ] {
        for size in [6, 9, 13, 15, 20, 31] {
            face.set_pixel_sizes(size, size).unwrap();
            let record = SizedAsciiRecord::measure(face, flags);
            assert_eq!(
                px_metrics(&record, size),
                legacy_px_metrics(face, size, flags),
                "{label} px metrics at {size}px, {flags:?}"
            );
            assert_eq!(
                derived_device_widths(&record),
                legacy_device_widths(face, size, flags),
                "{label} device widths at {size}px, {flags:?}"
            );
        }
    }
}

/// One record answers both probes exactly as their own glyph loops did: for
/// monospaced and proportional faces, a variable font's default and a
/// replayed weight, and every hinting mode.
#[test]
fn records_reproduce_both_probes() {
    let library = Library::init().unwrap();
    let mono = neomacs_test_fonts::dejavu_2_37().mono_regular();
    let face = library.new_face(mono, 0).unwrap();
    assert_record_reproduces_legacy(&face, "DejaVu Sans Mono");

    let variable = neomacs_test_fonts::noto_sans_variable();
    let face = library.new_face(variable, 0).unwrap();
    assert_record_reproduces_legacy(&face, "Noto Sans");
    let mut bold = library.new_face(variable, 0).unwrap();
    super::super::apply_wght_axis(&library, &mut bold, 700.0);
    assert_record_reproduces_legacy(&bold, "Noto Sans 700");
}

/// Without a selected charmap, `FT_Load_Char` loads the character code as a
/// glyph index while `FT_Get_Char_Index` reports none, so the pixel-metric
/// probe and the device probe load different glyphs. A proportional face
/// gives those glyphs different advances.
#[test]
fn a_face_without_a_charmap_keeps_both_probes_apart() {
    let library = Library::init().unwrap();
    for file in [
        neomacs_test_fonts::dejavu_2_37().mono_regular(),
        neomacs_test_fonts::noto_sans_variable(),
    ] {
        let mut face = library.new_face(file, 0).unwrap();
        face.raw_mut().charmap = std::ptr::null_mut();
        assert_record_reproduces_legacy(&face, &format!("{} without a charmap", file.display()));
    }
}

fn device_widths(file: &str, size: u32) -> [i32; 128] {
    crate::font::probe::probe_device_ascii_advances(file, 0, size, None)
        .expect("device advances")
        .widths
}

/// The pixel-metric probe and the device probe at one size, and every repeat
/// of either, measure the face once.
#[test]
fn both_probes_and_repeats_share_one_measurement() {
    let file = neomacs_test_fonts::dejavu_2_37()
        .mono_regular()
        .to_str()
        .unwrap();
    let before = sized_ascii_measurements();
    let widths = device_widths(file, 14);
    let metrics = crate::font::probe::probe_font_px_metrics(file, 0, 14, None).expect("px metrics");
    for _ in 0..3 {
        assert_eq!(device_widths(file, 14), widths);
        assert_eq!(
            crate::font::probe::probe_font_px_metrics(file, 0, 14, None),
            Some(metrics)
        );
    }
    assert_eq!(sized_ascii_measurements() - before, 1);

    // Another size is another record.
    device_widths(file, 15);
    assert_eq!(sized_ascii_measurements() - before, 2);
}

/// A record is reused only while its file keeps its identity.
#[test]
fn a_rewritten_font_file_is_measured_again() {
    let scratch = neomacs_test_env::TestScratchDir::new("sized-ascii-font").expect("scratch");
    let path = scratch.join("face.ttf");
    let mono = neomacs_test_fonts::dejavu_2_37().mono_regular();
    let sans = neomacs_test_fonts::noto_sans_variable();
    std::fs::write(&path, std::fs::read(mono).unwrap()).unwrap();
    let file = path.to_str().unwrap();

    let before = sized_ascii_measurements();
    let mono_widths = device_widths(file, 14);
    assert_eq!(device_widths(file, 14), mono_widths);
    assert_eq!(sized_ascii_measurements() - before, 1);

    std::fs::write(&path, std::fs::read(sans).unwrap()).unwrap();
    let sans_widths = device_widths(file, 14);
    assert_eq!(sized_ascii_measurements() - before, 2);
    assert_ne!(
        sans_widths, mono_widths,
        "the rewritten file's own advances"
    );
    assert_eq!(sans_widths, device_widths(sans.to_str().unwrap(), 14));
}

/// A replayed weight is a different face: a variable font's default and its
/// bold instance keep their own records.
#[test]
fn replayed_weights_are_measured_apart() {
    let file = neomacs_test_fonts::noto_sans_variable();
    let library = Library::init().unwrap();
    let regular = library.new_face(file, 0).unwrap();
    let mut bold = library.new_face(file, 0).unwrap();
    super::super::apply_wght_axis(&library, &mut bold, 700.0);
    let file = file.to_str().unwrap();
    let probe = |weight| {
        crate::font::probe::probe_device_ascii_advances(file, 0, 14, weight)
            .expect("device advances")
            .widths
    };
    let flags = |weight: Option<f32>| {
        let request = super::super::super::request::ExactDeviceFontRequest::from_raw(
            file,
            super::super::super::request::FreeTypeFaceSelector(0),
            super::super::super::request::DeviceFontPixelSize::new(14).unwrap(),
            weight.map_or(
                DeviceFontWeight::Default,
                DeviceFontWeight::LegacyBestEffort,
            ),
        );
        super::super::device_load_flags(&request).expect("system policy")
    };
    let regular_widths = probe(None);
    let bold_widths = probe(Some(700.0));
    assert_eq!(
        regular_widths,
        legacy_device_widths(&regular, 14, flags(None))
    );
    assert_eq!(
        bold_widths,
        legacy_device_widths(&bold, 14, flags(Some(700.0)))
    );
    assert_ne!(regular_widths, bold_widths, "bold advances differ at 14px");
}
