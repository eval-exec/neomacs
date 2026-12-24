use super::*;
use std::sync::Arc;

fn sample_font(id: u32) -> ResolvedFont {
    let asset = FontFileAsset::new("/usr/share/fonts/TTF/DejaVuSansMono.ttf", 0)
        .expect("valid font file asset");
    ResolvedFont {
        id: ResolvedFontId(id),
        identity: ResolvedFontIdentity::from_file(
            "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
            0,
            Some("DejaVuSansMono".to_string()),
        ),
        replay: FontReplay::Swash {
            asset: FontOutlineAsset::File(asset),
        },
        family: "DejaVu Sans Mono".to_string(),
        full_name: None,
        postscript_name: Some("DejaVuSansMono".to_string()),
        weight: 400,
        slant: FontSlantKind::Normal,
        width: 5,
        pixel_size: 15.0,
        ascent_px: 12.0,
        descent_px: 3.0,
        space_advance_px: 8.0,
        glyph_advance: Default::default(),
        spacing: None,
        raster_policy: crate::FaceRasterPolicy::Unmatched,
    }
}

#[test]
fn outline_replay_always_carries_an_exact_asset() {
    let file = FontFileAsset::new("/fonts/a.ttc", 3).expect("valid file asset");
    let file_replay = FontReplay::Swash {
        asset: FontOutlineAsset::File(file.clone()),
    };
    assert_eq!(file_replay.outline_asset().unwrap().face_index(), 3);
    assert_eq!(file_replay.file_asset(), Some(&file));

    let memory = FontMemoryAsset::new("coretext:SFProText-Regular", Arc::new(vec![0, 1, 0, 0]), 0)
        .expect("valid memory asset");
    let memory_replay = FontReplay::Swash {
        asset: FontOutlineAsset::Memory(memory),
    };
    assert_eq!(memory_replay.outline_asset().unwrap().face_index(), 0);
    assert_eq!(memory_replay.file_asset(), None);
    assert_eq!(
        memory_replay.outline_asset().unwrap().bytes(),
        Some(&[0, 1, 0, 0][..])
    );

    let encoded = serde_json::to_string(&memory_replay).expect("serialize memory replay");
    let decoded: FontReplay = serde_json::from_str(&encoded).expect("deserialize memory replay");
    assert_eq!(decoded, memory_replay);
}

#[test]
fn diagnostic_json_summarizes_memory_font_bytes_without_breaking_wire_roundtrip() {
    let payload = Arc::new(vec![0xAB; 4096]);
    let memory =
        FontMemoryAsset::new("coretext:AppleColorEmoji#0", payload, 0).expect("valid memory asset");
    let replay = FontReplay::Swash {
        asset: FontOutlineAsset::Memory(memory),
    };

    let diagnostic = serialize_diagnostic_json(&replay).expect("diagnostic json");
    let parsed: serde_json::Value = serde_json::from_str(&diagnostic).expect("valid json");
    let mem = &parsed["Swash"]["asset"]["Memory"];
    assert_eq!(mem["key"], "coretext:AppleColorEmoji#0");
    assert_eq!(mem["byte_len"], 4096);
    assert_eq!(mem["face_index"], 0);
    assert!(
        mem.get("bytes").is_none(),
        "diagnostic JSON must omit raw font byte array: {diagnostic}"
    );
    assert!(
        diagnostic.len() < 256,
        "diagnostic JSON stayed compact: {} bytes",
        diagnostic.len()
    );

    // Normal protocol serialization still roundtrips exact bytes.
    let wire = serde_json::to_string(&replay).expect("wire json");
    let decoded: FontReplay = serde_json::from_str(&wire).expect("decode wire json");
    assert_eq!(decoded, replay);
}

#[test]
fn diagnostic_json_summarizes_nested_font_assets_without_touching_other_bytes_fields() {
    #[derive(serde::Serialize)]
    struct OtherBytes {
        bytes: Vec<u8>,
    }
    #[derive(serde::Serialize)]
    struct Container {
        fonts: std::collections::BTreeMap<String, Option<FontOutlineAsset>>,
        other: OtherBytes,
    }

    let payload = Arc::new(vec![0xCD; 250_000]);
    let memory =
        FontMemoryAsset::new("coretext:BigEmoji#2", payload, 2).expect("valid memory asset");
    let mut fonts = std::collections::BTreeMap::new();
    fonts.insert("emoji".to_string(), Some(FontOutlineAsset::Memory(memory)));
    fonts.insert("none".to_string(), None);

    let container = Container {
        fonts,
        other: OtherBytes {
            bytes: vec![1, 2, 3],
        },
    };
    let diagnostic = serialize_diagnostic_json(&container).expect("diagnostic json");
    let parsed: serde_json::Value = serde_json::from_str(&diagnostic).expect("valid json");
    let mem = &parsed["fonts"]["emoji"]["Memory"];
    assert_eq!(mem["key"], "coretext:BigEmoji#2");
    assert_eq!(mem["byte_len"], 250_000);
    assert_eq!(mem["face_index"], 2);
    assert!(mem.get("bytes").is_none());
    assert!(parsed["fonts"]["none"].is_null());
    // Non-FontMemoryAsset structs keep their `bytes` field intact.
    assert_eq!(parsed["other"]["bytes"], serde_json::json!([1, 2, 3]));
    assert!(diagnostic.len() < 256);
}

#[test]
fn font_assets_reject_missing_identity_or_bytes() {
    assert!(FontFileAsset::new("", 0).is_none());
    assert!(FontMemoryAsset::new("", Arc::new(vec![1]), 0).is_none());
    assert!(FontMemoryAsset::new("coretext:empty", Arc::new(Vec::new()), 0).is_none());
}

#[test]
fn font_asset_deserialization_preserves_constructor_invariants() {
    assert!(serde_json::from_str::<FontFilePath>(r#""""#).is_err());
    let roundtrip = FontFilePath::new("/fonts/a.ttc").expect("non-empty path");
    let json = serde_json::to_string(&roundtrip).expect("serialize FontFilePath");
    assert_eq!(json, r#""/fonts/a.ttc""#);
    assert_eq!(
        serde_json::from_str::<FontFilePath>(&json).expect("deserialize FontFilePath"),
        roundtrip
    );

    let identity = ResolvedFontIdentity::from_file("/fonts/a.ttc", 0, None);
    let mut value = serde_json::to_value(&identity).expect("serialize ResolvedFontIdentity");
    value["file_path"] = serde_json::Value::String(String::new());
    assert!(serde_json::from_value::<ResolvedFontIdentity>(value.clone()).is_err());
    value["file_path"] = serde_json::Value::Null;
    let without_path: ResolvedFontIdentity =
        serde_json::from_value(value).expect("null file_path stays valid");
    assert!(without_path.file_path.is_none());

    assert!(serde_json::from_str::<FontFileAsset>(r#"{"path":"","face_index":0}"#).is_err());
    assert!(
        serde_json::from_str::<FontMemoryAsset>(r#"{"key":"","bytes":[1],"face_index":0}"#)
            .is_err()
    );
    assert!(
        serde_json::from_str::<FontMemoryAsset>(
            r#"{"key":"coretext:empty","bytes":[],"face_index":0}"#
        )
        .is_err()
    );
}

#[test]
fn identity_from_file_builds_stable_key() {
    let identity = ResolvedFontIdentity::from_file("/fonts/a.ttc", 3, None);
    assert_eq!(
        identity.stable_key,
        format!("{}#3", FontFileKey::of("/fonts/a.ttc"))
    );
    assert_eq!(identity.file_path.as_deref(), Some("/fonts/a.ttc"));
    assert_eq!(identity.backend_selector(), 3);
    assert_eq!(identity.backend, FontBackendKind::Fontconfig);
}

/// An asset names a file the way the host file system does: on Windows the
/// DirectWrite and directory-walk spellings of Courier New are one asset,
/// and they hash alike so caches keyed by assets share one entry.
#[cfg(windows)]
#[test]
fn file_assets_compare_under_the_host_path_rules() {
    use std::collections::HashSet;

    let directwrite = FontFileAsset::new(r"C:\WINDOWS\FONTS\COUR.TTF", 0).expect("asset");
    let walked = FontFileAsset::new(r"C:\WINDOWS\Fonts\cour.ttf", 0).expect("asset");
    assert_eq!(directwrite, walked);
    assert_eq!(HashSet::from([directwrite.clone(), walked]).len(), 1);
    assert_ne!(
        directwrite,
        FontFileAsset::new(r"C:\WINDOWS\Fonts\cour.ttf", 1).expect("asset")
    );
    // The asset still opens the spelling its catalog reported.
    assert_eq!(directwrite.path(), r"C:\WINDOWS\FONTS\COUR.TTF");
}

#[test]
fn file_assets_with_different_spellings_differ_on_exact_hosts() {
    let lower = FontFileAsset::new("/fonts/a.ttf", 0).expect("asset");
    let upper = FontFileAsset::new("/fonts/A.ttf", 0).expect("asset");
    assert_eq!(
        lower == upper,
        PathComparison::HOST == PathComparison::OrdinalIgnoreCase
    );
    assert_eq!(lower, FontFileAsset::new("/fonts/a.ttf", 0).expect("asset"));
}

#[test]
fn file_asset_normalizes_a_fontconfig_named_instance_selector() {
    let identity = ResolvedFontIdentity::from_file("/fonts/variable.ttc", 0x0007_0003, None);
    let asset = FontFileAsset::from_identity(&identity).expect("file-backed identity");

    assert_eq!(identity.backend_selector(), 0x0007_0003);
    assert_eq!(asset.face_index(), 3);
}

#[test]
fn identity_equality_and_hash_follow_the_durable_stable_key() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let a = ResolvedFontIdentity::from_file("/fonts/a.ttf", 0, None);
    let b = ResolvedFontIdentity::from_file("/fonts/a.ttf", 0, None);
    let c = ResolvedFontIdentity::from_file("/fonts/a.ttf", 1, None);
    assert_eq!(a, b);
    assert_ne!(a, c);

    let hash = |v: &ResolvedFontIdentity| {
        let mut h = DefaultHasher::new();
        v.hash(&mut h);
        h.finish()
    };
    assert_eq!(hash(&a), hash(&b));
    assert_ne!(hash(&a), hash(&c));
}

#[test]
fn variation_coord_round_trips_value() {
    let coord = FontVariationCoord::try_new(u32::from_be_bytes(*b"wght"), 650.5).unwrap();
    assert_eq!(coord.value(), 650.5);
}

#[test]
fn variation_coord_rejects_non_finite_values() {
    let tag = u32::from_be_bytes(*b"wght");
    assert!(FontVariationCoord::try_new(tag, f32::NAN).is_none());
    assert!(FontVariationCoord::try_new(tag, f32::INFINITY).is_none());
    assert!(FontVariationCoord::try_new(tag, f32::NEG_INFINITY).is_none());
}

#[test]
fn variation_coord_deserialization_rejects_non_finite_bits() {
    let nan_bits = f32::NAN.to_bits();
    let json = format!(
        r#"{{"tag":{},"value_bits":{nan_bits}}}"#,
        u32::from_be_bytes(*b"wght")
    );

    assert!(serde_json::from_str::<FontVariationCoord>(&json).is_err());
}

#[test]
fn variation_set_is_sorted_and_has_one_value_per_axis() {
    let tag = u32::from_be_bytes(*b"wght");
    let identity = ResolvedFontIdentity::from_file_with_variations(
        "/fonts/a.ttf",
        0,
        None,
        vec![
            FontVariationCoord::try_new(tag, 400.0).unwrap(),
            FontVariationCoord::try_new(tag, 700.0).unwrap(),
        ],
    );

    assert_eq!(identity.variation_coords.len(), 1);
    assert_eq!(identity.variation_coords[0].value(), 700.0);
    assert_eq!(identity.stable_key.matches("wght=").count(), 1);
}

#[test]
fn identity_stable_key_canonicalizes_variation_coordinates() {
    let weight = FontVariationCoord::try_new(u32::from_be_bytes(*b"wght"), 650.0).unwrap();
    let width = FontVariationCoord::try_new(u32::from_be_bytes(*b"wdth"), 90.0).unwrap();

    let a = ResolvedFontIdentity::from_file_with_variations(
        "/fonts/a.ttf",
        0,
        Some("VariableA".to_string()),
        vec![weight, width],
    );
    let reordered = ResolvedFontIdentity::from_file_with_variations(
        "/fonts/a.ttf",
        0,
        Some("VariableA".to_string()),
        vec![width, weight],
    );
    let different_weight = ResolvedFontIdentity::from_file_with_variations(
        "/fonts/a.ttf",
        0,
        Some("VariableA".to_string()),
        vec![FontVariationCoord::try_new(u32::from_be_bytes(*b"wght"), 700.0).unwrap()],
    );

    assert_eq!(a, reordered);
    assert_eq!(a.stable_key, reordered.stable_key);
    assert!(a.stable_key.contains("wght=44228000"));
    assert!(a.stable_key.contains("wdth=42b40000"));
    assert_ne!(a, different_weight);
    assert_ne!(a.stable_key, different_weight.stable_key);
}

#[test]
fn fontconfig_identity_distinguishes_backend_and_file_face_indices() {
    // FreeType/Fontconfig encode named instance 7 of collection face 3 as
    // 0x0007_0003. fontdb/ttf-parser, however, can only open collection face
    // 3 and apply the requested variation attributes separately.
    let identity = ResolvedFontIdentity::from_file("/fonts/variable.ttc", 0x0007_0003, None);

    assert_eq!(identity.backend_selector(), 0x0007_0003);
    assert_eq!(identity.file_face_index(), 3);
    assert_eq!(identity.named_instance_index(), Some(7));

    let ordinary_collection_face = ResolvedFontIdentity::from_file("/fonts/ordinary.ttc", 12, None);
    assert_eq!(ordinary_collection_face.file_face_index(), 12);
    assert_eq!(ordinary_collection_face.named_instance_index(), None);
}

#[test]
fn native_file_identity_preserves_platform_and_exact_instance() {
    let weight = FontVariationCoord::try_new(u32::from_be_bytes(*b"wght"), 650.0).unwrap();
    let width = FontVariationCoord::try_new(u32::from_be_bytes(*b"wdth"), 90.0).unwrap();
    let core_text = ResolvedFontIdentity::from_platform_file_with_variations(
        FontBackendKind::CoreText,
        "/System/Library/Fonts/SFNSMono.ttf",
        2,
        Some("SFMono-Semibold".to_string()),
        vec![weight, width],
    );
    let direct_write = ResolvedFontIdentity::from_platform_file_with_variations(
        FontBackendKind::DirectWrite,
        "C:\\Windows\\Fonts\\CascadiaCode.ttf",
        3,
        Some("CascadiaCode-SemiBold".to_string()),
        vec![width, weight],
    );

    assert_eq!(core_text.backend, FontBackendKind::CoreText);
    assert_eq!(core_text.file_face_index(), 2);
    assert_eq!(core_text.backend_selector(), 2);
    assert_eq!(core_text.freetype_selector(), None);
    assert_eq!(core_text.named_instance_index(), None);
    assert!(
        core_text
            .stable_key
            .starts_with(FontFileKey::of("/System/Library/Fonts/").as_str())
    );
    assert!(core_text.stable_key.contains("wght=44228000"));
    assert!(core_text.stable_key.contains("wdth=42b40000"));

    assert_eq!(direct_write.backend, FontBackendKind::DirectWrite);
    assert_eq!(direct_write.file_face_index(), 3);
    assert!(
        direct_write
            .stable_key
            .starts_with(FontFileKey::of("C:\\Windows\\Fonts\\").as_str())
    );
    assert_ne!(core_text, direct_write);
}

#[test]
fn generic_platform_constructor_keeps_one_canonical_fontconfig_identity() {
    let coords = vec![FontVariationCoord::try_new(u32::from_be_bytes(*b"wght"), 650.0).unwrap()];
    let canonical = ResolvedFontIdentity::from_file_with_variations(
        "/fonts/variable.ttf",
        0x0007_0000,
        Some("Fixture-Semibold".to_string()),
        coords.clone(),
    );
    let through_platform = ResolvedFontIdentity::from_platform_file_with_variations(
        FontBackendKind::Fontconfig,
        "/fonts/variable.ttf",
        0x0007_0000,
        Some("Fixture-Semibold".to_string()),
        coords,
    );

    assert_eq!(through_platform, canonical);
}

#[test]
fn exact_file_identity_is_independent_of_discovery_backend() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let coords = vec![FontVariationCoord::try_new(u32::from_be_bytes(*b"wght"), 650.0).unwrap()];
    let fontconfig = ResolvedFontIdentity::from_file_with_variations(
        "/fonts/shared-variable.ttf",
        0x0007_0002,
        Some("Shared-Semibold".to_string()),
        coords.clone(),
    );
    let core_text = ResolvedFontIdentity::from_platform_file_with_variations(
        FontBackendKind::CoreText,
        "/fonts/shared-variable.ttf",
        2,
        Some("Localized Shared Semibold".to_string()),
        coords,
    );

    let hash = |value: &ResolvedFontIdentity| {
        let mut hasher = DefaultHasher::new();
        value.hash(&mut hasher);
        hasher.finish()
    };

    assert_eq!(fontconfig, core_text);
    assert_eq!(hash(&fontconfig), hash(&core_text));
    assert_eq!(
        fontconfig.stable_key,
        format!(
            "{}#2@wght=44228000",
            FontFileKey::of("/fonts/shared-variable.ttf")
        )
    );
    assert_eq!(fontconfig.stable_key, core_text.stable_key);
    assert_ne!(fontconfig.backend, core_text.backend);
}

#[test]
fn resolved_font_serde_round_trip() {
    let font = sample_font(7);
    let json = serde_json::to_string(&font).unwrap();
    let back: ResolvedFont = serde_json::from_str(&json).unwrap();
    assert_eq!(back, font);
}

#[test]
fn fixed_bitmap_replay_round_trips_with_the_resolved_font() {
    let mut font = sample_font(8);
    font.replay = FontReplay::FreeTypeBitmap {
        asset: FontFileAsset::new("/fonts/a.pcf", 0).unwrap(),
        strike: BitmapStrikeKey {
            index: 2,
            x_ppem_26_6: 13 << 6,
            y_ppem_26_6: 13 << 6,
        },
        sampling: GlyphSampling::Nearest,
        spacing: FixedFontSpacing::MonospaceOrCharacterCell,
    };
    font.glyph_advance = ResolvedFontAdvance::fixed_cell(8.0);

    let json = serde_json::to_string(&font).unwrap();
    let back: ResolvedFont = serde_json::from_str(&json).unwrap();

    assert_eq!(back, font);
}

#[test]
fn fixed_cell_advance_rejects_invalid_protocol_geometry() {
    for invalid in ["0", "-1", "null"] {
        assert!(serde_json::from_str::<FontAdvancePx>(invalid).is_err());
    }
}

#[test]
fn resolved_font_table_serde_round_trip() {
    let mut table = ResolvedFontTable::default();
    table.insert(ResolvedFontId(1), sample_font(1));
    table.insert(ResolvedFontId(2), sample_font(2));
    let json = serde_json::to_string(&table).unwrap();
    let back: ResolvedFontTable = serde_json::from_str(&json).unwrap();
    assert_eq!(back, table);
}

#[test]
fn resolved_glyph_id_preserves_the_full_freetype_domain() {
    let glyph = ResolvedGlyphId::new(u32::from(u16::MAX) + 17);
    let encoded = serde_json::to_string(&glyph).expect("serialize glyph id");
    let decoded: ResolvedGlyphId = serde_json::from_str(&encoded).expect("deserialize glyph id");

    assert_eq!(decoded, glyph);
    assert_eq!(decoded.get(), 65_552);
}

#[test]
fn monospace_glyphs_preserve_wide_ligature_and_zero_width_advances() {
    let policy = ResolvedFontAdvance::monospace_cells(7.0);
    for (measured, expected) in [
        (7.392, 7.0),
        (14.784, 14.0),
        (22.176, 21.0),
        (0.0, 0.0),
        (17.0, 17.0),
    ] {
        assert_eq!(policy.resolve(measured), expected);
    }
    assert_eq!(
        ResolvedFontAdvance::fixed_cell(7.0).resolve(14.784),
        7.0,
        "fixed-cell bitmap semantics remain distinct"
    );
    let encoded = serde_json::to_string(&policy).unwrap();
    assert_eq!(
        serde_json::from_str::<ResolvedFontAdvance>(&encoded).unwrap(),
        policy
    );
}

#[test]
fn integer_per_glyph_rounds_fractional_advances_and_roundtrips_serde() {
    let policy = ResolvedFontAdvance::IntegerPerGlyph;
    // Issue #1140: FiraCode Nerd Font fractional advances (11pt=6.765, 12pt=7.38, 13pt=7.995)
    for (measured, expected) in [
        (7.38, 7.0),
        (6.765, 7.0),
        (7.995, 8.0),
        (0.0, 0.0),
        (-0.0, 0.0),
        (14.76, 15.0),
    ] {
        let resolved = policy.resolve(measured);
        assert_eq!(resolved, expected);
        assert!(resolved.is_sign_positive() || resolved != 0.0);
    }
    assert_eq!(policy.cell_advance_px(), None);
    let encoded = serde_json::to_string(&policy).unwrap();
    assert_eq!(
        serde_json::from_str::<ResolvedFontAdvance>(&encoded).unwrap(),
        policy
    );
    assert_eq!(
        serde_json::from_str::<ResolvedFontAdvance>("\"PerGlyph\"").unwrap(),
        ResolvedFontAdvance::IntegerPerGlyph
    );
    assert_eq!(
        ResolvedFontAdvance::default(),
        ResolvedFontAdvance::IntegerPerGlyph
    );
}
