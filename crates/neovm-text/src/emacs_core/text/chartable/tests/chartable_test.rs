use super::*;

#[test]
fn maybe_unify_char_fixnum_returns_unified() {
    let val = Value::fixnum(0x4E2D);
    assert_eq!(maybe_unify_char(0x110000, &val), 0x4E2D);
}

#[test]
fn maybe_unify_char_nil_is_identity() {
    assert_eq!(maybe_unify_char(0x110042, &Value::NIL), 0x110042);
}

#[test]
fn maybe_unify_char_out_of_range_fixnum_is_identity() {
    let val = Value::fixnum(MAX_CHAR + 1);
    assert_eq!(maybe_unify_char(0x110000, &val), 0x110000);
}

/// The runs `for_each_non_nil_char_table_run` reports, keys decoded.
fn reported_runs(table: &Value) -> Vec<(i64, i64, Value)> {
    let mut runs = Vec::new();
    for_each_non_nil_char_table_run(table, |key, value| {
        let range = if key.is_cons() {
            (key.cons_car().as_fixnum(), key.cons_cdr().as_fixnum())
        } else {
            (key.as_fixnum(), key.as_fixnum())
        };
        if let (Some(from), Some(to)) = range {
            runs.push((from, to, value));
        }
    });
    runs
}

#[test]
fn value_runs_are_the_reported_non_nil_runs() {
    crate::test_utils::init_test_tracing();
    let latin = Value::symbol("latin");
    let greek = Value::symbol("greek");
    let han = Value::symbol("han");
    let set = |table: Value, from: i64, to: i64, value: Value| {
        char_table_set_range_direct(table, from, to, value, SymbolMode::Bare);
    };
    // Ranges inside one sub-char-table, across sub-table boundaries, touching
    // (to merge) and gapped, plus a single character and the last character.
    let fill = |table: Value| {
        set(table, 0x41, 0x5a, latin);
        set(table, 0x5b, 0x60, latin);
        set(table, 0x61, 0x7a, latin);
        set(table, 0xc0, 0x24f, latin);
        set(table, 0x370, 0x3ff, greek);
        set(table, 0x1f00, 0x1fff, greek);
        set(table, 0x2e80, 0x2fdf, han);
        set(table, 0x4e00, 0x9fff, han);
        set(table, 0x20000, 0x2a6df, han);
        set(table, 0x10ffff, 0x10ffff, latin);
        set(table, 0x3fff80, 0x3fffff, greek);
    };

    let plain = Value::make_char_table(Value::NIL, Value::NIL, 0);
    fill(plain);
    let defaulted = Value::make_char_table(Value::NIL, Value::NIL, 0);
    fill(defaulted);
    defaulted.with_char_table_mut(|obj| obj.set_default(han));
    let parent = Value::make_char_table(Value::NIL, Value::NIL, 0);
    set(parent, 0x100, 0x10ff, greek);
    set(parent, 0x3000, 0x30ff, han);
    let child = Value::make_char_table(Value::NIL, Value::NIL, 0);
    fill(child);
    child.with_char_table_mut(|obj| obj.set_parent(parent));

    for (name, table) in [("plain", plain), ("defaulted", defaulted), ("child", child)] {
        assert_eq!(
            char_table_value_runs(&table),
            reported_runs(&table),
            "{name} table"
        );
    }
    let latin_runs: Vec<_> = char_table_value_runs(&plain)
        .into_iter()
        .filter(|&(_, _, value)| value == latin)
        .map(|(from, to, _)| (from, to))
        .collect();
    assert_eq!(
        latin_runs,
        vec![(0x41, 0x7a), (0xc0, 0x24f), (0x10ffff, 0x10ffff)]
    );
    assert!(char_table_value_runs(&Value::fixnum(1)).is_empty());
}
