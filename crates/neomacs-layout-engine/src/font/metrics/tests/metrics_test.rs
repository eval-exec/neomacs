use super::*;
use crate::font::frame_fonts::FrameFonts;
use tracing::debug;

#[path = "empty_catalog_test.rs"]
mod empty_catalog_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "gnu_cjk_metrics.rs"]
mod gnu_cjk_metrics;

// Every independent service borrows the same immutable fixture catalog owner.
fn make_svc() -> FontMetricsService {
    crate::font::metrics::test_catalog::metrics_service()
}

fn test_font_path(path: std::path::PathBuf) -> String {
    path.to_string_lossy().into_owned()
}

fn platform_file_candidate(
    identity: ResolvedFontIdentity,
    metadata: crate::font_backend::PlatformFontMetadata,
) -> crate::font_backend::PlatformFontCandidate {
    crate::font_backend::PlatformFontCandidate {
        locator: crate::font_backend::PlatformFontCandidateLocator::File(
            neomacs_display_protocol::font::FontFileAsset::from_identity(&identity)
                .expect("file-backed fixture identity"),
        ),
        identity,
        metadata,
    }
}

fn swash_replay_for(identity: &ResolvedFontIdentity) -> FontReplay {
    FontReplay::Swash {
        asset: neomacs_display_protocol::font::FontOutlineAsset::File(
            neomacs_display_protocol::font::FontFileAsset::from_identity(identity)
                .expect("file-backed fixture identity"),
        ),
    }
}

// ---------------------------------------------------------------
// Construction
// ---------------------------------------------------------------

#[test]
fn service_construction() {
    let svc = make_svc();
    assert!(svc.ascii_cache.is_empty());
    assert!(svc.realized_face_caches.char_widths.is_empty());
    assert!(svc.metrics_cache.is_empty());
}

#[test]
fn metrics_cache_identity_includes_the_fontset_generation() {
    let scale = neomacs_display_protocol::geometry::DeviceScale::new(1.0).unwrap();
    let before =
        MetricsCacheKey::new_at_fontset_generation("monospace", 400, false, 16.0, scale, 7);
    let after = MetricsCacheKey::new_at_fontset_generation("monospace", 400, false, 16.0, scale, 8);

    assert_ne!(before, after);
}

// ---------------------------------------------------------------
// char_width: basic sanity
// ---------------------------------------------------------------

#[test]
fn char_width_space_is_positive() {
    let mut svc = make_svc();
    let w = svc.char_width(' ', "monospace", 400, false, 14.0);
    assert!(w > 0.0, "space width should be positive, got {w}");
}

#[test]
fn char_width_letter_a_is_positive() {
    let mut svc = make_svc();
    let w = svc.char_width('A', "monospace", 400, false, 14.0);
    assert!(w > 0.0, "'A' width should be positive, got {w}");
}

#[test]
fn char_width_monospace_uniform() {
    // In a monospace font, all printable ASCII should have the same width
    let mut svc = make_svc();
    let w_a = svc.char_width('A', "monospace", 400, false, 14.0);
    let w_m = svc.char_width('M', "monospace", 400, false, 14.0);
    let w_i = svc.char_width('i', "monospace", 400, false, 14.0);
    let w_dot = svc.char_width('.', "monospace", 400, false, 14.0);

    // Allow tiny floating-point differences
    let eps = 0.01;
    assert!(
        (w_a - w_m).abs() < eps,
        "monospace A={w_a} vs M={w_m} differ by more than {eps}"
    );
    assert!(
        (w_a - w_i).abs() < eps,
        "monospace A={w_a} vs i={w_i} differ by more than {eps}"
    );
    assert!(
        (w_a - w_dot).abs() < eps,
        "monospace A={w_a} vs .={w_dot} differ by more than {eps}"
    );
}

#[test]
fn char_width_scales_with_font_size() {
    let mut svc = make_svc();
    let w14 = svc.char_width('A', "monospace", 400, false, 14.0);
    let w28 = svc.char_width('A', "monospace", 400, false, 28.0);
    // Doubling font size should roughly double the width
    let ratio = w28 / w14;
    assert!(
        ratio > 1.5 && ratio < 2.5,
        "width ratio for 2x font size should be ~2.0, got {ratio} (w14={w14}, w28={w28})"
    );
}

// ---------------------------------------------------------------
// char_width: specific fonts
// ---------------------------------------------------------------

#[test]
fn char_width_jetbrains_mono() {
    let mut svc = make_svc();
    let w = svc.char_width('A', "JetBrains Mono", 400, false, 14.0);
    assert!(
        w > 0.0,
        "JetBrains Mono 'A' width should be positive, got {w}"
    );
    // JetBrains Mono is monospace — check uniformity
    let w2 = svc.char_width('W', "JetBrains Mono", 400, false, 14.0);
    assert!(
        (w - w2).abs() < 0.01,
        "JetBrains Mono: A={w} W={w2} should be equal"
    );
}

#[test]
fn char_width_dejavu_sans_mono() {
    let mut svc = make_svc();
    let w = svc.char_width('x', "DejaVu Sans Mono", 400, false, 14.0);
    assert!(
        w > 0.0,
        "DejaVu Sans Mono 'x' width should be positive, got {w}"
    );
}

#[test]
fn char_width_proportional_font_varies() {
    // In a proportional font, 'i' should be narrower than 'W'
    let mut svc = make_svc();
    let w_i = svc.char_width('i', "DejaVu Sans", 400, false, 14.0);
    let w_w = svc.char_width('W', "DejaVu Sans", 400, false, 14.0);
    assert!(
        w_w > w_i,
        "proportional font: W={w_w} should be wider than i={w_i}"
    );
}

// ---------------------------------------------------------------
// char_width: non-ASCII
// ---------------------------------------------------------------

#[test]
fn char_width_cjk() {
    let mut svc = make_svc();
    let w_cjk = svc.char_width('漢', "monospace", 400, false, 14.0);
    let w_a = svc.char_width('A', "monospace", 400, false, 14.0);
    // CJK characters are typically double-width
    assert!(
        w_cjk > 0.0,
        "CJK char width should be positive, got {w_cjk}"
    );
    // Don't assert exact 2x ratio as font fallback varies, but it should
    // be wider than a single-width char
    assert!(
        w_cjk > w_a * 1.2,
        "CJK char ({w_cjk}) should be wider than ASCII ({w_a})"
    );
}

#[test]
fn char_width_accented_latin() {
    let mut svc = make_svc();
    let w = svc.char_width('é', "monospace", 400, false, 14.0);
    assert!(w > 0.0, "accented char width should be positive, got {w}");
}

#[test]
fn realized_face_font_selection_uses_effective_family_without_a_fontset_candidate() {
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(NoCandidateFontBackend));
    let selection = RealizedFaceFontSelection::new("JetBrainsMono Nerd Font", 400, false, 13.0);
    let ascii = svc.font_request_for_char('A', selection);
    let circle = svc.font_request_for_char('○', selection);
    assert_eq!(ascii.family, "JetBrainsMono Nerd Font");
    assert_eq!(circle.family, "JetBrainsMono Nerd Font");
}

#[test]
fn symbol_font_policy_tracks_the_live_char_script_table_and_invalidates_char_caches() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str("(set-char-table-range char-script-table '(#x2000 . #x27ff) 'symbol)")
        .expect("classify the Unicode symbol block");
    let table = eval.default_value_only_by_name("char-script-table");

    let mut svc = make_svc();
    assert!(
        svc.synchronize_symbol_font_policy(true, table).changed(),
        "initial GNU symbol policy must be observable as a selection change"
    );
    assert!(svc.symbol_font_policy.uses_primary_font_for('▶'));
    assert!(!svc.symbol_font_policy.uses_primary_font_for('\u{2800}'));

    let selection = RealizedFaceFontSelection::new("monospace", 400, false, 13.0);
    let cache_key = svc.intern_realized_face_key(selection);
    svc.realized_face_caches.char_widths.insert(
        (cache_key, '▶'),
        OrderStamped {
            value: 13.0,
            fallback: None,
        },
    );

    eval.eval_str(
        "(let ((unrelated (make-char-table 'neomacs-unrelated nil)))
           (set-char-table-range unrelated ?A t))",
    )
    .expect("mutate an unrelated char table");
    assert!(
        !svc.synchronize_symbol_font_policy(true, table).changed(),
        "an unrelated char-table write must not change font selection"
    );
    assert_eq!(
        svc.realized_face_caches.char_widths.len(),
        1,
        "an unrelated char-table write must retain font caches"
    );

    eval.eval_str("(set-char-table-range char-script-table #x2800 'symbol)")
        .expect("extend the live symbol classification");
    assert!(svc.synchronize_symbol_font_policy(true, table).changed());
    assert!(svc.realized_face_caches.char_widths.is_empty());
    assert!(svc.symbol_font_policy.uses_primary_font_for('\u{2800}'));

    assert!(svc.synchronize_symbol_font_policy(false, table).changed());
    assert!(!svc.symbol_font_policy.uses_primary_font_for('▶'));
}

#[test]
fn intern_realized_face_key_distinguishes_complete_selection_and_reclaims_pruned_slots() {
    let mut svc = make_svc();
    let charset = neovm_core::emacs_core::intern::intern("japanese-jisx0208");

    let base = RealizedFaceFontSelection::new("monospace", 400, false, 13.0);
    let with_fontset = base.with_fontset(1, 7, 1);
    let with_fontset_name = base.with_fontset_name(Some("fontset-custom"));
    let with_charset = base.with_preferred_charset(Some(charset));

    // Warm the default selection in the MRU first so a matcher that ignores
    // fontset / fontset_name / preferred_charset would falsely collide.
    let base_id = svc.intern_realized_face_key(base);
    let fontset_id = svc.intern_realized_face_key(with_fontset);
    let named_id = svc.intern_realized_face_key(with_fontset_name);
    let charset_id = svc.intern_realized_face_key(with_charset);

    assert_ne!(base_id, fontset_id);
    assert_ne!(base_id, named_id);
    assert_ne!(base_id, charset_id);
    assert_ne!(fontset_id, named_id);
    assert_ne!(fontset_id, charset_id);
    assert_ne!(named_id, charset_id);

    // Every selection (both default and frame/fontset-specialized) must hit
    // the borrowed MRU fast path without constructing a fresh owned key.
    reset_metrics_cache_key_style_builds();
    assert_eq!(svc.intern_realized_face_key(base), base_id);
    assert_eq!(svc.intern_realized_face_key(with_fontset), fontset_id);
    assert_eq!(svc.intern_realized_face_key(with_fontset_name), named_id);
    assert_eq!(svc.intern_realized_face_key(with_charset), charset_id);
    assert_eq!(
        metrics_cache_key_style_builds(),
        0,
        "warmed default and fontset-specialized selections must hit MRU with zero key builds"
    );

    // Seed caches keyed by RealizedFaceKeyId, then advance face epochs on
    // frame 1 and verify retired interner entries, slot capacity, and all
    // realized-face caches stay bounded while stale handles cannot alias
    // recycled slots.
    svc.set_realized_fontset_context(1, 1);
    svc.realized_face_caches
        .notdef_fallbacks
        .insert(fontset_id, (None, 13.0));
    svc.realized_face_caches
        .notdef_fallbacks
        .insert(base_id, (None, 13.0));
    svc.realized_face_caches.text_extents.insert(
        (fontset_id, '漢'),
        OrderStamped {
            value: None,
            fallback: None,
        },
    );
    svc.realized_face_caches.insert_cluster(
        fontset_id,
        "e\u{0301}",
        CachedCluster {
            value: None,
            fallbacks: Vec::new(),
        },
        64,
    );

    let baseline_live = svc.realized_face_caches.keys.live_len();
    let baseline_slots = svc.realized_face_caches.keys.slot_capacity_len();
    assert_eq!(baseline_live, 4);
    assert_eq!(baseline_slots, 4);

    let mut prev_id = fontset_id;
    for epoch in 2..=10 {
        svc.set_realized_fontset_context(1, epoch);
        assert_eq!(
            svc.realized_face_caches.notdef_fallbacks.len(),
            1,
            "epoch {epoch} must prune previous frame-1 notdef fallback entries"
        );
        assert!(svc.realized_face_caches.text_extents.is_empty());
        assert_eq!(svc.realized_face_caches.resolved_cluster_entries, 0);
        assert!(
            svc.realized_face_caches
                .notdef_fallbacks
                .contains_key(&base_id)
        );
        assert!(
            svc.realized_face_caches.keys.fontset_of(prev_id).is_none(),
            "stale handle must not resolve after its slot was pruned"
        );
        let epoch_id = svc.intern_realized_face_key(base.with_fontset(1, 7, epoch));
        assert_eq!(
            epoch_id.index, prev_id.index,
            "pruned slot index must be recycled"
        );
        assert!(
            epoch_id.generation > prev_id.generation,
            "recycled slot must advance generation to prevent ABA aliasing"
        );
        assert_ne!(epoch_id, prev_id);
        assert!(
            svc.realized_face_caches.keys.fontset_of(prev_id).is_none(),
            "stale handle must remain invalid even after its slot is reused"
        );
        svc.realized_face_caches
            .notdef_fallbacks
            .insert(epoch_id, (None, 13.0));
        svc.realized_face_caches.text_extents.insert(
            (epoch_id, '漢'),
            OrderStamped {
                value: None,
                fallback: None,
            },
        );
        svc.realized_face_caches.insert_cluster(
            epoch_id,
            "e\u{0301}",
            CachedCluster {
                value: None,
                fallbacks: Vec::new(),
            },
            64,
        );
        assert_eq!(
            svc.realized_face_caches.keys.live_len(),
            baseline_live,
            "advancing face epoch must reclaim retired interned face keys"
        );
        assert_eq!(
            svc.realized_face_caches.keys.slot_capacity_len(),
            baseline_slots,
            "advancing face epoch must recycle pruned interner slots"
        );
        prev_id = epoch_id;
    }

    // Surviving entries outside frame 1 must keep their exact original IDs.
    assert_eq!(svc.intern_realized_face_key(base), base_id);
    assert_eq!(svc.intern_realized_face_key(with_fontset_name), named_id);
    assert_eq!(svc.intern_realized_face_key(with_charset), charset_id);

    // Clearing all caches must advance the interner's base generation so fresh
    // handles never alias handles issued before the reset.
    svc.clear_caches();
    let post_clear_base_id = svc.intern_realized_face_key(base);
    assert_ne!(post_clear_base_id, base_id);
    assert!(post_clear_base_id.generation > prev_id.generation);
}

#[test]
fn covered_char_publishes_the_same_record_as_the_realized_face() {
    // GNU keeps one font object per realized entity and size; whether the
    // ASCII face or a fontset tier led to it is not a property of the font.
    // The frame font table is keyed by id, so both paths must publish one
    // identical record or the renderer sees an id reused for a new instance.
    let mut svc = make_svc();
    let face = svc
        .resolved_font_for_face("Monospace", 400, false, 14.0)
        .expect("realized primary font");
    let ch = ['é', 'ü', 'ñ', 'ö']
        .into_iter()
        .find(|ch| {
            svc.resolved_font_for_char(*ch, "Monospace", 400, false, 14.0)
                .is_some_and(|font| font.id == face.id)
        })
        .expect("pinned primary covers accented Latin on its own face");

    let via_char = svc
        .resolved_font_for_char(ch, "Monospace", 400, false, 14.0)
        .expect("covered character");
    assert_eq!(
        via_char, face,
        "one resolved font id must name one record on every resolution path"
    );
}

#[test]
fn covered_symbol_uses_and_publishes_the_realized_primary_font() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str("(set-char-table-range char-script-table '(#x2000 . #x27ff) 'symbol)")
        .expect("classify the Unicode symbol block");
    let table = eval.default_value_only_by_name("char-script-table");

    let mut svc = make_svc();
    let _ = svc.synchronize_symbol_font_policy(true, table);
    let selection = RealizedFaceFontSelection::new("Monospace", 400, false, 14.0);
    let primary = svc
        .materialized_font_for_face("Monospace", 400, false, 14.0)
        .expect("realized primary font");
    assert!(
        svc.materialized_font_has_char(&primary, '▶'),
        "pinned primary covers U+25B6"
    );

    let symbol = svc
        .materialized_font_for_realized_face_char('▶', selection)
        .expect("covered symbol font");
    assert_eq!(symbol.font.id, primary.font.id);
    assert_eq!(symbol.resolution, FontResolutionSource::FacePrimary);

    let (resolved, _) = svc.resolve_cluster_uncached("▶", selection);
    let (_, published_fonts) = resolved.expect("resolved symbol cluster");
    let published = published_fonts
        .iter()
        .find(|font| font.id == primary.font.id)
        .expect("selected primary is published for the cluster");
    assert_eq!(*published, primary.font);
}

#[test]
fn realized_face_font_cache_identity_includes_effective_family() {
    let svc = make_svc();
    let a = RealizedFaceFontSelection::new("Family A", 400, false, 13.0);
    let b = RealizedFaceFontSelection::new("Family B", 400, false, 13.0);
    assert_ne!(
        svc.realized_face_font_cache_key(a),
        svc.realized_face_font_cache_key(b)
    );
}

#[test]
fn realized_face_complex_run_shapes_with_the_exact_materialized_fontset_font() {
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(NoCandidateFontBackend));
    let selection = RealizedFaceFontSelection::new("JetBrainsMono Nerd Font", 400, false, 13.0);

    let materialized = svc
        .materialized_font_for_realized_face_char('क', selection)
        .expect("materialized fontset font");
    // `NoCandidateFontBackend` returns `None`, so cosmic-text opens a
    // Devanagari fontdb fallback; `opened_font_family` records that opened
    // font's real family rather than stamping the unrelated requested family.
    assert!(!materialized.font.family.is_empty());
    assert_ne!(materialized.font.family, "JetBrainsMono Nerd Font");
    assert_eq!(
        materialized.resolution,
        FontResolutionSource::FontsetFallback
    );
    let exact_family = match svc
        .build_attrs_for_materialized_font(&materialized)
        .expect("outline font attributes")
        .as_attrs()
        .family
    {
        cosmic_text::Family::Name(name) => name.to_string(),
        family => panic!("exact font must have a pinned named family, got {family:?}"),
    };

    let observed_family = std::sync::Arc::new(std::sync::Mutex::new(None));
    svc.shaper = Box::new(RecordingFamilyShaper {
        observed_family: std::sync::Arc::clone(&observed_family),
    });

    svc.shape_run_for_realized_face("क्", selection);

    assert_eq!(
        observed_family.lock().unwrap().as_deref(),
        Some(exact_family.as_str()),
        "complex-run measurement must reuse the exact materialized fontset font"
    );
}

// ---------------------------------------------------------------
// fill_ascii_widths
// ---------------------------------------------------------------

#[test]
fn fill_ascii_widths_all_positive_for_printable() {
    let mut svc = make_svc();
    let widths = svc.fill_ascii_widths("monospace", 400, false, 14.0);
    // Printable ASCII (32-126) should all have positive widths
    for cp in 32u32..127 {
        assert!(
            widths[cp as usize] > 0.0,
            "width for ASCII {} ('{}') should be positive, got {}",
            cp,
            char::from_u32(cp).unwrap(),
            widths[cp as usize]
        );
    }
}

#[test]
fn fill_ascii_widths_control_chars_have_fallback() {
    let mut svc = make_svc();
    let widths = svc.fill_ascii_widths("monospace", 400, false, 14.0);
    // Control chars (0-31) should have space-width fallback
    let space_w = widths[32]; // space
    for cp in 0u32..32 {
        assert!(
            widths[cp as usize] > 0.0,
            "control char {} should have positive fallback width",
            cp
        );
        assert!(
            (widths[cp as usize] - space_w).abs() < 0.01,
            "control char {} width ({}) should match space width ({})",
            cp,
            widths[cp as usize],
            space_w
        );
    }
}

#[test]
fn frame_cell_metrics_for_monospace_use_ascii_max_not_space() {
    let mut widths = [3.56f32; 128];
    widths[b'M' as usize] = 9.0;
    widths[b'W' as usize] = 10.0;

    let advances = FontAdvanceMetrics::from_ascii_widths(3.56, &widths);
    let cell = FrameCellMetrics::derive(
        true,
        13.0,
        FontVerticalMetrics {
            ascent: 12.0,
            descent: 4.0,
            line_height: 16.0,
        },
        advances,
    );

    assert_eq!(cell.column_width, 10.0);
    assert_eq!(cell.confidence, MetricConfidence::Degraded);
}

#[test]
fn native_frame_columns_use_average_even_for_monospace_families() {
    // Attested GNU 31.1 ftcrfont, pinned Noto Sans Mono with full hinting:
    // 14px average/max/space = 8/10/8; 13px = 7/9/8. x_new_font
    // publishes average_width, independently of the family's spacing policy.
    // The final control is deliberately below the old monospace threshold:
    // a positive native average is authoritative even for a narrow font.
    for (size, average, maximum, space) in [(14, 8, 10, 8), (13, 7, 9, 8), (20, 3, 4, 1)] {
        let probe = crate::font::probe::FontPxMetrics {
            pixel_size: size,
            height: 20,
            ascent: 15,
            descent: 5,
            average_width: average,
            max_width: maximum,
            space_width: space,
        };
        let advances = FontAdvanceMetrics::from_font_probe(probe);
        let cell = FrameCellMetrics::derive(
            true,
            size as f32,
            FontVerticalMetrics {
                ascent: probe.ascent as f32,
                descent: probe.descent as f32,
                line_height: probe.height as f32,
            },
            advances,
        );

        assert_eq!(cell.column_width, average as f32, "{size}px native average");
        assert_ne!(cell.column_width, maximum as f32);
        assert_eq!(cell.confidence, MetricConfidence::Validated);
        assert_eq!(advances.max_width, maximum as f32);
        assert_eq!(advances.space_width, space as f32);
    }
}

#[test]
fn materialized_frame_columns_preserve_native_and_table_provenance() {
    // The standard catalog's "monospace" alias is Noto Sans Mono, whose
    // spacing metadata is proportional. This test needs an actual spacing-100
    // family so the fallback max policy differs from the native average policy.
    let catalog = crate::font::metrics::test_catalog::TestFontCatalog::from_files(&[
        neomacs_test_fonts::dejavu_2_37().mono_regular(),
    ])
    .expect("pinned fixed-pitch fixture catalog");
    for (size, average, maximum) in [(14, 8, 10), (13, 7, 9)] {
        let probe = crate::font::probe::FontPxMetrics {
            pixel_size: size,
            height: 20,
            ascent: 15,
            descent: 5,
            average_width: average,
            max_width: maximum,
            space_width: 8,
        };
        for (observed, source, expected) in [
            (
                ObservedFontPxMetrics::Native(probe),
                FontMetricSource::OpenedFontProbe,
                average,
            ),
            (
                ObservedFontPxMetrics::Tables(probe),
                FontMetricSource::OpenedFontTables,
                maximum,
            ),
        ] {
            let mut service = catalog.metrics_service();
            let family = "monospace";
            assert!(
                service.font_resolver.family_prefers_monospace(family),
                "the fixture must exercise the fallback monospace policy"
            );
            let size = size as f32;
            let key = service.cache_key(family, 400, false, size);
            let mut handle = service
                .materialized_font_for_face(family, 400, false, size)
                .expect("materialized fixture font");
            // Replay identical aggregate values from each origin through the
            // real materialized cache and frame publication entry point.
            handle.px_metrics = Some(observed);
            service
                .resolved_face_font_cache
                .insert(key.clone(), Some(handle));

            let FrameCellGeometry::Graphic(geometry) = service.frame_cell_geometry(
                family,
                400,
                false,
                size,
                FrameFontDomain::for_frame(true, size),
            ) else {
                panic!("graphic frame geometry");
            };
            assert_eq!(service.metrics_cache[&key].source, source);
            assert_eq!(geometry.font_size.get(), size);
            assert_eq!(geometry.metrics.char_width, expected as f32);
            assert_eq!(geometry.metrics.space_width, 8.0);
        }
    }
}

#[test]
fn frame_cell_metrics_for_proportional_use_ascii_average_not_space() {
    let mut widths = [5.0f32; 128];
    widths[b' ' as usize] = 3.0;
    widths[b'i' as usize] = 2.0;
    widths[b'W' as usize] = 11.0;

    let advances = FontAdvanceMetrics::from_ascii_widths(3.0, &widths);
    let cell = FrameCellMetrics::derive(
        false,
        13.0,
        FontVerticalMetrics {
            ascent: 12.0,
            descent: 4.0,
            line_height: 16.0,
        },
        advances,
    );

    assert_eq!(cell.column_width, advances.average_width);
    assert_ne!(cell.column_width, advances.space_width);
    assert_ne!(cell.column_width, advances.max_width);
}

#[test]
fn frame_cell_metrics_keeps_realized_line_height() {
    // A healthy backend answer must pass through untouched.
    let widths = [8.0f32; 128];
    let advances = FontAdvanceMetrics::from_ascii_widths(8.0, &widths);
    let cell = FrameCellMetrics::derive(
        true,
        14.0,
        FontVerticalMetrics {
            ascent: 12.0,
            descent: 4.0,
            line_height: 18.0,
        },
        advances,
    );
    assert_eq!(cell.line_height, 18.0);
    assert_eq!(cell.ascent, 12.0);
    assert_eq!(cell.descent, 4.0);
}

#[test]
fn frame_cell_metrics_falls_back_when_backend_reports_no_valid_advances() {
    let widths = [0.0f32; 128];

    let advances = FontAdvanceMetrics::from_ascii_widths(0.0, &widths);
    let cell = FrameCellMetrics::derive(
        true,
        13.0,
        FontVerticalMetrics {
            ascent: 12.0,
            descent: 4.0,
            line_height: 16.0,
        },
        advances,
    );

    assert_eq!(cell.column_width, 13.0 * 0.6);
    assert_eq!(cell.confidence, MetricConfidence::Degraded);
}

#[test]
fn degraded_cell_width_uses_the_effective_opened_size() {
    let advances = FontAdvanceMetrics::from_ascii_widths(0.0, &[0.0; 128]);
    let cell = derive_observed_frame_cell_metrics(
        true,
        12.6,
        GraphicFontSizePx::new(13.0),
        FontVerticalMetrics {
            ascent: 10.0,
            descent: 3.0,
            line_height: 13.0,
        },
        advances,
    );

    assert_eq!(cell.column_width, 13.0 * 0.6);
    assert_ne!(cell.column_width, 12.6 * 0.6);
}

#[test]
fn unrealized_gui_font_size_never_publishes_placeholder_cell_metrics() {
    let mut service = crate::font::metrics::test_catalog::metrics_service();

    // Issue #282: an early GUI redisplay can observe the default face before
    // its requested pixel size has been realized.  This test deliberately
    // enters through the public measurement seam: backend-local 1px clamps
    // must not turn the unrealized state into a publishable 1x2/1x3 cell.
    let FrameCellGeometry::Graphic(geometry) = service.frame_cell_geometry(
        "monospace",
        400,
        false,
        0.0,
        FrameFontDomain::for_frame(true, 16.0),
    ) else {
        panic!("a window-system frame must produce graphic geometry");
    };
    assert_eq!(geometry.font_size.get(), 16.0);

    assert!(
        geometry.metrics.char_width > 1.0,
        "unrealized GUI font escaped as a {}px-wide cell",
        geometry.metrics.char_width
    );
    assert!(
        geometry.metrics.line_height > 3.0,
        "unrealized GUI font escaped as a {}px-tall cell",
        geometry.metrics.line_height
    );
}

#[test]
fn frame_cell_geometry_keeps_graphic_and_terminal_domains_distinct() {
    let mut service = crate::font::metrics::test_catalog::metrics_service();

    assert!(matches!(
        service.frame_cell_geometry(
            "monospace",
            400,
            false,
            16.0,
            FrameFontDomain::for_frame(false, 16.0),
        ),
        FrameCellGeometry::TerminalCell
    ));
}

#[test]
fn frame_cell_geometry_reuses_the_effective_size_from_its_metric_observation() {
    let mut service = crate::font::metrics::test_catalog::metrics_service();
    let requested_size = 12.6;
    let key = MetricsCacheKey::new(
        "monospace",
        400,
        false,
        requested_size,
        neomacs_display_protocol::geometry::DeviceScale::new(1.0).expect("unit scale"),
    );
    let effective_size = service
        .materialized_font_for_face("monospace", 400, false, requested_size)
        .and_then(|font| font.px_metrics)
        .map(|metrics| metrics.metrics().pixel_size as f32)
        .expect("test font must expose probed pixel metrics");

    let _ = service.font_metrics("monospace", 400, false, requested_size);
    // Simulate the exact font becoming temporarily unavailable after metrics
    // were observed.  Frame publication must consume the cached observation,
    // not perform a second selection and pair a different size with it.
    service.resolved_face_font_cache.insert(key, None);

    let FrameCellGeometry::Graphic(geometry) = service.frame_cell_geometry(
        "monospace",
        400,
        false,
        requested_size,
        FrameFontDomain::for_frame(true, requested_size),
    ) else {
        panic!("a window-system frame must produce graphic geometry");
    };

    assert_eq!(geometry.font_size.get(), effective_size);
    let image_font = service
        .image_font_context_for_selection(RealizedFaceFontSelection::new(
            "monospace",
            400,
            false,
            requested_size,
        ))
        .expect("the cached opened font must remain available to images");
    assert_eq!(image_font.pixel_size().get(), effective_size as u32);
}

#[cfg(target_os = "linux")]
#[test]
fn selected_font_probe_observes_vertical_and_advance_metrics_at_one_size() {
    let mut service = crate::font::metrics::test_catalog::metrics_service();
    let family = "monospace";
    let requested_size = 12.6;
    let key = MetricsCacheKey::new(
        family,
        400,
        false,
        requested_size,
        neomacs_display_protocol::geometry::DeviceScale::new(1.0).expect("unit scale"),
    );
    service.resolved_face_font_cache.insert(key.clone(), None);

    let FrameCellGeometry::Graphic(geometry) = service.frame_cell_geometry(
        family,
        400,
        false,
        requested_size,
        FrameFontDomain::for_frame(true, requested_size),
    ) else {
        panic!("a window-system frame must produce graphic geometry");
    };
    let observation = service.metrics_cache[&key];
    assert_eq!(observation.source, FontMetricSource::SelectedFontProbe);

    let (font_id, _) = service.selected_font_id_and_space_width(family, 400, false, requested_size);
    let face = service
        .font_system
        .db()
        .face(font_id.expect("selected font"))
        .expect("selected face");
    // Attested GNU 31.1 gives this Noto Sans Mono file average widths 7 with
    // full hinting and 8 with slight hinting at 13 px. Compare observations
    // from the fixture's own authority, rather than the host's system policy.
    let probe = service
        .probe_font_px_metrics(
            &fontdb_face_file(face).expect("file-backed selected face"),
            face.index,
            geometry.font_size.get() as u32,
            None,
        )
        .expect("selected face metrics");
    let expected = FrameCellMetrics::derive(
        service.font_resolver.family_prefers_monospace(family),
        geometry.font_size.get(),
        FontVerticalMetrics {
            ascent: probe.ascent as f32,
            descent: probe.descent as f32,
            line_height: probe.height as f32,
        },
        FontAdvanceMetrics::from_font_probe(probe),
    );

    assert_eq!(geometry.metrics.char_width, expected.column_width);
    assert_eq!(geometry.metrics.space_width, probe.space_width as f32);
}

#[test]
fn fill_ascii_widths_cached() {
    let mut svc = make_svc();
    let w1 = svc.fill_ascii_widths("monospace", 400, false, 14.0);
    let w2 = svc.fill_ascii_widths("monospace", 400, false, 14.0);
    // Second call should return exact same values from cache
    for i in 0..128 {
        assert_eq!(w1[i], w2[i], "cache mismatch at index {i}");
    }
}

#[test]
fn fill_ascii_widths_different_sizes_differ() {
    let mut svc = make_svc();
    let w14 = svc.fill_ascii_widths("monospace", 400, false, 14.0);
    let w28 = svc.fill_ascii_widths("monospace", 400, false, 28.0);
    // At a larger size, 'A' (index 65) should be wider
    assert!(
        w28[65] > w14[65],
        "28px A ({}) should be wider than 14px A ({})",
        w28[65],
        w14[65]
    );
}

// ---------------------------------------------------------------
// font_metrics
// ---------------------------------------------------------------

#[test]
fn font_metrics_positive_values() {
    let mut svc = make_svc();
    let m = svc.font_metrics("monospace", 400, false, 14.0);
    assert!(
        m.ascent > 0.0,
        "ascent should be positive, got {}",
        m.ascent
    );
    assert!(
        m.descent > 0.0,
        "descent should be positive, got {}",
        m.descent
    );
    assert!(
        m.line_height > 0.0,
        "line_height should be positive, got {}",
        m.line_height
    );
    assert!(
        m.char_width > 0.0,
        "char_width should be positive, got {}",
        m.char_width
    );
}

#[test]
fn font_metrics_line_height_gte_ascent() {
    let mut svc = make_svc();
    let m = svc.font_metrics("monospace", 400, false, 14.0);
    assert!(
        m.line_height >= m.ascent,
        "line_height ({}) should be >= ascent ({})",
        m.line_height,
        m.ascent
    );
}

#[test]
fn font_metrics_scales_with_size() {
    let mut svc = make_svc();
    let m14 = svc.font_metrics("monospace", 400, false, 14.0);
    let m28 = svc.font_metrics("monospace", 400, false, 28.0);
    assert!(
        m28.char_width > m14.char_width,
        "28px char_width ({}) should be > 14px ({})",
        m28.char_width,
        m14.char_width
    );
    assert!(
        m28.line_height > m14.line_height,
        "28px line_height ({}) should be > 14px ({})",
        m28.line_height,
        m14.line_height
    );
}

#[test]
fn font_metrics_cached() {
    let mut svc = make_svc();
    let m1 = svc.font_metrics("monospace", 400, false, 14.0);
    let m2 = svc.font_metrics("monospace", 400, false, 14.0);
    assert_eq!(m1.ascent, m2.ascent);
    assert_eq!(m1.descent, m2.descent);
    assert_eq!(m1.char_width, m2.char_width);
    assert_eq!(m1.line_height, m2.line_height);
}

#[cfg(not(target_os = "macos"))]
#[test]
fn font_metrics_match_selected_font_face_table_metrics() {
    let mut svc = make_svc();
    let family = "monospace";
    let weight = 400;
    let italic = false;
    let font_size = 14.0;
    let fm = svc.font_metrics(family, weight, italic, font_size);

    let (font_id, _) = svc.selected_font_id_and_space_width(family, weight, italic, font_size);
    let expected = svc
        .font_metrics_from_selected_face(font_id.expect("selected font id"), font_size)
        .expect("selected font table metrics");

    assert!(
        (fm.line_height - expected.line_height).abs() < 0.01,
        "expected line height {:.3}, got {:.3}",
        expected.line_height,
        fm.line_height
    );
    assert!(
        (fm.ascent - expected.ascent).abs() < 0.01,
        "expected ascent {:.3}, got {:.3}",
        expected.ascent,
        fm.ascent
    );
    assert!(
        (fm.descent - expected.descent).abs() < 0.01,
        "expected descent {:.3}, got {:.3}",
        expected.descent,
        fm.descent
    );
}

#[cfg(target_os = "macos")]
#[test]
fn font_metrics_match_the_selected_core_text_face() {
    use crate::font::resolver::FontEntityQuery;
    use crate::font_backend::{CoreTextBackend, FontBackend, ProcessFontRegistration};
    let path = neomacs_test_fonts::hack_italic_3_003();
    let bytes = std::fs::read(path).expect("pinned Hack Italic bytes");
    let face = ttf_parser::Face::parse(&bytes, 0).expect("pinned Hack Italic face");
    let postscript = face
        .names()
        .into_iter()
        .find(|name| name.name_id == ttf_parser::name_id::POST_SCRIPT_NAME && name.is_unicode())
        .and_then(|name| name.to_string())
        .expect("pinned fixture PostScript name");
    let _registration = ProcessFontRegistration::new(path);
    let resolver = crate::font::resolver::FontResolver::new(Box::new(CoreTextBackend::default()));
    let discovered = resolver
        .resolve_entity(&FontEntityQuery::new(None).with_postscript_name(&postscript))
        .expect("registered fixture appears in CoreText");
    assert_eq!(
        std::path::Path::new(
            discovered
                .matched
                .file_path()
                .expect("registered fixture URL")
        )
        .canonicalize()
        .unwrap(),
        path.canonicalize().unwrap()
    );
    let family = discovered.matched.family().to_owned();
    let weight = 400;
    let italic = true;
    let catalog = crate::font::metrics::test_catalog::TestFontCatalog::from_files(&[path])
        .expect("isolated pinned font database");
    let mut svc =
        FontMetricsService::from_font_system_and_resolver(catalog.font_system(), resolver);
    let font_size = 14.0;
    let matched = svc
        .platform_primary_match(&family, weight, italic, font_size)
        .expect("registered CoreText primary");
    assert_eq!(
        std::path::Path::new(matched.file_path().expect("registered primary URL"))
            .canonicalize()
            .unwrap(),
        path.canonicalize().unwrap()
    );
    let expected = crate::font_backend::CoreTextBackend::default()
        .cell_metrics(&matched, font_size)
        .expect("CoreText selected-face metrics");

    let actual = svc.font_metrics(&family, weight, italic, font_size);

    assert_eq!(actual.ascent, expected.ascent as f32);
    assert_eq!(actual.descent, expected.descent as f32);
    assert_eq!(actual.line_height, expected.height as f32);
    assert_eq!(actual.space_width, expected.space_width as f32);
}

#[cfg(target_os = "linux")]
#[test]
fn selected_face_vertical_metrics_use_the_gnu_freetype_probe() {
    let mut svc = make_svc();
    let font_size = 10.0;
    let fixture = svc
        .font_system
        .db()
        .faces()
        .filter_map(|face| {
            let file = fontdb_face_file(face)?;
            let probed = crate::font::probe::probe_font_px_metrics(
                &file,
                face.index,
                font_size as u32,
                None,
            )?;
            let table = svc
                .font_system
                .db()
                .with_face_data(face.id, |data, index| {
                    let parsed = TtfFace::parse(data, index).ok()?;
                    let scale = font_size / f32::from(parsed.units_per_em().max(1));
                    Some((
                        (f32::from(parsed.ascender()) * scale).ceil(),
                        (f32::from(-parsed.descender()) * scale).ceil(),
                    ))
                })
                .flatten()?;
            ((table.0 as i32, table.1 as i32) != (probed.ascent, probed.descent))
                .then_some((face.id, file, probed))
        })
        .next()
        .expect("installed font whose hinted FreeType metrics differ from raw TTF rounding");

    let actual = svc
        .font_metrics_from_selected_face(fixture.0, font_size)
        .expect("selected font metrics");
    assert_eq!(
        (actual.ascent as i32, actual.descent as i32),
        (fixture.2.ascent, fixture.2.descent),
        "layout must use GNU/Cairo-compatible hinted metrics for {}",
        fixture.1
    );
}

#[cfg(unix)]
struct FixedPrimaryFontBackend {
    file: String,
    face_index: u32,
    slant: FontSlant,
    size: crate::font_backend::PlatformFontSize,
}

#[cfg(unix)]
struct FixedCharFontBackend {
    matched: crate::font_backend::PlatformFontCandidate,
}

#[cfg(unix)]
struct FixedNativeMemoryFontBackend {
    candidate: crate::font_backend::PlatformFontCandidate,
    asset: neomacs_display_protocol::font::FontMemoryAsset,
}

struct NoCandidateFontBackend;

struct NativeMetricsPrimaryBackend {
    candidates: Vec<crate::font_backend::PlatformFontCandidate>,
    metrics: crate::font_backend::PlatformFontDesignMetrics,
}

impl crate::font_backend::FontBackend for NativeMetricsPrimaryBackend {
    fn test_foundry_for_file(&self, _file: &str) -> Option<String> {
        None
    }

    fn kind(&self) -> FontBackendKind {
        FontBackendKind::CoreText
    }

    fn list_families(&self) -> Vec<crate::font_backend::FontFamilyName> {
        Vec::new()
    }

    fn resolve_family(&self, family: &str) -> String {
        family.to_owned()
    }

    fn family_prefers_monospace(&self, _family: &str) -> bool {
        true
    }

    fn list_candidates(
        &self,
        query: &crate::font_backend::FontCandidateQuery,
    ) -> Vec<crate::font_backend::FontCandidate> {
        self.candidates
            .iter()
            .filter(|candidate| {
                query
                    .scope
                    .queried_family()
                    .is_none_or(|family| candidate.metadata.family == family)
            })
            .cloned()
            .map(|matched| crate::font_backend::FontCandidate { matched })
            .collect()
    }

    fn design_metrics(
        &self,
        _matched: &crate::font_backend::PlatformFontMatch,
    ) -> Option<crate::font_backend::PlatformFontDesignMetrics> {
        Some(self.metrics)
    }

    fn advance_catalog_generation(&mut self) {}

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        crate::font::catalog::FontCatalogChange::Unchanged
    }
}

struct ChangingCatalogBackend {
    catalog: crate::font::metrics::test_catalog::TestFontCatalog,
    pending: std::sync::Arc<std::sync::atomic::AtomicBool>,
    advances: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// `0` keeps each poll as its own event. A shared non-zero value is one
    /// process-wide publication. Services that hold the same `Arc` see a
    /// later store as the next publication.
    generation: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

struct RecordingFamilyShaper {
    observed_family: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

impl crate::text_shaper::TextShaper for RecordingFamilyShaper {
    fn shape_run(
        &mut self,
        _font_system: &mut cosmic_text::FontSystem,
        _text: &str,
        attrs: &cosmic_text::Attrs<'_>,
        _font_size: f32,
        _line_height: f32,
        _direction: crate::text_shaper::TextShapeDirection,
    ) -> Vec<ShapedGlyph> {
        let family = match attrs.family {
            cosmic_text::Family::Name(name) => name.to_string(),
            cosmic_text::Family::Serif => "serif".to_string(),
            cosmic_text::Family::SansSerif => "sans-serif".to_string(),
            cosmic_text::Family::Cursive => "cursive".to_string(),
            cosmic_text::Family::Fantasy => "fantasy".to_string(),
            cosmic_text::Family::Monospace => "monospace".to_string(),
        };
        *self.observed_family.lock().unwrap() = Some(family);
        Vec::new()
    }
}

impl crate::font_backend::FontBackend for NoCandidateFontBackend {
    fn test_foundry_for_file(&self, _file: &str) -> Option<String> {
        None
    }

    fn kind(&self) -> FontBackendKind {
        FontBackendKind::Fontconfig
    }

    fn list_families(&self) -> Vec<crate::font_backend::FontFamilyName> {
        Vec::new()
    }

    fn resolve_family(&self, family: &str) -> String {
        family.to_string()
    }

    fn family_prefers_monospace(&self, _family: &str) -> bool {
        true
    }

    fn list_candidates(
        &self,
        _query: &crate::font_backend::FontCandidateQuery,
    ) -> Vec<crate::font_backend::FontCandidate> {
        Vec::new()
    }

    fn advance_catalog_generation(&mut self) {}

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        crate::font::catalog::FontCatalogChange::Unchanged
    }
}

impl crate::font_backend::FontBackend for ChangingCatalogBackend {
    fn test_catalog(&self) -> crate::font::metrics::test_catalog::TestFontCatalogSource {
        crate::font::metrics::test_catalog::TestFontCatalogSource::Fixture(self.catalog.clone())
    }

    fn test_foundry_for_file(&self, _file: &str) -> Option<String> {
        None
    }

    fn kind(&self) -> FontBackendKind {
        FontBackendKind::Fontconfig
    }

    fn list_families(&self) -> Vec<crate::font_backend::FontFamilyName> {
        Vec::new()
    }

    fn resolve_family(&self, family: &str) -> String {
        family.to_owned()
    }

    fn family_prefers_monospace(&self, _family: &str) -> bool {
        true
    }

    fn list_candidates(
        &self,
        _query: &crate::font_backend::FontCandidateQuery,
    ) -> Vec<crate::font_backend::FontCandidate> {
        Vec::new()
    }

    fn advance_catalog_generation(&mut self) {
        self.advances
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        if self
            .pending
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            crate::font::catalog::FontCatalogChange::Changed
        } else {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    fn published_catalog_generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Acquire)
    }
}

#[test]
fn font_metrics_consumes_native_catalog_changes_once_at_a_safe_point() {
    let pending = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let advances = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(ChangingCatalogBackend {
            catalog: crate::font::metrics::test_catalog::standard_catalog().clone(),
            pending: std::sync::Arc::clone(&pending),
            advances: std::sync::Arc::clone(&advances),
            generation: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }));
    let initial = svc.font_catalog_generation();

    assert!(!svc.synchronize_font_catalog().changed());
    pending.store(true, std::sync::atomic::Ordering::Release);
    let before_source = svc.test_catalog();
    let update = svc.synchronize_font_catalog();
    assert!(update.changed());
    assert_eq!(svc.test_catalog(), before_source);
    assert_eq!(update.generation(), initial.next());
    assert_eq!(advances.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert!(!svc.synchronize_font_catalog().changed());
    assert_eq!(advances.load(std::sync::atomic::Ordering::Relaxed), 1);
}

#[test]
fn native_catalog_and_wayland_preferences_coalesce_into_one_font_generation() {
    use neomacs_display_protocol::{
        DesktopFontHinting, DesktopFontRenderOptions, GraphicalBackend,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    };
    let pending = Arc::new(AtomicBool::new(false));
    let advances = Arc::new(AtomicUsize::new(0));
    let mut service = make_svc();
    service
        .font_resolver
        .replace_backend(Box::new(ChangingCatalogBackend {
            catalog: crate::font::metrics::test_catalog::standard_catalog().clone(),
            pending: Arc::clone(&pending),
            advances: Arc::clone(&advances),
            generation: Arc::new(AtomicU64::new(0)),
        }));
    let display = GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::Wayland);
    service.set_display_identity(display.clone());
    let before = service.font_catalog_generation();
    let before_advances = advances.load(Ordering::Relaxed);
    pending.store(true, Ordering::Release);
    assert!(
        display.observe_font_render_options(DesktopFontRenderOptions {
            hinting: DesktopFontHinting::Full,
            ..Default::default()
        })
    );
    let update = service.synchronize_font_catalog();
    assert!(update.changed());
    assert!(update.catalog.changed());
    assert!(update.rendering_changed);
    assert_eq!(update.generation(), before.next());
    assert_eq!(advances.load(Ordering::Relaxed), before_advances + 1);
    assert!(!service.synchronize_font_catalog().changed());
    assert_eq!(advances.load(Ordering::Relaxed), before_advances + 1);
}

#[cfg(unix)]
impl crate::font_backend::FontBackend for FixedCharFontBackend {
    fn test_foundry_for_file(&self, _file: &str) -> Option<String> {
        None
    }

    fn kind(&self) -> FontBackendKind {
        FontBackendKind::Fontconfig
    }

    fn list_families(&self) -> Vec<crate::font_backend::FontFamilyName> {
        Vec::new()
    }

    fn resolve_family(&self, family: &str) -> String {
        family.to_string()
    }

    fn family_prefers_monospace(&self, _family: &str) -> bool {
        true
    }

    fn list_candidates(
        &self,
        _query: &crate::font_backend::FontCandidateQuery,
    ) -> Vec<crate::font_backend::FontCandidate> {
        vec![crate::font_backend::FontCandidate {
            matched: self.matched.clone(),
        }]
    }

    fn advance_catalog_generation(&mut self) {}

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        crate::font::catalog::FontCatalogChange::Unchanged
    }
}

#[cfg(unix)]
impl crate::font_backend::FontBackend for FixedPrimaryFontBackend {
    fn test_foundry_for_file(&self, _file: &str) -> Option<String> {
        None
    }

    fn kind(&self) -> FontBackendKind {
        FontBackendKind::Fontconfig
    }

    fn list_families(&self) -> Vec<crate::font_backend::FontFamilyName> {
        Vec::new()
    }

    fn resolve_family(&self, family: &str) -> String {
        family.to_string()
    }

    fn family_prefers_monospace(&self, _family: &str) -> bool {
        false
    }

    fn list_candidates(
        &self,
        query: &crate::font_backend::FontCandidateQuery,
    ) -> Vec<crate::font_backend::FontCandidate> {
        vec![crate::font_backend::FontCandidate {
            matched: platform_file_candidate(
                ResolvedFontIdentity::from_file(&self.file, self.face_index, None),
                crate::font_backend::PlatformFontMetadata {
                    foundry: None,
                    family: match &query.scope {
                        crate::font_backend::FontCandidateScope::Family(family)
                        | crate::font_backend::FontCandidateScope::NativeFallback {
                            base_family: family,
                        } => family.as_str().to_owned(),
                        crate::font_backend::FontCandidateScope::All => "Fixture".to_owned(),
                    },
                    weight: Some(query.requested_weight),
                    slant: if query.requested_slant.is_italic() {
                        FontSlant::Italic
                    } else {
                        self.slant
                    },
                    width: Some(query.requested_width),
                    spacing: Some(100),
                    design_metrics: None,
                    size: self.size,
                },
            ),
        }]
    }

    fn advance_catalog_generation(&mut self) {}

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        crate::font::catalog::FontCatalogChange::Unchanged
    }
}

#[cfg(unix)]
impl crate::font_backend::FontBackend for FixedNativeMemoryFontBackend {
    fn test_foundry_for_file(&self, _file: &str) -> Option<String> {
        None
    }

    fn kind(&self) -> FontBackendKind {
        FontBackendKind::CoreText
    }

    fn list_families(&self) -> Vec<crate::font_backend::FontFamilyName> {
        Vec::new()
    }

    fn resolve_family(&self, family: &str) -> String {
        family.to_owned()
    }

    fn family_prefers_monospace(&self, _family: &str) -> bool {
        true
    }

    fn list_candidates(
        &self,
        _query: &crate::font_backend::FontCandidateQuery,
    ) -> Vec<crate::font_backend::FontCandidate> {
        vec![crate::font_backend::FontCandidate {
            matched: self.candidate.clone(),
        }]
    }

    fn finalize_match(
        &self,
        matched: crate::font_backend::PlatformFontCandidate,
    ) -> Option<crate::font_backend::PlatformFontMatch> {
        matches!(
            &matched.locator,
            crate::font_backend::PlatformFontCandidateLocator::Native
        )
        .then(|| matched.into_memory_match(self.asset.clone()))
        .flatten()
    }

    fn advance_catalog_generation(&mut self) {}

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        crate::font::catalog::FontCatalogChange::Unchanged
    }
}

#[cfg(unix)]
#[test]
fn explicit_primary_font_uses_fontconfig_static_file_when_cosmic_would_fallback() {
    let mut svc = make_svc();
    let requested_family = "neomacs-missing-primary-font-fixture";
    let cosmic_fallback = svc
        .cosmic_probe_file(requested_family, 400, false)
        .expect("cosmic fallback file");
    let target = svc
        .font_system
        .db()
        .faces()
        .filter_map(fontdb_face_file)
        .find(|file| {
            file != &cosmic_fallback
                && crate::font::probe::named_instance_wght_values(file, 0).is_empty()
        })
        .expect("different static font file");
    svc.font_resolver
        .replace_backend(Box::new(FixedPrimaryFontBackend {
            file: target.clone(),
            face_index: 0,
            slant: FontSlant::Normal,
            size: crate::font_backend::PlatformFontSize::Scalable,
        }));
    let resolved = svc
        .resolved_font_for_char(' ', requested_family, 400, false, 10.0)
        .expect("resolved primary font");
    assert_eq!(
        resolved.identity.file_path.as_deref(),
        Some(target.as_str()),
        "fontconfig's primary file is GNU's authority even when it is static"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn resolved_face_preserves_an_exact_freetype_bitmap_realization() {
    use neomacs_display_protocol::font::{FontReplay, GlyphSampling};

    let fixture = test_font_path(neomacs_test_fonts::spleen_2_2_0().pcf_gz());
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(FixedPrimaryFontBackend {
            file: fixture.clone(),
            face_index: 0,
            slant: FontSlant::Normal,
            size: crate::font_backend::PlatformFontSize::Unknown,
        }));
    let resolved = svc
        .resolved_font_for_face("Spleen", 400, false, 16.0)
        .expect("the exact bitmap face is a drawable realization");

    assert_eq!(
        resolved.identity.file_path.as_deref(),
        Some(fixture.as_str())
    );
    assert!(matches!(
        resolved.replay,
        FontReplay::FreeTypeBitmap {
            sampling: GlyphSampling::Nearest,
            ..
        }
    ));
    assert_eq!(resolved.ascent_px, 12.0);
    assert_eq!(resolved.descent_px, 4.0);
    assert_eq!(resolved.space_advance_px, 8.0);
    assert_eq!(
        svc.char_width('\u{a9}', "Spleen", 400, false, 16.0),
        8.0,
        "non-ASCII measurement must use the same exact bitmap face"
    );
    let selected = svc
        .select_font_for_char('\u{a9}', "Spleen", 400, false, 16.0)
        .expect("bitmap glyph selection");
    assert_eq!(selected.resolved.identity, resolved.identity);
    assert!(selected.glyph_code.is_some());
}

#[cfg(target_os = "linux")]
#[test]
fn fixed_bitmap_clusters_publish_exact_freetype_glyph_ids() {
    let fixture = test_font_path(neomacs_test_fonts::spleen_2_2_0().bdf());
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(FixedPrimaryFontBackend {
            file: fixture,
            face_index: 0,
            slant: FontSlant::Normal,
            size: crate::font_backend::PlatformFontSize::Unknown,
        }));

    let (glyphs, fonts) = svc
        .resolved_glyphs_for_cluster("A©", "Spleen", 400, false, 16.0)
        .expect("bitmap cluster must cross the exact glyph replay boundary");

    assert_eq!(glyphs.len(), 2);
    assert_eq!(fonts.len(), 1);
    assert!(matches!(
        fonts[0].replay,
        neomacs_display_protocol::font::FontReplay::FreeTypeBitmap { .. }
    ));
    assert_eq!(glyphs[0].cluster_start, 0);
    assert_eq!(glyphs[0].cluster_end, 1);
    assert_eq!(glyphs[1].cluster_start, 1);
    assert_eq!(glyphs[1].cluster_end, 3);
    assert!(glyphs.iter().all(|glyph| glyph.glyph_id.get() > 0));
}

#[cfg(target_os = "linux")]
#[test]
fn bitmap_cluster_never_substitutes_notdef_for_an_uncovered_scalar() {
    let fixture = test_font_path(neomacs_test_fonts::spleen_2_2_0().bdf());
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(FixedPrimaryFontBackend {
            file: fixture,
            face_index: 0,
            slant: FontSlant::Normal,
            size: crate::font_backend::PlatformFontSize::Unknown,
        }));

    let (glyphs, _) = svc
        .resolved_glyphs_for_cluster("©好", "Spleen", 400, false, 16.0)
        .expect("an uncovered scalar must take an explicit fallback path");

    assert!(
        glyphs.iter().all(|glyph| glyph.glyph_id.get() != 0),
        "GNU's font driver reports an invalid code and retries fallback; it never publishes .notdef"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn bitmap_realization_publishes_the_selected_strikes_effective_logical_size() {
    let fixture = test_font_path(neomacs_test_fonts::spleen_2_2_0().otb());
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(FixedPrimaryFontBackend {
            file: fixture,
            face_index: 0,
            slant: FontSlant::Normal,
            size: crate::font_backend::PlatformFontSize::Unknown,
        }));

    let resolved = svc
        .resolved_font_for_face("Spleen", 400, false, 11.0)
        .expect("nearest fixed strike");

    assert_eq!(resolved.pixel_size, 16.0);
}

#[cfg(unix)]
#[test]
fn resolved_face_preserves_an_exact_decoded_woff_realization() {
    let fixture = test_font_path(neomacs_test_fonts::spleen_2_2_0().woff());
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(FixedPrimaryFontBackend {
            file: fixture.clone(),
            face_index: 0,
            slant: FontSlant::Normal,
            size: crate::font_backend::PlatformFontSize::Scalable,
        }));
    let platform = svc
        .platform_primary_match("Spleen 8x16", 400, false, 16.0)
        .expect("shared source adapter accepts WOFF");
    assert!(
        svc.fontdb_face_for_platform_match(&platform).is_some(),
        "decoded binary face id must survive pinning"
    );

    let resolved = svc
        .resolved_font_for_face("Spleen 8x16", 400, false, 16.0)
        .expect("decoded WOFF must remain materializable after selection");

    assert_eq!(
        resolved.identity.file_path.as_deref(),
        Some(fixture.as_str())
    );
    assert_eq!(resolved.replay, swash_replay_for(&resolved.identity));
}

#[cfg(unix)]
#[test]
fn url_less_native_candidate_publishes_its_finalized_memory_asset() {
    use neomacs_display_protocol::font::{FontMemoryAsset, FontOutlineAsset};
    use std::sync::Arc;

    let path = neomacs_test_fonts::spleen_2_2_0().woff();
    let mut db = fontdb::Database::new();
    let decoded =
        neomacs_font_materializer::FontFileCache::open_file(&mut db, &path.to_string_lossy(), 0)
            .expect("decode downloaded WOFF fixture");
    let bytes = decoded
        .into_iter()
        .find_map(|id| match &db.face(id)?.source {
            fontdb::Source::SharedFile(_, bytes) => Some(bytes.as_ref().as_ref().to_vec()),
            fontdb::Source::File(_) | fontdb::Source::Binary(_) => None,
        })
        .expect("decoded standalone SFNT bytes");
    let identity = ResolvedFontIdentity::from_native_with_variations(
        FontBackendKind::CoreText,
        "coretext:test:Spleen#0".to_owned(),
        0,
        Some("Spleen-8x16".to_owned()),
        Vec::new(),
    );
    let asset = FontMemoryAsset::new(identity.stable_key.clone(), Arc::new(bytes), 0)
        .expect("native-memory fixture");
    let candidate = crate::font_backend::PlatformFontCandidate {
        identity: identity.clone(),
        locator: crate::font_backend::PlatformFontCandidateLocator::Native,
        metadata: crate::font_backend::PlatformFontMetadata {
            foundry: None,
            family: "Native Spleen".to_owned(),
            weight: Some(400),
            slant: FontSlant::Normal,
            width: Some(FontWidth::Normal),
            spacing: Some(100),
            design_metrics: None,
            size: crate::font_backend::PlatformFontSize::Scalable,
        },
    };
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(FixedNativeMemoryFontBackend {
            candidate,
            asset: asset.clone(),
        }));

    let resolved = svc
        .resolved_font_for_face("Native Spleen", 400, false, 16.0)
        .expect("materialize URL-less native winner");

    assert_eq!(resolved.identity, identity);
    assert_eq!(
        resolved.replay,
        FontReplay::Swash {
            asset: FontOutlineAsset::Memory(asset)
        }
    );
}

#[cfg(unix)]
#[test]
fn scalable_color_bitmap_keeps_exact_platform_identity_at_requested_size() {
    let fixture = test_font_path(neomacs_test_fonts::noto_color_emoji_2_051().to_owned());
    let identity = ResolvedFontIdentity::from_file(&fixture, 0, Some("NotoColorEmoji".into()));
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(FixedCharFontBackend {
            matched: platform_file_candidate(
                identity.clone(),
                crate::font_backend::PlatformFontMetadata {
                    foundry: None,
                    family: "Noto Color Emoji".to_owned(),
                    weight: Some(400),
                    slant: FontSlant::Normal,
                    width: Some(FontWidth::Normal),
                    spacing: Some(100),
                    design_metrics: None,
                    // Fontconfig reports Noto Color Emoji as scalable even
                    // though FreeType exposes one CBDT/CBLC bitmap strike.
                    size: crate::font_backend::PlatformFontSize::Scalable,
                },
            ),
        }));

    let resolved = svc
        .resolved_font_for_char('\u{1f600}', "monospace", 400, false, 14.0)
        .expect("GNU/Cairo can realize the scalable color bitmap face");

    assert_eq!(resolved.identity, identity);
    assert_eq!(resolved.replay, swash_replay_for(&resolved.identity));
    assert_eq!(resolved.pixel_size, 14.0);
}

fn fixture_properties(pixel_size: f32, family: &str) -> FontInstanceProperties {
    FontInstanceProperties {
        spacing: None,
        family: family.to_owned(),
        full_name: None,
        postscript_name: None,
        weight: 400,
        slant: FontSlantKind::Normal,
        width: 5,
        ascent_px: pixel_size,
        descent_px: 0.0,
        space_advance_px: pixel_size * 0.6,
        glyph_advance: ResolvedFontAdvance::IntegerPerGlyph,
        raster_policy: neomacs_display_protocol::FaceRasterPolicy::Unmatched,
    }
}

#[test]
fn resolved_font_ids_name_a_complete_realized_instance() {
    use neomacs_display_protocol::font::{BitmapStrikeKey, FontReplay, GlyphSampling};

    let mut svc = make_svc();
    let identity = ResolvedFontIdentity::from_file("/fonts/fixed.pcf", 0, None);
    let strike = |index| FontReplay::FreeTypeBitmap {
        asset: neomacs_display_protocol::font::FontFileAsset::new("/fonts/fixed.pcf", 0)
            .expect("fixture path"),
        strike: BitmapStrikeKey {
            index,
            x_ppem_26_6: i64::from(8 + index) << 6,
            y_ppem_26_6: i64::from(13 + index) << 6,
        },
        sampling: GlyphSampling::Nearest,
        spacing: neomacs_display_protocol::font::FixedFontSpacing::MonospaceOrCharacterCell,
    };
    let intern = |svc: &mut FontMetricsService, replay: FontReplay, size: f32| {
        svc.font_instances
            .intern(identity.clone(), replay, size, || {
                fixture_properties(size, "fixed")
            })
            .id
    };

    let first = intern(&mut svc, strike(0), 13.0);
    assert_eq!(first, intern(&mut svc, strike(0), 13.0));
    assert_ne!(first, intern(&mut svc, strike(1), 14.0));
    assert_ne!(
        intern(&mut svc, swash_replay_for(&identity), 13.0),
        intern(&mut svc, swash_replay_for(&identity), 14.0),
        "metrics-bearing protocol entries at distinct sizes cannot share an id"
    );
}

#[test]
fn interner_owns_the_record_published_under_an_id() {
    // Four builders realize records independently; the interner must hand
    // every later builder the first record for the key, or the id-keyed frame
    // table can carry two records for one id across frames.
    let mut svc = make_svc();
    let identity = ResolvedFontIdentity::from_file("/fonts/one.ttf", 0, None);
    let replay = swash_replay_for(&identity);
    let first = svc
        .font_instances
        .intern(identity.clone(), replay.clone(), 12.0, || {
            fixture_properties(12.0, "First Family")
        });
    let second = svc.font_instances.intern(identity, replay, 12.0, || {
        fixture_properties(12.0, "Second Family")
    });
    assert_eq!(second, first);
    assert_eq!(second.family, "First Family");
}

#[test]
fn font_instance_key_controls_the_published_size() {
    let mut svc = make_svc();
    let identity = ResolvedFontIdentity::from_file("/fonts/one.ttf", 0, None);
    let replay = swash_replay_for(&identity);
    // The observation type cannot supply key fields. Even deliberately large
    // metrics must be published under the size chosen by the instance owner.
    let font = svc
        .font_instances
        .intern(identity.clone(), replay.clone(), 12.0, || {
            fixture_properties(99.0, "Fixture")
        });
    assert_eq!(font.identity, identity);
    assert_eq!(font.replay, replay);
    assert_eq!(
        font.pixel_size, 12.0,
        "the record must describe its interned key, not a builder's size"
    );
}

#[test]
fn catalog_advance_republishes_records_under_stable_ids() {
    // A file replaced in place keeps its id (frames keep referencing it) but
    // must republish its metrics: GNU `font_clear_cache` closes the objects in
    // `FONT_OBJLIST_INDEX` when the font set changes.
    let pending = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let advances = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(ChangingCatalogBackend {
            catalog: crate::font::metrics::test_catalog::standard_catalog().clone(),
            pending: std::sync::Arc::clone(&pending),
            advances: std::sync::Arc::clone(&advances),
            generation: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }));
    let identity = ResolvedFontIdentity::from_file("/fonts/replaced.ttf", 0, None);
    let replay = swash_replay_for(&identity);
    let before = svc
        .font_instances
        .intern(identity.clone(), replay.clone(), 12.0, || {
            fixture_properties(12.0, "Version 1")
        });
    let pinned = svc
        .font_instances
        .intern(identity.clone(), replay.clone(), 12.0, || {
            fixture_properties(12.0, "Version 2")
        });
    assert_eq!(
        pinned, before,
        "within one generation the first record stands"
    );

    pending.store(true, std::sync::atomic::Ordering::Release);
    assert!(svc.synchronize_font_catalog().changed());
    let after = svc.font_instances.intern(identity, replay, 12.0, || {
        fixture_properties(12.0, "Version 2")
    });
    assert_eq!(after.id, before.id, "the id survives the catalog advance");
    assert_eq!(
        after.family, "Version 2",
        "the record is rebuilt from the new file"
    );
    assert_eq!(
        before.family, "Version 1",
        "old snapshots retain their records"
    );
}

#[test]
fn char_first_realization_publishes_the_face_record() {
    // The per-character builder realizes the file before any face does (a
    // fallback-only frame); the pinned record must be the face path's.
    let mut reference = make_svc();
    let face = reference
        .resolved_font_for_face("Monospace", 400, false, 14.0)
        .expect("pinned primary outline face");
    let ch = ['é', 'ü', 'ñ', 'ö']
        .into_iter()
        .find(|ch| {
            reference
                .resolved_font_for_char(*ch, "Monospace", 400, false, 14.0)
                .is_some_and(|font| font.id == face.id)
        })
        .expect("pinned primary covers accented Latin on its own face");

    let mut svc = make_svc();
    let via_char = svc
        .resolved_font_for_char(ch, "Monospace", 400, false, 14.0)
        .expect("covered character");
    let via_face = svc
        .resolved_font_for_face("Monospace", 400, false, 14.0)
        .expect("realized primary font");
    assert_eq!(via_face.id, via_char.id);
    assert_eq!(
        via_face, face,
        "char-first realization must not change the face record"
    );
}

fn native_metrics_fixture_service(
    variations: Vec<neomacs_display_protocol::font::FontVariationCoord>,
) -> (
    FontMetricsService,
    fontdb::ID,
    String,
    crate::font_backend::PlatformFontDesignMetrics,
) {
    let design_metrics = crate::font_backend::PlatformFontDesignMetrics {
        units_per_em: 1000,
        ascent: 1010,
        descent: 300,
        line_gap: 0,
        max_advance: 600,
        space_advance: 600,
        average_advance: 600,
    };
    native_metrics_fixture_service_with_metrics(variations, design_metrics)
}

fn native_metrics_fixture_service_with_metrics(
    variations: Vec<neomacs_display_protocol::font::FontVariationCoord>,
    design_metrics: crate::font_backend::PlatformFontDesignMetrics,
) -> (
    FontMetricsService,
    fontdb::ID,
    String,
    crate::font_backend::PlatformFontDesignMetrics,
) {
    let fixture = test_font_path(neomacs_test_fonts::spleen_2_2_0().woff());
    let mut svc = make_svc();
    let ids = FontFileCache::open_file(svc.font_system.db_mut(), &fixture, 0)
        .expect("decode pinned font fixture");
    let fontdb_id = *ids.first().expect("fixture has a fontdb face");
    let face = svc.font_system.db().face(fontdb_id).expect("fixture face");
    let family = face.families[0].0.clone();
    let identity = ResolvedFontIdentity::from_platform_file_with_variations(
        FontBackendKind::CoreText,
        &fixture,
        face.index,
        Some(face.post_script_name.clone()),
        variations,
    );
    svc.font_resolver
        .replace_backend(Box::new(NativeMetricsPrimaryBackend {
            candidates: vec![platform_file_candidate(
                identity,
                crate::font_backend::PlatformFontMetadata {
                    foundry: None,
                    family: family.clone(),
                    weight: Some(400),
                    slant: FontSlant::Normal,
                    width: Some(FontWidth::Normal),
                    spacing: Some(100),
                    // Exercise the resolver's native-metric enrichment,
                    // not metadata pre-attached to a catalog candidate.
                    design_metrics: None,
                    size: crate::font_backend::PlatformFontSize::Scalable,
                },
            )],
            metrics: design_metrics,
        }));
    (svc, fontdb_id, family, design_metrics)
}

fn fifteen_pixel_native_metrics() -> crate::font_backend::PlatformFontDesignMetrics {
    crate::font_backend::PlatformFontDesignMetrics {
        units_per_em: 13,
        ascent: 12,
        descent: 3,
        line_gap: 0,
        max_advance: 8,
        space_advance: 8,
        average_advance: 8,
    }
}

#[test]
fn opening_an_enumerated_font_enriches_native_metrics_before_first_interning() {
    let (mut svc, _, family, native) =
        native_metrics_fixture_service_with_metrics(Vec::new(), fifteen_pixel_native_metrics());
    let query = crate::font::resolver::FontEntityQuery::new(
        crate::font_backend::FontFamilyName::new(&family),
    )
    .with_selection(neovm_core::emacs_core::eval::FontSpecSelection::OpenBySpec)
    .with_weight(400)
    .with_slant(FontSlant::Normal)
    .with_width(FontWidth::Normal);
    let entity = svc.resolve_font_entity(&query).expect("enumerated entity");
    assert!(entity.matched.metadata.design_metrics.is_none());
    let opened = svc
        .open_platform_match_font(&entity.matched, 13)
        .expect("open enumerated entity");
    let expected = native.at_pixel_size(13.0).unwrap();
    assert_eq!(
        (expected.height, expected.ascent, expected.descent),
        (15, 12, 3)
    );
    assert_eq!(opened.metrics, expected);
    assert_eq!(opened.resolved.ascent_px, 12.0);
    assert_eq!(opened.resolved.descent_px, 3.0);
    assert_eq!(opened.resolved.identity, entity.matched.identity);

    let info = svc
        .font_resolver
        .open_entity(&query, 13)
        .expect("font-info");
    assert_eq!(info.metrics, expected);
    let startup = svc
        .select_font_for_char('M', &family, 400, false, 13.0)
        .expect("startup selection");
    assert_eq!(startup.metrics, expected);
    assert_eq!(startup.resolved, opened.resolved);
    let FrameCellGeometry::Graphic(geometry) = svc.frame_cell_geometry(
        &family,
        400,
        false,
        13.0,
        FrameFontDomain::for_frame(true, 13.0),
    ) else {
        panic!("graphic frame geometry");
    };
    assert_eq!(geometry.metrics.line_height, 15.0);
    assert_eq!(geometry.metrics.ascent, 12.0);
    assert_eq!(geometry.metrics.descent, 3.0);
}

#[test]
fn opening_an_entity_uses_native_metrics_even_when_an_interned_record_retains_old_metrics() {
    let (mut svc, _, family, native) =
        native_metrics_fixture_service_with_metrics(Vec::new(), fifteen_pixel_native_metrics());
    let query = crate::font::resolver::FontEntityQuery::new(
        crate::font_backend::FontFamilyName::new(&family),
    )
    .with_selection(neovm_core::emacs_core::eval::FontSpecSelection::OpenBySpec);
    let entity = svc.resolve_font_entity(&query).expect("enumerated entity");
    // Model a retained record observed before the native opening boundary.
    // Its stable identity must not substitute stale 17px data for the newly
    // opened font's independent 15px native metrics.
    let stale = svc.font_instances.intern(
        entity.matched.identity.clone(),
        FontReplay::Swash {
            asset: entity.matched.asset.clone(),
        },
        13.0,
        || FontInstanceProperties {
            family: family.clone(),
            full_name: None,
            postscript_name: entity.matched.identity.postscript_name.clone(),
            weight: 400,
            slant: FontSlantKind::Normal,
            width: 5,
            ascent_px: 13.0,
            descent_px: 4.0,
            space_advance_px: 8.0,
            glyph_advance: ResolvedFontAdvance::monospace_cells(8.0),
            spacing: Some(100),
            raster_policy: neomacs_display_protocol::FaceRasterPolicy::Unmatched,
        },
    );
    let opened = svc
        .open_platform_match_font(&entity.matched, 13)
        .expect("native opening after retained record");
    assert_eq!(opened.resolved.id, stale.id);
    assert_eq!(opened.resolved.ascent_px + opened.resolved.descent_px, 17.0);
    assert_eq!(opened.metrics, native.at_pixel_size(13.0).unwrap());
    assert_eq!(opened.metrics.height, 15);
    let FrameCellGeometry::Graphic(geometry) = svc.frame_cell_geometry(
        &family,
        400,
        false,
        13.0,
        FrameFontDomain::for_frame(true, 13.0),
    ) else {
        panic!("graphic frame geometry");
    };
    assert_eq!(geometry.metrics.line_height, 15.0);
}

#[test]
fn shaping_first_realization_publishes_the_native_face_metrics() {
    // Catch table metrics being interned before the resolver attaches native
    // metrics. The fixture and backend do not depend on installed system fonts.
    for size in [10.6, 14.0] {
        let (mut reference, _, family, design_metrics) = native_metrics_fixture_service(Vec::new());
        let expected = reference
            .materialized_font_for_face(&family, 400, false, size)
            .expect("fixture primary face");
        let native = design_metrics.at_pixel_size(size).expect("native metrics");
        assert_eq!(expected.font.ascent_px, native.ascent as f32);
        assert_eq!(expected.font.space_advance_px, native.space_width as f32);

        let (mut svc, fontdb_id, _, _) = native_metrics_fixture_service(Vec::new());
        let shaping = svc
            .resolved_font_from_fontdb_id(fontdb_id, size)
            .expect("shaping-selected fixture");
        let via_face = svc
            .materialized_font_for_face(&family, 400, false, size)
            .expect("primary after shaping");
        assert_eq!(shaping, via_face.font, "one id must publish one record");
        assert_eq!(
            via_face.font, expected.font,
            "shaping-first must preserve native metrics at {size}px"
        );
        let handle_metrics = via_face
            .px_metrics
            .expect("native handle metrics")
            .metrics();
        assert_eq!(via_face.font.ascent_px, handle_metrics.ascent as f32);
        assert_eq!(via_face.font.descent_px, handle_metrics.descent as f32);
        assert_eq!(
            via_face.font.space_advance_px,
            handle_metrics.space_width as f32
        );
        assert_eq!(
            via_face.font.glyph_advance,
            resolved_font_advance(
                neomacs_display_protocol::font::FixedFontSpacing::MonospaceOrCharacterCell,
                Some(handle_metrics),
                &via_face.font.replay,
            )
        );
    }
}

#[test]
fn shaping_recovers_native_metrics_for_the_exact_nonpreferred_family_member() {
    let (mut svc, fontdb_id, family, native) = native_metrics_fixture_service(Vec::new());
    let exact = svc
        .font_resolver
        .resolve_primary(
            &family,
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            svc.selection_size(10.6),
        )
        .expect("fixture platform identity");
    let mut condensed = platform_file_candidate(exact.identity.clone(), exact.metadata.clone());
    condensed.metadata.width = Some(FontWidth::Condensed);
    condensed.metadata.design_metrics = None;
    // The other file is the normal-width family winner, but shaping has
    // already selected the fixture file. A second style-selection pass must
    // neither hide that file's native metrics nor substitute this candidate.
    let normal = platform_file_candidate(
        ResolvedFontIdentity::from_platform_file_with_variations(
            FontBackendKind::CoreText,
            "/fonts/other-normal-member.ttf",
            0,
            Some("OtherNormalMember".to_owned()),
            Vec::new(),
        ),
        exact.metadata,
    );
    svc.font_resolver
        .replace_backend(Box::new(NativeMetricsPrimaryBackend {
            candidates: vec![normal, condensed],
            metrics: native,
        }));

    let selected = svc
        .resolved_font_from_fontdb_id(fontdb_id, 10.6)
        .expect("shaping-selected exact font");
    assert_eq!(
        selected.identity, exact.identity,
        "do not select another family member"
    );
    assert_eq!(
        selected.space_advance_px, 6.0,
        "GNU macfont rounds the native 600/1000 em advance at 10.6 px to 6 px"
    );
    assert_eq!(
        selected.ascent_px, 11.0,
        "retain native ascent, not file ascent"
    );
}

#[test]
fn shaping_recovers_native_metrics_through_a_synthetic_pinned_family() {
    let (mut svc, _, native_family, _) = native_metrics_fixture_service(Vec::new());
    let fixture = test_font_path(neomacs_test_fonts::spleen_2_2_0().woff());
    let pinned_family = svc
        .pin_file_as_family(&fixture, 0)
        .expect("pin exact fixture");
    assert_ne!(
        pinned_family, native_family,
        "exercise a synthetic family name"
    );
    let fontdb_id = svc
        .font_system
        .db()
        .faces()
        .find(|face| {
            face.families
                .iter()
                .any(|(family, _)| family == pinned_family)
        })
        .expect("pinned fontdb face")
        .id;
    let selected = svc
        .resolved_font_from_fontdb_id(fontdb_id, 10.6)
        .expect("shaping-selected pinned face");
    assert_eq!(
        selected.identity.file_path.as_deref(),
        Some(fixture.as_str())
    );
    assert_eq!(
        selected.ascent_px, 11.0,
        "a synthetic family must not hide exact native metrics"
    );
    assert_eq!(selected.space_advance_px, 6.0);
}

#[test]
fn shaping_metrics_do_not_come_from_another_variation_of_the_same_file() {
    let variation = neomacs_display_protocol::font::FontVariationCoord::try_new(
        u32::from_be_bytes(*b"wght"),
        700.0,
    )
    .expect("finite weight coordinate");
    let (mut svc, fontdb_id, family, _) = native_metrics_fixture_service(vec![variation]);
    let size = 10.6;
    let selected = svc.font_system.db().face(fontdb_id).expect("fixture face");
    let identity = svc.fontdb_face_identity(
        fontdb_face_file(selected).as_deref(),
        selected.index,
        Some(selected.post_script_name.clone()),
        &family,
    );
    let expected = svc
        .probe_resolved_font_metrics(&identity, None, size)
        .or_else(|| svc.font_px_metrics_from_selected_face(fontdb_id, size, &[]))
        .expect("selected file metrics");
    let shaping = svc
        .resolved_font_from_fontdb_id(fontdb_id, size)
        .expect("selected face");
    assert_eq!(shaping.identity, identity);
    assert_eq!(
        shaping.ascent_px, expected.ascent as f32,
        "same-file native metrics belong to a different variation identity"
    );
    assert_eq!(shaping.space_advance_px, expected.space_width as f32);
}

#[test]
fn shaping_selected_face_reuses_the_realized_face_record() {
    // When shaping lands on the face's own fontdb face, it must publish the
    // already interned record even if its diagnostic family metadata differs.
    let mut svc = make_svc();
    let primary = svc
        .materialized_font_for_face("Monospace", 400, false, 14.0)
        .expect("pinned primary outline face");
    let fontdb_id = primary
        .source
        .fontdb_id()
        .expect("pinned primary is an outline");
    let from_shaping = svc
        .resolved_font_from_fontdb_id(fontdb_id, 14.0)
        .expect("pinned primary has an exact replayable file");
    assert_eq!(
        from_shaping.id, primary.font.id,
        "pinned file identity agrees across materialization paths"
    );
    assert_eq!(from_shaping, primary.font);
}

#[cfg(target_os = "linux")]
#[test]
fn ascii_character_resolution_keeps_primary_face_that_lacks_the_glyph() {
    let mut svc = make_svc();
    let primary = svc.font_system.db().faces().find_map(|face| {
        let file = fontdb_face_file(face)?;
        let lacks_ascii_space = svc
            .font_system
            .db()
            .with_face_data(face.id, |data, face_index| {
                TtfFace::parse(data, face_index)
                    .ok()
                    .is_some_and(|parsed| parsed.glyph_index(' ').is_none())
            })
            .unwrap_or(false);
        lacks_ascii_space.then_some((file, face.index))
    });
    let (file, face_index) = primary.expect("pinned Symbols Nerd face lacks ASCII space");
    let requested_family = "neomacs-primary-without-ascii-space-fixture";
    svc.font_resolver
        .replace_backend(Box::new(FixedPrimaryFontBackend {
            file: file.clone(),
            face_index,
            slant: FontSlant::Normal,
            size: crate::font_backend::PlatformFontSize::Scalable,
        }));

    let expected_metrics = crate::font::probe::probe_font_px_metrics(&file, face_index, 10, None)
        .expect("primary font metrics");
    let resolved = svc
        .resolved_font_for_char(' ', requested_family, 400, false, 10.0)
        .expect("GNU assigns ASCII to the primary face even when its glyph is unavailable");

    assert_eq!(resolved.identity.file_path.as_deref(), Some(file.as_str()));
    assert_eq!(resolved.identity.file_face_index(), face_index);
    assert_eq!(
        svc.materialized_font_for_realized_face_char(
            ' ',
            RealizedFaceFontSelection::new(requested_family, 400, false, 10.0),
        )
        .expect("materialized primary face")
        .resolution,
        FontResolutionSource::FacePrimary
    );

    let selected = svc
        .select_font_for_char(' ', requested_family, 400, false, 10.0)
        .expect("font-at selection keeps the GNU ASCII face");
    assert_eq!(
        selected.resolved.identity.file_path.as_deref(),
        Some(file.as_str())
    );
    assert_eq!(
        svc.char_width(' ', requested_family, 400, false, 10.0),
        expected_metrics.space_width as f32,
        "GNU measures missing ASCII with the primary font's .notdef advance"
    );
}

#[cfg(unix)]
#[test]
fn font_at_preserves_reverse_slant_from_platform_selection() {
    let mut svc = make_svc();
    let (file, face_index) = svc
        .font_system
        .db()
        .faces()
        .find_map(|face| fontdb_face_file(face).map(|file| (file, face.index)))
        .expect("pinned catalog contains an exact outline file");
    svc.font_resolver
        .replace_backend(Box::new(FixedPrimaryFontBackend {
            file,
            face_index,
            slant: FontSlant::ReverseOblique,
            size: crate::font_backend::PlatformFontSize::Scalable,
        }));

    let selected = svc
        .select_font_for_char(
            ' ',
            "neomacs-reverse-slant-primary-fixture",
            400,
            false,
            10.0,
        )
        .expect("font-at selection");

    assert_eq!(selected.slant, FontSlant::ReverseOblique);
}

#[cfg(target_os = "linux")]
#[test]
fn installed_symbols_only_primary_font_uses_fontconfig_metrics_without_ascii_fallback() {
    let family = "Symbols Nerd Font Mono";
    let catalog = crate::font::metrics::test_catalog::standard_catalog().to_native_fontconfig();
    let platform = catalog
        .native_fontconfig()
        .find_font_for_spec(
            Some(family),
            None,
            None,
            Some(FontWeight::Normal),
            Some(FontSlant::Normal),
            None,
        )
        .expect("the pinned native Symbols Nerd Font Mono face");
    assert_eq!(platform.family, family);
    let expected_file = platform
        .file
        .expect("the pinned symbols face has a file identity");

    let expected = crate::font::probe::probe_font_px_metrics(&expected_file, 0, 10, None)
        .expect("fontconfig primary font should be measurable");
    let mut svc = catalog.metrics_service();
    let actual = svc.font_metrics(family, 400, false, 10.0);

    assert_eq!(actual.ascent, expected.ascent as f32);
    assert_eq!(actual.descent, expected.descent as f32);
    assert_eq!(actual.line_height, expected.height as f32);
    assert_eq!(actual.space_width, expected.space_width as f32);
    assert_eq!(actual.char_width, expected.max_width as f32);
}

// ---------------------------------------------------------------
// bold / italic variants
// ---------------------------------------------------------------

#[test]
fn char_width_bold_vs_normal() {
    let mut svc = make_svc();
    let w_normal = svc.char_width('A', "DejaVu Sans", 400, false, 14.0);
    let w_bold = svc.char_width('A', "DejaVu Sans", 700, false, 14.0);
    // Both should be positive — bold may or may not be wider depending on font
    assert!(w_normal > 0.0, "normal width should be positive");
    assert!(w_bold > 0.0, "bold width should be positive");
}

#[cfg(target_os = "linux")]
#[test]
fn installed_iosevka_digit_advance_is_fixed_across_weights() {
    let fonts = neomacs_test_fonts::iosevka_33_2_9();
    let catalog = crate::font::metrics::test_catalog::TestFontCatalog::from_files(&[
        fonts.regular(),
        fonts.bold(),
    ])
    .expect("pinned Iosevka regular and bold")
    .to_native_fontconfig();
    let mut svc = catalog.metrics_service();
    let resolver = &svc.font_resolver;
    let normal = resolver
        .resolve_primary(
            "Iosevka",
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            crate::font_backend::FontSelectionSize::new(
                13.0,
                neomacs_display_protocol::geometry::DeviceScale::new(1.0).expect("unit scale"),
            ),
        )
        .expect("pinned Iosevka face resolves through the native backend");
    let bold = resolver
        .resolve_primary(
            "Iosevka",
            700,
            FontSlant::Normal,
            FontWidth::Normal,
            crate::font_backend::FontSelectionSize::new(
                13.0,
                neomacs_display_protocol::geometry::DeviceScale::new(1.0).expect("unit scale"),
            ),
        )
        .expect("pinned Iosevka face resolves through the native backend");
    assert_eq!(normal.family(), "Iosevka");
    assert_eq!(bold.family(), "Iosevka");

    let normal_width = svc.char_width('2', "Iosevka", 400, false, 10.0);
    let bold_width = svc.char_width('2', "Iosevka", 700, false, 10.0);
    let normal_realized = svc.select_font_for_char('2', "Iosevka", 400, false, 10.0);
    let bold_realized = svc.select_font_for_char('2', "Iosevka", 700, false, 10.0);

    assert_eq!(
        normal_width, bold_width,
        "Iosevka is fixed-pitch across weights: platform regular={normal:?}, platform bold={bold:?}, shaped regular={normal_width} {normal_realized:?}, shaped bold={bold_width} {bold_realized:?}"
    );
}

#[test]
fn char_width_italic() {
    let mut svc = make_svc();
    let w = svc.char_width('A', "monospace", 400, true, 14.0);
    assert!(w > 0.0, "italic width should be positive, got {w}");
}

// ---------------------------------------------------------------
// clear_caches
// ---------------------------------------------------------------

#[test]
fn clear_caches_empties_all() {
    let mut svc = make_svc();
    // Populate caches
    svc.fill_ascii_widths("monospace", 400, false, 14.0);
    svc.char_width('漢', "monospace", 400, false, 14.0);
    svc.font_metrics("monospace", 400, false, 14.0);
    svc.shape_run("漢字", "monospace", 400, false, 14.0);

    assert!(!svc.ascii_cache.is_empty());
    assert!(!svc.realized_face_caches.char_widths.is_empty());
    assert!(!svc.metrics_cache.is_empty());
    assert!(!svc.shaped_run_cache.is_empty());

    svc.clear_caches();

    assert!(svc.ascii_cache.is_empty());
    assert!(svc.realized_face_caches.char_widths.is_empty());
    assert!(svc.metrics_cache.is_empty());
    assert!(svc.shaped_run_cache.is_empty());
}

// ---------------------------------------------------------------
// shaped-run cache: dedupes the measure-pass + render-pass double shape
// ---------------------------------------------------------------

#[test]
fn shape_run_caches_runs_to_dedupe_double_shape() {
    let mut svc = make_svc();
    // The measure pass and the render pass shape the same run with the same
    // face; the second must be a cache hit so cosmic-text shapes it once.
    let first = svc.shape_run("hello", "monospace", 400, false, 16.0);
    assert_eq!(svc.shape_calls(), 1, "first shape_run must actually shape");
    let second = svc.shape_run("hello", "monospace", 400, false, 16.0);
    assert_eq!(
        svc.shape_calls(),
        1,
        "second identical shape_run must hit the cache, not reshape"
    );
    assert_eq!(
        first, second,
        "cached shaping must equal the freshly shaped run"
    );
    assert!(!svc.shaped_run_cache.is_empty());
}

#[test]
fn shape_run_cache_keys_on_face_identity_not_just_text() {
    let mut svc = make_svc();
    // Same text, different font size: distinct faces must NOT share a cache
    // entry, or one face's advances would bleed into the other (the exact
    // advance-bleed bug class a text-only key would introduce).
    let small = svc.shape_run("WW", "monospace", 400, false, 12.0);
    assert_eq!(svc.shape_calls(), 1);
    let large = svc.shape_run("WW", "monospace", 400, false, 24.0);
    assert_eq!(
        svc.shape_calls(),
        2,
        "a different face must miss the cache, not reuse another size's shaping"
    );
    assert_eq!(svc.shaped_run_cache.len(), 2);

    // Re-requesting each face now hits its own entry (no further shaping).
    let small2 = svc.shape_run("WW", "monospace", 400, false, 12.0);
    let large2 = svc.shape_run("WW", "monospace", 400, false, 24.0);
    assert_eq!(svc.shape_calls(), 2, "both faces are now cached");
    assert_eq!(small, small2);
    assert_eq!(large, large2);

    // Sanity that the two cached entries are genuinely different shapings.
    let small_w: f32 = small.iter().map(|g| g.x_advance).sum();
    let large_w: f32 = large.iter().map(|g| g.x_advance).sum();
    assert!(
        large_w > small_w,
        "24px run must be wider than 12px (small={small_w}, large={large_w})"
    );

    // The key must distinguish ALL four MetricsCacheKey fields, not just size:
    // a key bug dropping weight/italic/family would let a bold/italic/serif run
    // reuse the regular run's shaping (advance-bleed). Discriminate on
    // shape_calls (exact: a key collision would be a hit, so no increment),
    // NOT width — bold/italic width is font-dependent (see
    // char_width_bold_vs_normal) and unreliable as a discriminator.
    let base = svc.shape_calls();
    svc.shape_run("ZZ", "monospace", 400, false, 16.0);
    assert_eq!(
        svc.shape_calls(),
        base + 1,
        "new (text, face) is a fresh shape"
    );
    svc.shape_run("ZZ", "monospace", 700, false, 16.0);
    assert_eq!(
        svc.shape_calls(),
        base + 2,
        "different weight must be a distinct cache entry"
    );
    svc.shape_run("ZZ", "monospace", 400, true, 16.0);
    assert_eq!(
        svc.shape_calls(),
        base + 3,
        "different italic must be a distinct cache entry"
    );
    svc.shape_run("ZZ", "serif", 400, false, 16.0);
    assert_eq!(
        svc.shape_calls(),
        base + 4,
        "different family must be a distinct cache entry"
    );
}

#[test]
fn shape_run_cache_clears_on_overflow_keeping_newest() {
    let mut svc = make_svc();
    svc.set_shaped_run_cache_cap(4);
    // Fill the cache to the cap with distinct runs.
    for s in ["a", "b", "c", "d"] {
        svc.shape_run(s, "monospace", 400, false, 16.0);
    }
    assert_eq!(svc.shaped_run_cache.len(), 4);

    // The next distinct run trips the cap: clear-then-insert keeps the cache
    // bounded and holds only the newest entry.
    let e = svc.shape_run("e", "monospace", 400, false, 16.0);
    assert_eq!(
        svc.shaped_run_cache.len(),
        1,
        "overflow clears the cache before inserting the newest run"
    );

    // The clear happened BEFORE the newest insert, so the just-shaped run is
    // retained: an immediate re-request is a hit, not a reshape.
    let calls = svc.shape_calls();
    let e2 = svc.shape_run("e", "monospace", 400, false, 16.0);
    assert_eq!(
        svc.shape_calls(),
        calls,
        "the newest run is retained after the overflow clear"
    );
    assert_eq!(e, e2);
}

#[test]
fn shape_run_cache_cleared_by_clear_caches() {
    let mut svc = make_svc();
    svc.shape_run("abc", "monospace", 400, false, 16.0);
    assert_eq!(svc.shape_calls(), 1);
    svc.shape_run("abc", "monospace", 400, false, 16.0);
    assert_eq!(svc.shape_calls(), 1, "cached");

    svc.clear_caches();
    assert!(svc.shaped_run_cache.is_empty());

    // After a font-change clear, the run must reshape (no stale cached glyphs).
    svc.shape_run("abc", "monospace", 400, false, 16.0);
    assert_eq!(
        svc.shape_calls(),
        2,
        "after clear_caches the run must reshape"
    );
}

// ---------------------------------------------------------------
// char_width consistency: individual vs fill_ascii
// ---------------------------------------------------------------

#[test]
fn char_width_matches_fill_ascii() {
    let mut svc = make_svc();
    // Get widths via fill_ascii_widths
    let widths = svc.fill_ascii_widths("JetBrains Mono", 400, false, 14.0);

    // Clear caches so char_width computes fresh
    svc.clear_caches();

    // Check that char_width for individual chars matches
    for cp in 32u32..127 {
        let ch = char::from_u32(cp).unwrap();
        let individual = svc.char_width(ch, "JetBrains Mono", 400, false, 14.0);
        let eps = 0.01;
        assert!(
            (individual - widths[cp as usize]).abs() < eps,
            "char_width('{}') = {} but fill_ascii_widths[{}] = {} (diff={})",
            ch,
            individual,
            cp,
            widths[cp as usize],
            (individual - widths[cp as usize]).abs()
        );
    }
}

// ---------------------------------------------------------------
// Print diagnostics (not a real assertion test, but useful
// for visually inspecting font resolution)
// ---------------------------------------------------------------

#[test]
fn diagnostic_print_widths() {
    let mut svc = make_svc();
    let families = [
        "monospace",
        "JetBrains Mono",
        "DejaVu Sans Mono",
        "DejaVu Sans",
    ];
    for family in families {
        let w_a = svc.char_width('A', family, 400, false, 14.0);
        let w_m = svc.char_width('M', family, 400, false, 14.0);
        let w_i = svc.char_width('i', family, 400, false, 14.0);
        let m = svc.font_metrics(family, 400, false, 14.0);
        debug!(
            "[font_metrics] {family:20} @ 14px: A={w_a:.2} M={w_m:.2} i={w_i:.2} | \
             ascent={:.2} descent={:.2} line_h={:.2} char_w={:.2}",
            m.ascent, m.descent, m.line_height, m.char_width
        );
    }
}

// ---------------------------------------------------------------
// Layout/render boundary verification.  Layout publishes an exact
// (font, glyph, advance) binding for every visible scalar; rendering must
// replay that answer instead of independently measuring the outline.
// ---------------------------------------------------------------

/// Measure through the resolved frame-glyph contract used by the renderer.
///
/// The second service remains an argument because these tests historically
/// exercised independent render-side shaping.  It is deliberately unused
/// now: independently measuring an outline would discard GNU-compatible
/// device hinting.  The renderer consumes `ResolvedCharGlyph::advance_px`
/// verbatim, as `GlyphAtlas::try_fast_single_char_glyph` does.
fn measure_with_resolved_fontsystem(
    layout: &mut FontMetricsService,
    _renderer: &mut FontMetricsService,
    ch: char,
    requested_family: &str,
    weight: u16,
    italic: bool,
    font_size: f32,
) -> f32 {
    let selection = RealizedFaceFontSelection::new(requested_family, weight, italic, font_size);
    let selected = layout
        .select_font_for_realized_face_char(ch, selection)
        .unwrap_or_else(|| {
        panic!(
            "layout must publish an exact font for render-boundary test: {} U+{:04X} family={requested_family} weight={weight} italic={italic}",
            ch.escape_default(),
            ch as u32
        )
    });
    if selected.glyph_code.is_none() && ch.is_ascii() {
        // GNU keeps unavailable ASCII on the primary face and advances its
        // missing-glyph box by that face's hinted space width.
        return selected.resolved.space_advance_px;
    }
    let published = neomacs_display_protocol::font::ResolvedCharGlyph {
        resolved_font_id: selected.resolved.id,
        glyph_id: neomacs_display_protocol::font::ResolvedGlyphId::new(
            selected
                .glyph_code
                .unwrap_or_else(|| panic!("{} has no publishable glyph", ch.escape_default())),
        ),
        advance_px: layout.char_width_for_realized_face(ch, selection),
    };
    published.advance_px
}

#[test]
fn two_fontsystems_produce_identical_widths() {
    // FontMetricsService (layout thread)
    let mut svc = make_svc();

    // Independent font system (simulating the render thread).
    let mut renderer = make_svc();

    let test_cases: &[(&str, u16)] = &[
        ("JetBrains Mono", 400),
        ("JetBrains Mono", 700),
        ("DejaVu Sans Mono", 400),
        ("DejaVu Sans", 400),
        ("monospace", 400),
    ];

    for &(family_str, weight) in test_cases {
        for cp in 32u32..127 {
            let ch = char::from_u32(cp).unwrap();
            let layout_w = svc.char_width(ch, family_str, weight, false, 14.0);
            let render_w = measure_with_resolved_fontsystem(
                &mut svc,
                &mut renderer,
                ch,
                family_str,
                weight,
                false,
                14.0,
            );
            assert_eq!(
                layout_w, render_w,
                "WIDTH MISMATCH: '{}' (U+{:04X}) in {} w{}: layout={} render={}",
                ch, cp, family_str, weight, layout_w, render_w
            );
        }
    }
}

#[test]
fn two_fontsystems_identical_for_cjk() {
    let mut svc = make_svc();
    let mut renderer = make_svc();

    let cjk_chars = ['漢', '字', '日', '本', '語', '中', '文'];
    for &ch in &cjk_chars {
        let layout_w = svc.char_width(ch, "monospace", 400, false, 14.0);
        let render_w = measure_with_resolved_fontsystem(
            &mut svc,
            &mut renderer,
            ch,
            "monospace",
            400,
            false,
            14.0,
        );
        assert_eq!(
            layout_w, render_w,
            "CJK WIDTH MISMATCH: '{}' (U+{:04X}): layout={} render={}",
            ch, ch as u32, layout_w, render_w
        );
    }
}

#[test]
fn explicit_mono_family_cjk_fallback_stays_wider_than_ascii() {
    let mut svc = make_svc();
    let ascii = svc.char_width('a', "Noto Sans Mono", 400, false, 14.0);
    let cjk = svc.char_width('好', "Noto Sans Mono", 400, false, 14.0);
    assert!(
        cjk > ascii * 1.2,
        "explicit mono CJK fallback should stay wider than ASCII: ascii={ascii} cjk={cjk}"
    );
}

#[test]
fn explicit_mono_family_cjk_matches_renderer_across_face_matrix_sizes() {
    let mut svc = make_svc();
    let mut renderer = make_svc();
    let families = [
        "JetBrains Mono",
        "Hack",
        "DejaVu Sans Mono",
        "Noto Sans Mono",
    ];
    let sizes = [24.0_f32, 26.666666_f32, 32.0_f32, 42.666668_f32];
    let weights = [400_u16, 600_u16, 700_u16, 800_u16];

    for family in families {
        for size in sizes {
            for weight in weights {
                let layout_w = svc.char_width('好', family, weight, false, size);
                let render_w = measure_with_resolved_fontsystem(
                    &mut svc,
                    &mut renderer,
                    '好',
                    family,
                    weight,
                    false,
                    size,
                );
                assert!(
                    (layout_w - render_w).abs() <= 0.01,
                    "CJK renderer/layout mismatch for family={family} weight={weight} size={size}: layout={layout_w} render={render_w}"
                );
            }
        }
    }
}

#[test]
fn select_font_for_char_reports_realized_face_metadata() {
    let mut svc = make_svc();
    let expected = svc
        .font_resolver
        .resolve_for_char(
            "JetBrains Mono",
            '好',
            800,
            FontSlant::Normal,
            FontWidth::Normal,
            svc.selection_size(24.0),
        )
        .expect("native fallback face");
    let selected = svc
        .select_font_for_char('好', "JetBrains Mono", 800, false, 24.0)
        .expect("selected font for fallback char");
    assert_eq!(
        selected.resolved.weight,
        expected.metadata.weight.unwrap_or(400)
    );
    assert!(selected.metrics.pixel_size > 0);
    assert!(selected.glyph_code.is_some());
}

#[test]
fn select_font_for_char_preserves_resolved_weight_for_variable_family_reports() {
    let mut svc = make_svc();
    // Pin the variable face under a synthetic family: the host's own "Noto
    // Sans Mono" is static on the Ubuntu runner and variable under Nix, so
    // only a pinned face can state this invariant on every host.  The
    // synthetic family is unknown to fontconfig, which leaves the weight to
    // the family's `wght` axis rather than to a static sibling's metadata.
    let fixture = neomacs_test_fonts::noto_sans_mono_variable()
        .to_string_lossy()
        .into_owned();
    let family = svc
        .pin_file_as_family(&fixture, 0)
        .expect("pin the variable Noto Sans Mono fixture")
        .to_owned();

    let selected = svc
        .select_font_for_char('A', &family, 600, false, 24.0)
        .expect("selected font for variable family");
    assert_eq!(selected.resolved.weight, 600);
}

#[test]
fn select_font_for_char_preserves_resolved_family_for_fallback_reports() {
    let mut svc = make_svc();
    let resolved = svc.font_request_for_char(
        '好',
        RealizedFaceFontSelection::new("Noto Sans Mono", 400, false, 13.0),
    );
    let selected = svc
        .select_font_for_char('好', "Noto Sans Mono", 400, false, 24.0)
        .expect("selected font for fallback char");
    assert_eq!(selected.resolved.family, resolved.family);
}

#[test]
fn select_font_for_char_resolves_generic_ascii_family() {
    let mut svc = make_svc();
    let expected = svc.font_resolver.resolve_family("Monospace");
    let selected = svc
        .select_font_for_char('A', "Monospace", 400, false, 24.0)
        .expect("selected font for ascii char");
    assert_eq!(selected.resolved.family, expected);
}

#[test]
fn two_fontsystems_identical_for_missing_font() {
    let mut svc = make_svc();
    let mut renderer = make_svc();

    // Fonts that definitely don't exist on the system
    let fake_families = [
        "NonExistentFont-XYZ-12345",
        "Comic Sans MS", // unlikely on NixOS
        "Papyrus",       // unlikely on NixOS
        "ThisFontDoesNotExist",
        "", // empty string
    ];

    for family_str in fake_families {
        for cp in 32u32..127 {
            let ch = char::from_u32(cp).unwrap();
            let layout_w = svc.char_width(ch, family_str, 400, false, 14.0);
            let render_w = measure_with_resolved_fontsystem(
                &mut svc,
                &mut renderer,
                ch,
                family_str,
                400,
                false,
                14.0,
            );
            assert_eq!(
                layout_w, render_w,
                "MISSING FONT MISMATCH: '{}' (U+{:04X}) in '{}': layout={} render={}",
                ch, cp, family_str, layout_w, render_w
            );
        }
        // Also check that fallback produces positive widths (not zero/garbage)
        let w = svc.char_width('A', family_str, 400, false, 14.0);
        assert!(
            w > 0.0,
            "missing font '{}' should still produce positive width, got {}",
            family_str,
            w
        );
    }
}

#[test]
fn two_fontsystems_identical_across_weights() {
    let mut svc = make_svc();
    let mut renderer = make_svc();

    // CSS font weights: 100=Thin, 200=ExtraLight, 300=Light,
    // 400=Normal, 500=Medium, 600=SemiBold, 700=Bold, 800=ExtraBold, 900=Black
    let weights: &[u16] = &[100, 200, 300, 400, 500, 600, 700, 800, 900];
    let families = ["JetBrains Mono", "DejaVu Sans", "monospace"];

    for family in families {
        for &weight in weights {
            for cp in 32u32..127 {
                let ch = char::from_u32(cp).unwrap();
                let layout_w = svc.char_width(ch, family, weight, false, 14.0);
                let render_w = measure_with_resolved_fontsystem(
                    &mut svc,
                    &mut renderer,
                    ch,
                    family,
                    weight,
                    false,
                    14.0,
                );
                assert_eq!(
                    layout_w, render_w,
                    "WEIGHT MISMATCH: '{}' in {} w{}: layout={} render={}",
                    ch, family, weight, layout_w, render_w
                );
            }
        }
    }
}

#[test]
fn two_fontsystems_identical_across_styles() {
    let mut svc = make_svc();
    let mut renderer = make_svc();

    let families = [
        "JetBrains Mono",
        "DejaVu Sans Mono",
        "DejaVu Sans",
        "monospace",
    ];
    let styles: &[(bool, &str)] = &[(false, "normal"), (true, "italic")];
    let weights: &[u16] = &[400, 700];

    for family in families {
        for &weight in weights {
            for &(italic, style_name) in styles {
                for cp in 32u32..127 {
                    let ch = char::from_u32(cp).unwrap();
                    let layout_w = svc.char_width(ch, family, weight, italic, 14.0);
                    let render_w = measure_with_resolved_fontsystem(
                        &mut svc,
                        &mut renderer,
                        ch,
                        family,
                        weight,
                        italic,
                        14.0,
                    );
                    assert_eq!(
                        layout_w, render_w,
                        "STYLE MISMATCH: '{}' in {} w{} {}: layout={} render={}",
                        ch, family, weight, style_name, layout_w, render_w
                    );
                }
            }
        }
    }
}

#[test]
fn two_fontsystems_identical_at_multiple_sizes() {
    let mut svc = make_svc();
    let mut renderer = make_svc();

    for font_size in [10.0, 14.0, 18.0, 24.0, 36.0] {
        for cp in 32u32..127 {
            let ch = char::from_u32(cp).unwrap();
            let layout_w = svc.char_width(ch, "JetBrains Mono", 400, false, font_size);
            let render_w = measure_with_resolved_fontsystem(
                &mut svc,
                &mut renderer,
                ch,
                "JetBrains Mono",
                400,
                false,
                font_size,
            );
            assert_eq!(
                layout_w, render_w,
                "SIZE MISMATCH: '{}' @ {}px: layout={} render={}",
                ch, font_size, layout_w, render_w
            );
        }
    }
}

// ---------------------------------------------------------------
// Buffer size parameter: FontMetricsService uses font_size*4.0
// but rasterize_text() uses font_size*8.0.  Verify this doesn't
// affect glyph.w values.
// ---------------------------------------------------------------

#[test]
fn buffer_size_does_not_affect_width() {
    let mut fs = crate::font::metrics::test_catalog::font_system();
    let font_size = 14.0;
    let line_height = font_size * 1.3;
    let metrics = safe_metrics(font_size, line_height);
    let attrs = Attrs::new().family(Family::Monospace).weight(Weight(400));

    for cp in 32u32..127 {
        let ch = char::from_u32(cp).unwrap();
        let text = String::from(ch);

        // Small buffer (font_size * 4.0) — as in FontMetricsService
        let mut buf_small = Buffer::new(&mut fs, metrics);
        buf_small.set_size(&mut fs, Some(font_size * 4.0), Some(font_size * 2.0));
        buf_small.set_text(&mut fs, &text, &attrs, cosmic_text::Shaping::Advanced, None);
        buf_small.shape_until_scroll(&mut fs, false);
        let w_small = buf_small
            .layout_runs()
            .flat_map(|r| r.glyphs.iter())
            .next()
            .map(|g| g.w)
            .unwrap_or(0.0);

        // Large buffer (font_size * 8.0) — as in rasterize_text()
        let mut buf_large = Buffer::new(&mut fs, metrics);
        buf_large.set_size(&mut fs, Some(font_size * 8.0), Some(font_size * 3.0));
        buf_large.set_text(&mut fs, &text, &attrs, cosmic_text::Shaping::Advanced, None);
        buf_large.shape_until_scroll(&mut fs, false);
        let w_large = buf_large
            .layout_runs()
            .flat_map(|r| r.glyphs.iter())
            .next()
            .map(|g| g.w)
            .unwrap_or(0.0);

        assert_eq!(
            w_small, w_large,
            "BUFFER SIZE AFFECTS WIDTH: '{}' (U+{:04X}): small_buf={} large_buf={}",
            ch, cp, w_small, w_large
        );
    }
}

// ---------------------------------------------------------------
// Extreme font sizes
// ---------------------------------------------------------------

#[test]
fn two_fontsystems_identical_at_extreme_sizes() {
    let mut svc = make_svc();
    let mut renderer = make_svc();

    for font_size in [1.0, 4.0, 6.0, 72.0, 144.0] {
        for &ch in &['A', 'M', 'i', '.', ' '] {
            let layout_w = svc.char_width(ch, "monospace", 400, false, font_size);
            let render_w = measure_with_resolved_fontsystem(
                &mut svc,
                &mut renderer,
                ch,
                "monospace",
                400,
                false,
                font_size,
            );
            assert_eq!(
                layout_w, render_w,
                "EXTREME SIZE MISMATCH: '{}' @ {}px: layout={} render={}",
                ch, font_size, layout_w, render_w
            );
            assert!(
                layout_w > 0.0,
                "'{}' @ {}px should have positive width, got {}",
                ch,
                font_size,
                layout_w
            );
        }
    }
}

// ---------------------------------------------------------------
// Emoji
// ---------------------------------------------------------------

#[test]
fn two_fontsystems_identical_for_emoji() {
    let mut svc = make_svc();
    let mut renderer = make_svc();

    let emoji = ['😀', '🎉', '❤', '👍', '🔥', '⭐', '✅', '🚀'];
    for &ch in &emoji {
        let layout_w = svc.char_width(ch, "monospace", 400, false, 14.0);
        let render_w = measure_with_resolved_fontsystem(
            &mut svc,
            &mut renderer,
            ch,
            "monospace",
            400,
            false,
            14.0,
        );
        assert_eq!(
            layout_w, render_w,
            "EMOJI MISMATCH: '{}' (U+{:04X}): layout={} render={}",
            ch, ch as u32, layout_w, render_w
        );
        assert!(
            layout_w > 0.0,
            "emoji '{}' should have positive width, got {}",
            ch,
            layout_w
        );
    }
}

// ---------------------------------------------------------------
// Zero-width and special Unicode characters
// ---------------------------------------------------------------

#[test]
fn two_fontsystems_identical_for_zero_width_chars() {
    let mut svc = make_svc();
    let mut renderer = make_svc();

    let special: &[(char, &str)] = &[
        ('\u{200B}', "zero-width space"),
        ('\u{200C}', "ZWNJ"),
        ('\u{200D}', "ZWJ"),
        ('\u{FEFF}', "BOM/ZWNBSP"),
        ('\u{00AD}', "soft hyphen"),
    ];

    for &(ch, name) in special {
        let layout_w = svc.char_width(ch, "monospace", 400, false, 14.0);
        let render_w = measure_with_resolved_fontsystem(
            &mut svc,
            &mut renderer,
            ch,
            "monospace",
            400,
            false,
            14.0,
        );
        assert_eq!(
            layout_w, render_w,
            "SPECIAL CHAR MISMATCH: {} (U+{:04X}): layout={} render={}",
            name, ch as u32, layout_w, render_w
        );
    }
}

// ---------------------------------------------------------------
// RTL characters (Arabic, Hebrew)
// ---------------------------------------------------------------

#[test]
#[tracing_test::traced_test]
fn two_fontsystems_identical_for_rtl() {
    let mut svc = make_svc();
    let mut renderer = make_svc();

    let rtl: &[(char, &str)] = &[
        ('א', "Hebrew Alef"),
        ('ב', "Hebrew Bet"),
        ('ع', "Arabic Ain"),
        ('م', "Arabic Meem"),
        ('ش', "Arabic Sheen"),
    ];

    for &(ch, name) in rtl {
        let layout_w = svc.char_width(ch, "monospace", 400, false, 14.0);
        let render_w = measure_with_resolved_fontsystem(
            &mut svc,
            &mut renderer,
            ch,
            "monospace",
            400,
            false,
            14.0,
        );
        assert_eq!(
            layout_w, render_w,
            "RTL MISMATCH: {} '{}' (U+{:04X}): layout={} render={}",
            name, ch, ch as u32, layout_w, render_w
        );
        assert!(
            layout_w > 0.0,
            "RTL char {} should have positive width, got {}",
            name,
            layout_w
        );
    }
}

// ---------------------------------------------------------------
// Combining marks / diacritics
// ---------------------------------------------------------------

#[test]
fn two_fontsystems_identical_for_combining_marks() {
    let mut svc = make_svc();
    let mut renderer = make_svc();

    // Standalone combining marks — these may have zero advance (expected),
    // but both systems must agree
    let combining: &[(char, &str)] = &[
        ('\u{0300}', "combining grave"),
        ('\u{0301}', "combining acute"),
        ('\u{0302}', "combining circumflex"),
        ('\u{0308}', "combining diaeresis"),
        ('\u{0327}', "combining cedilla"),
        ('\u{0303}', "combining tilde"),
    ];

    for &(ch, name) in combining {
        let layout_w = svc.char_width(ch, "monospace", 400, false, 14.0);
        let render_w = measure_with_resolved_fontsystem(
            &mut svc,
            &mut renderer,
            ch,
            "monospace",
            400,
            false,
            14.0,
        );
        assert_eq!(
            layout_w, render_w,
            "COMBINING MISMATCH: {} (U+{:04X}): layout={} render={}",
            name, ch as u32, layout_w, render_w
        );
    }
}

// ---------------------------------------------------------------
// Mixed :height faces within a single line
//
// Simulates a line like:  normal(14px) LARGE(28px) small(10px) bold(14px)
// Each character has a different face with different font_size/weight.
// The layout engine measures each displayed glyph through its current
// display face. Verify that rapid switching between sizes/weights/families
// produces identical results in both systems.
// ---------------------------------------------------------------

/// Simulate a line with mixed face attributes, as the layout engine
/// would call char_width() while iterating through characters.
#[test]
fn two_fontsystems_identical_mixed_heights_in_line() {
    let mut svc = make_svc();
    let mut renderer = make_svc();

    // Each tuple: (char, family, weight, italic, font_size)
    // Simulates a real line: "Hello WORLD tiny Bold"
    // where each word has a different :height face
    let line: &[(char, &str, u16, bool, f32)] = &[
        // "Hello" — normal face, 14px
        ('H', "JetBrains Mono", 400, false, 14.0),
        ('e', "JetBrains Mono", 400, false, 14.0),
        ('l', "JetBrains Mono", 400, false, 14.0),
        ('l', "JetBrains Mono", 400, false, 14.0),
        ('o', "JetBrains Mono", 400, false, 14.0),
        (' ', "JetBrains Mono", 400, false, 14.0),
        // "WORLD" — heading face, :height 2.0 → 28px
        ('W', "JetBrains Mono", 700, false, 28.0),
        ('O', "JetBrains Mono", 700, false, 28.0),
        ('R', "JetBrains Mono", 700, false, 28.0),
        ('L', "JetBrains Mono", 700, false, 28.0),
        ('D', "JetBrains Mono", 700, false, 28.0),
        (' ', "JetBrains Mono", 700, false, 28.0),
        // "tiny" — small face, :height 0.8 → 11.2px
        ('t', "JetBrains Mono", 400, false, 11.2),
        ('i', "JetBrains Mono", 400, false, 11.2),
        ('n', "JetBrains Mono", 400, false, 11.2),
        ('y', "JetBrains Mono", 400, false, 11.2),
        (' ', "JetBrains Mono", 400, false, 14.0),
        // "Bold" — bold italic, same size
        ('B', "JetBrains Mono", 700, true, 14.0),
        ('o', "JetBrains Mono", 700, true, 14.0),
        ('l', "JetBrains Mono", 700, true, 14.0),
        ('d', "JetBrains Mono", 700, true, 14.0),
        // Switch to proportional mid-line
        (' ', "DejaVu Sans", 400, false, 14.0),
        ('v', "DejaVu Sans", 400, false, 14.0),
        ('a', "DejaVu Sans", 400, false, 14.0),
        ('r', "DejaVu Sans", 400, false, 14.0),
        // Back to monospace, different size
        (' ', "JetBrains Mono", 400, false, 18.0),
        ('e', "JetBrains Mono", 400, false, 18.0),
        ('n', "JetBrains Mono", 400, false, 18.0),
        ('d', "JetBrains Mono", 400, false, 18.0),
    ];

    let mut layout_total = 0.0f32;
    let mut render_total = 0.0f32;

    for (i, &(ch, family, weight, italic, font_size)) in line.iter().enumerate() {
        let layout_w = svc.char_width(ch, family, weight, italic, font_size);
        let render_w = measure_with_resolved_fontsystem(
            &mut svc,
            &mut renderer,
            ch,
            family,
            weight,
            italic,
            font_size,
        );

        assert_eq!(
            layout_w,
            render_w,
            "MIXED LINE MISMATCH at pos {}: '{}' ({} w{} {} {}px): layout={} render={}",
            i,
            ch,
            family,
            weight,
            if italic { "italic" } else { "normal" },
            font_size,
            layout_w,
            render_w
        );

        layout_total += layout_w;
        render_total += render_w;
    }

    // Total line width must also match exactly
    assert_eq!(
        layout_total, render_total,
        "MIXED LINE TOTAL WIDTH MISMATCH: layout={} render={}",
        layout_total, render_total
    );
}

/// Same test but with org-mode-like headings: *, **, *** at :height 3.0, 2.0, 1.5
#[test]
fn two_fontsystems_identical_org_heading_sizes() {
    let mut svc = make_svc();
    let mut renderer = make_svc();

    // Simulates org-mode: "* H1  ** H2  *** H3  body"
    // with decreasing :height per heading level
    let segments: &[(&str, &str, u16, f32)] = &[
        ("* ", "JetBrains Mono", 700, 42.0), // :height 3.0 → 42px
        ("H1 ", "JetBrains Mono", 700, 42.0),
        ("** ", "JetBrains Mono", 700, 28.0), // :height 2.0 → 28px
        ("H2 ", "JetBrains Mono", 700, 28.0),
        ("*** ", "JetBrains Mono", 700, 21.0), // :height 1.5 → 21px
        ("H3 ", "JetBrains Mono", 700, 21.0),
        ("body ", "JetBrains Mono", 400, 14.0),  // normal
        ("code", "DejaVu Sans Mono", 400, 14.0), // inline code, different font
    ];

    for (seg_text, family, weight, font_size) in segments {
        for ch in seg_text.chars() {
            let layout_w = svc.char_width(ch, family, *weight, false, *font_size);
            let render_w = measure_with_resolved_fontsystem(
                &mut svc,
                &mut renderer,
                ch,
                family,
                *weight,
                false,
                *font_size,
            );
            assert_eq!(
                layout_w, render_w,
                "ORG HEADING MISMATCH: '{}' in {} w{} {}px: layout={} render={}",
                ch, family, weight, font_size, layout_w, render_w
            );
        }
    }
}

// --- shape_run (gstring foundation) ---

#[test]
fn shape_run_returns_per_glyph_clusters_for_ascii() {
    let mut svc = make_svc();
    let glyphs = svc.shape_run("abc", "monospace", 400, false, 16.0);
    assert_eq!(glyphs.len(), 3, "ascii 'abc' should shape to 3 glyphs");
    // Each ASCII char is its own one-byte cluster, in logical order.
    assert_eq!((glyphs[0].cluster_start, glyphs[0].cluster_end), (0, 1));
    assert_eq!((glyphs[1].cluster_start, glyphs[1].cluster_end), (1, 2));
    assert_eq!((glyphs[2].cluster_start, glyphs[2].cluster_end), (2, 3));
    // Positive advances; the pen advances left to right for LTR text.
    assert!(glyphs.iter().all(|g| g.x_advance > 0.0));
    assert!(glyphs[2].x >= glyphs[0].x);
}

#[test]
fn shape_run_empty_text_is_empty() {
    let mut svc = make_svc();
    assert!(svc.shape_run("", "monospace", 400, false, 16.0).is_empty());
}

// ---------------------------------------------------------------------------
// resolved_font_for_face / realize_frame_fonts (render-boundary Phase 1)
// ---------------------------------------------------------------------------

#[test]
fn resolved_font_for_face_yields_an_exact_replayable_identity() {
    use neomacs_display_protocol::font::FontOutlineAsset;

    let mut svc = make_svc();
    let font = svc
        .resolved_font_for_face("Monospace", 400, false, 24.0)
        .expect("monospace face resolves to a concrete font");
    match font
        .replay
        .outline_asset()
        .expect("scalable font has an outline replay asset")
    {
        FontOutlineAsset::File(asset) => {
            assert!(
                std::path::Path::new(asset.path()).is_absolute(),
                "font file path must be absolute: {}",
                asset.path()
            );
            assert_eq!(
                font.identity.stable_key,
                format!(
                    "{}#{}",
                    neomacs_display_protocol::font::FontFileKey::of(asset.path()),
                    asset.face_index()
                )
            );
        }
        FontOutlineAsset::Memory(asset) => {
            assert_eq!(asset.key(), font.identity.stable_key);
            assert_eq!(asset.face_index(), font.identity.backend_selector());
            assert!(!asset.bytes().is_empty());
        }
    }
    assert!(font.ascent_px > 0.0, "resolved font carries real metrics");
}

#[test]
fn resolved_font_for_face_matches_char_selection_for_ascii() {
    // The face-level identity must be the font the ASCII metrics/selection
    // path uses — that agreement is the whole point of the boundary design.
    let mut svc = make_svc();
    let face_font = svc
        .resolved_font_for_face("Monospace", 400, false, 24.0)
        .expect("face font");
    let char_font = svc
        .select_font_for_char('A', "Monospace", 400, false, 24.0)
        .expect("char font");
    assert_eq!(
        face_font.identity.file_path,
        char_font.resolved.identity.file_path
    );
    assert_eq!(
        face_font.postscript_name,
        char_font.resolved.postscript_name
    );
    assert_eq!(face_font.family, char_font.resolved.family);
}

#[test]
fn portable_metric_fallback_stays_on_the_selected_face() {
    let mut svc = make_svc();
    let selected = svc
        .materialized_font_for_face("Monospace", 400, false, 24.0)
        .expect("selected face");
    let metrics = svc
        .font_px_metrics_from_selected_face(
            selected.source.fontdb_id().expect("Swash face"),
            24.0,
            &selected.font.identity.variation_coords,
        )
        .expect("metrics from exact selected face data");

    assert_eq!(metrics.pixel_size, 24);
    assert!(metrics.height > 0);
    assert!(metrics.max_width > 0);
    assert!(metrics.average_width > 0);
}

#[cfg(target_os = "linux")]
#[test]
fn resolve_family_preserves_approved_collection_members() {
    let file = neomacs_test_fonts::noto_sans_cjk_variable();
    let catalog = crate::font::metrics::test_catalog::TestFontCatalog::from_files(&[file])
        .expect("pinned collection catalog");
    let mut svc = catalog.metrics_service();
    let rejected: Vec<_> = svc
        .font_system
        .db()
        .faces()
        .filter(|face| face.index != 0)
        .map(|face| face.id)
        .collect();
    assert!(
        !rejected.is_empty(),
        "fixture must contain sibling collection faces"
    );
    // Model the admitted-index-only DB produced by the private Fontconfig
    // collection-filter test in the materializer, then exercise the ordinary
    // layout realization entry point without a process-global configuration.
    for id in rejected {
        svc.font_system.db_mut().remove_face(id);
    }
    let approved = svc.font_system.db().faces().next().unwrap();
    let family = approved.families[0].0.clone();
    let identity = (approved.id, approved.index, approved.families.clone());
    assert_eq!(svc.font_system.db().len(), 1);
    for _ in 0..2 {
        assert_eq!(svc.resolve_family(&family, file.to_str()), family);
        let faces: Vec<_> = svc
            .font_system
            .db()
            .faces()
            .map(|face| (face.id, face.index, face.families.clone()))
            .collect();
        assert_eq!(
            faces,
            vec![identity.clone()],
            "resolving an approved file must not publish rejected TTC siblings"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
#[tracing_test::traced_test]
fn resolved_font_for_face_preserves_platform_named_instance() {
    use neovm_core::face::{FontSlant, FontWeight};

    // Only the variable Noto Sans assets are in this family. The native query
    // must therefore return its named Bold selector rather than a static sibling.
    let catalog = crate::font::metrics::test_catalog::standard_catalog().to_native_fontconfig();
    let platform = catalog
        .native_fontconfig()
        .find_font_for_spec(
            Some("Noto Sans"),
            None,
            None,
            Some(FontWeight::Bold),
            Some(FontSlant::Normal),
            None,
        )
        .expect("pinned Noto Sans named Bold instance");
    let platform_file = platform
        .file
        .as_deref()
        .expect("pinned named-instance file");
    let platform_postscript = platform
        .postscript_name
        .as_deref()
        .expect("pinned named-instance PostScript name")
        .to_owned();
    assert!(platform_postscript.to_ascii_lowercase().contains("bold"));
    assert_ne!(
        platform.face_index >> 16,
        0,
        "the fixed fixture must exercise a named instance"
    );
    let mut svc = catalog.metrics_service();
    // Frame face realization resolves the family before the finished-frame
    // font table is materialized. The exact realization contract must survive
    // that ordinary pipeline ordering.
    svc.resolve_family("Noto Sans", Some(platform_file));
    let regular = svc
        .resolved_font_for_face("Noto Sans", 400, false, 12.0)
        .expect("Noto Sans Regular resolves before its derived bold face");
    assert_ne!(
        regular.postscript_name.as_deref(),
        Some(platform_postscript.as_str()),
        "test setup requires distinct regular and bold instances"
    );
    let resolved = svc
        .resolved_font_for_face("Noto Sans", 700, false, 12.0)
        .expect("Noto Sans Bold resolves to a concrete font instance");
    let selected = svc
        .select_font_for_char('A', "Noto Sans", 700, false, 12.0)
        .expect("font-at style query resolves the same concrete instance");

    assert_eq!(
        resolved.postscript_name.as_deref(),
        Some(platform_postscript.as_str()),
        "the realized face must preserve the platform-selected named instance"
    );
    assert_eq!(resolved.weight, 700);
    assert_eq!(
        resolved
            .identity
            .variation_coords
            .iter()
            .find(|coord| coord.tag() == u32::from_be_bytes(*b"wght"))
            .map(|coord| coord.value()),
        Some(700.0),
        "the FreeType named-instance selector must decode to its weight axis"
    );
    assert_eq!(
        selected.resolved.postscript_name.as_deref(),
        Some(platform_postscript.as_str()),
        "character selection must reuse the face's primary realization"
    );
    assert_eq!(selected.resolved.weight, 700);
    let metrics = svc.font_metrics("Noto Sans", 700, false, 12.0);
    let explicit_weight = resolved
        .identity
        .variation_coords
        .iter()
        .find(|coord| coord.tag() == u32::from_be_bytes(*b"wght"))
        .map(|coord| coord.value());
    let exact_metrics = crate::font::probe::probe_font_px_metrics(
        platform_file,
        resolved
            .identity
            .freetype_selector()
            .expect("Fontconfig identity has a FreeType selector"),
        12,
        explicit_weight,
    )
    .expect("FreeType opens the exact named instance");
    assert_eq!(metrics.ascent, exact_metrics.ascent as f32);
    assert_eq!(metrics.descent, exact_metrics.descent as f32);
    assert_eq!(metrics.line_height, exact_metrics.height as f32);
    assert_eq!(
        resolved.identity.backend_selector(),
        platform.face_index,
        "the exact platform named-instance index must cross the realization boundary"
    );
    assert_ne!(
        regular.identity, resolved.identity,
        "regular and bold instances in one variable-font file need distinct exact identities"
    );
    assert_ne!(
        regular.id, resolved.id,
        "the frame font table must not alias regular and bold instances"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn scaled_noto_cjk_bold_ascii_advances_match_opened_gnu_metrics() {
    // Attested GNU31.1 opens SC Bold 0x60002 at 13px and reports
    // "2,Sinm" advances 7,3,7,3,8,12 on FreeType2.14.3, including under
    // the fixture's slight-hinting rule. The separately verified 23px
    // measurements describe another opened size, not 13px advances / 1.75.
    // Keep the independent same-build Cairo reference for backend variation.
    let scale = neomacs_display_protocol::geometry::DeviceScale::new(1.75)
        .expect("1.75 is a valid display scale");
    let selection_size = crate::font_backend::FontSelectionSize::new(13.0, scale);
    assert_eq!(selection_size.rounded_device_px(), 23);
    let opened_size = crate::font_backend::FontSelectionSize::new(
        13.0,
        neomacs_display_protocol::geometry::DeviceScale::ONE,
    );
    let oracle = gnu_cjk_metrics::GnuCjkBoldOracle::open(opened_size)
        .expect("the exact recorded GNU CJK face opens through Cairo");
    let catalog = crate::font::metrics::test_catalog::standard_catalog().to_native_fontconfig();
    let mut svc = catalog.metrics_service();
    svc.set_device_scale(scale);
    let family = "Noto Sans CJK SC";
    let selected = svc
        .materialized_font_for_face(family, 700, false, 13.0)
        .expect("the journal's proportional bold font is installed");
    let file = selected
        .font
        .identity
        .file_path
        .as_deref()
        .expect("pinned CJK face has an exact file identity");
    assert_eq!(
        std::path::Path::new(file),
        neomacs_test_fonts::noto_sans_cjk_variable(),
        "the exact pinned CJK collection must be selected"
    );

    assert_eq!(
        selected.font.identity.freetype_selector(),
        oracle.identity().freetype_selector(),
        "the complete GNU collection/named-instance selector must match"
    );

    let widths = svc.fill_ascii_widths(family, 700, false, 13.0);
    for character in ['2', ',', 'S', 'i', 'n', 'm'] {
        let expected = oracle
            .measure_ascii(character)
            .expect("GNU's Cairo reference maps the pinned printable glyph")
            .into_logical(neomacs_display_protocol::geometry::DeviceScale::ONE);
        assert_eq!(
            widths[character as usize],
            expected,
            "{character:?}: exact opened-font advance at surface scale {}",
            scale.get(),
        );
    }
}

#[test]
fn resolved_font_ids_are_stable_across_cache_clear() {
    let mut svc = make_svc();
    let before = svc
        .resolved_font_for_face("Monospace", 400, false, 24.0)
        .expect("face font");
    svc.clear_caches();
    let after = svc
        .resolved_font_for_face("Monospace", 400, false, 24.0)
        .expect("face font after clear");
    assert_eq!(before.id, after.id, "interned id survives clear_caches");
    assert_eq!(before.identity, after.identity);

    // A different instance (bold) gets a different identity only when the
    // database actually has a distinct bold face; either way the regular
    // id maps back to the same identity.
    let again = svc
        .resolved_font_for_face("Monospace", 400, false, 24.0)
        .expect("face font repeat");
    assert_eq!(again.id, before.id);
}

#[test]
fn realize_frame_fonts_publishes_face_identity_and_table() {
    use neomacs_display_protocol::face::Face;
    use neomacs_display_protocol::glyph_matrix::FrameDisplayState;

    let mut state = FrameDisplayState::new(80, 24, 8.0, 16.0);
    let mut default_face = Face::new(FaceId::new(0));
    default_face.font_family = std::sync::Arc::from("Monospace");
    default_face.font_size = 24.0;
    state.faces.insert(FaceId::new(0), default_face);
    let mut bold_face = Face::new(FaceId::new(21));
    bold_face.font_family = std::sync::Arc::from("Monospace");
    bold_face.font_size = 24.0;
    bold_face.font_weight = 700;
    state.faces.insert(FaceId::new(21), bold_face);

    let mut service = Some(make_svc());
    let generation = service
        .as_ref()
        .expect("GUI font service")
        .font_catalog_generation();
    realize_frame_fonts(&mut state, FrameFonts::of_optional(&mut service));
    assert_eq!(state.font_catalog_generation, generation);

    for face_id in [FaceId::new(0), FaceId::new(21)] {
        let face = &state.faces[&face_id];
        let font_id = face
            .default_resolved_font_id
            .unwrap_or_else(|| panic!("face {face_id} got a resolved font id"));
        let font = state
            .fonts
            .get(&font_id)
            .unwrap_or_else(|| panic!("frame font table has face {face_id}'s font"));
        assert_eq!(font.id, font_id);
        assert_eq!(
            face.font_file_path.as_deref(),
            font.identity.file_path.as_deref(),
            "font_file_path bridge mirrors the resolved identity"
        );
    }

    // TTY frames (no service) must stay untouched.
    let mut tty_state = FrameDisplayState::new(80, 24, 1.0, 1.0);
    tty_state
        .faces
        .insert(FaceId::new(0), Face::new(FaceId::new(0)));
    let mut no_service: Option<FontMetricsService> = None;
    realize_frame_fonts(&mut tty_state, FrameFonts::of_optional(&mut no_service));
    assert!(tty_state.fonts.is_empty());
    assert_eq!(
        tty_state.faces[&FaceId::new(0)].default_resolved_font_id,
        None
    );
}

#[cfg(target_os = "linux")]
#[test]
#[tracing_test::traced_test]
fn realize_frame_fonts_resolves_an_installed_symbols_only_primary_face() {
    use neomacs_display_protocol::face::Face;
    use neomacs_display_protocol::glyph_matrix::FrameDisplayState;

    let family = "Symbols Nerd Font Mono";
    let catalog = crate::font::metrics::test_catalog::standard_catalog().to_native_fontconfig();
    let platform = catalog
        .native_fontconfig()
        .find_font_for_spec(
            Some(family),
            None,
            None,
            Some(FontWeight::Normal),
            Some(FontSlant::Normal),
            None,
        )
        .expect("the pinned native Symbols Nerd Font Mono face");
    assert_eq!(platform.family, family);
    let expected_file = platform
        .file
        .expect("the pinned symbols face has a file identity");

    let face_id = FaceId::new(226);
    let mut state = FrameDisplayState::new(80, 24, 8.0, 16.0);
    let mut face = Face::new(face_id);
    face.font_family = std::sync::Arc::from(family);
    face.font_size = 10.0;
    state.faces.insert(face_id, face);

    let mut service = Some(catalog.metrics_service());
    realize_frame_fonts(&mut state, FrameFonts::of_optional(&mut service));

    let resolved_id = state.faces[&face_id]
        .default_resolved_font_id
        .expect("an installed symbols-only primary font crosses the GUI boundary");
    assert_eq!(
        state.fonts[&resolved_id].identity.file_path.as_deref(),
        Some(expected_file.as_str()),
        "primary realization must publish Fontconfig's exact symbols font"
    );
    assert!(
        !logs_contain("GUI face has no resolvable primary font"),
        "a resolvable installed font must not fall back to render-side font selection"
    );
}

/// Not a pass/fail perf gate (wall-clock asserts flake in CI) — this prints
/// the steady-state cost of the per-frame font realization pass so its
/// evaluator-thread overhead is measurable on demand:
/// `cargo nextest run -p neomacs-layout-engine realize_frame_fonts_steady --no-capture`
#[test]
fn realize_frame_fonts_steady_state_cost_probe() {
    use neomacs_display_protocol::face::Face;
    use neomacs_display_protocol::glyph_matrix::FrameDisplayState;

    let mut service = Some(make_svc());
    let build_state = || {
        let mut state = FrameDisplayState::new(120, 40, 8.0, 16.0);
        // 40 faces across a few realistic attr combos (default, bold,
        // italic, size variants) — a typical GUI frame's face table.
        for id in (0..40u32).map(FaceId::new) {
            let mut face = Face::new(id);
            face.font_family = std::sync::Arc::from("Monospace");
            face.font_size = 14.0 + (id.get() % 3) as f32;
            face.font_weight = if id.get() % 4 == 0 { 700 } else { 400 };
            state.faces.insert(id, face);
        }
        state
    };

    // Cold pass: pays the one-time probe-shape per unique attr combo.
    let cold_start = std::time::Instant::now();
    let mut state = build_state();
    realize_frame_fonts(&mut state, FrameFonts::of_optional(&mut service));
    let cold = cold_start.elapsed();
    assert!(
        state
            .faces
            .values()
            .all(|f| f.default_resolved_font_id.is_some())
    );

    // Steady state: what every subsequent redisplay pays on the eval thread.
    const FRAMES: u32 = 1000;
    let warm_start = std::time::Instant::now();
    for _ in 0..FRAMES {
        let mut state = build_state();
        realize_frame_fonts(&mut state, FrameFonts::of_optional(&mut service));
    }
    let warm = warm_start.elapsed();
    // Subtract the state-construction baseline so the printed number is the
    // realization pass alone.
    let base_start = std::time::Instant::now();
    for _ in 0..FRAMES {
        let state = build_state();
        std::hint::black_box(&state);
    }
    let base = base_start.elapsed();
    eprintln!(
        "realize_frame_fonts: cold(first frame, 40 faces) = {cold:?}; \
         steady state = {:?}/frame incl. state build, {:?}/frame realization only \
         ({FRAMES} frames, 40 faces/frame)",
        warm / FRAMES,
        warm.saturating_sub(base) / FRAMES
    );
}

#[test]
fn realize_frame_char_fonts_stamps_cjk_fallback() {
    use neomacs_display_protocol::face::Face;
    use neomacs_display_protocol::glyph_matrix::{
        FrameDisplayState, Glyph, GlyphArea, GlyphMatrix, WindowMatrixEntry,
    };
    use neomacs_display_protocol::types::Rect;

    let mut state = FrameDisplayState::new(20, 1, 8.0, 16.0);
    let mut face = Face::new(FaceId::new(0));
    face.font_family = std::sync::Arc::from("Monospace");
    face.font_size = 14.0;
    state.faces.insert(FaceId::new(0), face);

    let mut matrix = GlyphMatrix::new(1, 20);
    neomacs_display_protocol::glyph_matrix::MatrixRow::make_mut(&mut matrix.rows[0]).enabled = true;
    for (i, ch) in "a好b".chars().enumerate() {
        neomacs_display_protocol::glyph_matrix::MatrixRow::make_mut(&mut matrix.rows[0]).glyphs
            [GlyphArea::Text as usize]
            .push(Glyph::char(ch, FaceId::new(0), i));
    }
    state.window_matrices.push(WindowMatrixEntry {
        window_id: neomacs_display_protocol::types::DisplayWindowId::new(1),
        matrix: matrix.seal(),
        pixel_bounds: Rect::new(0.0, 0.0, 160.0, 16.0),
        text_pixel_bounds: Rect::new(0.0, 0.0, 160.0, 16.0),
        text_clip_bounds: None,
        selected: true,
    });

    let mut service = Some(make_svc());
    realize_frame_fonts(&mut state, FrameFonts::of_optional(&mut service));

    // Every visible scalar carries its exact font/glyph answer. This makes
    // renderer replay a pure lookup for both primary ASCII and fallback CJK.
    let by_char = state
        .char_fonts
        .get(&FaceId::new(0))
        .expect("face 0 has char fallback entries");
    assert!(by_char.contains_key(&'a'));
    let binding = by_char.get(&'好').copied().expect("好 resolved");
    let font_id = binding.resolved_font_id;
    let font = state
        .fonts
        .get(&font_id)
        .expect("char fallback font published in frame font table");
    assert_eq!(font.id, font_id);
    // The layout-side selection agrees with the char-selection oracle path.
    let selected = service
        .as_mut()
        .unwrap()
        .select_font_for_char('好', "Monospace", 400, false, 14.0)
        .expect("char font");
    assert_eq!(
        font.identity.file_path,
        selected.resolved.identity.file_path
    );
}

#[cfg(target_os = "linux")]
#[test]
#[tracing_test::traced_test]
fn resolved_font_for_char_preserves_platform_collection_face() {
    let catalog = crate::font::metrics::test_catalog::standard_catalog().to_native_fontconfig();
    let platform = catalog
        .native_fontconfig()
        .find_font_for_spec(
            Some("Noto Sans CJK SC"),
            None,
            None,
            Some(FontWeight::Normal),
            Some(FontSlant::Normal),
            None,
        )
        .expect("pinned native CJK SC collection face");
    let platform_file = platform
        .file
        .as_deref()
        .expect("pinned CJK collection file");
    assert_ne!(
        platform.face_index, 0,
        "the fixed fixture must exercise a collection selector"
    );
    // Make the fallback tier explicit rather than relying on the host's CJK
    // preference order. Selection still passes through the real native owner.
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str("(let ((font-encoding-alist '((\".*\" unicode)))) (set-fontset-font t ?好 '(\"Noto Sans CJK SC\" . \"iso10646-1\")))").expect("explicit pinned CJK fontset tier");
    let mut svc = catalog.metrics_service();
    let resolved = svc
        .resolved_font_for_char('好', "Monospace", 400, false, 14.0)
        .expect("resolved CJK fallback");

    assert_eq!(resolved.identity.file_path.as_deref(), Some(platform_file));
    assert_eq!(
        resolved.identity.backend_selector(),
        platform.face_index,
        "the layout answer must preserve Fontconfig's exact TTC face"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn resolved_font_for_char_treats_platform_identity_as_authoritative() {
    let catalog = crate::font::metrics::test_catalog::standard_catalog().to_native_fontconfig();
    let platform = catalog
        .native_fontconfig()
        .find_font_for_spec(
            Some("Noto Sans CJK SC"),
            None,
            None,
            Some(FontWeight::Normal),
            Some(FontSlant::Normal),
            None,
        )
        .expect("pinned native CJK SC identity");
    let platform_file = platform.file.expect("fontconfig file identity");
    let identity = ResolvedFontIdentity::from_file_with_variations(
        &platform_file,
        platform.face_index,
        platform.postscript_name.clone(),
        platform.variation_coords,
    );
    let expected_identity = identity.clone();

    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(FixedCharFontBackend {
            matched: platform_file_candidate(
                identity,
                crate::font_backend::PlatformFontMetadata {
                    foundry: None,
                    // Native backends may publish a selector/display name
                    // unknown to fontdb. The exact identity must still win.
                    family: "neomacs-platform-display-alias".to_string(),
                    weight: platform.weight,
                    slant: platform.slant,
                    width: Some(FontWidth::Normal),
                    spacing: None,
                    design_metrics: None,
                    size: crate::font_backend::PlatformFontSize::Scalable,
                },
            ),
        }));

    let resolved = svc
        .resolved_font_for_char('好', "Monospace", 400, false, 14.0)
        .expect("resolved exact platform fallback");

    assert_eq!(resolved.identity, expected_identity);
}

#[test]
fn representative_char_policy_matches_render_side_expectations() {
    use crate::composition::representative_char_for_cluster;
    assert_eq!(representative_char_for_cluster("abc"), None);
    assert_eq!(representative_char_for_cluster("a好b"), Some('好'));
    // Emoji presentation selector forces the canonical emoji probe.
    assert_eq!(
        representative_char_for_cluster("1\u{FE0F}\u{20E3}"),
        Some('\u{1F600}')
    );
    // Joiners alone don't determine a font.
    assert_eq!(representative_char_for_cluster("a\u{200D}b"), None);
}

#[test]
fn resolved_glyphs_for_cluster_publishes_exact_glyphs() {
    let mut svc = make_svc();
    // A combining-mark cluster: base 'e' + COMBINING ACUTE ACCENT. Shapes to
    // one or two glyphs depending on the font; every glyph must reference an
    // interned font in the returned font list.
    let (glyphs, fonts) = svc
        .resolved_glyphs_for_cluster("e\u{0301}", "Monospace", 400, false, 24.0)
        .expect("cluster shapes");
    assert!(!glyphs.is_empty());
    for glyph in &glyphs {
        assert!(
            fonts.iter().any(|f| f.id == glyph.resolved_font_id),
            "glyph font {:?} present in returned fonts",
            glyph.resolved_font_id
        );
        assert!(glyph.x_advance >= 0.0);
    }
    // Deterministic across calls (cache or not).
    let (again, _) = svc
        .resolved_glyphs_for_cluster("e\u{0301}", "Monospace", 400, false, 24.0)
        .expect("cluster shapes again");
    assert_eq!(glyphs, again);
}

#[test]
fn realize_frame_fonts_publishes_shaped_clusters_for_composites() {
    use neomacs_display_protocol::face::Face;
    use neomacs_display_protocol::glyph_matrix::{
        FrameDisplayState, Glyph, GlyphArea, GlyphMatrix, GlyphType, WindowMatrixEntry,
    };
    use neomacs_display_protocol::types::Rect;

    let mut state = FrameDisplayState::new(20, 1, 8.0, 16.0);
    let mut face = Face::new(FaceId::new(0));
    face.font_family = std::sync::Arc::from("Monospace");
    face.font_size = 14.0;
    state.faces.insert(FaceId::new(0), face);

    let mut matrix = GlyphMatrix::new(1, 20);
    neomacs_display_protocol::glyph_matrix::MatrixRow::make_mut(&mut matrix.rows[0]).enabled = true;
    let mut composite = Glyph::char('e', FaceId::new(0), 0);
    composite.glyph_type = GlyphType::Composite {
        text: "e\u{0301}".into(),
    };
    neomacs_display_protocol::glyph_matrix::MatrixRow::make_mut(&mut matrix.rows[0]).glyphs
        [GlyphArea::Text as usize]
        .push(composite);
    state.window_matrices.push(WindowMatrixEntry {
        window_id: neomacs_display_protocol::types::DisplayWindowId::new(1),
        matrix: matrix.seal(),
        pixel_bounds: Rect::new(0.0, 0.0, 160.0, 16.0),
        text_pixel_bounds: Rect::new(0.0, 0.0, 160.0, 16.0),
        text_clip_bounds: None,
        selected: true,
    });

    let mut service = Some(make_svc());
    realize_frame_fonts(&mut state, FrameFonts::of_optional(&mut service));

    let glyphs = state
        .shaped_clusters
        .get(&FaceId::new(0))
        .and_then(|by_text| by_text.get("e\u{0301}"))
        .expect("composite cluster published");
    assert!(!glyphs.is_empty());
    for glyph in glyphs {
        assert!(
            state.fonts.contains_key(&glyph.resolved_font_id),
            "cluster glyph font in frame font table"
        );
    }
}

#[test]
fn pin_file_as_family_forces_cosmic_to_that_exact_file() {
    let variable = neomacs_test_fonts::noto_sans_variable()
        .to_str()
        .expect("UTF-8 pinned Noto Sans variable path");
    let mut svc = make_svc();

    // Baseline: a plain bold "Noto Sans" request. With a static
    // NotoSans-Bold.ttf present, cosmic may pick the static file.
    let baseline = svc
        .select_font_for_char('n', "Noto Sans", 700, false, 24.0)
        .and_then(|s| s.resolved.identity.file_path);

    // Pin the VARIABLE file under a synthetic family and shape through it.
    let synthetic = svc
        .pin_file_as_family(variable, 0)
        .expect("pin the variable file");
    let attrs = cosmic_text::Attrs::new()
        .family(cosmic_text::Family::Name(synthetic))
        .weight(cosmic_text::Weight(700));
    let metrics = safe_metrics(24.0, 24.0 * 1.3);
    let mut buffer = cosmic_text::Buffer::new(&mut svc.font_system, metrics);
    buffer.set_size(&mut svc.font_system, Some(96.0), Some(48.0));
    buffer.set_text(
        &mut svc.font_system,
        "n",
        &attrs,
        cosmic_text::Shaping::Advanced,
        None,
    );
    buffer.shape_until_scroll(&mut svc.font_system, false);
    let font_id = buffer
        .layout_runs()
        .find_map(|run| run.glyphs.iter().next())
        .map(|g| g.physical((0.0, 0.0), 1.0).cache_key.font_id)
        .expect("shaped a glyph");
    let pinned_file = svc
        .font_system
        .db()
        .face(font_id)
        .and_then(fontdb_face_file);

    assert_eq!(
        pinned_file.as_deref(),
        Some(variable),
        "pinned shaping must select the exact variable file (baseline picked {baseline:?})"
    );

    // Re-pinning the same (file, index) reuses the synthetic family.
    let synthetic2 = svc.pin_file_as_family(variable, 0).unwrap();
    assert_eq!(synthetic, synthetic2);
}

#[test]
fn pin_file_as_family_opens_deterministic_woff_selected_by_fontconfig() {
    let webfont = test_font_path(neomacs_test_fonts::spleen_2_2_0().woff());

    let mut svc = make_svc();
    assert!(
        svc.pin_file_as_family(&webfont, 0).is_some(),
        "the exact-font path must use the same container decoder as ordinary font loading"
    );
}

#[test]
fn glyph_vertical_metrics_match_canonical_font_selection_across_cache_changes() {
    let mut service = make_svc();
    for scale in [1.0, 2.0] {
        service
            .set_device_scale(neomacs_display_protocol::geometry::DeviceScale::new(scale).unwrap());
        for size in [12.0, 18.0] {
            service.clear_caches();
            let selection = RealizedFaceFontSelection::new("monospace", 400, false, size);
            // First ASCII query exercises a cold cache; the rest reuse it.
            // Non-ASCII characters still use canonical fontset selection.
            for ch in ['A', ' ', 'z', 'λ', '中', '\u{1f600}'] {
                let observed = service.vertical_metrics_for_realized_face_char(ch, selection);
                let canonical = service.resolved_font_for_realized_face_char(ch, selection);
                assert_eq!(observed.is_some(), canonical.is_some());
                if let (Some(observed), Some(canonical)) = (observed, canonical) {
                    assert_eq!(observed.ascent, canonical.ascent_px);
                    assert_eq!(observed.descent, canonical.descent_px);
                    assert_eq!(
                        observed.line_height,
                        canonical.ascent_px + canonical.descent_px
                    );
                }
            }
        }
    }
}

/// Two fixtures whose U+30EA advances differ. The family string is the
/// fontset spec. Plemol's リ is wider than one em; Noto Sans CJK's リ is one em.
#[cfg(target_os = "linux")]
struct MetricsFallbackBackend {
    only_c2: String,
    covers_both: String,
}

#[cfg(target_os = "linux")]
impl crate::font_backend::FontBackend for MetricsFallbackBackend {
    fn kind(&self) -> FontBackendKind {
        FontBackendKind::Fontconfig
    }

    fn list_families(&self) -> Vec<crate::font_backend::FontFamilyName> {
        Vec::new()
    }

    fn resolve_family(&self, family: &str) -> String {
        family.to_owned()
    }

    fn family_prefers_monospace(&self, _family: &str) -> bool {
        false
    }

    fn list_candidates(
        &self,
        query: &crate::font_backend::FontCandidateQuery,
    ) -> Vec<crate::font_backend::FontCandidate> {
        let Some(ch) = query.required.single_char() else {
            return Vec::new();
        };
        let Some(family) = query.scope.queried_family() else {
            return Vec::new();
        };
        let (file, face_index) = match family {
            "OnlyC2" if ch == 'リ' => (self.only_c2.as_str(), 0),
            "CoversBoth" if matches!(ch, '検' | 'リ') => (self.covers_both.as_str(), 0),
            _ => return Vec::new(),
        };
        vec![crate::font_backend::FontCandidate {
            matched: platform_file_candidate(
                ResolvedFontIdentity::from_file(file, face_index, None),
                crate::font_backend::PlatformFontMetadata {
                    foundry: None,
                    family: family.to_owned(),
                    weight: Some(400),
                    slant: FontSlant::Normal,
                    width: Some(FontWidth::Normal),
                    spacing: None,
                    design_metrics: None,
                    size: crate::font_backend::PlatformFontSize::Scalable,
                },
            ),
        }]
    }

    fn advance_catalog_generation(&mut self) {}

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        crate::font::catalog::FontCatalogChange::Unchanged
    }
}

/// Spleen is the face's bitmap primary. OnlyC2 and CoversBoth are outline
/// fallbacks, so a later character in a simple-copy cluster can leave the
/// bitmap while the representative stays on it.
#[cfg(target_os = "linux")]
struct BitmapClusterFallbackBackend {
    spleen: String,
    only_c2: String,
    covers_both: String,
}

#[cfg(target_os = "linux")]
impl crate::font_backend::FontBackend for BitmapClusterFallbackBackend {
    fn kind(&self) -> FontBackendKind {
        FontBackendKind::Fontconfig
    }

    fn list_families(&self) -> Vec<crate::font_backend::FontFamilyName> {
        Vec::new()
    }

    fn resolve_family(&self, family: &str) -> String {
        family.to_owned()
    }

    fn family_prefers_monospace(&self, _family: &str) -> bool {
        false
    }

    fn list_candidates(
        &self,
        query: &crate::font_backend::FontCandidateQuery,
    ) -> Vec<crate::font_backend::FontCandidate> {
        let family = query.scope.queried_family();
        let ch = query.required.single_char();
        let (file, family, size) = match family {
            Some("OnlyC2") => {
                if ch != Some('リ') {
                    return Vec::new();
                }
                (
                    self.only_c2.as_str(),
                    "OnlyC2",
                    crate::font_backend::PlatformFontSize::Scalable,
                )
            }
            Some("CoversBoth") => {
                if !matches!(ch, Some('検' | 'リ')) {
                    return Vec::new();
                }
                (
                    self.covers_both.as_str(),
                    "CoversBoth",
                    crate::font_backend::PlatformFontSize::Scalable,
                )
            }
            Some(other) => (
                self.spleen.as_str(),
                other,
                crate::font_backend::PlatformFontSize::Unknown,
            ),
            None => (
                self.spleen.as_str(),
                "Spleen",
                crate::font_backend::PlatformFontSize::Unknown,
            ),
        };
        vec![crate::font_backend::FontCandidate {
            matched: platform_file_candidate(
                ResolvedFontIdentity::from_file(file, 0, None),
                crate::font_backend::PlatformFontMetadata {
                    foundry: None,
                    family: family.to_owned(),
                    weight: Some(400),
                    slant: FontSlant::Normal,
                    width: Some(FontWidth::Normal),
                    spacing: None,
                    design_metrics: None,
                    size,
                },
            ),
        }]
    }

    fn advance_catalog_generation(&mut self) {}

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        crate::font::catalog::FontCatalogChange::Unchanged
    }
}

#[cfg(target_os = "linux")]
#[test]
fn materialized_seen_character_follows_a_later_fallback_move() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str(
        r#"(progn
            (set-fontset-font t nil "OnlyC2")
            (set-fontset-font t nil "CoversBoth" nil 'append))"#,
    )
    .expect("fallback specs");
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(MetricsFallbackBackend {
            only_c2: test_font_path(
                neomacs_test_fonts::plemol_jp_console_nf_regular().to_path_buf(),
            ),
            covers_both: test_font_path(neomacs_test_fonts::noto_sans_cjk_variable().to_path_buf()),
        }));
    let selection = RealizedFaceFontSelection::new("DejaVu Sans", 400, false, 16.0);
    let family = |svc: &mut FontMetricsService, ch| {
        svc.resolved_font_for_realized_face_char(ch, selection)
            .unwrap_or_else(|| panic!("materialized font for {ch}"))
            .family
    };
    let cluster = |svc: &mut FontMetricsService, text: &str| {
        svc.resolved_glyphs_for_realized_face_cluster(text, selection)
            .unwrap_or_else(|| panic!("cluster {text}"))
            .1
            .into_iter()
            .next()
            .unwrap_or_else(|| panic!("no font for {text}"))
            .family
    };
    assert_eq!(family(&mut svc, 'リ'), "OnlyC2");
    let only_c2_advance = svc.char_width_for_realized_face('リ', selection);
    assert_eq!(cluster(&mut svc, "リ"), "OnlyC2");
    assert_eq!(family(&mut svc, '検'), "CoversBoth");
    assert_eq!(
        family(&mut svc, 'リ'),
        "CoversBoth",
        "layout's character cache must follow the fallback that moved to the front"
    );
    assert_eq!(only_c2_advance, 17.0, "Plemol リ at 16px");
    let covers_both_advance = svc.char_width_for_realized_face('リ', selection);
    assert_eq!(
        covers_both_advance, 16.0,
        "Noto Sans CJK リ at 16px must replace the cached Plemol advance"
    );
    assert_eq!(
        cluster(&mut svc, "リ"),
        "CoversBoth",
        "the cluster cache must follow the same front"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn realized_fontsets_keep_separate_cached_fallback_widths() {
    // The context has to stay alive: dropping it restores the default fontset.
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str(
        r#"(progn
            (set-fontset-font t nil "OnlyC2")
            (set-fontset-font t nil "CoversBoth" nil 'append))"#,
    )
    .expect("fallback specs");
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(MetricsFallbackBackend {
            only_c2: test_font_path(
                neomacs_test_fonts::plemol_jp_console_nf_regular().to_path_buf(),
            ),
            covers_both: test_font_path(neomacs_test_fonts::noto_sans_cjk_variable().to_path_buf()),
        }));
    let face = |face: u32, epoch: u64| {
        RealizedFaceFontSelection::new("DejaVu Sans", 400, false, 16.0).with_fontset(1, face, epoch)
    };
    let opened = |svc: &mut FontMetricsService, selection, ch: char| {
        svc.resolved_font_for_realized_face_char(ch, selection)
            .unwrap_or_else(|| panic!("materialized font for {ch}"))
            .family
    };
    let first = face(1, 1);
    assert_eq!(opened(&mut svc, first, 'リ'), "OnlyC2");
    assert_eq!(svc.char_width_for_realized_face('リ', first), 17.0);
    let second = face(0, 1);
    assert_eq!(opened(&mut svc, second, '検'), "CoversBoth");
    assert_eq!(opened(&mut svc, second, 'リ'), "CoversBoth");
    assert_eq!(svc.char_width_for_realized_face('リ', second), 16.0);
    assert_eq!(
        opened(&mut svc, first, 'リ'),
        "OnlyC2",
        "the other face's cached リ stays on the font it opened"
    );
    assert_eq!(
        svc.char_width_for_realized_face('リ', first),
        17.0,
        "the other face's cached advance stays on Plemol"
    );
    let next_epoch = face(0, 2);
    assert_eq!(
        opened(&mut svc, next_epoch, 'リ'),
        "OnlyC2",
        "a new face epoch starts again in charset order"
    );
    drop(eval);
}

#[cfg(target_os = "linux")]
#[test]
fn bitmap_cluster_records_every_fallback_stamp() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str(
        r#"(progn
            (set-fontset-font t nil "OnlyC2")
            (set-fontset-font t nil "CoversBoth" nil 'append))"#,
    )
    .expect("fallback specs");
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(BitmapClusterFallbackBackend {
            spleen: test_font_path(neomacs_test_fonts::spleen_2_2_0().bdf()),
            only_c2: test_font_path(
                neomacs_test_fonts::plemol_jp_console_nf_regular().to_path_buf(),
            ),
            covers_both: test_font_path(neomacs_test_fonts::noto_sans_cjk_variable().to_path_buf()),
        }));
    let selection = RealizedFaceFontSelection::new("Spleen", 400, false, 16.0);
    let later_family = |svc: &mut FontMetricsService| {
        let (glyphs, fonts) = svc
            .resolved_glyphs_for_realized_face_cluster("©リ", selection)
            .expect("©リ bitmap cluster");
        let glyph = glyphs
            .iter()
            .find(|glyph| glyph.cluster_start == 2)
            .expect("リ starts at the second UTF-8 byte");
        fonts
            .iter()
            .find(|font| font.id == glyph.resolved_font_id)
            .expect("リ's font")
            .family
            .clone()
    };
    assert_eq!(later_family(&mut svc), "OnlyC2");
    assert_eq!(
        svc.resolved_font_for_realized_face_char('検', selection)
            .expect("検")
            .family,
        "CoversBoth"
    );
    assert_eq!(
        later_family(&mut svc),
        "CoversBoth",
        "a later character's fallback stamp must miss after that entry moves"
    );
    drop(eval);
}

/// The face primary has no U+00A9. BitmapFb is a BDF fallback that does, and
/// Later is an outline font that also does, so a move has to change the
/// cluster's font. The representative stamp is the only thing that can
/// invalidate the bitmap cluster: the bitmap covers the representative, so
/// the per-character loop never records it.
#[cfg(target_os = "linux")]
struct BitmapRepresentativeBackend {
    symbols: String,
    spleen: String,
    later: String,
}

#[cfg(target_os = "linux")]
impl crate::font_backend::FontBackend for BitmapRepresentativeBackend {
    fn kind(&self) -> FontBackendKind {
        FontBackendKind::Fontconfig
    }

    fn list_families(&self) -> Vec<crate::font_backend::FontFamilyName> {
        Vec::new()
    }

    fn resolve_family(&self, family: &str) -> String {
        family.to_owned()
    }

    fn family_prefers_monospace(&self, _family: &str) -> bool {
        false
    }

    fn list_candidates(
        &self,
        query: &crate::font_backend::FontCandidateQuery,
    ) -> Vec<crate::font_backend::FontCandidate> {
        let family = query.scope.queried_family();
        let ch = query.required.single_char();
        let (file, family, size) = match family {
            Some("BitmapFb") => {
                if ch != Some('©') {
                    return Vec::new();
                }
                (
                    self.spleen.as_str(),
                    "BitmapFb",
                    crate::font_backend::PlatformFontSize::Unknown,
                )
            }
            Some("Later") => {
                if !matches!(ch, Some('©') | Some('検')) {
                    return Vec::new();
                }
                (
                    self.later.as_str(),
                    "Later",
                    crate::font_backend::PlatformFontSize::Scalable,
                )
            }
            Some(name) => (
                self.symbols.as_str(),
                name,
                crate::font_backend::PlatformFontSize::Scalable,
            ),
            None => return Vec::new(),
        };
        vec![crate::font_backend::FontCandidate {
            matched: platform_file_candidate(
                ResolvedFontIdentity::from_file(file, 0, None),
                crate::font_backend::PlatformFontMetadata {
                    foundry: None,
                    family: family.to_owned(),
                    weight: Some(400),
                    slant: FontSlant::Normal,
                    width: Some(FontWidth::Normal),
                    spacing: None,
                    design_metrics: None,
                    size,
                },
            ),
        }]
    }

    fn advance_catalog_generation(&mut self) {}

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        crate::font::catalog::FontCatalogChange::Unchanged
    }
}

#[cfg(target_os = "linux")]
#[test]
fn bitmap_representative_follows_a_fallback_move() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str(
        r#"(progn
            (set-fontset-font t nil "BitmapFb")
            (set-fontset-font t nil "Later" nil 'append))"#,
    )
    .expect("bitmap fallback specs");
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(BitmapRepresentativeBackend {
            symbols: test_font_path(neomacs_test_fonts::symbols_nerd_mono_3_4_0().to_path_buf()),
            spleen: test_font_path(neomacs_test_fonts::spleen_2_2_0().bdf()),
            later: test_font_path(neomacs_test_fonts::noto_sans_cjk_variable().to_path_buf()),
        }));
    let selection = RealizedFaceFontSelection::new("Symbols Nerd Font Mono", 400, false, 16.0);
    let cluster_family = |svc: &mut FontMetricsService| {
        let (glyphs, fonts) = svc
            .resolved_glyphs_for_realized_face_cluster("©", selection)
            .expect("© bitmap cluster");
        let glyph = glyphs.first().expect("© glyph");
        fonts
            .iter()
            .find(|font| font.id == glyph.resolved_font_id)
            .expect("© font")
            .family
            .clone()
    };
    assert_eq!(cluster_family(&mut svc), "BitmapFb");
    assert_eq!(
        svc.resolved_font_for_realized_face_char('検', selection)
            .expect("検")
            .family,
        "Later"
    );
    assert_eq!(
        cluster_family(&mut svc),
        "Later",
        "a bitmap representative's fallback stamp must miss after that entry moves"
    );
    drop(eval);
}

#[cfg(target_os = "linux")]
#[test]
fn face_epoch_prunes_stale_fontset_entries() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str(
        r#"(progn
            (set-fontset-font t nil "OnlyC2")
            (set-fontset-font t nil "CoversBoth" nil 'append))"#,
    )
    .expect("fallback specs");
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(MetricsFallbackBackend {
            only_c2: test_font_path(
                neomacs_test_fonts::plemol_jp_console_nf_regular().to_path_buf(),
            ),
            covers_both: test_font_path(neomacs_test_fonts::noto_sans_cjk_variable().to_path_buf()),
        }));
    let selection = |frame: u64, epoch: u64| {
        RealizedFaceFontSelection::new("DejaVu Sans", 400, false, 16.0)
            .with_fontset(frame, 1, epoch)
    };
    svc.set_realized_fontset_context(4, 1);
    assert_eq!(
        svc.resolved_font_for_realized_face_char('リ', selection(4, 1))
            .expect("リ")
            .family,
        "OnlyC2"
    );
    let one_epoch_groups = crate::font::fallback_order::fallback_order_group_count();
    let one_epoch_caches = svc.realized_fontset_cache_len();
    assert!(one_epoch_groups > 0);
    assert!(one_epoch_caches > 0);
    for epoch in 2..=8 {
        svc.set_realized_fontset_context(4, epoch);
        assert_eq!(
            crate::font::fallback_order::fallback_order_groups_for_frame(4),
            0,
            "epoch {epoch} drops the previous face's groups"
        );
        assert_eq!(
            svc.resolved_font_for_realized_face_char('リ', selection(4, epoch))
                .expect("リ")
                .family,
            "OnlyC2"
        );
        assert!(
            crate::font::fallback_order::fallback_order_group_count() <= one_epoch_groups,
            "ten face changes must not keep every epoch"
        );
        assert!(svc.realized_fontset_cache_len() <= one_epoch_caches);
    }
    let frame_a = crate::font::fallback_order::fallback_order_groups_for_frame(4);
    assert_eq!(
        svc.resolved_font_for_realized_face_char('検', selection(5, 8))
            .expect("検")
            .family,
        "CoversBoth"
    );
    let frame_b = crate::font::fallback_order::fallback_order_groups_for_frame(5);
    assert!(frame_b > 0);
    svc.set_realized_fontset_context(5, 8);
    assert_eq!(
        crate::font::fallback_order::fallback_order_groups_for_frame(4),
        frame_a,
        "a frame switch at the same epoch keeps both frames"
    );
    svc.prune_dead_frame_fontsets(|frame| frame != 4);
    assert_eq!(
        crate::font::fallback_order::fallback_order_groups_for_frame(4),
        0
    );
    assert_eq!(
        crate::font::fallback_order::fallback_order_groups_for_frame(5),
        frame_b,
        "deleting frame 4 leaves frame 5's group"
    );
    drop(eval);
}

#[cfg(target_os = "linux")]
#[test]
fn two_faces_in_one_frame_publish_different_fallback_fonts() {
    use neomacs_display_protocol::face::Face;
    use neomacs_display_protocol::glyph_matrix::{
        FrameDisplayState, Glyph, GlyphArea, GlyphMatrix, WindowMatrixEntry,
    };
    use neomacs_display_protocol::types::Rect;

    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str(
        r#"(progn
            (set-fontset-font t nil "OnlyC2")
            (set-fontset-font t nil "CoversBoth" nil 'append))"#,
    )
    .expect("fallback specs");
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(MetricsFallbackBackend {
            only_c2: test_font_path(
                neomacs_test_fonts::plemol_jp_console_nf_regular().to_path_buf(),
            ),
            covers_both: test_font_path(neomacs_test_fonts::noto_sans_cjk_variable().to_path_buf()),
        }));
    svc.set_realized_fontset_context(9, 1);
    let moved =
        RealizedFaceFontSelection::new("DejaVu Sans", 400, false, 16.0).with_fontset(9, 1, 1);
    assert_eq!(
        svc.resolved_font_for_realized_face_char('検', moved)
            .expect("検")
            .family,
        "CoversBoth"
    );

    let mut state = FrameDisplayState::new(20, 1, 8.0, 16.0);
    for id in [1u32, 2] {
        let mut face = Face::new(FaceId::new(id));
        face.font_family = std::sync::Arc::from("DejaVu Sans");
        face.font_size = 16.0;
        face.font_weight = 400;
        state.faces.insert(FaceId::new(id), face);
    }
    let mut matrix = GlyphMatrix::new(1, 20);
    neomacs_display_protocol::glyph_matrix::MatrixRow::make_mut(&mut matrix.rows[0]).enabled = true;
    for (column, face) in [1u32, 2].into_iter().enumerate() {
        neomacs_display_protocol::glyph_matrix::MatrixRow::make_mut(&mut matrix.rows[0]).glyphs
            [GlyphArea::Text as usize]
            .push(Glyph::char('リ', FaceId::new(face), column));
    }
    state.window_matrices.push(WindowMatrixEntry {
        window_id: neomacs_display_protocol::types::DisplayWindowId::new(1),
        matrix: matrix.seal(),
        pixel_bounds: Rect::new(0.0, 0.0, 160.0, 16.0),
        text_pixel_bounds: Rect::new(0.0, 0.0, 160.0, 16.0),
        text_clip_bounds: None,
        selected: true,
    });
    let mut service = Some(svc);
    realize_frame_fonts(&mut state, FrameFonts::of_optional(&mut service));
    let family = |face: u32| {
        let fonts = state
            .char_fonts
            .get(&FaceId::new(face))
            .unwrap_or_else(|| panic!("face {face}"));
        let glyph = fonts.get(&'リ').unwrap_or_else(|| panic!("face {face} リ"));
        state.fonts[&glyph.resolved_font_id].family.clone()
    };
    assert_eq!(family(1), "CoversBoth");
    assert_eq!(family(2), "OnlyC2");
    drop(eval);
}

#[cfg(target_os = "linux")]
#[test]
fn worker_frame_switch_keeps_the_main_fallback_order() {
    use crate::display_item::{
        DisplayItem, DisplayItemKind, DisplayTextRun, RenderFaceRef, SourceSpan,
    };
    use crate::display_row::face_state::DisplayRowFace;
    use crate::row_layout::font_measurement::{FontMeasurementSnapshot, WorkerFontMeasurements};

    // The worker service is rebuilt from this catalog, so the primary receipt
    // has to be that catalog's DejaVu Sans. A stand-in backend would fail the
    // receipt check and never reach the order map.
    let eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let mut main = make_svc();
    assert!(
        main.synchronize_symbol_font_policy(true, None).changed(),
        "the worker must absorb a symbol policy that is not the default"
    );
    let mut face = DisplayRowFace::from_resolved(
        FaceId::new(1),
        &crate::neovm_bridge::ResolvedFace::default(),
    );
    face.font_family = std::sync::Arc::from("DejaVu Sans");
    face.font_weight = 400;
    face.font_size = 16.0;
    let faces = [face];
    let items = [DisplayItem::new(
        SourceSpan::synthetic(1, 0, 1),
        RenderFaceRef::FaceId(faces[0].face_id),
        DisplayItemKind::TextRun(DisplayTextRun::independent("検")),
    )];
    let mut worker = WorkerFontMeasurements::default();
    main.set_realized_fontset_context(11, 1);
    let frame_a = FontMeasurementSnapshot::capture(&faces, &mut main, &items).expect("frame A");
    worker
        .prepare(&frame_a, &faces, &|| false)
        .expect("worker absorbs the symbol policy");
    let moved = crate::font::fallback_order::FallbackOrderKey {
        fontset: crate::font::fallback_order::FaceFontsetId {
            frame: 11,
            face: 1,
            face_epoch: 1,
        },
        fontset_name: None,
        default_fallback: false,
        family: "DejaVu Sans".to_string(),
        weight: 400,
        slant: 0,
        width: 100,
        size: None,
        fontset_generation: 1,
    };
    let captured = crate::font::fallback_order::fallback_order_groups_for_frame(11);
    assert!(
        captured >= 1,
        "the worker's first install must not clear the group capture just recorded"
    );
    crate::font::fallback_order::promote_fallback(
        &moved,
        &neovm_core::emacs_core::fontset::FontSpecEntry::ExplicitNone,
    );
    let planted = crate::font::fallback_order::fallback_order_groups_for_frame(11);
    assert!(
        planted >= captured,
        "the move under test is planted after the worker's first install"
    );
    main.set_realized_fontset_context(22, 1);
    let frame_b = FontMeasurementSnapshot::capture(&faces, &mut main, &items).expect("frame B");
    worker
        .prepare(&frame_b, &faces, &|| false)
        .expect("frame B reuses the worker service");
    assert_eq!(
        worker.cache_rebuilds(),
        1,
        "a frame switch is context, not a service rebuild"
    );
    assert_eq!(
        crate::font::fallback_order::fallback_order_groups_for_frame(11),
        planted,
        "frame B's prepare must not clear frame A's moved front"
    );
    drop(eval);
}

#[test]
fn stale_epoch_context_keeps_the_newer_fallback_group() {
    let mut newer = make_svc();
    newer.set_realized_fontset_context(4, 2);
    let key = crate::font::fallback_order::FallbackOrderKey {
        fontset: crate::font::fallback_order::FaceFontsetId {
            frame: 4,
            face: 1,
            face_epoch: 2,
        },
        fontset_name: None,
        default_fallback: false,
        family: "Probe".to_string(),
        weight: 400,
        slant: 0,
        width: 100,
        size: None,
        fontset_generation: 1,
    };
    crate::font::fallback_order::promote_fallback(
        &key,
        &neovm_core::emacs_core::fontset::FontSpecEntry::ExplicitNone,
    );
    let mut stale = make_svc();
    stale.set_realized_fontset_context(4, 1);
    assert_eq!(
        crate::font::fallback_order::fallback_order_groups_for_frame(4),
        1,
        "a stale epoch must not drop the newer epoch's group"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn worker_epoch_churn_past_the_query_cap_keeps_the_moved_front() {
    use crate::display_item::{
        DisplayItem, DisplayItemKind, DisplayTextRun, RenderFaceRef, SourceSpan,
    };
    use crate::display_row::face_state::DisplayRowFace;
    use crate::row_layout::font_measurement::{FontMeasurementSnapshot, WorkerFontMeasurements};

    let eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let mut main = make_svc();
    assert!(main.synchronize_symbol_font_policy(true, None).changed());
    let mut face = DisplayRowFace::from_resolved(
        FaceId::new(1),
        &crate::neovm_bridge::ResolvedFace::default(),
    );
    face.font_family = std::sync::Arc::from("DejaVu Sans");
    face.font_weight = 400;
    face.font_size = 16.0;
    let faces = [face];
    let items = [DisplayItem::new(
        SourceSpan::synthetic(1, 0, 1),
        RenderFaceRef::FaceId(faces[0].face_id),
        DisplayItemKind::TextRun(DisplayTextRun::independent("検")),
    )];
    let mut worker = WorkerFontMeasurements::default();
    // One new key per epoch. 513 epochs is one past the 512-query cap.
    for epoch in 1..=513 {
        main.set_realized_fontset_context(11, epoch);
        if epoch == 513 {
            crate::font::fallback_order::promote_fallback(
                &crate::font::fallback_order::FallbackOrderKey {
                    fontset: crate::font::fallback_order::FaceFontsetId {
                        frame: 11,
                        face: 1,
                        face_epoch: 513,
                    },
                    fontset_name: None,
                    default_fallback: false,
                    family: "DejaVu Sans".to_string(),
                    weight: 400,
                    slant: 0,
                    width: 100,
                    size: None,
                    fontset_generation: 1,
                },
                &neovm_core::emacs_core::fontset::FontSpecEntry::ExplicitNone,
            );
        }
        let snapshot =
            FontMeasurementSnapshot::capture(&faces, &mut main, &items).expect("epoch snapshot");
        worker
            .prepare(&snapshot, &faces, &|| false)
            .expect("epoch prepare");
    }
    assert_eq!(
        worker.cache_rebuilds(),
        1,
        "stale epochs are dropped before the fit check, so the cap does not rebuild"
    );
    assert!(
        crate::font::fallback_order::fallback_order_groups_for_frame(11) >= 1,
        "crossing the query cap must not clear the current epoch's moved front"
    );
    drop(eval);
}

#[cfg(target_os = "linux")]
#[test]
fn worker_epoch_advance_prunes_its_own_fontset_caches() {
    use crate::display_item::{
        DisplayItem, DisplayItemKind, DisplayTextRun, RenderFaceRef, SourceSpan,
    };
    use crate::display_row::face_state::DisplayRowFace;
    use crate::row_layout::font_measurement::{FontMeasurementSnapshot, WorkerFontMeasurements};

    // Main records the epoch before the worker exists. The worker's snapshot
    // therefore never advances the process mark, and its own caches still
    // have to drop the epoch it just left.
    let eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let mut main = make_svc();
    assert!(main.synchronize_symbol_font_policy(true, None).changed());
    let mut face = DisplayRowFace::from_resolved(
        FaceId::new(1),
        &crate::neovm_bridge::ResolvedFace::default(),
    );
    face.font_family = std::sync::Arc::from("DejaVu Sans");
    face.font_weight = 400;
    face.font_size = 16.0;
    let faces = [face];
    let items = [DisplayItem::new(
        SourceSpan::synthetic(1, 0, 1),
        RenderFaceRef::FaceId(faces[0].face_id),
        DisplayItemKind::TextRun(DisplayTextRun::independent("検")),
    )];
    let mut worker = WorkerFontMeasurements::default();

    fn measure(
        worker: &mut WorkerFontMeasurements,
        snapshot: &FontMeasurementSnapshot,
        faces: &[DisplayRowFace],
    ) {
        let service = worker
            .prepare(snapshot, faces, &|| false)
            .expect("worker prepare");
        let (frame, epoch) = service.realized_fontset_context();
        let face = &faces[0];
        let selection = face
            .font_selection()
            .with_fontset(frame, face.face_id.get(), epoch);
        let _ = service.resolved_font_for_realized_face_char('検', selection);
    }

    main.set_realized_fontset_context(11, 1);
    let epoch_one =
        FontMeasurementSnapshot::capture(&faces, &mut main, &items).expect("epoch 1 snapshot");
    measure(&mut worker, &epoch_one, &faces);
    let filled = worker.entries_at_face_epoch(1);
    assert!(
        filled > 0,
        "epoch 1 must leave a worker cache entry before the next epoch can prove a prune"
    );
    main.set_realized_fontset_context(11, 2);
    let epoch_two =
        FontMeasurementSnapshot::capture(&faces, &mut main, &items).expect("epoch 2 snapshot");
    measure(&mut worker, &epoch_two, &faces);
    assert_eq!(
        worker.cache_rebuilds(),
        1,
        "the epoch change is context, not a service rebuild"
    );
    assert_eq!(
        worker.entries_at_face_epoch(1),
        0,
        "the worker must drop its own epoch 1 fontset caches when main already recorded epoch 2"
    );
    drop(eval);
}

#[test]
fn second_service_adopts_symbol_policy_without_clearing_orders() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let mut main = make_svc();
    assert!(main.synchronize_symbol_font_policy(true, None).changed());
    crate::font::fallback_order::promote_fallback(
        &crate::font::fallback_order::FallbackOrderKey {
            fontset: crate::font::fallback_order::FaceFontsetId {
                frame: 31,
                face: 1,
                face_epoch: 1,
            },
            fontset_name: None,
            default_fallback: false,
            family: "Probe".to_string(),
            weight: 400,
            slant: 0,
            width: 100,
            size: None,
            fontset_generation: 1,
        },
        &neovm_core::emacs_core::fontset::FontSpecEntry::ExplicitNone,
    );
    assert_eq!(
        crate::font::fallback_order::fallback_order_groups_for_frame(31),
        1
    );
    // make-syntax-table is a Lisp wrapper around make-char-table. This eval
    // context has the primitive. The write moves char_table_write_tick and
    // leaves the symbol selection alone.
    let tick_before = neovm_core::emacs_core::fontset::char_script_table_generation();
    eval.eval_str("(make-char-table nil)")
        .expect("make-char-table");
    assert!(
        neovm_core::emacs_core::fontset::char_script_table_generation() > tick_before,
        "the char-table write must move the process-wide tick"
    );
    let mut font_at = make_svc();
    assert!(font_at.synchronize_symbol_font_policy(true, None).changed());
    assert_eq!(
        crate::font::fallback_order::fallback_order_groups_for_frame(31),
        1,
        "a second service adopting the same symbol policy must not clear fallback orders"
    );
    drop(eval);
}

#[test]
fn second_service_display_identity_keeps_the_moved_front() {
    use neomacs_display_protocol::GraphicalBackend;

    let display = GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::Wayland);
    let mut main = make_svc();
    main.set_display_identity(display.clone());
    crate::font::fallback_order::promote_fallback(
        &crate::font::fallback_order::FallbackOrderKey {
            fontset: crate::font::fallback_order::FaceFontsetId {
                frame: 32,
                face: 1,
                face_epoch: 1,
            },
            fontset_name: None,
            default_fallback: false,
            family: "Probe".to_string(),
            weight: 400,
            slant: 0,
            width: 100,
            size: None,
            fontset_generation: 1,
        },
        &neovm_core::emacs_core::fontset::FontSpecEntry::ExplicitNone,
    );
    assert_eq!(
        crate::font::fallback_order::fallback_order_groups_for_frame(32),
        1
    );
    let mut font_at = make_svc();
    font_at.set_display_identity(display);
    assert_eq!(
        crate::font::fallback_order::fallback_order_groups_for_frame(32),
        1,
        "a second service binding the same render options must not clear fallback orders"
    );
}

#[test]
fn second_service_catalog_sync_keeps_the_moved_front() {
    use neomacs_display_protocol::{
        DesktopFontHinting, DesktopFontRenderOptions, GraphicalBackend,
    };

    let display = GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::Wayland);
    let mut main = make_svc();
    let mut font_at = make_svc();
    main.set_display_identity(display.clone());
    font_at.set_display_identity(display.clone());
    assert!(
        display.observe_font_render_options(DesktopFontRenderOptions {
            hinting: DesktopFontHinting::Full,
            ..Default::default()
        })
    );
    let edge = main.synchronize_font_catalog();
    assert!(edge.rendering_changed);
    crate::font::fallback_order::promote_fallback(
        &crate::font::fallback_order::FallbackOrderKey {
            fontset: crate::font::fallback_order::FaceFontsetId {
                frame: 33,
                face: 1,
                face_epoch: 1,
            },
            fontset_name: None,
            default_fallback: false,
            family: "Probe".to_string(),
            weight: 400,
            slant: 0,
            width: 100,
            size: None,
            fontset_generation: 1,
        },
        &neovm_core::emacs_core::fontset::FontSpecEntry::ExplicitNone,
    );
    assert_eq!(
        crate::font::fallback_order::fallback_order_groups_for_frame(33),
        1
    );
    let follow = font_at.synchronize_font_catalog();
    assert!(follow.rendering_changed);
    assert_eq!(
        crate::font::fallback_order::fallback_order_groups_for_frame(33),
        1,
        "a second service's catalog sync of the same render edge must not clear fallback orders"
    );
}

#[test]
fn second_service_native_catalog_publication_keeps_the_moved_front() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize},
    };
    let catalog = crate::font::metrics::test_catalog::standard_catalog().clone();
    let mut main = make_svc();
    let mut font_at = make_svc();
    main.font_resolver
        .replace_backend(Box::new(ChangingCatalogBackend {
            catalog: catalog.clone(),
            pending: Arc::new(AtomicBool::new(true)),
            advances: Arc::new(AtomicUsize::new(0)),
            generation: Arc::new(AtomicU64::new(1)),
        }));
    font_at
        .font_resolver
        .replace_backend(Box::new(ChangingCatalogBackend {
            catalog,
            pending: Arc::new(AtomicBool::new(true)),
            advances: Arc::new(AtomicUsize::new(0)),
            generation: Arc::new(AtomicU64::new(1)),
        }));
    assert!(main.synchronize_font_catalog().catalog.changed());
    crate::font::fallback_order::promote_fallback(
        &crate::font::fallback_order::FallbackOrderKey {
            fontset: crate::font::fallback_order::FaceFontsetId {
                frame: 34,
                face: 1,
                face_epoch: 1,
            },
            fontset_name: None,
            default_fallback: false,
            family: "Probe".to_string(),
            weight: 400,
            slant: 0,
            width: 100,
            size: None,
            fontset_generation: 1,
        },
        &neovm_core::emacs_core::fontset::FontSpecEntry::ExplicitNone,
    );
    assert_eq!(
        crate::font::fallback_order::fallback_order_groups_for_frame(34),
        1
    );
    assert!(font_at.synchronize_font_catalog().catalog.changed());
    assert_eq!(
        crate::font::fallback_order::fallback_order_groups_for_frame(34),
        1,
        "a second service observing the same catalog publication must not clear fallback orders"
    );
}

#[test]
fn second_service_unshared_catalog_event_clears_the_moved_front() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize},
    };
    let catalog = crate::font::metrics::test_catalog::standard_catalog().clone();
    let mut main = make_svc();
    let mut font_at = make_svc();
    main.font_resolver
        .replace_backend(Box::new(ChangingCatalogBackend {
            catalog: catalog.clone(),
            pending: Arc::new(AtomicBool::new(true)),
            advances: Arc::new(AtomicUsize::new(0)),
            generation: Arc::new(AtomicU64::new(0)),
        }));
    font_at
        .font_resolver
        .replace_backend(Box::new(ChangingCatalogBackend {
            catalog,
            pending: Arc::new(AtomicBool::new(true)),
            advances: Arc::new(AtomicUsize::new(0)),
            generation: Arc::new(AtomicU64::new(0)),
        }));
    assert!(main.synchronize_font_catalog().catalog.changed());
    crate::font::fallback_order::promote_fallback(
        &crate::font::fallback_order::FallbackOrderKey {
            fontset: crate::font::fallback_order::FaceFontsetId {
                frame: 35,
                face: 1,
                face_epoch: 1,
            },
            fontset_name: None,
            default_fallback: false,
            family: "Probe".to_string(),
            weight: 400,
            slant: 0,
            width: 100,
            size: None,
            fontset_generation: 1,
        },
        &neovm_core::emacs_core::fontset::FontSpecEntry::ExplicitNone,
    );
    assert!(font_at.synchronize_font_catalog().catalog.changed());
    assert_eq!(
        crate::font::fallback_order::fallback_order_groups_for_frame(35),
        0,
        "generation 0 is not a shared publication, so the second Changed poll still clears orders"
    );
}

/// The catalog pollers are the engine layout service and the font-at host.
/// Row workers do not poll; they follow `MeasurementRevision::rebuild_key`.
/// Publication 1 clears on the engine's poll. The font-at host's poll of
/// that same publication does not clear again. Publication 2 clears again.
#[test]
fn non_zero_catalog_publication_clears_orders_and_the_next_publication_clears_again() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    };
    let catalog = crate::font::metrics::test_catalog::standard_catalog().clone();
    let generation = Arc::new(AtomicU64::new(1));
    let main_pending = Arc::new(AtomicBool::new(true));
    let mut main = make_svc();
    let mut font_at = make_svc();
    main.font_resolver
        .replace_backend(Box::new(ChangingCatalogBackend {
            catalog: catalog.clone(),
            pending: Arc::clone(&main_pending),
            advances: Arc::new(AtomicUsize::new(0)),
            generation: Arc::clone(&generation),
        }));
    font_at
        .font_resolver
        .replace_backend(Box::new(ChangingCatalogBackend {
            catalog,
            pending: Arc::new(AtomicBool::new(true)),
            advances: Arc::new(AtomicUsize::new(0)),
            generation: Arc::clone(&generation),
        }));
    crate::font::fallback_order::promote_fallback(
        &crate::font::fallback_order::FallbackOrderKey {
            fontset: crate::font::fallback_order::FaceFontsetId {
                frame: 36,
                face: 1,
                face_epoch: 1,
            },
            fontset_name: None,
            default_fallback: false,
            family: "Probe".to_string(),
            weight: 400,
            slant: 0,
            width: 100,
            size: None,
            fontset_generation: 1,
        },
        &neovm_core::emacs_core::fontset::FontSpecEntry::ExplicitNone,
    );
    assert_eq!(
        crate::font::fallback_order::fallback_order_groups_for_frame(36),
        1
    );
    assert!(main.synchronize_font_catalog().catalog.changed());
    assert_eq!(
        crate::font::fallback_order::fallback_order_groups_for_frame(36),
        0,
        "the engine service's poll of a non-zero catalog publication clears orders"
    );
    crate::font::fallback_order::promote_fallback(
        &crate::font::fallback_order::FallbackOrderKey {
            fontset: crate::font::fallback_order::FaceFontsetId {
                frame: 36,
                face: 1,
                face_epoch: 1,
            },
            fontset_name: None,
            default_fallback: false,
            family: "Probe".to_string(),
            weight: 400,
            slant: 0,
            width: 100,
            size: None,
            fontset_generation: 1,
        },
        &neovm_core::emacs_core::fontset::FontSpecEntry::ExplicitNone,
    );
    assert!(font_at.synchronize_font_catalog().catalog.changed());
    assert_eq!(
        crate::font::fallback_order::fallback_order_groups_for_frame(36),
        1,
        "the font-at host's poll of the same publication does not clear orders again"
    );
    main_pending.store(true, Ordering::Release);
    generation.store(2, Ordering::Release);
    assert!(main.synchronize_font_catalog().catalog.changed());
    assert_eq!(
        crate::font::fallback_order::fallback_order_groups_for_frame(36),
        0,
        "the next publication is a new clear, not one the high-water mark suppresses"
    );
}

#[test]
fn worker_symbol_tick_keeps_font_caches_warm() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let mut main = make_svc();
    assert!(main.synchronize_symbol_font_policy(true, None).changed());
    let before = main
        .capture_worker_font_policy(&[("monospace", '中', 400, false, 13.0)], 4096)
        .expect("unicode capture");
    let mut worker = make_svc();
    worker.install_worker_font_policy(&before);
    worker.font_metrics("monospace", 400, false, 13.0);
    let cached = worker.metrics_cache.len();
    assert!(cached > 0, "the worker must fill a cache before the tick");

    let tick = neovm_core::emacs_core::fontset::char_script_table_generation();
    eval.eval_str("(make-char-table nil)")
        .expect("make-char-table");
    assert!(neovm_core::emacs_core::fontset::char_script_table_generation() > tick);
    assert!(
        !main.synchronize_symbol_font_policy(true, None).changed(),
        "a char-table write with the same symbol ranges is not a selection change"
    );
    let after = main
        .capture_worker_font_policy(&[("monospace", '中', 400, false, 13.0)], 4096)
        .expect("capture after the tick");
    assert_ne!(
        before.symbols.key.char_script_table_generation,
        after.symbols.key.char_script_table_generation,
        "main records the new tick on an unchanged selection"
    );
    worker.install_worker_font_policy(&after);
    assert_eq!(
        worker.metrics_cache.len(),
        cached,
        "a char-table tick must not cold-clear the worker font caches"
    );

    let mut changed = after.clone();
    changed.symbols.symbol_ranges.push((0x30, 0x39));
    worker.install_worker_font_policy(&changed);
    assert!(
        worker.metrics_cache.is_empty(),
        "a real symbol-range change still clears the worker caches"
    );
    drop(eval);
}

#[test]
fn ascii_worker_policy_keeps_unicode_font_caches_warm() {
    let source = crate::font::metrics::test_catalog::metrics_service();
    let mut unicode = source
        .capture_worker_font_policy(&[("monospace", '中', 400, false, 13.0)], 4096)
        .unwrap();
    unicode.symbols.key.use_primary_font = true;
    unicode.symbols.symbol_ranges = vec![(0x4e2d, 0x4e2d)];
    let ascii = source.capture_worker_font_policy(&[], 4096).unwrap();
    let mut worker = crate::font::metrics::test_catalog::metrics_service();
    worker.install_worker_font_policy(&unicode);
    worker.font_metrics("monospace", 400, false, 13.0);
    let cached = worker.metrics_cache.len();
    assert!(cached > 0);
    worker.install_worker_font_policy(&ascii);
    assert_eq!(
        worker.metrics_cache.len(),
        cached,
        "ASCII does not consume symbol-font policy and must not clear the native cache"
    );
    worker.install_worker_font_policy(&unicode);
    assert_eq!(worker.metrics_cache.len(), cached);
}

fn dual_width_fixed_pitch_service(
    backend: FontBackendKind,
    spacing: i32,
) -> (FontMetricsService, String, fontdb::ID) {
    let fixture = neomacs_test_fonts::plemol_jp_console_nf_regular()
        .to_string_lossy()
        .into_owned();
    let mut svc = make_svc();
    let ids = FontFileCache::open_file(svc.font_system.db_mut(), &fixture, 0).unwrap();
    let face = svc.font_system.db().face(ids[0]).unwrap();
    let family = face.families[0].0.clone();
    let identity = ResolvedFontIdentity::from_platform_file_with_variations(
        backend,
        &fixture,
        face.index,
        Some(face.post_script_name.clone()),
        Vec::new(),
    );
    svc.font_resolver
        .replace_backend(Box::new(NativeMetricsPrimaryBackend {
            candidates: vec![platform_file_candidate(
                identity,
                crate::font_backend::PlatformFontMetadata {
                    foundry: None,
                    family: family.clone(),
                    weight: Some(400),
                    slant: FontSlant::Normal,
                    width: Some(FontWidth::Normal),
                    spacing: Some(spacing),
                    design_metrics: None,
                    size: crate::font_backend::PlatformFontSize::Scalable,
                },
            )],
            metrics: crate::font_backend::PlatformFontDesignMetrics {
                units_per_em: 1000,
                ascent: 1000,
                descent: 300,
                line_gap: 0,
                max_advance: 528,
                space_advance: 528,
                average_advance: 528,
            },
        }));
    (svc, family, ids[0])
}

#[test]
fn fixed_pitch_outline_preserves_two_cell_cjk_advances() {
    let (mut svc, family, _) = dual_width_fixed_pitch_service(FontBackendKind::CoreText, 100);
    let primary = svc
        .resolved_font_for_face(&family, 400, false, 14.0)
        .unwrap();
    let cjk = svc
        .resolved_font_for_char('漢', &family, 400, false, 14.0)
        .unwrap();
    assert_eq!(
        primary.id, cjk.id,
        "CJK belongs to the primary face, not fallback"
    );
    assert_eq!(cjk.identity, primary.identity);
    assert_eq!(
        svc.char_width('漢', &family, 400, false, 14.0),
        14.0,
        "GNU macfont preserves two rounded 7px cells, despite fixed-pitch metadata"
    );
    let measured = svc.shape_run_for_realized_face(
        "漢字",
        RealizedFaceFontSelection::new(&family, 400, false, 14.0),
    );
    assert_eq!(
        measured.iter().map(|glyph| glyph.x_advance).sum::<f32>(),
        28.0,
        "text-run measurement must use the same normalized advances as publication"
    );
    let (glyphs, _) = svc
        .resolved_glyphs_for_cluster("漢字", &family, 400, false, 14.0)
        .unwrap();
    assert_eq!(
        glyphs
            .iter()
            .map(|glyph| glyph.x_advance)
            .collect::<Vec<_>>(),
        vec![14.0, 14.0],
        "shaped outlines must use the same multi-cell policy"
    );
    assert_eq!(
        glyphs.iter().map(|glyph| glyph.x).collect::<Vec<_>>(),
        vec![0.0, 14.0],
        "advance correction must move subsequent glyphs, preserving shaping offsets"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn fixed_pitch_ascii_preserves_opened_font_advances_at_fractional_scale() {
    let (mut svc, family, _) = dual_width_fixed_pitch_service(FontBackendKind::Fontconfig, 100);
    let scale = neomacs_display_protocol::geometry::DeviceScale::new(1.75).unwrap();
    svc.set_device_scale(scale);
    let widths = svc.fill_ascii_widths(&family, 400, false, 13.0);
    // Attested GNU Plemol regular #0 at 13px reports 7 for both 'a' and
    // space. Its 23px result is 12; dividing that by 1.75 describes the wrong
    // grid for this opened 13px font, even though rasterization uses 23px.
    assert_eq!(widths['a' as usize], 7.0);
    assert_eq!(widths[' ' as usize], 7.0);
}

struct PositionedClusterShaper(Vec<ShapedGlyph>);
impl crate::text_shaper::TextShaper for PositionedClusterShaper {
    fn shape_run(
        &mut self,
        _: &mut cosmic_text::FontSystem,
        _: &str,
        _: &cosmic_text::Attrs<'_>,
        _: f32,
        _: f32,
        _: crate::text_shaper::TextShapeDirection,
    ) -> Vec<ShapedGlyph> {
        self.0.clone()
    }
}

#[test]
fn monospace_cluster_preserves_rtl_pen_order() {
    for reversed in [false, true] {
        let (mut svc, family, font_id) =
            dual_width_fixed_pitch_service(FontBackendKind::CoreText, 100);
        let positions = if reversed {
            [14.784, 7.392, 0.0]
        } else {
            [0.0, 7.392, 14.784]
        };
        svc.shaper = Box::new(PositionedClusterShaper(
            positions
                .into_iter()
                .enumerate()
                .map(|(index, pen_x)| ShapedGlyph {
                    font_id,
                    glyph_id: 1,
                    x: cosmic_text::SubpixelBin::new(pen_x).0 as f32,
                    position: ShapedGlyphPosition {
                        pen_x,
                        offset_x: 0.0,
                        offset_y: 0.0,
                    },
                    y: 0.0,
                    x_advance: 7.392,
                    cluster_start: index,
                    cluster_end: index + 1,
                })
                .collect(),
        ));
        let (glyphs, _) = svc
            .resolved_glyphs_for_cluster("abc", &family, 400, false, 14.0)
            .unwrap();
        let expected = if reversed {
            vec![14.0, 7.0, 0.0]
        } else {
            vec![0.0, 7.0, 14.0]
        };
        assert_eq!(
            glyphs.iter().map(|glyph| glyph.x).collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn proportional_cluster_rounds_advances_and_negative_mark_offsets() {
    // Every GNU Emacs 31.1 backend (`src/hbfont.c:595-597`,
    // `src/macfont.m:3223-3229`, `src/w32uniscribe.c:303, 512`) rounds both
    // glyph advances (`lround(7.392) = 7`) and horizontal offsets
    // (`lround(0.9) = 1`, `lround(-7.2) = -7`), placing glyphs at
    // `[0 + 1, 7 + (-7), 14 + 0] = [1, 0, 14]`.
    for backend in [FontBackendKind::CoreText, FontBackendKind::Fontconfig] {
        let (mut svc, family, font_id) = dual_width_fixed_pitch_service(backend, 90);
        let positions = [(0.0, 0.9), (7.0, -7.2), (14.0, 0.0)];
        svc.shaper = Box::new(PositionedClusterShaper(
            positions
                .into_iter()
                .enumerate()
                .map(|(index, (pen_x, offset_x))| ShapedGlyph {
                    font_id,
                    glyph_id: 1,
                    x: cosmic_text::SubpixelBin::new(pen_x + offset_x).0 as f32,
                    position: ShapedGlyphPosition {
                        pen_x,
                        offset_x,
                        offset_y: 0.0,
                    },
                    y: 0.0,
                    x_advance: 7.392,
                    cluster_start: index,
                    cluster_end: index + 1,
                })
                .collect(),
        ));
        let (glyphs, fonts) = svc
            .resolved_glyphs_for_cluster("abc", &family, 400, false, 14.0)
            .unwrap();
        assert_eq!(fonts[0].glyph_advance, ResolvedFontAdvance::IntegerPerGlyph);
        assert_eq!(
            glyphs.iter().map(|glyph| glyph.x).collect::<Vec<_>>(),
            vec![1.0, 0.0, 14.0]
        );
        assert_eq!(
            glyphs
                .iter()
                .map(|glyph| glyph.x_advance)
                .collect::<Vec<_>>(),
            vec![7.0, 7.0, 7.0]
        );
    }
}

/// Issue #1140: a CoreText Nerd Font / variable monospace font with
/// `post.isFixedPitch = 0` (`spacing = 90`, `ProportionalOrDual`) and a
/// fractional advance (e.g. `FiraCode Nerd Font` at 12pt = 7.38px, 11pt = 6.765px,
/// 13pt = 7.995px) must publish `ResolvedFontAdvance::IntegerPerGlyph` so
/// `frame-char-width`, ASCII widths, simple-copy advances, and shaped 100-char
/// runs all agree on the GNU `lround` integer grid (`7 * 100 = 700px`, not `738px`).
#[test]
fn issue_1140_coretext_fractional_advance_font_matches_frame_char_width() {
    let (mut svc, family, font_id) = dual_width_fixed_pitch_service(FontBackendKind::CoreText, 90);
    // Test across sizes whose raw swash advances are fractional: 11pt, 12pt, 13pt.
    for size in [11.0_f32, 12.0, 13.0] {
        let selection = RealizedFaceFontSelection::new(&family, 400, false, size);
        let materialized = svc
            .materialized_font_for_realized_face_char('x', selection)
            .expect("CoreText dual-width font materializes");
        assert_eq!(
            materialized.font.glyph_advance,
            ResolvedFontAdvance::IntegerPerGlyph,
            "CoreText non-fixed-pitch font must publish IntegerPerGlyph at {size}pt"
        );
        let frame_metrics = svc.font_metrics_for_selection(selection);
        assert_eq!(
            frame_metrics.char_width,
            frame_metrics.char_width.round(),
            "frame-char-width must be integer at {size}pt"
        );
        let ascii_widths = svc.fill_ascii_widths(&family, 400, false, size);
        for byte in 0usize..128 {
            assert_eq!(
                ascii_widths[byte],
                ascii_widths[byte].round(),
                "ASCII width for byte {byte} must be integer at {size}pt"
            );
        }
        let x_width = svc.char_width_for_realized_face('x', selection);
        assert_eq!(
            x_width,
            x_width.round(),
            "char_width('x') must be integer at {size}pt"
        );
        let (_, simple_copy_x) = svc
            .simple_copy_glyph_for_char(&materialized, 'x')
            .expect("simple copy glyph");
        assert_eq!(simple_copy_x, x_width);

        // Simulate a 100-char shaped run with FiraCode-like fractional advances
        // (`7.38` at 12pt, `6.765` at 11pt, `7.995` at 13pt).
        let raw_adv = match size as u32 {
            11 => 6.765_f32,
            12 => 7.38_f32,
            _ => 7.995_f32,
        };
        let expected_cell = raw_adv.round();
        svc.shaper = Box::new(PositionedClusterShaper(
            (0..100)
                .map(|i| ShapedGlyph {
                    font_id,
                    glyph_id: 1,
                    x: (i as f32 * raw_adv).floor(),
                    position: ShapedGlyphPosition {
                        pen_x: i as f32 * raw_adv,
                        offset_x: 0.0,
                        offset_y: 0.0,
                    },
                    y: 0.0,
                    x_advance: raw_adv,
                    cluster_start: i,
                    cluster_end: i + 1,
                })
                .collect(),
        ));
        let hundred_x = "x".repeat(100);
        let shaped = svc.shape_run_for_realized_face(&hundred_x, selection);
        let total_advance: f32 = shaped.iter().map(|g| g.x_advance).sum();
        assert_eq!(
            total_advance,
            expected_cell * 100.0,
            "100-char shaped run must advance by 100 * lround({raw_adv}) = {} (not {})",
            expected_cell * 100.0,
            raw_adv * 100.0,
        );
        assert_eq!(
            shaped.last().expect("last glyph").x,
            expected_cell * 99.0,
            "final glyph x must sit on exact integer grid at {size}pt"
        );
    }
}

/// GNU Emacs 31.1 rounds every glyph advance and shaped offset to integer pixels
/// across all font drivers: Linux (`src/ftcrfont.c:103`, `src/hbfont.c:595-597`),
/// macOS (`src/macfont.m:1290, 1300, 3223-3229`), and Windows (`src/w32font.c`,
/// `src/w32uniscribe.c:303, 512`). Non-fixed-pitch fonts (`spacing = 90`,
/// `ProportionalOrDual`) must publish `ResolvedFontAdvance::IntegerPerGlyph` and
/// produce integer `lround` advances on every backend, not only CoreText/macOS.
#[test]
fn all_backends_non_fixed_pitch_publish_integer_per_glyph_and_lround_shaped_runs() {
    for backend in [
        FontBackendKind::Fontconfig,
        FontBackendKind::CoreText,
        FontBackendKind::DirectWrite,
    ] {
        let (mut svc, family, font_id) = dual_width_fixed_pitch_service(backend, 90);
        let selection = RealizedFaceFontSelection::new(&family, 400, false, 12.0);
        let materialized = svc
            .materialized_font_for_realized_face_char('x', selection)
            .unwrap_or_else(|| panic!("{backend:?} dual-width font materializes"));
        assert_eq!(
            materialized.font.glyph_advance,
            ResolvedFontAdvance::IntegerPerGlyph,
            "{backend:?} non-fixed-pitch font must publish IntegerPerGlyph"
        );

        let positions = [(0.0, 0.9), (7.392, -7.2), (14.784, 0.0)];
        svc.shaper = Box::new(PositionedClusterShaper(
            positions
                .into_iter()
                .enumerate()
                .map(|(index, (pen_x, offset_x))| ShapedGlyph {
                    font_id,
                    glyph_id: 1,
                    x: cosmic_text::SubpixelBin::new(pen_x + offset_x).0 as f32,
                    position: ShapedGlyphPosition {
                        pen_x,
                        offset_x,
                        offset_y: 0.0,
                    },
                    y: 0.0,
                    x_advance: 7.392,
                    cluster_start: index,
                    cluster_end: index + 1,
                })
                .collect(),
        ));
        let (glyphs, fonts) = svc
            .resolved_glyphs_for_cluster("abc", &family, 400, false, 12.0)
            .unwrap();
        assert_eq!(fonts[0].glyph_advance, ResolvedFontAdvance::IntegerPerGlyph);
        assert_eq!(
            glyphs.iter().map(|g| g.x_advance).collect::<Vec<_>>(),
            vec![7.0, 7.0, 7.0],
            "{backend:?} shaped advances must be GNU lround integers"
        );
        assert_eq!(
            glyphs.iter().map(|g| g.x).collect::<Vec<_>>(),
            vec![1.0, 0.0, 14.0],
            "{backend:?} shaped x positions must sum integer advances + lround offsets"
        );
    }
}

#[test]
fn monospace_cluster_keeps_zero_width_marks_on_their_shared_pen() {
    for mark_first in [false, true] {
        let (mut svc, family, font_id) =
            dual_width_fixed_pitch_service(FontBackendKind::CoreText, 100);
        let mut positions = vec![(0.0, 0.0, 7.392), (0.0, -0.2, 0.0), (7.392, 0.0, 7.392)];
        if mark_first {
            positions.swap(0, 1);
        }
        svc.shaper = Box::new(PositionedClusterShaper(
            positions
                .into_iter()
                .enumerate()
                .map(|(index, (pen_x, offset_x, x_advance))| ShapedGlyph {
                    font_id,
                    glyph_id: 1,
                    x: cosmic_text::SubpixelBin::new(pen_x + offset_x).0 as f32,
                    position: ShapedGlyphPosition {
                        pen_x,
                        offset_x,
                        offset_y: 0.0,
                    },
                    y: 0.0,
                    x_advance,
                    cluster_start: index,
                    cluster_end: index + 1,
                })
                .collect(),
        ));
        let (glyphs, _) = svc
            .resolved_glyphs_for_cluster("abc", &family, 400, false, 14.0)
            .unwrap();
        assert_eq!(
            glyphs.iter().map(|glyph| glyph.x).collect::<Vec<_>>(),
            vec![0.0, 0.0, 7.0]
        );
        assert_eq!(
            glyphs.iter().filter(|glyph| glyph.x_advance == 0.0).count(),
            1
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_real_fontconfig_and_freetype_probe_cached_across_repeat_font_info_open() {
    use crate::font::resolver::FontEntityQuery;
    use crate::font_backend::FontFamilyName;
    use neovm_core::emacs_core::eval::FontSpecSelection;

    let mut svc = FontMetricsService::new();
    // Query a family alias that hits Fontconfig + FreeType metrics probing.
    let query = FontEntityQuery::new(Some(
        FontFamilyName::new("monospace").expect("monospace family"),
    ))
    .with_selection(FontSpecSelection::OpenBySpec);

    // Warm once to make sure the host has a usable monospace font.
    let Some(first_entity) = svc.resolve_font_entity(&query) else {
        return;
    };
    let Some(first_opened) = svc.open_font_entity(&query, 16) else {
        return;
    };

    // Reset counters after clearing so we measure a clean cold -> warm ->
    // invalidated cycle on the real Linux Fontconfig + FreeType stack.
    svc.clear_caches();
    crate::font::fontconfig::reset_fc_match_queries();
    crate::font::probe::reset_font_px_metric_probes();

    for _ in 0..50 {
        let entity = svc.resolve_font_entity(&query).expect("cached entity");
        let opened = svc.open_font_entity(&query, 16).expect("cached open");
        assert_eq!(entity.matched.identity, first_entity.matched.identity);
        assert_eq!(opened.metrics, first_opened.metrics);
    }
    let matches_after_50 = crate::font::fontconfig::fc_match_queries();
    let probes_after_50 = crate::font::probe::font_px_metric_probes();
    assert!(
        matches_after_50 <= 1,
        "50 repeat font-info resolves entered FcFontMatch {matches_after_50} times (expected <= 1)"
    );
    assert_eq!(
        probes_after_50, 1,
        "50 repeat font-info opens probed FreeType {probes_after_50} times (expected 1)"
    );

    // Clearing caches (the clear-font-cache / catalog-edge seam) MUST
    // invalidate so FreeType is re-probed once on the next call.
    svc.clear_caches();
    let reopened = svc.open_font_entity(&query, 16).expect("reopened");
    assert_eq!(reopened.metrics, first_opened.metrics);
    assert_eq!(
        crate::font::probe::font_px_metric_probes(),
        probes_after_50 + 1,
        "clear_caches must invalidate opened_entity_cache and re-probe FreeType"
    );

    // Native-handle path (`open_platform_entity_metrics`) must also hit the
    // bounded identity cache across repeat calls and invalidate on clear_caches.
    svc.clear_caches();
    crate::font::probe::reset_font_px_metric_probes();
    let first_handle_metrics = svc
        .open_platform_entity_metrics(&first_entity.matched, 17, Some(400))
        .expect("handle metrics");
    for _ in 0..50 {
        assert_eq!(
            svc.open_platform_entity_metrics(&first_entity.matched, 17, Some(400)),
            Some(first_handle_metrics)
        );
    }
    assert_eq!(
        crate::font::probe::font_px_metric_probes(),
        1,
        "50 repeat handle opens must probe FreeType once"
    );
    svc.clear_caches();
    assert_eq!(
        svc.open_platform_entity_metrics(&first_entity.matched, 17, Some(400)),
        Some(first_handle_metrics)
    );
    assert_eq!(
        crate::font::probe::font_px_metric_probes(),
        2,
        "clear_caches must invalidate opened_identity_cache and re-probe FreeType"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn face_primary_consults_alternative_families_and_records_opened_family() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str(
        r#"(internal-set-alternative-font-family-alist
            '(("Monospace Serif" "Courier 10 Pitch" "DejaVu Sans Mono")))"#,
    )
    .expect("alternative font family alist");
    let hack = test_font_path(neomacs_test_fonts::hack_regular_3_003().to_path_buf());
    let dejavu = test_font_path(
        neomacs_test_fonts::dejavu_2_37()
            .mono_regular()
            .to_path_buf(),
    );

    struct AlternativeFaceBackend {
        hack: String,
        dejavu: String,
    }

    impl crate::font_backend::FontBackend for AlternativeFaceBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }

        fn list_families(&self) -> Vec<crate::font_backend::FontFamilyName> {
            vec![
                crate::font_backend::FontFamilyName::new("Hack").unwrap(),
                crate::font_backend::FontFamilyName::new("DejaVu Sans Mono").unwrap(),
            ]
        }

        fn resolve_family(&self, family: &str) -> String {
            if family.eq_ignore_ascii_case("Monospace") {
                "Hack".to_owned()
            } else {
                family.to_owned()
            }
        }

        fn family_prefers_monospace(&self, family: &str) -> bool {
            family.eq_ignore_ascii_case("Monospace")
                || family.eq_ignore_ascii_case("Hack")
                || family.eq_ignore_ascii_case("DejaVu Sans Mono")
        }

        fn list_candidates(
            &self,
            query: &crate::font_backend::FontCandidateQuery,
        ) -> Vec<crate::font_backend::FontCandidate> {
            let hack_candidate = crate::font_backend::FontCandidate {
                matched: platform_file_candidate(
                    ResolvedFontIdentity::from_file(&self.hack, 0, None),
                    crate::font_backend::PlatformFontMetadata {
                        foundry: Some("SRC".to_owned()),
                        family: "Hack".to_owned(),
                        weight: Some(400),
                        slant: FontSlant::Normal,
                        width: Some(FontWidth::Normal),
                        spacing: Some(100),
                        design_metrics: None,
                        size: crate::font_backend::PlatformFontSize::Scalable,
                    },
                ),
            };
            let dejavu_candidate = crate::font_backend::FontCandidate {
                matched: platform_file_candidate(
                    ResolvedFontIdentity::from_file(&self.dejavu, 0, None),
                    crate::font_backend::PlatformFontMetadata {
                        foundry: Some("PfEd".to_owned()),
                        family: "DejaVu Sans Mono".to_owned(),
                        weight: Some(400),
                        slant: FontSlant::Normal,
                        width: Some(FontWidth::Normal),
                        spacing: Some(100),
                        design_metrics: None,
                        size: crate::font_backend::PlatformFontSize::Scalable,
                    },
                ),
            };
            match query.scope.queried_family() {
                Some(family) if family.eq_ignore_ascii_case("Hack") => vec![hack_candidate],
                Some(family) if family.eq_ignore_ascii_case("DejaVu Sans Mono") => {
                    vec![dejavu_candidate]
                }
                Some(_) => Vec::new(),
                None => vec![dejavu_candidate, hack_candidate],
            }
        }

        fn advance_catalog_generation(&mut self) {}

        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(AlternativeFaceBackend {
            hack: hack.clone(),
            dejavu: dejavu.clone(),
        }));
    svc.font_system.db_mut().load_font_file(&hack).unwrap();
    svc.font_system.db_mut().load_font_file(&dejavu).unwrap();

    // `fixed-pitch-serif` requests "Monospace Serif" while inheriting `:foundry "SRC"`
    // from `default`; GNU `font_find_for_lface` walks `face-font-family-alternatives`
    // (relaxing foundry per family) and records the opened font's real family
    // ("DejaVu Sans Mono").
    let serif_mono = svc
        .select_font_for_realized_face_char(
            'M',
            RealizedFaceFontSelection::new("Monospace Serif", 400, false, 14.0)
                .with_foundry(Some("SRC")),
        )
        .expect("fixed-pitch-serif must resolve through alternative families");
    assert_eq!(serif_mono.resolved.family, "DejaVu Sans Mono");
    assert_eq!(
        serif_mono.resolved.identity.file_path.as_deref(),
        Some(dejavu.as_str())
    );

    // A missing family with no alternative falls back to the unconstrained
    // catalog, preferring the face's inherited `:foundry "SRC"` ("Hack") over
    // earlier candidates ("DejaVu Sans Mono"), without stamping the unresolved
    // family name onto the opened font instance.
    let missing = svc
        .select_font_for_realized_face_char(
            'M',
            RealizedFaceFontSelection::new("NoSuchFamilyFor672", 400, false, 14.0)
                .with_foundry(Some("SRC")),
        )
        .expect("missing family must resolve via native fallback");
    assert_eq!(missing.resolved.family, "Hack");
    assert_eq!(
        missing.resolved.identity.file_path.as_deref(),
        Some(hack.as_str())
    );

    // Layout face realization (`realize_face_font`) and `char_width_for_realized_face`
    // must carry the face's inherited `:foundry "SRC"` and open the exact same
    // font ("Hack") that `(face-font)` reports, never drifting to "DejaVu Sans Mono".
    let mut protocol_face = neomacs_display_protocol::face::Face::default();
    protocol_face.font_family = std::sync::Arc::from("NoSuchFamilyFor672");
    protocol_face.font_foundry = Some(std::sync::Arc::from("SRC"));
    protocol_face.font_size = 14.0;
    let realized = realize_face_font(&mut protocol_face, &mut svc)
        .expect("realize_face_font must resolve missing family via inherited foundry");
    assert_eq!(realized.family, "Hack");
    assert_eq!(realized.identity.file_path.as_deref(), Some(hack.as_str()));
    drop(eval);
}

#[cfg(target_os = "linux")]
#[test]
fn fontdb_fallback_records_opened_font_family_without_poisoning_instance_cache() {
    let hack = test_font_path(neomacs_test_fonts::hack_regular_3_003().to_path_buf());

    struct EmptyCandidateBackend;

    impl crate::font_backend::FontBackend for EmptyCandidateBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }

        fn list_families(&self) -> Vec<crate::font_backend::FontFamilyName> {
            Vec::new()
        }

        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }

        fn family_prefers_monospace(&self, _family: &str) -> bool {
            false
        }

        fn list_candidates(
            &self,
            _query: &crate::font_backend::FontCandidateQuery,
        ) -> Vec<crate::font_backend::FontCandidate> {
            Vec::new()
        }

        fn advance_catalog_generation(&mut self) {}

        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(EmptyCandidateBackend));
    svc.font_system.db_mut().load_font_file(&hack).unwrap();

    // When platform matching returns None and fontdb opens a fallback face,
    // `materialize_platform_selection` must record that opened font's real
    // family (never "Monospace Serif"), and must not poison `font_instances`
    // for later faces opening the same file.
    let first = svc
        .select_font_for_char('M', "Monospace Serif", 400, false, 14.0)
        .expect("fontdb fallback must open a loaded face");
    assert!(!first.resolved.family.is_empty());
    assert_ne!(first.resolved.family, "Monospace Serif");

    let second = svc
        .select_font_for_char('M', "NoSuchFamilyFor672", 400, false, 14.0)
        .expect("second missing family must reuse opened face cleanly");
    assert_eq!(second.resolved.family, first.resolved.family);
    assert_ne!(second.resolved.family, "NoSuchFamilyFor672");
    assert_ne!(second.resolved.family, "Monospace Serif");
}

#[test]
fn non_ascii_fontdb_fallback_records_opened_font_family_not_requested() {
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(NoCandidateFontBackend));
    let selection = RealizedFaceFontSelection::new("NoSuchFamilyFor672", 400, false, 13.0);
    let materialized = svc
        .materialized_font_for_realized_face_char('क', selection)
        .expect("materialized non-ASCII fontdb fallback");
    assert!(!materialized.font.family.is_empty());
    assert_ne!(
        materialized.font.family, "NoSuchFamilyFor672",
        "materialize_requested_char_font must record the opened fontdb face's real family, not the unresolved requested family"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn face_resolver_preserves_italic_and_oblique_through_display_row_and_realize_face_font() {
    use neomacs_display_protocol::FaceId;

    let hack_regular = test_font_path(neomacs_test_fonts::hack_regular_3_003().to_path_buf());
    let hack_italic = test_font_path(neomacs_test_fonts::hack_italic_3_003().to_path_buf());

    struct HackRegularItalicBackend {
        regular: String,
        italic: String,
    }

    impl crate::font_backend::FontBackend for HackRegularItalicBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }

        fn list_families(&self) -> Vec<crate::font_backend::FontFamilyName> {
            vec![crate::font_backend::FontFamilyName::new("Hack").unwrap()]
        }

        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }

        fn family_prefers_monospace(&self, _family: &str) -> bool {
            true
        }

        fn list_candidates(
            &self,
            _query: &crate::font_backend::FontCandidateQuery,
        ) -> Vec<crate::font_backend::FontCandidate> {
            let make = |path: &str, slant: FontSlant| crate::font_backend::FontCandidate {
                matched: platform_file_candidate(
                    ResolvedFontIdentity::from_file(path, 0, None),
                    crate::font_backend::PlatformFontMetadata {
                        foundry: Some("SRC".to_owned()),
                        family: "Hack".to_owned(),
                        weight: Some(400),
                        slant,
                        width: Some(FontWidth::Normal),
                        spacing: Some(100),
                        design_metrics: None,
                        size: crate::font_backend::PlatformFontSize::Scalable,
                    },
                ),
            };
            vec![
                make(&self.regular, FontSlant::Normal),
                make(&self.italic, FontSlant::Italic),
            ]
        }

        fn advance_catalog_generation(&mut self) {}

        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(HackRegularItalicBackend {
            regular: hack_regular.clone(),
            italic: hack_italic.clone(),
        }));
    svc.font_system
        .db_mut()
        .load_font_file(&hack_regular)
        .unwrap();
    svc.font_system
        .db_mut()
        .load_font_file(&hack_italic)
        .unwrap();

    let mut table = neovm_core::face::FaceTable::new();
    let mut default_face = neovm_core::face::Face::new("default");
    default_face.family = Some(neovm_core::emacs_core::Value::string("Hack"));
    default_face.foundry = Some(neovm_core::emacs_core::Value::string("SRC"));
    table.define("default", default_face);

    let mut italic_face = neovm_core::face::Face::new("italic");
    italic_face.slant = Some(FontSlant::Italic);
    table.define("italic", italic_face);

    let resolver = crate::neovm_bridge::FaceResolver::new(
        &table,
        0x00ff_ffff,
        0x0000_0000,
        14.0,
        Some("x".to_string()),
    );

    // (a) Buffer-text named italic face via `apply_specified_face_over`.
    let buffer_italic = resolver
        .resolve_face_value_over(
            resolver.default_face(),
            &neovm_core::emacs_core::Value::symbol("italic"),
        )
        .expect("italic symbol must resolve over default");
    let buffer_row = crate::display_row::face_state::DisplayRowFace::from_resolved(
        FaceId::new(1),
        &buffer_italic,
    );
    assert!(buffer_row.is_italic());
    assert_eq!(buffer_row.font_slant, FontSlant::Italic);
    assert!(buffer_row.font_selection().italic);
    assert_eq!(buffer_row.font_selection().slant, FontSlant::Italic);
    let mut buffer_protocol = buffer_row.render_face();
    assert!(protocol_face_font_selection(&svc, buffer_protocol.id, &buffer_protocol).italic);
    assert_eq!(
        protocol_face_font_selection(&svc, buffer_protocol.id, &buffer_protocol).slant,
        FontSlant::Italic
    );
    let realized_buffer = realize_face_font(&mut buffer_protocol, &mut svc)
        .expect("realize_face_font must open italic Hack");
    assert_eq!(
        realized_buffer.identity.file_path.as_deref(),
        Some(hack_italic.as_str()),
        "buffer italic face must open Hack-Italic, not Hack-Regular"
    );

    // (b) Overlay oblique plist via `apply_specified_face_over`.
    let oblique_plist = neovm_core::emacs_core::Value::list(vec![
        neovm_core::emacs_core::Value::keyword(":slant"),
        neovm_core::emacs_core::Value::symbol("oblique"),
    ]);
    let overlay_oblique = resolver
        .resolve_face_value_over(resolver.default_face(), &oblique_plist)
        .expect("(:slant oblique) plist must resolve over default");
    let overlay_row = crate::display_row::face_state::DisplayRowFace::from_resolved(
        FaceId::new(2),
        &overlay_oblique,
    );
    assert!(overlay_row.is_italic());
    assert_eq!(overlay_row.font_slant, FontSlant::Oblique);
    assert!(overlay_row.font_selection().italic);
    assert_eq!(overlay_row.font_selection().slant, FontSlant::Oblique);
    let mut overlay_protocol = overlay_row.render_face();
    assert_eq!(
        protocol_face_font_selection(&svc, overlay_protocol.id, &overlay_protocol).slant,
        FontSlant::Oblique
    );
    let realized_overlay = realize_face_font(&mut overlay_protocol, &mut svc)
        .expect("realize_face_font must open slanted Hack for oblique overlay");
    assert_eq!(
        realized_overlay.identity.file_path.as_deref(),
        Some(hack_italic.as_str()),
        "oblique overlay face must open Hack-Italic, not Hack-Regular"
    );

    // (b2) Remapped face via `face-remapping-alist` (`default` -> `italic`).
    let remap_buf_id = eval
        .buffer_manager_mut()
        .create_buffer("*italic-remap-672*");
    let remap_buf = eval
        .buffer_manager_mut()
        .get_mut(remap_buf_id)
        .expect("created remap buffer");
    remap_buf.set_buffer_local(
        "face-remapping-alist",
        neovm_core::emacs_core::Value::list(vec![neovm_core::emacs_core::Value::list(vec![
            neovm_core::emacs_core::Value::symbol("default"),
            neovm_core::emacs_core::Value::symbol("italic"),
            neovm_core::emacs_core::Value::symbol("default"),
        ])]),
    );
    let remapping = crate::neovm_bridge::BufferFaceRemapping::capture(remap_buf);
    let remapped = resolver.resolve_remapped_default_face(remapping);
    let remapped_row =
        crate::display_row::face_state::DisplayRowFace::from_resolved(FaceId::new(3), &remapped);
    assert!(remapped_row.is_italic());
    assert_eq!(remapped_row.font_slant, FontSlant::Italic);
    let mut remapped_protocol = remapped_row.render_face();
    let realized_remapped = realize_face_font(&mut remapped_protocol, &mut svc)
        .expect("realize_face_font must open italic Hack for remapped face");
    assert_eq!(
        realized_remapped.identity.file_path.as_deref(),
        Some(hack_italic.as_str()),
        "remapped italic face must open Hack-Italic, not Hack-Regular"
    );

    // (c) Italic `default` face via `FaceResolver::new_with_font_sizing`.
    let mut italic_default_table = neovm_core::face::FaceTable::new();
    let mut italic_default = neovm_core::face::Face::new("default");
    italic_default.family = Some(neovm_core::emacs_core::Value::string("Hack"));
    italic_default.slant = Some(FontSlant::Italic);
    italic_default_table.define("default", italic_default);
    let italic_default_resolver = crate::neovm_bridge::FaceResolver::new(
        &italic_default_table,
        0x00ff_ffff,
        0x0000_0000,
        14.0,
        Some("x".to_string()),
    );
    let default_row = crate::display_row::face_state::DisplayRowFace::from_resolved(
        FaceId::new(0),
        italic_default_resolver.default_face(),
    );
    assert!(default_row.is_italic());
    assert_eq!(default_row.font_slant, FontSlant::Italic);
    assert!(default_row.font_selection().italic);
    assert_eq!(default_row.font_selection().slant, FontSlant::Italic);
    let mut default_protocol = default_row.render_face();
    let realized_default = realize_face_font(&mut default_protocol, &mut svc)
        .expect("realize_face_font must open italic Hack for italic default face");
    assert_eq!(
        realized_default.identity.file_path.as_deref(),
        Some(hack_italic.as_str()),
        "italic default face must open Hack-Italic, not Hack-Regular"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn face_resolver_inherits_default_foundry_through_display_row_and_realize_face_font() {
    use neomacs_display_protocol::FaceId;

    let hack = test_font_path(neomacs_test_fonts::hack_regular_3_003().to_path_buf());
    let dejavu = test_font_path(
        neomacs_test_fonts::dejavu_2_37()
            .mono_regular()
            .to_path_buf(),
    );

    struct TwoFontFoundryBackend {
        hack: String,
        dejavu: String,
    }

    impl crate::font_backend::FontBackend for TwoFontFoundryBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }

        fn list_families(&self) -> Vec<crate::font_backend::FontFamilyName> {
            vec![
                crate::font_backend::FontFamilyName::new("DejaVu Sans Mono").unwrap(),
                crate::font_backend::FontFamilyName::new("Hack").unwrap(),
            ]
        }

        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }

        fn family_prefers_monospace(&self, _family: &str) -> bool {
            true
        }

        fn list_candidates(
            &self,
            query: &crate::font_backend::FontCandidateQuery,
        ) -> Vec<crate::font_backend::FontCandidate> {
            let make =
                |family: &str, foundry: &str, path: &str| crate::font_backend::FontCandidate {
                    matched: platform_file_candidate(
                        ResolvedFontIdentity::from_file(path, 0, None),
                        crate::font_backend::PlatformFontMetadata {
                            foundry: Some(foundry.to_owned()),
                            family: family.to_owned(),
                            weight: Some(400),
                            slant: FontSlant::Normal,
                            width: Some(FontWidth::Normal),
                            spacing: Some(100),
                            design_metrics: None,
                            size: crate::font_backend::PlatformFontSize::Scalable,
                        },
                    ),
                };
            let dejavu_candidate = make("DejaVu Sans Mono", "PfEd", &self.dejavu);
            let hack_candidate = make("Hack", "SRC", &self.hack);
            match query.scope.queried_family() {
                Some(family) if family.eq_ignore_ascii_case("Hack") => vec![hack_candidate],
                Some(family) if family.eq_ignore_ascii_case("DejaVu Sans Mono") => {
                    vec![dejavu_candidate]
                }
                Some(_) => Vec::new(),
                // DejaVu Sans Mono (PfEd) comes BEFORE Hack (SRC) so only
                // inheriting `:foundry "SRC"` from `default` picks Hack.
                None => vec![dejavu_candidate, hack_candidate],
            }
        }

        fn advance_catalog_generation(&mut self) {}

        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(TwoFontFoundryBackend {
            hack: hack.clone(),
            dejavu: dejavu.clone(),
        }));
    svc.font_system.db_mut().load_font_file(&hack).unwrap();
    svc.font_system.db_mut().load_font_file(&dejavu).unwrap();

    let mut table = neovm_core::face::FaceTable::new();
    let mut default_face = neovm_core::face::Face::new("default");
    default_face.family = Some(neovm_core::emacs_core::Value::string("Hack"));
    default_face.foundry = Some(neovm_core::emacs_core::Value::string("SRC"));
    table.define("default", default_face);

    let mut missing_face = neovm_core::face::Face::new("neo-672-missing-face");
    missing_face.family = Some(neovm_core::emacs_core::Value::string("NoSuchFamilyFor672"));
    table.define("neo-672-missing-face", missing_face);

    let resolver = crate::neovm_bridge::FaceResolver::new(
        &table,
        0x00ff_ffff,
        0x0000_0000,
        14.0,
        Some("x".to_string()),
    );
    assert_eq!(
        resolver.default_face().font_foundry.as_deref(),
        Some("SRC"),
        "FaceResolver::new_with_font_sizing must preserve default face :foundry"
    );

    // Path 1: buffer text-property resolution (`apply_specified_face_over`).
    let resolved_overlay = resolver
        .resolve_face_value_over(
            resolver.default_face(),
            &neovm_core::emacs_core::Value::symbol("neo-672-missing-face"),
        )
        .expect("neo-672-missing-face must resolve over default");
    assert_eq!(resolved_overlay.font_foundry.as_deref(), Some("SRC"));

    let row_face = crate::display_row::face_state::DisplayRowFace::from_resolved(
        FaceId::new(1),
        &resolved_overlay,
    );
    assert_eq!(row_face.font_foundry.as_deref(), Some("SRC"));
    assert_eq!(row_face.font_selection().foundry, Some("SRC"));

    let mut protocol_face = row_face.render_face();
    assert_eq!(protocol_face.font_foundry.as_deref(), Some("SRC"));
    let realized = realize_face_font(&mut protocol_face, &mut svc)
        .expect("realize_face_font must open Hack via inherited SRC foundry");
    assert_eq!(
        realized.family, "Hack",
        "on-screen layout must open Hack, not DejaVu Sans Mono"
    );
    assert_eq!(realized.identity.file_path.as_deref(), Some(hack.as_str()));

    // Path 2: explicit `:foundry "SRC"` in an anonymous plist over a foundry-less default.
    let mut plain_table = neovm_core::face::FaceTable::new();
    let mut plain_default = neovm_core::face::Face::new("default");
    plain_default.family = Some(neovm_core::emacs_core::Value::string("DejaVu Sans Mono"));
    plain_table.define("default", plain_default);
    let plain_resolver = crate::neovm_bridge::FaceResolver::new(
        &plain_table,
        0x00ff_ffff,
        0x0000_0000,
        14.0,
        Some("x".to_string()),
    );
    let explicit_foundry_plist = neovm_core::emacs_core::Value::list(vec![
        neovm_core::emacs_core::Value::keyword(":family"),
        neovm_core::emacs_core::Value::string("NoSuchFamilyFor672"),
        neovm_core::emacs_core::Value::keyword(":foundry"),
        neovm_core::emacs_core::Value::string("SRC"),
    ]);
    let resolved_explicit = plain_resolver
        .resolve_face_value_over(plain_resolver.default_face(), &explicit_foundry_plist)
        .expect("explicit :foundry plist must resolve");
    assert_eq!(
        resolved_explicit.font_foundry.as_deref(),
        Some("SRC"),
        "apply_specified_face_over must copy explicit :foundry"
    );

    // Path 3: `vertical_metrics_for_realized_face_char` ASCII fast path must include
    // `.with_face_style(...)` so a cached `foundry: None` entry (DejaVu Sans Mono)
    // does not shadow `foundry: Some("SRC")` (Hack).
    let no_foundry_sel = RealizedFaceFontSelection::new("NoSuchFamilyFor672", 400, false, 14.0);
    let no_foundry_metrics = svc
        .vertical_metrics_for_realized_face_char('M', no_foundry_sel)
        .expect("unconstrained fallback vertical metrics");
    let hack_metrics = svc
        .vertical_metrics_for_realized_face_char(
            'M',
            RealizedFaceFontSelection::new("Hack", 400, false, 14.0).with_foundry(Some("SRC")),
        )
        .expect("Hack vertical metrics");
    let src_missing_metrics = svc
        .vertical_metrics_for_realized_face_char('M', row_face.font_selection())
        .expect("inherited-foundry fallback vertical metrics");
    assert_eq!(
        (
            src_missing_metrics.ascent,
            src_missing_metrics.descent,
            src_missing_metrics.line_height,
        ),
        (
            hack_metrics.ascent,
            hack_metrics.descent,
            hack_metrics.line_height,
        ),
        "vertical_metrics_for_realized_face_char must return Hack metrics, not cached foundry:None DejaVu metrics ({no_foundry_metrics:?})"
    );
}

#[cfg(target_os = "linux")]
fn make_two_foundry_distinct_metrics_svc() -> FontMetricsService {
    let ubuntu = test_font_path(
        neomacs_test_fonts::ubuntu_0_83()
            .mono_regular()
            .to_path_buf(),
    );
    let dejavu = test_font_path(
        neomacs_test_fonts::dejavu_2_37()
            .mono_regular()
            .to_path_buf(),
    );

    struct TwoFoundryDistinctMetricsBackend {
        ubuntu: String,
        dejavu: String,
    }

    impl crate::font_backend::FontBackend for TwoFoundryDistinctMetricsBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::Fontconfig
        }

        fn list_families(&self) -> Vec<crate::font_backend::FontFamilyName> {
            vec![
                crate::font_backend::FontFamilyName::new("Ubuntu Mono").unwrap(),
                crate::font_backend::FontFamilyName::new("DejaVu Sans Mono").unwrap(),
            ]
        }

        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }

        fn family_prefers_monospace(&self, _family: &str) -> bool {
            true
        }

        fn list_candidates(
            &self,
            query: &crate::font_backend::FontCandidateQuery,
        ) -> Vec<crate::font_backend::FontCandidate> {
            let make =
                |family: &str, foundry: &str, path: &str| crate::font_backend::FontCandidate {
                    matched: platform_file_candidate(
                        ResolvedFontIdentity::from_file(path, 0, None),
                        crate::font_backend::PlatformFontMetadata {
                            foundry: Some(foundry.to_owned()),
                            family: family.to_owned(),
                            weight: Some(400),
                            slant: FontSlant::Normal,
                            width: Some(FontWidth::Normal),
                            spacing: Some(100),
                            design_metrics: None,
                            size: crate::font_backend::PlatformFontSize::Scalable,
                        },
                    ),
                };
            let ubuntu_candidate = make("Ubuntu Mono", "DAMA", &self.ubuntu);
            let dejavu_candidate = make("DejaVu Sans Mono", "PfEd", &self.dejavu);
            match query.scope.queried_family() {
                Some(family) if family.eq_ignore_ascii_case("Ubuntu Mono") => {
                    vec![ubuntu_candidate]
                }
                Some(family) if family.eq_ignore_ascii_case("DejaVu Sans Mono") => {
                    vec![dejavu_candidate]
                }
                Some(_) => Vec::new(),
                // Ubuntu Mono (DAMA, narrower/shorter) comes BEFORE DejaVu Sans Mono
                // (PfEd, wider/taller), so only preserving `:foundry "PfEd"` selects DejaVu.
                None => vec![ubuntu_candidate, dejavu_candidate],
            }
        }

        fn advance_catalog_generation(&mut self) {}

        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(TwoFoundryDistinctMetricsBackend {
            ubuntu: ubuntu.clone(),
            dejavu: dejavu.clone(),
        }));
    svc.font_system.db_mut().load_font_file(&ubuntu).unwrap();
    svc.font_system.db_mut().load_font_file(&dejavu).unwrap();
    svc
}

#[cfg(target_os = "linux")]
fn two_foundry_distinct_metrics_pair() -> (FontMetrics, FontMetrics) {
    let mut probe_svc = make_two_foundry_distinct_metrics_svc();
    let ubuntu_metrics = probe_svc.font_metrics_for_selection(
        RealizedFaceFontSelection::new("Ubuntu Mono", 400, false, 16.0).with_foundry(Some("DAMA")),
    );
    let dejavu_metrics = probe_svc.font_metrics_for_selection(
        RealizedFaceFontSelection::new("DejaVu Sans Mono", 400, false, 16.0)
            .with_foundry(Some("PfEd")),
    );
    assert_ne!(
        ubuntu_metrics.char_width, dejavu_metrics.char_width,
        "fixture requires distinct char_width between Ubuntu Mono and DejaVu Sans Mono"
    );
    assert_ne!(
        ubuntu_metrics.line_height, dejavu_metrics.line_height,
        "fixture requires distinct line_height between Ubuntu Mono and DejaVu Sans Mono"
    );
    (ubuntu_metrics, dejavu_metrics)
}

#[cfg(target_os = "linux")]
#[test]
fn engine_default_cell_geometry_preserves_face_foundry() {
    use neovm_core::emacs_core::Value;
    use neovm_core::window::DisplayFrameManagerExt;

    let (ubuntu_metrics, dejavu_metrics) = two_foundry_distinct_metrics_pair();
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buf_id = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buf_id)
        .unwrap()
        .insert("hello\n");
    let frame = eval
        .frame_manager_mut()
        .create_frame("task81-default-cell", 640, 240, buf_id);
    {
        let f = eval.frame_manager_mut().get_mut(frame).unwrap();
        f.window_system = Some(Value::symbol("neomacs"));
        f.font_pixel_size = 16.0;
    }
    eval.eval_str(
        r#"(progn
             (internal-set-lisp-face-attribute 'default :family "NoSuchFamilyFor81" (selected-frame))
             (internal-set-lisp-face-attribute 'default :foundry "PfEd" (selected-frame)))"#,
    )
    .expect("configure default face");
    let mut engine = crate::LayoutEngine::new_without_font_metrics();
    engine.install_font_metrics(make_two_foundry_distinct_metrics_svc());
    engine.layout_frame_rust(&mut eval, frame);
    let f = eval.frame_manager().get(frame).unwrap();
    assert_eq!(
        (f.char_width, f.char_height),
        (dejavu_metrics.char_width, dejavu_metrics.line_height),
        "engine.rs default frame cell geometry must honor default :foundry \"PfEd\" (DejaVu), not drop foundry to Ubuntu Mono ({ubuntu_metrics:?})"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn line_number_gutter_width_preserves_face_foundry() {
    use neovm_core::emacs_core::Value;
    use neovm_core::window::DisplayFrameManagerExt;

    let (ubuntu_metrics, dejavu_metrics) = two_foundry_distinct_metrics_pair();
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buf_id = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buf_id)
        .unwrap()
        .insert("line1\nline2\n");
    eval.buffer_manager_mut()
        .get_mut(buf_id)
        .unwrap()
        .goto_emacs_byte_pos(neovm_core::buffer::EmacsBytePos::new(0));
    let frame = eval
        .frame_manager_mut()
        .create_frame("task81-lnum", 640, 240, buf_id);
    let selected_window = eval.frame_manager().get(frame).unwrap().selected_window;
    {
        let f = eval.frame_manager_mut().get_mut(frame).unwrap();
        f.window_system = Some(Value::symbol("neomacs"));
        f.font_pixel_size = 16.0;
    }
    eval.eval_str(
        r#"(progn
             (set (make-local-variable 'display-line-numbers) t)
             (internal-set-lisp-face-attribute 'default :family "Ubuntu Mono" (selected-frame))
             (internal-set-lisp-face-attribute 'default :foundry "DAMA" (selected-frame))
             (internal-make-lisp-face 'line-number (selected-frame))
             (internal-set-lisp-face-attribute 'line-number :family "NoSuchFamilyFor81" (selected-frame))
             (internal-set-lisp-face-attribute 'line-number :foundry "PfEd" (selected-frame))
             (internal-make-lisp-face 'line-number-current-line (selected-frame))
             (internal-set-lisp-face-attribute 'line-number-current-line :family "NoSuchFamilyFor81" (selected-frame))
             (internal-set-lisp-face-attribute 'line-number-current-line :foundry "PfEd" (selected-frame)))"#,
    )
    .expect("configure line-number faces");
    let mut engine = crate::LayoutEngine::new_without_font_metrics();
    engine.install_font_metrics(make_two_foundry_distinct_metrics_svc());
    engine.layout_frame_rust(&mut eval, frame);
    let state = engine.last_frame_display_state.as_ref().unwrap();
    let wm = state
        .window_matrices
        .iter()
        .find(|wm| wm.window_id.get() == selected_window.0 as i64)
        .expect("window matrix");
    let row0 = wm
        .matrix
        .rows
        .iter()
        .find(|row| row.enabled && row.role == neomacs_display_protocol::GlyphRowRole::Text)
        .expect("first text row");
    // Sum pixel widths of all prefix glyphs before the first buffer-text glyph.
    let text_area = &row0.glyphs[neomacs_display_protocol::GlyphArea::Text as usize];
    let first_buffer_idx = text_area
        .iter()
        .position(|g| {
            matches!(
                g.provenance,
                neomacs_display_protocol::GlyphProvenance::Buffer { .. }
            )
        })
        .expect("buffer text glyph after line-number prefix");
    let gutter_px: f32 = text_area[..first_buffer_idx]
        .iter()
        .map(|g| g.pixel_width)
        .sum();
    // Minimum gutter for 2 lines is 4 cells ("  1 "). With Ubuntu Mono (8px) it is 32px;
    // with DejaVu Sans Mono (10px) via :foundry "PfEd" it is 40px.
    let expected_min_gutter = 4.0 * dejavu_metrics.char_width;
    let ubuntu_gutter = 4.0 * ubuntu_metrics.char_width;
    assert!(
        gutter_px >= expected_min_gutter,
        "line-number gutter must use DejaVu cell width (>= {expected_min_gutter}), got gutter_px={gutter_px} (Ubuntu gutter would be {ubuntu_gutter})"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn row_break_newline_font_metrics_preserves_face_foundry() {
    use neovm_core::emacs_core::Value;
    use neovm_core::window::DisplayFrameManagerExt;

    let (ubuntu_metrics, dejavu_metrics) = two_foundry_distinct_metrics_pair();
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buf_id = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buf_id)
        .unwrap()
        .insert("a\nb\n");
    eval.buffer_manager_mut()
        .get_mut(buf_id)
        .unwrap()
        .goto_emacs_byte_pos(neovm_core::buffer::EmacsBytePos::new(0));
    let frame = eval
        .frame_manager_mut()
        .create_frame("task81-rowbreak", 640, 240, buf_id);
    let selected_window = eval.frame_manager().get(frame).unwrap().selected_window;
    {
        let f = eval.frame_manager_mut().get_mut(frame).unwrap();
        f.window_system = Some(Value::symbol("neomacs"));
        f.font_pixel_size = 16.0;
    }
    eval.eval_str(
        r#"(progn
             (internal-set-lisp-face-attribute 'default :family "Ubuntu Mono" (selected-frame))
             (internal-set-lisp-face-attribute 'default :foundry "DAMA" (selected-frame))
             (put-text-property 1 2 'display "\n")
             (put-text-property 1 2 'face '(:family "NoSuchFamilyFor81" :foundry "PfEd")))"#,
    )
    .expect("configure intercepted display-property newline face");
    let mut engine = crate::LayoutEngine::new_without_font_metrics();
    engine.install_font_metrics(make_two_foundry_distinct_metrics_svc());
    engine.layout_frame_rust(&mut eval, frame);
    let state = engine.last_frame_display_state.as_ref().unwrap();
    let row0 = state
        .window_matrices
        .iter()
        .find(|wm| wm.window_id.get() == selected_window.0 as i64)
        .expect("window matrix")
        .matrix
        .rows
        .iter()
        .find(|row| row.enabled && row.role == neomacs_display_protocol::GlyphRowRole::Text)
        .expect("first text row");
    assert_eq!(
        row0.height_px, dejavu_metrics.line_height,
        "RowBreak newline_font_metrics must honor :foundry \"PfEd\" (DejaVu height {}), not drop foundry to Ubuntu Mono height {}",
        dejavu_metrics.line_height, ubuntu_metrics.line_height
    );
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn open_by_spec_and_open_platform_match_font_succeed_for_unclassified_directwrite_file_font() {
    use neomacs_display_protocol::font::{FontBackendKind, FontFileAsset, FontOutlineAsset};

    struct UnclassifiedDirectWriteBackend {
        family: String,
        file: String,
    }

    impl crate::font_backend::FontBackend for UnclassifiedDirectWriteBackend {
        fn kind(&self) -> FontBackendKind {
            FontBackendKind::DirectWrite
        }

        fn list_families(&self) -> Vec<crate::font_backend::FontFamilyName> {
            crate::font_backend::FontFamilyName::new(&self.family)
                .into_iter()
                .collect()
        }

        fn resolve_family(&self, family: &str) -> String {
            family.to_owned()
        }

        fn family_prefers_monospace(&self, _family: &str) -> bool {
            true
        }

        fn list_candidates(
            &self,
            query: &crate::font_backend::FontCandidateQuery,
        ) -> Vec<crate::font_backend::FontCandidate> {
            if let Some(requested) = query.scope.queried_family()
                && !requested.eq_ignore_ascii_case(&self.family)
            {
                return Vec::new();
            }
            let identity = ResolvedFontIdentity::from_platform_file_with_variations(
                FontBackendKind::DirectWrite,
                &self.file,
                0,
                Some("Consolas".to_owned()),
                Vec::new(),
            );
            let asset = FontFileAsset::new(&self.file, 0).expect("fixture file asset");
            vec![crate::font_backend::FontCandidate {
                matched: crate::font_backend::PlatformFontCandidate {
                    identity,
                    locator: crate::font_backend::PlatformFontCandidateLocator::File(asset),
                    metadata: crate::font_backend::PlatformFontMetadata {
                        foundry: None,
                        family: self.family.clone(),
                        weight: Some(400),
                        slant: FontSlant::Normal,
                        width: Some(FontWidth::Normal),
                        spacing: Some(100),
                        design_metrics: None,
                        size: crate::font_backend::PlatformFontSize::Unknown,
                    },
                },
            }]
        }

        fn design_metrics(
            &self,
            _matched: &crate::font_backend::PlatformFontMatch,
        ) -> Option<crate::font_backend::PlatformFontDesignMetrics> {
            Some(fifteen_pixel_native_metrics())
        }

        fn advance_catalog_generation(&mut self) {}

        fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
            crate::font::catalog::FontCatalogChange::Unchanged
        }
    }

    let file = test_font_path(neomacs_test_fonts::plemol_jp_console_nf_regular().to_path_buf());
    let mut svc = make_svc();
    svc.font_resolver
        .replace_backend(Box::new(UnclassifiedDirectWriteBackend {
            family: "Consolas".to_owned(),
            file: file.clone(),
        }));

    // Mirrors resolve_frame_font_query for `:font (font-spec :family "Consolas" :size 17)`.
    let query = crate::font::resolver::FontEntityQuery::new(
        crate::font_backend::FontFamilyName::new("Consolas"),
    )
    .with_selection(neovm_core::emacs_core::eval::FontSpecSelection::OpenBySpec)
    .with_weight(400)
    .with_slant(FontSlant::Normal)
    .with_width(FontWidth::Normal);

    let entity = svc
        .resolve_font_entity(&query)
        .expect("OpenBySpec must resolve file-backed DirectWrite family");
    assert_eq!(
        entity.matched.metadata.size,
        crate::font_backend::PlatformFontSize::Scalable
    );
    let opened = svc
        .open_platform_match_font(&entity.matched, 17)
        .expect("open_platform_match_font must open resolved DirectWrite entity at 17px");
    assert_eq!(opened.resolved.identity, entity.matched.identity);
    assert_eq!(opened.metrics.pixel_size, 17);

    // Direct open_platform_match_font call with an unclassified PlatformFontMatch must also succeed.
    let mut raw_match = entity.matched.clone();
    raw_match.metadata.size = crate::font_backend::PlatformFontSize::Unknown;
    assert!(matches!(raw_match.asset, FontOutlineAsset::File(_)));
    let opened_raw = svc
        .open_platform_match_font(&raw_match, 17)
        .expect("open_platform_match_font must classify Unknown file match before materializing");
    assert_eq!(opened_raw.resolved.identity, entity.matched.identity);
}

/// GH #840 R3: repeated `open_face_font` queries (e.g. `(window-body-width nil 'remap)`)
/// must hit `FontMetricsService`'s cache instead of re-running platform font
/// matching + materialization on every call, while still invalidating on
/// `clear_caches` and discriminating style/size changes.
#[test]
fn open_face_font_caches_steady_state_queries_and_invalidates_on_clear() {
    let mut svc = make_svc();
    let first = svc
        .open_face_font(
            "Monospace",
            None,
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            16,
        )
        .expect("open Monospace 16px");
    for _ in 0..49 {
        let again = svc
            .open_face_font(
                "Monospace",
                None,
                400,
                FontSlant::Normal,
                FontWidth::Normal,
                16,
            )
            .expect("cached Monospace 16px");
        assert_eq!(again.resolved.identity, first.resolved.identity);
        assert_eq!(again.metrics.pixel_size, first.metrics.pixel_size);
    }
    assert_eq!(
        svc.open_face_font_misses(),
        1,
        "50 identical open_face_font queries must resolve/open once, got {} misses",
        svc.open_face_font_misses()
    );

    // Cache invalidation via clear_caches must re-resolve.
    svc.clear_caches();
    let after_clear = svc
        .open_face_font(
            "Monospace",
            None,
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            16,
        )
        .expect("reopen after clear_caches");
    assert_eq!(after_clear.resolved.identity, first.resolved.identity);
    assert_eq!(svc.open_face_font_misses(), 2);

    // Distinct pixel size and weight must not alias the cached entry.
    let size17 = svc
        .open_face_font(
            "Monospace",
            None,
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            17,
        )
        .expect("open Monospace 17px");
    assert_eq!(size17.metrics.pixel_size, 17);
    assert_eq!(svc.open_face_font_misses(), 3);

    let _bold = svc
        .open_face_font(
            "Monospace",
            None,
            700,
            FontSlant::Normal,
            FontWidth::Normal,
            16,
        )
        .expect("open Monospace bold 16px");
    assert_eq!(svc.open_face_font_misses(), 4);

    // Slant, width, foundry, and family changes must each change the realized face key and miss.
    let _italic = svc.open_face_font(
        "Monospace",
        None,
        400,
        FontSlant::Italic,
        FontWidth::Normal,
        16,
    );
    assert_eq!(svc.open_face_font_misses(), 5);

    let _condensed = svc.open_face_font(
        "Monospace",
        None,
        400,
        FontSlant::Normal,
        FontWidth::Condensed,
        16,
    );
    assert_eq!(svc.open_face_font_misses(), 6);

    let _foundry = svc.open_face_font(
        "Monospace",
        Some("unknown-foundry"),
        400,
        FontSlant::Normal,
        FontWidth::Normal,
        16,
    );
    assert_eq!(svc.open_face_font_misses(), 7);

    let _sans = svc.open_face_font("Sans", None, 400, FontSlant::Normal, FontWidth::Normal, 16);
    assert_eq!(svc.open_face_font_misses(), 8);

    // Repeating an already-cached distinct attribute tuple must hit without adding a miss.
    let _italic_again = svc.open_face_font(
        "Monospace",
        None,
        400,
        FontSlant::Italic,
        FontWidth::Normal,
        16,
    );
    assert_eq!(svc.open_face_font_misses(), 8);
}

/// GH #840 Wave 2 (W2-1): `clear_face_cache` mirrors GNU `clear_face_cache`
/// (`src/xfaces.c:337-342, 754-792`): ordinary calls retain opened fonts until
/// the 100th call (or `thoroughly == true`) when > 10 fonts are cached, never
/// unload when <= 10 fonts are cached, and never drop process-global fallback
/// orders.
#[test]
fn clear_face_cache_retains_opened_fonts_and_global_fallback_orders_like_gnu() {
    let mut svc = make_svc();
    // Prime > 10 distinct opened fonts (pixel sizes 12..=22 -> 11 entries).
    for px in 12..=22u32 {
        svc.open_face_font(
            "Monospace",
            None,
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            px,
        )
        .expect("open Monospace font");
    }
    assert_eq!(svc.open_face_font_misses(), 11);

    // Seed a process-global fallback order entry so we can verify
    // `clear_face_cache` does not drop global fallback orders.
    let fallback_key = crate::font::fallback_order::FallbackOrderKey {
        fontset: crate::font::fallback_order::FaceFontsetId {
            frame: 99_840,
            face: 0,
            face_epoch: 1,
        },
        fontset_name: None,
        default_fallback: false,
        family: "Monospace".to_owned(),
        weight: 400,
        slant: 0,
        width: 5,
        size: None,
        fontset_generation: 0,
    };
    let dummy_entry = neovm_core::emacs_core::fontset::FontSpecEntry::ExplicitNone;
    let _ = crate::font::fallback_order::promote_fallback(&fallback_key, &dummy_entry);
    assert!(
        crate::font::fallback_order::fallback_order_groups_for_frame(99_840) >= 1,
        "precondition: fallback order group must be present"
    );

    // Calls 1..=99 without `thoroughly` must retain all 11 opened fonts.
    for call in 1..=99 {
        assert!(
            !svc.clear_face_cache(false),
            "non-thorough clear_face_cache call {call} must retain opened fonts"
        );
    }
    for px in 12..=22u32 {
        svc.open_face_font(
            "Monospace",
            None,
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            px,
        )
        .expect("retained Monospace font");
    }
    assert_eq!(
        svc.open_face_font_misses(),
        11,
        "99 non-thorough clear_face_cache calls must not force re-opening cached fonts"
    );

    // Call 100 with 11 (> 10) cached fonts purges local font caches, but keeps
    // process-global fallback orders intact.
    assert!(
        svc.clear_face_cache(false),
        "100th non-thorough clear_face_cache call with > 10 fonts must purge local caches"
    );
    assert!(
        crate::font::fallback_order::fallback_order_groups_for_frame(99_840) >= 1,
        "clear_face_cache must not drop process-global fallback orders"
    );
    // Re-opening 11 fonts after purge misses 11 times.
    for px in 12..=22u32 {
        svc.open_face_font(
            "Monospace",
            None,
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            px,
        )
        .expect("reopen Monospace font after 100th call");
    }
    assert_eq!(svc.open_face_font_misses(), 22);

    // `thoroughly == true` with 11 (> 10) cached fonts purges local caches
    // immediately and still keeps global fallback orders intact.
    assert!(
        svc.clear_face_cache(true),
        "thorough clear_face_cache with > 10 fonts must purge local caches"
    );
    assert!(
        crate::font::fallback_order::fallback_order_groups_for_frame(99_840) >= 1,
        "thorough clear_face_cache must not drop process-global fallback orders"
    );

    // With <= 10 cached fonts (5 fonts), neither `thoroughly == true` nor 100
    // non-thorough calls purge opened fonts (matching GNU `n_fonts > 10`).
    for px in 12..=16u32 {
        svc.open_face_font(
            "Monospace",
            None,
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            px,
        )
        .expect("open 5 Monospace fonts");
    }
    assert_eq!(svc.open_face_font_misses(), 27);
    assert!(
        !svc.clear_face_cache(true),
        "thorough clear_face_cache with <= 10 fonts must retain opened fonts"
    );
    for _ in 0..100 {
        assert!(
            !svc.clear_face_cache(false),
            "clear_face_cache with <= 10 fonts must retain opened fonts"
        );
    }
    for px in 12..=16u32 {
        svc.open_face_font(
            "Monospace",
            None,
            400,
            FontSlant::Normal,
            FontWidth::Normal,
            px,
        )
        .expect("retained 5 Monospace fonts");
    }
    assert_eq!(
        svc.open_face_font_misses(),
        27,
        "<= 10 cached fonts must stay retained across clear_face_cache calls"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn materialize_char_font_fast_path_reuses_interned_handle_and_matches_full_path() {
    use neovm_core::face::{FontSlant, FontWidth};

    // Build two isolated services over the same deterministic native catalog:
    // `fast_svc` exercises the interned_char_font_cache fast path across many
    // distinct non-ASCII characters; `fresh_svc` clears caches before each char
    // so we prove exact field-for-field parity with the full uncached path.
    let catalog = test_catalog::standard_catalog().to_native_fontconfig();
    let mut fast_svc = catalog.metrics_service();
    let mut full_svc = catalog.metrics_service();

    let selection = RealizedFaceFontSelection::new("Monospace", 400, false, 14.0)
        .with_slant(FontSlant::Normal)
        .with_width(FontWidth::Normal)
        .with_fontset(88_612, 1, 1);

    // Distinct non-ASCII characters covered by the bundled catalog (Greek + Cyrillic + symbols).
    let sample_chars: Vec<char> = ('α'..='ω')
        .chain('А'..='Я')
        .chain(['─', '│', '┌', '┐', '└', '┘', '●', '▸', '▾'])
        .collect();

    // Warm the first character on `fast_svc` so its fallback font is opened and interned.
    let first = fast_svc
        .materialized_font_for_realized_face_char(sample_chars[0], selection)
        .expect("first fallback char should materialize");
    let expected_identity = first.font.identity.clone();

    // First, test a homogeneous run of 20 distinct Greek letters that all hit
    // the already-opened fallback font: must trigger 0 FreeType metric probes
    // and 0 full-catalog Fontconfig candidate scans.
    crate::font::probe::reset_font_px_metric_probes();
    crate::font::fontconfig::reset_list_queries_for_test();
    for ch in 'β'..='φ' {
        let fast = fast_svc
            .materialized_font_for_realized_face_char(ch, selection)
            .expect("Greek fallback char should materialize on fast path");
        assert_eq!(
            fast.font.identity, expected_identity,
            "Greek letter {ch:?} should reuse the already-opened fallback font"
        );
    }
    assert_eq!(
        crate::font::probe::font_px_metric_probes(),
        0,
        "20 distinct chars reusing an already-interned fallback font must run 0 FreeType probes"
    );
    assert_eq!(
        crate::font::fontconfig::list_query_count(),
        0,
        "20 distinct chars reusing an already-opened fallback font must run 0 FcFontList scans"
    );

    // Also verify mixed Cyrillic + box-drawing/symbols across the rest of the sample.
    for &ch in &sample_chars[1..] {
        let _ = fast_svc
            .materialized_font_for_realized_face_char(ch, selection)
            .expect("fallback char should materialize");
    }

    // Prove exact field-for-field parity against the full uncached path on a
    // representative subset of chars that hit the fast path.
    for &ch in &['β', 'γ', 'δ', 'Б', 'В', 'Г'] {
        let fast = fast_svc
            .materialized_font_for_realized_face_char(ch, selection)
            .expect("fast handle");
        full_svc.clear_local_caches();
        let full = full_svc
            .materialized_font_for_realized_face_char(ch, selection)
            .expect("full uncached handle");
        assert_eq!(
            fast.font.identity, full.font.identity,
            "identity mismatch for {ch:?}"
        );
        assert_eq!(
            fast.font.family, full.font.family,
            "family mismatch for {ch:?}"
        );
        assert_eq!(
            fast.font.weight, full.font.weight,
            "weight mismatch for {ch:?}"
        );
        assert_eq!(
            fast.font.slant, full.font.slant,
            "slant mismatch for {ch:?}"
        );
        assert_eq!(
            fast.font.width, full.font.width,
            "width mismatch for {ch:?}"
        );
        assert_eq!(
            fast.font.ascent_px, full.font.ascent_px,
            "ascent mismatch for {ch:?}"
        );
        assert_eq!(
            fast.font.descent_px, full.font.descent_px,
            "descent mismatch for {ch:?}"
        );
        assert_eq!(
            fast.font.space_advance_px, full.font.space_advance_px,
            "space_advance mismatch for {ch:?}"
        );
        assert_eq!(
            fast.font.spacing, full.font.spacing,
            "spacing mismatch for {ch:?}"
        );
        assert_eq!(
            fast.resolution, full.resolution,
            "resolution mismatch for {ch:?}"
        );
        assert_eq!(
            fast.selector_slant, full.selector_slant,
            "selector_slant mismatch for {ch:?}"
        );
        assert_eq!(
            fast.px_metrics.map(ObservedFontPxMetrics::metrics),
            full.px_metrics.map(ObservedFontPxMetrics::metrics),
            "px_metrics mismatch for {ch:?}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn notdef_shortcut_caches_uncovered_cjk_but_bypasses_unicode_spaces_and_decomposable_chars() {
    use neovm_core::face::{FontSlant, FontWidth};

    // Eligibility allowlist must include non-decomposable CJK Unified
    // Ideographs and PUA, while excluding Unicode spaces (synthesized by
    // rustybuzz) and precomposed / CJK-compat characters (decomposed by
    // rustybuzz).
    assert!(notdef_shortcut_eligible_char('\u{4E00}'));
    assert!(notdef_shortcut_eligible_char('\u{20000}'));
    assert!(notdef_shortcut_eligible_char('\u{E000}'));
    assert!(!notdef_shortcut_eligible_char('\u{2009}')); // THIN SPACE
    assert!(!notdef_shortcut_eligible_char('\u{202F}')); // NARROW NO-BREAK SPACE
    assert!(!notdef_shortcut_eligible_char('\u{3000}')); // IDEOGRAPHIC SPACE
    assert!(!notdef_shortcut_eligible_char('\u{1EC7}')); // LATIN SMALL LETTER E WITH CIRCUMFLEX AND DOT BELOW
    assert!(!notdef_shortcut_eligible_char('\u{AC00}')); // HANGUL SYLLABLE GA
    assert!(!notdef_shortcut_eligible_char('\u{F900}')); // CJK COMPATIBILITY IDEOGRAPH

    let catalog = test_catalog::standard_catalog().to_native_fontconfig();
    let mut cached_svc = catalog.metrics_service();
    let mut fresh_svc = catalog.metrics_service();

    let selection = RealizedFaceFontSelection::new("Monospace", 400, false, 14.0)
        .with_slant(FontSlant::Normal)
        .with_width(FontWidth::Normal)
        .with_fontset(88_613, 1, 1);

    // Warm `notdef_fallback_cache` with uncovered CJK Extension H chars (not
    // covered by the bundled standard catalog) on `cached_svc`, and verify the
    // cached notdef width matches a fresh uncached service bit-for-bit.
    let w_cjk_1 = cached_svc.char_width_for_realized_face('\u{31350}', selection);
    let w_cjk_2 = cached_svc.char_width_for_realized_face('\u{31351}', selection);
    let w_cjk_fresh = fresh_svc.char_width_for_realized_face('\u{31351}', selection);
    assert!(
        !cached_svc.realized_face_caches.notdef_fallbacks.is_empty(),
        "uncovered CJK Extension H must populate notdef_fallbacks"
    );
    assert_eq!(
        w_cjk_1.to_bits(),
        w_cjk_2.to_bits(),
        "cached uncovered CJK Extension H must share exact notdef width"
    );
    assert_eq!(
        w_cjk_2.to_bits(),
        w_cjk_fresh.to_bits(),
        "cached CJK notdef width ({w_cjk_2}) must match a fresh uncached service ({w_cjk_fresh})"
    );

    // Unicode spaces and precomposed Vietnamese characters must bypass
    // `notdef_fallback_cache` and match a fresh uncached service bit-for-bit.
    for ch in ['\u{2009}', '\u{200A}', '\u{202F}', '\u{3000}', '\u{1EC7}'] {
        let w_cached = cached_svc.char_width_for_realized_face(ch, selection);
        fresh_svc.clear_local_caches();
        let w_fresh = fresh_svc.char_width_for_realized_face(ch, selection);
        assert_eq!(
            w_cached.to_bits(),
            w_fresh.to_bits(),
            "U+{:04X} ({ch:?}) must bypass notdef_fallback_cache and match full shaping ({w_cached} vs {w_fresh})",
            u32::from(ch)
        );
    }
}

/// GH #840 Wave 3 (W3-2): steady-state `realize_frame_fonts` must serve both
/// ASCII and non-ASCII visible chars from cached realized glyph tables with 0
/// re-encodes on repeated frames, match cold realization bit-for-bit, and
/// invalidate cleanly on `clear_caches()`.
#[test]
fn realize_frame_fonts_caches_steady_state_char_glyphs_without_re_encoding() {
    use neomacs_display_protocol::face::Face;
    use neomacs_display_protocol::glyph_matrix::{
        FrameDisplayState, Glyph, GlyphArea, GlyphMatrix, WindowMatrixEntry,
    };
    use neomacs_display_protocol::types::Rect;

    let build_frame = || {
        let mut state = FrameDisplayState::new(80, 4, 8.0, 16.0);
        let mut default_face = Face::new(FaceId::new(0));
        default_face.font_family = std::sync::Arc::from("Monospace");
        default_face.font_size = 14.0;
        state.faces.insert(FaceId::new(0), default_face);

        let mut bold_face = Face::new(FaceId::new(1));
        bold_face.font_family = std::sync::Arc::from("Monospace");
        bold_face.font_size = 14.0;
        bold_face.font_weight = 700;
        state.faces.insert(FaceId::new(1), bold_face);

        let mut matrix = GlyphMatrix::new(2, 80);
        neomacs_display_protocol::glyph_matrix::MatrixRow::make_mut(&mut matrix.rows[0]).enabled =
            true;
        for (i, ch) in "Hello, Org-mode 0123456789! 好世界".chars().enumerate() {
            neomacs_display_protocol::glyph_matrix::MatrixRow::make_mut(&mut matrix.rows[0]).glyphs
                [GlyphArea::Text as usize]
                .push(Glyph::char(ch, FaceId::new(0), i));
        }
        neomacs_display_protocol::glyph_matrix::MatrixRow::make_mut(&mut matrix.rows[1]).enabled =
            true;
        for (i, ch) in "** Heading: TODO [2026-12-07]".chars().enumerate() {
            neomacs_display_protocol::glyph_matrix::MatrixRow::make_mut(&mut matrix.rows[1]).glyphs
                [GlyphArea::Text as usize]
                .push(Glyph::char(ch, FaceId::new(1), i));
        }
        state.window_matrices.push(WindowMatrixEntry {
            window_id: neomacs_display_protocol::types::DisplayWindowId::new(1),
            matrix: matrix.seal(),
            pixel_bounds: Rect::new(0.0, 0.0, 640.0, 64.0),
            text_pixel_bounds: Rect::new(0.0, 0.0, 640.0, 64.0),
            text_clip_bounds: None,
            selected: true,
        });
        state
    };

    let mut service = Some(make_svc());

    // Frame 1 (cold): resolves each distinct (face, char) once.
    let mut frame1 = build_frame();
    realize_frame_fonts(&mut frame1, FrameFonts::of_optional(&mut service));
    let cold_misses = service.as_ref().unwrap().realized_char_glyph_misses();
    assert!(
        cold_misses >= 35,
        "cold frame must populate realized char glyphs (got {cold_misses} misses)"
    );
    assert!(!frame1.char_fonts.is_empty());
    assert!(!frame1.fonts.is_empty());

    // Frames 2..=10 (steady state): ZERO misses and identical published tables.
    for iter in 2..=10 {
        let mut frame = build_frame();
        realize_frame_fonts(&mut frame, FrameFonts::of_optional(&mut service));
        assert_eq!(
            service.as_ref().unwrap().realized_char_glyph_misses(),
            cold_misses,
            "steady-state frame {iter} must incur 0 realized char-glyph misses"
        );
        assert_eq!(
            frame.char_fonts, frame1.char_fonts,
            "steady-state frame {iter} char_fonts must match cold frame bit-for-bit"
        );
        assert_eq!(
            frame.fonts, frame1.fonts,
            "steady-state frame {iter} fonts must match cold frame bit-for-bit"
        );
        for face_id in [FaceId::new(0), FaceId::new(1)] {
            assert_eq!(
                frame.faces[&face_id].default_resolved_font_id,
                frame1.faces[&face_id].default_resolved_font_id
            );
            assert_eq!(
                frame.faces[&face_id].font_file_path,
                frame1.faces[&face_id].font_file_path
            );
        }
    }

    // `clear_caches()` must invalidate the realized char-glyph caches and
    // repopulate identically on the next frame.
    service.as_mut().unwrap().clear_caches();
    let mut frame_after_clear = build_frame();
    realize_frame_fonts(
        &mut frame_after_clear,
        FrameFonts::of_optional(&mut service),
    );
    let misses_after_clear = service.as_ref().unwrap().realized_char_glyph_misses();
    assert_eq!(
        misses_after_clear,
        cold_misses * 2,
        "clear_caches() must invalidate realized char-glyph caches"
    );
    assert_eq!(frame_after_clear.char_fonts, frame1.char_fonts);
    assert_eq!(frame_after_clear.fonts, frame1.fonts);
}

#[test]
fn image_font_absence_is_explicit_and_non_image_specs_need_no_font_service() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let face = crate::neovm_bridge::ResolvedFace::default();
    let image =
        neovm_core::emacs_core::Value::list(vec![neovm_core::emacs_core::Value::symbol("image")]);
    assert_eq!(
        image_font_for_face(None, &face),
        Err(ImageFontUnavailable::MissingService)
    );
    assert_eq!(
        image_font_for_spec(&image, None, &face),
        Err(ImageFontUnavailable::MissingService)
    );
    assert_eq!(
        image_font_for_spec(&neovm_core::emacs_core::Value::NIL, None, &face),
        Ok(None)
    );
}

#[test]
fn face_px_opened_frame_font_leaves_primary_unscaled_and_rescales_fallbacks() {
    use neomacs_display_protocol::font::FontBackendKind;
    use neomacs_display_protocol::geometry::DeviceScale;
    use neovm_core::emacs_core::fontset::{FontRescaleMatcher, FontRescaleRule, FontRescaleRules};

    let rules = FontRescaleRules::new(vec![FontRescaleRule {
        matcher: FontRescaleMatcher::Pattern {
            bytes: b".*".to_vec(),
            multibyte: true,
        },
        ratio: 2.0,
    }]);
    let scale = DeviceScale::new(1.0).unwrap();
    let entity = crate::font_backend::PlatformFontMetadata {
        family: "FreeSerif".to_owned(),
        foundry: Some("GNU ".to_owned()),
        weight: Some(400),
        slant: neovm_core::face::FontSlant::Normal,
        width: Some(neovm_core::face::FontWidth::Normal),
        spacing: None,
        design_metrics: None,
        size: crate::font_backend::PlatformFontSize::Scalable,
    };
    let opened = OpenedPx::from_opened_font_object_px(16);
    let frame_font = FacePx::OpenedFrameFont(opened);
    let font_object = FacePx::OpenedFontObject(opened);
    let requested = FacePx::Requested(RequestedPx::new(16.0));

    // Primary glyph opening: OpenedFrameFont and OpenedFontObject stay final (16 px),
    // while Requested applies rescale (32 px).
    assert_eq!(
        frame_font.open_primary(scale, Some(&entity), FontBackendKind::Fontconfig, &rules),
        opened
    );
    assert_eq!(
        font_object.open_primary(scale, Some(&entity), FontBackendKind::Fontconfig, &rules),
        opened
    );
    assert_eq!(
        requested
            .open_primary(scale, Some(&entity), FontBackendKind::Fontconfig, &rules)
            .get()
            .round() as u32,
        32
    );

    // Fontset fallback opening: GNU `fontset_find_font` always rescales
    // fallbacks through `font_open_for_lface`, even on the default face,
    // while `OpenedFontObject` stays final unless the spec sets `:size`.
    assert_eq!(
        frame_font
            .fallback_open_size(None)
            .open_primary(scale, Some(&entity), FontBackendKind::Fontconfig, &rules)
            .get()
            .round() as u32,
        32
    );
    assert_eq!(
        font_object.fallback_open_size(None).open_primary(
            scale,
            Some(&entity),
            FontBackendKind::Fontconfig,
            &rules
        ),
        opened
    );
    assert_eq!(
        font_object
            .fallback_open_size(Some(20.0))
            .open_primary(scale, Some(&entity), FontBackendKind::Fontconfig, &rules)
            .get()
            .round() as u32,
        40
    );
}

#[test]
fn with_query_context_restores_device_scale_and_rescale_rules() {
    use neomacs_display_protocol::geometry::DeviceScale;
    use neovm_core::emacs_core::fontset::{FontRescaleMatcher, FontRescaleRule, FontRescaleRules};
    use std::sync::Arc;

    let mut svc = make_svc();
    let base_scale = DeviceScale::new(1.0).unwrap();
    let hidpi_scale = DeviceScale::new(1.75).unwrap();
    let base_rules = Arc::new(FontRescaleRules::default());
    let custom_rules = Arc::new(FontRescaleRules::new(vec![FontRescaleRule {
        matcher: FontRescaleMatcher::Pattern {
            bytes: b"FreeSerif".to_vec(),
            multibyte: true,
        },
        ratio: 1.5,
    }]));

    svc.set_device_scale(base_scale);
    svc.set_face_font_rescale_rules(Arc::clone(&base_rules));

    let observed = svc.with_query_context(hidpi_scale, Arc::clone(&custom_rules), |s| {
        (s.device_scale, Arc::clone(&s.rescale_rules))
    });
    assert_eq!(observed.0, hidpi_scale);
    assert_eq!(observed.1, custom_rules);
    assert_eq!(svc.device_scale, base_scale);
    assert_eq!(svc.rescale_rules, base_rules);
}

#[test]
fn resolved_face_printable_ascii_advances_reuses_advances_and_refreshes_vertical() {
    use crate::display_row::builder::PrintableAsciiAdvances;
    use crate::display_row::face_state::DisplayRowMeasurementMode;

    let mut svc = make_svc();
    let selection = RealizedFaceFontSelection::new("Monospace", 400, false, 14.0);
    let key = svc
        .cache_key(
            selection.family,
            selection.weight,
            selection.italic,
            selection.font_size(),
        )
        .with_face_style(selection.foundry, selection.slant, selection.width);

    // Pre-seed `ascii_cache` without populating `resolved_face_font_cache`
    // (mirrors a rescaled face whose opened size key differs from the
    // requested-size MRU key, or a face before primary materialization).
    svc.ascii_cache.insert(key.clone(), [8.0; 128]);
    svc.resolved_face_font_cache.remove(&key);
    svc.face_metrics_mru.clear();

    let advance_key =
        PrintableAsciiAdvanceKey::new(8.0, 8.0, DisplayRowMeasurementMode::LogicalCells);

    let mut compute_calls = 0usize;
    let (_, first_vertical) =
        svc.resolved_face_printable_ascii_advances(selection, advance_key, |widths| {
            compute_calls += 1;
            PrintableAsciiAdvances::Uniform(widths[b'a' as usize])
        });
    assert_eq!(compute_calls, 1);
    assert_eq!(
        first_vertical,
        CachedAsciiVerticalMetrics::Unresolved,
        "initial vertical state must be unresolved when font cache lacks key"
    );

    // Repeating the same request while vertical metrics remain unresolved
    // must reuse the cached advances without recomputing all 95 entries,
    // and must NOT freeze vertical metrics as a resolved miss.
    let (_, second_vertical) =
        svc.resolved_face_printable_ascii_advances(selection, advance_key, |widths| {
            compute_calls += 1;
            PrintableAsciiAdvances::Uniform(widths[b'a' as usize])
        });
    assert_eq!(
        compute_calls, 1,
        "cached printable-ASCII advances must be reused while vertical metrics are unresolved"
    );
    assert_eq!(
        second_vertical,
        CachedAsciiVerticalMetrics::Unresolved,
        "unresolved vertical state must stay unresolved until font cache is populated"
    );

    // Once `resolved_face_font_cache` is populated for `key`, the next lookup
    // must pick up the resolved vertical metrics AND still reuse advances.
    let handle = svc
        .materialized_font_for_realized_face_char('a', selection)
        .expect("Monospace primary font handle");
    let expected_vertical = FontVerticalMetrics::from_layout_font_handle(&handle);
    // Simulate a late font-cache population that did not update MRU directly.
    svc.face_metrics_mru
        .iter_mut()
        .find(|slot| slot.key == key)
        .expect("MRU slot present")
        .ascii_vertical = CachedAsciiVerticalMetrics::Unresolved;
    svc.resolved_face_font_cache
        .insert(key.clone(), Some(handle));

    let (_, third_vertical) =
        svc.resolved_face_printable_ascii_advances(selection, advance_key, |widths| {
            compute_calls += 1;
            PrintableAsciiAdvances::Uniform(widths[b'a' as usize])
        });
    assert_eq!(
        compute_calls, 1,
        "refreshing vertical metrics must not recompute cached printable-ASCII advances"
    );
    assert_eq!(
        third_vertical,
        CachedAsciiVerticalMetrics::Resolved(Some(expected_vertical))
    );

    // A confirmed missing-font cache entry (`None` in `resolved_face_font_cache`)
    // must transition `Unresolved` -> `Resolved(None)` without recomputing advances.
    let missing_sel =
        RealizedFaceFontSelection::new("NoSuchFontForAsciiCacheTest", 400, false, 14.0);
    let missing_key = svc
        .cache_key(
            missing_sel.family,
            missing_sel.weight,
            missing_sel.italic,
            missing_sel.font_size(),
        )
        .with_face_style(missing_sel.foundry, missing_sel.slant, missing_sel.width);
    svc.ascii_cache.insert(missing_key.clone(), [8.0; 128]);
    svc.resolved_face_font_cache.remove(&missing_key);
    let mut missing_compute_calls = 0usize;
    let (_, missing_first) =
        svc.resolved_face_printable_ascii_advances(missing_sel, advance_key, |widths| {
            missing_compute_calls += 1;
            PrintableAsciiAdvances::Uniform(widths[b'a' as usize])
        });
    assert_eq!(missing_compute_calls, 1);
    assert_eq!(missing_first, CachedAsciiVerticalMetrics::Unresolved);

    svc.resolved_face_font_cache.insert(missing_key, None);
    let (_, missing_second) =
        svc.resolved_face_printable_ascii_advances(missing_sel, advance_key, |widths| {
            missing_compute_calls += 1;
            PrintableAsciiAdvances::Uniform(widths[b'a' as usize])
        });
    assert_eq!(missing_compute_calls, 1);
    assert_eq!(missing_second, CachedAsciiVerticalMetrics::Resolved(None));

    // A different `advance_key` must invalidate and recompute advances.
    let other_key =
        PrintableAsciiAdvanceKey::new(9.0, 9.0, DisplayRowMeasurementMode::ConcreteFont);
    let (_, fourth_vertical) =
        svc.resolved_face_printable_ascii_advances(selection, other_key, |widths| {
            compute_calls += 1;
            PrintableAsciiAdvances::Uniform(widths[b'a' as usize])
        });
    assert_eq!(compute_calls, 2);
    assert_eq!(
        fourth_vertical,
        CachedAsciiVerticalMetrics::Resolved(Some(expected_vertical))
    );
}

#[derive(Clone, Debug, PartialEq)]
struct RecordedShapeCall {
    family: String,
    weight: u16,
    style: cosmic_text::Style,
    stretch: cosmic_text::Stretch,
    font_size: f32,
}

struct RecordingShapeCallShaper {
    observed: std::sync::Arc<std::sync::Mutex<Option<RecordedShapeCall>>>,
}

impl crate::text_shaper::TextShaper for RecordingShapeCallShaper {
    fn shape_run(
        &mut self,
        _font_system: &mut cosmic_text::FontSystem,
        _text: &str,
        attrs: &cosmic_text::Attrs<'_>,
        font_size: f32,
        _line_height: f32,
        _direction: crate::text_shaper::TextShapeDirection,
    ) -> Vec<ShapedGlyph> {
        let family = match attrs.family {
            cosmic_text::Family::Name(name) => name.to_string(),
            cosmic_text::Family::Serif => "serif".to_string(),
            cosmic_text::Family::SansSerif => "sans-serif".to_string(),
            cosmic_text::Family::Cursive => "cursive".to_string(),
            cosmic_text::Family::Fantasy => "fantasy".to_string(),
            cosmic_text::Family::Monospace => "monospace".to_string(),
        };
        *self.observed.lock().unwrap() = Some(RecordedShapeCall {
            family,
            weight: attrs.weight.0,
            style: attrs.style,
            stretch: attrs.stretch,
            font_size,
        });
        Vec::new()
    }
}

#[test]
fn shape_run_for_realized_face_shapes_at_rescaled_materialized_pixel_size() {
    use neovm_core::emacs_core::fontset::{FontRescaleMatcher, FontRescaleRule, FontRescaleRules};
    use std::sync::Arc;

    let mut svc = make_svc();
    let selection = RealizedFaceFontSelection::new("Monospace", 400, false, 14.0);
    let baseline = svc
        .materialized_font_for_realized_face_char('A', selection)
        .expect("baseline primary font");

    // Apply a 2x rescale rule to the materialized primary family.
    let rules = Arc::new(FontRescaleRules::new(vec![FontRescaleRule {
        matcher: FontRescaleMatcher::Pattern {
            bytes: baseline.font.family.as_bytes().to_vec(),
            multibyte: true,
        },
        ratio: 2.0,
    }]));
    svc.set_face_font_rescale_rules(rules);

    let rescaled = svc
        .materialized_font_for_realized_face_char('A', selection)
        .expect("rescaled primary font");
    assert!(
        rescaled.font.pixel_size > baseline.font.pixel_size * 1.5,
        "expected rescaled pixel_size > 1.5x baseline ({} vs {})",
        rescaled.font.pixel_size,
        baseline.font.pixel_size
    );

    let observed = Arc::new(std::sync::Mutex::new(None));
    svc.shaper = Box::new(RecordingShapeCallShaper {
        observed: Arc::clone(&observed),
    });
    svc.shape_run_for_realized_face("AV", selection);

    let call = observed
        .lock()
        .unwrap()
        .clone()
        .expect("shaper must be invoked for ASCII run");
    assert!(
        (call.font_size - rescaled.font.pixel_size).abs() < 0.01,
        "shape_run_for_realized_face must shape ASCII runs at rescaled materialized pixel_size ({}) instead of requested face size ({})",
        rescaled.font.pixel_size,
        call.font_size
    );

    // Also verify a non-ASCII complex run (fontset fallback) shapes at its
    // own rescaled materialized pixel_size.
    let mut svc_complex_baseline = make_svc();
    let baseline_deva = svc_complex_baseline
        .materialized_font_for_realized_face_char('क', selection)
        .expect("baseline Devanagari font");
    let mut svc_complex = make_svc();
    let deva_rules = Arc::new(FontRescaleRules::new(vec![FontRescaleRule {
        matcher: FontRescaleMatcher::Pattern {
            bytes: baseline_deva.font.family.as_bytes().to_vec(),
            multibyte: true,
        },
        ratio: 2.0,
    }]));
    svc_complex.set_face_font_rescale_rules(deva_rules);
    let rescaled_deva = svc_complex
        .materialized_font_for_realized_face_char('क', selection)
        .expect("rescaled Devanagari font");
    assert!(
        rescaled_deva.font.pixel_size > baseline_deva.font.pixel_size * 1.5,
        "expected rescaled Devanagari pixel_size > 1.5x baseline ({} vs {})",
        rescaled_deva.font.pixel_size,
        baseline_deva.font.pixel_size
    );
    let observed_deva = Arc::new(std::sync::Mutex::new(None));
    svc_complex.shaper = Box::new(RecordingShapeCallShaper {
        observed: Arc::clone(&observed_deva),
    });
    svc_complex.shape_run_for_realized_face("क्", selection);
    let deva_call = observed_deva
        .lock()
        .unwrap()
        .clone()
        .expect("shaper must be invoked for complex run");
    assert!(
        (deva_call.font_size - rescaled_deva.font.pixel_size).abs() < 0.01,
        "shape_run_for_realized_face must shape complex runs at rescaled materialized pixel_size ({}) instead of requested face size ({})",
        rescaled_deva.font.pixel_size,
        deva_call.font_size
    );
}

#[test]
fn shape_gstring_through_font_preserves_opened_font_identity_weight_and_slant() {
    use neovm_core::Value;
    use neovm_value::tagged::header::{FontObjectData, FontObjectMetrics};
    use std::num::NonZeroU32;
    use std::sync::Arc;

    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let mut svc = make_svc();
    let materialized = svc
        .materialized_font_for_face("Monospace", 400, false, 14.0)
        .expect("fixture monospace font");
    let expected_asset = materialized
        .font
        .replay
        .outline_asset()
        .expect("fixture outline asset")
        .clone();
    let expected_synthetic = svc
        .pin_outline_as_family(&expected_asset)
        .expect("pin fixture outline asset")
        .to_string();

    let fields = vec![
        Value::keyword("font-object"),
        Value::keyword("family"),
        Value::from_sym_id(neovm_core::emacs_core::intern::intern(
            &materialized.font.family,
        )),
        Value::keyword("weight"),
        Value::symbol("bold"),
        Value::keyword("slant"),
        Value::symbol("italic"),
        Value::keyword("width"),
        Value::symbol("condensed"),
        Value::keyword("size"),
        Value::fixnum(18),
    ];
    let font_obj = Value::make_font(FontObjectData::new(
        fields.into(),
        FontObjectMetrics {
            pixel_size: 18,
            height: 22,
            max_width: 11,
            ascent: 17,
            descent: 5,
            space_width: 11,
            average_width: 11,
        },
        NonZeroU32::new(18).unwrap(),
        None,
        materialized.font.identity.clone(),
    ));

    let make_lglyph = |idx: i64, ch: char| {
        Value::vector(vec![
            Value::fixnum(idx),
            Value::fixnum(idx),
            Value::fixnum(ch as i64),
            Value::fixnum(0),
            Value::fixnum(10),
            Value::fixnum(0),
            Value::fixnum(10),
            Value::fixnum(15),
            Value::fixnum(5),
            Value::NIL,
        ])
    };
    let header = Value::vector(vec![
        font_obj,
        Value::fixnum('A' as i64),
        Value::fixnum('V' as i64),
    ]);
    let mut gstring = Value::vector(vec![
        header,
        Value::NIL,
        make_lglyph(0, 'A'),
        make_lglyph(1, 'V'),
        Value::NIL,
    ]);

    let observed = Arc::new(std::sync::Mutex::new(None));
    svc.shaper = Box::new(RecordingShapeCallShaper {
        observed: Arc::clone(&observed),
    });
    let _ = svc.shape_gstring_through_font(&mut gstring, Value::NIL);

    let call = observed
        .lock()
        .unwrap()
        .clone()
        .expect("shaper must be invoked for opened font object");
    assert_eq!(call.family, expected_synthetic);
    assert_eq!(call.weight, 700);
    assert_eq!(call.style, cosmic_text::Style::Italic);
    assert_eq!(call.stretch, cosmic_text::Stretch::Condensed);
    assert!((call.font_size - 18.0).abs() < 0.01);
}

#[test]
fn gstring_glyph_metrics_for_opened_font_measures_exact_identity_without_fontset_fallback() {
    use neomacs_display_protocol::font::FontBackendKind;
    use neovm_core::emacs_core::font::FontObjectDescriptor;
    use std::num::NonZeroU32;

    let mut svc = make_svc();
    let file = neomacs_test_fonts::jetbrains_mono_regular_2_304();
    #[cfg(target_os = "macos")]
    let backend = FontBackendKind::CoreText;
    #[cfg(windows)]
    let backend = FontBackendKind::DirectWrite;
    #[cfg(not(any(target_os = "macos", windows)))]
    let backend = FontBackendKind::Fontconfig;
    let identity = ResolvedFontIdentity::from_platform_file_with_variations(
        backend,
        file.to_str().expect("UTF-8 fixture font path"),
        0,
        None,
        Vec::new(),
    );
    let desc = FontObjectDescriptor {
        family: "JetBrains Mono".to_owned(),
        weight: 400,
        slant: FontSlant::Normal,
        width: FontWidth::Normal,
        pixel_size: NonZeroU32::new(14).unwrap(),
        identity,
    };

    let ascii = svc
        .gstring_glyph_metrics_for_opened_font(&desc, 'A')
        .expect("opened JetBrains Mono covers ASCII 'A'");
    assert_ne!(ascii.code, 0);
    assert!(ascii.extents.advance_px > 0.0);

    // JetBrains Mono does not cover Devanagari U+0915 ('क'). Measuring in the
    // opened font's exact identity must report None instead of falling back
    // through fontset-default to Noto Sans Devanagari.
    assert!(
        svc.gstring_glyph_metrics_for_opened_font(&desc, 'क')
            .is_none(),
        "opened font text_extents must not fall back to a different fontset font"
    );
}

#[test]
fn shape_run_for_realized_face_with_px_tracks_actual_shaping_size() {
    let mut svc = make_svc();
    let selection = RealizedFaceFontSelection::new("Monospace", 400, false, 13.0);
    let outline_run = svc.shape_run_for_realized_face_with_px("AV", selection);
    assert!((outline_run.shaped_px - 13.0).abs() < 0.01);

    // When no font can be materialized for the primary face, fallback shaping
    // runs at `selection.font_size()` and reports that exact size.
    let mut svc_no_primary = make_svc();
    svc_no_primary
        .font_resolver
        .replace_backend(Box::new(NoCandidateFontBackend));
    let missing_sel =
        RealizedFaceFontSelection::new("NonexistentFamilyForShapePxTest", 400, false, 15.0);
    let fallback_run = svc_no_primary.shape_run_for_realized_face_with_px("AV", missing_sel);
    assert!((fallback_run.shaped_px - 15.0).abs() < 0.01);
}

#[test]
fn face_zero_primary_and_char_publication_both_use_opened_frame_size_under_rescale() {
    use neomacs_display_protocol::face::Face;
    use neomacs_display_protocol::glyph_matrix::{
        FrameDisplayState, Glyph, GlyphArea, GlyphMatrix, WindowMatrixEntry,
    };
    use neomacs_display_protocol::types::{DisplayWindowId, FaceId, Rect};
    use neovm_core::emacs_core::fontset::{FontRescaleMatcher, FontRescaleRule, FontRescaleRules};
    use std::sync::Arc;

    let mut svc = make_svc();
    let probe = svc
        .materialized_font_for_face("Monospace", 400, false, 16.0)
        .expect("fixture Monospace font");
    // Fresh cold service with a 2x rescale rule matching the default family.
    let mut svc = make_svc();
    svc.set_face_font_rescale_rules(Arc::new(FontRescaleRules::new(vec![FontRescaleRule {
        matcher: FontRescaleMatcher::Pattern {
            bytes: probe.font.family.as_bytes().to_vec(),
            multibyte: true,
        },
        ratio: 2.0,
    }])));

    let face0_id = FaceId::new(0);
    let face1_id = FaceId::new(1);
    let mut face0 = Face::new(face0_id);
    face0.font_family = Arc::from("Monospace");
    face0.font_size = 16.0;
    let mut face1 = Face::new(face1_id);
    face1.font_family = Arc::from("Monospace");
    face1.font_size = 16.0;

    let mut matrix = GlyphMatrix::new(1, 80);
    let row = neomacs_display_protocol::glyph_matrix::MatrixRow::make_mut(&mut matrix.rows[0]);
    row.enabled = true;
    row.glyphs[GlyphArea::Text.index()].push(Glyph::char('A', face0_id, 0));
    row.glyphs[GlyphArea::Text.index()].push(Glyph::char('B', face1_id, 1));

    let mut state = FrameDisplayState::new(80, 24, 8.0, 16.0);
    state.faces.insert(face0_id, face0);
    state.faces.insert(face1_id, face1);
    state.window_matrices.push(WindowMatrixEntry {
        window_id: DisplayWindowId::new(1),
        matrix: matrix.seal(),
        pixel_bounds: Rect::new(0.0, 0.0, 640.0, 384.0),
        text_pixel_bounds: Rect::new(0.0, 0.0, 640.0, 384.0),
        text_clip_bounds: None,
        selected: true,
    });

    let mut service = Some(svc);
    realize_frame_fonts(&mut state, FrameFonts::of_optional(&mut service));

    let primary0_id = state.faces[&face0_id]
        .default_resolved_font_id
        .expect("face 0 primary font");
    let primary1_id = state.faces[&face1_id]
        .default_resolved_font_id
        .expect("face 1 primary font");
    let char0_id = state
        .char_fonts
        .get(&face0_id)
        .and_then(|m| m.get(&'A'))
        .expect("face 0 ASCII glyph")
        .resolved_font_id;
    let char1_id = state
        .char_fonts
        .get(&face1_id)
        .and_then(|m| m.get(&'B'))
        .expect("face 1 ASCII glyph")
        .resolved_font_id;

    assert!(
        (state.fonts[&primary0_id].pixel_size - 16.0).abs() < 0.01,
        "face 0 primary publication must keep opened 16px frame size, got {}",
        state.fonts[&primary0_id].pixel_size
    );
    assert!(
        (state.fonts[&char0_id].pixel_size - 16.0).abs() < 0.01,
        "face 0 char publication must keep opened 16px frame size, got {}",
        state.fonts[&char0_id].pixel_size
    );
    assert!(
        (state.fonts[&primary1_id].pixel_size - 32.0).abs() < 0.01,
        "face 1 primary publication must apply 2x rescale to 32px, got {}",
        state.fonts[&primary1_id].pixel_size
    );
    assert!(
        (state.fonts[&char1_id].pixel_size - 32.0).abs() < 0.01,
        "face 1 char publication must apply 2x rescale to 32px, got {}",
        state.fonts[&char1_id].pixel_size
    );
}

#[test]
fn shape_gstring_through_font_populates_extents_adjustment_and_direction() {
    use neovm_core::Value;
    use neovm_value::tagged::header::{FontObjectData, FontObjectMetrics};
    use std::num::NonZeroU32;

    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let mut svc = make_svc();
    let materialized = svc
        .materialized_font_for_face("Monospace", 400, false, 16.0)
        .expect("fixture monospace font");
    let fields = vec![
        Value::keyword("font-object"),
        Value::keyword("family"),
        Value::from_sym_id(neovm_core::emacs_core::intern::intern(
            &materialized.font.family,
        )),
        Value::keyword("weight"),
        Value::symbol("normal"),
        Value::keyword("slant"),
        Value::symbol("normal"),
        Value::keyword("size"),
        Value::fixnum(16),
    ];
    let font_obj = Value::make_font(FontObjectData::new(
        fields.into(),
        FontObjectMetrics {
            pixel_size: 16,
            height: 20,
            max_width: 10,
            ascent: 15,
            descent: 5,
            space_width: 10,
            average_width: 10,
        },
        NonZeroU32::new(16).unwrap(),
        None,
        materialized.font.identity.clone(),
    ));

    let make_lglyph = |idx: i64, ch: char| {
        Value::vector(vec![
            Value::fixnum(idx),
            Value::fixnum(idx),
            Value::fixnum(ch as i64),
            Value::fixnum(0),
            Value::fixnum(10),
            Value::fixnum(0),
            Value::fixnum(10),
            Value::fixnum(15),
            Value::fixnum(5),
            Value::NIL,
        ])
    };

    // 1. GNU `hbfont_shape` (`src/hbfont.c:588-593`): every shaped lglyph must
    //    carry integer width, lbearing, rbearing, ascent, and descent (not nil).
    let header = Value::vector(vec![
        font_obj,
        Value::fixnum('A' as i64),
        Value::fixnum('g' as i64),
    ]);
    let mut gstring = Value::vector(vec![
        header,
        Value::NIL,
        make_lglyph(0, 'A'),
        make_lglyph(1, 'g'),
        Value::NIL,
    ]);
    let outcome = svc.shape_gstring_through_font(&mut gstring, Value::symbol("L2R"));
    assert_eq!(
        outcome,
        neovm_core::emacs_core::font::GstringShapeOutcome::Shaped(2)
    );
    let slots = gstring.as_vector_data().expect("gstring vector");
    for (idx, expected_ch) in [(0usize, 'A'), (1usize, 'g')] {
        let lglyph_val = slots.at(2 + idx);
        let lglyph = lglyph_val.as_vector_data().expect("shaped lglyph vector");
        assert_eq!(lglyph.at(2).as_int(), Some(expected_ch as i64));
        assert!(
            lglyph.at(4).as_int().is_some_and(|w| w > 0),
            "slot 4 width must be positive integer"
        );
        assert!(
            lglyph.at(5).as_int().is_some(),
            "slot 5 lbearing must be integer, got {:?}",
            lglyph.at(5)
        );
        assert!(
            lglyph.at(6).as_int().is_some_and(|rb| rb > 0),
            "slot 6 rbearing must be positive integer, got {:?}",
            lglyph.at(6)
        );
        assert!(
            lglyph.at(7).as_int().is_some_and(|asc| asc > 0),
            "slot 7 ascent must be positive integer, got {:?}",
            lglyph.at(7)
        );
        assert!(
            lglyph.at(8).as_int().is_some(),
            "slot 8 descent must be integer, got {:?}",
            lglyph.at(8)
        );
    }
    // Lowercase 'g' has a descender below baseline.
    let g_val = slots.at(3);
    let g_descent = g_val
        .as_vector_data()
        .expect("g lglyph")
        .at(8)
        .as_int()
        .expect("descent int");
    assert!(
        g_descent > 0,
        "lowercase 'g' must report positive descent, got {g_descent}"
    );

    // 2. Explicit `R2L` vs `L2R` direction controls cluster glyph order/attribution
    //    and non-zero shaping offsets emit `[xoff yoff wadjust]` in slot 9.
    let font_id = match materialized.source {
        LayoutFontSource::Swash(id) => id,
        _ => panic!("expected outline fixture font"),
    };
    let a_gid = svc
        .font_system
        .get_font(font_id, cosmic_text::fontdb::Weight::NORMAL)
        .expect("fixture swash font")
        .as_swash()
        .charmap()
        .map('A');
    struct ClusterOffsetShaper {
        font_id: fontdb::ID,
        glyph_id: u16,
    }
    impl crate::text_shaper::TextShaper for ClusterOffsetShaper {
        fn shape_run(
            &mut self,
            _font_system: &mut FontSystem,
            text: &str,
            _attrs: &Attrs<'_>,
            _font_size: f32,
            _line_height: f32,
            _direction: crate::text_shaper::TextShapeDirection,
        ) -> Vec<ShapedGlyph> {
            // Single 2-char cluster with two glyphs: second glyph carries
            // a non-zero x_offset, y_offset, and shaped advance != unshaped width.
            vec![
                ShapedGlyph {
                    font_id: self.font_id,
                    glyph_id: self.glyph_id,
                    x: 0.0,
                    position: ShapedGlyphPosition {
                        pen_x: 0.0,
                        offset_x: 0.0,
                        offset_y: 0.0,
                    },
                    y: 0.0,
                    x_advance: 10.0,
                    cluster_start: 0,
                    cluster_end: text.len(),
                },
                ShapedGlyph {
                    font_id: self.font_id,
                    glyph_id: self.glyph_id,
                    x: 12.0,
                    position: ShapedGlyphPosition {
                        pen_x: 10.0,
                        offset_x: 2.0,
                        // Fractional +0.75px HarfBuzz y_offset: physical `y`
                        // truncates toward zero (0.0), while GNU `hbfont_shape`
                        // computes `-lround(0.75) == -1`.
                        offset_y: 0.75,
                    },
                    y: 0.0,
                    x_advance: 0.0,
                    cluster_start: 0,
                    cluster_end: text.len(),
                },
            ]
        }
    }
    svc.shaper = Box::new(ClusterOffsetShaper {
        font_id,
        glyph_id: a_gid,
    });
    svc.shaped_run_cache.clear();

    // Explicit R2L reverses cluster attribution even for LTR ASCII chars.
    let header_rtl = Value::vector(vec![
        font_obj,
        Value::fixnum('A' as i64),
        Value::fixnum('B' as i64),
    ]);
    let mut gstring_rtl = Value::vector(vec![
        header_rtl,
        Value::NIL,
        make_lglyph(0, 'A'),
        make_lglyph(1, 'B'),
        Value::NIL,
    ]);
    let outcome_rtl = svc.shape_gstring_through_font(&mut gstring_rtl, Value::symbol("R2L"));
    assert_eq!(
        outcome_rtl,
        neovm_core::emacs_core::font::GstringShapeOutcome::Shaped(2)
    );
    let rtl_slots = gstring_rtl.as_vector_data().expect("rtl gstring");
    let rtl_first_val = rtl_slots.at(2);
    let rtl_first = rtl_first_val.as_vector_data().expect("rtl glyph 0");
    let rtl_second_val = rtl_slots.at(3);
    let rtl_second = rtl_second_val.as_vector_data().expect("rtl glyph 1");
    assert_eq!(
        rtl_first.at(2).as_int(),
        Some('B' as i64),
        "explicit R2L direction must walk cluster chars backwards (TO down to FROM)"
    );
    assert_eq!(rtl_second.at(2).as_int(), Some('A' as i64));
    let adj_val = rtl_first.at(9);
    let adj = adj_val
        .as_vector_data()
        .expect("glyph with non-zero xoff/wadjust must populate slot 9 adjustment vector");
    assert_eq!(adj.at(0).as_int(), Some(2), "xoff");
    assert_eq!(
        adj.at(1).as_int(),
        Some(-1),
        "yoff must negate and round unquantized offset_y (+0.75 -> -1), not truncated glyph.y"
    );
    assert_eq!(adj.at(2).as_int(), Some(0), "wadjust");
}

#[test]
fn shape_gstring_through_font_forwards_explicit_direction_and_keys_cache() {
    use neovm_core::Value;
    use neovm_core::tagged::header::{FontObjectData, FontObjectMetrics};
    use std::num::NonZeroU32;

    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let mut svc = make_svc();
    let selection = RealizedFaceFontSelection::new("Monospace", 400, false, 16.0);
    let materialized = svc
        .materialized_font_for_realized_face_char('(', selection)
        .expect("materialize outline fixture font");
    let font_id = match materialized.source {
        LayoutFontSource::Swash(id) => id,
        _ => panic!("expected outline fixture font"),
    };
    let swash_font = svc
        .font_system
        .get_font(font_id, cosmic_text::fontdb::Weight::NORMAL)
        .expect("fixture swash font");
    let lparen_gid = swash_font.as_swash().charmap().map('(');
    let rparen_gid = swash_font.as_swash().charmap().map(')');
    assert_ne!(lparen_gid, 0);
    assert_ne!(rparen_gid, 0);
    assert_ne!(lparen_gid, rparen_gid);

    let fields = vec![
        Value::keyword("font-object"),
        Value::keyword("family"),
        Value::from_sym_id(neovm_core::emacs_core::intern::intern(
            &materialized.font.family,
        )),
        Value::keyword("weight"),
        Value::symbol("normal"),
        Value::keyword("slant"),
        Value::symbol("normal"),
        Value::keyword("size"),
        Value::fixnum(16),
    ];
    let font_obj = Value::make_font(FontObjectData::new(
        fields.into(),
        FontObjectMetrics {
            pixel_size: 16,
            height: 20,
            max_width: 10,
            ascent: 15,
            descent: 5,
            space_width: 10,
            average_width: 10,
        },
        NonZeroU32::new(16).unwrap(),
        None,
        materialized.font.identity.clone(),
    ));

    let shape_one = |svc: &mut FontMetricsService, ch: char, dir: Value| -> i64 {
        let header = Value::vector(vec![font_obj, Value::fixnum(ch as i64)]);
        let lglyph = Value::vector(vec![
            Value::fixnum(0),
            Value::fixnum(0),
            Value::fixnum(ch as i64),
            Value::fixnum(0),
            Value::fixnum(10),
            Value::fixnum(0),
            Value::fixnum(10),
            Value::fixnum(15),
            Value::fixnum(5),
            Value::NIL,
        ]);
        let mut gstring = Value::vector(vec![header, Value::NIL, lglyph, Value::NIL]);
        let outcome = svc.shape_gstring_through_font(&mut gstring, dir);
        assert_eq!(
            outcome,
            neovm_core::emacs_core::font::GstringShapeOutcome::Shaped(1)
        );
        let slots = gstring.as_vector_data().expect("shaped gstring");
        let glyph_val = slots.at(2);
        let glyph = glyph_val.as_vector_data().expect("lglyph 0");
        glyph.at(3).as_int().expect("glyph code")
    };

    let ltr_lparen = shape_one(&mut svc, '(', Value::symbol("L2R"));
    let rtl_lparen = shape_one(&mut svc, '(', Value::symbol("R2L"));
    let ltr_lparen_again = shape_one(&mut svc, '(', Value::symbol("L2R"));
    let ltr_rparen = shape_one(&mut svc, ')', Value::symbol("L2R"));

    assert_eq!(ltr_lparen, i64::from(lparen_gid), "L2R '(' must stay '('");
    assert_eq!(
        rtl_lparen,
        i64::from(rparen_gid),
        "R2L '(' must mirror to ')' during HarfBuzz shaping, not reuse L2R cache"
    );
    assert_eq!(
        ltr_lparen_again,
        i64::from(lparen_gid),
        "subsequent L2R '(' must not collide with R2L cache entry"
    );
    assert_eq!(ltr_rparen, i64::from(rparen_gid));
}

#[test]
fn shape_run_for_realized_face_honors_sub_one_logical_px_at_hidpi() {
    use neovm_core::emacs_core::fontset::{FontRescaleMatcher, FontRescaleRule, FontRescaleRules};
    use std::sync::Arc;

    let mut svc = make_svc();
    svc.set_device_scale(
        neomacs_display_protocol::geometry::DeviceScale::new(2.0).expect("valid device scale"),
    );
    let selection = RealizedFaceFontSelection::new("Monospace", 400, false, 1.0);
    let baseline = svc
        .materialized_font_for_realized_face_char('A', selection)
        .expect("baseline primary font");

    let rules = Arc::new(FontRescaleRules::new(vec![FontRescaleRule {
        matcher: FontRescaleMatcher::Pattern {
            bytes: baseline.font.family.as_bytes().to_vec(),
            multibyte: true,
        },
        ratio: 0.5,
    }]));
    svc.set_face_font_rescale_rules(rules);

    let observed = Arc::new(std::sync::Mutex::new(None));
    svc.shaper = Box::new(RecordingShapeCallShaper {
        observed: Arc::clone(&observed),
    });

    // 1.0 logical px * 2.0 device scale = 2 device px; * 0.5 rescale = 1 device px
    // = 0.5 logical px. Shaping and resolved-font publication must both use 0.5
    // logical px (1 device px) rather than clamping up to 1.0 logical px (2 device px).
    let run = svc.shape_run_for_realized_face_with_px("AV", selection);
    assert!(
        (run.shaped_px - 0.5).abs() < 0.01,
        "1px face rescaled 0.5x at 2x HiDPI must shape at 0.5 logical px (1 device px), got {}",
        run.shaped_px
    );
    let call = observed
        .lock()
        .unwrap()
        .clone()
        .expect("shaper must be called for AV");
    assert!(
        (call.font_size - 0.5).abs() < 0.01,
        "TextShaper must receive 0.5 logical px (1 device px), got {}",
        call.font_size
    );

    // Below 1x scale (0.5x) without any rescale rule: a 1.0 logical px font is
    // only 0.5 device px, so font opening, scalar ASCII measurement, shaping,
    // and resolved-font publication must ALL use 2.0 logical px (= 1.0 device px).
    let mut svc_low = make_svc();
    svc_low.set_device_scale(
        neomacs_display_protocol::geometry::DeviceScale::new(0.5).expect("valid sub-1x scale"),
    );
    let opened_low = svc_low
        .materialized_font_for_realized_face_char('A', selection)
        .expect("opened font at 0.5x scale");
    assert!(
        (opened_low.font.pixel_size - 2.0).abs() < 0.01,
        "opened font at 0.5x scale must enforce 1-device-pixel floor (2.0 logical px), got {}",
        opened_low.font.pixel_size
    );
    let measured_1px = svc_low.char_width_for_realized_face('A', selection);
    let measured_2px = svc_low.char_width_for_realized_face(
        'A',
        RealizedFaceFontSelection::new("Monospace", 400, false, 2.0),
    );
    assert!(
        (measured_1px - measured_2px).abs() < 0.01,
        "scalar ASCII measurement for 1px face at 0.5x scale ({measured_1px}) must match 2px logical floor ({measured_2px})"
    );
    let observed_low = Arc::new(std::sync::Mutex::new(None));
    svc_low.shaper = Box::new(RecordingShapeCallShaper {
        observed: Arc::clone(&observed_low),
    });
    let low_run = svc_low.shape_run_for_realized_face_with_px("AV", selection);
    assert!(
        (low_run.shaped_px - 2.0).abs() < 0.01,
        "1px face at 0.5x scale must clamp to 2.0 logical px (1 device px), got {}",
        low_run.shaped_px
    );
    let low_call = observed_low
        .lock()
        .unwrap()
        .clone()
        .expect("shaper must be called at 0.5x scale");
    assert!(
        (low_call.font_size - 2.0).abs() < 0.01,
        "TextShaper must receive 2.0 logical px (1 device px) at 0.5x scale, got {}",
        low_call.font_size
    );
}

#[test]
fn shape_gstring_through_font_shapes_active_glyph_slots_and_preserves_wider_to() {
    use neovm_core::Value;
    use neovm_value::tagged::header::{FontObjectData, FontObjectMetrics};
    use std::num::NonZeroU32;

    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let mut svc = make_svc();
    let materialized = svc
        .materialized_font_for_face("Monospace", 400, false, 16.0)
        .expect("fixture monospace font");
    let fields = vec![
        Value::keyword("font-object"),
        Value::keyword("family"),
        Value::from_sym_id(neovm_core::emacs_core::intern::intern(
            &materialized.font.family,
        )),
        Value::keyword("weight"),
        Value::symbol("normal"),
        Value::keyword("slant"),
        Value::symbol("normal"),
        Value::keyword("size"),
        Value::fixnum(16),
    ];
    let font_obj = Value::make_font(FontObjectData::new(
        fields.into(),
        FontObjectMetrics {
            pixel_size: 16,
            height: 20,
            max_width: 10,
            ascent: 15,
            descent: 5,
            space_width: 10,
            average_width: 10,
        },
        NonZeroU32::new(16).unwrap(),
        None,
        materialized.font.identity.clone(),
    ));

    let make_lglyph = |from: i64, to: i64, ch: char| {
        Value::vector(vec![
            Value::fixnum(from),
            Value::fixnum(to),
            Value::fixnum(ch as i64),
            Value::fixnum(0),
            Value::fixnum(10),
            Value::fixnum(0),
            Value::fixnum(10),
            Value::fixnum(15),
            Value::fixnum(5),
            Value::NIL,
        ])
    };

    // 1. GNU `hbfont_shape` (`src/hbfont.c:420-434, 568-571`) and `macfont_shape`
    //    (`src/macfont.m:3107-3135`) shape the active glyph slots up to the
    //    first `nil`, not `header[1..]`. When a Lisp composer such as
    //    `hebrew-shape-gstring` substitutes a precomposed character and
    //    shortens a 3-char header ("abc") to 2 active glyphs ("XY") with
    //    `LGLYPH_TO = 2`, shaping must produce 2 glyphs for 'X' and 'Y' and
    //    preserve `to = 2` on the final glyph.
    let header = Value::vector(vec![
        font_obj,
        Value::fixnum('a' as i64),
        Value::fixnum('b' as i64),
        Value::fixnum('c' as i64),
    ]);
    let mut rewritten = Value::vector(vec![
        header,
        Value::NIL,
        make_lglyph(0, 2, 'X'),
        make_lglyph(0, 2, 'Y'),
        Value::NIL,
        Value::NIL,
    ]);
    let outcome = svc.shape_gstring_through_font(&mut rewritten, Value::symbol("L2R"));
    assert_eq!(
        outcome,
        neovm_core::emacs_core::font::GstringShapeOutcome::Shaped(2),
        "must shape only the 2 active glyph slots, not the 3 header characters"
    );
    let slots = rewritten.as_vector_data().expect("rewritten gstring");
    let g0_val = slots.at(2);
    let g0 = g0_val.as_vector_data().expect("glyph 0");
    let g1_val = slots.at(3);
    let g1 = g1_val.as_vector_data().expect("glyph 1");
    assert_eq!(g0.at(0).as_int(), Some(0));
    assert_eq!(g0.at(1).as_int(), Some(0));
    assert_eq!(g0.at(2).as_int(), Some('X' as i64));
    assert_eq!(g1.at(0).as_int(), Some(1));
    assert_eq!(
        g1.at(1).as_int(),
        Some(2),
        "final shortened glyph must preserve wider LGLYPH_TO=2"
    );
    assert_eq!(g1.at(2).as_int(), Some('Y' as i64));

    // 2. Empty active glyph run (`slots[2] == nil`) must return NotShapable
    //    (GNU `if (!text_len) return Qnil;`), never falling back to header chars.
    let empty_header = Value::vector(vec![
        font_obj,
        Value::fixnum('a' as i64),
        Value::fixnum('b' as i64),
    ]);
    let mut empty = Value::vector(vec![empty_header, Value::NIL, Value::NIL, Value::NIL]);
    assert_eq!(
        svc.shape_gstring_through_font(&mut empty, Value::symbol("L2R")),
        neovm_core::emacs_core::font::GstringShapeOutcome::NotShapable,
        "empty active glyph run must return NotShapable like GNU hbfont_shape"
    );
}
