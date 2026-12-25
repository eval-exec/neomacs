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

    /// A configuration listing exactly the fonts of DIR, with RULES.
    fn with_dir(dir: &Path, rules: &str) -> Self {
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
        let dir = CString::new(dir.as_os_str().as_bytes()).unwrap();
        // SAFETY: as in `new`.
        unsafe {
            assert_ne!(
                FcConfigParseAndLoadFromMemory(config.0.as_ptr(), rules.as_ptr().cast(), 1),
                0
            );
            assert_ne!(
                fc::FcConfigAppFontAddDir(config.0.as_ptr(), dir.as_ptr().cast()),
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

/// Every pattern policy the protocol can carry survives the trip through the
/// prepared policy the renderer merges, and back.
#[test]
fn pattern_policies_round_trip_through_prepared_options() {
    use neomacs_display_protocol::{
        FontconfigPatternPolicy, PatternHintStyle, PatternLcdFilter, PatternLcdLayout,
    };
    let mut seen = 0;
    for hint_style in [
        PatternHintStyle::None,
        PatternHintStyle::Slight,
        PatternHintStyle::Medium,
        PatternHintStyle::Full,
    ] {
        for lcd_layout in [
            PatternLcdLayout::Unknown,
            PatternLcdLayout::Horizontal,
            PatternLcdLayout::Vertical,
            PatternLcdLayout::None,
        ] {
            for lcd_filter in [
                PatternLcdFilter::None,
                PatternLcdFilter::Default,
                PatternLcdFilter::Light,
                PatternLcdFilter::Legacy,
            ] {
                for antialias in [false, true] {
                    for autohint in [false, true] {
                        let policy = FontconfigPatternPolicy {
                            hint_style,
                            antialias,
                            autohint,
                            lcd_layout,
                            lcd_filter,
                        };
                        assert_eq!(
                            FontRenderOptions::from_pattern_policy(policy).pattern_policy(),
                            Some(policy)
                        );
                        seen += 1;
                    }
                }
            }
        }
    }
    assert_eq!(seen, 256);
}

/// A PGTK-merged policy already carries its surface: it has no pattern
/// policy to hand a renderer that merges its own.
#[test]
fn a_pgtk_merged_policy_has_no_pattern_policy() {
    let prepared =
        FontRenderOptions::from_pattern_policy(neomacs_display_protocol::FontconfigPatternPolicy {
            hint_style: neomacs_display_protocol::PatternHintStyle::Slight,
            antialias: true,
            autohint: false,
            lcd_layout: neomacs_display_protocol::PatternLcdLayout::Horizontal,
            lcd_filter: neomacs_display_protocol::PatternLcdFilter::Default,
        });
    assert!(prepared.pattern_policy().is_some());
    assert_eq!(
        prepared
            .for_pgtk(SurfaceFontOptions::from_desktop_options(
                neomacs_display_protocol::DesktopFontRenderOptions::default()
            ))
            .pattern_policy(),
        None
    );
}

/// Why a layout-resolved face must carry its own policy to the renderer:
/// the renderer knows a pinned face only by its synthetic `neomacs-pin-N`
/// family, so a `target="pattern"` rule that tests the face's real family
/// (as GNU's `ftfont_entity_pattern` supplies it) never fires for a query
/// built from the pinned face, while the exact file's query sees it.
#[test]
fn a_pinned_face_query_misses_rules_on_the_real_family() {
    let path = neomacs_test_fonts::dejavu_2_37().mono_regular();
    let config = Config::new(
        path,
        "<match target=\"pattern\"><test name=\"family\"><string>DejaVu Sans Mono</string></test>\
         <edit name=\"antialias\" mode=\"assign\"><bool>false</bool></edit></match>",
    );
    let context = config.context();
    let file_policy = context
        .policy_for_file_with_weight(path, 0, 24.0, None)
        .into_options()
        .and_then(FontRenderOptions::pattern_policy)
        .expect("the exact file has a pattern policy");
    assert!(!file_policy.antialias, "the real family's rule applies");

    let mut database = fontdb::Database::new();
    database.load_font_file(path).expect("fixture font loads");
    let mut pinned = database.faces().next().expect("fixture face").clone();
    pinned.families = vec![(
        "neomacs-pin-0".into(),
        fontdb::Language::English_UnitedStates,
    )];
    let pinned_policy = context
        .options_for_face(&pinned, 24.0)
        .and_then(FontRenderOptions::pattern_policy)
        .expect("the pinned face has a pattern policy");
    assert!(
        pinned_policy.antialias,
        "the pinned handle hides the family the rule tests"
    );
}

/// FILE's property NAME as `FcFreeTypeQuery` describes it.
fn queried_string(file: &Path, name: &CStr) -> String {
    let file = CString::new(file.as_os_str().as_bytes()).unwrap();
    let mut count = 0;
    // SAFETY: terminated filename and writable count; the owned pattern is
    // released by its guard after its string is copied.
    let pattern = Pattern(
        NonNull::new(unsafe {
            fc::FcFreeTypeQuery(file.as_ptr().cast(), 0, ptr::null_mut(), &mut count)
        })
        .unwrap(),
    );
    // SAFETY: the pattern stays live while its string is copied.
    unsafe { pattern_string(pattern.raw(), name) }
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned()
}

/// Rules under which faces and sizes get different policies, so agreeing
/// answers cannot be a coincidence of one default policy.
const FACE_DEPENDENT_RULES: &str = concat!(
    "<match target=\"pattern\"><test name=\"family\"><string>DejaVu Sans Mono</string></test>",
    "<edit name=\"hintstyle\" mode=\"assign\"><const>hintnone</const></edit></match>",
    "<match target=\"font\"><test name=\"pixelsize\" compare=\"less\"><double>10</double></test>",
    "<edit name=\"antialias\" mode=\"assign\"><bool>false</bool></edit></match>",
    "<match target=\"font\"><test name=\"weight\" compare=\"more_eq\"><const>bold</const></test>",
    "<edit name=\"rgba\" mode=\"assign\"><const>vrgb</const></edit></match>",
);

#[test]
fn a_listed_face_is_matched_among_its_own_file_with_the_whole_configurations_answer() {
    let config = Config::with_dir(
        neomacs_test_fonts::desktop_fonts().directory(),
        FACE_DEPENDENT_RULES,
    );
    let context = config.context();
    let catalog = context.font_catalog().unwrap();
    assert!(catalog.files.len() > 1, "the fixture lists several files");
    let mut policies = BTreeSet::new();
    for (file, selectors) in &catalog.files {
        let spelling = CString::new(file.as_os_str().as_bytes()).unwrap();
        let listed = context.listed_file(&spelling).expect("a listed file");
        // SAFETY: the listed file owns its set and keeps each pattern live.
        for &face in unsafe { font_set_patterns(listed.faces.0) } {
            assert_eq!(
                unsafe { pattern_string(face, c"file") },
                Some(spelling.as_c_str()),
                "only {file:?}'s own faces are scored"
            );
        }
        for &selector in selectors {
            let entity = listed
                .entity(i32::try_from(selector).unwrap())
                .expect("a static face is an entity");
            for size in [7.0, 13.0, 24.0] {
                let own_file = listed.policy(entity, size, None, MatchScope::SameFile);
                let whole = listed.policy(entity, size, None, MatchScope::WholeConfig);
                let own_file = format!("{own_file:?}");
                assert_eq!(
                    own_file,
                    format!("{whole:?}"),
                    "{file:?}#{selector} at {size}"
                );
                policies.insert(own_file);
            }
        }
    }
    assert!(policies.len() > 2, "the rules separate faces: {policies:?}");

    let before = WHOLE_CONFIG_MATCHES.load(std::sync::atomic::Ordering::Relaxed);
    for (file, selectors) in &catalog.files {
        for &selector in selectors {
            assert!(matches!(
                context.policy_for_file_with_weight(file, selector, 13.0, None),
                PolicyLookup::Provided(_)
            ));
        }
    }
    assert_eq!(
        WHOLE_CONFIG_MATCHES.load(std::sync::atomic::Ordering::Relaxed),
        before,
        "a listed face never scores the whole configuration"
    );
}

/// GNU's entity pattern (`ftfont_entity_pattern`) names the face by family,
/// style numbers, charset, file and index. Pattern rules see that, not the
/// file's full `FcFreeTypeQuery` description.
#[test]
fn pattern_rules_see_the_entity_pattern_gnu_builds() {
    let config = Config::with_dir(neomacs_test_fonts::desktop_fonts().directory(), "");
    let catalog = config.context().font_catalog().unwrap();
    let file = catalog.files.keys().next().unwrap().clone();
    let format = queried_string(&file, c"fontformat");
    let family = queried_string(&file, c"family");
    let rules = format!(
        "<match target=\"pattern\"><test name=\"fontformat\"><string>{format}</string></test>\
         <edit name=\"hintstyle\" mode=\"assign\"><const>hintnone</const></edit></match>\
         <match target=\"pattern\"><test name=\"family\"><string>{family}</string></test>\
         <edit name=\"rgba\" mode=\"assign\"><const>vrgb</const></edit></match>"
    );
    let config = Config::with_dir(neomacs_test_fonts::desktop_fonts().directory(), &rules);
    let PolicyLookup::Provided(policy) = config
        .context()
        .policy_for_file_with_weight(&file, 0, 13.0, None)
    else {
        panic!("{file:?} is listed");
    };
    assert!(
        !policy.horizontal_lcd,
        "the entity's family reaches pattern rules"
    );
    assert_ne!(
        policy.hinting,
        Hinting::None,
        "the entity pattern carries no {format:?} fontformat"
    );
}

#[test]
fn the_selector_names_the_listed_face_that_supplies_the_pattern() {
    let path = neomacs_test_fonts::noto_sans_variable();
    let config = Config::new(
        path,
        "<match target=\"pattern\"><test name=\"weight\" compare=\"more_eq\"><const>bold</const></test>\
         <edit name=\"hintstyle\" mode=\"assign\"><const>hintnone</const></edit></match>",
    );
    let context = config.context();
    let spelling = CString::new(path.as_os_str().as_bytes()).unwrap();
    let listed = context.listed_file(&spelling).unwrap();
    let mut weights = BTreeSet::new();
    let mut meta_patterns = 0;
    // SAFETY: the listed file owns its set.
    for &pattern in unsafe { font_set_patterns(listed.faces.0) } {
        let face = ListedFace {
            pattern,
            owner: std::marker::PhantomData,
        };
        let Some(weight) = face.integer(c"weight") else {
            assert!(
                face.is_variable_meta(),
                "only the meta pattern has a weight range"
            );
            meta_patterns += 1;
            continue;
        };
        assert!(!face.is_variable_meta(), "an instance is an entity");
        let selector = face.integer(c"index").unwrap();
        let PolicyLookup::Provided(policy) =
            context.policy_for_file_with_weight(path, selector as u32, 13.0, None)
        else {
            panic!("named instance {selector:#x} is listed");
        };
        assert_eq!(
            policy.hinting == Hinting::None,
            weight >= 200,
            "instance {selector:#x} at weight {weight}"
        );
        weights.insert(weight >= 200);
    }
    assert_eq!(weights.len(), 2, "both sides of the rule are exercised");
    assert_eq!(meta_patterns, 1, "the fixture is a variable font");
    let default_instance = listed
        .entity(0)
        .expect("index 0 is also the default instance");
    assert!(!default_instance.is_variable_meta());
    let PolicyLookup::Provided(replayed) =
        context.policy_for_file_with_weight(path, 0, 13.0, Some(700.0))
    else {
        panic!("the default instance is listed");
    };
    assert_eq!(
        replayed.hinting,
        Hinting::None,
        "a replayed weight stands in for the listed one"
    );
}
