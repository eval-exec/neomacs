use super::*;

#[test]
fn heap_object_codec_round_trips_representative_objects() {
    let objects = vec![
        DumpHeapObject::Str {
            data: DumpByteData::mapped(24, 3),
            size: 3,
            size_byte: 3,
            text_props: vec![DumpStringTextPropertyRun {
                start: 0,
                end: 1,
                plist: DumpValue::Symbol(DumpSymId(7)),
            }],
        },
        DumpHeapObject::Str {
            data: DumpByteData::static_rodata(0xfeed_beef, 6),
            size: 6,
            size_byte: -2,
            text_props: Vec::new(),
        },
        DumpHeapObject::Cons {
            car: DumpValue::Int(42),
            cdr: DumpValue::Str(DumpHeapRef { index: 0 }),
        },
        DumpHeapObject::ByteCode(DumpByteCodeFunction {
            instructions: DumpByteCodeInstructions::Gnu(DumpByteData::owned(vec![0xC0, 0x87])),
            constants: vec![DumpValue::Bignum("12345678901234567890".into())],
            max_stack: 4,
            params: DumpLambdaParams {
                required: vec![DumpSymId(1)],
                optional: vec![DumpSymId(2)],
                rest: Some(DumpSymId(3)),
            }
            .into(),
            arglist: Some(DumpValue::Nil),
            lexical: true,
            env: Some(DumpValue::Vector(DumpHeapRef { index: 4 })),
            docstring: Some(DumpLispString {
                data: b"doc".to_vec(),
                size: 3,
                size_byte: 3,
            }),
            doc_form: Some(DumpValue::True),
            interactive: Some(DumpValue::Nil),
            closure_slot_count: 6,
            extra_slots: vec![],
            ops_sealed: false,
            code_object: Some(DumpValue::Str(DumpHeapRef { index: 0 })),
            constants_object: Some(DumpValue::Vector(DumpHeapRef { index: 4 })),
            doc_string_object: Some(DumpValue::Str(DumpHeapRef { index: 0 })),
        }),
        DumpHeapObject::ByteCode(DumpByteCodeFunction {
            instructions: DumpByteCodeInstructions::Decoded(vec![
                Op::Constant(1),
                // CallBuiltinSym needs the load-time symbol remap TLS
                // (installed by real loads); CallBuiltin has the same
                // record shape and keeps the tag+arg+extra encode covered.
                Op::CallBuiltin(9, 2),
                Op::Return,
            ]),
            constants: vec![DumpValue::Bignum("12345678901234567890".into())],
            max_stack: 4,
            params: DumpLambdaParams {
                required: vec![DumpSymId(1)],
                optional: vec![DumpSymId(2)],
                rest: Some(DumpSymId(3)),
            }
            .into(),
            arglist: Some(DumpValue::Nil),
            lexical: true,
            env: Some(DumpValue::Vector(DumpHeapRef { index: 4 })),
            docstring: Some(DumpLispString {
                data: b"doc".to_vec(),
                size: 3,
                size_byte: 3,
            }),
            doc_form: Some(DumpValue::True),
            interactive: Some(DumpValue::Nil),
            closure_slot_count: 6,
            extra_slots: vec![],
            ops_sealed: false,
            code_object: None,
            constants_object: None,
            doc_string_object: None,
        }),
        DumpHeapObject::HashTable(DumpLispHashTable {
            test: DumpHashTableTest::Equal,
            test_name: Some(DumpSymId(11)),
            size: 17,
            weakness: Some(DumpHashTableWeakness::KeyOrValue),
            rehash_size: 1.5,
            rehash_threshold: 0.8,
            ordered_entries: vec![
                (DumpValue::Int(8), DumpValue::Cons(DumpHeapRef { index: 1 })),
                (DumpValue::Symbol(DumpSymId(11)), DumpValue::Int(9)),
                (DumpValue::Str(DumpHeapRef { index: 2 }), DumpValue::Int(10)),
                (DumpValue::Cons(DumpHeapRef { index: 1 }), DumpValue::True),
            ],
        }),
        DumpHeapObject::Marker(DumpMarker {
            buffer: Some(DumpBufferId(5)),
            insertion_type: true,
            marker_id: Some(6),
            bytepos: 7,
            charpos: 8,
            last_position_valid: true,
        }),
        DumpHeapObject::Overlay(DumpOverlay {
            serial: 17,
            plist: DumpValue::Nil,
            buffer: Some(DumpBufferId(9)),
            start: 10,
            end: 11,
            front_advance: true,
            rear_advance: false,
        }),
        DumpHeapObject::Subr {
            name: DumpNameId(13),
            min_args: 1,
            max_args: Some(2),
        },
    ];

    let mut bytes = Vec::new();
    for object in &objects {
        write_heap_object(&mut bytes, object).expect("encode heap object");
    }
    let mut cursor = Cursor::new(&bytes);
    let mut decoded = Vec::new();
    for _ in 0..objects.len() {
        decoded.push(cursor.read_heap_object().expect("decode heap object"));
    }
    assert!(cursor.is_empty());

    assert_eq!(format!("{decoded:?}"), format!("{objects:?}"));
}

#[test]
fn heap_object_codec_rejects_bad_tag() {
    let bytes = [u8::MAX];
    let mut cursor = Cursor::new(&bytes);
    let err = cursor
        .read_heap_object()
        .expect_err("bad object tag should fail");
    assert!(matches!(err, DumpError::ImageFormatError(_)));
}

#[test]
fn heap_object_codec_rejects_invalid_font_spec_slot_counts() {
    let expected = neovm_value::display_vocab::FontSpecSlot::COUNT;
    for bad_len in [0, expected - 1, expected + 1] {
        let mut bytes = Vec::new();
        let bad = DumpHeapObject::FontSpec(vec![DumpValue::Nil; bad_len]);
        write_heap_object(&mut bytes, &bad).expect("encode malformed font-spec");
        let mut cursor = Cursor::new(&bytes);
        let err = cursor
            .read_heap_object()
            .expect_err("malformed font-spec slot count must fail decode");
        assert!(
            matches!(err, DumpError::ImageFormatError(ref msg) if msg.contains("invalid font-spec slot count")),
            "expected ImageFormatError for len {bad_len}, got {err:?}"
        );
    }
}

#[test]
fn heap_object_codec_rejects_invalid_font_entity_slot_counts() {
    let expected = neovm_value::display_vocab::FontEntitySlot::COUNT;
    for bad_len in [0, expected - 1, expected + 1] {
        let mut bytes = Vec::new();
        let bad = DumpHeapObject::FontEntity {
            slots: vec![DumpValue::Nil; bad_len],
            file: None,
            postscript_name: None,
        };
        write_heap_object(&mut bytes, &bad).expect("encode malformed font-entity");
        let mut cursor = Cursor::new(&bytes);
        let err = cursor
            .read_heap_object()
            .expect_err("malformed font-entity slot count must fail decode");
        assert!(
            matches!(err, DumpError::ImageFormatError(ref msg) if msg.contains("invalid font-entity slot count")),
            "expected ImageFormatError for len {bad_len}, got {err:?}"
        );
    }
}

// P6: `Cursor::read_unaligned<T: bytemuck::AnyBitPattern>` rejects types with
// invalid bit patterns (e.g. `bool`, `char`) at compile time while admitting
// the integer and float primitives read by the codec.
static_assertions::assert_not_impl_any!(bool: bytemuck::AnyBitPattern);
static_assertions::assert_not_impl_any!(char: bytemuck::AnyBitPattern);
static_assertions::assert_impl_all!(u16: bytemuck::AnyBitPattern);
static_assertions::assert_impl_all!(u32: bytemuck::AnyBitPattern);
static_assertions::assert_impl_all!(u64: bytemuck::AnyBitPattern);
static_assertions::assert_impl_all!(i64: bytemuck::AnyBitPattern);
static_assertions::assert_impl_all!(f64: bytemuck::AnyBitPattern);

#[test]
fn cursor_read_unaligned_reads_any_bit_pattern_primitives_from_unaligned_offsets() {
    let mut buf = vec![0xAAu8]; // shift every subsequent read to an unaligned offset
    buf.extend_from_slice(&0x1234u16.to_ne_bytes());
    buf.extend_from_slice(&0x89AB_CDEFu32.to_ne_bytes());
    buf.extend_from_slice(&0x0102_0304_0506_0708u64.to_ne_bytes());
    buf.extend_from_slice(&(-987_654_321_i64).to_ne_bytes());
    buf.extend_from_slice(&3.25f64.to_bits().to_ne_bytes());

    let mut cursor = Cursor::new(&buf);
    assert_eq!(cursor.read_u8("lead").unwrap(), 0xAA);
    assert_eq!(cursor.read_unaligned::<u16>("u16").unwrap(), 0x1234);
    assert_eq!(cursor.read_unaligned::<u32>("u32").unwrap(), 0x89AB_CDEF);
    assert_eq!(
        cursor.read_unaligned::<u64>("u64").unwrap(),
        0x0102_0304_0506_0708
    );
    assert_eq!(cursor.read_unaligned::<i64>("i64").unwrap(), -987_654_321);
    assert_eq!(cursor.read_unaligned::<f64>("f64").unwrap(), 3.25);
    assert!(cursor.is_empty());
    assert!(matches!(
        cursor.read_unaligned::<u16>("eof"),
        Err(DumpError::ImageFormatError(_))
    ));
}
