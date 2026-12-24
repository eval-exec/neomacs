use neovm_text::emacs_core::chartable::{
    char_table_set_range_direct, char_table_write_tick, for_each_non_nil_char_table_run,
};
use neovm_value::tagged::SymbolMode;
use neovm_value::value::Value;

use super::script_ranges;

/// What the per-call walk this index replaced returned for SCRIPT.
fn walked_ranges(table: &Value, script: Value) -> Vec<(u32, u32)> {
    let mut ranges = Vec::new();
    for_each_non_nil_char_table_run(table, |key, value| {
        if value != script {
            return;
        }
        let (from, to) = if key.is_cons() {
            (key.cons_car().as_fixnum(), key.cons_cdr().as_fixnum())
        } else {
            (key.as_fixnum(), key.as_fixnum())
        };
        ranges.push((from.unwrap() as u32, to.unwrap() as u32));
    });
    ranges
}

fn set(table: Value, from: i64, to: i64, value: Value) {
    char_table_set_range_direct(table, from, to, value, SymbolMode::Bare);
}

fn script_table() -> Value {
    let table = Value::make_char_table(Value::NIL, Value::NIL, 0);
    set(table, 0x41, 0x5a, Value::symbol("latin"));
    set(table, 0x61, 0x7a, Value::symbol("latin"));
    set(table, 0x370, 0x3ff, Value::symbol("greek"));
    set(table, 0x4e00, 0x9fff, Value::symbol("han"));
    set(table, 0x20000, 0x2a6df, Value::symbol("han"));
    table
}

#[test]
fn indexed_ranges_are_the_walked_ranges() {
    crate::test_utils::init_test_tracing();
    let table = script_table();
    for name in ["latin", "greek", "han", "cyrillic"] {
        let script = Value::symbol(name);
        assert_eq!(
            &*script_ranges(&table, script),
            walked_ranges(&table, script).as_slice(),
            "{name}"
        );
    }
}

#[test]
fn a_table_write_reindexes() {
    crate::test_utils::init_test_tracing();
    let table = script_table();
    let greek = Value::symbol("greek");
    assert_eq!(&*script_ranges(&table, greek), &[(0x370, 0x3ff)]);

    set(table, 0x1f00, 0x1fff, greek);

    assert_eq!(
        &*script_ranges(&table, greek),
        &[(0x370, 0x3ff), (0x1f00, 0x1fff)]
    );
}

#[test]
fn another_table_is_indexed_on_its_own() {
    crate::test_utils::init_test_tracing();
    let first = script_table();
    let latin = Value::symbol("latin");
    assert_eq!(script_ranges(&first, latin).len(), 2);

    let second = Value::make_char_table(Value::NIL, Value::NIL, 0);
    assert!(script_ranges(&second, latin).is_empty());
    assert_eq!(script_ranges(&first, latin).len(), 2);
}

/// The index trusts (table identity, tick) to name a table state; a new
/// table that reuses a collected table's address must still move the tick.
#[test]
fn allocating_a_char_table_moves_the_tick() {
    crate::test_utils::init_test_tracing();
    let before = char_table_write_tick();
    let _table = Value::make_char_table(Value::NIL, Value::NIL, 0);
    assert_ne!(char_table_write_tick(), before);
}
