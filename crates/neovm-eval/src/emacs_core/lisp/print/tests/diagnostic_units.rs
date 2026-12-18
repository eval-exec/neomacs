use super::*;
use neovm_value::value::{
    HashKey, HashTableTest, StringTextPropertyRun, Value, set_string_text_properties_for_value,
};

fn build_shared_vector_dag(levels: usize) -> Value {
    let mut node = Value::vector(vec![Value::symbol("leaf")]);
    for _ in 0..levels {
        node = Value::vector(vec![node, node]);
    }
    node
}

#[test]
fn shared_80_level_vector_dag_renders_bounded_in_microseconds() {
    let _harness = crate::test_utils::unit_harness();
    let dag = build_shared_vector_dag(80);
    let rendered = format_value_for_diagnostic(&dag);
    assert!(
        rendered.len() <= DiagnosticBudget::COMPACT.max_bytes + TRUNCATION_ELLIPSIS.len(),
        "DAG render exceeded byte budget: {rendered}"
    );
    assert!(
        rendered.contains("#<shared>") || rendered.contains('#'),
        "DAG render should mark sharing or depth cutoff: {rendered}"
    );
}

#[test]
fn shared_80_level_dag_with_large_depth_budget_stays_bounded_by_sharing_and_nodes() {
    let _harness = crate::test_utils::unit_harness();
    let dag = build_shared_vector_dag(80);
    let deep_budget = DiagnosticBudget {
        max_depth: 200,
        max_length: 8,
        max_bytes: 512,
        max_nodes: 32,
        max_string_chars: 64,
    };
    let rendered = format_value_for_diagnostic_with_budget(&dag, deep_budget);
    assert!(
        rendered.len() <= deep_budget.max_bytes + TRUNCATION_ELLIPSIS.len(),
        "deep DAG render exceeded byte budget: {rendered}"
    );
    assert!(
        rendered.contains("#<shared>") || rendered.contains("..."),
        "deep DAG render should stop via sharing or node/byte cap: {rendered}"
    );
}

#[test]
fn circular_cons_and_vector_render_cycle_marker_without_hanging() {
    let _harness = crate::test_utils::unit_harness();
    let cons = Value::cons(Value::fixnum(1), Value::NIL);
    cons.set_cdr(cons);
    assert_eq!(format_value_for_diagnostic(&cons), "(1 . #<cycle>)");

    let nested_spine_cycle = Value::cons(Value::fixnum(1), Value::cons(Value::NIL, Value::NIL));
    let second_cell = nested_spine_cycle.cons_cdr();
    second_cell.set_car(second_cell);
    assert_eq!(
        format_value_for_diagnostic(&nested_spine_cycle),
        "(1 #<cycle>)"
    );

    let vec = Value::vector(vec![Value::NIL]);
    let _ = vec.set_vector_slot(0, vec);
    assert_eq!(format_value_for_diagnostic(&vec), "[#<cycle>]");
}

#[test]
fn raii_guard_distinguishes_active_cycle_from_sibling_dag_sharing() {
    let _harness = crate::test_utils::unit_harness();
    let shared = Value::vector(vec![Value::fixnum(1), Value::fixnum(2)]);
    let pair = Value::list(vec![shared, shared]);
    assert_eq!(
        format_value_for_diagnostic(&pair),
        "([1 2] #<shared>)",
        "second sibling reference must be marked #<shared>, not #<cycle>"
    );
}

#[test]
fn huge_flat_collections_and_multibyte_strings_respect_bounds_and_utf8_boundaries() {
    let _harness = crate::test_utils::unit_harness();
    let huge_vec = Value::vector((0..10_000).map(Value::fixnum).collect());
    assert_eq!(
        format_value_for_diagnostic(&huge_vec),
        "[0 1 2 3 4 5 6 7 ...]"
    );

    let mut huge_list = Value::NIL;
    for i in (0..10_000).rev() {
        huge_list = Value::cons(Value::fixnum(i), huge_list);
    }
    assert_eq!(
        format_value_for_diagnostic(&huge_list),
        "(0 1 2 3 4 5 6 7 ...)"
    );

    // 4-byte UTF-8 characters so byte slicing would panic if not char-boundary safe.
    let emoji_str = Value::string("🦀".repeat(5_000));
    let tight = DiagnosticBudget {
        max_depth: 2,
        max_length: 4,
        max_bytes: 15,
        max_nodes: 16,
        max_string_chars: 100,
    };
    let rendered = format_value_for_diagnostic_with_budget(&emoji_str, tight);
    assert!(rendered.ends_with("..."), "expected truncation: {rendered}");
    assert!(
        rendered.len() <= tight.max_bytes + TRUNCATION_ELLIPSIS.len(),
        "emoji render exceeded byte budget: {rendered}"
    );
}

#[test]
fn opaque_heap_objects_render_in_o1_without_traversing_contents() {
    let _harness = crate::test_utils::unit_harness();
    let ht = Value::hash_table(HashTableTest::Eq);
    ht.with_hash_table_mut(|table| {
        for i in 0..128 {
            let key = Value::fixnum(i);
            table.insert(HashKey::Int(i), key, build_shared_vector_dag(40));
        }
    });
    assert_eq!(format_value_for_diagnostic(&ht), "#<hash-table len=128>");

    let big = Value::bignum(malachite::Integer::from(1u32) << 1000u32);
    assert_eq!(format_value_for_diagnostic(&big), "#<bignum bits=1001>");

    let small_big =
        Value::bignum((malachite::Integer::from(1u32) << 80u32) + malachite::Integer::from(7u32));
    assert_eq!(
        format_value_for_diagnostic(&small_big),
        "1208925819614629174706183"
    );
}

#[test]
fn diagnostic_text_and_values_slice_enforce_bounds() {
    let bounded = DiagnosticText::from_str_bounded(&"é".repeat(100), 5);
    assert_eq!(bounded.as_str(), "éé...");

    let items: Vec<Value> = (0..20).map(Value::fixnum).collect();
    let rendered = format!("{}", diagnostic_values(&items));
    assert_eq!(rendered, "[0, 1, 2, 3, 4, 5, 6, 7, ...]");
}

#[test]
fn string_text_property_dags_are_not_traversed() {
    let _harness = crate::test_utils::unit_harness();
    let text = Value::string("hello");
    let dag = build_shared_vector_dag(80);
    set_string_text_properties_for_value(
        text,
        vec![StringTextPropertyRun {
            start: 0,
            end: 5,
            plist: Value::list(vec![Value::symbol("dag"), dag]),
        }],
    );
    assert_eq!(format_value_for_diagnostic(&text), "\"hello\"");
}

#[test]
fn oversized_numeric_symbol_respects_budget_without_full_scan() {
    let _harness = crate::test_utils::unit_harness();

    // Short names preserve exact `symbol_name_confusing` spelling.
    let short_num = Value::symbol("12345");
    assert_eq!(format_value_for_diagnostic(&short_num), "\\12345");
    let short_mixed = Value::symbol("123abc");
    assert_eq!(format_value_for_diagnostic(&short_mixed), "123abc");

    // Oversized numeric-looking symbol conservatively escapes its leading char
    // and stops at the byte budget without scanning the full name.
    let huge_digits_name = "1".repeat(100_000);
    let huge_digits = Value::from_sym_id(neovm_value::intern::make_uninterned_symbol(
        &huge_digits_name,
    ));
    let tight = DiagnosticBudget {
        max_bytes: 8,
        ..DiagnosticBudget::COMPACT
    };
    let rendered = format_value_for_diagnostic_with_budget(&huge_digits, tight);
    assert_eq!(rendered, "\\1111111...");

    // Zero byte budget still terminates immediately with the truncation marker.
    let zero = DiagnosticBudget {
        max_bytes: 0,
        ..DiagnosticBudget::COMPACT
    };
    assert_eq!(
        format_value_for_diagnostic_with_budget(&huge_digits, zero),
        "..."
    );
}
