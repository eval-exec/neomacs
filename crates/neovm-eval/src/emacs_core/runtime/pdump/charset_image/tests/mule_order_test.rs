use super::*;

fn overlapping_registry() -> DumpCharsetRegistry {
    let info = |id, name: &str, code, mule_id, supplementary_p| DumpCharsetInfo {
        id,
        name_sym: None,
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
            info(920, "mule-section-older", 33, 150, true),
            info(921, "mule-section-newer", 34, 151, false),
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
        next_id: 922,
    }
}

#[test]
fn charset_section_mule_order_round_trip_keeps_definition_chronology() {
    let registry = overlapping_registry();
    let bytes = charset_section_bytes(&registry).expect("encode overlapping registry");
    assert_eq!(read_header(&bytes).expect("header").version, 7);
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
fn charset_section_rejects_versions_without_required_mule_tables() {
    let original = charset_section_bytes(&empty_charset_registry()).expect("encode registry");
    for version in 1..7 {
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
