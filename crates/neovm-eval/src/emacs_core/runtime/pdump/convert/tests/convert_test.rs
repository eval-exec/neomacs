use super::*;

/// A fixnum or a vector is not a bytecode object. The helper must refuse
/// before it casts the header to `ByteCodeObj` and writes a slot word.
#[test]
fn install_restored_bytecode_slot_object_rejects_a_non_bytecode_value() {
    crate::test_utils::init_test_tracing();
    // SAFETY: test exercises the non-bytecode early-return rejection path.
    assert!(
        !unsafe {
            LoadDecoder::install_restored_bytecode_slot_object(
                Value::fixnum(3),
                ByteCodeSlotObject::Code,
                Value::fixnum(1),
            )
        },
        "a fixnum is not a bytecode object"
    );
    let vector = Value::make_vector(vec![Value::fixnum(9), Value::fixnum(8)]);
    let before = vector.as_vector_data().expect("vector slots").at(0);
    // SAFETY: test exercises the non-bytecode early-return rejection path.
    assert!(
        !unsafe {
            LoadDecoder::install_restored_bytecode_slot_object(
                vector,
                ByteCodeSlotObject::Code,
                Value::fixnum(1),
            )
        },
        "a vector is not a bytecode object"
    );
    assert_eq!(vector.as_vector_data().expect("vector slots").at(0), before);
}

/// Same hole on the stub publish path: a non-bytecode value returns
/// before any `ByteCodeObj` read, and a vector's slots stay unchanged.
#[test]
fn materialize_and_publish_stub_refuses_a_non_bytecode_value() {
    crate::test_utils::init_test_tracing();
    materialize_and_publish_stub(Value::fixnum(3));
    let vector = Value::make_vector(vec![Value::fixnum(9), Value::fixnum(8)]);
    let before = vector.as_vector_data().expect("vector slots").at(0);
    materialize_and_publish_stub(vector);
    assert_eq!(vector.as_vector_data().expect("vector slots").at(0), before);
}

/// P5: `populate_bytecode_from_extras` must verify that `value` is a
/// `ByteCodeObj` matching `id`'s mapped bytecode span before reading stub
/// bytes or materializing.
#[test]
fn populate_bytecode_from_extras_rejects_mismatched_or_non_bytecode_value() {
    use neovm_value::tagged::header::{ByteCodeObj, VecLikeHeader, VecLikeType};
    use neovm_value::tagged::pdump_image::BytecodeExtras;

    crate::test_utils::init_test_tracing();
    let mut runtime_heap = Box::new(neovm_value::tagged::gc::TaggedHeap::new());
    neovm_value::tagged::gc::set_tagged_heap(&mut runtime_heap);

    struct SymIdentityGuard(bool);
    impl Drop for SymIdentityGuard {
        fn drop(&mut self) {
            PDUMP_LOAD_SYM_IDENTITY.with(|flag| flag.set(self.0));
        }
    }
    let _guard = SymIdentityGuard(PDUMP_LOAD_SYM_IDENTITY.with(|flag| flag.replace(true)));

    let obj_len = std::mem::size_of::<ByteCodeObj>();
    let extras_len = std::mem::size_of::<BytecodeExtras>();
    let span_len = obj_len + extras_len;
    let align = std::mem::align_of::<ByteCodeObj>().max(16);
    let stride = (span_len + align - 1) & !(align - 1);
    let mut backing = vec![0u128; (stride * 2).div_ceil(std::mem::size_of::<u128>())];
    let bytes: &mut [u8] = bytemuck::cast_slice_mut(&mut backing);

    let stub_template = crate::emacs_core::pdump::mapped_heap::baked_stub_template(extras_len);
    let data_offset = std::mem::offset_of!(ByteCodeObj, data);
    let mut extras: BytecodeExtras = bytemuck::Zeroable::zeroed();
    extras.params_kind = super::super::types::DumpFunctionParamsKind::Named as u8;
    let extras_bytes = bytemuck::bytes_of(&extras);

    for slot_idx in 0..2 {
        let base = slot_idx * stride;
        // SAFETY: `bytes` is 16-byte aligned and `base` is aligned to `ByteCodeObj`.
        unsafe {
            std::ptr::write(
                bytes.as_mut_ptr().add(base).cast::<VecLikeHeader>(),
                VecLikeHeader::new(VecLikeType::ByteCode),
            );
        }
        bytes[base + data_offset..base + data_offset + stub_template.len()]
            .copy_from_slice(&stub_template);
        bytes[base + obj_len..base + obj_len + extras_len].copy_from_slice(extras_bytes);
    }

    let heap = DumpTaggedHeap {
        objects: vec![DumpHeapObject::Free, DumpHeapObject::Free],
        mapped_cons: Vec::new(),
        mapped_floats: Vec::new(),
        mapped_strings: Vec::new(),
        mapped_veclikes: vec![
            Some(DumpVecLikeSpan {
                offset: 0,
                len: span_len as u64,
            }),
            Some(DumpVecLikeSpan {
                offset: stride as u64,
                len: span_len as u64,
            }),
        ],
        mapped_slots: Vec::new(),
    };
    // SAFETY: `backing` stays live for the duration of `decoder`.
    let mapped = unsafe { MappedHeapView::from_mut_slice(bytes) };
    let mut decoder = LoadDecoder::new_with_mapped_heap(&heap, Some(mapped));

    let id0 = TaggedHeapRef { index: 0 };
    let id1 = TaggedHeapRef { index: 1 };
    let ptr0 = decoder
        .mapped_typed_object_for_object::<ByteCodeObj>(id0, "bytecode")
        .expect("object 0 span")
        .expect("object 0 ptr");
    let ptr1 = decoder
        .mapped_typed_object_for_object::<ByteCodeObj>(id1, "bytecode")
        .expect("object 1 span")
        .expect("object 1 ptr");
    // SAFETY: both pointers address initialized ByteCodeObj headers in `bytes`.
    let value0 = unsafe { Value::from_veclike_ptr(ptr0.cast::<VecLikeHeader>()) };
    let value1 = unsafe { Value::from_veclike_ptr(ptr1.cast::<VecLikeHeader>()) };
    assert_eq!(value0.veclike_type(), Some(VecLikeType::ByteCode));
    assert_eq!(value1.veclike_type(), Some(VecLikeType::ByteCode));
    assert_ne!(value0.bits(), value1.bits());

    // Passing object 1's ByteCodeObj for id 0 must be rejected even though
    // value1 itself has valid baked stub bytes.
    let mismatch = decoder.populate_bytecode_from_extras(id0, value1);
    assert!(
        matches!(mismatch, Err(DumpError::ImageFormatError(_))),
        "populate_bytecode_from_extras must reject a ByteCodeObj belonging to another id, got {mismatch:?}"
    );

    // Non-bytecode values must also be rejected before any ByteCodeObj read.
    let fixnum_err = decoder.populate_bytecode_from_extras(id0, Value::fixnum(3));
    assert!(
        matches!(fixnum_err, Err(DumpError::ImageFormatError(_))),
        "populate_bytecode_from_extras must reject a fixnum, got {fixnum_err:?}"
    );
    let vector = Value::make_vector(vec![Value::fixnum(7)]);
    let vector_err = decoder.populate_bytecode_from_extras(id0, vector);
    assert!(
        matches!(vector_err, Err(DumpError::ImageFormatError(_))),
        "populate_bytecode_from_extras must reject a vector, got {vector_err:?}"
    );

    // Object 0's own validated placeholder succeeds.
    assert_eq!(
        decoder
            .populate_bytecode_from_extras(id0, value0)
            .expect("matching placeholder should populate"),
        true
    );
}

/// Relative GNU-code and constants offsets in `BytecodeExtras` come from
/// untrusted dump bytes and must use checked arithmetic rather than panicking
/// (debug) or wrapping (release) on `i64` overflow.
#[test]
fn populate_bytecode_from_extras_rejects_overflowing_relative_offsets() {
    use neovm_value::tagged::header::{ByteCodeObj, VecLikeHeader, VecLikeType};
    use neovm_value::tagged::pdump_image::{BC_FLAG_HAS_GNU, BytecodeExtras};

    crate::test_utils::init_test_tracing();
    let mut runtime_heap = Box::new(neovm_value::tagged::gc::TaggedHeap::new());
    neovm_value::tagged::gc::set_tagged_heap(&mut runtime_heap);

    struct SymIdentityGuard(bool);
    impl Drop for SymIdentityGuard {
        fn drop(&mut self) {
            PDUMP_LOAD_SYM_IDENTITY.with(|flag| flag.set(self.0));
        }
    }
    let _guard = SymIdentityGuard(PDUMP_LOAD_SYM_IDENTITY.with(|flag| flag.replace(true)));

    let obj_len = std::mem::size_of::<ByteCodeObj>();
    let extras_len = std::mem::size_of::<BytecodeExtras>();
    let span_len = obj_len + extras_len;
    let align = std::mem::align_of::<ByteCodeObj>().max(16);
    let stride = (span_len + align - 1) & !(align - 1);
    let stub_template = crate::emacs_core::pdump::mapped_heap::baked_stub_template(extras_len);
    let data_offset = std::mem::offset_of!(ByteCodeObj, data);

    for (label, configure) in [
        (
            "gnu_rel overflow",
            (|extras: &mut BytecodeExtras| {
                extras.flags = BC_FLAG_HAS_GNU;
                extras.gnu_rel = i64::MAX;
                extras.gnu_len = 1;
            }) as fn(&mut BytecodeExtras),
        ),
        (
            "const_rel overflow",
            (|extras: &mut BytecodeExtras| {
                extras.const_count = 1;
                extras.const_rel = i64::MAX;
            }) as fn(&mut BytecodeExtras),
        ),
    ] {
        let mut backing = vec![0u128; (stride * 2).div_ceil(std::mem::size_of::<u128>())];
        let bytes: &mut [u8] = bytemuck::cast_slice_mut(&mut backing);
        let mut extras: BytecodeExtras = bytemuck::Zeroable::zeroed();
        extras.params_kind = super::super::types::DumpFunctionParamsKind::Named as u8;
        configure(&mut extras);

        // Place object 0 at nonzero offset `stride` so `offset as i64 + i64::MAX` overflows.
        let base = stride;
        // SAFETY: `bytes` is 16-byte aligned and `base` is aligned to `ByteCodeObj`.
        unsafe {
            std::ptr::write(
                bytes.as_mut_ptr().add(base).cast::<VecLikeHeader>(),
                VecLikeHeader::new(VecLikeType::ByteCode),
            );
        }
        bytes[base + data_offset..base + data_offset + stub_template.len()]
            .copy_from_slice(&stub_template);
        bytes[base + obj_len..base + obj_len + extras_len]
            .copy_from_slice(bytemuck::bytes_of(&extras));

        let heap = DumpTaggedHeap {
            objects: vec![DumpHeapObject::Free],
            mapped_cons: Vec::new(),
            mapped_floats: Vec::new(),
            mapped_strings: Vec::new(),
            mapped_veclikes: vec![Some(DumpVecLikeSpan {
                offset: base as u64,
                len: span_len as u64,
            })],
            mapped_slots: Vec::new(),
        };
        // SAFETY: `backing` stays live for the duration of `decoder`.
        let mapped = unsafe { MappedHeapView::from_mut_slice(bytes) };
        let mut decoder = LoadDecoder::new_with_mapped_heap(&heap, Some(mapped));
        let id0 = TaggedHeapRef { index: 0 };
        let ptr0 = decoder
            .mapped_typed_object_for_object::<ByteCodeObj>(id0, "bytecode")
            .expect("object 0 span")
            .expect("object 0 ptr");
        // SAFETY: `ptr0` addresses an initialized ByteCodeObj header in `bytes`.
        let value0 = unsafe { Value::from_veclike_ptr(ptr0.cast::<VecLikeHeader>()) };

        let result = decoder.populate_bytecode_from_extras(id0, value0);
        assert!(
            matches!(result, Err(DumpError::ImageFormatError(_))),
            "{label}: expected ImageFormatError, got {result:?}"
        );
    }
}

/// P3: every restore-time placeholder mutator writes object storage without a
/// GC write barrier and must remain `unsafe fn`.
#[test]
#[deny(unused_unsafe)]
fn restore_slot_installers_require_unsafe() {
    crate::test_utils::init_test_tracing();
    let mut runtime_heap = Box::new(neovm_value::tagged::gc::TaggedHeap::new());
    neovm_value::tagged::gc::set_tagged_heap(&mut runtime_heap);

    let heap = DumpTaggedHeap {
        objects: vec![DumpHeapObject::Vector(vec![DumpValue::Int(1)])],
        mapped_cons: Vec::new(),
        mapped_floats: Vec::new(),
        mapped_strings: Vec::new(),
        mapped_veclikes: vec![Some(DumpVecLikeSpan {
            offset: 0,
            len: std::mem::size_of::<VectorObj>() as u64,
        })],
        mapped_slots: Vec::new(),
    };
    let mut backing = vec![0u128; std::mem::size_of::<VectorObj>().div_ceil(16)];
    let bytes: &mut [u8] = bytemuck::cast_slice_mut(&mut backing);
    // SAFETY: `backing` stays live for the duration of `decoder` and `vector`.
    let mapped = unsafe { MappedHeapView::from_mut_slice(bytes) };
    let mut decoder = LoadDecoder::new_with_mapped_heap(&heap, Some(mapped));
    let vector = decoder
        .allocate_tagged_placeholder(TaggedHeapRef { index: 0 })
        .expect("fresh pre-publish vector placeholder");

    // SAFETY: `vector` is a freshly allocated, pre-publish pdump placeholder
    // owned exclusively by this restore step (no live shared references); the
    // non-vector calls reject before any mutation.
    assert!(unsafe {
        LoadDecoder::install_mapped_vector_slots(
            vector,
            LispValueVec::owned(vec![Value::fixnum(2)]),
        )
    });
    assert!(!unsafe {
        LoadDecoder::install_mapped_record_slots(
            vector,
            LispValueVec::owned(vec![Value::fixnum(3)]),
        )
    });
    assert!(!unsafe {
        LoadDecoder::install_mapped_closure_slots(
            vector,
            LispValueVec::owned(vec![Value::fixnum(4)]),
        )
    });
    assert!(
        unsafe {
            LoadDecoder::install_restored_bytecode_data(
                vector,
                crate::emacs_core::bytecode::chunk::ByteCodeFunction::new(LambdaParams::simple(
                    Vec::new(),
                )),
            )
        }
        .is_err()
    );
    assert!(!unsafe {
        LoadDecoder::install_restored_bytecode_slot_object(
            vector,
            ByteCodeSlotObject::Code,
            Value::fixnum(5),
        )
    });
}

#[test]
#[should_panic(expected = "pdump: tree-sitter node objects are not portable")]
fn dump_value_rejects_runtime_treesit_nodes() {
    crate::test_utils::init_test_tracing();
    let node = Value::make_treesit_node(vec![
        Value::symbol("treesit-node"),
        Value::fixnum(1),
        Value::NIL,
    ]);
    DumpEncoder::new().dump_value(&node);
}

#[test]
#[should_panic(expected = "pdump: tree-sitter node objects are not portable")]
fn dump_heap_object_rejects_runtime_treesit_nodes() {
    crate::test_utils::init_test_tracing();
    let node = Value::make_treesit_node(vec![
        Value::symbol("treesit-node"),
        Value::fixnum(1),
        Value::NIL,
    ]);
    dump_heap_object_from_value(&mut DumpEncoder::new(), node);
}

#[test]
fn dump_value_keeps_same_tag_ordinary_records_portable() {
    crate::test_utils::init_test_tracing();
    let forged = Value::make_record(vec![
        Value::symbol("treesit-node"),
        Value::fixnum(1),
        Value::NIL,
    ]);
    let mut encoder = DumpEncoder::new();
    assert!(matches!(encoder.dump_value(&forged), DumpValue::Record(_)));
    assert!(
        matches!(dump_heap_object_from_value(&mut encoder, forged), DumpHeapObject::Record(slots) if slots.len() == 3)
    );
}

#[test]
fn preload_tagged_heap_handles_deep_cons_chains_without_recursive_population() {
    crate::test_utils::init_test_tracing();

    let chain_len = 4096usize;
    let objects = (0..chain_len)
        .map(|index| DumpHeapObject::Cons {
            car: DumpValue::Int(index as i64),
            cdr: if index + 1 == chain_len {
                DumpValue::Nil
            } else {
                DumpValue::Cons(DumpHeapRef {
                    index: (index + 1) as u32,
                })
            },
        })
        .collect();
    let heap = DumpTaggedHeap {
        objects,
        mapped_cons: Vec::new(),
        mapped_floats: Vec::new(),
        mapped_strings: Vec::new(),
        mapped_veclikes: Vec::new(),
        mapped_slots: Vec::new(),
    };
    let mut decoder = LoadDecoder::new(&heap);

    decoder
        .preload_tagged_heap()
        .expect("deep cons chain should preload without recursive overflow");

    let mut cursor = decoder.load_value(&DumpValue::Cons(DumpHeapRef { index: 0 }));
    for index in 0..chain_len {
        assert_eq!(cursor.cons_car(), Value::fixnum(index as i64));
        cursor = cursor.cons_cdr();
    }
    assert!(cursor.is_nil());
}

#[test]
fn mapped_cons_raw_words_are_loader_source_of_truth_when_no_remap_needed() {
    crate::test_utils::init_test_tracing();
    let mut runtime_heap = Box::new(neovm_value::tagged::gc::TaggedHeap::new());
    neovm_value::tagged::gc::set_tagged_heap(&mut runtime_heap);

    let heap = DumpTaggedHeap {
        objects: vec![DumpHeapObject::Cons {
            car: DumpValue::Int(1),
            cdr: DumpValue::Int(2),
        }],
        mapped_cons: vec![Some(DumpConsSpan { offset: 0 })],
        mapped_floats: Vec::new(),
        mapped_strings: Vec::new(),
        mapped_veclikes: Vec::new(),
        mapped_slots: Vec::new(),
    };
    let mut bytes = vec![0u8; std::mem::size_of::<ConsCell>()];
    write_raw_word(&mut bytes, 0, Value::fixnum(99).bits());
    write_raw_word(
        &mut bytes,
        std::mem::size_of::<TaggedValue>(),
        Value::fixnum(100).bits(),
    );

    // SAFETY: `bytes` stays live for the duration of `decoder`.
    let mapped = unsafe { MappedHeapView::from_mut_slice(&mut bytes) };
    let mut decoder = LoadDecoder::new_with_mapped_heap(&heap, Some(mapped));
    decoder.preload_tagged_heap().unwrap();

    assert!(
        decoder.state.cached_value(0).is_none(),
        "mapped cons cells should stay out of the eager load cache"
    );
    assert!(
        !decoder.state.is_populated(0),
        "mapped cons cells should not run descriptor population"
    );

    let value = decoder.load_value(&DumpValue::Cons(DumpHeapRef { index: 0 }));
    assert_eq!(value.cons_car(), Value::fixnum(99));
    assert_eq!(value.cons_cdr(), Value::fixnum(100));
}

#[test]
fn mapped_vector_raw_slots_are_loader_source_of_truth_when_no_remap_needed() {
    crate::test_utils::init_test_tracing();
    let mut runtime_heap = Box::new(neovm_value::tagged::gc::TaggedHeap::new());
    neovm_value::tagged::gc::set_tagged_heap(&mut runtime_heap);

    let slot_offset = std::mem::size_of::<VectorObj>();
    let heap = DumpTaggedHeap {
        objects: vec![DumpHeapObject::Vector(vec![
            DumpValue::Int(1),
            DumpValue::Int(2),
        ])],
        mapped_cons: Vec::new(),
        mapped_floats: Vec::new(),
        mapped_strings: Vec::new(),
        mapped_veclikes: vec![Some(DumpVecLikeSpan {
            offset: 0,
            len: std::mem::size_of::<VectorObj>() as u64,
        })],
        mapped_slots: vec![Some(DumpSlotSpan {
            offset: slot_offset as u64,
            len: 2,
        })],
    };
    let mut bytes = vec![0u8; slot_offset + 2 * std::mem::size_of::<TaggedValue>()];
    write_raw_word(&mut bytes, slot_offset, Value::fixnum(77).bits());
    write_raw_word(
        &mut bytes,
        slot_offset + std::mem::size_of::<TaggedValue>(),
        Value::fixnum(88).bits(),
    );

    // SAFETY: `bytes` stays live for the duration of `decoder`.
    let mapped = unsafe { MappedHeapView::from_mut_slice(&mut bytes) };
    let mut decoder = LoadDecoder::new_with_mapped_heap(&heap, Some(mapped));
    decoder.preload_tagged_heap().unwrap();

    assert!(
        decoder.state.cached_value(0).is_some(),
        "mapped vector object headers still need one load-time wrapper initialization"
    );
    assert!(
        !decoder.state.is_populated(0),
        "mapped vector slots should not run the descriptor population pass"
    );

    let value = decoder.load_value(&DumpValue::Vector(DumpHeapRef { index: 0 }));
    let slots = value.as_vector_data().unwrap();
    assert_eq!(slots, &[Value::fixnum(77), Value::fixnum(88)]);
}

#[test]
fn mapped_vector_slot_count_comes_from_span_for_compact_descriptors() {
    crate::test_utils::init_test_tracing();
    let mut runtime_heap = Box::new(neovm_value::tagged::gc::TaggedHeap::new());
    neovm_value::tagged::gc::set_tagged_heap(&mut runtime_heap);

    let slot_offset = std::mem::size_of::<VectorObj>();
    let heap = DumpTaggedHeap {
        objects: vec![DumpHeapObject::Vector(Vec::new())],
        mapped_cons: Vec::new(),
        mapped_floats: Vec::new(),
        mapped_strings: Vec::new(),
        mapped_veclikes: vec![Some(DumpVecLikeSpan {
            offset: 0,
            len: std::mem::size_of::<VectorObj>() as u64,
        })],
        mapped_slots: vec![Some(DumpSlotSpan {
            offset: slot_offset as u64,
            len: 2,
        })],
    };
    let mut bytes = vec![0u8; slot_offset + 2 * std::mem::size_of::<TaggedValue>()];
    write_raw_word(&mut bytes, slot_offset, Value::fixnum(177).bits());
    write_raw_word(
        &mut bytes,
        slot_offset + std::mem::size_of::<TaggedValue>(),
        Value::fixnum(188).bits(),
    );

    // SAFETY: `bytes` stays live for the duration of `decoder`.
    let mapped = unsafe { MappedHeapView::from_mut_slice(&mut bytes) };
    let mut decoder = LoadDecoder::new_with_mapped_heap(&heap, Some(mapped));
    decoder.preload_tagged_heap().unwrap();

    let value = decoder.load_value(&DumpValue::Vector(DumpHeapRef { index: 0 }));
    let slots = value.as_vector_data().unwrap();
    assert_eq!(slots, &[Value::fixnum(177), Value::fixnum(188)]);
}

#[test]
fn load_hash_table_makes_all_dumped_entries_iterable() {
    crate::test_utils::init_test_tracing();

    let heap = DumpTaggedHeap {
        objects: Vec::new(),
        mapped_cons: Vec::new(),
        mapped_floats: Vec::new(),
        mapped_strings: Vec::new(),
        mapped_veclikes: Vec::new(),
        mapped_slots: Vec::new(),
    };
    let mut decoder = LoadDecoder::new(&heap);
    let table = load_hash_table(
        &mut decoder,
        &DumpLispHashTable {
            test: DumpHashTableTest::Eq,
            test_name: None,
            size: 0,
            weakness: None,
            rehash_size: 1.5,
            rehash_threshold: 0.8125,
            ordered_entries: vec![
                (DumpValue::Int(1), DumpValue::True),
                (DumpValue::Int(2), DumpValue::True),
            ],
        },
    );

    assert_eq!(table.data.len(), 2);
    assert_eq!(
        table.entries_in_slot_order().count(),
        2,
        "loaded hash tables must keep GNU maphash traversal in sync with live entries"
    );
    // Proof 2 (R6): the dump never serialized in-flight state. The word and
    // the nesting count live on the object, and a restored payload wrapped
    // in a fresh object starts both at zero.
    let object = neovm_value::tagged::header::HashTableObj::new(table);
    assert_eq!(
        object.authority_word(),
        0,
        "restored tables start with a quiescent authority word"
    );
    assert_eq!(
        object.test_depth.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "restored tables start outside any user test"
    );
}

fn write_raw_word(bytes: &mut [u8], offset: usize, word: usize) {
    bytes[offset..offset + std::mem::size_of::<usize>()].copy_from_slice(&word.to_ne_bytes());
}
