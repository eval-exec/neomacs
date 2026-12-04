use super::*;

use crate::buffer::{EmacsByteRange, LispCharPos1};

use std::cell::RefCell;

#[test]
fn is_marker_rejects_non_markers() {
    crate::test_utils::init_test_tracing();
    assert!(!is_marker(&Value::NIL));
    assert!(!is_marker(&Value::fixnum(42)));
    assert!(!is_marker(&Value::vector(vec![Value::fixnum(1)])));
}

#[test]
fn set_marker_dead_buffer_ignores_invalid_position_before_detaching() {
    crate::test_utils::init_test_tracing();
    let mut buffers = BufferManager::new();
    let live = buffers.create_buffer("marker-live");
    buffers.replace_buffer_contents(live, "abc").unwrap();
    let dead = buffers.create_buffer("marker-dead");
    let dead_value = Value::make_buffer(dead);
    assert!(buffers.kill_buffer(dead));
    let marker = make_registered_buffer_marker(&mut buffers, live, LispCharPos1::new(2), true);
    let invalid_position = Value::list(vec![Value::symbol("invalid-position")]);

    let returned =
        builtin_set_marker_in_buffers(&mut buffers, &[marker, invalid_position, dead_value])
            .expect("a dead target detaches before POSITION is checked");

    assert_eq!(returned, marker);
    let data = marker.as_marker_data().unwrap();
    assert_eq!(data.buffer_id(), None);
    assert!(!data.chained());
    assert_eq!(data.charpos.to_lisp(), LispCharPos1::new(2));
    assert!(data.insertion_type());
    assert!(data.last_position_valid());
}
