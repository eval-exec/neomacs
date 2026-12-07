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

#[test]
fn point_marker_family_creation_does_not_visit_existing_marker_chains() {
    use crate::buffer::buffer_text::marker_unlink_visit_count;
    use neovm_value::value::scratch_bridge::{
        push_scratch_gc_root, restore_scratch_gc_roots, save_scratch_gc_roots,
    };

    struct MarkerRoots(usize);
    impl Drop for MarkerRoots {
        fn drop(&mut self) {
            restore_scratch_gc_roots(self.0);
        }
    }

    crate::test_utils::init_test_tracing();
    let _roots = MarkerRoots(save_scratch_gc_roots());
    let mut buffers = BufferManager::new();
    let buffer_id = buffers.create_buffer("point-marker-cost");
    buffers.set_current(buffer_id);
    buffers
        .replace_buffer_contents(buffer_id, "aéあbc")
        .unwrap();
    let mut existing = Vec::new();
    for index in 0..256 {
        let marker = make_marker_value(None, None, index % 2 != 0);
        push_scratch_gc_root(marker);
        register_marker_in_buffers(
            &mut buffers,
            &marker,
            Some(buffer_id),
            Some(LispCharPos1::new(3)),
        );
        existing.push(marker);
    }
    let buffer = buffers.get_mut(buffer_id).unwrap();
    buffer.narrow_to_emacs_byte_range(EmacsByteRange::new(
        EmacsBytePos::new(1),
        EmacsBytePos::new(7),
    ));
    buffer.goto_emacs_byte_pos(EmacsBytePos::new(3));
    let before_chain = buffer.marker_chain_ptrs();
    let before_visits = marker_unlink_visit_count();
    let mut created = Vec::new();
    {
        let mut create = |constructor: fn(&mut BufferManager, Vec<Value>) -> EvalResult| {
            let marker = constructor(&mut buffers, Vec::new()).unwrap();
            push_scratch_gc_root(marker);
            created.push(marker);
        };
        create(builtin_point_marker_in_buffers);
        create(builtin_point_min_marker_in_buffers);
        create(builtin_point_max_marker_in_buffers);
    }
    let visits = marker_unlink_visit_count() - before_visits;

    for (marker, (position, byte)) in created.iter().zip([(3, 3), (2, 1), (5, 7)]) {
        let data = marker.as_marker_data().unwrap();
        assert_eq!(data.buffer_id(), Some(buffer_id));
        assert_eq!(data.charpos.to_lisp().as_i64(), position);
        assert_eq!(data.bytepos.get(), byte);
        assert!(data.chained());
        assert!(data.last_position_valid());
        assert!(!data.insertion_type());
    }
    for (index, marker) in existing.iter().enumerate() {
        let data = marker.as_marker_data().unwrap();
        assert_eq!(data.buffer_id(), Some(buffer_id));
        assert_eq!(data.charpos.to_lisp().as_i64(), 3);
        assert_eq!(data.bytepos.get(), 3);
        assert_eq!(data.insertion_type(), index % 2 != 0);
        assert!(data.chained());
    }
    let after_chain = buffers.get(buffer_id).unwrap().marker_chain_ptrs();
    let new_heads: Vec<_> = created
        .iter()
        .rev()
        .map(|marker| {
            marker.as_veclike_ptr().unwrap() as *mut neovm_value::tagged::header::MarkerObj
        })
        .collect();
    assert_eq!(&after_chain[..3], new_heads.as_slice());
    assert_eq!(&after_chain[3..], before_chain.as_slice());
    assert_eq!(
        visits, 0,
        "fresh point-family markers must not scan old chains"
    );
}
