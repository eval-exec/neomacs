use super::*;
use crate::tagged::gc::TestHeap;

fn storage(value: Value) -> usize {
    value
        .as_hash_table()
        .unwrap()
        .data
        .materialized_storage_bytes()
}

fn put_range(table: Value, start: i64, end: i64) {
    // SAFETY: this fixture is the sole serial owner, and neither the typed
    // operations nor this closure run Lisp, collect, or change Tier-H mode.
    unsafe {
        table.with_hash_table_write_inactive(|write| {
            for key in start..end {
                write
                    .put(Value::fixnum(key), Value::fixnum(key + 1), false)
                    .unwrap();
            }
        })
    }
    .unwrap();
}

#[test]
fn image_hash_pacing_typed_insert_bills_growth_hydration_and_unwind_once() {
    let mut heap = TestHeap::new();
    heap.reset_bytes_since_gc();
    let mut detached = LispHashTable::new(HashTableTest::Eq);
    for key in 0..128 {
        detached.insert_value_unchecked(Value::fixnum(key), Value::fixnum(key));
    }
    assert_eq!(
        heap.bytes_since_gc_exact(),
        0,
        "detached builder has no owner charge"
    );
    let table = heap.alloc_hash_table(detached);
    heap.note_image_object(table);
    let before = storage(table);
    heap.reset_bytes_since_gc();
    put_range(table, 128, 1024);
    let after = storage(table);
    assert!(after > before);
    assert_eq!(
        heap.bytes_since_gc_exact(),
        after - before,
        "typed insertion charges once"
    );

    heap.reset_bytes_since_gc();
    put_range(table, 0, 1024);
    assert_eq!(storage(table), after);
    assert_eq!(
        heap.bytes_since_gc_exact(),
        0,
        "overwriting does not charge backing"
    );

    let before_unwind = storage(table);
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: same sole serial owner; unwinding releases the capability
        // before this test observes the heap or table again.
        unsafe {
            table.with_hash_table_write_inactive(|write| {
                for key in 1024..4096 {
                    write.put(Value::fixnum(key), Value::NIL, false).unwrap();
                }
                panic!("after completed backing growth");
            })
        };
    }));
    assert!(unwound.is_err());
    assert!(storage(table) > before_unwind);
    assert_eq!(
        heap.bytes_since_gc_exact(),
        storage(table) - before_unwind,
        "completed allocations are billed before later unwind"
    );

    let mut pending = LispHashTable::new(HashTableTest::Eq);
    pending.set_pending_dump_entries(
        (0..256)
            .map(|key| {
                let key = Value::fixnum(key);
                (key, key)
            })
            .collect(),
    );
    let image = heap.alloc_hash_table(pending);
    heap.note_image_object(image);
    heap.reset_bytes_since_gc();
    put_range(image, 0, 1);
    let hydrated_bytes = storage(image);
    assert!(hydrated_bytes > 0);
    assert_eq!(
        heap.bytes_since_gc_exact(),
        hydrated_bytes,
        "cold hydration charges once"
    );
    heap.reset_bytes_since_gc();
    put_range(image, 0, 256);
    assert_eq!(
        heap.bytes_since_gc_exact(),
        0,
        "hydrated overwrites have no repeated charge"
    );

    // Unrestricted replacement remains the cold generic wrapper's contract.
    let replacement_before = storage(image);
    image
        .with_hash_table_mut(|table| {
            *table = LispHashTable::new_with_options(HashTableTest::Eq, 4096, None);
        })
        .unwrap();
    assert_eq!(
        heap.bytes_since_gc_exact(),
        storage(image) - replacement_before,
        "generic replacement retains its net backing charge"
    );
}

fn clustered_table() -> (LispHashTable, Vec<i64>) {
    // Hashbrown's 128-bucket table has 112 usable entries. A shared initial
    // bucket gives removal a real tombstone case even below that load limit.
    let mut table = LispHashTable::new_with_options(HashTableTest::Eq, 112, None);
    assert_eq!(table.data.index.capacity(), 112);
    let keys: Vec<_> = (0..100_000)
        .filter(|&key| {
            hash_index::value_hash_for_test(Value::fixnum(key), HashTableTest::Eq).raw_u64() & 127
                == 0
        })
        .take(64)
        .collect();
    assert_eq!(keys.len(), 64, "enough keys share the initial hash bucket");
    for &key in &keys {
        table.insert_value_unchecked(Value::fixnum(key), Value::fixnum(key + 1));
    }
    (table, keys)
}

fn remove_key(table: Value, key: i64) {
    // SAFETY: this sole serial owner remains installed and live; neither the
    // typed operation nor this closure invokes Lisp, GC, or a Tier-H switch.
    unsafe {
        table.with_hash_table_write_inactive(|write| write.remove(Value::fixnum(key), false))
    }
    .unwrap()
    .unwrap();
}

fn removal_shape(table: Value) -> (usize, usize, usize) {
    let table = table.as_hash_table().unwrap();
    (
        table.data.materialized_storage_bytes(),
        table.data.free_slot_count(),
        table.data.index.capacity(),
    )
}

#[test]
fn image_hash_pacing_typed_equal_remove_signals_without_mutation_or_backing_charge() {
    let mut heap = TestHeap::new();
    let deep_key = || {
        let mut key = Value::fixnum(7);
        for _ in 0..210 {
            key = Value::cons(key, Value::NIL);
        }
        key
    };
    let stored = deep_key();
    let probe = deep_key();
    let error_symbol = crate::intern::intern("error");
    assert_ne!(stored.bits(), probe.bits());
    assert_eq!(equal_value_hash(stored), equal_value_hash(probe));

    let mut detached = LispHashTable::new(HashTableTest::Equal);
    detached.insert_value_unchecked(stored, Value::fixnum(42));
    let table = heap.alloc_hash_table(detached);
    let before = removal_shape(table);

    // GNU internal_equal_1 signals beyond depth 200, before hash_remove
    // changes an entry. Constructing that signal allocates its message;
    // compare its standalone charge with the typed removal's whole charge.
    heap.reset_bytes_since_gc();
    let expected_error = try_equal_value_swp(&probe, &stored, 0, false).unwrap_err();
    let signal_bytes = heap.bytes_since_gc_exact();
    assert!(signal_bytes > 0, "the signal message is a real allocation");
    let expected_signal = expected_error.as_signal().unwrap();
    assert_eq!(expected_signal.symbol, error_symbol);
    let expected_message = expected_signal.data[0].as_lisp_string().unwrap();
    assert_eq!(expected_message.as_bytes(), b"Stack overflow in equal");

    heap.reset_bytes_since_gc();
    // SAFETY: this sole serial owner stays installed with Tier-H inactive;
    // comparison signals without invoking Lisp, collecting or retiring it.
    let error = unsafe { table.with_hash_table_write_inactive(|write| write.remove(probe, false)) }
        .unwrap()
        .unwrap_err();
    let actual_signal = error.as_signal().unwrap();
    assert_eq!(actual_signal.symbol, expected_signal.symbol);
    assert_eq!(actual_signal.data.len(), expected_signal.data.len());
    assert_eq!(
        actual_signal.data[0].as_lisp_string().unwrap().as_bytes(),
        expected_message.as_bytes()
    );
    assert_eq!(
        heap.bytes_since_gc_exact(),
        signal_bytes,
        "a failed comparison charges its signal but no hash backing growth"
    );
    assert_eq!(removal_shape(table), before);
    let table = table.as_hash_table().unwrap();
    assert_eq!(table.data.len(), 1);
    assert_eq!(
        table.data.lookup(stored, HashTableTest::Equal, false),
        Some(&Value::fixnum(42))
    );
}

#[test]
fn image_hash_pacing_typed_remove_preserves_net_growth_hydration_and_unwind() {
    let mut heap = TestHeap::new();
    heap.reset_bytes_since_gc();
    let (detached, keys) = clustered_table();
    let mut detached_copy = detached.clone();
    assert!(
        detached_copy
            .data
            .try_remove_by_value(Value::fixnum(keys[0]), HashTableTest::Eq, false,)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        heap.bytes_since_gc_exact(),
        0,
        "detached removal has no owner charge"
    );

    let table = heap.alloc_hash_table(detached);
    heap.note_image_object(table);
    assert_eq!(
        removal_shape(table).1,
        0,
        "fresh table starts with empty intrusive freelist"
    );
    heap.reset_bytes_since_gc();
    for (index, &key) in keys.iter().enumerate() {
        let (before, free_len, _) = removal_shape(table);
        let before_charge = heap.bytes_since_gc_exact();
        remove_key(table, key);
        let (after, after_free_len, _) = removal_shape(table);
        let charge = heap.bytes_since_gc_exact() - before_charge;
        assert_eq!(
            after_free_len,
            free_len + 1,
            "intrusive freelist tracks removed slot {index}"
        );
        assert_eq!(
            charge, 0,
            "intrusive-freelist removal never allocates or charges backing growth (remove {index})"
        );
        assert!(
            after <= before,
            "removal never increases materialized backing bytes (remove {index})"
        );
    }
    assert_eq!(
        heap.bytes_since_gc_exact(),
        0,
        "all removals complete with zero heap allocation"
    );
    remove_key(table, -1);
    assert_eq!(
        heap.bytes_since_gc_exact(),
        0,
        "missing removal is uncharged"
    );

    // Re-inserting up to `keys.len()` reuses every intrusive freelist slot
    // in LIFO order with zero slots Vec growth.
    let slots_cap_before = table.as_hash_table().unwrap().data.slots.capacity();
    for (i, &key) in keys.iter().enumerate() {
        unsafe {
            table.with_hash_table_write_inactive(|write| {
                write
                    .put(Value::fixnum(key), Value::fixnum(i as i64), false)
                    .unwrap();
            })
        }
        .unwrap();
    }
    assert_eq!(table.as_hash_table().unwrap().data.free_slot_count(), 0);
    assert_eq!(
        table.as_hash_table().unwrap().data.slots.capacity(),
        slots_cap_before,
        "re-inserting reused intrusive freelist slots without growing slots Vec"
    );

    let (detached, keys) = clustered_table();
    let unwind_table = heap.alloc_hash_table(detached);
    heap.reset_bytes_since_gc();
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: this owner stays installed while the sole typed mutation
        // unwinds, and its loans end before the test reads the heap again.
        unsafe {
            unwind_table.with_hash_table_write_inactive(|write| {
                write.remove(Value::fixnum(keys[0]), false).unwrap();
                panic!("after completed zero-alloc removal");
            })
        };
    }));
    assert!(unwound.is_err());
    assert_eq!(
        heap.bytes_since_gc_exact(),
        0,
        "zero-alloc removal charges nothing before or after unwind"
    );
    assert_eq!(
        unwind_table.as_hash_table().unwrap().data.free_slot_count(),
        1,
        "completed removal left the intrusive freelist consistent across unwind"
    );

    let mut pending = LispHashTable::new(HashTableTest::Eq);
    pending.set_pending_dump_entries(
        keys.iter()
            .map(|&key| (Value::fixnum(key), Value::NIL))
            .collect(),
    );
    let image = heap.alloc_hash_table(pending);
    heap.note_image_object(image);
    heap.reset_bytes_since_gc();
    remove_key(image, -1);
    let hydrated = storage(image);
    assert!(hydrated > 0);
    assert_eq!(
        heap.bytes_since_gc_exact(),
        hydrated,
        "image hydration is charged once"
    );
    heap.reset_bytes_since_gc();
    remove_key(image, -1);
    assert_eq!(
        heap.bytes_since_gc_exact(),
        0,
        "a second miss does not hydrate again"
    );
    remove_key(image, keys[0]);
    assert_eq!(
        heap.bytes_since_gc_exact(),
        0,
        "the first hydrated removal uses the intrusive freelist with zero allocation"
    );
    assert_eq!(image.as_hash_table().unwrap().data.free_slot_count(), 1);
}

#[test]
fn intrusive_freelist_survives_clone_retain_and_clear() {
    let mut table = LispHashTable::new(HashTableTest::Eq);
    for i in 0..16i64 {
        table.insert_value_unchecked(Value::fixnum(i), Value::fixnum(i * 10));
    }
    let initial_slots_len = table.data.slots.len();

    // Remove even keys via retain_entries -> 8 vacant slots linked intrusively.
    table
        .data
        .retain_entries(|k, _| k.as_fixnum().unwrap() % 2 != 0);
    assert_eq!(table.data.len(), 8);
    assert_eq!(table.data.free_slot_count(), 8);

    // Clone copies intrusive links cleanly and diverges independently.
    let mut cloned = table.clone();
    assert_eq!(cloned.data.len(), 8);
    assert_eq!(cloned.data.free_slot_count(), 8);

    for i in 100..108i64 {
        cloned.insert_value_unchecked(Value::fixnum(i), Value::fixnum(i));
    }
    assert_eq!(cloned.data.len(), 16);
    assert_eq!(cloned.data.free_slot_count(), 0);
    assert_eq!(
        cloned.data.slots.len(),
        initial_slots_len,
        "cloned table reused all 8 intrusively linked vacant slots"
    );
    assert_eq!(
        table.data.free_slot_count(),
        8,
        "original table freelist is untouched by mutations to clone"
    );

    // Retain with mutable value update frees more slots and links them cleanly.
    table.data.retain(|k, v| {
        let n = k.as_fixnum().unwrap();
        if n < 8 {
            *v = Value::fixnum(n * 100);
            true
        } else {
            false
        }
    });
    assert_eq!(table.data.len(), 4);
    assert_eq!(table.data.free_slot_count(), 12);
    assert_eq!(
        table
            .data
            .lookup(Value::fixnum(3), HashTableTest::Eq, false),
        Some(&Value::fixnum(300))
    );

    // Clear resets intrusive freelist cleanly.
    table.data.clear();
    assert_eq!(table.data.len(), 0);
    assert_eq!(table.data.free_slot_count(), 0);
}
