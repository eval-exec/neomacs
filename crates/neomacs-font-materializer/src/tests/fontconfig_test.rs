use super::*;

struct Config(NonNull<fc::FcConfig>);

impl Config {
    fn new(path: &Path, rules: &str) -> Self {
        // SAFETY: allocate a new, independent configuration owned by Config.
        let config = Self(NonNull::new(unsafe { fc::FcConfigCreate() }).unwrap());
        let rules = CString::new(format!("<fontconfig>{rules}</fontconfig>")).unwrap();
        unsafe extern "C" {
            fn FcConfigParseAndLoadFromMemory(
                config: *mut fc::FcConfig,
                data: *const fc::FcChar8,
                complain: fc::FcBool,
            ) -> fc::FcBool;
        }
        let filename = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: the configuration is exclusive and both strings outlive
        // these calls; Fontconfig retains its own copies of rules/font data.
        unsafe {
            assert_ne!(
                FcConfigParseAndLoadFromMemory(config.0.as_ptr(), rules.as_ptr().cast(), 1),
                0
            );
            assert_ne!(
                fc::FcConfigAppFontAddFile(config.0.as_ptr(), filename.as_ptr().cast()),
                0
            );
            assert_ne!(fc::FcConfigBuildFonts(config.0.as_ptr()), 0);
        }
        config
    }

    fn context(&self) -> FontconfigContext<'_> {
        // SAFETY: the borrow keeps this exclusively owned config live, and
        // the helper exposes no mutation while queries borrow the context.
        unsafe { FontconfigContext::from_raw(self.0) }
    }
}

impl Drop for Config {
    fn drop(&mut self) {
        // SAFETY: this fixture exclusively owns the configuration.
        unsafe { fc::FcConfigDestroy(self.0.as_ptr()) };
    }
}

#[test]
fn full_and_slight_hinting_preserve_noto_device_advances() {
    let path = neomacs_test_fonts::noto_sans_variable();
    for (policy, target) in [
        ("hintfull", LoadFlag::TARGET_NORMAL),
        ("hintslight", LoadFlag::TARGET_LIGHT),
    ] {
        // The fixture owns its font and rules; it neither reads nor changes the
        // process configuration. Targets remain distinct even if this native
        // hinter produces identical advances for them (FreeType permits that).
        let rules = format!(
            "<match target=\"pattern\"><edit name=\"hintstyle\" mode=\"assign\"><const>{policy}</const></edit><edit name=\"rgba\" mode=\"assign\"><const>none</const></edit></match>"
        );
        let config = Config::new(path, &rules);
        let context = config.context();
        let library = freetype::Library::init().unwrap();
        let face = library.new_face(path, 0).unwrap();
        let reference = library.new_face(path, 0).unwrap();
        for size in [14, 7] {
            let lookup = context.policy_for_file_with_weight(path, 0, size as f32, None);
            let PolicyLookup::Provided(provided) = lookup else {
                panic!("valid {policy} must preserve the supplied policy: {lookup:?}");
            };
            assert_eq!(provided.metrics_load_flags().bits(), target.bits());
            let options = context.options_for_file(path, 0, size as f32).unwrap();
            assert_eq!(options.metrics_load_flags().bits(), target.bits());
            face.set_pixel_sizes(size, size).unwrap();
            reference.set_pixel_sizes(size, size).unwrap();
            let mut advances = Vec::new();
            let mut expected_advances = Vec::new();
            for character in 32..127 {
                assert!(reference.get_char_index(character).is_some());
                face.load_char(character, options.metrics_load_flags())
                    .unwrap();
                let advance = (face.glyph().advance().x + 32) >> 6;
                // This separate face bypasses production options and uses the
                // requested FT target directly, on the same library build.
                reference.load_char(character, target).unwrap();
                let expected = (reference.glyph().advance().x + 32) >> 6;
                assert_eq!(advance, expected, "{policy}/{size}/U+{character:04X}");
                if advance > 0 {
                    advances.push(advance);
                }
                if expected > 0 {
                    expected_advances.push(expected);
                }
            }
            assert!(!advances.is_empty());
            assert_eq!(
                advances
                    .iter()
                    .map(|value| i128::from(*value))
                    .sum::<i128>()
                    / advances.len() as i128,
                expected_advances
                    .iter()
                    .map(|value| i128::from(*value))
                    .sum::<i128>()
                    / expected_advances.len() as i128,
                "{policy}/{size} ASCII average"
            );
        }
    }
}

fn options(hinting: Hinting) -> FontRenderOptions {
    FontRenderOptions {
        hinting,
        antialias: true,
        autohint: false,
        horizontal_lcd: true,
        metrics_mode: MetricPolicy::Pattern(FontMetricMode::Alpha),
        lcd_filter: Filter::Default,
    }
}

#[test]
fn light_and_full_hinting_select_distinct_freetype_targets() {
    let target_mask = 0xF0000;
    assert_eq!(
        options(Hinting::Slight)
            .load_flags(false, FontRenderMode::Alpha)
            .bits()
            & target_mask,
        LoadFlag::TARGET_LIGHT.bits()
    );
    assert_eq!(
        options(Hinting::Full)
            .load_flags(false, FontRenderMode::Alpha)
            .bits()
            & target_mask,
        LoadFlag::TARGET_NORMAL.bits()
    );
    for (hinting, target) in [
        (Hinting::Slight, LoadFlag::TARGET_LIGHT),
        (Hinting::Medium, LoadFlag::TARGET_NORMAL),
        (Hinting::Full, LoadFlag::TARGET_LCD),
    ] {
        assert_eq!(
            options(hinting)
                .load_flags(false, FontRenderMode::Subpixel)
                .bits()
                & target_mask,
            target.bits()
        );
    }
    let lcd_metrics = FontRenderOptions {
        metrics_mode: MetricPolicy::Pattern(FontMetricMode::HorizontalSubpixel),
        ..options(Hinting::Full)
    };
    assert_eq!(
        lcd_metrics.metrics_load_flags().bits() & target_mask,
        LoadFlag::TARGET_LCD.bits()
    );
    let forced = FontRenderOptions {
        autohint: true,
        ..options(Hinting::Slight)
    };
    assert!(
        forced
            .load_flags(false, FontRenderMode::Alpha)
            .contains(LoadFlag::FORCE_AUTOHINT)
    );
    for policy in [options(Hinting::None), forced] {
        let flags = policy.load_flags(true, FontRenderMode::Alpha);
        assert!(flags.contains(LoadFlag::NO_HINTING));
        assert!(!flags.contains(LoadFlag::FORCE_AUTOHINT));
    }
    assert!(
        options(Hinting::None)
            .load_flags(false, FontRenderMode::Alpha)
            .contains(LoadFlag::NO_HINTING)
    );
}

#[test]
fn antialias_and_lcd_policy_select_the_bitmap_format() {
    let grayscale = FontRenderOptions {
        horizontal_lcd: false,
        ..options(Hinting::Slight)
    };
    assert!(matches!(
        grayscale.render_mode(FontRenderMode::Subpixel),
        RenderMode::Normal
    ));
    assert!(matches!(
        options(Hinting::Slight).render_mode(FontRenderMode::Subpixel),
        RenderMode::Lcd
    ));
    let mono = FontRenderOptions {
        antialias: false,
        ..options(Hinting::Slight)
    };
    assert!(matches!(
        mono.render_mode(FontRenderMode::Alpha),
        RenderMode::Mono
    ));
    assert_eq!(
        mono.load_flags(false, FontRenderMode::Alpha).bits() & 0xF0000,
        LoadFlag::TARGET_MONO.bits()
    );
}

#[test]
fn explicit_variable_weight_does_not_invent_synthetic_bold() {
    let path = neomacs_test_fonts::noto_sans_variable();
    // The standard synthetic-bold rule exposes a query incorrectly pinned to
    // the raw file's Regular/default instance while requesting a real weight.
    let config = Config::new(
        path,
        r#"
<match target="font">
<test name="weight" compare="less_eq"><const>medium</const></test>
<test target="pattern" name="weight" compare="more"><const>medium</const></test>
<edit name="embolden" mode="assign"><bool>true</bool></edit>
</match>"#,
    );
    let context = config.context();
    for weight in [800.0, 900.0] {
        assert!(
            context
                .options_for_file_with_weight(path, 0, 1.0, Some(weight))
                .is_some(),
            "real weight {weight} must not require synthetic bold"
        );
    }
    assert!(
        context
            .options_for_file_with_weight(path, 0, 1.0, None)
            .is_some(),
        "the unmodified default instance still resolves"
    );
}

#[test]
fn explicit_synthetic_bold_rendering_is_still_refused() {
    let path = neomacs_test_fonts::noto_sans_variable();
    for target in ["pattern", "font"] {
        let rules = format!(
            "<match target=\"{target}\"><edit name=\"embolden\" mode=\"assign\"><bool>true</bool></edit></match>"
        );
        let config = Config::new(path, &rules);
        assert!(matches!(
            config
                .context()
                .policy_for_file_with_weight(path, 0, 1.0, Some(900.0)),
            PolicyLookup::Refused(PolicyRefusal::SyntheticBold)
        ));
        assert!(
            config
                .context()
                .options_for_file_with_weight(path, 0, 1.0, Some(900.0))
                .is_none(),
            "explicit {target} synthesis must retain the native adapter guard"
        );
    }
}

#[test]
fn exact_policy_lookup_distinguishes_unavailable_from_invalid_requests() {
    let path = neomacs_test_fonts::noto_sans_variable();
    let config = Config::new(path, "");
    let context = config.context();
    let nul_path = Path::new(std::ffi::OsStr::from_bytes(b"invalid\0font.ttf"));
    assert!(matches!(
        context.policy_for_file_with_weight(nul_path, 0, 16.0, None),
        PolicyLookup::Refused(PolicyRefusal::InvalidPath)
    ));
    assert!(matches!(
        context.policy_for_file_with_weight(path, u32::MAX, 16.0, None),
        PolicyLookup::Refused(PolicyRefusal::InvalidSelector)
    ));
    for weight in [0.0, 1001.0, f32::NAN, f32::INFINITY] {
        assert!(matches!(
            context.policy_for_file_with_weight(path, 0, 16.0, Some(weight)),
            PolicyLookup::Refused(PolicyRefusal::InvalidWeight)
        ));
    }
    // A child of a regular font file can never be an available font path.
    let missing = path.join("unavailable.ttf");
    let unavailable = context.policy_for_file_with_weight(&missing, 0, 16.0, None);
    assert!(matches!(unavailable, PolicyLookup::Unavailable));
    assert!(unavailable.into_options().is_none());
    assert!(
        context
            .options_for_file_with_weight(&missing, 0, 16.0, None)
            .is_none()
    );

    // A valid exact file also has unavailable policy when this authority has
    // no font to match. This is distinct from refusing a replayable request.
    // SAFETY: this creates an independent configuration owned by this fixture.
    let empty = Config(NonNull::new(unsafe { fc::FcConfigCreate() }).unwrap());
    // SAFETY: the configuration is exclusive and live throughout this call.
    assert_ne!(unsafe { fc::FcConfigBuildFonts(empty.0.as_ptr()) }, 0);
    assert!(matches!(
        empty
            .context()
            .policy_for_file_with_weight(path, 0, 16.0, None),
        PolicyLookup::Unavailable
    ));
}

#[test]
fn exact_policy_lookup_retains_unsupported_rendering_refusals() {
    let path = neomacs_test_fonts::noto_sans_variable();
    for (property, refusal) in [
        ("hintstyle", PolicyRefusal::UnsupportedHintstyle(99)),
        ("rgba", PolicyRefusal::UnsupportedRgba(99)),
        ("lcdfilter", PolicyRefusal::UnsupportedLcdFilter(99)),
    ] {
        let rules = format!(
            "<match target=\"pattern\"><edit name=\"{property}\" mode=\"assign\"><int>99</int></edit></match>"
        );
        let config = Config::new(path, &rules);
        let policy = config
            .context()
            .policy_for_file_with_weight(path, 0, 16.0, None);
        assert!(
            matches!(policy, PolicyLookup::Refused(reason) if reason == refusal),
            "{property} must retain its deliberate refusal: {policy:?}"
        );
        assert!(policy.into_options().is_none());
        assert!(config.context().options_for_file(path, 0, 16.0).is_none());
    }
    for target in ["pattern", "font"] {
        let rules = format!(
            "<match target=\"{target}\"><edit name=\"matrix\" mode=\"assign\"><matrix><double>1</double><double>0.25</double><double>0</double><double>1</double></matrix></edit></match>"
        );
        let config = Config::new(path, &rules);
        let policy = config
            .context()
            .policy_for_file_with_weight(path, 0, 16.0, None);
        assert!(matches!(
            policy,
            PolicyLookup::Refused(PolicyRefusal::Transform)
        ));
        assert!(policy.into_options().is_none());
        assert!(config.context().options_for_file(path, 0, 16.0).is_none());
    }
}
