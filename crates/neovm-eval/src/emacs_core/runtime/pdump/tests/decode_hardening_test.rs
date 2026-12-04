use super::super::{convert, types};
use neovm_value::heap_types::LispString;
use neovm_value::intern::SymId;

const DUMP_SYMBOL: types::DumpSymId = types::DumpSymId(0);

/// Installs the one-symbol dump-local remap for this test thread and clears
/// it on every exit path. The marker keeps the guard on its creating thread.
#[must_use = "keep the symbol remap alive until decoding finishes"]
struct SymbolRemap {
    runtime_symbol: SymId,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

static_assertions::assert_not_impl_any!(SymbolRemap: Send, Sync);

impl SymbolRemap {
    #[doc(hidden)]
    pub fn new(name: &str) -> Self {
        let names = [LispString::from_unibyte(name.as_bytes().to_vec())];
        convert::load_symbol_table_parts(&names, &[0], &[true]).unwrap();
        Self {
            runtime_symbol: convert::load_sym_id(&DUMP_SYMBOL),
            _thread: std::marker::PhantomData,
        }
    }
}

impl Drop for SymbolRemap {
    fn drop(&mut self) {
        convert::finish_load_interner();
    }
}

fn empty_heap() -> types::DumpTaggedHeap {
    types::DumpTaggedHeap {
        objects: Vec::new(),
        mapped_cons: Vec::new(),
        mapped_floats: Vec::new(),
        mapped_strings: Vec::new(),
        mapped_veclikes: Vec::new(),
        mapped_slots: Vec::new(),
    }
}

fn symbol_data() -> types::DumpSymbolData {
    types::DumpSymbolData {
        redirect: 0,
        trapped_write: 0,
        interned: 0,
        declared_special: false,
        val: types::DumpSymbolVal::Plain(types::DumpValue::Nil),
        function: types::DumpValue::Unbound,
        plist: types::DumpValue::Nil,
    }
}

fn residual_obarray(data: types::DumpSymbolData) -> types::DumpObarray {
    types::DumpObarray {
        symbols: vec![(DUMP_SYMBOL, data)],
        global_members: Vec::new(),
        function_unbound: Vec::new(),
        function_epoch: 0,
        plain_rows: None,
    }
}

#[test]
fn pdump_rejects_masked_trapped_write_corruption() {
    use super::super::DumpError;
    let _symbols = SymbolRemap::new("pdump-invalid-trapped-write");
    for code in [3, 0x80, u8::MAX] {
        let heap = empty_heap();
        let mut decoder = convert::LoadDecoder::new(&heap);
        let mut data = symbol_data();
        data.trapped_write = code;
        let error = convert::load_obarray(&mut decoder, &residual_obarray(data)).unwrap_err();
        assert!(
            matches!(error, DumpError::InvalidSymbolTrappedWrite(source) if source.number == code)
        );
    }
}

#[test]
fn pdump_rejects_masked_interned_corruption() {
    use super::super::DumpError;
    let _symbols = SymbolRemap::new("pdump-invalid-interned");
    for code in [3, 0x80, u8::MAX] {
        let heap = empty_heap();
        let mut decoder = convert::LoadDecoder::new(&heap);
        let mut data = symbol_data();
        data.interned = code;
        let error = convert::load_obarray(&mut decoder, &residual_obarray(data)).unwrap_err();
        assert!(matches!(error, DumpError::InvalidSymbolInterned(source) if source.number == code));
    }
}

fn row_obarray() -> types::DumpObarray {
    types::DumpObarray {
        symbols: Vec::new(),
        global_members: Vec::new(),
        function_unbound: Vec::new(),
        function_epoch: 0,
        plain_rows: Some((0, 1)),
    }
}

fn row_words() -> [usize; 4] {
    let mut head = [0; 8];
    head[..4].copy_from_slice(&DUMP_SYMBOL.0.to_le_bytes());
    [
        usize::from_ne_bytes(head),
        neovm_value::value::Value::NIL.bits(),
        neovm_value::value::Value::UNBOUND.bits(),
        neovm_value::value::Value::NIL.bits(),
    ]
}

#[test]
fn pdump_rejects_masked_row_flag_corruption() {
    use super::super::DumpError;
    let _symbols = SymbolRemap::new("pdump-invalid-row-trapped-write");
    for code in [3, 0x80, u8::MAX] {
        for field in [5, 6] {
            let heap = empty_heap();
            let mut words = row_words();
            let mut head = words[0].to_ne_bytes();
            head[field] = code;
            words[0] = usize::from_ne_bytes(head);
            let bytes = bytemuck::cast_slice_mut(&mut words);
            // SAFETY: `words` stays live for the duration of `decoder`.
            let view = unsafe { super::super::mapped_heap::MappedHeapView::from_mut_slice(bytes) };
            let mut decoder = convert::LoadDecoder::new_with_mapped_heap(&heap, Some(view));
            let error = convert::load_obarray(&mut decoder, &row_obarray()).unwrap_err();
            match field {
                5 => assert!(
                    matches!(error, DumpError::InvalidSymbolTrappedWrite(source) if source.number == code)
                ),
                6 => assert!(
                    matches!(error, DumpError::InvalidSymbolInterned(source) if source.number == code)
                ),
                _ => unreachable!(),
            }
        }
    }
}

// Root cause 1: apply after existing masked-byte tests have demonstrated red.
#[test]
fn pdump_preserves_typed_enum_decode_sources() {
    use super::super::DumpError;
    use neovm_value::symbol::{SymbolInterned, SymbolTrappedWrite};
    use std::error::Error;

    let error = DumpError::from(SymbolTrappedWrite::try_from(3).unwrap_err());
    assert_eq!(
        error
            .source()
            .unwrap()
            .downcast_ref::<num_enum::TryFromPrimitiveError<SymbolTrappedWrite>>()
            .unwrap()
            .number,
        3
    );
    let error = DumpError::from(SymbolInterned::try_from(3).unwrap_err());
    assert_eq!(
        error
            .source()
            .unwrap()
            .downcast_ref::<num_enum::TryFromPrimitiveError<SymbolInterned>>()
            .unwrap()
            .number,
        3
    );
    let error = DumpError::from(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
    assert_eq!(
        error
            .source()
            .unwrap()
            .downcast_ref::<std::io::Error>()
            .unwrap()
            .kind(),
        std::io::ErrorKind::UnexpectedEof
    );
}

#[test]
fn pdump_localized_rebuild_preserves_validated_symbol_flags() {
    let _harness = crate::test_utils::unit_harness();
    use neovm_value::symbol::{SymbolInterned, SymbolRedirect, SymbolTrappedWrite};
    let _symbols = SymbolRemap::new("pdump-localized-validated-flags");
    for code in u8::MIN..=u8::MAX {
        let (Ok(trapped_write), Ok(interned)) = (
            SymbolTrappedWrite::try_from(code),
            SymbolInterned::try_from(code),
        ) else {
            continue;
        };
        let heap = empty_heap();
        let mut decoder = convert::LoadDecoder::new(&heap);
        let mut data = symbol_data();
        data.redirect = SymbolRedirect::Localized.into();
        data.trapped_write = trapped_write.into();
        data.interned = interned.into();
        data.declared_special = true;
        data.val = types::DumpSymbolVal::Localized {
            default: types::DumpValue::Nil,
            local_if_set: false,
            forwarder: None,
        };
        let obarray = convert::load_obarray(&mut decoder, &residual_obarray(data)).unwrap();
        let symbol = obarray.get_by_id(_symbols.runtime_symbol).unwrap();
        assert_eq!(symbol.redirect(), SymbolRedirect::Localized);
        assert_eq!(symbol.trapped_write(), trapped_write);
        assert_eq!(symbol.flags().interned(), interned);
        assert!(symbol.flags().declared_special());
    }
}

#[test]
fn pdump_rejects_unknown_row_redirect() {
    use super::super::DumpError;
    let _symbols = SymbolRemap::new("pdump-invalid-row-redirect");
    let heap = empty_heap();
    let mut words = row_words();
    let mut head = words[0].to_ne_bytes();
    head[4] = 0x80;
    words[0] = usize::from_ne_bytes(head);
    let bytes = bytemuck::cast_slice_mut(&mut words);
    // SAFETY: `words` stays live for the duration of `decoder`.
    let view = unsafe { super::super::mapped_heap::MappedHeapView::from_mut_slice(bytes) };
    let mut decoder = convert::LoadDecoder::new_with_mapped_heap(&heap, Some(view));
    let error = convert::load_obarray(&mut decoder, &row_obarray()).unwrap_err();
    assert!(matches!(error, DumpError::InvalidSymbolRedirect(source) if source.number == 0x80));
}
#[test]
fn pdump_rejects_residual_redirect_descriptor_mismatch() {
    use super::super::DumpError;
    let _symbols = SymbolRemap::new("pdump-mismatched-symbol-redirect");
    let heap = empty_heap();
    let mut decoder = convert::LoadDecoder::new(&heap);
    let mut data = symbol_data();
    data.redirect = u8::from(neovm_value::symbol::SymbolRedirect::Varalias);
    let error = convert::load_obarray(&mut decoder, &residual_obarray(data)).unwrap_err();
    assert!(matches!(
        error,
        DumpError::SymbolRedirectMismatch {
            expected: neovm_value::symbol::SymbolRedirect::Plainval,
            found: neovm_value::symbol::SymbolRedirect::Varalias
        }
    ));
}

#[test]
fn pdump_rejects_residual_only_redirect_in_fixed_row() {
    use super::super::DumpError;
    let _symbols = SymbolRemap::new("pdump-residual-only-fixed-row");
    let heap = empty_heap();
    let mut words = row_words();
    let mut head = words[0].to_ne_bytes();
    head[4] = u8::from(neovm_value::symbol::SymbolRedirect::Localized);
    words[0] = usize::from_ne_bytes(head);
    let bytes = bytemuck::cast_slice_mut(&mut words);
    // SAFETY: `words` stays live for the duration of `decoder`.
    let view = unsafe { super::super::mapped_heap::MappedHeapView::from_mut_slice(bytes) };
    let mut decoder = convert::LoadDecoder::new_with_mapped_heap(&heap, Some(view));
    let error = convert::load_obarray(&mut decoder, &row_obarray()).unwrap_err();
    assert!(matches!(
        error,
        DumpError::InvalidObarrayRowRedirect(neovm_value::symbol::SymbolRedirect::Localized)
    ));
}

#[test]
fn pdump_rejects_non_boolean_declared_special_in_fixed_row() {
    use super::super::DumpError;
    let _symbols = SymbolRemap::new("pdump-invalid-row-declared-special");
    let heap = empty_heap();
    let mut words = row_words();
    let mut head = words[0].to_ne_bytes();
    head[7] = 2;
    words[0] = usize::from_ne_bytes(head);
    let bytes = bytemuck::cast_slice_mut(&mut words);
    // SAFETY: `words` stays live for the duration of `decoder`.
    let view = unsafe { super::super::mapped_heap::MappedHeapView::from_mut_slice(bytes) };
    let mut decoder = convert::LoadDecoder::new_with_mapped_heap(&heap, Some(view));
    let error = convert::load_obarray(&mut decoder, &row_obarray()).unwrap_err();
    assert!(matches!(error, DumpError::InvalidObarrayDeclaredSpecial(2)));
}

#[test]
fn pdump_short_heap_batch_cannot_return_a_value_word_pointer() {
    let mut bytes = [0u8; std::mem::size_of::<usize>()];
    for len in 0..bytes.len() {
        // SAFETY: `bytes` stays live for the duration of `view`.
        let view =
            unsafe { super::super::mapped_heap::MappedHeapView::from_mut_slice(&mut bytes[..len]) };
        let batch = view.value_word_batch().unwrap();
        // Inspect validation only: never dereference the invalid pointer
        // returned by the old saturated maximum.
        assert!(matches!(
            batch.word_ptr(0),
            Err(super::super::DumpError::MappedHeapTooShort)
        ));
    }
}

#[test]
fn pdump_short_heap_cannot_return_a_value_word_pointer() {
    let mut bytes = [0u8; std::mem::size_of::<usize>()];
    for len in 0..bytes.len() {
        // SAFETY: `bytes` stays live for the duration of `view`.
        let view =
            unsafe { super::super::mapped_heap::MappedHeapView::from_mut_slice(&mut bytes[..len]) };
        assert!(matches!(
            view.value_word_ptr(0),
            Err(super::super::DumpError::MappedHeapTooShort)
        ));
    }
}

#[test]
fn pdump_rejects_overflowing_fixed_symbol_row_range() {
    let heap = empty_heap();
    for (offset, count) in [(u64::MAX, 1), (0, u64::MAX)] {
        let mut words = [0usize; 4];
        // SAFETY: `words` stays live for the duration of `decoder`.
        let view = unsafe {
            super::super::mapped_heap::MappedHeapView::from_mut_slice(bytemuck::cast_slice_mut(
                &mut words,
            ))
        };
        let mut decoder = convert::LoadDecoder::new_with_mapped_heap(&heap, Some(view));
        let mut obarray = row_obarray();
        obarray.plain_rows = Some((offset, count));
        let error = convert::load_obarray(&mut decoder, &obarray).unwrap_err();
        assert!(
            matches!(error, super::super::DumpError::InvalidObarrayRowRange { offset: found_offset, count: found_count } if found_offset == offset && found_count == count)
        );
    }
}

#[test]
fn pdump_rejects_unknown_residual_redirect() {
    let _symbols = SymbolRemap::new("pdump-invalid-residual-redirect");
    let heap = empty_heap();
    let mut decoder = convert::LoadDecoder::new(&heap);
    let mut data = symbol_data();
    data.redirect = u8::MAX;
    let error = convert::load_obarray(&mut decoder, &residual_obarray(data)).unwrap_err();
    assert!(
        matches!(error, super::super::DumpError::InvalidSymbolRedirect(source) if source.number == u8::MAX)
    );
}

// Root cause 3: wire identity test + compile-time layout/thread pins.
#[test]
fn pdump_obarray_row_head_has_portable_little_endian_bytes() {
    use super::super::mapped_heap::ObarrayRowHead;
    let id = types::DumpSymId(0x7856_3412);
    let mut data = symbol_data();
    data.redirect = 1;
    data.trapped_write = 2;
    data.interned = 1;
    data.declared_special = true;
    let head = ObarrayRowHead::new(id, &data);
    assert_eq!(
        bytemuck::bytes_of(&head),
        &[0x12, 0x34, 0x56, 0x78, 1, 2, 1, 1]
    );
    let decoded: ObarrayRowHead = bytemuck::pod_read_unaligned(bytemuck::bytes_of(&head));
    assert_eq!(decoded.symbol_id().0, id.0);
    assert_eq!(
        decoded.redirect().unwrap(),
        neovm_value::symbol::SymbolRedirect::Varalias
    );
    assert_eq!(
        decoded.trapped_write().unwrap(),
        neovm_value::symbol::SymbolTrappedWrite::Trapped
    );
    assert_eq!(
        decoded.interned().unwrap(),
        neovm_value::symbol::SymbolInterned::Interned
    );
    assert!(decoded.declared_special().unwrap());
}

/// A member entry that names a slot with no symbol row must surface as the
/// typed dump error in every profile: release builds run no membership
/// pre-pass, so the restore loop itself has to report it (not panic).
#[test]
fn pdump_rejects_global_member_without_a_symbol_row() {
    use super::super::DumpError;
    let _symbols = SymbolRemap::new("pdump-missing-global-member");
    let heap = empty_heap();
    let mut decoder = convert::LoadDecoder::new(&heap);
    let mut dob = residual_obarray(symbol_data());
    dob.symbols.clear();
    dob.global_members = vec![DUMP_SYMBOL];
    let error = convert::load_obarray(&mut decoder, &dob).unwrap_err();
    assert!(
        matches!(
            &error,
            DumpError::DeserializationError(message)
                if message.contains("global member references missing symbol slot")
        ),
        "{error:?}"
    );
}

/// Same for the function-unbound list, whose restore loop is separate.
#[test]
fn pdump_rejects_function_unbound_without_a_symbol_row() {
    use super::super::DumpError;
    let _symbols = SymbolRemap::new("pdump-missing-function-unbound");
    let heap = empty_heap();
    let mut decoder = convert::LoadDecoder::new(&heap);
    let mut dob = residual_obarray(symbol_data());
    dob.symbols.clear();
    dob.function_unbound = vec![DUMP_SYMBOL];
    let error = convert::load_obarray(&mut decoder, &dob).unwrap_err();
    assert!(
        matches!(
            &error,
            DumpError::DeserializationError(message)
                if message.contains("function-unbound entry references missing symbol slot")
        ),
        "{error:?}"
    );
}

#[test]
fn pdump_rejects_truncated_fixed_symbol_row() {
    let _symbols = SymbolRemap::new("pdump-truncated-fixed-symbol-row");
    let heap = empty_heap();
    let full = row_words();
    let mut words = [full[0], full[1], full[2]];
    let bytes = bytemuck::cast_slice_mut(&mut words);
    // SAFETY: `words` stays live for the duration of `decoder`.
    let view = unsafe { super::super::mapped_heap::MappedHeapView::from_mut_slice(bytes) };
    let mut decoder = convert::LoadDecoder::new_with_mapped_heap(&heap, Some(view));
    let error = convert::load_obarray(&mut decoder, &row_obarray()).unwrap_err();
    assert!(matches!(
        error,
        super::super::DumpError::ImageFormatError(_)
    ));
}

/// One valid graph in the one-symbol dump domain installed by SymbolRemap.
/// No runtime slot/generation ID or missing-symbol fallback is involved.
fn coding_graph(aliases: types::DumpAliasList) -> types::DumpCodingSystemManager {
    types::DumpCodingSystemManager {
        attrs: vec![types::DumpCodingAttrs {
            base_name_sym: DUMP_SYMBOL,
            coding_type_sym: DUMP_SYMBOL,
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
        }],
        specs: vec![types::DumpCodingSpec {
            attrs: 0,
            eol: types::DumpRegisteredEol::Fixed(types::DumpFixedEol::Unix),
            aliases,
        }],
        bindings: vec![(DUMP_SYMBOL, 0)],
        definition_order_syms: vec![DUMP_SYMBOL],
        priority_syms: Vec::new(),
        keyboard_coding_sym: Some(DUMP_SYMBOL),
        terminal_coding_sym: Some(DUMP_SYMBOL),
        sjis_coding_sym: None,
        big5_coding_sym: None,
    }
}

#[test]
fn pdump_coding_preflight_rejects_symbol_outside_installed_dump_map() {
    use super::super::DumpError;
    let symbols = SymbolRemap::new("utf-8");
    let heap = empty_heap();
    let mut decoder = convert::LoadDecoder::new(&heap);
    let mut graph = coding_graph(types::DumpAliasList::Pending(vec![DUMP_SYMBOL]));

    // Both checks must succeed first: an absent remap must not make this test
    // pass simply because every ID, including the valid one, is rejected.
    convert::validate_coding_system_manager_dump(&decoder, &graph)
        .expect("valid graph belongs to the installed one-symbol map");
    let baseline = convert::load_coding_system_manager(&mut decoder, &graph)
        .expect("valid metadata and binding restore through the installed remap");
    assert_eq!(
        baseline.registry_snapshot().attrs[0].base_name,
        symbols.runtime_symbol
    );

    // Only this metadata field changes; attrs/spec local indices stay valid.
    graph.attrs[0].base_name_sym = types::DumpSymId(1);
    let error = convert::validate_coding_system_manager_dump(&decoder, &graph).unwrap_err();
    assert!(matches!(error, DumpError::ImageFormatError(message)
        if message.contains("coding symbol 1 is outside dump symbol table")));
    let error = convert::load_coding_system_manager(&mut decoder, &graph)
        .err()
        .expect("normal converter rejects the out-of-domain symbol too");
    assert!(matches!(error, DumpError::ImageFormatError(message)
        if message.contains("coding symbol 1 is outside dump symbol table")));
}

#[test]
fn pdump_coding_restore_rejects_missing_and_wrong_kind_alias_heap_references() {
    use super::super::DumpError;
    use neovm_text::emacs_core::coding::AliasList;
    let _harness = crate::test_utils::unit_harness();
    let symbols = SymbolRemap::new("utf-8");
    let mut heap = empty_heap();
    heap.objects = vec![
        types::DumpHeapObject::Cons {
            car: types::DumpValue::Symbol(DUMP_SYMBOL),
            cdr: types::DumpValue::Nil,
        },
        types::DumpHeapObject::Vector(Vec::new()),
    ];
    let mut decoder = convert::LoadDecoder::new(&heap);
    let graph = coding_graph(types::DumpAliasList::Materialized(types::DumpValue::Cons(
        types::DumpHeapRef { index: 0 },
    )));
    convert::validate_coding_system_manager_dump(&decoder, &graph)
        .expect("valid alias references a cons in the installed heap domain");
    decoder
        .preload_tagged_heap()
        .expect("preload the two valid fixture objects");
    let baseline = convert::load_coding_system_manager(&mut decoder, &graph)
        .expect("valid materialized alias head restores");
    let native = baseline.registry_snapshot();
    let AliasList::Materialized(head) = &native.specs[0].aliases else {
        panic!("restoration must keep the materialized alias object");
    };
    assert!(head.is_cons());
    assert_eq!(
        head.cons_car().as_bare_symbol_id(),
        Some(symbols.runtime_symbol)
    );
    assert!(head.cons_cdr().is_nil());

    // Keep the Cons wire tag and every local graph index; change only its
    // global object ID to the first slot beyond this heap's two objects.
    let mut outside = graph.clone();
    outside.specs[0].aliases =
        types::DumpAliasList::Materialized(types::DumpValue::Cons(types::DumpHeapRef { index: 2 }));
    let error = convert::validate_coding_system_manager_dump(&decoder, &outside).unwrap_err();
    assert!(matches!(error, DumpError::ImageFormatError(message)
        if message.contains("coding heap reference 2 is outside dump object table")));
    let error = convert::load_coding_system_manager(&mut decoder, &outside)
        .err()
        .expect("normal converter refuses the missing object before loading it");
    assert!(matches!(error, DumpError::ImageFormatError(message)
        if message.contains("coding heap reference 2 is outside dump object table")));

    // Slot 1 is in range but is a vector. Bounds-only preflight succeeds;
    // actual conversion must reject it as a cons rather than accept a list
    // solely because the serialized reference claims that kind.
    let mut wrong_kind = graph;
    wrong_kind.specs[0].aliases =
        types::DumpAliasList::Materialized(types::DumpValue::Cons(types::DumpHeapRef { index: 1 }));
    convert::validate_coding_system_manager_dump(&decoder, &wrong_kind)
        .expect("wrong-kind ID is deliberately within both installed domains");
    let error = convert::load_coding_system_manager(&mut decoder, &wrong_kind)
        .err()
        .expect("a vector cannot be restored as the alias cons head");
    assert!(matches!(error, DumpError::ImageFormatError(message)
        if message.contains("coding value tag disagrees with referenced heap object")));
}
