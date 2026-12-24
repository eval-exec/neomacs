//! Restored/bulk-dirty content accounting must survive deletion before read.
use super::*;

fn accounting_overlay(start: usize, end: usize, plist: Value) -> Value {
    Value::make_overlay(neovm_value::heap_types::OverlayDataInit {
        serial: neovm_value::heap_types::OverlaySerialSource::Mint,
        plist,
        buffer: Some(BufferId(1)),
        start,
        end,
        front_advance: false,
        rear_advance: false,
    })
}

fn check_restored_category_deletion(remap: bool) {
    crate::test_utils::init_test_tracing();
    let face = Value::symbol("face");
    let bold = Value::symbol("bold");
    let category = accounting_overlay(
        10,
        20,
        Value::list(vec![Value::symbol("category"), Value::NIL]),
    );
    let survivor = accounting_overlay(30, 40, Value::list(vec![face, bold]));
    let mut restored = OverlayList::from_dump(vec![category, survivor]);
    let shift = if remap { 100 } else { 0 };
    if remap {
        restored.remap_overlay_positions(&[
            OverlayPositionRemap {
                overlay: category,
                old_range: EmacsByteRange::from_usize(10, 20),
                range: EmacsByteRange::from_usize(110, 120),
                old_begin: CharPos0::new(10),
                new_begin: CharPos0::new(110),
            },
            OverlayPositionRemap {
                overlay: survivor,
                old_range: EmacsByteRange::from_usize(30, 40),
                range: EmacsByteRange::from_usize(130, 140),
                old_begin: CharPos0::new(30),
                new_begin: CharPos0::new(130),
            },
        ]);
    }
    // No digest access may initialize accounting before this deletion.
    // Debug builds used to panic here; release builds retained a stale sum.
    assert!(restored.delete_overlay(category));

    let mut fresh = OverlayList::new();
    fresh.insert_overlay(accounting_overlay(
        30 + shift,
        40 + shift,
        Value::list(vec![face, bold]),
    ));
    let expected = fresh.content_digest();
    assert!(
        expected.is_some(),
        "the survivor has no category indirection"
    );
    assert_ne!(
        expected,
        Some(0),
        "the control must detect a stale zero sum"
    );
    assert_eq!(restored.content_digest(), expected, "remapped={remap}");
    restored.assert_index_invariants_for_test();
}

#[test]
fn restored_category_deleted_before_digest_matches_fresh_incremental_owner() {
    check_restored_category_deletion(false);
}

#[test]
fn remapped_restored_category_deleted_before_digest_matches_fresh_incremental_owner() {
    check_restored_category_deletion(true);
}

#[test]
fn restored_dirty_property_writes_rebuild_the_exact_content_digest() {
    crate::test_utils::init_test_tracing();
    let face = Value::symbol("face");
    let bold = Value::symbol("bold");
    for (property, value) in [
        (face, bold),
        (face, Value::symbol("error")),
        (Value::symbol("before-string"), Value::string("prefix")),
        (Value::symbol("category"), Value::NIL),
    ] {
        let overlay = accounting_overlay(10, 20, Value::list(vec![face, bold]));
        let mut restored = OverlayList::from_dump(vec![overlay]);
        assert!(restored.content_dirty.get());
        restored.overlay_put(overlay, property, value).unwrap();
        assert!(restored.content_dirty.get());
        restored.assert_index_invariants_for_test();
        let expected = restored.content_digest_from_scratch_for_test();
        assert_eq!(restored.content_digest(), expected);
        assert!(!restored.content_dirty.get());
    }
}

fn accounting_list(count: usize) -> (OverlayList, Vec<Value>) {
    let mut list = OverlayList::new();
    let overlays = (0..count)
        .map(|index| {
            let overlay = accounting_overlay(index * 10, index * 10 + 5, Value::NIL);
            list.insert_overlay(overlay);
            overlay
        })
        .collect();
    (list, overlays)
}

/// Mix rendered and unrendered writes with moves and text edits, so writes
/// land both on a live running sum and on a dirty one. The running digest must
/// equal a full walk after every step. No step writes `category`: it makes the
/// digest `None`, and two `None`s would agree whatever the sum held.
#[test]
fn digest_matches_a_full_walk_across_rendered_and_unrendered_writes() {
    crate::test_utils::init_test_tracing();
    let (mut list, overlays) = accounting_list(8);
    let writes = [
        ("face", Value::symbol("bold")),
        ("evaporate", Value::T),
        ("help-echo", Value::string("unrendered")),
        ("neomacs-cursor-effect", Value::T),
        ("lsp-diagnostic", Value::fixnum(1)),
        ("face", Value::symbol("italic")),
        ("keymap", Value::NIL),
        ("before-string", Value::string("prefix")),
        ("priority", Value::fixnum(5)),
    ];
    for (step, (property, value)) in writes.iter().cycle().take(60).enumerate() {
        let overlay = overlays[step % overlays.len()];
        if step % 7 == 3 {
            list.adjust_for_insert_at_emacs_byte_pos(emacs_byte_pos(1), emacs_byte_len(1), false);
        }
        // Writes and moves made here see a dirty sum on the edit steps.
        list.overlay_put(overlay, Value::symbol(*property), *value)
            .unwrap();
        list.move_overlay_to_emacs_byte_range(overlay, emacs_byte_range(step, step + 9));
        let expected = list.content_digest_from_scratch_for_test();
        assert!(
            expected.is_some(),
            "step {step}: the set must stay hashable"
        );
        assert_eq!(
            list.content_digest(),
            expected,
            "step {step}: {property} write drifted from a full walk"
        );
    }
}

/// A `category` overlay makes the digest `None`, but the running sum behind it
/// is still maintained. Changes made meanwhile must show once the carrier is
/// gone and the set is hashable again, without a rebuild to hide any drift.
#[test]
fn digest_stays_exact_through_an_unhashable_category_interval() {
    crate::test_utils::init_test_tracing();
    let face = Value::symbol("face");
    let category = Value::symbol("category");
    let (mut list, overlays) = accounting_list(4);
    let before = list.content_digest();
    assert!(before.is_some());

    list.overlay_put(overlays[0], category, Value::symbol("some-category"))
        .unwrap();
    assert!(list.content_digest().is_none());

    list.overlay_put(overlays[1], face, Value::symbol("bold"))
        .unwrap();
    list.overlay_put(
        overlays[2],
        Value::symbol("lsp-diagnostic"),
        Value::fixnum(1),
    )
    .unwrap();
    list.move_overlay_to_emacs_byte_range(overlays[3], emacs_byte_range(50, 60));
    list.overlay_put(overlays[0], face, Value::symbol("italic"))
        .unwrap();
    list.overlay_put(overlays[0], category, Value::NIL).unwrap();
    assert!(
        list.content_digest().is_none(),
        "a nil category still occupies the plist"
    );

    assert!(list.detach_overlay(overlays[0]));
    assert!(!list.content_dirty.get(), "a rebuild would hide any drift");
    let expected = list.content_digest_from_scratch_for_test();
    assert!(expected.is_some());
    assert_ne!(expected, before);
    assert_eq!(list.content_digest(), expected);
}

/// Hashing an overlay follows its whole rendered plist, so a write only pays
/// for it when the running digest can change.
#[test]
fn writes_hash_only_when_the_running_digest_can_change() {
    crate::test_utils::init_test_tracing();
    let overlay = accounting_overlay(10, 20, Value::NIL);
    let mut list = OverlayList::new();
    list.insert_overlay(overlay);
    let _ = list.content_digest();
    let _ = take_overlay_content_component_hash_count();

    list.overlay_put(overlay, Value::symbol("lsp-diagnostic"), Value::fixnum(1))
        .unwrap();
    assert_eq!(
        take_overlay_content_component_hash_count(),
        0,
        "redisplay never reads this property"
    );

    list.overlay_put(overlay, Value::symbol("face"), Value::symbol("bold"))
        .unwrap();
    assert_eq!(
        take_overlay_content_component_hash_count(),
        2,
        "the old component comes out and the new one goes in"
    );

    list.adjust_for_insert_at_emacs_byte_pos(emacs_byte_pos(1), emacs_byte_len(1), false);
    list.overlay_put(overlay, Value::symbol("face"), Value::symbol("italic"))
        .unwrap();
    list.move_overlay_to_emacs_byte_range(overlay, emacs_byte_range(1, 5));
    assert!(list.detach_overlay(overlay));
    assert_eq!(
        take_overlay_content_component_hash_count(),
        0,
        "the next digest rebuilds a dirty sum from scratch"
    );
}
