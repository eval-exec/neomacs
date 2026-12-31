use super::*;
use crate::buffer::BufferId;
use neovm_value::heap_types::OverlayDataInit;

#[cfg(test)]
#[path = "local_move_test.rs"]
mod local_move;

fn overlay(start: usize, end: usize) -> Value {
    Value::make_overlay(OverlayDataInit {
        serial: neovm_value::heap_types::OverlaySerialSource::Mint,
        plist: Value::NIL,
        buffer: Some(BufferId(1)),
        start,
        end,
        front_advance: false,
        rear_advance: false,
    })
}

#[doc(hidden)]
pub fn range(start: usize, end: usize) -> EmacsByteRange {
    EmacsByteRange::from_usize(start, end)
}

#[test]
fn same_start_order_survives_balancing_and_removal() {
    crate::test_utils::init_test_tracing();
    let mut index = OverlayIndex::new();
    let overlays: Vec<_> = (0..65).map(|_| overlay(2, 8)).collect();
    for overlay in &overlays {
        assert!(index.attach(*overlay, range(2, 8)));
    }

    let mut expected: Vec<_> = overlays
        .iter()
        .rev()
        .map(|overlay| overlay.bits())
        .collect();
    let actual: Vec<_> = index
        .overlays_at(EmacsBytePos::new(4))
        .into_iter()
        .map(|overlay| overlay.bits())
        .collect();
    assert_eq!(actual, expected);
    let removed = overlays[32];
    assert_eq!(index.detach(removed), Some(range(2, 8)));
    expected.retain(|identity| *identity != removed.bits());
    let actual: Vec<_> = index
        .overlays_at(EmacsBytePos::new(4))
        .into_iter()
        .map(|overlay| overlay.bits())
        .collect();
    assert_eq!(actual, expected);
    index.assert_invariants();
}

#[test]
fn detach_non_root_entry_preserves_interval_augmentation() {
    crate::test_utils::init_test_tracing();
    let mut index = OverlayIndex::new();
    let middle = overlay(20, 21);
    let left = overlay(10, 100);
    let right = overlay(30, 31);
    let far_right = overlay(40, 41);
    for (overlay, range) in [
        (middle, range(20, 21)),
        (left, range(10, 100)),
        (right, range(30, 31)),
        (far_right, range(40, 41)),
    ] {
        assert!(index.attach(overlay, range));
    }

    assert_eq!(index.detach(middle), Some(range(20, 21)));
    assert_eq!(index.overlays_at(EmacsBytePos::new(35)), vec![left]);
    assert_eq!(
        index.overlays_at(EmacsBytePos::new(40)),
        vec![left, far_right]
    );
}

#[test]
fn high_fanout_split_borrow_and_merge_preserve_all_indexes() {
    crate::test_utils::init_test_tracing();
    let mut index = OverlayIndex::new();
    let entries: Vec<_> = (0..257)
        .map(|entry| {
            let start = 10 + entry * 3;
            (overlay(start, start + 2), range(start, start + 2))
        })
        .collect();
    for (overlay, range) in &entries {
        assert!(index.attach(*overlay, *range));
    }
    index.assert_invariants();

    // Removing alternating runs forces both sibling borrowing and merging at
    // leaf level; draining most of the tree then collapses branch levels.
    for offset in [0, 2, 1] {
        for (entry, (overlay, expected)) in entries.iter().enumerate() {
            if entry % 3 == offset {
                assert_eq!(index.detach(*overlay), Some(*expected));
                index.assert_invariants();
            }
        }
    }
    assert!(index.is_empty());
    index.assert_invariants();
}

#[test]
fn sorted_batch_constructs_balanced_authoritative_indexes() {
    crate::test_utils::init_test_tracing();
    let entries: Vec<_> = (0..2_000)
        .map(|index| {
            let start = 10 + index * 2;
            let value = overlay(start, start + 1);
            (value, range(start, start + 1))
        })
        .collect();
    let mut index = OverlayIndex::new();

    assert!(index.attach_batch(&entries, OverlayBatchOrder::AttachmentSequence));
    assert!(index.interval_height() <= 12);
    index.assert_invariants();

    for (value, expected) in entries.iter().step_by(199) {
        assert_eq!(index.range(*value), Some(*expected));
        assert_eq!(
            index.overlays_at(expected.start()),
            vec![*value],
            "batch-built interval query diverged"
        );
        assert_eq!(
            value.as_overlay_data().unwrap().current_range(),
            (expected.start().get(), expected.end().get())
        );
    }
}

#[test]
fn batch_order_type_distinguishes_attachment_from_query_order() {
    crate::test_utils::init_test_tracing();
    let first = overlay(2, 8);
    let second = overlay(2, 8);
    let third = overlay(2, 8);
    let entries = vec![
        (first, range(2, 8)),
        (second, range(2, 8)),
        (third, range(2, 8)),
    ];

    let mut attached = OverlayIndex::new();
    assert!(attached.attach_batch(&entries, OverlayBatchOrder::AttachmentSequence));
    assert_eq!(
        attached
            .overlays_at(EmacsBytePos::new(4))
            .into_iter()
            .map(Value::bits)
            .collect::<Vec<_>>(),
        vec![third.bits(), second.bits(), first.bits()]
    );

    let mut restored = OverlayIndex::new();
    assert!(restored.attach_batch(&entries, OverlayBatchOrder::AscendingQueryOrder));
    assert_eq!(
        restored
            .overlays_at(EmacsBytePos::new(4))
            .into_iter()
            .map(Value::bits)
            .collect::<Vec<_>>(),
        vec![first.bits(), second.bits(), third.bits()]
    );
}

#[test]
fn deferred_endpoint_index_publishes_once_then_tracks_mutations() {
    crate::test_utils::init_test_tracing();
    crate::buffer::overlay::reset_endpoint_publication_interval_read_count();
    let mut index = OverlayIndex::new();
    let first = overlay(10, 12);
    let second = overlay(20, 23);
    assert!(index.attach(first, range(10, 12)));
    assert!(index.attach(second, range(20, 23)));
    assert!(!index.is_endpoints_published());
    // Explicit semantic-index publication remains lazy and happens once.
    index.publish_endpoints();

    assert_eq!(
        index.next_boundary_after(EmacsBytePos::new(1), EmacsBytePos::new(100)),
        Some(EmacsBytePos::new(10))
    );
    assert!(index.is_endpoints_published());
    assert_eq!(
        crate::buffer::overlay::endpoint_publication_interval_read_count(),
        1
    );

    assert_eq!(
        index.next_boundary_after(EmacsBytePos::new(10), EmacsBytePos::new(100)),
        Some(EmacsBytePos::new(12))
    );
    assert_eq!(
        crate::buffer::overlay::endpoint_publication_interval_read_count(),
        1,
        "a published endpoint index must not touch the interval tree"
    );

    let third = overlay(30, 34);
    assert!(index.attach(third, range(30, 34)));
    assert_eq!(index.detach(second), Some(range(20, 23)));
    assert_eq!(
        index.previous_boundary_before(EmacsBytePos::new(100), EmacsBytePos::ZERO),
        Some(EmacsBytePos::new(34))
    );
    index.assert_invariants();
}

#[test]
fn reverse_endpoint_stream_is_the_exact_inverse_across_tree_levels() {
    crate::test_utils::init_test_tracing();
    let mut index = OverlayIndex::new();
    for entry in 0..65 {
        let start = 2 + entry * 3;
        let value = overlay(start, start + 2);
        assert!(index.attach(value, range(start, start + 2)));
    }

    let bounds = range(0, 256);
    let forward = index
        .endpoint_records_strictly_within(bounds, OverlayPropertyFilter::unfiltered())
        .map(|endpoint| (endpoint.position, endpoint.overlay.bits(), endpoint.kind))
        .collect::<Vec<_>>();
    let reverse = index
        .endpoint_records_strictly_within_reverse(bounds, OverlayPropertyFilter::unfiltered())
        .map(|endpoint| (endpoint.position, endpoint.overlay.bits(), endpoint.kind))
        .collect::<Vec<_>>();

    assert_eq!(reverse, forward.into_iter().rev().collect::<Vec<_>>());
}

fn overlay_with_plist(start: usize, end: usize, plist: Value) -> Value {
    Value::make_overlay(OverlayDataInit {
        serial: neovm_value::heap_types::OverlaySerialSource::Mint,
        plist,
        buffer: Some(BufferId(1)),
        start,
        end,
        front_advance: false,
        rear_advance: false,
    })
}

#[test]
fn category_summary_tracks_attach_mutate_evaporate_overflow_and_clear() {
    crate::test_utils::init_test_tracing();
    let mut index = OverlayIndex::new();
    let cat_key = Value::symbol("category");
    let evap_key = Value::symbol("evaporate");
    let c0 = neovm_value::intern::intern("cat-summary-0");
    let c1 = neovm_value::intern::intern("cat-summary-1");

    // Empty index: no categories.
    assert!(!index.any_category_symbol(|_| true));
    assert_eq!(index.category_summary, OverlayCategorySummary::EMPTY);

    // Attach overlay with category c0 and evaporate = t.
    let ov0 = overlay_with_plist(
        2,
        6,
        Value::list(vec![cat_key, Value::from_sym_id(c0), evap_key, Value::T]),
    );
    assert!(index.attach(ov0, range(2, 6)));
    assert!(index.any_category_symbol(|s| s == c0));
    assert!(!index.any_category_symbol(|s| s == c1));
    index.assert_invariants();

    // Mutate category from c0 -> c1 via plist update + overlay_category_changed.
    ov0.with_overlay_data_mut(|d| {
        d.plist = Value::list(vec![cat_key, Value::from_sym_id(c1), evap_key, Value::T]);
    });
    index.overlay_category_changed(Some(c0), Some(c1));
    assert!(!index.any_category_symbol(|s| s == c0));
    assert!(index.any_category_symbol(|s| s == c1));
    index.assert_invariants();

    // Overflow (> 8 distinct categories) and shrink back via detach.
    let mut extra_overlays = Vec::new();
    let mut extra_syms = Vec::new();
    for i in 2..12 {
        let sym = neovm_value::intern::intern(&format!("cat-summary-{i}"));
        let ov = overlay_with_plist(
            10 + i,
            12 + i,
            Value::list(vec![cat_key, Value::from_sym_id(sym)]),
        );
        assert!(index.attach(ov, range(10 + i, 12 + i)));
        extra_overlays.push(ov);
        extra_syms.push(sym);
    }
    assert_eq!(index.category_summary, OverlayCategorySummary::Overflow);
    for &sym in &extra_syms {
        assert!(index.any_category_symbol(|s| s == sym));
    }
    index.assert_invariants();

    // Detach extras so distinct count drops back below inline cap (only c1 remains).
    for ov in extra_overlays {
        assert!(index.detach(ov).is_some());
    }
    assert!(matches!(
        index.category_summary,
        OverlayCategorySummary::Exact { len: 1, .. }
    ));
    assert!(index.any_category_symbol(|s| s == c1));
    index.assert_invariants();

    // Evaporate ov0 via deletion covering [2, 6): category summary becomes empty.
    let _ = index.adjust_for_delete(range(1, 8));
    assert!(!index.any_category_symbol(|_| true));
    assert_eq!(index.category_summary, OverlayCategorySummary::EMPTY);
    index.assert_invariants();

    // Attach batch with `nil`, `t`, and a non-symbol as category values, then clear.
    let ov_nil = overlay_with_plist(1, 3, Value::list(vec![cat_key, Value::NIL]));
    let ov_t = overlay_with_plist(3, 5, Value::list(vec![cat_key, Value::T]));
    let ov_non_sym = overlay_with_plist(5, 7, Value::list(vec![cat_key, Value::fixnum(42)]));
    assert!(index.attach_batch(
        &[
            (ov_nil, range(1, 3)),
            (ov_t, range(3, 5)),
            (ov_non_sym, range(5, 7)),
        ],
        OverlayBatchOrder::AttachmentSequence,
    ));
    assert!(index.any_category_symbol(|s| s == NIL_SYM_ID));
    assert!(index.any_category_symbol(|s| s == T_SYM_ID));
    index.assert_invariants();

    index.clear();
    assert!(!index.any_category_symbol(|_| true));
    assert_eq!(index.category_summary, OverlayCategorySummary::EMPTY);
    index.assert_invariants();
}

#[test]
fn guard_free_endpoint_records_streams_across_chunk_boundaries_same_position() {
    crate::test_utils::init_test_tracing();
    let mut index = OverlayIndex::new();
    // Place 80 overlays all sharing the exact same start/end (10, 20) so a
    // single byte position spans more than one ENDPOINT_CHUNK_SIZE (64) chunk.
    for _ in 0..80 {
        let ov = overlay(10, 20);
        assert!(index.attach(ov, range(10, 20)));
    }
    let bounds = range(0, 30);
    let forward: Vec<_> = index
        .endpoint_records_chunked_strictly_within(
            bounds,
            OverlayPropertyFilter::unfiltered(),
            EndpointScanDirection::Forward,
        )
        .map(|ep| {
            // Prove `core.read()` is NOT held while yielding: acquiring
            // `intervals.read()` and even `core.try_write()` must succeed.
            let _ = index.intervals.read();
            assert!(
                index.core.try_write().is_some(),
                "GuardFreeEndpointRecords must drop core.read() before yielding"
            );
            (ep.position, ep.overlay.bits(), ep.kind)
        })
        .collect();
    let reverse: Vec<_> = index
        .endpoint_records_chunked_strictly_within(
            bounds,
            OverlayPropertyFilter::unfiltered(),
            EndpointScanDirection::Reverse,
        )
        .map(|ep| {
            assert!(
                index.core.try_write().is_some(),
                "GuardFreeEndpointRecords must drop core.read() before yielding in reverse"
            );
            (ep.position, ep.overlay.bits(), ep.kind)
        })
        .collect();

    assert_eq!(forward.len(), 160);
    assert_eq!(reverse, forward.into_iter().rev().collect::<Vec<_>>());
}

#[test]
fn live_overlay_index_lock_free_is_empty_and_property_cache_detect_staleness() {
    crate::test_utils::init_test_tracing();
    let mut index = OverlayIndex::new();
    let empty_handle = index.live_handle();
    let stale_empty = Cell::new(false);
    assert!(empty_handle.is_empty(&stale_empty));
    assert!(!stale_empty.get());

    let face_sym = Value::symbol("face");
    let display_sym = Value::symbol("display");
    let ov = Value::make_overlay(OverlayDataInit {
        serial: neovm_value::heap_types::OverlaySerialSource::Mint,
        plist: Value::list(vec![face_sym, Value::symbol("bold")]),
        buffer: Some(BufferId(1)),
        start: 0,
        end: 10,
        front_advance: false,
        rear_advance: false,
    });
    assert!(index.attach(ov, range(0, 10)));

    // Previous empty handle must observe staleness lock-free via generation mirror.
    assert!(empty_handle.is_empty(&stale_empty));
    assert!(stale_empty.get());

    let non_empty = index.live_handle();
    let stale = Cell::new(false);
    assert!(!non_empty.is_empty(&stale));
    assert!(non_empty.may_contain_property(face_sym, &stale));
    assert!(!non_empty.may_contain_property(display_sym, &stale));
    assert!(!stale.get());

    // Detaching invalidates `non_empty` and latches `stale`.
    assert!(index.detach(ov).is_some());
    assert!(non_empty.is_empty(&stale));
    assert!(stale.get());
    assert!(!non_empty.may_contain_property(face_sym, &stale));

    let after_detach = index.live_handle();
    let stale_after = Cell::new(false);
    assert!(after_detach.is_empty(&stale_after));
    assert!(!after_detach.may_contain_property(face_sym, &stale_after));
    assert!(!stale_after.get());
}

#[cfg(test)]
mod deletion_single_restore;

#[cfg(test)]
mod property_mask_republish;
