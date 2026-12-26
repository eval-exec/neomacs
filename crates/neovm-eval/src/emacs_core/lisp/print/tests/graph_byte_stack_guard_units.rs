//! Byte-printer cycle detection runs through the stack-local `PrintState`
//! traversal guard with no thread-local object stack.
use super::super::*;

#[test]
fn byte_printer_cycles_use_stateful_traversal_without_tls() {
    let _harness = crate::test_utils::unit_harness();
    let vec = Value::vector(vec![Value::NIL]);
    vec.set_vector_slot(0, vec);
    assert_eq!(print_value_bytes(&vec), b"[#0]");

    let cell = Value::cons(Value::NIL, Value::NIL);
    cell.set_cdr(cell);
    assert_eq!(print_value_bytes(&cell), b"(nil . #0)");

    let record = Value::make_record(vec![Value::symbol("foo"), Value::NIL]);
    record.set_record_slot(1, record);
    assert_eq!(print_value_bytes(&record), b"#s(foo #0)");
}
