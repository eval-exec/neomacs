use super::*;
use crate::glyph_atlas::RasterContent;
use crate::glyph_atlas::types::GlyphCoverageBlend;
use crate::glyph_atlas::windows_mask::{
    DWRITE_THIN_FONT_CONTRAST_BOOST, GNU_DWRITE_GAMMA, eval_subpixel_blend_srgb,
};
use cosmic_text::{FontSystem, SubpixelBin};
use neomacs_display_protocol::font::FontVariationCoord;
use neomacs_layout_engine::font::subpixel::FontconfigSubpixelOrder;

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
                .rasterize_checked(
                    &font,
                    &info,
                    key(&font, ch, size),
                    GlyphRenderMode::Alpha,
                    &[],
                )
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
                    &[],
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
    assert_eq!(
        native.font_files.len(),
        1,
        "reuse DirectWrite font file across sizes"
    );
    let small = native
        .rasterize_checked(
            &font,
            &info,
            key(&font, 'H', 13.0),
            GlyphRenderMode::Alpha,
            &[],
        )
        .expect("DirectWrite H@13");
    let large = native
        .rasterize_checked(
            &font,
            &info,
            key(&font, 'H', 26.0),
            GlyphRenderMode::Alpha,
            &[],
        )
        .expect("DirectWrite H@26");
    assert!((large.top - 2 * small.top).abs() <= 3);

    let space = native
        .rasterize_checked(
            &font,
            &info,
            key(&font, ' ', 13.0),
            GlyphRenderMode::Alpha,
            &[],
        )
        .expect("DirectWrite space@13");
    assert_eq!((space.width, space.height), (0, 0));
    assert!(space.data.is_empty());

    let mut unhinted = key(&font, 'H', 13.0);
    unhinted.flags |= CacheKeyFlags::DISABLE_HINTING;
    assert!(
        native
            .rasterize(&font, &info, unhinted, GlyphRenderMode::Subpixel, &[])
            .is_none(),
        "DISABLE_HINTING must fall back to Swash"
    );

    native.clear();
    assert!(native.faces.is_empty());
    assert!(native.font_files.is_empty());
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
            .rasterize_checked(&font, &info, request, GlyphRenderMode::Alpha, &[])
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
                    .rasterize_checked(&font, &info, request, mode, &[])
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

#[test]
fn windows_native_rasterizes_variable_font_weights_and_synthetic_oblique() {
    let mut system = FontSystem::new();
    let var_id = ["Cascadia Mono", "Cascadia Code", "Bahnschrift"]
        .into_iter()
        .find_map(|family| {
            let id = system.db().query(&fontdb::Query {
                families: &[fontdb::Family::Name(family)],
                ..Default::default()
            })?;
            let font = system.get_font(id, fontdb::Weight::NORMAL)?;
            font.as_swash()
                .variations()
                .find_by_tag(u32::from_be_bytes(*b"wght"))
                .map(|_| id)
        })
        .expect("Windows 10/11 supplies a variable font with a wght axis (Cascadia/Bahnschrift)");
    let var_info = system.db().face(var_id).unwrap().clone();
    let var_font = system.get_font(var_id, fontdb::Weight::NORMAL).unwrap();

    let mut native = NativeRasterizer::from_rendering_params(DirectWriteRenderingParams {
        subpixel_order: FontconfigSubpixelOrder::Rgb,
        enhanced_contrast: 0.5,
        grayscale_enhanced_contrast: 1.0,
        clear_type_level: 1.0,
    });

    let regular_key = key(&var_font, 'H', 16.0);
    let mut bold_key = regular_key;
    bold_key.font_weight = fontdb::Weight::BOLD;
    let mut oblique_key = regular_key;
    oblique_key.flags |= CacheKeyFlags::FAKE_ITALIC;

    let regular = native
        .rasterize_checked(
            &var_font,
            &var_info,
            regular_key,
            GlyphRenderMode::Subpixel,
            &[],
        )
        .expect("variable font regular must rasterize natively via DirectWrite 3");
    let bold = native
        .rasterize_checked(
            &var_font,
            &var_info,
            bold_key,
            GlyphRenderMode::Subpixel,
            &[],
        )
        .expect("variable font bold must rasterize natively via DirectWrite 3");
    let explicit_bold = native
        .rasterize_checked(
            &var_font,
            &var_info,
            regular_key,
            GlyphRenderMode::Subpixel,
            &[FontVariationCoord::try_new(u32::from_be_bytes(*b"wght"), 700.0).unwrap()],
        )
        .expect("explicit wght=700 coordinate must rasterize natively via DirectWrite 3");
    let oblique = native
        .rasterize_checked(&var_font, &var_info, oblique_key, GlyphRenderMode::Subpixel, &[])
        .expect("variable font FAKE_ITALIC must rasterize natively with DWRITE_FONT_SIMULATIONS_OBLIQUE");

    assert_eq!(regular.content, RasterContent::SubpixelMask);
    assert_eq!(bold.content, RasterContent::SubpixelMask);
    assert_eq!(oblique.content, RasterContent::SubpixelMask);

    let sum = |img: &RasterGlyphImage| -> u64 { img.data.iter().map(|&b| u64::from(b)).sum() };
    assert!(
        sum(&bold) > sum(&regular),
        "wght=700 ink sum ({}) must exceed wght=400 ({})",
        sum(&bold),
        sum(&regular)
    );
    assert_eq!(
        explicit_bold.data, bold.data,
        "explicit wght=700 coordinate must match CacheKey font_weight=700"
    );
    assert!(
        oblique.width > regular.width,
        "oblique simulation width ({}) must widen upright glyph ({})",
        oblique.width,
        regular.width
    );
    assert_eq!(
        native.font_files.len(),
        1,
        "regular, bold, and oblique instances must share one FontFile"
    );
    assert_eq!(
        native.faces.len(),
        3,
        "regular, bold (reused by explicit wght=700), and oblique cache 3 distinct faces"
    );

    // Static Courier New with FAKE_ITALIC also stays on DirectWrite and keeps thin-font boost.
    let (courier_font, courier_info) = courier_new();
    let courier_upright_key = key(&courier_font, 'H', 16.0);
    let mut courier_oblique_key = courier_upright_key;
    courier_oblique_key.flags |= CacheKeyFlags::FAKE_ITALIC;
    let courier_upright = native
        .rasterize_checked(
            &courier_font,
            &courier_info,
            courier_upright_key,
            GlyphRenderMode::Subpixel,
            &[],
        )
        .expect("Courier New upright");
    let courier_oblique = native
        .rasterize_checked(
            &courier_font,
            &courier_info,
            courier_oblique_key,
            GlyphRenderMode::Subpixel,
            &[],
        )
        .expect("Courier New FAKE_ITALIC must rasterize natively");
    assert!(
        courier_oblique.width > courier_upright.width,
        "Courier New oblique width ({}) must exceed upright ({})",
        courier_oblique.width,
        courier_upright.width
    );
    assert!(
        matches!(
            courier_oblique.blend,
            GlyphCoverageBlend::DirectWrite { contrast_boost, .. }
                if (contrast_boost - DWRITE_THIN_FONT_CONTRAST_BOOST).abs() < 1e-6
        ),
        "Courier New FAKE_ITALIC must preserve thin-font contrast boost"
    );
}

#[test]
fn windows_directwrite_blend_matches_gnu_emacs_draw_glyph_run() {
    use winapi::shared::windef::{HDC, RECT};
    use winapi::um::dwrite::{
        DWRITE_FACTORY_TYPE_SHARED, DWRITE_PIXEL_GEOMETRY_RGB, DWriteCreateFactory,
        IDWriteBitmapRenderTarget, IDWriteFactory, IDWriteFont, IDWriteGdiInterop,
        IDWriteRenderingParams,
    };
    use winapi::um::wingdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateSolidBrush, DIB_RGB_COLORS, DeleteObject,
        GetCurrentObject, GetDIBits, LOGFONTW, OBJ_BITMAP, RGB,
    };
    use winapi::um::winuser::{FillRect, GetDC, ReleaseDC};

    let (font, info) = courier_new();
    let mut native = NativeRasterizer::from_rendering_params(DirectWriteRenderingParams {
        subpixel_order: FontconfigSubpixelOrder::Rgb,
        enhanced_contrast: 0.5,
        grayscale_enhanced_contrast: 1.0,
        clear_type_level: 1.0,
    });

    // SAFETY: Every COM interface and GDI handle is checked for success and
    // released before returning.
    unsafe {
        let mut factory_raw: *mut IDWriteFactory = ptr::null_mut();
        assert_eq!(
            DWriteCreateFactory(
                DWRITE_FACTORY_TYPE_SHARED,
                &IDWriteFactory::uuidof(),
                (&mut factory_raw as *mut *mut IDWriteFactory).cast(),
            ),
            S_OK
        );
        let factory = ComPtr::from_raw(factory_raw);

        let mut gdi_interop_raw: *mut IDWriteGdiInterop = ptr::null_mut();
        assert_eq!(factory.GetGdiInterop(&mut gdi_interop_raw), S_OK);
        let gdi_interop = ComPtr::from_raw(gdi_interop_raw);

        // GNU Emacs 31.1 `src/w32dwrite.c:1072-1084`: gamma = 1.4f, NATURAL_SYMMETRIC.
        let mut gnu_params_raw: *mut IDWriteRenderingParams = ptr::null_mut();
        assert_eq!(
            factory.CreateCustomRenderingParams(
                GNU_DWRITE_GAMMA,
                0.5,
                1.0,
                DWRITE_PIXEL_GEOMETRY_RGB,
                DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
                &mut gnu_params_raw,
            ),
            S_OK
        );
        let gnu_params = ComPtr::from_raw(gnu_params_raw);

        // GNU Emacs 31.1 `src/w32dwrite.c:728-741`: CreateFontFromLOGFONT.
        let mut lf: LOGFONTW = std::mem::zeroed();
        lf.lfHeight = -13;
        lf.lfWeight = 400;
        let face_name: Vec<u16> = "Courier New\0".encode_utf16().collect();
        lf.lfFaceName[..face_name.len()].copy_from_slice(&face_name);
        let mut dw_font_raw: *mut IDWriteFont = ptr::null_mut();
        assert_eq!(
            gdi_interop.CreateFontFromLOGFONT(&lf, &mut dw_font_raw),
            S_OK
        );
        let dw_font = ComPtr::from_raw(dw_font_raw);
        let mut gnu_face_raw: *mut IDWriteFontFace = ptr::null_mut();
        assert_eq!(dw_font.CreateFontFace(&mut gnu_face_raw), S_OK);
        let gnu_face = ComPtr::from_raw(gnu_face_raw);

        let screen_dc = GetDC(ptr::null_mut());
        assert!(!screen_dc.is_null());
        let w = 64u32;
        let h = 48u32;
        let mut target_raw: *mut IDWriteBitmapRenderTarget = ptr::null_mut();
        assert_eq!(
            gdi_interop.CreateBitmapRenderTarget(screen_dc, w, h, &mut target_raw),
            S_OK
        );
        let target = ComPtr::from_raw(target_raw);
        let mem_dc: HDC = target.GetMemoryDC();

        let baseline_x = 16i32;
        let baseline_y = 32i32;

        // Compare GNU Emacs 31.1's `DrawGlyphRun` against Neomacs's ClearType
        // mask + gamma-1.4 shader blend across dark, light, and colored themes.
        for (label, bg, fg) in [
            ("deeper-blue", [0x18u8, 0x1a, 0x26], [0xccu8, 0xcc, 0xcc]),
            ("black-on-white", [0xffu8, 0xff, 0xff], [0x00u8, 0x00, 0x00]),
            ("white-on-black", [0x00u8, 0x00, 0x00], [0xffu8, 0xff, 0xff]),
            ("cyan-on-dark", [0x18u8, 0x1a, 0x26], [0x00u8, 0xbf, 0xff]),
            ("yellow-on-blue", [0x18u8, 0x1a, 0x26], [0xffu8, 0xd7, 0x00]),
        ] {
            let fg_srgb = [
                f32::from(fg[0]) / 255.0,
                f32::from(fg[1]) / 255.0,
                f32::from(fg[2]) / 255.0,
            ];
            let bg_srgb = [
                f32::from(bg[0]) / 255.0,
                f32::from(bg[1]) / 255.0,
                f32::from(bg[2]) / 255.0,
            ];
            let mut max_diff = 0i32;
            for ch in ['C', 'H', 'e', 'a', 'm', 'g', 'l'] {
                let k = key(&font, ch, 13.0);
                let brush = CreateSolidBrush(RGB(bg[0], bg[1], bg[2]));
                let rect = RECT {
                    left: 0,
                    top: 0,
                    right: w as i32,
                    bottom: h as i32,
                };
                FillRect(mem_dc, &rect, brush);
                DeleteObject(brush.cast());

                let gid = k.glyph_id;
                let adv = 8.0f32;
                let run = DWRITE_GLYPH_RUN {
                    fontFace: gnu_face.as_raw(),
                    fontEmSize: 13.0,
                    glyphCount: 1,
                    glyphIndices: &gid,
                    glyphAdvances: &adv,
                    glyphOffsets: ptr::null(),
                    isSideways: FALSE,
                    bidiLevel: 0,
                };
                assert_eq!(
                    target.DrawGlyphRun(
                        baseline_x as f32,
                        baseline_y as f32,
                        DWRITE_MEASURING_MODE_NATURAL,
                        &run,
                        gnu_params.as_raw(),
                        RGB(fg[0], fg[1], fg[2]),
                        ptr::null_mut(),
                    ),
                    S_OK
                );

                let hbmp = GetCurrentObject(mem_dc, OBJ_BITMAP);
                let mut bmi: BITMAPINFO = std::mem::zeroed();
                bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
                bmi.bmiHeader.biWidth = w as i32;
                bmi.bmiHeader.biHeight = -(h as i32);
                bmi.bmiHeader.biPlanes = 1;
                bmi.bmiHeader.biBitCount = 32;
                bmi.bmiHeader.biCompression = BI_RGB;
                let mut gnu_bgra = vec![0u8; (w * h * 4) as usize];
                assert_eq!(
                    GetDIBits(
                        mem_dc,
                        hbmp.cast(),
                        0,
                        h,
                        gnu_bgra.as_mut_ptr().cast(),
                        &mut bmi,
                        DIB_RGB_COLORS,
                    ),
                    h as i32
                );

                let img = native
                    .rasterize_checked(&font, &info, k, GlyphRenderMode::Subpixel, &[])
                    .expect("Courier New Subpixel");
                assert_eq!(img.content, RasterContent::SubpixelMask);

                let mut neo_rgb = vec![bg; (w * h) as usize];
                for py in 0..img.height as usize {
                    for px in 0..img.width as usize {
                        let dst_x = (baseline_x + img.left + px as i32) as u32;
                        let dst_y = (baseline_y - img.top + py as i32) as u32;
                        let idx = (py * img.width as usize + px) * 3;
                        let raw = [
                            f32::from(img.data[idx]) / 255.0,
                            f32::from(img.data[idx + 1]) / 255.0,
                            f32::from(img.data[idx + 2]) / 255.0,
                        ];
                        let blended = eval_subpixel_blend_srgb(
                            fg_srgb,
                            1.0,
                            bg_srgb,
                            raw,
                            img.blend,
                            GNU_DWRITE_GAMMA,
                        );
                        neo_rgb[(dst_y * w + dst_x) as usize] = [
                            (blended[0] * 255.0 + 0.5).clamp(0.0, 255.0) as u8,
                            (blended[1] * 255.0 + 0.5).clamp(0.0, 255.0) as u8,
                            (blended[2] * 255.0 + 0.5).clamp(0.0, 255.0) as u8,
                        ];
                    }
                }

                for p in 0..(w * h) as usize {
                    let gnu = [gnu_bgra[p * 4 + 2], gnu_bgra[p * 4 + 1], gnu_bgra[p * 4]];
                    let neo = neo_rgb[p];
                    let d = (i32::from(gnu[0]) - i32::from(neo[0]))
                        .abs()
                        .max((i32::from(gnu[1]) - i32::from(neo[1])).abs())
                        .max((i32::from(gnu[2]) - i32::from(neo[2])).abs());
                    max_diff = max_diff.max(d);
                }
            }
            assert!(
                max_diff <= 3,
                "DirectWrite gamma-1.4 blend for {label} drifted from GNU DrawGlyphRun: max_diff={max_diff} > 3"
            );
        }

        ReleaseDC(ptr::null_mut(), screen_dc);
    }
}
