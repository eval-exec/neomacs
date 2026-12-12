use super::super::{
    FontDefinitionMetadata, FontRepertory, FontsetAddMode, FontsetTarget,
    ScriptRepresentativeChars, StoredFontMatchProps, StoredFontScript, StoredFontSize,
    StoredFontSpec, StoredOtfLangsys, StoredOtfSpec, restore_fontset_registry,
    snapshot_fontset_registry,
};
use super::*;
use crate::face::{FontSlant, FontWeight, FontWidth};
use neovm_value::intern::intern;

fn family_entry(family: &str) -> FontSpecEntry {
    FontSpecEntry::Font(StoredFontSpec {
        size: None,
        family: Some(intern(family)),
        registry: None,
        lang: None,
        weight: None,
        slant: None,
        width: None,
        otf: None,
        definition: None,
        ascii_match: Default::default(),
    })
}

fn revision() -> FontSelectionRevision {
    FontSelectionRevision::try_from(1).unwrap()
}

fn family(entry: &FontsetRenderingEntry) -> Option<&str> {
    match entry {
        FontsetRenderingEntry::Font(spec) => spec.family.as_deref(),
        FontsetRenderingEntry::ExplicitNone => None,
    }
}

#[test]
fn shared_capture_preserves_long_specific_and_fallback_chains() {
    let mut data = FontsetData::default();
    for index in 0..80 {
        data.update_target(
            FontsetTarget::Range('好' as u32, '好' as u32),
            family_entry(&format!("specific-{index}")),
            FontsetAddMode::Append,
        );
        data.update_target(
            FontsetTarget::Fallback,
            family_entry(&format!("fallback-{index}")),
            FontsetAddMode::Append,
        );
    }
    let captured = CapturedFontsetChain::from_data(revision(), &data, '好');
    let names: Vec<_> = captured.iter().map(family).collect();
    assert_eq!(names.len(), 160);
    assert_eq!(names[0], Some("specific-0"));
    assert_eq!(names[32], Some("specific-32"));
    assert_eq!(names[79], Some("specific-79"));
    assert_eq!(names[80], Some("fallback-0"));
    assert_eq!(names[159], Some("fallback-79"));
}

#[test]
fn shared_capture_exposes_stop_after_more_than_thirty_two_entries() {
    let mut data = FontsetData::default();
    for index in 0..40 {
        data.update_target(
            FontsetTarget::Fallback,
            family_entry(&format!("candidate-{index}")),
            FontsetAddMode::Append,
        );
    }
    data.update_target(
        FontsetTarget::Fallback,
        FontSpecEntry::ExplicitNone,
        FontsetAddMode::Append,
    );
    data.update_target(
        FontsetTarget::Fallback,
        family_entry("unreachable"),
        FontsetAddMode::Append,
    );
    let captured = CapturedFontsetChain::from_data(revision(), &data, '好');
    let mut attempted = Vec::new();
    let mut terminal = None;
    for entry in captured.iter() {
        match entry {
            FontsetRenderingEntry::Font(spec) => attempted.push(spec.family.as_deref()),
            FontsetRenderingEntry::ExplicitNone => {
                terminal = Some(entry);
                break;
            }
        }
    }
    assert_eq!(attempted.len(), 40);
    assert_eq!(attempted.last(), Some(&Some("candidate-39")));
    assert_eq!(terminal, Some(&FontsetRenderingEntry::ExplicitNone));
    assert!(!attempted.contains(&Some("unreachable")));
}

#[test]
fn shared_capture_clones_only_owner_references_and_shares_range_splits() {
    let mut data = FontsetData::default();
    data.update_target(
        FontsetTarget::Range('a' as u32, 'z' as u32),
        family_entry("range"),
        FontsetAddMode::Overwrite,
    );
    data.update_target(
        FontsetTarget::Fallback,
        family_entry("fallback"),
        FontsetAddMode::Overwrite,
    );
    let first = CapturedFontsetChain::from_data(revision(), &data, 'a');
    let second = CapturedFontsetChain::from_data(revision(), &data, 'a');
    assert!(Arc::ptr_eq(&first.specific.0, &second.specific.0));
    assert!(Arc::ptr_eq(&first.fallback.0, &second.fallback.0));
    assert!(Arc::ptr_eq(&first.specific.0, &data.ranges[0].entries.0));
    assert_eq!(Arc::strong_count(&first.specific.0), 3);
    data.update_target(
        FontsetTarget::Range('m' as u32, 'm' as u32),
        family_entry("middle"),
        FontsetAddMode::Overwrite,
    );
    assert!(Arc::ptr_eq(&data.ranges[0].entries.0, &first.specific.0));
    assert!(Arc::ptr_eq(&data.ranges[2].entries.0, &first.specific.0));
    assert!(!Arc::ptr_eq(&data.ranges[1].entries.0, &first.specific.0));
    assert_eq!(family(first.iter().next().unwrap()), Some("range"));
}

#[test]
fn detached_names_survive_owner_mutation_and_a_thread_without_an_evaluator() {
    let mut data = FontsetData::default();
    data.update_target(
        FontsetTarget::Fallback,
        family_entry("before"),
        FontsetAddMode::Overwrite,
    );
    let captured = CapturedFontsetChain::from_data(revision(), &data, '好');
    data.update_target(
        FontsetTarget::Fallback,
        family_entry("after"),
        FontsetAddMode::Overwrite,
    );
    drop(data);
    let names = std::thread::spawn(move || {
        captured
            .iter()
            .map(|entry| family(entry).map(str::to_owned))
            .collect::<Vec<_>>()
    })
    .join()
    .unwrap();
    assert_eq!(names, vec![Some("before".to_owned())]);
}

#[test]
fn shared_capture_does_not_clone_informational_repertory() {
    let FontSpecEntry::Font(mut original) = family_entry("fixture") else {
        unreachable!()
    };
    original.definition = Some(FontDefinitionMetadata {
        encoding: intern("ascii"),
        repertory: Some(FontRepertory::CharTableRanges(vec![(0, 100); 1024])),
    });
    let mut data = FontsetData::default();
    data.update_target(
        FontsetTarget::Fallback,
        FontSpecEntry::Font(original),
        FontsetAddMode::Overwrite,
    );
    let captured = CapturedFontsetChain::from_data(revision(), &data, '好');
    let owner = data.fallback.as_ref().unwrap();
    assert!(Arc::ptr_eq(&captured.fallback.0, &owner.0));
    let FontSpecEntry::Font(retained) = owner[0].original() else {
        unreachable!()
    };
    assert!(retained.definition.is_some());
    let FontsetRenderingEntry::Font(rendering) = captured.iter().next().unwrap() else {
        unreachable!()
    };
    assert_eq!(rendering.family.as_deref(), Some("fixture"));
    assert_eq!(rendering.registry, None);
    assert_eq!(rendering.lang, None);
}

#[test]
fn public_capture_binds_owner_generation_and_restore_keeps_detached_data_alive() {
    super::super::reset_fontset_registry();
    {
        let mut slot = registry().write().unwrap();
        slot.update_targets(
            &fontset_name_spelling(DEFAULT_FONTSET_NAME),
            vec![FontsetTarget::Fallback],
            family_entry("before"),
            FontsetAddMode::Overwrite,
        );
    }
    let before = capture_default_fontset_chain('好').unwrap();
    let saved = snapshot_fontset_registry();
    {
        let mut slot = registry().write().unwrap();
        slot.update_targets(
            &fontset_name_spelling(DEFAULT_FONTSET_NAME),
            vec![FontsetTarget::Fallback],
            family_entry("after"),
            FontsetAddMode::Overwrite,
        );
    }
    let after = capture_default_fontset_chain('好').unwrap();
    assert_ne!(before.revision(), after.revision());
    assert_eq!(family(before.iter().next().unwrap()), Some("before"));
    assert_eq!(family(after.iter().next().unwrap()), Some("after"));
    restore_fontset_registry(saved);
    let restored = capture_default_fontset_chain('好').unwrap();
    assert_eq!(restored.revision(), before.revision());
    assert_eq!(family(restored.iter().next().unwrap()), Some("before"));
    assert_eq!(family(after.iter().next().unwrap()), Some("after"));
}

#[test]
fn revision_rejects_uninitialized_authority() {
    assert_eq!(
        FontSelectionRevision::try_from(0),
        Err(FontsetCaptureError::InvalidRevision)
    );
    static_assertions::assert_eq_size!(FontSelectionRevision, u64);
}

#[test]
fn native_font_names_borrow_utf8_and_convert_real_unibyte_names() {
    use neovm_value::heap_types::LispString;
    use neovm_value::intern::intern_lisp_string;

    assert!(matches!(
        native_font_name(intern("Noto Sans CJK SC")),
        Cow::Borrowed("Noto Sans CJK SC")
    ));
    let raw_name = LispString::from_unibyte(vec![b'A', 0xff, b'B']);
    let raw_symbol = intern_lisp_string(&raw_name);
    assert_eq!(
        resolve_sym_lisp_string(raw_symbol).as_bytes(),
        &[b'A', 0xff, b'B']
    );
    assert!(matches!(native_font_name(raw_symbol), Cow::Owned(ref name) if name == "A\u{FFFD}B"));
}

#[test]
fn raw_unibyte_setter_and_snapshot_restore_keep_exact_informational_names() {
    use neovm_value::heap_types::LispString;
    use neovm_value::intern::resolve_sym_lisp_string;
    use neovm_value::value::Value;

    crate::test_utils::init_test_tracing();
    super::super::reset_fontset_registry();
    let raw_bytes = vec![b'A', 0xff, b'B'];
    let raw_value = Value::heap_string(LispString::from_unibyte(raw_bytes.clone()));
    super::super::set_fontset_font(
        &Value::T,
        &Value::fixnum('好' as i64),
        &raw_value,
        None,
        super::super::FontsetLispTables {
            font_encoding_alist: Some(&Value::NIL),
            ..Default::default()
        },
    )
    .expect("raw-unibyte font names remain valid fontset inputs");
    let captured = capture_default_fontset_chain('好').unwrap();
    assert_eq!(family(captured.iter().next().unwrap()), Some("A\u{FFFD}B"));
    let saved = snapshot_fontset_registry();
    let original =
        super::super::matching_entries_for_fontset(super::super::DEFAULT_FONTSET_NAME, '好');
    let FontSpecEntry::Font(spec) = &original[0] else {
        unreachable!()
    };
    let symbol = spec.family.unwrap();
    assert_eq!(resolve_sym_lisp_string(symbol).as_bytes(), raw_bytes);
    super::super::reset_fontset_registry();
    restore_fontset_registry(saved);
    let restored = capture_default_fontset_chain('好').unwrap();
    assert_eq!(restored, captured);
    let original =
        super::super::matching_entries_for_fontset(super::super::DEFAULT_FONTSET_NAME, '好');
    let FontSpecEntry::Font(spec) = &original[0] else {
        unreachable!()
    };
    assert_eq!(
        resolve_sym_lisp_string(spec.family.unwrap()).as_bytes(),
        raw_bytes
    );
    assert_eq!(family(restored.iter().next().unwrap()), Some("A\u{FFFD}B"));
}

fn script_entry(family: &str, chars: Vec<u32>) -> FontSpecEntry {
    FontSpecEntry::Font(StoredFontSpec {
        size: None,
        family: Some(intern(family)),
        registry: Some(intern("iso10646-1")),
        lang: None,
        weight: None,
        slant: None,
        width: None,
        otf: None,
        definition: None,
        ascii_match: StoredFontMatchProps {
            script: Some(StoredFontScript {
                name: intern("kana"),
                representative: ScriptRepresentativeChars::Any(chars),
            }),
            ..StoredFontMatchProps::default()
        },
    })
}

#[test]
fn charsetless_spec_keeps_definition_order_unless_its_language_is_not_current() {
    let entries = SharedFontsetEntries::from(vec![
        encoded_entry("gb", "chinese-gb2312"),
        script_entry("kana", vec![0x304B]),
        encoded_entry("jis", "japanese-jisx0208"),
    ]);
    publish_charset_preference(vec![intern("japanese-jisx0208")]);
    publish_current_iso639_languages(Vec::new());
    let names = |chain: SharedFontsetEntries| -> Vec<Option<String>> {
        chain
            .iter()
            .map(|entry| family(entry.rendering()).map(str::to_owned))
            .collect()
    };
    // GNU `reorder_font_vector` (`src/fontset.c:418-439`): a spec with no
    // charset and no `:lang` keeps its definition-order score. The script
    // spec therefore ties with the preferred `jis` entry and, being defined
    // earlier, comes first; `gb`'s charset is not preferred and takes the
    // 0x100 penalty.
    assert_eq!(
        names(entries.in_charset_order()),
        vec![
            Some("kana".to_owned()),
            Some("jis".to_owned()),
            Some("gb".to_owned())
        ]
    );
    // `font_match_p (spec, face->ascii_face->font)` removes the penalty, so
    // the matching entry returns to pure definition order.
    let covered = entries.in_charset_order_matching(&|spec| {
        spec.family
            .is_some_and(|name| native_font_name(name) == "gb")
    });
    assert_eq!(
        names(covered),
        vec![
            Some("gb".to_owned()),
            Some("kana".to_owned()),
            Some("jis".to_owned())
        ]
    );
}

#[test]
fn charsetless_lang_spec_takes_the_0x100_bit_only_outside_the_current_language() {
    let entries = SharedFontsetEntries::from(vec![
        lang_entry("ja-font", "ja"),
        encoded_entry("jis", "japanese-jisx0208"),
    ]);
    publish_charset_preference(vec![intern("japanese-jisx0208")]);
    let names = |chain: SharedFontsetEntries| -> Vec<Option<String>> {
        chain
            .iter()
            .map(|entry| family(entry.rendering()).map(str::to_owned))
            .collect()
    };
    // `current-iso639-language` accepts `ja`: no penalty, definition order.
    publish_current_iso639_languages(vec![intern("en"), intern("ja")]);
    assert_eq!(
        names(entries.in_charset_order()),
        vec![Some("ja-font".to_owned()), Some("jis".to_owned())]
    );
    // A language the current environment does not accept sets the 0x100 bit,
    // so the preferred charset (rank 0) goes first.
    publish_current_iso639_languages(vec![intern("en")]);
    assert_eq!(
        names(entries.in_charset_order()),
        vec![Some("jis".to_owned()), Some("ja-font".to_owned())]
    );
    // GNU's `font_match_p` rejects a spec with `:lang` against an opened
    // ASCII font (asserted in `ascii_font_match_uses_gnu_property_rules`), so
    // the exemption never removes this bit; it is only removed for a spec
    // whose `:lang` is accepted by the current environment.
    publish_current_iso639_languages(Vec::new());
}

fn lang_entry(family: &str, lang: &str) -> FontSpecEntry {
    FontSpecEntry::Font(StoredFontSpec {
        size: None,
        family: Some(intern(family)),
        registry: None,
        lang: Some(intern(lang)),
        weight: None,
        slant: None,
        width: None,
        otf: None,
        definition: None,
        ascii_match: Default::default(),
    })
}

fn encoded_entry(family: &str, encoding: &str) -> FontSpecEntry {
    FontSpecEntry::Font(StoredFontSpec {
        size: None,
        family: Some(intern(family)),
        registry: None,
        lang: None,
        weight: None,
        slant: None,
        width: None,
        otf: None,
        definition: Some(FontDefinitionMetadata {
            encoding: intern(encoding),
            repertory: None,
        }),
        ascii_match: Default::default(),
    })
}

fn deja_spec() -> StoredFontSpec {
    StoredFontSpec {
        size: None,
        family: Some(intern("DejaVu Sans")),
        registry: Some(intern("iso10646-1")),
        lang: None,
        weight: Some(FontWeight::Normal),
        slant: Some(FontSlant::Normal),
        width: Some(FontWidth::Normal),
        otf: None,
        definition: None,
        ascii_match: StoredFontMatchProps::default(),
    }
}

fn deja_probe<'a>(covers: &'a dyn Fn(u32) -> bool) -> AsciiFontProbe<'a> {
    AsciiFontProbe {
        family: "DejaVu Sans",
        foundry: Some("outline"),
        weight_css: Some(400),
        slant: FontSlant::Normal,
        width: Some(FontWidth::Normal),
        pixel_size: Some(16),
        covers,
    }
}

fn chain_names(chain: SharedFontsetEntries) -> Vec<Option<String>> {
    chain
        .iter()
        .map(|entry| family(entry.rendering()).map(str::to_owned))
        .collect()
}

/// GNU `font_match_p` (`src/font.c:2439-2518`) for the properties a fontset
/// spec stores. A mismatch keeps the charset penalty in `reorder_font_vector`.
#[test]
fn ascii_font_match_uses_gnu_property_rules() {
    let covers_kana = |code: u32| code == 0x304B;
    let spec = deja_spec();
    assert!(stored_spec_matches_ascii_font(
        &spec,
        &deja_probe(&covers_kana)
    ));

    let mut wrong_case = spec.clone();
    wrong_case.family = Some(intern("dejavu sans"));
    assert!(!stored_spec_matches_ascii_font(
        &wrong_case,
        &deja_probe(&covers_kana)
    ));

    let mut upper_registry = spec.clone();
    upper_registry.registry = Some(intern("ISO10646-1"));
    assert!(!stored_spec_matches_ascii_font(
        &upper_registry,
        &deja_probe(&covers_kana)
    ));

    let mut book = spec.clone();
    book.weight = Some(FontWeight::Book);
    assert!(
        !stored_spec_matches_ascii_font(&book, &deja_probe(&covers_kana)),
        "book is GNU weight 75; a CSS 400 font scores as normal 80"
    );

    let mut lang = spec.clone();
    lang.lang = Some(intern("ja"));
    assert!(!stored_spec_matches_ascii_font(
        &lang,
        &deja_probe(&covers_kana)
    ));

    let mut sized = spec.clone();
    sized.ascii_match.size = Some(StoredFontSize::Pixels(16));
    assert!(stored_spec_matches_ascii_font(
        &sized,
        &deja_probe(&covers_kana)
    ));
    sized.ascii_match.size = Some(StoredFontSize::Pixels(17));
    assert!(!stored_spec_matches_ascii_font(
        &sized,
        &deja_probe(&covers_kana)
    ));
    sized.ascii_match.size = Some(StoredFontSize::points(12.0));
    assert!(!stored_spec_matches_ascii_font(
        &sized,
        &deja_probe(&covers_kana)
    ));

    let mut foundry = spec.clone();
    foundry.ascii_match.foundry = Some(intern("bitstream"));
    assert!(!stored_spec_matches_ascii_font(
        &foundry,
        &deja_probe(&covers_kana)
    ));
    foundry.ascii_match.foundry = Some(intern("outline"));
    assert!(stored_spec_matches_ascii_font(
        &foundry,
        &deja_probe(&covers_kana)
    ));

    let mut kana = spec.clone();
    kana.ascii_match.script = Some(StoredFontScript {
        name: intern("kana"),
        representative: ScriptRepresentativeChars::Any(vec![0x304B]),
    });
    assert!(stored_spec_matches_ascii_font(
        &kana,
        &deja_probe(&covers_kana)
    ));
    assert!(!stored_spec_matches_ascii_font(
        &kana,
        &deja_probe(&|_code| false)
    ));
    kana.ascii_match.script = Some(StoredFontScript {
        name: intern("kana"),
        representative: ScriptRepresentativeChars::Any(Vec::new()),
    });
    assert!(!stored_spec_matches_ascii_font(
        &kana,
        &deja_probe(&covers_kana)
    ));
    kana.ascii_match.script = Some(StoredFontScript {
        name: intern("kana"),
        representative: ScriptRepresentativeChars::All(vec![0x304B, 0x30AB]),
    });
    assert!(!stored_spec_matches_ascii_font(
        &kana,
        &deja_probe(&covers_kana)
    ));
    let covers_both = |code: u32| code == 0x304B || code == 0x30AB;
    assert!(stored_spec_matches_ascii_font(
        &kana,
        &deja_probe(&covers_both)
    ));
}

/// GNU `reorder_font_vector` (`src/fontset.c:413-439`): a charset-less spec
/// takes no charset-rank penalty, so it keeps pure definition order whether or
/// not the ASCII font matches it; a spec that names a charset does take that
/// charset's rank, and `font_match_p (spec, face->ascii_face->font)` is what
/// drops it.
#[test]
fn ascii_font_match_drops_a_charset_rank_but_a_charsetless_spec_has_none() {
    let entries = SharedFontsetEntries::from(vec![
        encoded_entry("gb", "chinese-gb2312"),
        script_entry("DejaVu Sans", vec![0x304B]),
        encoded_entry("jis", "japanese-jisx0208"),
    ]);
    publish_charset_preference(vec![intern("japanese-jisx0208")]);
    let probe = AsciiFontProbe {
        family: "DejaVu Sans",
        foundry: None,
        weight_css: None,
        slant: FontSlant::Normal,
        width: None,
        pixel_size: None,
        covers: &|code| code == 0x304B,
    };
    let order = |matched: bool| {
        chain_names(entries.in_charset_order_matching(&|spec| {
            matched && stored_spec_matches_ascii_font(spec, &probe)
        }))
    };
    // The script spec has no charset definition and no `:lang`, so it ties
    // with the preferred `jis` entry at rank 0 and stays ahead of it in
    // definition order; the ASCII-font verdict changes nothing.
    let charsetless = vec![
        Some("DejaVu Sans".to_owned()),
        Some("jis".to_owned()),
        Some("gb".to_owned()),
    ];
    assert_eq!(order(false), charsetless);
    assert_eq!(order(true), charsetless);

    // The same family with a charset definition does take the charset rank
    // until the ASCII font matches it.
    let mut encoded_dejavu = encoded_entry("DejaVu Sans", "chinese-gb2312");
    let FontSpecEntry::Font(spec) = &mut encoded_dejavu else {
        unreachable!()
    };
    spec.registry = Some(intern("iso10646-1"));
    let encoded = SharedFontsetEntries::from(vec![
        encoded_entry("gb", "chinese-gb2312"),
        encoded_dejavu,
        encoded_entry("jis", "japanese-jisx0208"),
    ]);
    let order = |matched: bool| {
        chain_names(encoded.in_charset_order_matching(&|spec| {
            matched && stored_spec_matches_ascii_font(spec, &probe)
        }))
    };
    assert_eq!(
        order(false),
        vec![
            Some("jis".to_owned()),
            Some("gb".to_owned()),
            Some("DejaVu Sans".to_owned())
        ]
    );
    assert_eq!(
        order(true),
        vec![
            Some("DejaVu Sans".to_owned()),
            Some("jis".to_owned()),
            Some("gb".to_owned())
        ]
    );
}

/// GNU `fontset_find_font` (`src/fontset.c:567-581`): a spec whose
/// `FONT_DEF_REPERTORY` is the character's charset is tried first, ahead of
/// the reordered chain, and the rest keep their order.
#[test]
fn repertory_matching_the_char_charset_is_tried_first() {
    let mut data = FontsetData::default();
    let range = FontsetTarget::Range('A' as u32, 'A' as u32);
    data.update_target(
        range.clone(),
        encoded_entry("first", "ascii"),
        FontsetAddMode::Append,
    );
    let mut ascii_targeted = encoded_entry("ascii-targeted", "ascii");
    let FontSpecEntry::Font(spec) = &mut ascii_targeted else {
        unreachable!()
    };
    spec.definition = Some(FontDefinitionMetadata {
        encoding: intern("ascii"),
        repertory: Some(FontRepertory::Charset(intern("ascii"))),
    });
    data.update_target(range, ascii_targeted, FontsetAddMode::Append);

    // `char-charset` of ASCII is `ascii`, so that spec moves to the front.
    assert_eq!(
        chain_names(data.specific_in_charset_order('A' as u32)),
        vec![Some("ascii-targeted".to_owned()), Some("first".to_owned())]
    );
}

/// Detached workers see the same charset-priority order as the evaluator's
/// lookups.  Non-preferred encodings keep their definition order, and an
/// `ExplicitNone` stop and everything after it stay in place.
#[test]
fn shared_capture_follows_the_preferred_charsets() {
    let mut data = FontsetData::default();
    for entry in [
        encoded_entry("gb", "chinese-gb2312"),
        encoded_entry("big5", "big5"),
        encoded_entry("jis", "japanese-jisx0208"),
        FontSpecEntry::ExplicitNone,
        encoded_entry("after-stop", "japanese-jisx0208"),
    ] {
        data.update_target(
            FontsetTarget::Range('月' as u32, '月' as u32),
            entry,
            FontsetAddMode::Append,
        );
    }
    let order = |data: &FontsetData| -> Vec<Option<String>> {
        CapturedFontsetChain::from_data(revision(), data, '月')
            .iter()
            .map(|entry| family(entry).map(str::to_owned))
            .collect()
    };
    let names = |names: &[&str]| -> Vec<Option<String>> {
        names
            .iter()
            .map(|name| (*name != "STOP").then(|| (*name).to_owned()))
            .collect()
    };

    publish_charset_preference(vec![
        intern("japanese-jisx0208"),
        intern("japanese-jisx0212"),
    ]);
    assert_eq!(
        order(&data),
        names(&["jis", "gb", "big5", "STOP", "after-stop"])
    );

    publish_charset_preference(vec![intern("chinese-gb2312")]);
    assert_eq!(
        order(&data),
        names(&["gb", "big5", "jis", "STOP", "after-stop"])
    );
}

/// Characters that share a range share one reordered chain per preference.
/// GNU `reorder_font_vector` exempts a spec with `:otf` from the encoding
/// penalty (`src/fontset.c:413-416`): it is preferable "regardless of
/// encoding and language", so it sorts ahead of a non-preferred encoding.
#[test]
fn shared_capture_keeps_an_otf_spec_ahead_of_a_penalized_encoding() {
    let mut data = FontsetData::default();
    for entry in [
        encoded_entry("gb", "chinese-gb2312"),
        encoded_entry("jis", "japanese-jisx0208"),
        FontSpecEntry::Font(StoredFontSpec {
            size: None,
            family: Some(intern("otf")),
            registry: None,
            lang: Some(intern("ja")),
            weight: None,
            slant: None,
            width: None,
            otf: Some(StoredOtfSpec {
                script: "arab".to_owned(),
                langsys: StoredOtfLangsys::Default,
                gsub: None,
                gpos: None,
            }),
            definition: Some(FontDefinitionMetadata {
                encoding: intern("chinese-gb2312"),
                repertory: None,
            }),
            ascii_match: Default::default(),
        }),
    ] {
        data.update_target(
            FontsetTarget::Range('月' as u32, '月' as u32),
            entry,
            FontsetAddMode::Append,
        );
    }
    publish_charset_preference(vec![intern("japanese-jisx0208")]);
    let chain = CapturedFontsetChain::from_data(revision(), &data, '月');
    let names: Vec<_> = chain.iter().map(family).collect();
    assert_eq!(names, vec![Some("jis"), Some("otf"), Some("gb")]);
}

#[test]
fn shared_capture_reorders_a_range_once_for_all_its_characters() {
    let mut data = FontsetData::default();
    for entry in [
        encoded_entry("gb", "chinese-gb2312"),
        encoded_entry("jis", "japanese-jisx0208"),
    ] {
        data.update_target(
            FontsetTarget::Range('月' as u32, '水' as u32),
            entry,
            FontsetAddMode::Append,
        );
    }
    publish_charset_preference(vec![intern("japanese-jisx0208")]);
    let first = CapturedFontsetChain::from_data(revision(), &data, '月');
    let second = CapturedFontsetChain::from_data(revision(), &data, '水');
    assert_eq!(family(first.iter().next().unwrap()), Some("jis"));
    assert_eq!(family(second.iter().next().unwrap()), Some("jis"));
    // The reordered chain is shared by both captures. Compare the rendered
    // chain rather than the Arc identity: the order cache is keyed by the
    // process-wide policy revision, which parallel rows may advance between
    // the two captures.
    assert_eq!(first.specific, second.specific);
}

#[test]
fn capture_fontset_chain_preserves_custom_and_default_four_stage_groups() {
    use neovm_value::value::Value;

    crate::test_utils::init_test_tracing();
    super::super::reset_fontset_registry();

    let custom = super::super::new_fontset(
        "-*-*-*-*-*-*-*-*-*-*-*-*-fontset-worker4",
        &Value::NIL,
        super::super::FontsetLispTables::default(),
    )
    .expect("create custom fontset");
    super::super::set_fontset_font(
        &Value::string(&custom),
        &Value::fixnum('α' as i64),
        &Value::string("CustomAlpha"),
        None,
        super::super::FontsetLispTables::default(),
    )
    .expect("custom alpha");
    super::super::set_fontset_font(
        &Value::string(&custom),
        &Value::NIL,
        &Value::string("CustomFallback"),
        None,
        super::super::FontsetLispTables::default(),
    )
    .expect("custom fallback");
    super::super::set_fontset_font(
        &Value::string(DEFAULT_FONTSET_NAME),
        &Value::fixnum('α' as i64),
        &Value::string("DefaultAlpha"),
        None,
        super::super::FontsetLispTables::default(),
    )
    .expect("default alpha");
    super::super::set_fontset_font(
        &Value::string(DEFAULT_FONTSET_NAME),
        &Value::NIL,
        &Value::string("DefaultFallback"),
        None,
        super::super::FontsetLispTables::default(),
    )
    .expect("default fallback");

    let chain = capture_fontset_chain(Some(&custom), 'α').expect("capture custom chain");
    let groups = chain.rendering_stage_groups();
    assert!(groups.has_separate_default);
    assert_eq!(
        groups
            .base_specific
            .iter()
            .map(|(_, e)| family(e))
            .collect::<Vec<_>>(),
        vec![Some("CustomAlpha")]
    );
    assert_eq!(
        groups
            .default_specific
            .iter()
            .map(|(_, e)| family(e))
            .collect::<Vec<_>>(),
        vec![Some("DefaultAlpha")]
    );
    assert_eq!(
        groups
            .base_fallback
            .iter()
            .map(|(_, e)| family(e))
            .collect::<Vec<_>>(),
        vec![Some("CustomFallback")]
    );
    assert_eq!(
        groups
            .default_fallback
            .iter()
            .map(|(_, e)| family(e))
            .collect::<Vec<_>>(),
        vec![Some("DefaultFallback")]
    );

    let default_chain = capture_fontset_chain(None, 'α').expect("capture default chain");
    assert!(!default_chain.rendering_stage_groups().has_separate_default);
}
