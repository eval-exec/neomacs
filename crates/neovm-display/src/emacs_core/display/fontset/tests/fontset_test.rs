use super::*;
use neovm_text::emacs_core::charset::{builtin_define_charset_internal, reset_charset_registry};
use neovm_value::intern::intern;

fn grave() -> neovm_text::emacs_core::coding::TextQuotingStyle {
    neovm_text::emacs_core::coding::TextQuotingStyle::Grave
}

// GNU mule-conf.el:1013-1017 defines this during Lisp loadup, after the
// five C charsets. Bare display fixtures must install that definition too;
// the unit runtime does not provide the upper-layer Lisp define-charset.
fn install_loadup_unicode_bmp() {
    let mut args = vec![Value::NIL; 17];
    args[0] = Value::symbol("unicode-bmp");
    args[1] = Value::fixnum(2);
    args[2] = Value::vector(vec![
        Value::fixnum(0),
        Value::fixnum(255),
        Value::fixnum(0),
        Value::fixnum(255),
    ]);
    args[11] = Value::fixnum(0);
    builtin_define_charset_internal(&args).expect("define loadup Unicode BMP charset");
}

fn registry_spec(name: &str) -> FontSpecEntry {
    FontSpecEntry::Font(StoredFontSpec {
        size: None,
        family: None,
        registry: Some(intern(name)),
        lang: None,
        weight: None,
        slant: None,
        width: None,
        otf: None,
        definition: None,
        ascii_match: Default::default(),
    })
}

/// GNU `check_fontset_name` (`src/fontset.c:1364-1391`): a string that is
/// neither a literal nor a pattern is an error, and a non-string (other than
/// `t`) is a `stringp` error.
#[test]
fn unknown_fontset_names_and_non_strings_signal() {
    crate::test_utils::init_test_tracing();
    reset_fontset_registry();
    assert!(
        resolve_fontset_name_arg(&Value::string("Nonexistent Font-12"), grave()).is_err(),
        "an unknown fontset name signals"
    );
    assert!(
        resolve_fontset_name_arg(&Value::symbol("fontset-default"), grave()).is_err(),
        "a symbol is not a fontset name, as GNU CHECK_STRING"
    );
    assert_eq!(
        resolve_fontset_name_arg(&Value::T, grave()).expect("t is the default fontset"),
        DEFAULT_FONTSET_NAME
    );
}

#[test]
fn font_spec_vector_keeps_pixel_and_point_sizes() {
    crate::test_utils::init_test_tracing();
    let pixels = parse_font_spec_entry(
        &crate::emacs_core::font::font_spec_from_pairs([
            (Value::keyword("family"), Value::string("Sarasa Mono SC")),
            (Value::keyword("size"), Value::fixnum(9)),
        ]),
        None,
    )
    .expect("pixel font spec");
    let FontSpecEntry::Font(spec) = pixels else {
        panic!("font-spec must produce a font spec entry");
    };
    assert_eq!(spec.size, Some(StoredFontSize::Pixels(9)));

    let points = parse_font_spec_entry(
        &crate::emacs_core::font::font_spec_from_pairs([
            (Value::keyword("size"), Value::make_float(9.0)),
            (Value::keyword("dpi"), Value::fixnum(96)),
        ]),
        None,
    )
    .expect("point font spec");
    let FontSpecEntry::Font(spec) = points else {
        panic!("font-spec must produce a font spec entry");
    };
    assert_eq!(
        spec.size,
        Some(StoredFontSize::Points {
            bits: 9.0_f64.to_bits(),
            dpi: Some(96),
        })
    );

    let absent = parse_font_spec_entry(
        &crate::emacs_core::font::font_spec_from_pairs([(
            Value::keyword("family"),
            Value::string("DejaVu Sans Mono"),
        )]),
        None,
    )
    .expect("unsized font spec");
    let FontSpecEntry::Font(spec) = absent else {
        panic!("font-spec must produce a font spec entry");
    };
    assert_eq!(spec.size, None);
}

#[test]
fn family_only_cjk_rule_is_a_rendering_candidate_without_a_registry() {
    crate::test_utils::init_test_tracing();
    reset_fontset_registry();
    reset_charset_registry();
    set_fontset_font(
        &Value::T,
        &Value::cons(Value::fixnum(0x2E80), Value::fixnum(0x9FFF)),
        &Value::string("LXGWWenKai Nerd Font"),
        None,
        None,
        None,
        Some(&Value::NIL),
    )
    .expect("install the family-only fontset rule");
    let entries = matching_entries_for_fontset(DEFAULT_FONTSET_NAME, '中');
    assert!(
        entries
            .iter()
            .any(|entry| matches!(entry, FontSpecEntry::Font(spec)
            if spec.family == Some(intern("LXGWWenKai Nerd Font")))),
        "a missing registry must not discard the configured CJK rendering candidate"
    );
}

#[test]
fn unmatched_family_font_spec_defaults_to_ascii_repertory_like_gnu() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    let empty_encoding_alist = Value::NIL;

    let entry = parse_font_spec_entry(
        &Value::string("JetBrainsMono Nerd Font"),
        Some(&empty_encoding_alist),
    )
    .expect("font spec");
    let FontSpecEntry::Font(spec) = entry else {
        panic!("family name must produce a font spec");
    };

    assert_eq!(
        spec.definition,
        Some(FontDefinitionMetadata {
            name: intern("-*-JetBrainsMono Nerd Font-*-*-*-*-*-*-*-*-*-*-*-*"),
            encoding: intern("ascii"),
            repertory: Some(FontRepertory::Charset(intern("ascii"))),
        }),
        "GNU find_font_encoding falls back to Qascii when no alist pattern matches"
    );
    assert!(spec.matches_char('A' as u32));
    assert!(
        !spec.matches_char(0xE6AD),
        "ASCII query metadata does not describe private-use glyph coverage"
    );
}

#[test]
fn font_encoding_entry_distinguishes_nil_and_explicit_repertory() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    install_loadup_unicode_bmp();
    let spec = StoredFontSpec {
        size: None,
        family: Some(intern("Fixture")),
        registry: None,
        lang: None,
        weight: None,
        slant: None,
        width: None,
        otf: None,
        definition: None,
        ascii_match: Default::default(),
    };

    let nil_repertory_entry = Value::list(vec![
        Value::string("Fixture-$"),
        Value::symbol("unicode-bmp"),
    ]);
    let nil_repertory_alist = Value::list(vec![nil_repertory_entry]);
    assert_eq!(
        resolve_font_definition(&spec, intern("test-font"), Some(&nil_repertory_alist)),
        FontDefinitionMetadata {
            name: intern("test-font"),
            encoding: intern("unicode-bmp"),
            repertory: None,
        },
        "(ENCODING) has GNU's explicit nil repertory"
    );

    let explicit_repertory_entry = Value::cons(
        Value::string("Fixture-$"),
        Value::cons(Value::symbol("unicode"), Value::symbol("unicode-bmp")),
    );
    let explicit_repertory_alist = Value::list(vec![explicit_repertory_entry]);
    assert_eq!(
        resolve_font_definition(&spec, intern("test-font"), Some(&explicit_repertory_alist)),
        FontDefinitionMetadata {
            name: intern("test-font"),
            encoding: intern("unicode"),
            repertory: Some(FontRepertory::Charset(intern("unicode-bmp"))),
        }
    );
}

#[test]
fn fontset_add_mode_accepts_gnu_append_prepend_symbols_and_keywords() {
    crate::test_utils::init_test_tracing();

    assert_eq!(
        FontsetAddMode::from_lisp_value(Some(&Value::symbol("append"))),
        FontsetAddMode::Append
    );
    assert_eq!(
        FontsetAddMode::from_lisp_value(Some(&Value::symbol(":append"))),
        FontsetAddMode::Append
    );
    assert_eq!(
        FontsetAddMode::from_lisp_value(Some(&Value::symbol("prepend"))),
        FontsetAddMode::Prepend
    );
    assert_eq!(
        FontsetAddMode::from_lisp_value(Some(&Value::symbol(":prepend"))),
        FontsetAddMode::Prepend
    );
}

#[test]
fn fontset_add_mode_treats_other_values_as_overwrite() {
    crate::test_utils::init_test_tracing();

    assert_eq!(
        FontsetAddMode::from_lisp_value(None),
        FontsetAddMode::Overwrite
    );
    assert_eq!(
        FontsetAddMode::from_lisp_value(Some(&Value::NIL)),
        FontsetAddMode::Overwrite
    );
    assert_eq!(
        FontsetAddMode::from_lisp_value(Some(&Value::T)),
        FontsetAddMode::Overwrite
    );
    assert_eq!(
        FontsetAddMode::from_lisp_value(Some(&Value::string("append"))),
        FontsetAddMode::Overwrite
    );
}

#[test]
fn overlapping_ranges_follow_char_table_semantics() {
    crate::test_utils::init_test_tracing();
    let mut data = FontsetData::default();
    data.update_target(
        FontsetTarget::Range(0x80, 0x10FFFF),
        registry_spec("iso8859-1"),
        FontsetAddMode::Overwrite,
    );
    data.update_target(
        FontsetTarget::Range(0x4E00, 0x9FFF),
        registry_spec("gb2312.1980-0"),
        FontsetAddMode::Overwrite,
    );

    assert_eq!(
        data.specific_entries_for_char('好' as u32),
        vec![registry_spec("gb2312.1980-0")]
    );
}

#[test]
fn partial_overlap_append_splits_ranges() {
    crate::test_utils::init_test_tracing();
    let mut data = FontsetData::default();
    data.update_target(
        FontsetTarget::Range(0x1000, 0x1005),
        registry_spec("base"),
        FontsetAddMode::Overwrite,
    );
    data.update_target(
        FontsetTarget::Range(0x1002, 0x1003),
        registry_spec("extra"),
        FontsetAddMode::Append,
    );

    assert_eq!(
        data.specific_entries_for_char(0x1001),
        vec![registry_spec("base")]
    );
    assert_eq!(
        data.specific_entries_for_char(0x1002),
        vec![registry_spec("base"), registry_spec("extra")]
    );
    assert_eq!(
        data.specific_entries_for_char(0x1004),
        vec![registry_spec("base")]
    );
}

#[test]
fn update_targets_batch_matches_single_target_updates() {
    crate::test_utils::init_test_tracing();
    let mut data1 = FontsetData::default();
    let mut data2 = FontsetData::default();

    // Initial base ranges
    let base_targets = vec![
        FontsetTarget::Range(0x1000, 0x1050),
        FontsetTarget::Range(0x2000, 0x2050),
        FontsetTarget::Range(0x3000, 0x3050),
    ];
    for t in &base_targets {
        data1.update_target(t.clone(), registry_spec("base"), FontsetAddMode::Overwrite);
    }
    data2.update_targets(
        base_targets.clone(),
        registry_spec("base"),
        FontsetAddMode::Overwrite,
    );

    // Apply multiple overlapping and new ranges with Append
    let update_targets = vec![
        FontsetTarget::Range(0x1020, 0x1040), // partial overlap
        FontsetTarget::Range(0x1045, 0x1060), // partial overlap extending past end
        FontsetTarget::Range(0x2000, 0x2050), // exact overlap
        FontsetTarget::Range(0x2500, 0x2550), // disjoint new range
        FontsetTarget::Range(0x3010, 0x3020), // sub-range
    ];

    for t in &update_targets {
        data1.update_target(t.clone(), registry_spec("extra"), FontsetAddMode::Append);
    }
    data2.update_targets(
        update_targets,
        registry_spec("extra"),
        FontsetAddMode::Append,
    );

    // Verify both produce identical entries across sampled points
    let probe_points = [
        0x1000, 0x1019, 0x1020, 0x1030, 0x1040, 0x1041, 0x1045, 0x1050, 0x1055, 0x1060, 0x1061,
        0x2000, 0x2025, 0x2050, 0x2051, 0x2500, 0x2525, 0x2550, 0x2551, 0x3000, 0x3009, 0x3010,
        0x3015, 0x3020, 0x3021, 0x3050,
    ];

    for &cp in &probe_points {
        assert_eq!(
            data1.specific_entries_for_char(cp),
            data2.specific_entries_for_char(cp),
            "Mismatch at codepoint {cp:#x}"
        );
    }
}

#[test]
fn update_targets_batch_large_fragmented_ranges() {
    crate::test_utils::init_test_tracing();
    let mut data = FontsetData::default();
    // Simulate 4,000 non-contiguous ranges (like japanese-jisx0208)
    let targets: Vec<FontsetTarget> = (0..4000)
        .map(|i| FontsetTarget::Range(i * 10, i * 10 + 5))
        .collect();

    data.update_targets(targets, registry_spec("cjk"), FontsetAddMode::Overwrite);

    assert_eq!(
        data.specific_entries_for_char(25 * 10 + 2),
        vec![registry_spec("cjk")]
    );
    assert_eq!(data.specific_entries_for_char(25 * 10 + 7), Vec::new());
}

/// Both fontsets give every code point in `0..=last` the same entries, and
/// they share one fallback chain.
fn assert_same_fontset_lookup(sequential: &FontsetData, batched: &FontsetData, last: u32) {
    for code in 0..=last {
        assert_eq!(
            sequential.specific_entries_for_char(code),
            batched.specific_entries_for_char(code),
            "specific entries differ at {code:#x}"
        );
    }
    assert_eq!(
        sequential
            .fallback
            .as_ref()
            .map(|entries| entries.to_original_entries()),
        batched
            .fallback
            .as_ref()
            .map(|entries| entries.to_original_entries()),
        "fallback entries differ"
    );
}

fn apply_one_target_at_a_time(
    data: &mut FontsetData,
    targets: &[FontsetTarget],
    entry: &FontSpecEntry,
    add: FontsetAddMode,
) {
    for target in targets {
        data.update_target(target.clone(), entry.clone(), add);
    }
}

#[test]
fn update_targets_batch_merges_unsorted_overlapping_and_adjacent_overwrites() {
    crate::test_utils::init_test_tracing();
    let mut sequential = FontsetData::default();
    sequential.update_target(
        FontsetTarget::Range(0x20, 0x60),
        registry_spec("base"),
        FontsetAddMode::Overwrite,
    );
    let mut batched = sequential.clone();
    // Unsorted; 0x40..=0x4F touches 0x50..=0x58 and 0x45..=0x55 overlaps both.
    let targets = vec![
        FontsetTarget::Range(0x50, 0x58),
        FontsetTarget::Range(0x10, 0x12),
        FontsetTarget::Range(0x40, 0x4F),
        FontsetTarget::Range(0x45, 0x55),
    ];
    apply_one_target_at_a_time(
        &mut sequential,
        &targets,
        &registry_spec("new"),
        FontsetAddMode::Overwrite,
    );
    batched.update_targets(targets, registry_spec("new"), FontsetAddMode::Overwrite);

    let new = vec![registry_spec("new")];
    let base = vec![registry_spec("base")];
    for (code, expected) in [
        (0x0F, Vec::new()),
        (0x10, new.clone()),
        (0x12, new.clone()),
        (0x13, Vec::new()),
        (0x20, base.clone()),
        (0x3F, base.clone()),
        (0x40, new.clone()),
        (0x4F, new.clone()),
        (0x50, new.clone()),
        (0x58, new.clone()),
        (0x59, base.clone()),
        (0x60, base),
        (0x61, Vec::new()),
    ] {
        assert_eq!(
            batched.specific_entries_for_char(code),
            expected,
            "{code:#x}"
        );
    }
    assert_same_fontset_lookup(&sequential, &batched, 0x80);
}

/// GNU `set-fontset-font` calls `fontset_add` once per target range, so a
/// character two targets cover gets an `append`ed or `prepend`ed font twice.
#[test]
fn update_targets_batch_repeats_append_and_prepend_for_overlapping_targets() {
    crate::test_utils::init_test_tracing();
    let base = registry_spec("base");
    let extra = registry_spec("extra");
    for (add, twice) in [
        (
            FontsetAddMode::Append,
            vec![base.clone(), extra.clone(), extra.clone()],
        ),
        (
            FontsetAddMode::Prepend,
            vec![extra.clone(), extra.clone(), base.clone()],
        ),
    ] {
        let once = match add {
            FontsetAddMode::Append => vec![base.clone(), extra.clone()],
            FontsetAddMode::Prepend => vec![extra.clone(), base.clone()],
            FontsetAddMode::Overwrite => unreachable!("only the accumulating modes"),
        };
        let mut sequential = FontsetData::default();
        sequential.update_target(
            FontsetTarget::Range(0x40, 0x60),
            base.clone(),
            FontsetAddMode::Overwrite,
        );
        let mut batched = sequential.clone();
        let targets = vec![
            FontsetTarget::Range(0x4C, 0x58),
            FontsetTarget::Range(0x48, 0x50),
        ];
        apply_one_target_at_a_time(&mut sequential, &targets, &extra, add);
        batched.update_targets(targets, extra.clone(), add);

        for (code, expected) in [
            (0x47, vec![base.clone()]),
            (0x48, once.clone()),
            (0x4B, once.clone()),
            (0x4C, twice.clone()),
            (0x50, twice.clone()),
            (0x51, once.clone()),
            (0x58, once.clone()),
            (0x59, vec![base.clone()]),
        ] {
            assert_eq!(
                batched.specific_entries_for_char(code),
                expected,
                "{add:?} at {code:#x}"
            );
        }
        assert_same_fontset_lookup(&sequential, &batched, 0x80);
    }
}

/// A fixed linear congruential sequence keeps every generated case reproducible.
struct CaseSequence(u64);

impl CaseSequence {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % bound
    }

    fn pick<T: Clone>(&mut self, items: &[T]) -> T {
        items[self.below(items.len() as u64) as usize].clone()
    }

    /// `count` targets over `0..=last`, mostly short ranges that often
    /// overlap or touch, now and then the fallback.
    fn targets(&mut self, count: u64, last: u32) -> Vec<FontsetTarget> {
        (0..count)
            .map(|_| {
                if self.below(10) == 0 {
                    FontsetTarget::Fallback
                } else {
                    let from = self.below(u64::from(last) + 1) as u32;
                    let to = (from + self.below(24) as u32).min(last);
                    FontsetTarget::Range(from, to)
                }
            })
            .collect()
    }
}

/// The batch is only a faster spelling of one `update_target` per target,
/// whatever the targets' order, overlap, adjacency, or mode.
#[test]
fn update_targets_batch_matches_one_target_at_a_time_for_generated_targets() {
    crate::test_utils::init_test_tracing();
    let modes = [
        FontsetAddMode::Overwrite,
        FontsetAddMode::Append,
        FontsetAddMode::Prepend,
    ];
    let entries = [
        registry_spec("a"),
        registry_spec("b"),
        registry_spec("c"),
        FontSpecEntry::ExplicitNone,
    ];
    let last = 0x7F;
    let mut sequence = CaseSequence(0x808);
    for case in 0..300 {
        let mut sequential = FontsetData::default();
        let mut batched = FontsetData::default();
        for _ in 0..sequence.below(5) {
            let count = 1 + sequence.below(4);
            let targets = sequence.targets(count, last);
            let entry = sequence.pick(&entries);
            let add = sequence.pick(&modes);
            apply_one_target_at_a_time(&mut sequential, &targets, &entry, add);
            apply_one_target_at_a_time(&mut batched, &targets, &entry, add);
        }
        let count = 1 + sequence.below(8);
        let targets = sequence.targets(count, last);
        let entry = sequence.pick(&entries);
        let add = sequence.pick(&modes);
        apply_one_target_at_a_time(&mut sequential, &targets, &entry, add);
        batched.update_targets(targets.clone(), entry, add);
        for code in 0..=last {
            assert_eq!(
                sequential.specific_entries_for_char(code),
                batched.specific_entries_for_char(code),
                "case {case}: {add:?} {targets:?} differs at {code:#x}"
            );
        }
        assert_same_fontset_lookup(&sequential, &batched, last);
    }
}

#[test]
fn fallback_entries_append_after_specific_entries() {
    crate::test_utils::init_test_tracing();
    let mut data = FontsetData::default();
    data.update_target(
        FontsetTarget::Range(0x4E00, 0x9FFF),
        registry_spec("gb2312.1980-0"),
        FontsetAddMode::Overwrite,
    );
    data.update_target(
        FontsetTarget::Fallback,
        registry_spec("iso10646-1"),
        FontsetAddMode::Append,
    );

    assert_eq!(
        data.entries_for_char('好' as u32, FontsetLookupPurpose::Patterns),
        vec![registry_spec("gb2312.1980-0"), registry_spec("iso10646-1")]
    );
}

#[test]
fn encoding_charset_filters_informational_patterns() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    install_loadup_unicode_bmp();
    let mut data = FontsetData::default();
    data.update_target(
        FontsetTarget::Range(0x80, 0x10FFFF),
        FontSpecEntry::Font(StoredFontSpec {
            size: None,
            family: None,
            registry: Some(intern("iso8859-1")),
            lang: None,
            weight: None,
            slant: None,
            width: None,
            otf: None,
            definition: Some(FontDefinitionMetadata {
                name: intern("test-font"),
                encoding: intern("iso-8859-1"),
                repertory: Some(FontRepertory::Charset(intern("iso-8859-1"))),
            }),
            ascii_match: Default::default(),
        }),
        FontsetAddMode::Append,
    );
    data.update_target(
        FontsetTarget::Range(0x80, 0x10FFFF),
        FontSpecEntry::Font(StoredFontSpec {
            size: None,
            family: None,
            registry: Some(intern("iso10646-1")),
            lang: None,
            weight: None,
            slant: None,
            width: None,
            otf: None,
            definition: Some(FontDefinitionMetadata {
                name: intern("test-font"),
                encoding: intern("unicode-bmp"),
                repertory: Some(FontRepertory::Charset(intern("unicode-bmp"))),
            }),
            ascii_match: Default::default(),
        }),
        FontsetAddMode::Append,
    );

    let registries: Vec<_> = data
        .entries_for_char('好' as u32, FontsetLookupPurpose::Patterns)
        .into_iter()
        .filter_map(|entry| match entry {
            FontSpecEntry::Font(spec) => spec.registry.map(|sym| resolve_sym(sym).to_string()),
            FontSpecEntry::ExplicitNone => None,
        })
        .collect();

    assert_eq!(registries, vec!["iso10646-1".to_string()]);
}

#[test]
fn encoding_subset_charset_filters_informational_patterns() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();
    install_loadup_unicode_bmp();

    let mut parent_args = vec![Value::NIL; 17];
    parent_args[0] = Value::symbol("latin-iso8859-2-test");
    parent_args[1] = Value::fixnum(1);
    parent_args[2] = Value::vector(vec![Value::fixnum(0), Value::fixnum(255)]);
    parent_args[8] = Value::T;
    parent_args[12] = Value::string("8859-2");
    builtin_define_charset_internal(&parent_args).unwrap();

    let mut subset_args = vec![Value::NIL; 17];
    subset_args[0] = Value::symbol("iso-8859-2-test");
    subset_args[1] = Value::fixnum(1);
    subset_args[2] = Value::vector(vec![Value::fixnum(32), Value::fixnum(127)]);
    subset_args[13] = Value::list(vec![
        Value::symbol("latin-iso8859-2-test"),
        Value::fixnum(160),
        Value::fixnum(255),
        Value::fixnum(-128),
    ]);
    builtin_define_charset_internal(&subset_args).unwrap();

    let mut data = FontsetData::default();
    data.update_target(
        FontsetTarget::Range(0x80, 0x10FFFF),
        FontSpecEntry::Font(StoredFontSpec {
            size: None,
            family: None,
            registry: Some(intern("iso8859-2")),
            lang: None,
            weight: None,
            slant: None,
            width: None,
            otf: None,
            definition: Some(FontDefinitionMetadata {
                name: intern("test-font"),
                encoding: intern("iso-8859-2-test"),
                repertory: Some(FontRepertory::Charset(intern("iso-8859-2-test"))),
            }),
            ascii_match: Default::default(),
        }),
        FontsetAddMode::Append,
    );
    data.update_target(
        FontsetTarget::Range(0x80, 0x10FFFF),
        FontSpecEntry::Font(StoredFontSpec {
            size: None,
            family: None,
            registry: Some(intern("iso10646-1")),
            lang: None,
            weight: None,
            slant: None,
            width: None,
            otf: None,
            definition: Some(FontDefinitionMetadata {
                name: intern("test-font"),
                encoding: intern("unicode-bmp"),
                repertory: Some(FontRepertory::Charset(intern("unicode-bmp"))),
            }),
            ascii_match: Default::default(),
        }),
        FontsetAddMode::Append,
    );

    let registries: Vec<_> = data
        .entries_for_char('好' as u32, FontsetLookupPurpose::Patterns)
        .into_iter()
        .filter_map(|entry| match entry {
            FontSpecEntry::Font(spec) => spec.registry.map(|sym| resolve_sym(sym).to_string()),
            FontSpecEntry::ExplicitNone => None,
        })
        .collect();

    assert_eq!(registries, vec!["iso10646-1".to_string()]);
}

#[test]
fn repertory_target_ranges_support_subset_charsets() {
    crate::test_utils::init_test_tracing();
    reset_charset_registry();

    let mut parent_args = vec![Value::NIL; 17];
    parent_args[0] = Value::symbol("latin-iso8859-2-test");
    parent_args[1] = Value::fixnum(1);
    parent_args[2] = Value::vector(vec![Value::fixnum(0), Value::fixnum(255)]);
    parent_args[8] = Value::T;
    parent_args[12] = Value::string("8859-2");
    builtin_define_charset_internal(&parent_args).unwrap();

    let mut subset_args = vec![Value::NIL; 17];
    subset_args[0] = Value::symbol("iso-8859-2-test");
    subset_args[1] = Value::fixnum(1);
    subset_args[2] = Value::vector(vec![Value::fixnum(32), Value::fixnum(127)]);
    subset_args[13] = Value::list(vec![
        Value::symbol("latin-iso8859-2-test"),
        Value::fixnum(160),
        Value::fixnum(255),
        Value::fixnum(-128),
    ]);
    builtin_define_charset_internal(&subset_args).unwrap();

    let ranges = neovm_text::emacs_core::charset::charset_target_ranges("iso-8859-2-test")
        .expect("subset charset ranges");
    assert!(
        ranges
            .iter()
            .any(|(from, to)| *from <= 0x00A0 && 0x00A0 <= *to)
    );
    assert!(
        ranges
            .iter()
            .any(|(from, to)| *from <= 0x017D && 0x017D <= *to)
    );
}

#[test]
fn parse_font_spec_entry_preserves_raw_unibyte_string_names() {
    crate::test_utils::init_test_tracing();
    let raw = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
        0xFF,
    ]));
    let entry = parse_font_spec_entry(&raw, None).expect("parse raw font spec");
    match entry {
        FontSpecEntry::Font(spec) => {
            // Issue #131: the family is interned faithfully, so its symbol name
            // keeps the raw byte (0xFF) instead of the PUA-sentinel storage form.
            let family = spec.family.expect("family symbol");
            assert_eq!(
                neovm_value::intern::resolve_sym_lisp_string(family).as_bytes(),
                &[0xFF]
            );
            assert_eq!(spec.registry, None);
        }
        FontSpecEntry::ExplicitNone => panic!("expected font entry"),
    }
}

#[test]
fn registry_storage_uses_property_free_spellings_for_names_and_aliases() {
    crate::test_utils::init_test_tracing();
    let mut registry = FontsetRegistry::with_defaults();
    let name = fontset_name_spelling("-*-fixed-medium-r-normal-*-16-*-*-*-*-*-fontset-unit");
    let alias = fontset_name_spelling("fontset-unit");
    let registered = registry.register_fontset(name.clone(), Some(alias.clone()));

    assert!(registry.fontsets.contains_key(&name));
    assert_eq!(registry.alias_to_name.get(&alias), Some(&name));
    assert!(
        registry
            .ordered_names
            .iter()
            .any(|candidate| candidate == &name)
    );
    assert_eq!(registered, name);

    let listed = list_to_vec(&registry.list_value());
    assert!(listed.contains(&Value::heap_string(name.to_lisp_string())));

    let alias_alist = list_to_vec(&registry.alias_alist_value());
    assert!(alias_alist.contains(&Value::cons(
        Value::heap_string(name.to_lisp_string()),
        Value::heap_string(alias.to_lisp_string())
    )));
}

#[test]
fn registry_spellings_preserve_non_ascii_and_string_byte_modes() {
    crate::test_utils::init_test_tracing();
    let mut registry = FontsetRegistry::with_defaults();
    let unicode = fontset_name_spelling("fontset-字-é");
    let raw = FontNameSpelling::from(&LispString::from_unibyte(vec![0xff, b'A']));
    let multibyte_ascii = fontset_name_spelling("fontset-ascii");
    let unibyte_ascii =
        FontNameSpelling::from(&LispString::from_unibyte(b"fontset-ascii".to_vec()));

    registry.register_fontset(unicode.clone(), Some(raw.clone()));
    registry.register_fontset(multibyte_ascii.clone(), None);
    registry.register_fontset(unibyte_ascii.clone(), None);
    assert_eq!(registry.alias_to_name.get(&raw), Some(&unicode));
    assert_ne!(multibyte_ascii, unibyte_ascii);
    assert!(registry.fontsets.contains_key(&multibyte_ascii));
    assert!(registry.fontsets.contains_key(&unibyte_ascii));

    let names = list_to_vec(&registry.list_value());
    for spelling in [&unicode, &multibyte_ascii, &unibyte_ascii] {
        let expected = spelling.to_lisp_string();
        assert!(
            names
                .iter()
                .any(|name| name.as_lisp_string() == Some(&expected))
        );
    }
    let aliases = list_to_vec(&registry.alias_alist_value());
    let alias = aliases
        .iter()
        .find(|pair| pair.cons_car().as_lisp_string() == Some(&unicode.to_lisp_string()))
        .unwrap()
        .cons_cdr();
    let alias = alias.as_lisp_string().unwrap();
    assert_eq!(alias.as_bytes(), &[0xff, b'A']);
    assert!(!alias.is_multibyte());
    assert!(!alias.has_intervals());
}

#[test]
fn snapshot_fontset_registry_preserves_lisp_string_names() {
    crate::test_utils::init_test_tracing();
    reset_fontset_registry();

    let custom_name = fontset_name_lisp_string("fontset-snapshot");
    let custom_alias = fontset_name_lisp_string("fontset-snapshot-alias");
    restore_fontset_registry(FontsetRegistrySnapshot {
        ordered_names: vec![
            fontset_name_lisp_string(DEFAULT_FONTSET_NAME),
            custom_name.clone(),
        ],
        alias_to_name: vec![
            (
                fontset_name_lisp_string(DEFAULT_FONTSET_ALIAS),
                fontset_name_lisp_string(DEFAULT_FONTSET_NAME),
            ),
            (custom_alias.clone(), custom_name.clone()),
        ],
        fontsets: vec![
            (
                fontset_name_lisp_string(DEFAULT_FONTSET_NAME),
                FontsetDataSnapshot::default(),
            ),
            (custom_name.clone(), FontsetDataSnapshot::default()),
        ],
        generation: 7,
    });

    let snapshot = snapshot_fontset_registry();
    assert_eq!(
        snapshot.ordered_names,
        vec![
            fontset_name_lisp_string(DEFAULT_FONTSET_NAME),
            custom_name.clone(),
        ]
    );
    assert!(
        snapshot
            .alias_to_name
            .contains(&(custom_alias.clone(), custom_name.clone()))
    );
    assert!(
        snapshot
            .fontsets
            .iter()
            .any(|(name, _)| name == &custom_name)
    );
}

#[test]
fn fontset_registry_pdump_uses_lisp_string_names_and_loads_legacy_strings() {
    crate::test_utils::init_test_tracing();
    let _unit = crate::test_utils::unit_context();
    reset_fontset_registry();

    let fresh_name = fontset_name_lisp_string("fontset-pdump");
    let fresh_alias = fontset_name_lisp_string("fontset-pdump-alias");
    restore_fontset_registry(FontsetRegistrySnapshot {
        ordered_names: vec![
            fontset_name_lisp_string(DEFAULT_FONTSET_NAME),
            fresh_name.clone(),
        ],
        alias_to_name: vec![
            (
                fontset_name_lisp_string(DEFAULT_FONTSET_ALIAS),
                fontset_name_lisp_string(DEFAULT_FONTSET_NAME),
            ),
            (fresh_alias.clone(), fresh_name.clone()),
        ],
        fontsets: vec![
            (
                fontset_name_lisp_string(DEFAULT_FONTSET_NAME),
                FontsetDataSnapshot::default(),
            ),
            (fresh_name.clone(), FontsetDataSnapshot::default()),
        ],
        generation: 9,
    });

    let dumped = neovm_eval::emacs_core::pdump::convert::dump_fontset_registry();
    assert!(dumped.ordered_names.is_empty());
    assert!(dumped.alias_to_name.is_empty());
    assert!(dumped.fontsets.is_empty());
    assert!(
        dumped
            .ordered_names_lisp
            .iter()
            .any(|name| { name.data == fresh_name.as_bytes() && name.size == fresh_name.schars() })
    );
    assert!(dumped.alias_to_name_lisp.iter().any(|(alias, name)| {
        alias.data == fresh_alias.as_bytes() && name.data == fresh_name.as_bytes()
    }));
    assert!(dumped.fontsets_lisp.iter().any(|(name, _)| {
        name.data == fresh_name.as_bytes() && name.size == fresh_name.schars()
    }));

    reset_fontset_registry();
    let legacy_name = "fontset-legacy".to_string();
    let legacy_alias = "fontset-legacy-alias".to_string();
    let legacy_dump = neovm_eval::emacs_core::pdump::types::DumpFontsetRegistry {
        ordered_names_lisp: Vec::new(),
        alias_to_name_lisp: Vec::new(),
        fontsets_lisp: Vec::new(),
        ordered_names: vec![DEFAULT_FONTSET_NAME.to_string(), legacy_name.clone()],
        alias_to_name: vec![
            (
                DEFAULT_FONTSET_ALIAS.to_string(),
                DEFAULT_FONTSET_NAME.to_string(),
            ),
            (legacy_alias.clone(), legacy_name.clone()),
        ],
        fontsets: vec![
            (
                DEFAULT_FONTSET_NAME.to_string(),
                neovm_eval::emacs_core::pdump::types::DumpFontsetData {
                    ranges: Vec::new(),
                    fallback: None,
                    ascii: None,
                },
            ),
            (
                legacy_name.clone(),
                neovm_eval::emacs_core::pdump::types::DumpFontsetData {
                    ranges: Vec::new(),
                    fallback: None,
                    ascii: None,
                },
            ),
        ],
        generation: 11,
    };
    neovm_eval::test_support::authority::load_fontset_registry_for_test(&legacy_dump);

    let restored = snapshot_fontset_registry();
    let legacy_name_lisp = fontset_name_lisp_string(&legacy_name);
    let legacy_alias_lisp = fontset_name_lisp_string(&legacy_alias);
    assert!(restored.ordered_names.contains(&legacy_name_lisp));
    assert!(
        restored
            .alias_to_name
            .contains(&(legacy_alias_lisp, legacy_name_lisp.clone()))
    );
    assert!(
        restored
            .fontsets
            .iter()
            .any(|(name, _)| name == &legacy_name_lisp)
    );
}

#[test]
fn fontset_registry_pdump_uses_symbol_identity_for_charset_repertories() {
    crate::test_utils::init_test_tracing();
    let _unit = crate::test_utils::unit_context();
    reset_fontset_registry();

    let repertory_sym = intern("unicode-bmp");
    let family_sym = intern("fixed");
    let registry_sym = intern("iso10646-1");
    let lang_sym = intern("ja");
    restore_fontset_registry(FontsetRegistrySnapshot {
        ordered_names: vec![fontset_name_lisp_string(DEFAULT_FONTSET_NAME)],
        alias_to_name: vec![(
            fontset_name_lisp_string(DEFAULT_FONTSET_ALIAS),
            fontset_name_lisp_string(DEFAULT_FONTSET_NAME),
        )],
        fontsets: vec![(
            fontset_name_lisp_string(DEFAULT_FONTSET_NAME),
            FontsetDataSnapshot {
                ranges: vec![FontsetRangeEntrySnapshot {
                    from: 0x80,
                    to: 0x10FFFF,
                    entries: vec![FontSpecEntry::Font(StoredFontSpec {
                        size: None,
                        family: Some(family_sym),
                        registry: Some(registry_sym),
                        lang: Some(lang_sym),
                        weight: None,
                        slant: None,
                        width: None,
                        otf: None,
                        definition: Some(FontDefinitionMetadata {
                            name: intern("test-font"),
                            encoding: repertory_sym,
                            repertory: Some(FontRepertory::Charset(repertory_sym)),
                        }),
                        ascii_match: Default::default(),
                    })],
                }],
                fallback: None,
                ascii: None,
            },
        )],
        generation: 13,
    });

    let dumped = neovm_eval::emacs_core::pdump::convert::dump_fontset_registry();
    let spec = dumped
        .fontsets_lisp
        .iter()
        .find(|(name, _)| name.data == DEFAULT_FONTSET_NAME.as_bytes())
        .and_then(|(_, data)| data.ranges.first())
        .and_then(|range| range.entries.first())
        .and_then(|entry| match entry {
            neovm_eval::emacs_core::pdump::types::DumpFontSpecEntry::Font(spec) => Some(spec),
            neovm_eval::emacs_core::pdump::types::DumpFontSpecEntry::ExplicitNone => None,
        })
        .expect("dumped font spec");

    assert!(matches!(
        spec.definition.as_ref().expect("dumped definition").repertory.as_ref().expect("dumped repertory"),
        neovm_eval::emacs_core::pdump::types::DumpFontRepertory::CharsetSym(sym)
            if sym.0 == repertory_sym.to_raw()
    ));
    assert_eq!(
        spec.family_sym,
        Some(neovm_eval::emacs_core::pdump::types::DumpSymId(
            family_sym.to_raw()
        ))
    );
    assert_eq!(
        spec.registry_sym,
        Some(neovm_eval::emacs_core::pdump::types::DumpSymId(
            registry_sym.to_raw()
        ))
    );
    assert_eq!(
        spec.lang_sym,
        Some(neovm_eval::emacs_core::pdump::types::DumpSymId(
            lang_sym.to_raw()
        ))
    );
    assert!(spec.family.is_none());
    assert!(spec.registry.is_none());
    assert!(spec.lang.is_none());
}

#[test]
fn resolve_fontset_name_follows_check_fontset_name() {
    crate::test_utils::init_test_tracing();
    reset_fontset_registry();
    // `t` is the default fontset (GNU `check_fontset_name`).
    assert_eq!(
        resolve_fontset_name_arg(&Value::T, grave()).unwrap(),
        DEFAULT_FONTSET_NAME
    );
    // `nil` reaches the resolver only from a direct Rust call; the Lisp path
    // rewrites it to the frame fontset first and a non-GUI frame signals.
    assert_eq!(
        resolve_fontset_name_arg(&Value::NIL, grave()).unwrap(),
        DEFAULT_FONTSET_NAME
    );
    // A plain font name is not a fontset. Without the alias
    // `fontset_from_font` records for the frame font's XLFD, GNU's
    // `check_fontset_name` signals; the issue #177 idiom resolves through
    // that alias (the startup alias rows cover it).
    let font_name = Value::string("-*-hack-regular-normal-*-*-27-*-*-*-*-*-*-*");
    assert!(resolve_fontset_name_arg(&font_name, grave()).is_err());
    // A `-...-fontset-NAME` spelling is not special either.
    assert!(
        resolve_fontset_name_arg(
            &Value::string("-*-*-*-*-*-*-*-*-*-*-*-*-fontset-mine"),
            grave()
        )
        .is_err()
    );
}

fn registry_names(entries: &[FontSpecEntry]) -> Vec<String> {
    entries
        .iter()
        .map(|entry| match entry {
            FontSpecEntry::Font(spec) => spec.registry.map_or_else(String::new, |sym| {
                neovm_value::intern::resolve_sym(sym).to_owned()
            }),
            FontSpecEntry::ExplicitNone => "none".to_owned(),
        })
        .collect()
}

/// GNU's `reorder_font_vector`: rendering tries the entry whose encoding
/// comes first among the preferred charsets, whatever the definition order,
/// and follows each `set-charset-priority`.  `fontset-font` still reports the
/// definition order.
#[test]
fn rendering_tries_fontset_entries_in_charset_priority_order() {
    crate::test_utils::init_test_tracing();
    reset_fontset_registry();
    reset_charset_registry();
    install_loadup_unicode_bmp();
    let encodings = Value::list(vec![
        Value::cons(Value::string("iso8859-1"), Value::symbol("iso-8859-1")),
        Value::cons(Value::string("iso10646-1"), Value::symbol("unicode-bmp")),
    ]);
    for registry in ["iso8859-1", "iso10646-1"] {
        set_fontset_font(
            &Value::T,
            &Value::fixnum('é' as i64),
            &Value::cons(Value::NIL, Value::string(registry)),
            Some(&Value::symbol("append")),
            None,
            None,
            Some(&encodings),
        )
        .expect("install a registry entry");
    }
    let set_priority = |charset: &'static str| {
        neovm_text::test_support::authority::set_charset_priority_for_test(vec![Value::symbol(
            charset,
        )])
        .expect("set-charset-priority");
    };
    let rendering = || registry_names(&matching_entries_for_char('é'));

    let before = fontset_generation();
    set_priority("unicode-bmp");
    assert_ne!(
        fontset_generation(),
        before,
        "cached lookups must be redone"
    );
    assert_eq!(rendering(), ["iso10646-1", "iso8859-1"]);

    set_priority("iso-8859-1");
    assert_eq!(rendering(), ["iso8859-1", "iso10646-1"]);

    set_priority("unicode-bmp");
    let patterns = registry().read().unwrap().matching_entries_for_char(
        &fontset_name_spelling(DEFAULT_FONTSET_NAME),
        'é',
        FontsetLookupPurpose::Patterns,
    );
    assert_eq!(registry_names(&patterns), ["iso8859-1", "iso10646-1"]);
}

/// GNU compares charset ids, so an encoding written as a charset alias in
/// `font-encoding-alist` ranks like the charset it names.
#[test]
fn an_encoding_spelled_as_a_charset_alias_ranks_like_its_charset() {
    crate::test_utils::init_test_tracing();
    reset_fontset_registry();
    reset_charset_registry();
    install_loadup_unicode_bmp();
    neovm_text::test_support::authority::define_charset_alias_for_test(vec![
        Value::symbol("neomacs-test-bmp"),
        Value::symbol("unicode-bmp"),
    ])
    .expect("define-charset-alias");
    let encodings = Value::list(vec![
        Value::cons(Value::string("iso8859-1"), Value::symbol("iso-8859-1")),
        Value::cons(
            Value::string("iso10646-1"),
            Value::symbol("neomacs-test-bmp"),
        ),
    ]);
    for registry in ["iso8859-1", "iso10646-1"] {
        set_fontset_font(
            &Value::T,
            &Value::fixnum('é' as i64),
            &Value::cons(Value::NIL, Value::string(registry)),
            Some(&Value::symbol("append")),
            None,
            None,
            Some(&encodings),
        )
        .expect("install a registry entry");
    }
    neovm_text::test_support::authority::set_charset_priority_for_test(vec![Value::symbol(
        "unicode-bmp",
    )])
    .expect("set-charset-priority");
    assert_eq!(
        registry_names(&matching_entries_for_char('é')),
        ["iso10646-1", "iso8859-1"]
    );

    // Re-pointing the alias later does not change the defined entry.
    neovm_text::test_support::authority::define_charset_alias_for_test(vec![
        Value::symbol("neomacs-test-bmp"),
        Value::symbol("iso-8859-1"),
    ])
    .expect("re-point the alias");
    // With the alias resolved at lookup time, the entry would now be
    // `iso-8859-1`, as non-preferred as the other, and keep definition order.
    neovm_text::test_support::authority::set_charset_priority_for_test(vec![Value::symbol(
        "unicode-bmp",
    )])
    .expect("set-charset-priority");
    assert_eq!(
        registry_names(&matching_entries_for_char('é')),
        ["iso10646-1", "iso8859-1"]
    );
}

/// A context that is created (or a registry that is reset) does not replace
/// the order published by `set-charset-priority`; only a priority change does.
#[test]
fn resetting_a_charset_registry_keeps_the_published_order() {
    crate::test_utils::init_test_tracing();
    reset_fontset_registry();
    reset_charset_registry();
    install_loadup_unicode_bmp();
    let encodings = Value::list(vec![
        Value::cons(Value::string("iso8859-1"), Value::symbol("iso-8859-1")),
        Value::cons(Value::string("iso10646-1"), Value::symbol("unicode-bmp")),
    ]);
    for registry in ["iso8859-1", "iso10646-1"] {
        set_fontset_font(
            &Value::T,
            &Value::fixnum('é' as i64),
            &Value::cons(Value::NIL, Value::string(registry)),
            Some(&Value::symbol("append")),
            None,
            None,
            Some(&encodings),
        )
        .expect("install a registry entry");
    }
    neovm_text::test_support::authority::set_charset_priority_for_test(vec![Value::symbol(
        "unicode-bmp",
    )])
    .expect("set-charset-priority");
    let generation = fontset_generation();

    reset_charset_registry();
    install_loadup_unicode_bmp();

    assert_eq!(fontset_generation(), generation);
    assert_eq!(
        registry_names(&matching_entries_for_char('é')),
        ["iso10646-1", "iso8859-1"]
    );
}

#[test]
fn stored_otf_spec_preserves_gnu_langsys_and_feature_shape() {
    crate::test_utils::init_test_tracing();
    let spec = parse_stored_otf_spec(&Value::list(vec![
        Value::symbol("arab"),
        Value::symbol("URD "),
        Value::list(vec![
            Value::symbol("init"),
            Value::NIL,
            Value::symbol("liga"),
        ]),
        Value::NIL,
    ]))
    .expect("valid :otf shape");
    assert_eq!(spec.script, "arab");
    assert_eq!(spec.langsys, StoredOtfLangsys::Named("URD ".to_owned()));
    assert_eq!(
        spec.gsub,
        Some(StoredOtfFeatures {
            required: vec!["init".to_owned()],
            forbidden: vec!["liga".to_owned()],
        })
    );
    assert!(spec.gpos.is_none());
}

#[test]
fn stored_otf_spec_marks_non_symbol_langsys_unmatchable() {
    crate::test_utils::init_test_tracing();
    // GNU's validator re-tests XCAR (val) for the second slot, so a string
    // reaches font_check_otf; `assq_no_quit` can never `eq` it to a tag
    // symbol, so every feature requirement rejects the font.
    let spec = parse_stored_otf_spec(&Value::list(vec![
        Value::symbol("arab"),
        Value::string("URD "),
        Value::list(vec![Value::symbol("init")]),
    ]))
    .expect("the validator quirk reaches the store");
    assert_eq!(spec.langsys, StoredOtfLangsys::Unmatchable);
    assert!(spec.gsub.is_some());

    let nil_langsys = parse_stored_otf_spec(&Value::list(vec![
        Value::symbol("arab"),
        Value::NIL,
        Value::list(vec![Value::symbol("init")]),
    ]))
    .expect("nil LANGSYS means the default langsys");
    assert_eq!(nil_langsys.langsys, StoredOtfLangsys::Default);
}

#[test]
fn rendering_groups_for_fontset_char_matches_gnu_four_stage_order() {
    crate::test_utils::init_test_tracing();
    reset_fontset_registry();

    let family_names = |entries: &[FontSpecEntry]| -> Vec<&'static str> {
        entries
            .iter()
            .filter_map(|e| match e {
                FontSpecEntry::Font(spec) => spec.family.map(resolve_sym),
                FontSpecEntry::ExplicitNone => None,
            })
            .collect()
    };

    let custom = new_fontset(
        "-*-*-*-*-*-*-*-*-*-*-*-*-fontset-fourstage",
        &Value::NIL,
        None,
        None,
        None,
    )
    .expect("create custom fontset");
    set_fontset_font(
        &Value::string(&custom),
        &Value::fixnum('α' as i64),
        &Value::string("CustomAlpha"),
        None,
        None,
        None,
        None,
    )
    .expect("custom specific alpha");
    set_fontset_font(
        &Value::string(&custom),
        &Value::NIL,
        &Value::string("CustomFallback"),
        None,
        None,
        None,
        None,
    )
    .expect("custom fallback");
    set_fontset_font(
        &Value::string(DEFAULT_FONTSET_NAME),
        &Value::fixnum('β' as i64),
        &Value::string("DefaultBeta"),
        None,
        None,
        None,
        None,
    )
    .expect("default specific beta");
    set_fontset_font(
        &Value::string(DEFAULT_FONTSET_NAME),
        &Value::NIL,
        &Value::string("DefaultFallback"),
        None,
        None,
        None,
        None,
    )
    .expect("default fallback");

    // Custom fontset (by alias or canonical name) exposes 4 distinct GNU stages.
    let g_beta = rendering_groups_for_fontset_char(Some("fontset-fourstage"), 'β');
    assert!(g_beta.has_separate_default);
    assert!(g_beta.base_specific.is_empty());
    assert_eq!(family_names(&g_beta.default_specific), vec!["DefaultBeta"]);
    assert_eq!(family_names(&g_beta.base_fallback), vec!["CustomFallback"]);
    assert_eq!(
        family_names(&g_beta.default_fallback),
        vec!["DefaultFallback"]
    );

    // Default fontset, alias, None, and unknown names collapse to 2-stage default.
    for arg in [
        None,
        Some(DEFAULT_FONTSET_NAME),
        Some(DEFAULT_FONTSET_ALIAS),
        Some("fontset-does-not-exist"),
    ] {
        let g = rendering_groups_for_fontset_char(arg, 'β');
        assert!(!g.has_separate_default, "arg={arg:?}");
        assert!(g.default_specific.is_empty());
        assert!(g.default_fallback.is_empty());
        assert_eq!(family_names(&g.base_specific), vec!["DefaultBeta"]);
    }
}

/// An opened font as the display layer records it: the fields
/// `fontset_from_font` reads (registry, name) and names the fontset by.
fn opened_font(family: &str, foundry: &str, pixel_size: i64) -> Value {
    let mut elems = vec![Value::keyword(crate::emacs_core::font::FONT_OBJECT_TAG)];
    let mut field = |name: &str, value: Value| {
        elems.push(Value::from_sym_id(intern(&format!(":{name}"))));
        elems.push(value);
    };
    field("foundry", Value::from_sym_id(intern(foundry)));
    field("family", Value::from_sym_id(intern(family)));
    field("weight", Value::symbol("regular"));
    field("slant", Value::symbol("normal"));
    field("width", Value::symbol("normal"));
    field("size", Value::fixnum(pixel_size));
    field("registry", Value::symbol("iso10646-1"));
    // A real opened font reports its driver spacing; the XLFD name renders
    // `m` for mono. The synthetic entity must carry the same field.
    field("spacing", Value::fixnum(100));
    field("avg-width", Value::fixnum(0));
    field(
        "name",
        Value::string(format!(
            "-{foundry}-{family}-regular-normal-normal-*-{pixel_size}-*-*-*-m-0-iso10646-1"
        )),
    );
    let px = u32::try_from(pixel_size).unwrap_or(16).max(1);
    let metrics = neovm_value::tagged::header::FontObjectMetrics {
        pixel_size,
        height: pixel_size,
        max_width: pixel_size / 2,
        ascent: (pixel_size * 3) / 4,
        descent: pixel_size - (pixel_size * 3) / 4,
        space_width: pixel_size / 2,
        average_width: pixel_size / 2,
    };
    let identity =
        neomacs_display_protocol::font::ResolvedFontIdentity::from_platform_file_with_variations(
            neomacs_display_protocol::font::FontBackendKind::Fontconfig,
            &format!("/tmp/{family}.ttf"),
            0,
            None,
            Vec::new(),
        );
    Value::make_font(neovm_value::tagged::header::FontObjectData::new(
        elems.into(),
        metrics,
        std::num::NonZeroU32::new(px).expect("non-zero pixel size"),
        None,
        identity,
    ))
}

#[test]
fn frame_fontset_installs_an_unsized_registry_on_latin_and_fallback() {
    crate::test_utils::init_test_tracing();
    reset_fontset_registry();
    reset_charset_registry();
    install_loadup_unicode_bmp();
    let font = opened_font("DejaVu Sans Mono", "PfEd", 16);
    let alist = Value::cons(
        Value::cons(
            Value::string("iso10646-1$"),
            Value::cons(Value::symbol("unicode-bmp"), Value::NIL),
        ),
        Value::NIL,
    );
    // The cons CDR is nil, so the target is latin. Expanding latin needs
    // `char-script-table`. A miss must not allocate `fontset-startup`.
    assert!(install_frame_fontset_for_font(&font, None, None, Some(&alist)).is_none());
    assert!(query_fontset_registry("fontset-startup", false).is_none());

    let table = Value::make_char_table(Value::symbol("char-script-table"), Value::NIL, 0);
    neovm_value::chartab::char_table_set_range_direct(
        table,
        0x00E0,
        0x00FF,
        Value::symbol("latin"),
        neovm_value::tagged::SymbolMode::Bare,
    );
    let name = install_frame_fontset_for_font(&font, Some(&table), None, Some(&alist))
        .expect("latin target expands");
    // Issue #966 N2, GNU `fontset_from_font`: the name is `Ffont_xlfd_name`
    // of the font's spec with the alias in place of its registry.
    assert_eq!(
        name,
        "-PfEd-DejaVu Sans Mono-regular-normal-normal-*-16-*-*-*-m-0-fontset-startup"
    );
    // The downcased name of the font object is an alias of the fontset.
    assert_eq!(
        query_fontset_registry(
            "-pfed-dejavu sans mono-regular-normal-normal-*-16-*-*-*-m-0-iso10646-1",
            false
        )
        .as_deref(),
        Some(name.as_str())
    );

    let is_frame_spec = |entry: &FontSpecEntry| {
        matches!(
            entry,
            FontSpecEntry::Font(spec)
                if spec.family.is_none()
                    && spec.size.is_none()
                    && spec.registry == Some(intern("iso10646-1"))
        )
    };
    let latin = rendering_groups_for_fontset_char(Some(&name), 'à');
    assert!(latin.has_separate_default);
    assert!(
        latin.base_specific.iter().any(is_frame_spec),
        "à is latin, so the unsized frame font is stage 1: {latin:?}"
    );
    let omega = rendering_groups_for_fontset_char(Some(&name), 'Ω');
    assert!(
        omega.base_specific.is_empty(),
        "Ω is not latin; iso10646-1's nil repertory must not take it: {omega:?}"
    );
    assert!(
        omega.base_fallback.iter().any(is_frame_spec),
        "the nil target is the frame fontset fallback: {omega:?}"
    );

    set_fontset_font(
        &Value::string(&name),
        &Value::fixnum(0x03A9),
        &crate::emacs_core::font::font_spec_from_pairs([(
            Value::keyword("family"),
            Value::string("Probe Serif"),
        )]),
        None,
        None,
        None,
        None,
    )
    .expect("user entry on the frame fontset");
    let again = install_frame_fontset_for_font(&font, Some(&table), None, Some(&alist))
        .expect("same font reuses the fontset");
    assert_eq!(again, name);
    let kept = rendering_groups_for_fontset_char(Some(&name), 'Ω');
    assert!(
        kept.base_specific.iter().any(|entry| {
            matches!(entry, FontSpecEntry::Font(spec) if spec.family == Some(intern("Probe Serif")))
        }),
        "re-realizing the same font must not wipe set-fontset-font: {kept:?}"
    );

    let second = install_frame_fontset_for_font(
        &opened_font("Nimbus Mono", "URW", 16),
        Some(&table),
        None,
        Some(&alist),
    )
    .expect("a different font gets the next automatic fontset");
    assert_eq!(
        second,
        "-URW-Nimbus Mono-regular-normal-normal-*-16-*-*-*-m-0-fontset-auto1"
    );
    assert_ne!(second, name);
}

/// Issue #966 F3, GNU `Fset_fontset_font`: a font name string becomes
/// `Ffont_spec (:name FONTNAME)`, so the one font-name parser reads it.
/// "Family-9" carries a nine-point size and ":pixelsize=13" a pixel size;
/// neither is one family called "Family-9".
#[test]
fn parse_font_spec_entry_reads_string_names_with_the_font_name_parser() {
    crate::test_utils::init_test_tracing();
    let parse = |name: &str| parse_font_spec_entry(&Value::string(name), None);
    let points = |points: f64| StoredFontSize::Points {
        bits: points.to_bits(),
        dpi: None,
    };
    let FontSpecEntry::Font(spec) = parse("Noto Sans CJK SC-9").expect("family-size name") else {
        panic!("expected a font entry");
    };
    assert_eq!(spec.family, Some(intern("Noto Sans CJK SC")));
    assert_eq!(spec.size, Some(points(9.0)));

    let FontSpecEntry::Font(spec) = parse(":pixelsize=13").expect("pixel size name") else {
        panic!("expected a font entry");
    };
    assert_eq!(spec.family, None);
    assert_eq!(spec.size, Some(StoredFontSize::Pixels(13)));

    let FontSpecEntry::Font(spec) = parse("DejaVu Sans Mono:pixelsize=13").expect("both") else {
        panic!("expected a font entry");
    };
    assert_eq!(spec.family, Some(intern("DejaVu Sans Mono")));
    assert_eq!(spec.size, Some(StoredFontSize::Pixels(13)));

    // A plain family is still the whole name.
    let FontSpecEntry::Font(spec) = parse("DejaVu Sans Mono").expect("plain family") else {
        panic!("expected a font entry");
    };
    assert_eq!(spec.family, Some(intern("DejaVu Sans Mono")));
    assert_eq!(spec.size, None);

    // `Ffont_spec` signals for a name the parser rejects; the empty name is
    // the one GNU's `font_parse_fcname` rejects outright.
    assert!(parse("").is_err());
}

/// Issue #966 F3: GNU reads a font-spec argument's slots
/// (`AREF (font_spec, FONT_FAMILY_INDEX)` and the like). A `:name` extra
/// property is not re-read, because `font-spec` has already parsed it.
#[test]
fn parse_font_spec_entry_reads_a_font_spec_by_its_slots_not_its_name() {
    crate::test_utils::init_test_tracing();
    let spec = crate::emacs_core::font::font_spec_from_pairs([(
        Value::keyword("name"),
        Value::string("Noto Sans CJK SC-9"),
    )]);
    match parse_font_spec_entry(&spec, None).expect("named spec") {
        FontSpecEntry::Font(spec) => {
            assert_eq!(spec.family, None);
            assert_eq!(spec.size, None);
        }
        FontSpecEntry::ExplicitNone => panic!("expected a font entry"),
    }
}

#[test]
fn face_font_rescale_alist_is_captured_per_open_without_moving_the_selection_revision() {
    crate::test_utils::init_test_tracing();
    reset_fontset_registry();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let before_selection = fontset_generation();
    eval.eval_str(
        r#"(setq face-font-rescale-alist
              (list (cons "Noto Sans CJK" 1.5)
                    (cons (font-spec :family "DejaVu Sans Mono"
                                     :foundry "PfEd" :script 'han)
                          1.25)
                    (cons 42 3.0)))"#,
    )
    .expect("string, font-spec and ignored keys");
    // The capture is a per-open value: the caller's binding, read here.
    let captured = capture_face_font_rescale_rules(&eval);
    assert_eq!(
        captured.rules().len(),
        2,
        "a key that is neither a string nor a font-spec is ignored"
    );
    assert_eq!(captured.rules()[0].ratio, 1.5);
    assert!(matches!(
        captured.rules()[0].matcher,
        FontRescaleMatcher::Pattern { .. }
    ));
    let FontRescaleMatcher::Spec(spec) = &captured.rules()[1].matcher else {
        panic!("the font-spec key is captured as a spec");
    };
    // Every slot `font_match_p` reads is captured: foundry is compared with
    // `eq`, and `:script` needs an opened font object.
    assert_eq!(spec.foundry, Some(neovm_value::intern::intern("PfEd")));
    assert!(spec.script);
    assert!(!spec.lang);
    assert!(!spec.otf);
    assert_eq!(spec.size, None);
    // GNU `font_rescale_ratio` is read at open time (`src/font.c`); an
    // already-open font keeps its size, so changing the variable does not
    // move the selection authority font answers are cached under.
    assert_eq!(
        fontset_generation(),
        before_selection,
        "a rule change must not invalidate realized faces or FRAME_FONT"
    );
    // Each capture is independent: no value survives the binding that made it.
    eval.eval_str("(setq face-font-rescale-alist nil)")
        .expect("clear the rules");
    assert!(capture_face_font_rescale_rules(&eval).rules().is_empty());
    assert_eq!(captured.rules().len(), 2);
}

/// GNU `Fset_fontset_font`'s ASCII arm (`src/fontset.c:1607-1670`): the
/// `latin` script and the full 0..0x7F range change the fontset's ASCII font,
/// an `append` to an existing ASCII entry only adds a fallback font, and a nil
/// font-spec cannot become the ASCII font.
#[test]
fn ascii_font_changes_are_reported_and_append_only_adds() {
    crate::test_utils::init_test_tracing();
    reset_fontset_registry();
    reset_charset_registry();
    let table = Value::make_char_table(Value::symbol("char-script-table"), Value::NIL, 0);
    for (from, to, script) in [(0x0000, 0x007F, "latin"), (0x0370, 0x03FF, "greek")] {
        neovm_value::chartab::char_table_set_range_direct(
            table,
            from,
            to,
            Value::symbol(script),
            neovm_value::tagged::SymbolMode::Bare,
        );
    }
    let latin = Value::symbol("latin");
    let spec = Value::string("FreeSerif");
    let change = set_fontset_font(&Value::T, &latin, &spec, None, Some(&table), None, None)
        .expect("latin sets the ASCII font")
        .expect("latin is an ASCII change");
    assert_eq!(change.fontset, DEFAULT_FONTSET_NAME);
    assert_eq!(change.font_spec, spec);
    assert!(
        set_fontset_font(
            &Value::T,
            &latin,
            &Value::string("DejaVu Serif"),
            Some(&Value::symbol("append")),
            Some(&table),
            None,
            None,
        )
        .expect("append another latin font")
        .is_none(),
        "an append to an existing ASCII entry does not change the frame font"
    );
    assert!(
        set_fontset_font(
            &Value::T,
            &latin,
            &Value::NIL,
            None,
            Some(&table),
            None,
            None
        )
        .is_err(),
        "a nil font-spec cannot be the ASCII font"
    );
    let full_range = Value::cons(Value::fixnum(0), Value::fixnum(0x7F));
    assert!(
        set_fontset_font(
            &Value::T,
            &full_range,
            &spec,
            None,
            Some(&table),
            None,
            None
        )
        .expect("the full ASCII range is allowed")
        .is_some(),
        "0..0x7F is an ASCII change"
    );
    let partial_range = Value::cons(Value::fixnum(0), Value::fixnum(0x60));
    assert!(
        set_fontset_font(
            &Value::T,
            &partial_range,
            &spec,
            None,
            Some(&table),
            None,
            None
        )
        .is_err(),
        "a partial ASCII range signals"
    );
    assert!(
        set_fontset_font(
            &Value::T,
            &Value::symbol("greek"),
            &spec,
            None,
            Some(&table),
            None,
            None
        )
        .expect("greek is not an ASCII change")
        .is_none(),
        "a non-latin script leaves the ASCII font alone"
    );
}

#[test]
fn fontset_font_all_appends_default_fontset_entries_after_base_entries() {
    crate::test_utils::init_test_tracing();
    reset_fontset_registry();

    let make_entry = |family: &str, registry: &str| {
        FontSpecEntry::Font(StoredFontSpec {
            size: None,
            family: Some(intern(family)),
            registry: Some(intern(registry)),
            lang: None,
            weight: None,
            slant: None,
            width: None,
            otf: None,
            definition: None,
            ascii_match: Default::default(),
        })
    };
    let default_thai = make_entry("Noto Sans Thai", "iso10646-1");
    let default_fallback = make_entry("Default Fallback", "iso10646-1");
    let base_specific = make_entry("Base Thai", "iso10646-1");
    let base_fallback = make_entry("Fallback Family", "iso10646-1");

    {
        let mut reg = registry().write().expect("fontset registry lock");
        reg.update_targets(
            &fontset_name_spelling(DEFAULT_FONTSET_NAME),
            vec![FontsetTarget::Range(0x0E00, 0x0E7F)],
            default_thai,
            FontsetAddMode::Overwrite,
        );
        reg.update_targets(
            &fontset_name_spelling(DEFAULT_FONTSET_NAME),
            vec![FontsetTarget::Fallback],
            default_fallback,
            FontsetAddMode::Overwrite,
        );
        let fallback_only = reg.register_fontset(
            fontset_name_spelling("-*-test1-*-*-*-*-13-*-*-*-*-*-fontset-fallback-only"),
            Some(fontset_name_spelling("fontset-fallback-only")),
        );
        reg.update_targets(
            &fallback_only,
            vec![FontsetTarget::Fallback],
            base_fallback.clone(),
            FontsetAddMode::Overwrite,
        );
        let specific_and_fallback = reg.register_fontset(
            fontset_name_spelling("-*-test2-*-*-*-*-13-*-*-*-*-*-fontset-specific"),
            Some(fontset_name_spelling("fontset-specific")),
        );
        reg.update_targets(
            &specific_and_fallback,
            vec![FontsetTarget::Range(0x0E00, 0x0E7F)],
            base_specific,
            FontsetAddMode::Overwrite,
        );
        reg.update_targets(
            &specific_and_fallback,
            vec![FontsetTarget::Fallback],
            base_fallback,
            FontsetAddMode::Overwrite,
        );
    }

    // GNU `fontset_ref` (`src/fontset.c:300-311`): a base fontset without a
    // specific slot for `c` inherits `Vdefault_fontset`'s specific slot before
    // its own fallback, then `Ffontset_font` (`src/fontset.c:2038-2080`) walks
    // `Vdefault_fontset` (specific + fallback).
    let first_fallback_only = fontset_font(
        &Value::string("fontset-fallback-only"),
        'ส',
        false,
        neovm_text::emacs_core::coding::TextQuotingStyle::Curve,
    )
    .expect("first pattern");
    assert_eq!(
        first_fallback_only,
        Value::cons(Value::string("Noto Sans Thai"), Value::string("iso10646-1"))
    );

    let all_fallback_only = fontset_font(
        &Value::string("fontset-fallback-only"),
        'ส',
        true,
        neovm_text::emacs_core::coding::TextQuotingStyle::Curve,
    )
    .expect("all patterns");
    assert_eq!(
        neovm_value::value::list_to_vec(&all_fallback_only).expect("proper list"),
        vec![
            Value::cons(Value::string("Noto Sans Thai"), Value::string("iso10646-1")),
            Value::cons(
                Value::string("Fallback Family"),
                Value::string("iso10646-1")
            ),
            Value::cons(Value::string("Noto Sans Thai"), Value::string("iso10646-1")),
            Value::cons(
                Value::string("Default Fallback"),
                Value::string("iso10646-1")
            ),
        ],
    );

    // When the base fontset defines its own specific entry, `Ffontset_font`
    // yields base-specific, base-fallback, default-specific, default-fallback.
    let first_specific = fontset_font(
        &Value::string("fontset-specific"),
        'ส',
        false,
        neovm_text::emacs_core::coding::TextQuotingStyle::Curve,
    )
    .expect("first specific pattern");
    assert_eq!(
        first_specific,
        Value::cons(Value::string("Base Thai"), Value::string("iso10646-1"))
    );
    let all_specific = fontset_font(
        &Value::string("fontset-specific"),
        'ส',
        true,
        neovm_text::emacs_core::coding::TextQuotingStyle::Curve,
    )
    .expect("all specific patterns");
    assert_eq!(
        neovm_value::value::list_to_vec(&all_specific).expect("proper list"),
        vec![
            Value::cons(Value::string("Base Thai"), Value::string("iso10646-1")),
            Value::cons(
                Value::string("Fallback Family"),
                Value::string("iso10646-1")
            ),
            Value::cons(Value::string("Noto Sans Thai"), Value::string("iso10646-1")),
            Value::cons(
                Value::string("Default Fallback"),
                Value::string("iso10646-1")
            ),
        ],
    );
}

#[test]
fn set_fontset_font_full_ascii_font_spec_updates_ascii_fontname() {
    crate::test_utils::init_test_tracing();
    reset_fontset_registry();
    let name = "-*-*-*-*-*-*-*-*-*-*-*-*-fontset-test-ascii".to_string();
    {
        let mut slot = registry().write().expect("fontset registry lock");
        slot.register_fontset(FontNameSpelling::from_utf8(&name), None);
    }
    let spec =
        crate::emacs_core::font::font_spec(&[Value::keyword("family"), Value::string("Monospace")])
            .expect("font-spec");
    set_fontset_font(
        &Value::string(&name),
        &Value::cons(Value::fixnum(0), Value::fixnum(127)),
        &spec,
        None,
        None,
        None,
        None,
    )
    .expect("full ASCII range on named fontset succeeds");
    let ascii = registry()
        .read()
        .expect("fontset registry read lock")
        .fontsets
        .get(&fontset_name_spelling(&name))
        .and_then(|data| data.ascii.as_ref())
        .map(fontset_name_runtime)
        .expect("ASCII fontname must be preserved for FontSpec");
    assert!(
        ascii.contains("Monospace"),
        "expected Monospace XLFD ASCII fontname, got {ascii:?}"
    );
}
