use super::*;
use cosmic_text::{FontSystem, SubpixelBin};
use objc2_core_foundation::CFData;

fn monaco() -> (std::sync::Arc<Font>, fontdb::FaceInfo) {
    let mut system = FontSystem::new();
    let id = system
        .db()
        .query(&fontdb::Query {
            families: &[fontdb::Family::Name("Monaco")],
            ..Default::default()
        })
        .expect("macOS supplies Monaco");
    let font = system.get_font(id, fontdb::Weight::NORMAL).unwrap();
    let info = system.db().face(id).unwrap().clone();
    (font, info)
}

fn key(font: &Font, ch: char, size: f32) -> CacheKey {
    CacheKey {
        font_id: font.id(),
        glyph_id: font.as_swash().charmap().map(ch),
        font_size_bits: size.to_bits(),
        x_bin: SubpixelBin::Zero,
        y_bin: SubpixelBin::Zero,
        font_weight: fontdb::Weight::NORMAL,
        flags: CacheKeyFlags::empty(),
    }
}

#[test]
fn macos_native_masks_preserve_baseline_scale_and_grayscale() {
    let (font, name) = monaco();
    let mut native = NativeRasterizer::default();
    for size in [16.0, 32.0] {
        for ch in ['t', 'H', 'm', 'i', '0', '9', 'g'] {
            let mask = native
                .rasterize(&font, &name, key(&font, ch, size), &[], FontSynthesis::None)
                .unwrap();
            assert_eq!(mask.content, RasterContent::Mask);
            assert_eq!(mask.data.len(), (mask.width * mask.height) as usize);
            assert!(mask.data.iter().any(|&a| a > 0));
            assert!(mask.data.iter().any(|&a| a > 0 && a < 255));
            assert!(mask.top > 0);
            assert!(mask.width < (size * 2.0) as u32);
            assert!(mask.height < (size * 2.0) as u32);
            // Bounds must describe ink, not transparent padding that would
            // make adjacent rows falsely report overlapping glyphs.
            let width = mask.width as usize;
            assert!(mask.data[..width].iter().any(|&a| a != 0));
            assert!(mask.data[mask.data.len() - width..].iter().any(|&a| a != 0));
            assert!(mask.data.chunks_exact(width).any(|row| row[0] != 0));
            assert!(mask.data.chunks_exact(width).any(|row| row[width - 1] != 0));
        }
    }
    assert_eq!(native.fonts.len(), 2, "reuse native fonts across glyphs");
    let small = native
        .rasterize(
            &font,
            &name,
            key(&font, 'H', 16.0),
            &[],
            FontSynthesis::None,
        )
        .unwrap();
    let large = native
        .rasterize(
            &font,
            &name,
            key(&font, 'H', 32.0),
            &[],
            FontSynthesis::None,
        )
        .unwrap();
    assert!((large.top - 2 * small.top).abs() <= 3);
    native.clear();
    assert!(native.fonts.is_empty());
    assert!(native.sources.is_empty());
    assert!(native.backing.is_empty());
}

/// The ink centroid in pen-relative pixels, with y increasing upwards from the
/// baseline (the same frame `RasterGlyphImage::left/top` describe).
fn ink_centroid(mask: &RasterGlyphImage) -> (f32, f32) {
    let width = mask.width as usize;
    let mut total = 0u64;
    let mut sum_x = 0u64;
    let mut sum_y = 0u64;
    for (row, pixels) in mask.data.chunks_exact(width).enumerate() {
        for (col, &coverage) in pixels.iter().enumerate() {
            let coverage = u64::from(coverage);
            total += coverage;
            sum_x += coverage * col as u64;
            sum_y += coverage * row as u64;
        }
    }
    assert!(total > 0, "centroid of an empty mask");
    let x = mask.left as f32 + sum_x as f32 / total as f32 + 0.5;
    let y = mask.top as f32 - (sum_y as f32 / total as f32 + 0.5);
    (x, y)
}

/// A y subpixel bin must move native ink in the same direction, and by the
/// same distance, as the Swash placement path it replaces. The two rasterizers
/// otherwise disagree by 2*y_bin; production currently snaps bins to Zero, so
/// only a direct comparison catches a regression here.
#[test]
fn macos_native_subpixel_placement_matches_swash() {
    let (font, name) = monaco();
    let mut native = NativeRasterizer::default();
    let mut scale_context = swash::scale::ScaleContext::new();
    let mut zero_native = None;
    let mut zero_swash = None;
    for bin in [
        SubpixelBin::Zero,
        SubpixelBin::One,
        SubpixelBin::Two,
        SubpixelBin::Three,
    ] {
        let mut request = key(&font, 'H', 32.0);
        request.y_bin = bin;
        let native_image = native
            .rasterize(&font, &name, request, &[], FontSynthesis::None)
            .unwrap();
        let mut scaler = scale_context
            .builder(font.as_swash())
            .size(32.0)
            .hint(true)
            .build();
        let swash_image = swash::scale::Render::new(&[swash::scale::Source::Outline])
            .format(swash::zeno::Format::Alpha)
            .offset(swash::zeno::Vector::new(0.0, bin.as_float()))
            .render(&mut scaler, request.glyph_id)
            .map(RasterGlyphImage::from_swash)
            .expect("Monaco H has an outline");
        let (_, native_y) = ink_centroid(&native_image);
        let (_, swash_y) = ink_centroid(&swash_image);
        if bin == SubpixelBin::Zero {
            zero_native = Some(native_y);
            zero_swash = Some(swash_y);
            continue;
        }
        let native_shift = native_y - zero_native.expect("zero bin runs first");
        let swash_shift = swash_y - zero_swash.expect("zero bin runs first");
        assert!(
            native_shift.abs() > 0.05,
            "{bin:?}: native ink did not move"
        );
        assert!(
            (native_shift - swash_shift).abs() < 0.35,
            "{bin:?}: native shift {native_shift} vs Swash shift {swash_shift}"
        );
    }
    let (zero_native, zero_swash) = (zero_native.unwrap(), zero_swash.unwrap());
    assert!(
        (zero_native - zero_swash).abs() < 1.0,
        "zero-bin baseline differs: native {zero_native} vs Swash {zero_swash}"
    );
}

/// One backing-file copy serves every raster size, and the atlas keeps one
/// exact face per font id.
#[test]
fn macos_native_shares_one_backing_copy_across_sizes() {
    let (font, info) = monaco();
    let file = BackingKey::from_source(&info.source, font.data());
    let mut native = NativeRasterizer::default();
    let small = native
        .rasterize(
            &font,
            &info,
            key(&font, 'H', 16.0),
            &[],
            FontSynthesis::None,
        )
        .unwrap();
    assert!(!small.data.is_empty());
    let first = &*native.backing[&file][0] as *const CFData;
    // Zero-copy invariant: CoreFoundation views the mmap/font slice directly
    // rather than duplicating the font file onto the heap.
    assert_eq!(
        unsafe { native.backing[&file][0].as_bytes_unchecked().as_ptr() },
        font.data().as_ptr(),
        "CFData backing must reference font bytes directly without copying"
    );
    let large = native
        .rasterize(
            &font,
            &info,
            key(&font, 'H', 32.0),
            &[],
            FontSynthesis::None,
        )
        .unwrap();
    assert!(!large.data.is_empty());
    assert_eq!(native.sources.len(), 1, "one exact face per font id");
    assert_eq!(native.fonts.len(), 2, "one physical-size font per size");
    assert_eq!(native.backing.len(), 1, "one backing per file");
    assert_eq!(native.backing[&file].len(), 1);
    assert_eq!(
        &*native.backing[&file][0] as *const CFData, first,
        "the same CFData is reused across sizes"
    );
}

#[test]
fn macos_native_zero_copy_cfdata_releases_arc_font_on_drop() {
    let (font, _info) = monaco();
    let baseline = std::sync::Arc::strong_count(&font);
    let cfdata = cfdata_no_copy_from_font(&font).expect("zero-copy CFData");
    assert_eq!(
        unsafe { cfdata.as_bytes_unchecked().as_ptr() },
        font.data().as_ptr(),
        "CFData must point directly into the font's existing backing"
    );
    assert_eq!(
        std::sync::Arc::strong_count(&font),
        baseline + 1,
        "CFAllocator must retain one Arc<Font> while CFData is alive"
    );
    drop(cfdata);
    assert_eq!(
        std::sync::Arc::strong_count(&font),
        baseline,
        "dropping CFData must release its retained Arc<Font>"
    );
}

#[test]
fn macos_native_replay_never_substitutes_a_different_font() {
    let (font, info) = monaco();
    let data = cfdata_no_copy_from_font(&font).expect("zero-copy CFData");
    assert!(open_exact_font(&data, "Not-The-Selected-Font", 16.0).is_none());
    let opened = open_exact_font(&data, &info.post_script_name, 16.0).unwrap();
    assert_eq!(
        unsafe { opened.post_script_name() }.to_string(),
        info.post_script_name
    );
    let mut native = NativeRasterizer::default();
    let space = native
        .rasterize(
            &font,
            &info,
            key(&font, ' ', 16.0),
            &[],
            FontSynthesis::None,
        )
        .unwrap();
    assert!(space.data.is_empty());
    for size in [16.0, 32.0] {
        let mask = native
            .rasterize(
                &font,
                &info,
                key(&font, 't', size),
                &[],
                FontSynthesis::None,
            )
            .unwrap();
        assert!(mask.data.iter().any(|&coverage| coverage > 0));
        let sized = &native.fonts[&CoreTextFontKey {
            font_id: font.id(),
            font_size_bits: size.to_bits(),
            variations: Vec::new(),
        }];
        assert_eq!(
            unsafe { sized.ct_font.post_script_name() }.to_string(),
            info.post_script_name
        );
        assert_eq!(
            CGFont::post_script_name(Some(&sized.cg_font))
                .expect("cached CGFont must report a PostScript name")
                .to_string(),
            info.post_script_name
        );
    }
    let upright = native
        .rasterize(
            &font,
            &info,
            key(&font, 't', 16.0),
            &[],
            FontSynthesis::None,
        )
        .unwrap();
    let mut synthetic = key(&font, 't', 16.0);
    synthetic.flags = CacheKeyFlags::FAKE_ITALIC;
    let oblique = native
        .rasterize(&font, &info, synthetic, &[], FontSynthesis::None)
        .expect("FAKE_ITALIC must rasterize natively via CoreGraphics shear");
    assert_ne!(
        oblique.data, upright.data,
        "FAKE_ITALIC must shear the glyph rather than returning the upright mask"
    );
}

#[test]
fn macos_native_shares_backing_across_separately_pinned_collection_faces() {
    let mut system = FontSystem::new();
    let mut files = neomacs_font_materializer::FontFileCache::new();
    let mut native = NativeRasterizer::default();
    let mut fonts = Vec::new();
    // Load the first face before registering the second, as redisplay does
    // when another style from the same collection is first encountered.
    for index in [0, 1] {
        let pin = files
            .pin_exact_face(&mut system, "/System/Library/Fonts/Menlo.ttc", index)
            .unwrap();
        let id = pin.fontdb_id();
        let font = system.get_font(id, fontdb::Weight::NORMAL).unwrap();
        let info = system.db().face(id).unwrap().clone();
        let mask = native
            .rasterize(
                &font,
                &info,
                key(&font, 'H', 16.0),
                &[],
                FontSynthesis::None,
            )
            .unwrap();
        assert!(mask.data.iter().any(|&p| p > 0));
        assert_eq!(
            unsafe { native.sources[&id].as_ref().unwrap().post_script_name() }.to_string(),
            info.post_script_name,
            "backing reuse must preserve the selected collection member"
        );
        fonts.push(font);
    }
    assert_ne!(fonts[0].data().as_ptr(), fonts[1].data().as_ptr());
    assert_eq!(fonts[0].data(), fonts[1].data());
    assert_eq!(native.sources.len(), 2);
    assert_eq!(
        native.backing.len(),
        1,
        "one backing across independent mappings of the same file"
    );
    assert_eq!(native.backing.values().next().unwrap().len(), 1);
}

#[test]
fn macos_native_backing_compares_bytes_on_hash_collision() {
    let mut backing = FxHashMap::default();
    let key = BackingKey::MemoryHash(backing_hash(b"new"));
    // Force a collision with different, equally sized contents. A hash is
    // only an accelerator, never the authority for selecting font bytes.
    backing.insert(key.clone(), vec![CFData::from_bytes(b"old")]);
    let data = intern_memory_backing_bytes(&mut backing, b"new");
    assert_eq!(data.to_vec(), b"new");
    assert_eq!(backing[&key].len(), 2);
    let again = intern_memory_backing_bytes(&mut backing, &b"new".to_vec());
    assert!(std::ptr::eq(&*data, &*again));
    assert_eq!(backing[&key].len(), 2);
}

#[test]
fn macos_native_backing_distinguishes_equal_length_decoded_shared_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Simulate a compressed WOFF2 archive on disk whose decoded standalone
    // faces are stored via `Source::SharedFile(path, decoded_bytes)` with
    // equal decoded lengths and different contents.
    let archive_path = dir.path().join("collection.woff2");
    #[expect(clippy::disallowed_methods, reason = "test fixture under tempdir")]
    std::fs::write(&archive_path, b"wOF2-compressed").expect("write woff2 placeholder");
    let face_a = std::sync::Arc::new(b"decoded-sfnt-face-A!".to_vec());
    let face_b = std::sync::Arc::new(b"decoded-sfnt-face-B!".to_vec());
    assert_eq!(face_a.len(), face_b.len());

    let src_a = fontdb::Source::SharedFile(archive_path.clone(), face_a.clone());
    let src_b = fontdb::Source::SharedFile(archive_path, face_b.clone());
    let key_a = BackingKey::from_source(&src_a, &face_a);
    let key_b = BackingKey::from_source(&src_b, &face_b);
    assert!(matches!(key_a, BackingKey::MemoryHash(_)));
    assert!(matches!(key_b, BackingKey::MemoryHash(_)));
    assert_ne!(
        key_a, key_b,
        "decoded WOFF2 faces with the same path and equal length must not share a backing key"
    );
}

/// Inspect the same exact Monaco glyphs with Swash (upper row) and Core
/// Graphics (lower row), on dark and light backgrounds. This isolates native
/// smoothing from WGPU, font selection and layout. No screenshot permissions
/// or running editor are needed.
///
/// Writes to `$NEOMACS_FONT_PROBE_PNG` when set (for manual visual inspection)
/// and otherwise to a temporary PNG file verified by decode round-trip.
#[test]
fn macos_native_visual_probe() {
    let _temp_dir;
    let path = match std::env::var_os("NEOMACS_FONT_PROBE_PNG").filter(|v| !v.is_empty()) {
        Some(path) => std::path::PathBuf::from(path),
        None => {
            _temp_dir = tempfile::tempdir().expect("tempdir for macos visual probe");
            _temp_dir.path().join("macos-native-visual-probe.png")
        }
    };
    let (font, name) = monaco();
    let mut native = NativeRasterizer::default();
    let mut swash = swash::scale::ScaleContext::new();
    let mut sheet = image::RgbImage::new(1120, 240);
    for (i, pixel) in sheet.pixels_mut().enumerate() {
        *pixel = image::Rgb(if i / 1120 < 120 {
            [40, 44, 52]
        } else {
            [250, 250, 250]
        });
    }
    for (row, baseline) in [45, 100, 165, 220].into_iter().enumerate() {
        let mut pen = 20.0f32;
        let mut ink = 0u64;
        for ch in "Monaco Regular 16: t H m i 0123456789 gyp".chars() {
            let request = key(&font, ch, 32.0);
            let mask = if row % 2 == 1 {
                native
                    .rasterize(&font, &name, request, &[], FontSynthesis::None)
                    .unwrap()
            } else {
                let mut scaler = swash.builder(font.as_swash()).size(32.0).hint(true).build();
                let Some(mask) = swash::scale::Render::new(&[swash::scale::Source::Outline])
                    .format(swash::zeno::Format::Alpha)
                    .render(&mut scaler, request.glyph_id)
                else {
                    pen += font
                        .as_swash()
                        .glyph_metrics(&[])
                        .scale(32.0)
                        .advance_width(request.glyph_id);
                    continue;
                };
                RasterGlyphImage::from_swash(mask)
            };
            for y in 0..mask.height {
                for x in 0..mask.width {
                    let coverage = mask.data[(y * mask.width + x) as usize];
                    ink += u64::from(coverage);
                    let dx = pen.round() as i32 + mask.left + x as i32;
                    let dy = baseline - mask.top + y as i32;
                    if dx < 0 || dy < 0 || dx >= sheet.width() as i32 || dy >= sheet.height() as i32
                    {
                        continue;
                    }
                    let pixel = sheet.get_pixel_mut(dx as u32, dy as u32);
                    let fg = if row < 2 {
                        [190u16, 195, 205]
                    } else {
                        [40, 44, 52]
                    };
                    for (out, fg) in pixel.0.iter_mut().zip(fg) {
                        *out = ((u16::from(*out) * (255 - u16::from(coverage))
                            + fg * u16::from(coverage))
                            / 255) as u8;
                    }
                }
            }
            pen += font
                .as_swash()
                .glyph_metrics(&[])
                .scale(32.0)
                .advance_width(request.glyph_id);
        }
        assert!(
            ink > 0,
            "row {row} must render non-zero glyph coverage for Monaco"
        );
        eprintln!("row {row}: total coverage {ink}");
    }
    sheet.save(&path).expect("save macos visual probe PNG");
    let decoded = image::open(&path)
        .expect("decode saved macos visual probe PNG")
        .to_rgb8();
    assert_eq!(decoded.dimensions(), (1120, 240));
    assert_eq!(
        decoded.as_raw(),
        sheet.as_raw(),
        "saved PNG round-trip must preserve rendered Swash/Core Graphics rows"
    );
}

/// GNU draws ordinary text as dark glyphs on a light background with the
/// window context's default font smoothing. Core Graphics font smoothing is
/// contrast-dependent: extracting coverage from white-on-black inflates it by
/// roughly 20% at 1x and made Neomacs heavier than GNU. The production polarity
/// must stay dark-on-light; the inverse is rendered as a control.
#[test]
fn macos_native_masks_use_dark_on_light_smoothing() {
    let (font, name) = monaco();
    let mut native = NativeRasterizer::default();
    let text = "The quick brown fox jumps over the lazy dog.\n\
                (defun hello (x) \"doc\" (+ x 1)) ;; {}[]<>|&*\n\
                iIl1| oO0 rn m ,.;:'\"`~!@#$%^\n\
                Monaco 16: t H m i 0123456789 gyp\n";
    for size in [16.0f32, 32.0] {
        let mut default_ink = 0u64;
        let mut light_on_dark_ink = 0u64;
        for ch in text.chars().filter(|ch| *ch != '\n') {
            let request = key(&font, ch, size);
            default_ink += native
                .rasterize(&font, &name, request, &[], FontSynthesis::None)
                .expect("Monaco covers the comparison text")
                .data
                .iter()
                .map(|&coverage| u64::from(coverage))
                .sum::<u64>();
            light_on_dark_ink += native
                .rasterize_with_polarity(
                    &font,
                    &name,
                    request,
                    &[],
                    FontSynthesis::None,
                    MaskPolarity::LightOnDark,
                )
                .expect("Monaco covers the comparison text")
                .data
                .iter()
                .map(|&coverage| u64::from(coverage))
                .sum::<u64>();
        }
        assert!(
            default_ink < light_on_dark_ink,
            "size {size}: dark-on-light ink {default_ink} should stay below the \
             light-on-dark control {light_on_dark_ink}; the contrast-dependent \
             smoothing gamma must not be inverted"
        );
    }
}

#[test]
fn macos_native_rasterizes_variable_font_weights_and_synthetic_styles() {
    let mut system = FontSystem::new();
    let mut files = neomacs_font_materializer::FontFileCache::new();
    let pin = [
        "/System/Library/Fonts/SFNSMono.ttf",
        "/System/Library/Fonts/SFNS.ttf",
        "/System/Library/Fonts/Supplemental/Skia.ttf",
    ]
    .into_iter()
    .find_map(|path| files.pin_exact_face(&mut system, path, 0).ok())
    .expect("macOS supplies a variable font (SFNSMono / SFNS / Skia)");
    let var_id = pin.fontdb_id();
    let var_font = system.get_font(var_id, fontdb::Weight::NORMAL).unwrap();
    let var_name = system.db().face(var_id).unwrap().clone();
    assert!(
        var_font
            .as_swash()
            .variations()
            .find_by_tag(u32::from_be_bytes(*b"wght"))
            .is_some(),
        "pinned macOS variable font must declare a wght axis"
    );

    let mut native = NativeRasterizer::default();
    let ink = |mask: &RasterGlyphImage| -> u64 { mask.data.iter().map(|&p| u64::from(p)).sum() };

    let regular_key = key(&var_font, 'H', 24.0);
    let mut bold_key = regular_key;
    bold_key.font_weight = fontdb::Weight::BOLD;
    let mut oblique_key = regular_key;
    oblique_key.flags |= CacheKeyFlags::FAKE_ITALIC;

    let regular = native
        .rasterize(&var_font, &var_name, regular_key, &[], FontSynthesis::None)
        .expect("variable font regular must rasterize natively via CoreText");
    let bold = native
        .rasterize(&var_font, &var_name, bold_key, &[], FontSynthesis::None)
        .expect("variable font bold must rasterize natively via CoreText");
    let explicit_bold = native
        .rasterize(
            &var_font,
            &var_name,
            regular_key,
            &[FontVariationCoord::try_new(u32::from_be_bytes(*b"wght"), 700.0).unwrap()],
            FontSynthesis::None,
        )
        .expect("explicit wght=700 must rasterize natively via CoreText");
    let oblique = native
        .rasterize(&var_font, &var_name, oblique_key, &[], FontSynthesis::None)
        .expect("variable font FAKE_ITALIC must rasterize natively via CoreText");

    assert!(
        ink(&bold) > ink(&regular),
        "wght=700 ink ({}) must exceed wght=400 ({})",
        ink(&bold),
        ink(&regular)
    );
    assert_eq!(
        explicit_bold.data, bold.data,
        "explicit wght=700 must match CacheKey font_weight=BOLD"
    );
    assert_ne!(
        oblique.data, regular.data,
        "FAKE_ITALIC must shear the variable glyph"
    );
    assert!(
        oblique.width > regular.width,
        "oblique width ({}) must exceed upright ({})",
        oblique.width,
        regular.width
    );
    assert_eq!(
        native.fonts.len(),
        2,
        "regular (shared by oblique) and bold (shared by explicit wght=700) cache 2 CTFont instances"
    );

    // Synthetic bold on a variable face must suppress wght fallback so the base
    // master is stroked rather than double-bolded.
    let synth_bold_normal = native
        .rasterize(&var_font, &var_name, regular_key, &[], FontSynthesis::Bold)
        .expect("variable font synthetic bold at normal weight");
    let synth_bold_heavy = native
        .rasterize(&var_font, &var_name, bold_key, &[], FontSynthesis::Bold)
        .expect("variable font synthetic bold at bold weight");
    assert_eq!(
        synth_bold_normal.data, synth_bold_heavy.data,
        "FontSynthesis::Bold must not also move wght via CacheKey::font_weight"
    );

    // Static Monaco synthetic italic, bold, bold-italic, and descender shear.
    let (monaco_font, monaco_name) = monaco();
    let upright_key = key(&monaco_font, 'H', 24.0);
    let mut fake_italic_key = upright_key;
    fake_italic_key.flags |= CacheKeyFlags::FAKE_ITALIC;

    let upright = native
        .rasterize(
            &monaco_font,
            &monaco_name,
            upright_key,
            &[],
            FontSynthesis::None,
        )
        .expect("Monaco upright");
    let fake_italic = native
        .rasterize(
            &monaco_font,
            &monaco_name,
            fake_italic_key,
            &[],
            FontSynthesis::None,
        )
        .expect("Monaco FAKE_ITALIC");
    let synth_italic = native
        .rasterize(
            &monaco_font,
            &monaco_name,
            upright_key,
            &[],
            FontSynthesis::Italic,
        )
        .expect("Monaco FontSynthesis::Italic");
    let synth_bold = native
        .rasterize(
            &monaco_font,
            &monaco_name,
            upright_key,
            &[],
            FontSynthesis::Bold,
        )
        .expect("Monaco FontSynthesis::Bold");
    let synth_bold_italic = native
        .rasterize(
            &monaco_font,
            &monaco_name,
            upright_key,
            &[],
            FontSynthesis::BoldItalic,
        )
        .expect("Monaco FontSynthesis::BoldItalic");

    assert_eq!(
        fake_italic.data, synth_italic.data,
        "FAKE_ITALIC and FontSynthesis::Italic must produce identical oblique masks"
    );
    assert!(
        synth_italic.width > upright.width,
        "Monaco oblique width ({}) must exceed upright ({})",
        synth_italic.width,
        upright.width
    );
    assert!(
        ink(&synth_bold) > ink(&upright),
        "kCGTextFillStroke bold ink ({}) must exceed upright ({})",
        ink(&synth_bold),
        ink(&upright)
    );
    assert!(
        ink(&synth_bold_italic) > ink(&synth_italic),
        "BoldItalic ink ({}) must exceed Italic ({})",
        ink(&synth_bold_italic),
        ink(&synth_italic)
    );
    assert_ne!(synth_bold_italic.data, synth_bold.data);

    // Descender ('g') under oblique shear must not clip its left-shifted tail.
    let desc_upright = native
        .rasterize(
            &monaco_font,
            &monaco_name,
            key(&monaco_font, 'g', 24.0),
            &[],
            FontSynthesis::None,
        )
        .expect("Monaco 'g' upright");
    let desc_oblique = native
        .rasterize(
            &monaco_font,
            &monaco_name,
            key(&monaco_font, 'g', 24.0),
            &[],
            FontSynthesis::Italic,
        )
        .expect("Monaco 'g' oblique");
    assert!(
        desc_oblique.left <= desc_upright.left,
        "oblique descender left ({}) must extend at least as far left as upright ({})",
        desc_oblique.left,
        desc_upright.left
    );
}

/// GNU turns antialiasing off for the drawing context when `ns-antialias-text`
/// is nil (`src/macfont.m:2933` and `:3049`): every pixel is then either ink or
/// background.
#[test]
fn text_without_antialiasing_has_no_partial_coverage() {
    let (font, name) = monaco();
    let mut native = NativeRasterizer::default();
    let mut partial = |antialias| {
        let _ = native.set_antialias(antialias);
        ['m', 'g', 'O'].map(|ch| {
            let key = key(&font, ch, 24.0);
            let mask = native
                .rasterize(&font, &name, key, &[], FontSynthesis::None)
                .unwrap();
            assert!(mask.data.contains(&255));
            mask.data.iter().any(|&a| a > 0 && a < 255)
        })
    };
    assert_eq!(partial(TextAntialias::On), [true; 3]);
    assert_eq!(partial(TextAntialias::Off), [false; 3]);
    assert_eq!(partial(TextAntialias::On), [true; 3]);
}

/// GNU draws synthetic bold only for antialiased text (`src/macfont.m:3023`).
#[test]
fn text_without_antialiasing_has_no_synthetic_bold() {
    let (font, name) = monaco();
    let mut native = NativeRasterizer::default();
    assert_eq!(
        native.set_antialias(TextAntialias::Off),
        RasterOptionChange::Invalidated
    );
    let mut mask = |synthesis| {
        native
            .rasterize(&font, &name, key(&font, 'm', 24.0), &[], synthesis)
            .unwrap()
            .data
    };
    assert!(mask(FontSynthesis::None) == mask(FontSynthesis::Bold));
}

/// GNU enables CoreGraphics's thin font smoothing style (`16`) when
/// `ns-use-thin-smoothing` is non-nil (`src/macfont.m:3052-3056`), invalidates
/// cached glyph masks on toggle, and applies style `16` on the production
/// `NativeRasterizer::rasterize` CoreGraphics context.
#[test]
fn thin_font_smoothing_applies_style_16_and_invalidates_cache() {
    let (font, name) = monaco();
    let mut native = NativeRasterizer::default();
    assert_eq!(
        native.set_smoothing(FontSmoothing::Default),
        RasterOptionChange::Unchanged,
        "setting the already-active default smoothing must not invalidate"
    );
    let default_sum: u64 = ['m', 'g', 'O']
        .into_iter()
        .map(|ch| {
            native
                .rasterize(&font, &name, key(&font, ch, 24.0), &[], FontSynthesis::None)
                .unwrap()
                .data
                .into_iter()
                .map(u64::from)
                .sum::<u64>()
        })
        .sum();
    let default_style = native
        .last_observed_smoothing_style()
        .expect("CoreGraphics must export CGContextGetFontSmoothingStyle on macOS");
    assert_ne!(
        default_style,
        FontSmoothingStyle::THIN,
        "default smoothing must not configure thin style 16 on the production raster context"
    );

    assert_eq!(
        native.set_smoothing(FontSmoothing::Thin),
        RasterOptionChange::Invalidated,
        "switching to thin smoothing must invalidate cached masks"
    );
    assert_eq!(
        native.set_smoothing(FontSmoothing::Thin),
        RasterOptionChange::Unchanged,
        "re-applying thin smoothing must not invalidate again"
    );
    let thin_sum: u64 = ['m', 'g', 'O']
        .into_iter()
        .map(|ch| {
            native
                .rasterize(&font, &name, key(&font, ch, 24.0), &[], FontSynthesis::None)
                .unwrap()
                .data
                .into_iter()
                .map(u64::from)
                .sum::<u64>()
        })
        .sum();
    assert_eq!(
        native.last_observed_smoothing_style(),
        Some(FontSmoothingStyle::THIN),
        "production rasterization path must apply style 16 when FontSmoothing::Thin is active"
    );
    assert!(
        thin_sum > 0 && thin_sum <= default_sum,
        "expected thin smoothing coverage ({thin_sum}) to be non-empty and no thicker than default ({default_sum})"
    );

    assert_eq!(
        native.set_smoothing(FontSmoothing::Default),
        RasterOptionChange::Invalidated
    );
    let _ = native
        .rasterize(
            &font,
            &name,
            key(&font, 'm', 24.0),
            &[],
            FontSynthesis::None,
        )
        .unwrap();
    assert_eq!(
        native.last_observed_smoothing_style(),
        Some(default_style),
        "switching back to FontSmoothing::Default must restore default context smoothing style"
    );
}

#[test]
fn raster_scratch_reuses_normal_capacity_and_shrinks_after_oversized_glyph() {
    let (font, name) = monaco();
    let mut native = NativeRasterizer::default();

    // Ordinary glyph warms reusable scratch buffers.
    let small = native
        .rasterize(
            &font,
            &name,
            key(&font, 'W', 24.0),
            &[],
            FontSynthesis::None,
        )
        .expect("ordinary glyph");
    assert!(small.width > 0 && small.height > 0);
    let (warm_px_cap, warm_mask_cap) = native.scratch.capacities();
    assert!(warm_px_cap > 0 && warm_px_cap <= MAX_RETAINED_SCRATCH_PIXEL_BYTES);
    assert!(warm_mask_cap > 0 && warm_mask_cap <= MAX_RETAINED_SCRATCH_MASK_BYTES);

    // Oversized glyph (>256 KiB RGBA) must still render cleanly and shrink the
    // retained scratch buffers back down afterward instead of pinning megabytes.
    let huge = native
        .rasterize(
            &font,
            &name,
            key(&font, 'W', 400.0),
            &[],
            FontSynthesis::None,
        )
        .expect("oversized glyph");
    assert!(huge.width > 100 && huge.height > 100);
    let (post_px_cap, post_mask_cap) = native.scratch.capacities();
    assert!(
        post_px_cap <= MAX_RETAINED_SCRATCH_PIXEL_BYTES,
        "oversized glyph must not pin pixel scratch capacity ({post_px_cap} > {MAX_RETAINED_SCRATCH_PIXEL_BYTES})"
    );
    assert!(
        post_mask_cap <= MAX_RETAINED_SCRATCH_MASK_BYTES,
        "oversized glyph must not pin mask scratch capacity ({post_mask_cap} > {MAX_RETAINED_SCRATCH_MASK_BYTES})"
    );
}
