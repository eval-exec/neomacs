use neovm_value::heap_types::{LispMarker, MarkerBuffer};
use neovm_value::tagged::header::{MarkerObj, VecLikeHeader, VecLikeType};

use super::{INDEX_BUILD_THRESHOLD, MarkerIndexState, MarkerPositionIndex};
use crate::buffer::buffer::BufferId;
use crate::buffer::position::{CharLen, CharPos0, EmacsByteLen, EmacsBytePos, EmacsByteRange};
use crate::buffer::text::{TextEditRange, TextExtent};

fn make_marker_obj(bytepos: usize, charpos: usize, insertion_type: bool) -> Box<MarkerObj> {
    let data = LispMarker::new(
        MarkerBuffer::attached(BufferId(1)),
        CharPos0::new(charpos),
        EmacsBytePos::new(bytepos),
        insertion_type,
        true,
    );
    Box::new(MarkerObj {
        header: VecLikeHeader::new(VecLikeType::Marker),
        data,
    })
}

fn chain_boxes(markers: &mut [Box<MarkerObj>]) -> *mut MarkerObj {
    let mut head: *mut MarkerObj = std::ptr::null_mut();
    for m in markers.iter_mut() {
        let ptr: *mut MarkerObj = &mut **m;
        m.data.set_next_marker(head);
        m.data.set_chained(true);
        head = ptr;
    }
    head
}

#[test]
fn insert_skips_preceding_and_orders_mixed_before_after_across_chunks() {
    let mut markers: Vec<Box<MarkerObj>> = Vec::new();
    for i in 0..50 {
        markers.push(make_marker_obj(i * 2, i * 2, i % 2 == 1));
    }
    for i in 0..200 {
        markers.push(make_marker_obj(100, 100, i % 2 == 1));
    }
    for i in 0..50 {
        markers.push(make_marker_obj(101 + i * 3, 101 + i * 3, i % 2 == 0));
    }
    let head = chain_boxes(&mut markers);
    let mut index = unsafe { MarkerPositionIndex::from_live_chain(head) };
    assert_eq!(index.len(), 300);

    unsafe {
        index.adjust_for_insert(
            EmacsBytePos::new(100),
            TextExtent::new(CharLen::new(7), EmacsByteLen::new(10)),
        );
    }
    assert_eq!(index.len(), 300);

    for (i, m) in markers.iter().enumerate() {
        if i < 50 {
            assert_eq!(m.data.bytepos.get(), i * 2);
            assert_eq!(m.data.charpos.get(), i * 2);
        } else if i < 250 {
            if (i - 50) % 2 == 1 {
                assert_eq!(m.data.bytepos.get(), 110);
                assert_eq!(m.data.charpos.get(), 107);
            } else {
                assert_eq!(m.data.bytepos.get(), 100);
                assert_eq!(m.data.charpos.get(), 100);
            }
        } else {
            let orig = 101 + (i - 250) * 3;
            assert_eq!(m.data.bytepos.get(), orig + 10);
            assert_eq!(m.data.charpos.get(), orig + 7);
        }
    }

    // Follow-up insert at 105 should only shift markers >= 105.
    unsafe {
        index.adjust_for_insert(
            EmacsBytePos::new(105),
            TextExtent::new(CharLen::new(3), EmacsByteLen::new(3)),
        );
    }
    for (i, m) in markers.iter().enumerate() {
        if (50..250).contains(&i) {
            if (i - 50) % 2 == 1 {
                assert_eq!(m.data.bytepos.get(), 113);
            } else {
                assert_eq!(m.data.bytepos.get(), 100);
            }
        }
    }
}

#[test]
fn delete_and_replace_collapse_inside_and_shift_tail() {
    let mut markers: Vec<Box<MarkerObj>> = (0..180)
        .map(|i| make_marker_obj(i * 2, i * 2, i % 2 == 1))
        .collect();
    let head = chain_boxes(&mut markers);
    let mut index = unsafe { MarkerPositionIndex::from_live_chain(head) };

    let del_range = TextEditRange::new(
        EmacsByteRange::new(EmacsBytePos::new(100), EmacsBytePos::new(160)),
        CharPos0::new(100),
        CharPos0::new(160),
    );
    unsafe { index.adjust_for_delete(del_range) };
    for (i, m) in markers.iter().enumerate() {
        let orig = i * 2;
        if orig <= 100 {
            assert_eq!(m.data.bytepos.get(), orig);
        } else if orig <= 160 {
            assert_eq!(m.data.bytepos.get(), 100);
        } else {
            assert_eq!(m.data.bytepos.get(), orig - 60);
        }
    }

    let rep_range = TextEditRange::new(
        EmacsByteRange::new(EmacsBytePos::new(100), EmacsBytePos::new(120)),
        CharPos0::new(100),
        CharPos0::new(120),
    );
    unsafe {
        index.adjust_for_replace(
            rep_range,
            TextExtent::new(CharLen::new(5), EmacsByteLen::new(5)),
        );
    }
    for (i, m) in markers.iter().enumerate() {
        let orig = i * 2;
        let after_del = if orig <= 100 {
            orig
        } else if orig <= 160 {
            100
        } else {
            orig - 60
        };
        let expected = if after_del <= 100 {
            after_del
        } else if after_del < 120 {
            100
        } else {
            after_del - 20 + 5
        };
        assert_eq!(m.data.bytepos.get(), expected);
    }
}

#[test]
fn advance_move_remove_and_state_threshold_stay_consistent() {
    let mut markers: Vec<Box<MarkerObj>> = (0..(INDEX_BUILD_THRESHOLD + 40))
        .map(|i| make_marker_obj(i * 5, i * 5, false))
        .collect();
    let head = chain_boxes(&mut markers);
    let mut state = MarkerIndexState::default();
    for m in markers.iter_mut() {
        state.on_register(m.data.bytepos, &mut **m);
    }

    let idx = unsafe { state.prepare_for_edit(head) }.expect("above threshold should build index");
    assert_eq!(idx.len(), markers.len());

    let m10_ptr: *mut MarkerObj = &mut *markers[10];
    let old_pos = markers[10].data.bytepos;
    markers[10].data.bytepos = EmacsBytePos::new(500);
    markers[10].data.charpos = CharPos0::new(500);
    state.on_move(old_pos, EmacsBytePos::new(500), m10_ptr);

    let idx = unsafe { state.prepare_for_edit(head) }.unwrap();
    unsafe {
        idx.advance_at_position(
            EmacsBytePos::new(500),
            TextExtent::new(CharLen::new(12), EmacsByteLen::new(12)),
        );
    }
    assert_eq!(markers[10].data.bytepos.get(), 512);

    state.on_remove(EmacsBytePos::new(512), m10_ptr);
    let idx = unsafe { state.prepare_for_edit(head) }.unwrap();
    assert_eq!(idx.len(), markers.len() - 1);
}
