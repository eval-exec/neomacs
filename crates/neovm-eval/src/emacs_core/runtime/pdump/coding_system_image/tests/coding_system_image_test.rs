use super::super::types::DumpHeapRef;
use super::*;

fn attrs(base: u32) -> DumpCodingAttrs {
    DumpCodingAttrs {
        base_name_sym: DumpSymId(base),
        coding_type_sym: DumpSymId(2),
        mnemonic: u32::from('U'),
        ascii_compatible_p: true,
        charset_list_syms: Vec::new(),
        post_read_conversion_sym: None,
        pre_write_conversion_sym: None,
        default_char: None,
        for_unibyte: false,
        properties_syms: Vec::new(),
        int_properties: Vec::new(),
        bootstrap_recipe: None,
    }
}

fn one_spec_manager() -> DumpCodingSystemManager {
    let mut manager = empty_coding_system_manager();
    manager.attrs.push(attrs(1));
    manager.specs.push(DumpCodingSpec {
        attrs: 0,
        eol: DumpRegisteredEol::Fixed(DumpFixedEol::Unix),
        aliases: DumpAliasList::Pending(vec![DumpSymId(1)]),
    });
    manager.bindings.push((DumpSymId(1), 0));
    manager.definition_order_syms.push(DumpSymId(1));
    manager
}

fn one_spec_offset() -> usize {
    let mut bytes = Vec::new();
    write_attrs(&mut bytes, &attrs(1)).unwrap();
    HEADER_SIZE + bytes.len()
}

fn update_header(bytes: &mut [u8], update: impl FnOnce(&mut CodingHeader)) {
    let mut header = read_header(bytes).unwrap();
    update(&mut header);
    bytes[..HEADER_SIZE].copy_from_slice(bytemuck::bytes_of(&header));
}

#[test]
fn coding_system_section_round_trips_shared_graph_and_alias_identity() {
    let shared_list = DumpValue::Cons(DumpHeapRef { index: 77 });
    let mut old = attrs(1);
    old.charset_list_syms = vec![DumpSymId(4), DumpSymId(5)];
    old.post_read_conversion_sym = Some(DumpSymId(6));
    old.pre_write_conversion_sym = Some(DumpSymId(7));
    old.default_char = Some('?');
    old.properties_syms = vec![(DumpSymId(8), shared_list.clone())];
    old.int_properties = vec![(9, DumpValue::Vector(DumpHeapRef { index: 10 }))];
    old.bootstrap_recipe = Some(DumpBootstrapCodecRecipe::Utf8 {
        bom: DumpCodecBom::Auto,
    });
    // A new definition has the same base NAME but independent attrs identity.
    let mut new = attrs(1);
    new.for_unibyte = true;
    new.bootstrap_recipe = Some(DumpBootstrapCodecRecipe::EncodingRs {
        canonical_label: encoding_rs::WINDOWS_1252.name().into(),
        source_charset: Some(DumpSymId(12)),
    });
    let manager = DumpCodingSystemManager {
        attrs: vec![old, new],
        specs: vec![
            DumpCodingSpec {
                attrs: 0,
                eol: DumpRegisteredEol::Subsidiaries([DumpSymId(20), DumpSymId(21), DumpSymId(22)]),
                aliases: DumpAliasList::Pending(vec![DumpSymId(1), DumpSymId(30), DumpSymId(30)]),
            },
            DumpCodingSpec {
                attrs: 0,
                eol: DumpRegisteredEol::Fixed(DumpFixedEol::Dos),
                aliases: DumpAliasList::Materialized(shared_list),
            },
            DumpCodingSpec {
                attrs: 1,
                eol: DumpRegisteredEol::Fixed(DumpFixedEol::Mac),
                aliases: DumpAliasList::Pending(vec![DumpSymId(1)]),
            },
        ],
        bindings: vec![(DumpSymId(30), 0), (DumpSymId(31), 1), (DumpSymId(1), 2)],
        definition_order_syms: vec![DumpSymId(1), DumpSymId(31), DumpSymId(30)],
        priority_syms: vec![DumpSymId(31), DumpSymId(30), DumpSymId(31)],
        keyboard_coding_sym: Some(DumpSymId(30)),
        terminal_coding_sym: Some(DumpSymId(1)),
        sjis_coding_sym: Some(DumpSymId(31)),
        big5_coding_sym: None,
    };
    let bytes = coding_system_section_bytes(&manager).expect("encode coding graph");
    let decoded = load_coding_system_section(&bytes).expect("decode coding graph");
    assert_eq!(format!("{decoded:?}"), format!("{manager:?}"));
    assert_eq!(decoded.specs[0].attrs, decoded.specs[1].attrs);
    assert_ne!(decoded.specs[1].attrs, decoded.specs[2].attrs);
    assert!(matches!(
        decoded.specs[1].aliases,
        DumpAliasList::Materialized(DumpValue::Cons(DumpHeapRef { index: 77 }))
    ));
    // The wire preserves the existing object reference; it does not build a
    // separate alias list outside the surrounding DumpEncoder's object graph.
    assert!(matches!(
        decoded.attrs[0].properties_syms[0].1,
        DumpValue::Cons(DumpHeapRef { index: 77 })
    ));
    assert_eq!(coding_system_section_bytes(&decoded).unwrap(), bytes);
}

#[test]
fn coding_system_section_round_trips_empty_graph_and_unaligned_input() {
    let bytes = coding_system_section_bytes(&empty_coding_system_manager()).unwrap();
    let mut unaligned = vec![0xff];
    unaligned.extend_from_slice(&bytes);
    let decoded = load_coding_system_section(&unaligned[1..]).unwrap();
    assert!(decoded.attrs.is_empty());
    assert!(decoded.specs.is_empty());
    assert!(decoded.bindings.is_empty());
}

#[test]
fn coding_system_section_rejects_old_and_future_versions() {
    for version in [2u32, 3, 4, 6] {
        let mut bytes = coding_system_section_bytes(&empty_coding_system_manager()).unwrap();
        bytes[16..20].copy_from_slice(&version.to_ne_bytes());
        assert!(
            matches!(load_coding_system_section(&bytes), Err(DumpError::UnsupportedVersion(v)) if v == version)
        );
    }
    // Even a legacy prefix too short for the v5 header reports the cutover,
    // rather than trying to interpret v2 fields as graph counts.
    let mut legacy = CODING_MAGIC.to_vec();
    legacy.extend_from_slice(&2u32.to_ne_bytes());
    assert!(matches!(
        load_coding_system_section(&legacy),
        Err(DumpError::UnsupportedVersion(2))
    ));
}

#[test]
fn coding_system_section_rejects_bad_magic_and_header_ranges() {
    let original = coding_system_section_bytes(&one_spec_manager()).unwrap();
    let mut bytes = original.clone();
    bytes[0] ^= 1;
    assert!(load_coding_system_section(&bytes).is_err());
    for update in [
        |header: &mut CodingHeader| header.header_size += 8,
        |header: &mut CodingHeader| header.payload_offset += 1,
        |header: &mut CodingHeader| header.payload_len = u64::MAX,
    ] {
        let mut bytes = original.clone();
        update_header(&mut bytes, update);
        assert!(load_coding_system_section(&bytes).is_err());
    }
    let mut bytes = original.clone();
    bytes.push(0);
    assert!(load_coding_system_section(&bytes).is_err());
    update_header(&mut bytes, |header| header.payload_len += 1);
    assert!(load_coding_system_section(&bytes).is_err());
}

#[test]
fn coding_system_section_rejects_every_truncated_prefix() {
    let bytes = coding_system_section_bytes(&one_spec_manager()).unwrap();
    for end in 0..bytes.len() {
        assert!(
            load_coding_system_section(&bytes[..end]).is_err(),
            "accepted truncated prefix {end}"
        );
    }
}

#[test]
fn coding_system_section_rejects_unbounded_table_and_nested_counts() {
    let original = coding_system_section_bytes(&one_spec_manager()).unwrap();
    let mut bytes = original.clone();
    update_header(&mut bytes, |header| header.attrs_count = u64::MAX);
    assert!(load_coding_system_section(&bytes).is_err());
    let mut bytes = original;
    // The charset count follows base/type/mnemonic u32s and one bool.
    bytes[HEADER_SIZE + 13..HEADER_SIZE + 21].copy_from_slice(&u64::MAX.to_ne_bytes());
    assert!(load_coding_system_section(&bytes).is_err());
}

#[test]
fn coding_system_section_rejects_out_of_bounds_graph_ids_on_read_and_write() {
    let mut manager = one_spec_manager();
    manager.specs[0].attrs = 1;
    assert!(coding_system_section_bytes(&manager).is_err());
    manager.specs[0].attrs = 0;
    manager.bindings[0].1 = 1;
    assert!(coding_system_section_bytes(&manager).is_err());
    manager.bindings[0].1 = 0;
    let original = coding_system_section_bytes(&manager).unwrap();
    let spec_start = one_spec_offset();
    let mut bytes = original.clone();
    bytes[spec_start..spec_start + 4].copy_from_slice(&1u32.to_ne_bytes());
    assert!(load_coding_system_section(&bytes).is_err());
    let mut bytes = original;
    let binding_spec_offset = spec_start + 19 + 4;
    bytes[binding_spec_offset..binding_spec_offset + 4].copy_from_slice(&1u32.to_ne_bytes());
    assert!(load_coding_system_section(&bytes).is_err());
}

#[test]
fn coding_system_section_rejects_duplicate_map_rows_but_not_alias_names() {
    let mut manager = one_spec_manager();
    manager.bindings.push((DumpSymId(1), 0));
    assert!(coding_system_section_bytes(&manager).is_err());
    // Make the wire valid, then corrupt the second binding name to duplicate
    // the first: loading must reject instead of silently overwriting a map.
    manager.bindings[1].0 = DumpSymId(2);
    let mut bytes = coding_system_section_bytes(&manager).unwrap();
    let second_binding = one_spec_offset() + 19 + 8;
    bytes[second_binding..second_binding + 4].copy_from_slice(&1u32.to_ne_bytes());
    assert!(load_coding_system_section(&bytes).is_err());
    manager.bindings.pop();
    manager.attrs[0].properties_syms = vec![
        (DumpSymId(9), DumpValue::Nil),
        (DumpSymId(9), DumpValue::True),
    ];
    assert!(coding_system_section_bytes(&manager).is_err());
    manager.attrs[0].properties_syms.clear();
    manager.attrs[0].int_properties = vec![(9, DumpValue::Nil), (9, DumpValue::True)];
    assert!(coding_system_section_bytes(&manager).is_err());
}

#[test]
fn coding_system_section_rejects_invalid_mnemonics_bools_and_alias_tags() {
    let original = coding_system_section_bytes(&one_spec_manager()).unwrap();
    let mut bytes = original.clone();
    bytes[HEADER_SIZE + 8..HEADER_SIZE + 12].copy_from_slice(&0x400000u32.to_ne_bytes());
    assert!(load_coding_system_section(&bytes).is_err());
    let mut bytes = original.clone();
    bytes[HEADER_SIZE + 12] = 2;
    assert!(load_coding_system_section(&bytes).is_err());
    let mut bytes = original;
    bytes[one_spec_offset() + 6] = 255;
    assert!(load_coding_system_section(&bytes).is_err());
}

#[test]
fn bootstrap_recipes_round_trip_all_variants_without_public_name_lookup() {
    let mut recipes = vec![
        DumpBootstrapCodecRecipe::RawText,
        DumpBootstrapCodecRecipe::RawTextMultibyte,
        DumpBootstrapCodecRecipe::EmacsMule,
        DumpBootstrapCodecRecipe::Ascii,
        DumpBootstrapCodecRecipe::EncodingRs {
            canonical_label: "windows-1252".into(),
            source_charset: None,
        },
    ];
    for codec in [
        DumpSingleByteCodec::Iso8859_1,
        DumpSingleByteCodec::Iso8859_9,
        DumpSingleByteCodec::Iso8859_15,
    ] {
        recipes.push(DumpBootstrapCodecRecipe::SingleByte(codec));
    }
    for bom in [
        DumpCodecBom::Without,
        DumpCodecBom::Declared,
        DumpCodecBom::Auto,
    ] {
        recipes.push(DumpBootstrapCodecRecipe::Utf8 { bom });
        for endian in [DumpCodecEndian::Big, DumpCodecEndian::Little] {
            recipes.push(DumpBootstrapCodecRecipe::Utf16 { endian, bom });
        }
    }
    for recipe in recipes {
        let mut manager = one_spec_manager();
        manager.attrs[0].bootstrap_recipe = Some(recipe);
        let decoded =
            load_coding_system_section(&coding_system_section_bytes(&manager).unwrap()).unwrap();
        assert_eq!(
            format!("{:?}", decoded.attrs[0].bootstrap_recipe),
            format!("{:?}", manager.attrs[0].bootstrap_recipe)
        );
    }
}

#[test]
fn bootstrap_recipe_rejects_unknown_and_noncanonical_encoding_labels() {
    for label in ["utf8", "not-an-encoding", "", " WINDOWS-1252 "] {
        let recipe = DumpBootstrapCodecRecipe::EncodingRs {
            canonical_label: label.into(),
            source_charset: None,
        };
        let mut manager = one_spec_manager();
        manager.attrs[0].bootstrap_recipe = Some(recipe.clone());
        assert!(coding_system_section_bytes(&manager).is_err());
        let mut bytes = Vec::new();
        write_recipe(&mut bytes, Some(&recipe)).unwrap();
        assert!(read_recipe(&mut Cursor::new(&bytes)).is_err());
    }
}

#[test]
fn coding_system_section_rejects_empty_alias_heads_on_write_and_read() {
    let mut manager = one_spec_manager();
    manager.specs[0].aliases = DumpAliasList::Pending(Vec::new());
    assert!(coding_system_section_bytes(&manager).is_err());
    manager.specs[0].aliases = DumpAliasList::Materialized(DumpValue::Nil);
    assert!(coding_system_section_bytes(&manager).is_err());

    let original = coding_system_section_bytes(&one_spec_manager()).unwrap();
    let alias_start = one_spec_offset() + 6;
    let alias_end = one_spec_offset() + 19;
    let mut empty_pending = vec![0];
    write_u64(&mut empty_pending, 0);
    let mut nil_materialized = vec![1];
    write_value(&mut nil_materialized, &DumpValue::Nil).unwrap();
    for replacement in [empty_pending, nil_materialized] {
        let mut bytes = original.clone();
        let removed = alias_end - alias_start - replacement.len();
        drop(bytes.splice(alias_start..alias_end, replacement));
        update_header(&mut bytes, |header| header.payload_len -= removed as u64);
        assert!(load_coding_system_section(&bytes).is_err());
    }
}

#[test]
fn coding_system_section_preserves_full_emacs_mnemonic_domain() {
    for code in [0, 0xd800, 0x110000, 0x3fff80, 0x3fffff] {
        let mut manager = one_spec_manager();
        manager.attrs[0].mnemonic = code;
        let bytes = coding_system_section_bytes(&manager).expect("full Emacs mnemonic encodes");
        let decoded = load_coding_system_section(&bytes).expect("full Emacs mnemonic decodes");
        assert_eq!(decoded.attrs[0].mnemonic, code);
        assert_eq!(coding_system_section_bytes(&decoded).unwrap(), bytes);
    }
}

#[test]
fn coding_system_section_rejects_out_of_range_mnemonics_on_read_and_write() {
    for code in [0x400000, u32::MAX] {
        let mut manager = one_spec_manager();
        manager.attrs[0].mnemonic = code;
        assert!(matches!(
            coding_system_section_bytes(&manager),
            Err(DumpError::ImageFormatError(_))
        ));
        let mut bytes = coding_system_section_bytes(&one_spec_manager()).unwrap();
        // Fixed base/type IDs precede the unchanged four-byte mnemonic slot.
        bytes[HEADER_SIZE + 8..HEADER_SIZE + 12].copy_from_slice(&code.to_ne_bytes());
        assert!(matches!(
            load_coding_system_section(&bytes),
            Err(DumpError::ImageFormatError(_))
        ));
    }
}
