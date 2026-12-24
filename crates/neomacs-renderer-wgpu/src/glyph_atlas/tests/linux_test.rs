use super::*;

#[test]
fn native_bitmap_rows_follow_signed_pitch_without_copying_padding() {
    // FreeType's FT_Bitmap.buffer always points to the lowest address of the
    // `height * |pitch|` allocation. Keep a guard prefix so a broken negative
    // offset before `buffer` is observable without UB.
    let guarded = [0xEE, 0xEE, 0xEE, 1, 2, 99, 3, 4, 99];
    let buffer = unsafe { guarded.as_ptr().add(3) };
    // SAFETY: `buffer` points to 2 rows * 3 bytes = 6 readable bytes.
    unsafe {
        assert_eq!(copy_rows(buffer, 3, 2, 2), Some(vec![1, 2, 3, 4]));
        assert_eq!(copy_rows(buffer, -3, 2, 2), Some(vec![3, 4, 1, 2]));
        assert_eq!(copy_rows(buffer, 1, 2, 2), None);
        assert_eq!(copy_rows(std::ptr::null(), 3, 2, 2), None);
    }
}

#[test]
fn native_mono_and_lcd_masks_keep_their_coverage_channels() {
    assert_eq!(
        unpack_mono(&[0b10100000, 0b01000000], 3, 2),
        Some(vec![255, 0, 255, 0, 255, 0])
    );
    assert_eq!(
        normalize_gray(vec![0, 1, 2, 3], 4),
        Some(vec![0, 85, 170, 255])
    );
    assert_eq!(
        pack_lcd(&[10, 80, 30, 255, 0, 7]),
        Some(vec![10, 80, 30, 80, 255, 0, 7, 255])
    );
    assert_eq!(pack_lcd(&[10, 80]), None);
}

#[test]
fn changed_surface_policy_invalidates_native_caches_and_survives_clear() {
    use neomacs_font_materializer::fontconfig::XftResources;
    let mut rasterizer = NativeRasterizer::default();
    let key = (fontdb::ID::dummy(), 16.0f32.to_bits());
    rasterizer.options.insert(key, None);
    rasterizer.faces.insert(
        FreeTypeFaceKey {
            font_id: key.0,
            variations: Vec::new(),
        },
        None,
    );
    assert!(!rasterizer.set_surface_options(SurfaceFontOptions::default()));
    assert_eq!(rasterizer.options.len(), 1);
    assert_eq!(rasterizer.faces.len(), 1);

    let screen = SurfaceFontOptions::from_xlib_resources(
        XftResources::default(),
        neomacs_font_materializer::fontconfig::SurfaceSubpixelOrder::Unknown,
    );
    assert!(rasterizer.set_surface_options(screen));
    assert!(rasterizer.options.is_empty());
    assert!(rasterizer.faces.is_empty());
    rasterizer.options.insert(key, None);
    assert!(!rasterizer.set_surface_options(screen));
    assert_eq!(rasterizer.options.len(), 1);
    rasterizer.clear();
    assert_eq!(rasterizer.surface_options(), screen);
    assert!(rasterizer.options.is_empty());
}

#[test]
fn ft_fixed_from_design_value_clamps_to_axis_bounds_without_overflow() {
    let min = 100 * 65536;
    let max = 900 * 65536;
    assert_eq!(ft_fixed_from_design_value(400.0, min, max), 400 * 65536);
    assert_eq!(ft_fixed_from_design_value(50.0, min, max), min);
    assert_eq!(ft_fixed_from_design_value(1200.0, min, max), max);
    assert_eq!(ft_fixed_from_design_value(f32::MAX, min, max), max);
    // Negative fractional slant coordinates round cleanly to 16.16.
    let slnt_min = -12 * 65536;
    let slnt_max = 0;
    assert_eq!(
        ft_fixed_from_design_value(-9.5, slnt_min, slnt_max),
        -(9 * 65536 + 32768)
    );
}

#[test]
fn linux_native_rasterizes_variable_font_weights_and_synthetic_styles() {
    use cosmic_text::{FontSystem, SubpixelBin};

    let mut system = FontSystem::new();
    let face_ids: Vec<fontdb::ID> = system.db().faces().map(|face| face.id).collect();
    let var_id = face_ids
        .iter()
        .copied()
        .find(|&id| {
            let Some(font) = system.get_font(id, fontdb::Weight::NORMAL) else {
                return false;
            };
            let swash = font.as_swash();
            let has_wght = swash
                .variations()
                .find_by_tag(u32::from_be_bytes(*b"wght"))
                .is_some_and(|axis| axis.max_value() >= 700.0 && axis.min_value() <= 400.0);
            let has_h = swash.charmap().map('H') != 0;
            has_wght && has_h
        })
        .expect("Linux test host supplies at least one variable font with a 400..=700 wght axis");
    let var_info = system.db().face(var_id).unwrap().clone();
    let var_font = system.get_font(var_id, fontdb::Weight::NORMAL).unwrap();
    let var_glyph_id = var_font.as_swash().charmap().map('H');

    let mut rasterizer = NativeRasterizer::default();
    let regular_key = CacheKey {
        font_id: var_id,
        glyph_id: var_glyph_id,
        font_size_bits: 24.0f32.to_bits(),
        x_bin: SubpixelBin::Zero,
        y_bin: SubpixelBin::Zero,
        font_weight: fontdb::Weight::NORMAL,
        flags: CacheKeyFlags::empty(),
    };
    let mut bold_key = regular_key;
    bold_key.font_weight = fontdb::Weight::BOLD;
    let mut oblique_key = regular_key;
    oblique_key.flags |= CacheKeyFlags::FAKE_ITALIC;

    let ink = |img: &RasterGlyphImage| -> u64 { img.data.iter().map(|&b| u64::from(b)).sum() };

    let regular = rasterizer
        .rasterize(
            &var_font,
            &var_info,
            regular_key,
            GlyphRenderMode::Alpha,
            &[],
            FontSynthesis::None,
            OutlinePolicy::Unresolved,
        )
        .expect("variable font regular must rasterize natively via FreeType");
    let bold = rasterizer
        .rasterize(
            &var_font,
            &var_info,
            bold_key,
            GlyphRenderMode::Alpha,
            &[],
            FontSynthesis::None,
            OutlinePolicy::Unresolved,
        )
        .expect("variable font bold must rasterize natively via FreeType");
    let explicit_bold = rasterizer
        .rasterize(
            &var_font,
            &var_info,
            regular_key,
            GlyphRenderMode::Alpha,
            &[FontVariationCoord::try_new(u32::from_be_bytes(*b"wght"), 700.0).unwrap()],
            FontSynthesis::None,
            OutlinePolicy::Unresolved,
        )
        .expect("explicit wght=700 must rasterize natively via FreeType");
    let oblique = rasterizer
        .rasterize(
            &var_font,
            &var_info,
            oblique_key,
            GlyphRenderMode::Alpha,
            &[],
            FontSynthesis::None,
            OutlinePolicy::Unresolved,
        )
        .expect("variable font FAKE_ITALIC must rasterize natively via FreeType");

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
        "FAKE_ITALIC must shear the outline instead of drawing upright"
    );
    assert!(
        oblique.width > regular.width,
        "oblique width ({}) must exceed upright ({})",
        oblique.width,
        regular.width
    );
    assert_eq!(
        rasterizer.faces.len(),
        2,
        "regular (shared by oblique) and bold (shared by explicit wght=700) cache 2 variable faces"
    );

    // Synthetic bold on a variable face must suppress wght fallback so the
    // base master is emboldened rather than double-bolded.
    let synth_bold_normal = rasterizer
        .rasterize(
            &var_font,
            &var_info,
            regular_key,
            GlyphRenderMode::Alpha,
            &[],
            FontSynthesis::Bold,
            OutlinePolicy::Unresolved,
        )
        .expect("synthetic bold at normal weight");
    let synth_bold_heavy = rasterizer
        .rasterize(
            &var_font,
            &var_info,
            bold_key,
            GlyphRenderMode::Alpha,
            &[],
            FontSynthesis::Bold,
            OutlinePolicy::Unresolved,
        )
        .expect("synthetic bold at bold weight");
    assert_eq!(
        synth_bold_normal.data, synth_bold_heavy.data,
        "FontSynthesis::Bold must not also move wght via CacheKey::font_weight"
    );

    // Static font synthetic oblique, bold, and bold-italic parity.
    let static_id = face_ids
        .into_iter()
        .find(|&id| {
            let Some(font) = system.get_font(id, fontdb::Weight::NORMAL) else {
                return false;
            };
            let swash = font.as_swash();
            swash.variations().next().is_none()
                && swash.charmap().map('H') != 0
                && [*b"sbix", *b"CBDT", *b"EBDT", *b"COLR", *b"SVG "]
                    .iter()
                    .all(|tag| swash.table_by_tag(u32::from_be_bytes(*tag)).is_none())
        })
        .expect("Linux test host supplies at least one static outline font with 'H'");
    let static_info = system.db().face(static_id).unwrap().clone();
    let static_font = system.get_font(static_id, fontdb::Weight::NORMAL).unwrap();
    let static_key = CacheKey {
        font_id: static_id,
        glyph_id: static_font.as_swash().charmap().map('H'),
        font_size_bits: 24.0f32.to_bits(),
        x_bin: SubpixelBin::Zero,
        y_bin: SubpixelBin::Zero,
        font_weight: fontdb::Weight::NORMAL,
        flags: CacheKeyFlags::empty(),
    };
    let mut static_fake_italic_key = static_key;
    static_fake_italic_key.flags |= CacheKeyFlags::FAKE_ITALIC;

    let static_upright = rasterizer
        .rasterize(
            &static_font,
            &static_info,
            static_key,
            GlyphRenderMode::Alpha,
            &[],
            FontSynthesis::None,
            OutlinePolicy::Unresolved,
        )
        .expect("static upright must rasterize natively");
    let static_fake_italic = rasterizer
        .rasterize(
            &static_font,
            &static_info,
            static_fake_italic_key,
            GlyphRenderMode::Alpha,
            &[],
            FontSynthesis::None,
            OutlinePolicy::Unresolved,
        )
        .expect("static FAKE_ITALIC must rasterize natively");
    let static_synth_italic = rasterizer
        .rasterize(
            &static_font,
            &static_info,
            static_key,
            GlyphRenderMode::Alpha,
            &[],
            FontSynthesis::Italic,
            OutlinePolicy::Unresolved,
        )
        .expect("static FontSynthesis::Italic must rasterize natively");
    let static_synth_bold = rasterizer
        .rasterize(
            &static_font,
            &static_info,
            static_key,
            GlyphRenderMode::Alpha,
            &[],
            FontSynthesis::Bold,
            OutlinePolicy::Unresolved,
        )
        .expect("static FontSynthesis::Bold must rasterize natively");
    let static_synth_bold_italic = rasterizer
        .rasterize(
            &static_font,
            &static_info,
            static_key,
            GlyphRenderMode::Alpha,
            &[],
            FontSynthesis::BoldItalic,
            OutlinePolicy::Unresolved,
        )
        .expect("static FontSynthesis::BoldItalic must rasterize natively");

    assert_eq!(
        static_fake_italic.data, static_synth_italic.data,
        "FAKE_ITALIC and FontSynthesis::Italic must produce identical oblique masks"
    );
    assert!(
        static_synth_italic.width > static_upright.width,
        "static oblique width ({}) must exceed upright ({})",
        static_synth_italic.width,
        static_upright.width
    );
    assert!(
        ink(&static_synth_bold) > ink(&static_upright),
        "FT_GlyphSlot_Embolden ink ({}) must exceed upright ({})",
        ink(&static_synth_bold),
        ink(&static_upright)
    );
    assert!(
        ink(&static_synth_bold_italic) > ink(&static_synth_italic),
        "BoldItalic ink ({}) must exceed Italic ({})",
        ink(&static_synth_bold_italic),
        ink(&static_synth_italic)
    );
    assert_ne!(static_synth_bold_italic.data, static_synth_bold.data);
}

/// A layout-resolved face draws with the policy its record carries, never a
/// match the renderer runs itself: a record whose pattern disables
/// antialiasing yields a monochrome mask though the system match for this
/// face would not, and a record with no pattern policy leaves the outline to
/// Swash, which drew the tables layout measured.
#[test]
fn resolved_faces_rasterize_with_their_record_policy() {
    use cosmic_text::{FontSystem, SubpixelBin};
    use neomacs_display_protocol::{
        FaceRasterPolicy, FontconfigPatternPolicy, PatternHintStyle, PatternLcdFilter,
        PatternLcdLayout,
    };

    let mut db = fontdb::Database::new();
    db.load_font_file(neomacs_test_fonts::dejavu_2_37().mono_regular())
        .expect("fixture font loads");
    let mut system = FontSystem::new_with_locale_and_db("en-US".into(), db);
    let id = system.db().faces().next().expect("fixture face").id;
    let info = system.db().face(id).unwrap().clone();
    let font = system.get_font(id, fontdb::Weight::NORMAL).unwrap();
    let key = CacheKey {
        font_id: id,
        glyph_id: font.as_swash().charmap().map('a'),
        font_size_bits: 24.0f32.to_bits(),
        x_bin: SubpixelBin::Zero,
        y_bin: SubpixelBin::Zero,
        font_weight: fontdb::Weight::NORMAL,
        flags: CacheKeyFlags::empty(),
    };
    let record = |antialias| {
        OutlinePolicy::Resolved(FaceRasterPolicy::Fontconfig(FontconfigPatternPolicy {
            hint_style: PatternHintStyle::Slight,
            antialias,
            autohint: false,
            lcd_layout: PatternLcdLayout::None,
            lcd_filter: PatternLcdFilter::Default,
        }))
    };
    let mut rasterizer = NativeRasterizer::default();
    let mut rasterize = |policy| {
        rasterizer.rasterize(
            &font,
            &info,
            key,
            GlyphRenderMode::Alpha,
            &[],
            FontSynthesis::None,
            policy,
        )
    };
    let has_partial_coverage =
        |image: &RasterGlyphImage| image.data.iter().any(|&b| b != 0 && b != 255);

    let gray = rasterize(record(true)).expect("antialiased record rasterizes natively");
    assert!(has_partial_coverage(&gray), "an antialiased mask has edges");
    let mono = rasterize(record(false)).expect("monochrome record rasterizes natively");
    assert!(mono.data.contains(&255), "the mask has ink");
    assert!(
        !has_partial_coverage(&mono),
        "the record's antialias=false wins over the system match"
    );
    assert!(
        rasterize(OutlinePolicy::Resolved(FaceRasterPolicy::Unmatched)).is_none(),
        "a record without a pattern policy is Swash's to draw"
    );
    assert!(
        rasterizer.options.is_empty(),
        "resolved faces never run the renderer's own match"
    );
}
