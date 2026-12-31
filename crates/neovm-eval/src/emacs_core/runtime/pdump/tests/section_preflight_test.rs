//! Loader preflight must reject incompatible sections before global interning.
use super::*;
use neovm_value::heap_types::LispString;
use neovm_value::intern::lookup_interned;
use types::{DumpNameId, DumpSymbolEntry, DumpSymbolTable, DumpValue};

const BAD_SECTION_VERSION: u32 = u32::MAX;

fn minimal_sections(sentinel: &str) -> Vec<(DumpSectionKind, Vec<u8>)> {
    let state = empty_context_state();
    let symbols = DumpSymbolTable {
        names: vec![LispString::from_utf8(sentinel)],
        symbols: vec![DumpSymbolEntry {
            name: DumpNameId(0),
            canonical: true,
        }],
        multibyte_ascii: Vec::new(),
    };
    let mut charsets = charset_image::empty_charset_registry();
    // Modern physical membership is explicit, even for an empty registry.
    charsets.priority_identity_syms = Some(Vec::new());
    charsets.next_id = 0;
    let roots = roots_image::DumpRootState {
        dynamic: Vec::new(),
        lexenv: DumpValue::Nil,
        features: Vec::new(),
        require_stack: Vec::new(),
        loads_in_progress: Vec::new(),
        standard_syntax_table: DumpValue::Nil,
        syntax_code_objects: DumpValue::Nil,
        standard_category_table: DumpValue::Nil,
        current_local_map: DumpValue::Nil,
        current_global_map: DumpValue::Nil,
    };
    vec![
        (
            DumpSectionKind::SymbolTable,
            symbol_table_image::symbol_table_section_bytes(&symbols).unwrap(),
        ),
        (
            DumpSectionKind::ObjectStarts,
            object_starts::build_object_starts(&state.tagged_heap).unwrap(),
        ),
        (
            DumpSectionKind::ObjectExtra,
            object_extra::build_object_extra(&[], &[]).unwrap(),
        ),
        (
            DumpSectionKind::Obarray,
            obarray_image::obarray_section_bytes(&state.obarray).unwrap(),
        ),
        (
            DumpSectionKind::CharsetRegistry,
            charset_image::charset_section_bytes(&charsets).unwrap(),
        ),
        (
            DumpSectionKind::CodingSystems,
            coding_system_image::coding_system_section_bytes(&state.coding_systems).unwrap(),
        ),
        (
            DumpSectionKind::FaceTable,
            face_image::face_table_section_bytes(&state.face_table).unwrap(),
        ),
        (
            DumpSectionKind::Buffers,
            buffer_image::buffer_manager_section_bytes(&state.buffers).unwrap(),
        ),
        (
            DumpSectionKind::Roots,
            roots_image::roots_section_bytes(&roots).unwrap(),
        ),
        (
            DumpSectionKind::Autoloads,
            autoloads_image::autoloads_section_bytes(&state.autoloads).unwrap(),
        ),
        (
            DumpSectionKind::RuntimeManagers,
            runtime_managers_image::runtime_managers_section_bytes(
                &runtime_managers_image::RuntimeManagersState::from_context_state(&state),
            )
            .unwrap(),
        ),
        // A writable mapped heap is required before the old reader will
        // inspect ValueRelocations; zero objects need no actual heap words.
        (
            DumpSectionKind::HeapImage,
            vec![0; std::mem::size_of::<usize>()],
        ),
        (
            DumpSectionKind::ValueRelocations,
            value_fixups::value_fixups_section_bytes(&[]).unwrap(),
        ),
    ]
}

fn write_sections(path: &Path, sections: &[(DumpSectionKind, Vec<u8>)]) {
    let borrowed: Vec<_> = sections
        .iter()
        .map(|(kind, bytes)| ImageSection {
            kind: *kind,
            flags: 0,
            bytes,
        })
        .collect();
    mmap_image::write_image(path, &borrowed).expect("write minimal image");
}

fn reject_section_version_before_interning(kind: DumpSectionKind) {
    crate::test_utils::init_test_tracing();
    let proof = crate::test_utils::unit_runtime();
    // Construct a dump spelling directly; interning it here would defeat
    // the regression's evidence of global mutation on a failed load.
    let sentinel = format!("neovm-pdump-preflight-20028-never-interned-{kind:?}");
    assert!(lookup_interned(&sentinel).is_none());
    let mut sections = minimal_sections(&sentinel);
    let (_, payload) = sections
        .iter_mut()
        .find(|(found, _)| *found == kind)
        .unwrap();
    // Every independently versioned section has magic[16], then u32 version.
    payload[16..20].copy_from_slice(&BAD_SECTION_VERSION.to_ne_bytes());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("incompatible-section.pdump");
    write_sections(&path, &sections);

    let error = match load_from_dump_with_proof(&path, proof) {
        Ok(_) => panic!("incompatible {kind:?} section was accepted"),
        Err(error) => error,
    };
    match kind {
        // Preserve these codecs' existing diagnostic contracts.
        DumpSectionKind::ObjectStarts | DumpSectionKind::ObjectExtra => {
            assert!(
                matches!(error, DumpError::ImageFormatError(ref message) if message.contains("version mismatch")),
                "{error}"
            );
        }
        DumpSectionKind::SymbolTable
        | DumpSectionKind::Obarray
        | DumpSectionKind::CharsetRegistry
        | DumpSectionKind::CodingSystems
        | DumpSectionKind::FaceTable
        | DumpSectionKind::Buffers
        | DumpSectionKind::Roots
        | DumpSectionKind::Autoloads
        | DumpSectionKind::RuntimeManagers
        | DumpSectionKind::ValueRelocations => assert!(
            matches!(error, DumpError::UnsupportedVersion(BAD_SECTION_VERSION)),
            "{error}"
        ),
        DumpSectionKind::Metadata
        | DumpSectionKind::HeapImage
        | DumpSectionKind::Relocations
        | DumpSectionKind::EmacsRelocations
        | DumpSectionKind::RuntimeState => panic!("{kind:?} has no active section-version codec"),
    }
    assert!(
        lookup_interned(&sentinel).is_none(),
        "failed {kind:?} load changed the process-global interner"
    );
}

macro_rules! section_version_cases {
    ($($name:ident => $kind:ident),* $(,)?) => {
        $(#[test]
        fn $name() {
            reject_section_version_before_interning(DumpSectionKind::$kind);
        })*
    };
}

section_version_cases! {
    pdump_preflight_symbol_table_before_interning => SymbolTable,
    pdump_preflight_object_starts_before_interning => ObjectStarts,
    pdump_preflight_object_extra_before_interning => ObjectExtra,
    pdump_preflight_obarray_before_interning => Obarray,
    pdump_preflight_charset_before_interning => CharsetRegistry,
    pdump_preflight_coding_before_interning => CodingSystems,
    pdump_preflight_face_before_interning => FaceTable,
    pdump_preflight_buffers_before_interning => Buffers,
    pdump_preflight_roots_before_interning => Roots,
    pdump_preflight_autoloads_before_interning => Autoloads,
    pdump_preflight_runtime_managers_before_interning => RuntimeManagers,
    pdump_preflight_value_relocations_before_interning => ValueRelocations,
}

#[test]
fn pdump_preflight_duplicate_kind_cannot_hide_second_section() {
    crate::test_utils::init_test_tracing();
    let proof = crate::test_utils::unit_runtime();
    let sentinel = "neovm-pdump-preflight-20028-never-interned-duplicate";
    assert!(lookup_interned(sentinel).is_none());
    let mut sections = minimal_sections(sentinel);
    let index = sections
        .iter()
        .position(|(kind, _)| *kind == DumpSectionKind::CharsetRegistry)
        .unwrap();
    let mut hidden = sections[index].1.clone();
    hidden[16..20].copy_from_slice(&BAD_SECTION_VERSION.to_ne_bytes());
    sections.insert(index + 1, (DumpSectionKind::CharsetRegistry, hidden));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("duplicate-section.pdump");
    write_sections(&path, &sections);

    let error = match load_from_dump_with_proof(&path, proof) {
        Ok(_) => panic!("duplicate charset section was accepted"),
        Err(error) => error,
    };
    assert!(
        matches!(error, DumpError::ImageFormatError(ref message) if message.contains("duplicate")),
        "{error}"
    );
    assert!(
        lookup_interned(sentinel).is_none(),
        "duplicate sections changed the process-global interner"
    );
}

#[test]
fn pdump_preflight_rejects_allocator_metadata_before_interning() {
    crate::test_utils::init_test_tracing();
    let proof = crate::test_utils::unit_runtime();
    let sentinel = "neovm-pdump-preflight-20028-never-interned-frontier";
    assert!(lookup_interned(sentinel).is_none());
    let mut sections = minimal_sections(sentinel);
    let (_, payload) = sections
        .iter_mut()
        .find(|(kind, _)| *kind == DumpSectionKind::CharsetRegistry)
        .unwrap();
    // CharsetHeader: magic[16], version/header_size, three u64 counts,
    // then next_id. Its declared frontier is independent of payload length.
    payload[48..56].copy_from_slice(&i64::MAX.to_ne_bytes());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad-allocator.pdump");
    write_sections(&path, &sections);
    let error = match load_from_dump_with_proof(&path, proof) {
        Ok(_) => panic!("invalid allocator frontier accepted"),
        Err(error) => error,
    };
    assert!(
        matches!(error, DumpError::ImageFormatError(ref message) if message.contains("frontier")),
        "{error}"
    );
    assert!(lookup_interned(sentinel).is_none());
}

#[test]
fn pdump_preflight_requires_each_mandatory_section_before_interning() {
    crate::test_utils::init_test_tracing();
    let proof = crate::test_utils::unit_runtime();
    for missing in [
        DumpSectionKind::SymbolTable,
        DumpSectionKind::ObjectStarts,
        DumpSectionKind::ObjectExtra,
        DumpSectionKind::Obarray,
        DumpSectionKind::CharsetRegistry,
        DumpSectionKind::CodingSystems,
        DumpSectionKind::FaceTable,
        DumpSectionKind::Buffers,
        DumpSectionKind::Roots,
        DumpSectionKind::Autoloads,
        DumpSectionKind::RuntimeManagers,
    ] {
        let sentinel = format!("neovm-pdump-preflight-20028-never-interned-missing-{missing:?}");
        assert!(lookup_interned(&sentinel).is_none());
        let mut sections = minimal_sections(&sentinel);
        sections.retain(|(kind, _)| *kind != missing);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing-section.pdump");
        write_sections(&path, &sections);
        let error = match load_from_dump_with_proof(&path, proof) {
            Ok(_) => panic!("missing {missing:?} section accepted"),
            Err(error) => error,
        };
        assert!(
            matches!(error, DumpError::ImageFormatError(ref message) if message.contains("missing")),
            "{error}"
        );
        assert!(lookup_interned(&sentinel).is_none());
    }
}

#[test]
fn pdump_preflight_refuses_retired_sections_before_interning() {
    crate::test_utils::init_test_tracing();
    let proof = crate::test_utils::unit_runtime();
    for retired in [
        DumpSectionKind::Metadata,
        DumpSectionKind::EmacsRelocations,
        DumpSectionKind::RuntimeState,
    ] {
        let sentinel = format!("neovm-pdump-preflight-20028-never-interned-retired-{retired:?}");
        assert!(lookup_interned(&sentinel).is_none());
        let mut sections = minimal_sections(&sentinel);
        sections.push((retired, Vec::new()));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("retired-section.pdump");
        write_sections(&path, &sections);
        let error = match load_from_dump_with_proof(&path, proof) {
            Ok(_) => panic!("retired {retired:?} section accepted"),
            Err(error) => error,
        };
        assert!(
            matches!(error, DumpError::ImageFormatError(ref message) if message.contains("retired")),
            "{error}"
        );
        assert!(lookup_interned(&sentinel).is_none());
    }
}

#[test]
fn pdump_preflight_accepts_current_sections_without_interning() {
    let sentinel = "neovm-pdump-preflight-20028-never-interned-valid";
    assert!(lookup_interned(sentinel).is_none());
    let mut sections = minimal_sections(sentinel);
    sections.push((DumpSectionKind::Relocations, Vec::new()));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("current-sections.pdump");
    write_sections(&path, &sections);
    let image = mmap_image::load_image(&path).unwrap();
    let charsets = preflight_image_sections(&image).expect("all current headers are valid");
    assert_eq!(charsets.next_id, 0);
    assert!(lookup_interned(sentinel).is_none());
}

#[test]
fn pdump_preflight_rejects_charset_symbol_bounds_before_interning() {
    crate::test_utils::init_test_tracing();
    let proof = crate::test_utils::unit_runtime();
    let sentinel = "neovm-pdump-preflight-20028-never-interned-symbol-bounds";
    assert!(lookup_interned(sentinel).is_none());
    let mut sections = minimal_sections(sentinel);
    let mut registry = charset_image::empty_charset_registry();
    // Public priority can contain aliases, so this is not an allocator
    // membership error. It must still fit the single dump symbol slot.
    registry.priority_syms = vec![types::DumpSymId(1)];
    let (_, payload) = sections
        .iter_mut()
        .find(|(kind, _)| *kind == DumpSectionKind::CharsetRegistry)
        .unwrap();
    *payload = charset_image::charset_section_bytes(&registry).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad-symbol-bounds.pdump");
    write_sections(&path, &sections);
    let error = match load_from_dump_with_proof(&path, proof) {
        Ok(_) => panic!("out-of-range charset symbol accepted"),
        Err(error) => error,
    };
    assert!(
        matches!(error, DumpError::ImageFormatError(ref message) if message.contains("symbol table")),
        "{error}"
    );
    assert!(lookup_interned(sentinel).is_none());
}

fn reject_extra_charset_before_interning(
    suffix: &str,
    configure: fn(&mut charset_image::DumpCharsetRegistry, &mut charset_image::DumpCharsetInfo),
    expected: &str,
) {
    crate::test_utils::init_test_tracing();
    let proof = crate::test_utils::unit_runtime();
    let sentinel = format!("neovm-pdump-preflight-never-interned-{suffix}");
    let second = format!("{sentinel}-second");
    let extra_name = format!("{sentinel}-extra");
    for name in [&sentinel, &second, &extra_name] {
        assert!(lookup_interned(name).is_none());
    }
    let mut sections = minimal_sections(&sentinel);
    let symbols = DumpSymbolTable {
        names: [&sentinel, &second, &extra_name]
            .into_iter()
            .map(|name| LispString::from_utf8(name))
            .collect(),
        symbols: (0..3)
            .map(|index| DumpSymbolEntry {
                name: DumpNameId(index),
                canonical: true,
            })
            .collect(),
        multibyte_ascii: Vec::new(),
    };
    let mut registry = charset_image::empty_charset_registry();
    registry.priority_identity_syms = Some(vec![types::DumpSymId(0), types::DumpSymId(1)]);
    registry.next_id = 2;
    let info = |id, name, symbol| charset_image::DumpCharsetInfo {
        id,
        name_sym: Some(types::DumpSymId(symbol)),
        name: Some(name),
        dimension: 1,
        code_space: [33, 126, 0, 0, 0, 0, 0, 0],
        min_code: 33,
        max_code: 126,
        iso_final_char: None,
        iso_revision: None,
        emacs_mule_id: None,
        ascii_compatible_p: false,
        supplementary_p: false,
        unified_p: false,
        invalid_code: None,
        unify_map: DumpValue::Nil,
        method: charset_image::DumpCharsetMethod::Offset(0x2600),
        plist_syms: Vec::new(),
        plist: Vec::new(),
    };
    registry.charsets = vec![info(0, sentinel.clone(), 0), info(1, second.clone(), 1)];
    let mut extra = info(1, extra_name.clone(), 2);
    configure(&mut registry, &mut extra);
    for (kind, payload) in &mut sections {
        if *kind == DumpSectionKind::SymbolTable {
            *payload = symbol_table_image::symbol_table_section_bytes(&symbols).unwrap();
        } else if *kind == DumpSectionKind::CharsetRegistry {
            *payload = charset_image::append_charset_record_for_test(&registry, &extra).unwrap();
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("extra-charset-record.pdump");
    write_sections(&path, &sections);
    let error = match load_from_dump_with_proof(&path, proof) {
        Ok(_) => panic!("invalid extra charset record accepted"),
        Err(error) => error,
    };
    assert!(
        matches!(error, DumpError::ImageFormatError(ref message) if message.contains(expected)),
        "{error}"
    );
    for name in [&sentinel, &second, &extra_name] {
        assert!(lookup_interned(name).is_none());
    }
}

#[test]
fn pdump_preflight_rejects_legacy_charset_shadow_before_interning() {
    reject_extra_charset_before_interning(
        "legacy-shadow",
        |registry, extra| {
            extra.name_sym = None;
            extra.name = registry.charsets[0].name.clone();
        },
        "symbol ID for every entry",
    );
}

#[test]
fn pdump_preflight_rejects_orphan_charset_before_interning() {
    reject_extra_charset_before_interning("orphan-alias", |_, _| {}, "no captured binding");
}

#[test]
fn pdump_preflight_rejects_mismatched_alias_id_before_interning() {
    reject_extra_charset_before_interning(
        "bad-alias-id",
        |registry, _| {
            registry.alias_syms = Some(vec![(types::DumpSymId(2), types::DumpSymId(0))]);
        },
        "ID differs",
    );
}
