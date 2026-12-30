use super::*;
use crate::heap_types::LispMarker;
use crate::intern::{intern, make_uninterned_symbol};
use crate::value::buffer_vocab::BufferId;
use malachite::integer::Integer;
use std::hash::{Hash, Hasher};
use std::str::FromStr;

/// Helper: set up a temporary heap for tests that use Value constructors.
/// With the tagged-pointer runtime the test fallback heap is auto-created,
/// so this wrapper is now a simple pass-through.
fn with_test_heap<R>(f: impl FnOnce() -> R) -> R {
    f()
}

#[test]
fn hash_table_domains_match_gnu_symbols() {
    assert_eq!(
        HashTableTest::from_symbol_value(&Value::symbol("eq")),
        Some(HashTableTest::Eq)
    );
    assert_eq!(
        HashTableTest::from_symbol_value(&Value::symbol("eql")),
        Some(HashTableTest::Eql)
    );
    assert_eq!(
        HashTableTest::from_symbol_value(&Value::symbol("equal")),
        Some(HashTableTest::Equal)
    );
    assert_eq!(
        HashTableTest::from_symbol_name("equal-including-properties"),
        None
    );
    assert_eq!(HashTableTest::Equal.name(), "equal");
    assert_eq!(HashTableTest::Eql.gnu_code(), 0);
    assert_eq!(HashTableTest::Eq.gnu_code(), 1);
    assert_eq!(HashTableTest::Equal.gnu_code(), 2);
    assert_eq!(HashTableTest::from_gnu_code(0), Some(HashTableTest::Eql));
    assert_eq!(HashTableTest::from_gnu_code(1), Some(HashTableTest::Eq));
    assert_eq!(HashTableTest::from_gnu_code(2), Some(HashTableTest::Equal));
    assert_eq!(HashTableTest::from_gnu_code(3), None);

    assert_eq!(
        HashTableWeakness::from_symbol_value(&Value::symbol("key")),
        Some(HashTableWeakness::Key)
    );
    assert_eq!(
        HashTableWeakness::from_symbol_value(&Value::symbol("value")),
        Some(HashTableWeakness::Value)
    );
    assert_eq!(
        HashTableWeakness::from_symbol_value(&Value::symbol("key-or-value")),
        Some(HashTableWeakness::KeyOrValue)
    );
    assert_eq!(
        HashTableWeakness::from_symbol_value(&Value::symbol("key-and-value")),
        Some(HashTableWeakness::KeyAndValue)
    );
    assert_eq!(HashTableWeakness::from_symbol_name("weak"), None);
    assert_eq!(HashTableWeakness::KeyOrValue.name(), "key-or-value");
    assert_eq!(HashTableWeakness::from_gnu_code(0), None);
    assert_eq!(HashTableWeakness::option_from_gnu_code(0), Some(None));
    assert_eq!(HashTableWeakness::Key.gnu_code(), 1);
    assert_eq!(HashTableWeakness::Value.gnu_code(), 2);
    assert_eq!(HashTableWeakness::KeyOrValue.gnu_code(), 3);
    assert_eq!(HashTableWeakness::KeyAndValue.gnu_code(), 4);
    assert_eq!(
        HashTableWeakness::option_from_gnu_code(1),
        Some(Some(HashTableWeakness::Key))
    );
    assert_eq!(
        HashTableWeakness::option_from_gnu_code(4),
        Some(Some(HashTableWeakness::KeyAndValue))
    );
    assert_eq!(HashTableWeakness::option_from_gnu_code(5), None);

    assert_eq!(
        HashTableMakeKeyword::from_symbol_value(&Value::keyword(":test")),
        Some(HashTableMakeKeyword::Test)
    );
    assert_eq!(
        HashTableMakeKeyword::from_symbol_value(&Value::keyword(":rehash-size")),
        Some(HashTableMakeKeyword::RehashSize)
    );
    assert_eq!(
        HashTableMakeKeyword::from_symbol_value(&Value::keyword(":purecopy")),
        Some(HashTableMakeKeyword::Purecopy)
    );
    assert_eq!(HashTableMakeKeyword::from_symbol_name(":data"), None);
    assert_eq!(
        HashTableMakeKeyword::RehashThreshold.name(),
        ":rehash-threshold"
    );

    assert_eq!(
        HashTableLiteralKey::from_symbol_value(&Value::symbol("test")),
        Some(HashTableLiteralKey::Test)
    );
    assert_eq!(
        HashTableLiteralKey::from_symbol_value(&Value::symbol("data")),
        Some(HashTableLiteralKey::Data)
    );
    assert_eq!(
        HashTableLiteralKey::from_symbol_value(&Value::symbol("purecopy")),
        Some(HashTableLiteralKey::Purecopy)
    );
    assert_eq!(HashTableLiteralKey::from_symbol_name(":test"), None);
    assert_eq!(HashTableLiteralKey::RehashSize.name(), "rehash-size");
}

#[test]
fn value_constructors() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        assert!(Value::NIL.is_nil());
        assert!(Value::T.is_truthy());
        assert!(Value::fixnum(42).is_integer());
        assert!(Value::make_float(3.125).is_float());
        assert!(Value::string("hello").is_string());
        assert!(Value::char('a').is_char());
        assert!(Value::symbol("foo").is_bare_symbol());
        assert!(Value::keyword(":bar").is_bare_keyword());
    });
}

#[test]
fn eql_compares_bignums_by_numeric_value() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let left = Value::make_integer(
            Integer::from_str("1000000000000000000000001").expect("valid bignum"),
        );
        let right = Value::make_integer(
            Integer::from_str("1000000000000000000000001").expect("valid bignum"),
        );
        let different = Value::make_integer(
            Integer::from_str("1000000000000000000000002").expect("valid bignum"),
        );

        assert!(left.is_bignum());
        assert!(right.is_bignum());
        assert!(!eq_value(&left, &right));
        assert!(eql_value(&left, &right));
        assert!(!eql_value(&left, &different));
    });
}

#[test]
fn equal_compares_bignums_by_numeric_value() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let left = Value::make_integer(
            Integer::from_str("1267650600228229401496703205376").expect("valid bignum"),
        );
        let right = Value::make_integer(
            Integer::from_str("1267650600228229401496703205376").expect("valid bignum"),
        );
        let different = Value::make_integer(
            Integer::from_str("1267650600228229401496703205377").expect("valid bignum"),
        );

        assert!(left.is_bignum());
        assert!(right.is_bignum());
        assert!(!eq_value(&left, &right));
        assert!(equal_value(&left, &right, 0));
        assert!(!equal_value(&left, &different, 0));
    });
}

#[test]
fn internal_equal_compares_char_table_and_sub_char_table_storage() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let purpose = Value::symbol("neomacs-equal-internal");
        let left = Value::make_char_table(purpose, Value::NIL, 1);
        let right = Value::make_char_table(purpose, Value::NIL, 1);
        let left_sub = Value::make_sub_char_table(3, 128, vec![Value::NIL; 128]);
        let right_sub = Value::make_sub_char_table(3, 128, vec![Value::NIL; 128]);
        left.with_char_table_mut(|table| table.set_contents(1, left_sub))
            .expect("left char-table");
        right
            .with_char_table_mut(|table| table.set_contents(1, right_sub))
            .expect("right char-table");

        assert!(equal_value(&left, &right, 0));

        right_sub
            .with_sub_char_table_mut(|table| {
                table.set_contents(17, Value::T);
            })
            .expect("right sub-char-table");
        assert!(!equal_value(&left, &right, 0));
    });
}

#[test]
fn equal_hash_keys_preserve_structural_pseudovector_types() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let slots = vec![Value::symbol("kind"), Value::fixnum(1)];
        let vector = Value::vector(slots.clone());
        let record = Value::make_record(slots);

        assert!(!equal_value(&vector, &record, 0));
        assert_ne!(
            vector.to_hash_key(&HashTableTest::Equal),
            record.to_hash_key(&HashTableTest::Equal)
        );
    });
}

#[test]
fn treesit_node_header_is_opaque_to_record_and_sequence_access() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let parser = Value::make_record(vec![Value::symbol("treesit-parser"), Value::fixnum(7)]);
        let slots = vec![Value::symbol("treesit-node"), Value::fixnum(19), parser];
        let forged = Value::make_record(slots.clone());
        let node = Value::make_treesit_node(slots);
        let copied = node;

        assert_eq!(node.veclike_type(), Some(VecLikeType::TsNode));
        assert_eq!(node.type_name(), "treesit-node");
        assert_eq!(copied, node);
        assert_eq!(copied.as_treesit_node_data().unwrap().at(2), parser);
        assert!(forged.as_treesit_node_data().is_none());
        assert!(!node.is_record());
        assert!(node.as_record_data().is_none());
        assert!(node.as_vector_data().is_none());
        assert!(!node.set_record_slot(2, Value::NIL));
        assert!(!node.replace_vectorlike_sequence_data(vec![Value::NIL]));
        assert_eq!(node.as_treesit_node_data().unwrap().at(2), parser);
    });
}

#[test]
fn treesit_parser_header_is_opaque_and_uses_identity_equality() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let slots = vec![
            Value::symbol("treesit-parser"),
            Value::fixnum(7),
            Value::symbol("json"),
            Value::NIL,
        ];
        let forged = Value::make_record(slots.clone());
        let first = Value::make_treesit_parser(slots.clone());
        let second = Value::make_treesit_parser(slots);

        assert_eq!(first.veclike_type(), Some(VecLikeType::TsParser));
        assert_eq!(first.type_name(), "treesit-parser");
        assert!(forged.as_treesit_parser_data().is_none());
        assert!(!first.is_record());
        assert!(first.as_record_data().is_none());
        assert!(first.as_vector_data().is_none());
        // GNU `PVEC_TS_PARSER` is `equal` iff `eq`, even with identical slots.
        assert!(equal_value(&first, &first, 0));
        assert!(!equal_value(&first, &second, 0));
        assert!(!equal_value(&first, &forged, 0));
        assert_ne!(
            first.to_hash_key(&HashTableTest::Equal),
            second.to_hash_key(&HashTableTest::Equal)
        );

        assert!(!first.set_record_slot(3, Value::T));
        assert!(!first.replace_vectorlike_sequence_data(vec![Value::NIL]));
        assert!(first.set_treesit_parser_slot(3, Value::T));
        assert_eq!(first.as_treesit_parser_data().unwrap().at(3), Value::T);
        assert!(!forged.set_treesit_parser_slot(3, Value::T));
    });
}

#[test]
fn treesit_node_wrappers_keep_private_slot_equality_and_hashing() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let parser = Value::make_record(vec![Value::symbol("treesit-parser"), Value::fixnum(7)]);
        let slots = vec![Value::symbol("treesit-node"), Value::fixnum(19), parser];
        let forged = Value::make_record(slots.clone());
        let left = Value::make_treesit_node(slots.clone());
        let right = Value::make_treesit_node(slots);
        let different = Value::make_treesit_node(vec![
            Value::symbol("treesit-node"),
            Value::fixnum(20),
            parser,
        ]);

        assert_ne!(left.bits(), right.bits());
        assert!(equal_value(&left, &right, 0));
        assert!(try_equal_value_swp(&left, &right, 0, false).unwrap());
        assert!(!equal_value(&left, &different, 0));
        assert!(!equal_value(&left, &forged, 0));
        assert_eq!(
            left.to_hash_key(&HashTableTest::Equal),
            right.to_hash_key(&HashTableTest::Equal)
        );
        assert_ne!(
            left.to_hash_key(&HashTableTest::Equal),
            forged.to_hash_key(&HashTableTest::Equal)
        );
        assert_eq!(
            hash_index::equal_value_hash(left),
            hash_index::equal_value_hash(right)
        );
        // Preserve the existing slot-hash stream while the header becomes opaque.
        assert_eq!(
            hash_index::equal_value_hash(left),
            hash_index::equal_value_hash(forged)
        );
    });
}

#[test]
fn font_entity_header_is_opaque_and_uses_structural_14_slot_equality() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        use crate::display_vocab::FontEntitySlot;
        use crate::tagged::header::{FontEntityData, FontEntityInternal};

        let mut slots = [Value::NIL; FontEntitySlot::COUNT];
        slots[FontEntitySlot::Type.index()] = Value::symbol("ftcrhb");
        slots[FontEntitySlot::Family.index()] = Value::symbol("Monospace");
        slots[FontEntitySlot::Weight.index()] = Value::symbol("regular");
        slots[FontEntitySlot::Avgwidth.index()] = Value::fixnum(0);

        let forged = Value::vector(vec![
            Value::keyword("font-entity"),
            Value::keyword("family"),
            Value::symbol("Monospace"),
        ]);
        let left =
            Value::make_font_entity(FontEntityData::new(slots, FontEntityInternal::default()));
        let right =
            Value::make_font_entity(FontEntityData::new(slots, FontEntityInternal::default()));

        assert!(left.is_font_entity());
        assert_eq!(left.veclike_type(), Some(VecLikeType::FontEntity));
        assert_eq!(left.type_name(), "font-entity");
        assert!(!left.is_vector());
        assert!(!left.is_record());
        assert!(left.as_vector_data().is_none());
        assert!(left.as_record_data().is_none());
        assert!(!forged.is_font_entity());
        assert!(forged.as_font_entity_data().is_none());
        assert!(!forged.set_font_entity_slot(FontEntitySlot::Size, Value::fixnum(12)));

        // GNU `PVEC_FONT` compares all 14 `font-entity` slots structurally.
        assert!(equal_value(&left, &right, 0));
        assert!(!equal_value(&left, &forged, 0));
        assert_eq!(
            left.to_hash_key(&HashTableTest::Equal),
            right.to_hash_key(&HashTableTest::Equal)
        );
        assert_eq!(
            hash_index::equal_value_hash(left),
            hash_index::equal_value_hash(right)
        );

        // Mutating slot 13 (`FONT_OBJLIST_INDEX`) updates structural equality.
        let objlist = Value::cons(Value::fixnum(14), Value::NIL);
        assert!(left.set_font_entity_slot(FontEntitySlot::Objlist, objlist));
        assert_eq!(
            left.font_entity_slot(FontEntitySlot::Objlist),
            Some(objlist)
        );
        assert!(!equal_value(&left, &right, 0));
        assert!(right.set_font_entity_slot(FontEntitySlot::Objlist, objlist));
        assert!(equal_value(&left, &right, 0));
    });
}

#[test]
fn make_int_uses_gnu_fixnum_boundary() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let max = Value::make_int(Value::MOST_POSITIVE_FIXNUM);
        assert!(max.is_fixnum());
        assert_eq!(max.as_fixnum(), Some(Value::MOST_POSITIVE_FIXNUM));

        let min = Value::make_int(Value::MOST_NEGATIVE_FIXNUM);
        assert!(min.is_fixnum());
        assert_eq!(min.as_fixnum(), Some(Value::MOST_NEGATIVE_FIXNUM));

        let above = Value::make_int(Value::MOST_POSITIVE_FIXNUM + 1);
        assert!(above.is_bignum());
        assert_eq!(
            above.as_bignum().expect("bignum").to_string(),
            "2305843009213693952"
        );

        let below = Value::make_int(Value::MOST_NEGATIVE_FIXNUM - 1);
        assert!(below.is_bignum());
        assert_eq!(
            below.as_bignum().expect("bignum").to_string(),
            "-2305843009213693953"
        );
    });
}

#[test]
fn list_round_trip() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let lst = Value::list(vec![Value::fixnum(1), Value::fixnum(2), Value::fixnum(3)]);
        let vec = list_to_vec(&lst).unwrap();
        assert_eq!(vec.len(), 3);
    });
}

#[test]
fn eq_identity() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        assert!(eq_value(&Value::NIL, &Value::NIL));
        assert!(eq_value(&Value::fixnum(42), &Value::fixnum(42)));
        assert!(!eq_value(&Value::fixnum(1), &Value::fixnum(2)));
        assert!(eq_value(&Value::char('a'), &Value::fixnum(97)));
        assert!(eq_value(&Value::fixnum(97), &Value::char('a')));
        assert!(eq_value(&Value::symbol("foo"), &Value::symbol("foo")));
    });
}

#[test]
fn keyword_identity_is_consistent_across_constructors() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let keyword_from_symbol_ctor = Value::symbol(":kw");
        let keyword_from_keyword_ctor = Value::keyword(":kw");
        let keyword_from_bare_ctor = Value::keyword("kw");
        let keyword_from_sym_id = Value::keyword_id(intern(":kw"));

        // Keywords are ordinary symbols whose canonical names start with `:`.
        assert!(keyword_from_symbol_ctor.is_bare_keyword());
        assert!(eq_value(
            &keyword_from_symbol_ctor,
            &keyword_from_keyword_ctor
        ));
        assert!(eq_value(&keyword_from_symbol_ctor, &keyword_from_bare_ctor));
        assert!(eq_value(&keyword_from_symbol_ctor, &keyword_from_sym_id));

        // Bare `kw` and keyword `:kw` are distinct GNU symbols.
        let bare_symbol = Value::symbol("kw");
        assert!(!eq_value(&keyword_from_symbol_ctor, &bare_symbol));
        assert!(!equal_value(&keyword_from_symbol_ctor, &bare_symbol, 0));

        for test in [HashTableTest::Eq, HashTableTest::Eql, HashTableTest::Equal] {
            let left = keyword_from_symbol_ctor.to_hash_key(&test);
            let right = bare_symbol.to_hash_key(&test);
            assert_ne!(left, right);
        }
    });
}

#[test]
fn uninterned_colon_name_is_not_treated_as_keyword() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let uninterned = Value::symbol(make_uninterned_symbol(":vm-shadow-keyword"));
        assert!(!uninterned.is_bare_keyword());
        assert!(uninterned.as_bare_keyword_id().is_none());

        let canonical = Value::keyword(":vm-shadow-keyword");
        assert!(canonical.is_bare_keyword());
        assert_eq!(
            canonical.as_bare_keyword_id(),
            Some(intern(":vm-shadow-keyword"))
        );
    });
}

#[test]
fn equal_structural() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let a = Value::list(vec![Value::fixnum(1), Value::fixnum(2)]);
        let b = Value::list(vec![Value::fixnum(1), Value::fixnum(2)]);
        assert!(equal_value(&a, &b, 0));
        assert!(!eq_value(&a, &b));
    });
}

#[test]
fn string_equality() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let a = Value::string("hello");
        let b = Value::string("hello");
        assert!(equal_value(&a, &b, 0));
        // eq compares heap object identity — different allocations
        assert!(!eq_value(&a, &b));
    });
}

fn test_marker(buffer: Option<BufferId>, bytepos: usize) -> Value {
    Value::make_marker(LispMarker::new(
        match buffer {
            Some(id) => crate::heap_types::MarkerBuffer::attached(id),
            None => crate::heap_types::MarkerBuffer::DETACHED,
        },
        crate::value::positions::CharPos0::new(bytepos),
        crate::heap_types::byte_positions::EmacsBytePos::new(bytepos),
        false,
        buffer.is_some(),
    ))
}

#[test]
fn marker_equal_matches_gnu_buffer_and_bytepos_rules() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let detached_left = test_marker(None, 4);
        let detached_right = test_marker(None, 5);
        let attached_left = test_marker(Some(BufferId(1)), 4);
        let attached_same = test_marker(Some(BufferId(1)), 4);
        let attached_different_pos = test_marker(Some(BufferId(1)), 5);
        let attached_different_buffer = test_marker(Some(BufferId(2)), 4);

        assert!(equal_value(&detached_left, &detached_right, 0));
        assert!(equal_value(&attached_left, &attached_same, 0));
        assert!(!equal_value(&attached_left, &attached_different_pos, 0));
        assert!(!equal_value(&attached_left, &attached_different_buffer, 0));
    });
}

#[test]
fn closure_equal_is_structural() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let env_a = Value::list(vec![Value::cons(Value::symbol("n"), Value::fixnum(5))]);
        let env_b = Value::list(vec![Value::cons(Value::symbol("n"), Value::fixnum(5))]);
        let env_c = Value::list(vec![Value::cons(Value::symbol("n"), Value::fixnum(10))]);

        let make = |env| {
            Value::make_lambda(LambdaData {
                params: LambdaParams::simple(vec![intern("x")]).into(),
                body: vec![Value::list(vec![
                    Value::symbol("+"),
                    Value::symbol("n"),
                    Value::symbol("x"),
                ])],
                env: Some(env),
                docstring: None,
                doc_form: None,
                interactive: None,
            })
        };

        let left = make(env_a);
        let same = make(env_b);
        let different = make(env_c);

        assert!(!eq_value(&left, &same));
        assert!(equal_value(&left, &same, 0));
        assert!(!equal_value(&left, &different, 0));
        assert_eq!(
            left.to_hash_key(&HashTableTest::Equal),
            same.to_hash_key(&HashTableTest::Equal)
        );
    });
}

#[test]
fn recursive_closure_equal_and_hash_are_structural() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let make_recursive = || {
            let binding = Value::cons(Value::symbol("f"), Value::NIL);
            let env = Value::list(vec![binding]);
            let closure = Value::make_lambda(LambdaData {
                params: LambdaParams::simple(vec![]).into(),
                body: vec![Value::symbol("f")],
                env: Some(env),
                docstring: None,
                doc_form: None,
                interactive: None,
            });
            binding.set_cdr(closure);
            closure
        };

        let left = make_recursive();
        let right = make_recursive();

        assert!(!eq_value(&left, &right));
        assert!(equal_value(&left, &right, 0));
        assert_eq!(
            left.to_hash_key(&HashTableTest::Equal),
            right.to_hash_key(&HashTableTest::Equal)
        );
    });
}

#[test]
fn equal_deferred_cycle_tracking_still_handles_circular_lists() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let left = Value::cons(Value::symbol("x"), Value::NIL);
        left.set_cdr(left);
        let right = Value::cons(Value::symbol("x"), Value::NIL);
        right.set_cdr(right);

        assert!(equal_value(&left, &right, 0));
    });
}

/// GNU `internal_equal_1` (`fns.c:2916-2934`) walks a list spine in a loop.
/// Cars are compared at `depth + 1`, and only a non-cons tail increments
/// depth. Attested Emacs 31.1: two fresh lists of 300 `(i . i)` pairs are
/// `equal`. `Value ==` is that comparison. Car nesting past 200 stays
/// unequal here; Lisp `equal` signals for that case instead.
#[test]
fn long_proper_list_partialeq_matches_lisp_equal() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let pairs = |last: i64| {
            Value::list(
                (1..=300)
                    .map(|i| {
                        let n = if i == 300 { last } else { i };
                        Value::cons(Value::fixnum(n), Value::fixnum(n))
                    })
                    .collect(),
            )
        };
        let left = pairs(300);
        let right = pairs(300);
        let different = pairs(0);

        assert!(!eq_value(&left, &right), "the lists are distinct objects");
        assert!(left != different, "a different last pair is not equal");

        let mut bounded = Value::fixnum(1);
        let mut bounded_copy = Value::fixnum(1);
        for _ in 0..200 {
            bounded = Value::cons(bounded, Value::NIL);
            bounded_copy = Value::cons(bounded_copy, Value::NIL);
        }
        assert!(
            bounded == bounded_copy,
            "car nesting of 200 is still equal; the cap is depth > 200"
        );

        let mut deep = Value::fixnum(1);
        let mut deep_copy = Value::fixnum(1);
        for _ in 0..201 {
            deep = Value::cons(deep, Value::NIL);
            deep_copy = Value::cons(deep_copy, Value::NIL);
        }
        assert!(
            deep != deep_copy,
            "car nesting past 200 stays unequal under PartialEq"
        );

        assert!(
            left == right,
            "a 300-element list of (i . i) is structurally equal"
        );
        assert_eq!(
            left.to_hash_key(&HashTableTest::Equal),
            right.to_hash_key(&HashTableTest::Equal),
            "equal lists must share an equal-table hash key"
        );

        let improper = || {
            let mut tail = Value::symbol("end");
            for i in (1..=300).rev() {
                tail = Value::cons(Value::fixnum(i), tail);
            }
            tail
        };
        let improper_left = improper();
        let improper_right = improper();
        assert!(
            improper_left == improper_right,
            "a long improper list is equal"
        );
        assert_eq!(
            improper_left.to_hash_key(&HashTableTest::Equal),
            improper_right.to_hash_key(&HashTableTest::Equal)
        );

        let long_cycle = || {
            let head = Value::cons(Value::fixnum(1), Value::NIL);
            let mut tail = head;
            for i in 2..=250 {
                let cell = Value::cons(Value::fixnum(i), Value::NIL);
                tail.set_cdr(cell);
                tail = cell;
            }
            tail.set_cdr(head);
            head
        };
        let cycle_left = long_cycle();
        let cycle_right = long_cycle();
        assert!(cycle_left == cycle_right, "a long circular list is equal");
        assert_eq!(
            cycle_left.to_hash_key(&HashTableTest::Equal),
            cycle_right.to_hash_key(&HashTableTest::Equal)
        );
    });
}

fn fixnum_list(len: usize) -> Value {
    let mut tail = Value::NIL;
    for i in (0..len).rev() {
        tail = Value::cons(Value::fixnum(i as i64), tail);
    }
    tail
}

/// The old seen scan was quadratic: a 2048-cell list did about 2e6 pointer
/// compares. The depth cap this replaced stopped near 201 cells, about 2e4
/// compares. The map has to stay under that.
#[test]
fn equal_key_seen_compares_stay_under_parent_order() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let key = fixnum_list(2048);
        let compares = super::equal_key_compare_count_for_test(key);
        assert!(
            compares < 20_000,
            "seen lookup on a 2048-list key did {compares} compares"
        );
    });
}

/// Building and dropping the stored key of a 100k-cell list must not recurse
/// one frame per cons. Quiet is not active, so this row checks completion
/// rather than wall time.
#[test]
fn equal_key_hundred_thousand_list_does_not_overflow() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let left = fixnum_list(100_000);
        let right = fixnum_list(100_000);
        assert!(left == right, "a 100k-element list is equal");
        let left_key = left.to_hash_key(&HashTableTest::Equal);
        let right_key = right.to_hash_key(&HashTableTest::Equal);
        // `assert!` rather than `assert_eq!`: derived `Debug` still recurses
        // along the cdr chain, so a failing debug print would overflow.
        assert!(
            left_key == right_key,
            "a 100k-element list key compares equal"
        );
        let mut left_hasher = std::collections::hash_map::DefaultHasher::new();
        let mut right_hasher = std::collections::hash_map::DefaultHasher::new();
        left_key.hash(&mut left_hasher);
        right_key.hash(&mut right_hasher);
        assert!(
            left_hasher.finish() == right_hasher.finish(),
            "a 100k-element list key hashes"
        );
        let cloned = left_key.clone();
        assert!(cloned == left_key, "a 100k-element list key clones");
    });
}

fn rust_hash(value: &Value) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// GNU `internal_equal_cycle` treats `#1=(1 . #1#)` and `#2=(1 1 . #2#)` as
/// equal. Rust `Hash` must agree, or a `HashMap` keyed by `Value` breaks.
#[test]
fn equal_cycle_shapes_share_a_rust_hash() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let one = Value::cons(Value::fixnum(1), Value::NIL);
        one.set_cdr(one);
        let two = Value::cons(Value::fixnum(1), Value::cons(Value::fixnum(1), Value::NIL));
        two.cons_cdr().set_cdr(two);

        assert!(!eq_value(&one, &two), "the two cycles are not eq");
        assert!(
            one == two,
            "a one-cell cycle of 1 and a two-cell cycle of 1 are equal"
        );
        assert!(
            rust_hash(&one) == rust_hash(&two),
            "equal cycle shapes must share a Rust hash"
        );
    });
}

#[test]
fn repeated_shallow_equal_avoids_cycle_tracking_overhead() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let make_value = || {
            Value::vector(vec![
                Value::symbol("menu-item"),
                Value::string("Option documentation"),
                Value::vector(vec![
                    Value::symbol("lambda"),
                    Value::list(vec![Value::symbol("interactive")]),
                    Value::symbol("doom/help"),
                ]),
            ])
        };
        let left = make_value();
        let right = make_value();

        let start = std::time::Instant::now();
        for _ in 0..200_000 {
            assert!(equal_value(&left, &right, 0));
        }
        let elapsed = start.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "shallow equal should not allocate cycle tracking for every call; elapsed={elapsed:?}"
        );
    });
}

#[test]
fn hash_key_char_int_equivalence() {
    crate::test_utils::init_test_tracing();
    for test in [HashTableTest::Eq, HashTableTest::Eql, HashTableTest::Equal] {
        let char_key = Value::char('a').to_hash_key(&test);
        let int_key = Value::fixnum(97).to_hash_key(&test);
        assert_eq!(char_key, int_key);
    }
}

#[test]
fn lambda_params_arity() {
    crate::test_utils::init_test_tracing();
    let p = LambdaParams {
        required: vec![intern("a"), intern("b")],
        optional: vec![intern("c")],
        rest: None,
    };
    assert_eq!(p.min_arity(), 2);
    assert_eq!(p.max_arity(), Some(3));

    let p2 = LambdaParams {
        required: vec![intern("a")],
        optional: vec![],
        rest: Some(intern("rest")),
    };
    assert_eq!(p2.min_arity(), 1);
    assert_eq!(p2.max_arity(), None);
}

#[test]
fn cons_accessors() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let c = Value::cons(Value::fixnum(1), Value::fixnum(2));
        assert_eq!(c.cons_car(), Value::fixnum(1));
        assert_eq!(c.cons_cdr(), Value::fixnum(2));
        c.set_car(Value::fixnum(10));
        assert_eq!(c.cons_car(), Value::fixnum(10));
    });
}

#[test]
fn cons_unchecked_matches_checked_on_a_cons() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let c = Value::cons(Value::fixnum(1), Value::fixnum(2));
        unsafe {
            assert_eq!(c.cons_car_unchecked(), c.cons_car());
            assert_eq!(c.cons_cdr_unchecked(), c.cons_cdr());
            assert_eq!(c.cons_car_unobserved_unchecked(), c.cons_car_unobserved());
            assert_eq!(c.cons_cdr_unobserved_unchecked(), c.cons_cdr_unobserved());
        }
    });
}

#[test]
fn value_is_copy_and_16_bytes() {
    crate::test_utils::init_test_tracing();
    // Value is Copy — this assignment would fail to compile if not.
    let a = Value::fixnum(42);
    let b = a; // copy, not move
    let _ = a; // still usable after copy
    let _ = b;

    assert_eq!(
        std::mem::size_of::<Value>(),
        8,
        "Value should stay word-sized under the tagged-pointer runtime"
    );
}

#[test]
fn float_equality() {
    crate::test_utils::init_test_tracing();
    use super::equal_value;

    with_test_heap(|| {
        // 1.0 == 1.0
        assert!(equal_value(
            &Value::make_float(1.0),
            &Value::make_float(1.0),
            0
        ));
        // Emacs equal: NaN == NaN (bitwise comparison via to_bits)
        assert!(equal_value(
            &Value::make_float(f64::NAN),
            &Value::make_float(f64::NAN),
            0
        ));
        // Inf == Inf
        assert!(equal_value(
            &Value::make_float(f64::INFINITY),
            &Value::make_float(f64::INFINITY),
            0
        ));
        // Different values are not equal
        assert!(!equal_value(
            &Value::make_float(1.0),
            &Value::make_float(2.0),
            0
        ));
        // Int and Float are not equal under equal_value
        assert!(!equal_value(&Value::fixnum(1), &Value::make_float(1.0), 0));
    });
}

#[test]
fn vector_operations() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let v = Value::vector(vec![
            Value::fixnum(10),
            Value::fixnum(20),
            Value::fixnum(30),
        ]);
        assert!(v.is_vector());
        let items = v.as_vector_data().unwrap().clone();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0], Value::fixnum(10));
        assert_eq!(items[1], Value::fixnum(20));
        assert_eq!(items[2], Value::fixnum(30));
    });
}

#[test]
fn list_length_proper() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let list = Value::list(vec![Value::fixnum(1), Value::fixnum(2), Value::fixnum(3)]);
        assert_eq!(super::list_length(&list), Some(3));
        assert_eq!(super::list_length(&Value::NIL), Some(0));
    });
}

#[test]
fn list_length_dotted() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        // (1 . 2) improper list
        let dotted = Value::cons(Value::fixnum(1), Value::fixnum(2));
        assert_eq!(super::list_length(&dotted), None);
    });
}

#[test]
fn list_length_circular() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let one = Value::cons(Value::fixnum(1), Value::NIL);
        one.set_cdr(one);
        assert_eq!(super::list_length(&one), None);

        let list = Value::list(vec![Value::fixnum(1), Value::fixnum(2), Value::fixnum(3)]);
        let cycle_start = list.cons_cdr();
        let cycle_tail = cycle_start.cons_cdr();
        cycle_tail.set_cdr(cycle_start);
        assert_eq!(super::list_length(&list), None);
    });
}

#[test]
fn as_int_as_float() {
    crate::test_utils::init_test_tracing();
    assert_eq!(Value::fixnum(42).as_int(), Some(42));
    assert_eq!(Value::make_float(3.125).as_int(), None);
    assert_eq!(Value::make_float(3.125).as_float(), Some(3.125));
    assert_eq!(Value::fixnum(42).as_float(), None);
    // as_number_f64 coerces both
    assert_eq!(Value::fixnum(7).as_number_f64(), Some(7.0));
    assert_eq!(Value::make_float(2.5).as_number_f64(), Some(2.5));
    assert_eq!(Value::NIL.as_number_f64(), None);
}

#[test]
fn type_predicates() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        assert!(Value::fixnum(1).is_integer());
        assert!(Value::fixnum(1).is_number());
        assert!(!Value::fixnum(1).is_float());

        assert!(Value::make_float(1.0).is_float());
        assert!(Value::make_float(1.0).is_number());
        assert!(!Value::make_float(1.0).is_integer());

        assert!(Value::string("hi").is_string());
        assert!(!Value::string("hi").is_integer());

        let c = Value::cons(Value::fixnum(1), Value::NIL);
        assert!(c.is_cons());
        assert!(c.is_list());

        assert!(Value::NIL.is_list());
        assert!(!Value::NIL.is_cons());

        assert!(Value::vector(vec![]).is_vector());
        assert!(Value::symbol("foo").is_bare_symbol());
        assert!(Value::keyword("bar").is_bare_keyword());
        assert!(Value::char('x').is_char());
    });
}

/// `list_iter` exists so that walking a list costs nothing. The allocating
/// alternative is what made the automatic-composition scan pay a
/// `Vec::with_capacity(16)` malloc/free for every character of the whole
/// buffer that had no composition rule.
#[test]
fn list_iter_walks_a_proper_list_without_allocating() {
    let list = Value::list(vec![Value::fixnum(1), Value::fixnum(2), Value::fixnum(3)]);
    let seen: Vec<i64> = list_iter(list).filter_map(|v| v.as_fixnum()).collect();
    assert_eq!(seen, vec![1, 2, 3]);

    // The empty list yields nothing, and asks for no memory to say so.
    assert_eq!(list_iter(Value::NIL).count(), 0);
}

/// An improper list yields its elements and stops at the non-cons tail,
/// where `list_to_vec` instead reports `None`. Both contracts are wanted:
/// the iterator is for consuming, `list_to_vec` for validating.
#[test]
fn list_iter_stops_at_an_improper_tail_where_list_to_vec_reports_none() {
    let improper = Value::cons(Value::fixnum(1), Value::fixnum(2));
    let seen: Vec<i64> = list_iter(improper).filter_map(|v| v.as_fixnum()).collect();
    assert_eq!(
        seen,
        vec![1],
        "the car is yielded, the non-cons tail ends it"
    );
    assert_eq!(list_to_vec(&improper), None);

    // A non-list is not a one-element list.
    assert_eq!(list_iter(Value::fixnum(7)).count(), 0);
}

/// A circular list TERMINATES the iteration rather than hanging. This is the
/// guard that hand-rolled cons walks keep forgetting, which is the reason to
/// have one iterator instead of many loops.
#[test]
fn list_iter_terminates_on_a_circular_list() {
    let tail = Value::cons(Value::fixnum(2), Value::NIL);
    let head = Value::cons(Value::fixnum(1), tail);
    tail.set_cdr(head);

    let count = list_iter(head).take(64).count();
    assert!(
        count < 64,
        "a circular list must stop the iterator, got {count} elements"
    );
    assert_eq!(
        list_to_vec(&head),
        None,
        "list_to_vec still reports the cycle"
    );
}

#[test]
fn list_iter_finish_termination_distinguishes_proper_dotted_and_cyclic() {
    let proper = Value::list(vec![Value::fixnum(1), Value::fixnum(2)]);
    assert_eq!(
        list_iter(proper).finish_termination(),
        ListTermination::Proper
    );
    assert_eq!(
        list_iter(Value::NIL).finish_termination(),
        ListTermination::Proper
    );

    let dotted = Value::cons(Value::fixnum(1), Value::fixnum(99));
    assert_eq!(
        list_iter(dotted).finish_termination(),
        ListTermination::Dotted(Value::fixnum(99))
    );
    let dotted_two = Value::cons(
        Value::fixnum(1),
        Value::cons(Value::fixnum(2), Value::fixnum(99)),
    );
    let mut iter = list_iter(dotted_two);
    assert_eq!(iter.termination(), None);
    assert_eq!(iter.next(), Some(Value::fixnum(1)));
    assert_eq!(iter.termination(), None);
    assert_eq!(
        iter.finish_termination(),
        ListTermination::Dotted(Value::fixnum(99))
    );
    assert_eq!(
        list_iter(Value::fixnum(7)).finish_termination(),
        ListTermination::Dotted(Value::fixnum(7))
    );

    let single_cycle = Value::cons(Value::fixnum(1), Value::NIL);
    single_cycle.set_cdr(single_cycle);
    assert_eq!(
        list_iter(single_cycle).finish_termination(),
        ListTermination::Cyclic
    );

    let c2_b = Value::cons(Value::fixnum(2), Value::NIL);
    let c2_a = Value::cons(Value::fixnum(1), c2_b);
    c2_b.set_cdr(c2_a);
    assert_eq!(
        list_iter(c2_a).finish_termination(),
        ListTermination::Cyclic
    );

    // Lasso cycle: a -> b -> c -> b.
    let lasso_c = Value::cons(Value::fixnum(3), Value::NIL);
    let lasso_b = Value::cons(Value::fixnum(2), lasso_c);
    let lasso_a = Value::cons(Value::fixnum(1), lasso_b);
    lasso_c.set_cdr(lasso_b);
    assert_eq!(
        list_iter(lasso_a).finish_termination(),
        ListTermination::Cyclic
    );

    // Non-cyclic list with repeated structurally equal entries must remain Proper.
    let repeated = Value::list(vec![
        Value::keyword(":a"),
        Value::fixnum(1),
        Value::keyword(":a"),
        Value::fixnum(1),
        Value::keyword(":a"),
        Value::fixnum(1),
    ]);
    assert_eq!(
        list_iter(repeated).finish_termination(),
        ListTermination::Proper
    );
}

#[test]
fn cons_visited_set_uses_pointer_identity_and_handles_overflow() {
    let mut set = ConsVisitedSet::<4>::new();
    // 20 distinct cons cells that are all structurally `equal` `(1 . 2)`.
    let cells: Vec<Value> = (0..20)
        .map(|_| Value::cons(Value::fixnum(1), Value::fixnum(2)))
        .collect();
    for &cell in &cells {
        let id = ConsIdentity::from_value(cell).expect("cons cell");
        assert!(
            set.insert(id),
            "distinct structurally-equal cons cells must each insert as new"
        );
    }
    for &cell in &cells {
        let id = ConsIdentity::from_value(cell).expect("cons cell");
        assert!(
            !set.insert(id),
            "re-inserting the same cons cell identity must return false"
        );
    }
    assert!(ConsIdentity::from_value(Value::fixnum(1)).is_none());
}

#[path = "hash_probe_test.rs"]
mod hash_probe;

#[path = "bounded_equal_key_test.rs"]
mod bounded_equal_key;

#[test]
fn gnu_assq_quit_polls_follows_for_each_tail_steps() {
    crate::test_utils::init_test_tracing();
    // GNU lisp.h:5886-5889: a match at cell k counts poll steps p < k and a
    // miss of length n counts p <= n, with p = 2, 6, 14, 30, ...
    assert_eq!(gnu_assq_quit_polls(1, 1), 0);
    assert_eq!(gnu_assq_quit_polls(2, 2), 0);
    assert_eq!(gnu_assq_quit_polls(3, 3), 1);
    assert_eq!(gnu_assq_quit_polls(6, 6), 1);
    assert_eq!(gnu_assq_quit_polls(7, 7), 2);
    assert_eq!(gnu_assq_quit_polls(14, 14), 2);
    assert_eq!(gnu_assq_quit_polls(15, 15), 3);
    assert_eq!(gnu_assq_quit_polls(0, 1), 0);
    assert_eq!(gnu_assq_quit_polls(0, 2), 1);
    assert_eq!(gnu_assq_quit_polls(0, 6), 2);
    assert_eq!(gnu_assq_quit_polls(0, 7), 2);
    assert_eq!(gnu_assq_quit_polls(0, 30), 4);
}

#[test]
fn lexenv_assq_indexed_reports_match_cell_and_walk_length() {
    crate::test_utils::init_test_tracing();
    with_test_heap(|| {
        let target = intern("rv-assq-target");
        let other = intern("rv-assq-other");
        let first = Value::make_cons(Value::from_sym_id(other), Value::fixnum(1));
        let second = Value::make_cons(Value::from_sym_id(target), Value::fixnum(2));
        let third = Value::make_cons(Value::from_sym_id(other), Value::fixnum(3));
        let env = Value::make_cons(
            first,
            Value::make_cons(second, Value::make_cons(third, Value::NIL)),
        );
        let (cell, examined) = lexenv_assq_indexed(env, target);
        let cell = cell.expect("the second cell binds the target");
        assert_eq!(cell.bits(), second.bits());
        assert_eq!(examined, 2, "the match is the second cell");
        let (none, examined) = lexenv_assq_indexed(env, intern("rv-assq-missing"));
        assert!(none.is_none());
        assert_eq!(examined, 3);
    });
}
