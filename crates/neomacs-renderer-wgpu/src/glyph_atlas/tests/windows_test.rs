use super::*;
use crate::glyph_atlas::RasterContent;
use crate::glyph_atlas::types::GlyphCoverageBlend;
use crate::glyph_atlas::windows_mask::DWRITE_THIN_FONT_CONTRAST_BOOST;
use cosmic_text::{FontSystem, SubpixelBin};

fn courier_new() -> (Arc<Font>, fontdb::FaceInfo) {
    let mut system = FontSystem::new();
    let id = system
        .db()
        .query(&fontdb::Query {
            families: &[fontdb::Family::Name("Courier New")],
            ..Default::default()
        })
        .expect("Windows supplies Courier New");
    let info = system.db().face(id).unwrap().clone();
    (system.get_font(id, fontdb::Weight::NORMAL).unwrap(), info)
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

fn ink_centroid_alpha(mask: &RasterGlyphImage) -> (f32, f32) {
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

#[test]
fn windows_native_masks_preserve_baseline_scale_and_tight_bounds() {
    let (font, info) = courier_new();
    let mut native = NativeRasterizer::default();
    for size in [13.0, 26.0] {
        for ch in ['H', 'm', 'i', '0', 'g'] {
            let mask = native
                .rasterize_checked(&font, &info, key(&font, ch, size), GlyphRenderMode::Alpha)
                .unwrap_or_else(|err| {
                    panic!("DirectWrite Alpha failed for {ch:?}@{size}: {err:?}")
                });
            assert_eq!(mask.content, RasterContent::Mask);
            assert!(
                matches!(
                    mask.blend,
                    GlyphCoverageBlend::DirectWrite { contrast_boost, .. }
                        if (contrast_boost - DWRITE_THIN_FONT_CONTRAST_BOOST).abs() < 1e-6
                ),
                "Courier New must carry DirectWrite thin-font boost, got {:?}",
                mask.blend
            );
            assert_eq!(mask.data.len(), (mask.width * mask.height) as usize);
            assert!(mask.width > 0 && mask.height > 0);
            assert!(mask.top > 0);
            let width = mask.width as usize;
            assert!(mask.data[..width].iter().any(|&a| a != 0));
            assert!(mask.data[mask.data.len() - width..].iter().any(|&a| a != 0));
            assert!(mask.data.chunks_exact(width).any(|row| row[0] != 0));
            assert!(mask.data.chunks_exact(width).any(|row| row[width - 1] != 0));

            let sub = native
                .rasterize_checked(
                    &font,
                    &info,
                    key(&font, ch, size),
                    GlyphRenderMode::Subpixel,
                )
                .unwrap_or_else(|err| {
                    panic!("DirectWrite Subpixel failed for {ch:?}@{size}: {err:?}")
                });
            assert!(sub.width > 0 && sub.height > 0);
            assert!(sub.top > 0);
            match sub.content {
                RasterContent::SubpixelMask => {
                    assert_eq!(sub.data.len(), (sub.width * sub.height * 3) as usize);
                }
                RasterContent::Mask => {
                    // ClearType disabled in system rendering params collapses cleanly to Mask.
                    assert_eq!(sub.data.len(), (sub.width * sub.height) as usize);
                }
                RasterContent::Color => panic!("DirectWrite outline mask must not be Color"),
            }
        }
    }
    assert_eq!(native.faces.len(), 1, "reuse DirectWrite face across sizes");
    let small = native
        .rasterize_checked(&font, &info, key(&font, 'H', 13.0), GlyphRenderMode::Alpha)
        .expect("DirectWrite H@13");
    let large = native
        .rasterize_checked(&font, &info, key(&font, 'H', 26.0), GlyphRenderMode::Alpha)
        .expect("DirectWrite H@26");
    assert!((large.top - 2 * small.top).abs() <= 3);

    let space = native
        .rasterize_checked(&font, &info, key(&font, ' ', 13.0), GlyphRenderMode::Alpha)
        .expect("DirectWrite space@13");
    assert_eq!((space.width, space.height), (0, 0));
    assert!(space.data.is_empty());

    let mut unhinted = key(&font, 'H', 13.0);
    unhinted.flags |= CacheKeyFlags::DISABLE_HINTING;
    assert!(
        native
            .rasterize(&font, &info, unhinted, GlyphRenderMode::Subpixel)
            .is_none(),
        "DISABLE_HINTING must fall back to Swash"
    );

    native.clear();
    assert!(native.faces.is_empty());
}

#[test]
fn windows_native_subpixel_y_direction_matches_swash() {
    let (font, info) = courier_new();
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
        let mut request = key(&font, 'H', 26.0);
        request.y_bin = bin;
        let native_image = native
            .rasterize_checked(&font, &info, request, GlyphRenderMode::Alpha)
            .unwrap_or_else(|err| panic!("DirectWrite H@26 {bin:?} failed: {err:?}"));
        let mut scaler = scale_context
            .builder(font.as_swash())
            .size(26.0)
            .hint(true)
            .build();
        let swash_image = swash::scale::Render::new(&[swash::scale::Source::Outline])
            .format(swash::zeno::Format::Alpha)
            .offset(swash::zeno::Vector::new(0.0, bin.as_float()))
            .render(&mut scaler, request.glyph_id)
            .map(RasterGlyphImage::from_swash)
            .expect("Courier New H has an outline");
        let (_, native_y) = ink_centroid_alpha(&native_image);
        let (_, swash_y) = ink_centroid_alpha(&swash_image);
        if bin == SubpixelBin::Zero {
            zero_native = Some(native_y);
            zero_swash = Some(swash_y);
            continue;
        }
        let native_shift = native_y - zero_native.expect("zero bin runs first");
        let swash_shift = swash_y - zero_swash.expect("zero bin runs first");
        assert!(
            (native_shift - swash_shift).abs() < 0.5,
            "{bin:?}: native shift {native_shift} vs Swash shift {swash_shift}"
        );
    }
}

#[test]
fn windows_ms_gothic_cjk_preserves_ink_with_native_or_swash() {
    use crate::glyph_atlas::native_or_swash;
    use swash::scale::{Render, ScaleContext, Source, StrikeWith};
    use swash::zeno::{Format, Vector};

    let mut system = FontSystem::new();
    let id = system
        .db()
        .query(&fontdb::Query {
            families: &[fontdb::Family::Name("MS Gothic")],
            ..Default::default()
        })
        .expect("D3 requires MS Gothic: install Windows Japanese Supplemental Fonts");
    let info = system.db().face(id).unwrap().clone();
    assert!(
        info.families.iter().any(|(name, _)| name == "MS Gothic"),
        "test must use the requested CJK face, not fontdb fallback"
    );
    let font = system.get_font(id, fontdb::Weight::NORMAL).unwrap();
    assert!(
        font.as_swash()
            .table_by_tag(u32::from_be_bytes(*b"EBDT"))
            .is_some(),
        "test requires the legacy embedded-bitmap MS Gothic font"
    );
    let mut native = NativeRasterizer::default();
    let mut scale_context = ScaleContext::new();
    let mut recovered_empty = 0;
    for size in [11.0, 12.0, 13.0, 14.0, 16.0, 18.0, 20.0, 24.0, 26.0] {
        for ch in ['中', '漢', '日', '語'] {
            for mode in [GlyphRenderMode::Alpha, GlyphRenderMode::Subpixel] {
                let request = key(&font, ch, size);
                assert_ne!(request.glyph_id, 0, "MS Gothic must contain {ch:?}");
                let image = native
                    .rasterize_checked(&font, &info, request, mode)
                    .unwrap_or_else(|err| panic!("MS Gothic {ch:?}@{size}: {err:?}"));
                let native_was_empty = image.has_ink() == Ok(false);
                let actual = native_or_swash(Some(image), || {
                    let mut scaler = scale_context
                        .builder(font.as_swash())
                        .size(size)
                        .hint(true)
                        .build();
                    Render::new(&[Source::ColorBitmap(StrikeWith::BestFit), Source::Outline])
                        .format(if mode == GlyphRenderMode::Subpixel {
                            Format::Subpixel
                        } else {
                            Format::Alpha
                        })
                        .offset(Vector::new(0.0, 0.0))
                        .render(&mut scaler, request.glyph_id)
                        .map(RasterGlyphImage::from_swash)
                })
                .expect("native-or-Swash must produce a CJK image");
                assert_eq!(
                    actual.has_ink(),
                    Ok(true),
                    "MS Gothic {ch:?}@{size} {mode:?} must not disappear"
                );
                if native_was_empty {
                    recovered_empty += 1;
                    assert_eq!(actual.blend, GlyphCoverageBlend::Standard);
                }
            }
        }
    }
    // A modern font/DirectWrite pair may render all samples natively. The
    // deterministic empty-native unit test still covers the fallback rule.
    eprintln!("D3 MS Gothic samples recovered from empty native coverage: {recovered_empty}");
}
