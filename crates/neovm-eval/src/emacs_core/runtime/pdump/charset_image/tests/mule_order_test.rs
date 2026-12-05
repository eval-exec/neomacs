use super::*;

fn overlapping_registry() -> DumpCharsetRegistry {
    let info = |id, name: &str, code, mule_id, supplementary_p| DumpCharsetInfo {
        id,
        name_sym: Some(DumpSymId(if id == 0 { 42 } else { 43 })),
        name: Some(name.into()),
        dimension: 1,
        code_space: [code, 126, 0, 0, 0, 0, 0, 0],
        min_code: code,
        max_code: 126,
        iso_final_char: None,
        iso_revision: None,
        emacs_mule_id: Some(mule_id),
        ascii_compatible_p: false,
        supplementary_p,
        unified_p: false,
        invalid_code: None,
        unify_map: DumpValue::Nil,
        method: DumpCharsetMethod::Offset(0x1f300),
        plist_syms: Vec::new(),
        plist: Vec::new(),
    };
    DumpCharsetRegistry {
        charsets: vec![
            info(0, "mule-section-older", 33, 150, true),
            info(1, "mule-section-newer", 34, 151, false),
        ],
        priority_syms: Vec::new(),
        priority: vec!["mule-section-newer".into(), "mule-section-older".into()],
        emacs_mule_order_syms: Some(vec![DumpSymId(42), DumpSymId(43)]),
        emacs_mule_tables: empty_charset_registry().emacs_mule_tables,
        priority_identity_syms: Some(vec![DumpSymId(43), DumpSymId(42)]),
        alias_syms: Some(vec![(DumpSymId(42), DumpSymId(43))]),
        iso_designation_syms: Some(vec![((2, false, 65), DumpSymId(43))]),
        published_names: None,
        binding_slots: None,
        plist_slots: None,
        iso2022_members: None,
        plist_lisp: None,
        next_id: 2,
    }
}

#[test]
fn charset_section_mule_order_round_trip_keeps_definition_chronology() {
    let registry = overlapping_registry();
    let bytes = charset_section_bytes(&registry).expect("encode overlapping registry");
    assert_eq!(read_header(&bytes).expect("header").version, 8);
    let decoded = load_charset_section(&bytes).expect("decode overlapping registry");
    assert_eq!(
        decoded.emacs_mule_order_syms,
        registry.emacs_mule_order_syms
    );
    assert_eq!(decoded.priority, registry.priority);
    assert_eq!(
        decoded.priority_identity_syms,
        registry.priority_identity_syms
    );
    assert_eq!(decoded.alias_syms, registry.alias_syms);
    assert_eq!(decoded.iso_designation_syms, registry.iso_designation_syms);
    assert_eq!(format!("{decoded:?}"), format!("{registry:?}"));
}

#[test]
fn charset_section_mule_tables_keep_overwrites_and_old_slot_widths() {
    let mut registry = overlapping_registry();
    // Definition history: A owns private id 251, B overwrites it, then A
    // overwrites B. A later moves to direct id 150 and dimension 2. GNU
    // retains id 251 -> A and its old width 3; neither the current definition
    // (dimension 2, id 150) nor the priority/Mule lists can reconstruct it.
    registry.charsets[0].dimension = 2;
    registry.charsets[0].emacs_mule_id = Some(150);
    registry.charsets[1].dimension = 2;
    registry.charsets[1].emacs_mule_id = Some(251);
    let (names, widths) = &mut registry.emacs_mule_tables;
    names[251] = Some(DumpSymId(42));
    widths[251] = 3;
    names[150] = Some(DumpSymId(42));
    widths[150] = 3;

    let bytes = charset_section_bytes(&registry).expect("encode historical Mule slots");
    let decoded = load_charset_section(&bytes).expect("decode historical Mule slots");
    let (names, widths) = &decoded.emacs_mule_tables;
    assert_eq!(names.len(), 256);
    assert_eq!(widths.len(), 256);
    assert_eq!(names[251], Some(DumpSymId(42)));
    assert_eq!(widths[251], 3);
    assert_eq!(names[150], Some(DumpSymId(42)));
    assert_eq!(widths[150], 3);
    assert_eq!(names[0x9A], None);
    assert_eq!(widths[0x9A], 3);
    assert_eq!(names[0x9D], None);
    assert_eq!(widths[0x9D], 4);
    assert_eq!(decoded.emacs_mule_tables, registry.emacs_mule_tables);
}

#[test]
fn charset_section_rejects_versions_before_sequential_physical_ids() {
    let original = charset_section_bytes(&empty_charset_registry()).expect("encode registry");
    for version in 1..=7 {
        let mut bytes = original.clone();
        let mut header = read_header(&bytes).expect("current header");
        header.version = version;
        bytes[..HEADER_SIZE].copy_from_slice(bytemuck::bytes_of(&header));
        assert!(
            matches!(load_charset_section(&bytes), Err(DumpError::UnsupportedVersion(v)) if v == version)
        );
    }
}

#[test]
fn charset_section_rejects_malformed_mule_tables() {
    for (names, widths) in [(255, 256), (256, 255), (257, 256)] {
        let mut registry = empty_charset_registry();
        registry.emacs_mule_tables = (vec![None; names], vec![1; widths]);
        assert!(matches!(
            charset_section_bytes(&registry),
            Err(DumpError::SerializationError(_))
        ));
    }

    let original = charset_section_bytes(&empty_charset_registry()).expect("encode registry");
    // The empty required trailer has a count plus 256 (presence, width)
    // pairs; a malformed count must fail before allocation.
    let table_offset = original.len() - (8 + 2 * 256);
    for count in [0, 255, 257, u64::MAX] {
        let mut bytes = original.clone();
        bytes[table_offset..table_offset + 8].copy_from_slice(&count.to_ne_bytes());
        assert!(matches!(
            load_charset_section(&bytes),
            Err(DumpError::ImageFormatError(_))
        ));
    }

    let mut bytes = original;
    bytes.pop();
    let mut header = read_header(&bytes).expect("current header");
    header.payload_len -= 1;
    bytes[..HEADER_SIZE].copy_from_slice(bytemuck::bytes_of(&header));
    assert!(matches!(
        load_charset_section(&bytes),
        Err(DumpError::ImageFormatError(_))
    ));
}

#[test]
fn charset_section_rejects_mule_count_exceeding_payload() {
    let mut bytes =
        charset_section_bytes(&empty_charset_registry()).expect("encode empty registry");
    bytes[HEADER_SIZE..HEADER_SIZE + 8].copy_from_slice(&100_u64.to_ne_bytes());
    let err = load_charset_section(&bytes).expect_err("missing order symbol should fail");
    assert!(matches!(err, DumpError::ImageFormatError(_)));
}

#[test]
fn charset_section_rejects_identity_and_alias_counts_exceeding_payload() {
    let original = charset_section_bytes(&empty_charset_registry()).expect("encode empty registry");
    // Each absent optional count occupies eight bytes. The huge non-sentinel
    // count would overflow a Vec capacity if allocated before payload bounds
    // are checked; the new trailers must return a format error instead.
    for count_offset in [HEADER_SIZE + 8, HEADER_SIZE + 16, HEADER_SIZE + 24] {
        let mut bytes = original.clone();
        bytes[count_offset..count_offset + 8].copy_from_slice(&(u64::MAX - 1).to_ne_bytes());
        let err = load_charset_section(&bytes).expect_err("new trailer count exceeds payload");
        assert!(matches!(err, DumpError::ImageFormatError(_)));
    }
}

#[test]
fn charset_section_validates_dense_allocator_metadata_before_writing() {
    let corruptions: &[fn(&mut DumpCharsetRegistry)] = &[
        |r| r.priority_identity_syms = None,
        |r| r.next_id = -1,
        |r| r.next_id = i64::MAX,
        |r| r.next_id = MAX_CHARSET_COUNT + 1,
        |r| r.next_id = 1,
        |r| r.charsets[0].id = -1,
        |r| r.charsets[0].id = 2,
        |r| r.charsets[0].id = MAX_CHARSET_COUNT,
        |r| r.charsets[1].id = 0,
        |r| r.charsets[1].name_sym = r.charsets[0].name_sym,
        |r| {
            let mut extra = r.charsets[1].clone();
            extra.name_sym = None;
            extra.name = r.charsets[0].name.clone();
            r.charsets.push(extra);
        },
        |r| r.priority_identity_syms = Some(vec![DumpSymId(42), DumpSymId(42)]),
        |r| r.priority_identity_syms = Some(vec![DumpSymId(42), DumpSymId(99)]),
    ];
    for corrupt in corruptions {
        let mut registry = overlapping_registry();
        corrupt(&mut registry);
        assert!(
            matches!(
                charset_section_bytes(&registry),
                Err(DumpError::SerializationError(_))
            ),
            "{registry:?}"
        );
    }
}

#[test]
fn charset_section_rejects_invalid_allocator_frontiers_and_ids_on_read() {
    let registry = overlapping_registry();
    let original = charset_section_bytes(&registry).unwrap();
    for next_id in [-1, 1, 3, i64::MAX] {
        let mut bytes = original.clone();
        let mut header = read_header(&bytes).unwrap();
        header.next_id = next_id;
        bytes[..HEADER_SIZE].copy_from_slice(bytemuck::bytes_of(&header));
        assert!(
            matches!(load_charset_section(&bytes), Err(DumpError::ImageFormatError(ref message)) if message.contains("frontier"))
        );
    }
    let mut first_entry = Vec::new();
    write_charset_info(&mut first_entry, &registry.charsets[0]).unwrap();
    for (offset, id) in [
        (HEADER_SIZE, -1_i64),
        (HEADER_SIZE, 2),
        (HEADER_SIZE + first_entry.len(), 0),
    ] {
        let mut bytes = original.clone();
        bytes[offset..offset + 8].copy_from_slice(&id.to_ne_bytes());
        assert!(
            matches!(load_charset_section(&bytes), Err(DumpError::ImageFormatError(ref message)) if message.contains("physical ID"))
        );
    }
}

#[test]
fn charset_section_rejects_absent_duplicate_or_missing_physical_members_on_read() {
    let registry = overlapping_registry();
    let original = charset_section_bytes(&registry).unwrap();
    // Locate the physical-member payload using the same codecs as the writer;
    // this is after charset records, public priority, and the Mule order.
    let mut prefix = Vec::new();
    for entry in &registry.charsets {
        write_charset_info(&mut prefix, entry).unwrap();
    }
    for symbol in &registry.priority_syms {
        write_u32(&mut prefix, symbol.0);
    }
    for name in &registry.priority {
        write_string(&mut prefix, name).unwrap();
    }
    write_optional_symbols(&mut prefix, &registry.emacs_mule_order_syms, "order").unwrap();
    let first_member = HEADER_SIZE + prefix.len() + 8;
    for member in [42_u32, 99] {
        let mut bytes = original.clone();
        bytes[first_member..first_member + 4].copy_from_slice(&member.to_ne_bytes());
        assert!(
            matches!(load_charset_section(&bytes), Err(DumpError::ImageFormatError(ref message)) if message.contains("physical member"))
        );
    }
    let empty = empty_charset_registry();
    let mut bytes = charset_section_bytes(&empty).unwrap();
    // Empty order and empty physical membership are each one u64 count.
    let members_count = HEADER_SIZE + 8;
    bytes[members_count..members_count + 8].copy_from_slice(&ABSENT_EMACS_MULE_ORDER.to_ne_bytes());
    assert!(
        matches!(load_charset_section(&bytes), Err(DumpError::ImageFormatError(ref message)) if message.contains("requires physical membership"))
    );
}

#[test]
fn charset_section_alias_clones_share_ids_without_creating_physical_slots() {
    let mut registry = overlapping_registry();
    let mut alias = registry.charsets[0].clone();
    alias.name_sym = Some(DumpSymId(99));
    alias.name = Some("materialized-alias".into());
    registry
        .alias_syms
        .as_mut()
        .unwrap()
        .push((DumpSymId(99), DumpSymId(42)));
    registry.charsets.push(alias);
    let bytes = charset_section_bytes(&registry).unwrap();
    let decoded = load_charset_section(&bytes).unwrap();
    assert_eq!(decoded.next_id, 2);
    assert_eq!(
        decoded.priority_identity_syms,
        registry.priority_identity_syms
    );
    assert_eq!(decoded.charsets[2].id, 0);
}

#[test]
fn charset_section_rejects_dangling_physical_references() {
    let corruptions: &[fn(&mut DumpCharsetRegistry)] = &[
        |r| r.emacs_mule_tables.0[251] = Some(DumpSymId(99)),
        |r| r.emacs_mule_order_syms = Some(vec![DumpSymId(99)]),
        |r| r.iso_designation_syms = Some(vec![((1, false, 65), DumpSymId(99))]),
        |r| r.published_names = Some(vec![(DumpSymId(99), DumpSymId(42))]),
        |r| r.alias_syms = Some(vec![(DumpSymId(42), DumpSymId(99))]),
        |r| {
            r.binding_slots = Some(vec![(DumpSymId(42), DumpSymId(99), 0)]);
            r.plist_slots = Some(vec![None]);
        },
        |r| r.iso2022_members = Some(vec![DumpSymId(99)]),
    ];
    for corrupt in corruptions {
        let mut registry = overlapping_registry();
        corrupt(&mut registry);
        assert!(
            matches!(charset_section_bytes(&registry), Err(DumpError::SerializationError(ref message)) if message.contains("no physical member"))
        );
    }
    // Independently corrupt a symbol in the on-disk Mule table. A current
    // header cannot hide a dangling physical reference from the reader.
    let mut registry = overlapping_registry();
    registry.emacs_mule_tables.0[251] = Some(DumpSymId(42));
    let mut bytes = charset_section_bytes(&registry).unwrap();
    let mut trailer = Vec::new();
    write_mule_tables(&mut trailer, &registry.emacs_mule_tables).unwrap();
    let table = bytes.len() - trailer.len();
    let identity = table + 8 + 251 * 2 + 1;
    bytes[identity..identity + 4].copy_from_slice(&99_u32.to_ne_bytes());
    assert!(
        matches!(load_charset_section(&bytes), Err(DumpError::ImageFormatError(ref message)) if message.contains("no physical member"))
    );
}

#[test]
fn charset_metadata_checks_direct_symbol_bounds_without_rebinding_history() {
    let mut registry = overlapping_registry();
    registry.published_names = Some(vec![(DumpSymId(42), DumpSymId(99))]);
    // Published spelling may bind elsewhere or be absent from bindings;
    // only the symbol-table slot bound is required.
    assert!(validate_symbol_bounds(&registry, 100).is_ok());
    assert!(matches!(
        validate_symbol_bounds(&registry, 99),
        Err(DumpError::ImageFormatError(_))
    ));
    registry.published_names = None;
    registry.charsets[0].unify_map = DumpValue::Symbol(DumpSymId(99));
    assert!(matches!(
        validate_symbol_bounds(&registry, 99),
        Err(DumpError::ImageFormatError(_))
    ));
}

#[test]
fn charset_section_rejects_legacy_string_record_shadowing_a_physical_symbol() {
    let registry = overlapping_registry();
    let mut extra = registry.charsets[1].clone();
    extra.name_sym = None;
    extra.name = registry.charsets[0].name.clone();
    // The trailing legacy spelling names slot0 but carries slot1's ID.
    // The old converter would intern it and overwrite slot0's metadata.
    let bytes = append_charset_record_for_test(&registry, &extra).unwrap();
    assert!(
        matches!(load_charset_section(&bytes), Err(DumpError::ImageFormatError(ref message)) if message.contains("symbol ID for every entry"))
    );
}

#[test]
fn charset_section_rejects_orphan_and_mismatched_materialized_aliases() {
    let mut registry = overlapping_registry();
    let mut extra = registry.charsets[0].clone();
    extra.name_sym = Some(DumpSymId(99));
    extra.name = Some("extra-alias".into());
    // Merely claiming an allocated ID is not proof this is an alias clone.
    let bytes = append_charset_record_for_test(&registry, &extra).unwrap();
    assert!(
        matches!(load_charset_section(&bytes), Err(DumpError::ImageFormatError(ref message)) if message.contains("no captured binding"))
    );
    let mut orphan = registry.clone();
    orphan.charsets.push(extra.clone());
    assert!(
        matches!(charset_section_bytes(&orphan), Err(DumpError::SerializationError(ref message)) if message.contains("no captured binding"))
    );

    registry
        .alias_syms
        .as_mut()
        .unwrap()
        .push((DumpSymId(99), DumpSymId(42)));
    extra.id = 1;
    let bytes = append_charset_record_for_test(&registry, &extra).unwrap();
    assert!(
        matches!(load_charset_section(&bytes), Err(DumpError::ImageFormatError(ref message)) if message.contains("ID differs"))
    );
    registry.charsets.push(extra);
    assert!(
        matches!(charset_section_bytes(&registry), Err(DumpError::SerializationError(ref message)) if message.contains("ID differs"))
    );
}

#[test]
fn charset_section_alias_clone_uses_captured_slots_instead_of_alias_mirror() {
    let mut registry = overlapping_registry();
    let mut extra = registry.charsets[0].clone();
    extra.name_sym = Some(DumpSymId(99));
    extra.name = Some("captured-slot-alias".into());
    registry.charsets.push(extra);
    registry.binding_slots = Some(vec![
        (DumpSymId(42), DumpSymId(43), 1),
        (DumpSymId(43), DumpSymId(43), 1),
        (DumpSymId(99), DumpSymId(42), 0),
    ]);
    registry.plist_slots = Some(vec![None, None]);
    // Physical42 already publicly aliases43. The clone's captured target42
    // and slot are authoritative; neither target chains nor the alias mirror
    // may replace it with43 (which has a different physical ID).
    registry
        .alias_syms
        .as_mut()
        .unwrap()
        .push((DumpSymId(99), DumpSymId(43)));
    let bytes = charset_section_bytes(&registry).unwrap();
    assert_eq!(load_charset_section(&bytes).unwrap().charsets[2].id, 0);
    registry.charsets[2].id = 1;
    assert!(
        matches!(charset_section_bytes(&registry), Err(DumpError::SerializationError(ref message)) if message.contains("ID differs"))
    );
}

#[test]
fn charset_section_rejects_incomplete_or_dangling_binding_slot_tables() {
    for (bindings, slots) in [
        (Some(Vec::new()), None),
        (None, Some(Vec::new())),
        (
            Some(vec![(DumpSymId(99), DumpSymId(42), 0)]),
            Some(Vec::new()),
        ),
    ] {
        let mut registry = overlapping_registry();
        registry.binding_slots = bindings;
        registry.plist_slots = slots;
        assert!(matches!(
            charset_section_bytes(&registry),
            Err(DumpError::SerializationError(_))
        ));
    }
}
