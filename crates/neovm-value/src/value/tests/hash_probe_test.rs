//! The in-place hash-table probe must find exactly what the materialized
//! [`HashKey`] finds: same hash stream, same equivalence relation.
use super::super::*;
use crate::intern::intern;

fn list(items: &[Value]) -> Value {
    items
        .iter()
        .rev()
        .fold(Value::NIL, |tail, item| Value::cons(*item, tail))
}

/// Values covering every arm of `to_eq_key` / `to_eql_key` /
/// `to_equal_key_depth_swp` the probe admits, plus ones it must decline.
fn corpus() -> Vec<Value> {
    let sym = Value::from_sym_id(intern("hash-probe-sym"));
    let other_sym = Value::from_sym_id(intern("hash-probe-other"));
    let mut deep = Value::fixnum(0);
    for _ in 0..250 {
        deep = Value::cons(deep, Value::NIL);
    }
    vec![
        Value::NIL,
        Value::T,
        Value::fixnum(0),
        Value::fixnum(-1),
        Value::fixnum(1 << 40),
        sym,
        other_sym,
        Value::keyword("hash-probe-key"),
        Value::string(""),
        Value::string("abc"),
        Value::string("abc"),
        Value::string("ünïcødé"),
        Value::make_float(1.5),
        Value::make_float(1.5),
        Value::make_float(-0.0),
        Value::make_float(0.0),
        Value::make_float(f64::NAN),
        Value::cons(Value::fixnum(1), Value::fixnum(2)),
        Value::cons(Value::fixnum(1), Value::fixnum(2)),
        list(&[Value::fixnum(1), Value::fixnum(2)]),
        list(&[Value::fixnum(1), Value::fixnum(2), Value::fixnum(3)]),
        list(&[sym, Value::string("s"), Value::make_float(2.5)]),
        list(&[sym, Value::string("s"), Value::make_float(2.5)]),
        Value::cons(list(&[Value::fixnum(1)]), list(&[Value::fixnum(2)])),
        Value::cons(Value::string("a"), Value::string("b")),
        Value::vector(vec![Value::fixnum(1), Value::fixnum(2)]),
        Value::vector(vec![Value::fixnum(1), Value::fixnum(2)]),
        Value::cons(Value::vector(vec![Value::fixnum(1)]), Value::NIL),
        deep,
    ]
}

const TESTS: [HashTableTest; 3] = [HashTableTest::Eq, HashTableTest::Eql, HashTableTest::Equal];

#[test]
fn probe_hash_and_equivalence_match_the_value_relation() {
    let values = corpus();
    for test in [HashTableTest::Eq, HashTableTest::Eql] {
        for (i, &left) in values.iter().enumerate() {
            let left_hash = value_hash_for_test(left, test);
            for (j, &right) in values.iter().enumerate() {
                let expected = match test {
                    HashTableTest::Eq => eq_value(&left, &right),
                    HashTableTest::Eql => eql_value(&left, &right),
                    HashTableTest::Equal => unreachable!(),
                };
                assert_eq!(
                    hash_index::identity_value_matches(left, right, test, false),
                    expected,
                    "equivalence differs for {left:?} (#{i}) vs {right:?} (#{j}) under {test:?}",
                );
                if expected {
                    assert_eq!(
                        left_hash,
                        value_hash_for_test(right, test),
                        "matching values hash apart under {test:?}: {left:?} vs {right:?}"
                    );
                }
            }
        }
    }
}

/// Two `equal` objects always hash alike under [`equal_value_hash`], so an
/// `equal` table lookup always finds every `equal` key.
#[test]
fn equal_hash_files_equal_objects_alike() {
    let values = corpus();
    for value in &values {
        let h = equal_value_hash(*value);
        assert_eq!(value_hash_for_test(*value, HashTableTest::Equal), h);
        for other in &values {
            if equal_value(value, other, 0) {
                assert_eq!(
                    h,
                    equal_value_hash(*other),
                    "{value:?} and {other:?} are equal but hash apart"
                );
            }
        }
    }
}

/// GNU `sxhash_obj` looks at `SXHASH_MAX_LEN` (7) elements per level and
/// `SXHASH_MAX_DEPTH` (3) levels: whatever lies beyond cannot move the hash,
/// which is what keeps a lookup's hash bounded however large the key.
#[test]
fn equal_hash_looks_no_further_than_gnu_sxhash() {
    let big = |at: usize| {
        let mut items = vec![Value::fixnum(0); 100_000];
        items[at] = Value::fixnum(1);
        Value::vector(items)
    };
    assert_eq!(equal_value_hash(big(50_000)), equal_value_hash(big(99_999)));
    assert_ne!(equal_value_hash(big(3)), equal_value_hash(big(4)));

    let long = |at: usize| {
        let mut items = vec![Value::fixnum(0); 10_000];
        items[at] = Value::fixnum(1);
        list(&items)
    };
    // The first 7 elements at level 0, the next 7 as the tail at level 1,
    // the next 7 at level 2; the tail left at level 3 is not looked into.
    assert_ne!(equal_value_hash(long(20)), equal_value_hash(long(9_000)));
    assert_eq!(equal_value_hash(long(21)), equal_value_hash(long(9_000)));

    let mut nested = Value::fixnum(1);
    let mut other = Value::fixnum(2);
    for _ in 0..5 {
        nested = list(&[nested]);
        other = list(&[other]);
    }
    assert_eq!(equal_value_hash(nested), equal_value_hash(other));

    // A circular list hashes (and terminates) like GNU's bounded walk.
    let cycle = list(&[Value::fixnum(1), Value::fixnum(2)]);
    cycle.cons_cdr().set_cdr(cycle);
    let _ = equal_value_hash(cycle);
}

/// A lookup follows a list's cdr in a loop, not a call per element: an
/// `equal` copy of a 4,000-element list is found on a thread whose stack
/// would not hold a frame per cons.
#[test]
fn a_long_list_lookup_does_not_recurse_per_cdr() {
    let items = vec![Value::fixnum(7); 4_000];
    let stored = list(&items);
    let copy = list(&items);
    let test = HashTableTest::Equal;
    let mut storage = HashTableStorage::default();
    storage
        .insert_by_value(stored, Value::T, test, false)
        .unwrap();
    // Raw values stay on their mutator. This mutator lends its table and key
    // to one helper thread only to get a small stack, and blocks in `join`
    // for the helper's whole life, so exactly one thread touches the heap.
    struct BlockedOwnerLend<T>(T);
    // SAFETY: the lending thread does nothing but wait in `join` while the
    // helper runs; spawn and join order every heap access between them.
    unsafe impl<T> Send for BlockedOwnerLend<T> {}
    impl<T> BlockedOwnerLend<T> {
        // A method call moves the whole wrapper into the closure; a field
        // pattern would capture only the non-Send fields.
        fn into_inner(self) -> T {
            self.0
        }
    }
    let lend = BlockedOwnerLend((&storage, copy));
    let found = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(32 * 1024)
            .spawn_scoped(scope, move || {
                let (storage, copy) = lend.into_inner();
                storage.lookup(copy, test, false).copied().map(Value::bits)
            })
            .expect("spawn a small-stack thread")
            .join()
            .expect("the lookup fits a 32 KiB stack")
    });
    assert_eq!(found, Some(Value::T.bits()));
}

#[test]
fn storage_lookups_by_value_agree_with_reference_map() {
    let values = corpus();
    for test in TESTS {
        let mut storage = HashTableStorage::default();
        let mut reference: Vec<(Value, Value)> = Vec::new();
        for (i, &value) in values.iter().enumerate() {
            let val = Value::fixnum(i as i64);
            storage.insert_by_value(value, val, test, false).unwrap();
            let pred = |a: &Value, b: &Value| match test {
                HashTableTest::Eq => eq_value(a, b),
                HashTableTest::Eql => eql_value(a, b),
                HashTableTest::Equal => equal_value(a, b, 0),
            };
            if let Some(entry) = reference.iter_mut().find(|(k, _)| pred(k, &value)) {
                entry.1 = val;
            } else {
                reference.push((value, val));
            }
        }
        for &value in &values {
            let expected = reference
                .iter()
                .find(|(k, _)| match test {
                    HashTableTest::Eq => eq_value(k, &value),
                    HashTableTest::Eql => eql_value(k, &value),
                    HashTableTest::Equal => equal_value(k, &value, 0),
                })
                .map(|(_, v)| *v);
            assert_eq!(
                storage.lookup(value, test, false).copied(),
                expected,
                "{value:?} under {test:?}"
            );
        }
        let fresh = list(&[Value::fixnum(1), Value::fixnum(2)]);
        let expect_hit = matches!(test, HashTableTest::Equal);
        assert_eq!(
            storage.get_by_value(fresh, test, false).is_some(),
            expect_hit
        );
        if expect_hit {
            *storage.get_mut_by_value(fresh, test, false).unwrap() = Value::T;
            assert_eq!(storage.lookup(fresh, test, false).copied(), Some(Value::T));
            assert_eq!(storage.remove_by_value(fresh, test, false), Some(Value::T));
            assert!(storage.lookup(fresh, test, false).is_none());
        }
    }
}

/// Small `eq`/`eql` tables answer fixnum and symbol lookups by scanning
/// slots for the key's bits (`small_identity_scan`). Across every table size
/// up to and past the scan limit, with removals leaving holes and mixed key
/// shapes, the answer must be the hashed lookup's.
#[test]
fn small_table_identity_scans_agree_with_hashed_lookups() {
    struct Rng(u64);
    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }
    let mut rng = Rng(0x243f_6a88_85a3_08d3);
    let syms: Vec<Value> = (0..24)
        .map(|i| Value::from_sym_id(intern(&format!("small-scan-sym-{i}"))))
        .collect();
    let pool = |rng: &mut Rng| -> Value {
        match rng.below(7) {
            0 | 1 => Value::fixnum(rng.below(40) as i64 - 5),
            2 | 3 => syms[rng.below(syms.len())],
            4 => Value::make_float(rng.below(4) as f64),
            5 => Value::string(format!("k{}", rng.below(4))),
            _ => [Value::NIL, Value::T, Value::keyword("small-scan-kw")][rng.below(3)],
        }
    };
    let mut checked = 0;
    for test in [HashTableTest::Eq, HashTableTest::Eql] {
        for size in 0..40 {
            let mut storage = HashTableStorage::default();
            let mut reference: Vec<(Value, Value)> = Vec::new();
            for i in 0..size {
                let key = pool(&mut rng);
                let val = Value::fixnum(i as i64);
                storage.insert_by_value(key, val, test, false).unwrap();
                let matches = |a: &Value, b: &Value| match test {
                    HashTableTest::Eq => eq_value(a, b),
                    HashTableTest::Eql => eql_value(a, b),
                    HashTableTest::Equal => unreachable!(),
                };
                if let Some(entry) = reference.iter_mut().find(|(k, _)| matches(k, &key)) {
                    entry.1 = val;
                } else {
                    reference.push((key, val));
                }
                if rng.below(5) == 0 {
                    let gone = pool(&mut rng);
                    storage.remove_by_value(gone, test, false);
                    reference.retain(|(k, _)| !matches(k, &gone));
                }
            }
            for _ in 0..60 {
                let probe = pool(&mut rng);
                let expected = reference
                    .iter()
                    .find(|(k, _)| match test {
                        HashTableTest::Eq => eq_value(k, &probe),
                        HashTableTest::Eql => eql_value(k, &probe),
                        HashTableTest::Equal => unreachable!(),
                    })
                    .map(|(_, v)| v.bits());
                assert_eq!(
                    storage
                        .lookup(probe, test, false)
                        .copied()
                        .map(|v| v.bits()),
                    expected,
                    "{probe:?} under {test:?} in a {size}-entry table"
                );
                checked += 1;
            }
        }
    }
    assert!(checked > 4000, "checked {checked}");
}

/// `retain_entries` (the weak-table sweep) leaves exactly what removing each
/// rejected entry by value in `iter` order left: the same survivors in the same
/// slots, and the freed slots reused in the same order, so `maphash` order
/// after later insertions is unchanged.
#[test]
fn retain_entries_matches_removal_by_key_in_iteration_order() {
    let values = corpus();
    for test in TESTS {
        let mut storage = HashTableStorage::default();
        for (i, &value) in values.iter().enumerate() {
            storage
                .insert_by_value(value, Value::fixnum(i as i64), test, false)
                .unwrap();
        }
        let keep = |_key: Value, value: Value| value.as_fixnum().is_some_and(|i| i % 3 != 1);
        let mut by_key = storage.clone();
        let dead: Vec<Value> = by_key
            .iter()
            .filter(|&(&key, &value)| !keep(key, value))
            .map(|(&key, _)| key)
            .collect();
        for key in dead {
            by_key.remove_by_value(key, test, false);
        }
        storage.retain_entries(keep);
        let fresh = |storage: &mut HashTableStorage| {
            for i in 0..values.len() {
                let key = Value::fixnum(1_000_000 + i as i64);
                storage.insert_by_value(key, key, test, false).unwrap();
            }
            storage
                .entries_in_slot_order()
                .map(|entry| (entry.key.bits(), entry.value.bits()))
                .collect::<Vec<_>>()
        };
        assert_eq!(fresh(&mut storage), fresh(&mut by_key), "{test:?}");
    }
}

/// `user_hash_incomplete` derives "some live key has no remembered hash" from
/// `index.len() != user_hashes.len()`, which is exact only while neither memo
/// map holds a slot that is no longer in the index.
///
/// A stale memo is not merely wasted space: it would cancel against a live
/// unhashed key, making the comparison read "complete" when it is not, and a
/// lookup would then answer the default for a key that IS present. So every
/// removal path has to drop the memo -- including `retain_entries`, the weak
/// table sweep, which frees slots itself instead of going through `remove`
/// and is the one that would otherwise be missed.
#[test]
fn every_removal_path_drops_the_user_hash_memo() {
    let test = HashTableTest::Eq;

    let mut storage = HashTableStorage::with_capacity(8);
    let mut slots = Vec::new();
    for i in 0..6 {
        let key = Value::fixnum(i);
        let slot = storage.insert_user_entry(key, key);
        storage.set_user_hash(slot, i % 2);
        slots.push(slot);
    }
    assert!(!storage.user_hash_incomplete(), "all six were remembered");

    // remove_user_slot
    storage.remove_user_slot(slots[0], Value::fixnum(0));
    // remove_by_value
    storage.remove_by_value(Value::fixnum(1), test, false);
    // retain_entries: the weak sweep. Drop 2 and 3, keep the rest.
    storage.retain_entries(|key, _| !matches!(key.as_fixnum(), Some(2 | 3)));

    let live: Vec<_> = (0..6)
        .filter(|&i| storage.contains_value(Value::fixnum(i), test, false))
        .collect();
    assert_eq!(live, vec![4, 5], "only 4 and 5 should survive");

    for slot in storage.remembered_user_hash_slots() {
        assert!(
            storage.slot_entry(slot).is_some(),
            "a removal path left a memo for a slot no longer in the table"
        );
    }
    assert!(
        !storage.user_hash_incomplete(),
        "the survivors are all remembered, so nothing is incomplete"
    );
    // The buckets must have been pruned too, not just `user_hashes`.
    for hash in [0, 1] {
        for &slot in storage.user_candidates(hash) {
            assert!(
                storage.slot_entry(slot).is_some(),
                "a bucket still names a removed slot"
            );
        }
    }

    storage.clear();
    assert!(storage.remembered_user_hash_slots().is_empty());
    assert!(storage.user_candidates(0).is_empty());
    assert!(storage.user_candidates(1).is_empty());
}

/// A Lisp hash function is free to answer differently for the same key on two
/// calls -- GNU never sees this because it hashes once, at insertion -- so
/// re-remembering a slot must move it between buckets rather than leave it in
/// both.
#[test]
fn re_remembering_a_key_moves_it_between_buckets() {
    let key = Value::fixnum(7);

    let mut storage = HashTableStorage::with_capacity(4);
    let slot = storage.insert_user_entry(key, key);
    storage.set_user_hash(slot, 100);
    assert_eq!(storage.user_candidates(100).len(), 1);

    storage.set_user_hash(slot, 200);
    assert!(
        storage.user_candidates(100).is_empty(),
        "the slot was left behind in its old bucket"
    );
    assert_eq!(storage.user_candidates(200).len(), 1);

    // Re-recording the SAME hash must not duplicate the slot in its bucket.
    storage.set_user_hash(slot, 200);
    assert_eq!(storage.user_candidates(200).len(), 1);
}

/// Hashing a string key must cost the same whatever the string's length.
///
/// GNU `hash_char_array' (src/fns.c) seeds with the LENGTH, strides through
/// at most eight machine words, and adds the last word.  It does not walk the
/// string.  We fed every byte to the hasher instead, so a table keyed by long
/// strings paid O(len) on every probe -- including every MISS, where the cost
/// buys nothing at all: 2,000 `gethash` misses against a 320,000-character key
/// took 39.7ms against GNU's flat 0.7ms.
///
/// Counting the bytes handed to the hasher is the assertion. Nothing about
/// the ANSWERS changes when the hash walks the whole string, so a correctness
/// test cannot see this; only the volume can.
#[test]
fn hashing_a_string_key_does_not_scale_with_its_length() {
    #[derive(Default)]
    struct CountingHasher {
        bytes: usize,
    }
    impl std::hash::Hasher for CountingHasher {
        fn finish(&self) -> u64 {
            0
        }
        fn write(&mut self, bytes: &[u8]) {
            self.bytes += bytes.len();
        }
    }

    fn hashed_bytes(len: usize) -> usize {
        let key = HashKey::Text("x".repeat(len).into_boxed_str());
        let mut hasher = CountingHasher::default();
        key.hash(&mut hasher);
        hasher.bytes
    }

    let small = hashed_bytes(64);
    for len in [1_000usize, 100_000, 1_000_000] {
        assert_eq!(
            hashed_bytes(len),
            small,
            "hashing a {len}-byte key fed a different volume than a 64-byte one"
        );
    }
}

#[test]
fn index_hash_mix_unmix_is_bijective_and_preserves_insertion_diagnostic_hash() {
    use super::super::hash_index::RawEmacsHash;

    for raw in [
        0_u64,
        1,
        2,
        113,
        u32::MAX as u64,
        1_u64 << 63,
        u64::MAX,
        0x1234_5678_9abc_def0,
    ] {
        let h = RawEmacsHash::new(raw);
        assert_eq!(h.mix().unmix(), h, "round-trip failed for {raw:#x}");
    }
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    for _ in 0..10_000 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let h = RawEmacsHash::new(state);
        assert_eq!(h.mix().unmix(), h);
    }

    // Mutating a string key in place after insertion into an `equal` table must
    // preserve the insertion-time GNU `HASH_HASH` (`113` for `"a"`), not
    // recompute `114` for `"b"`.
    let key = Value::string("a");
    let mut table = LispHashTable::new(HashTableTest::Equal);
    table.insert_value(key, Value::fixnum(1)).unwrap();
    key.with_string_bytes_mut(|bytes| bytes[0] = b'b').unwrap();
    let entries: Vec<(u32, Value)> = table
        .data
        .slotted_entries_with_hashes()
        .map(|(_, hash, entry)| (hash.unmix().to_diagnostic_u32(), entry.key))
        .collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].0, 113);
    assert_eq!(entries[0].1.as_lisp_string().unwrap().as_bytes(), b"b");
}

#[test]
fn user_defined_literal_and_remove_user_slot_never_panic() {
    let key_a = Value::string("a");
    let key_b = Value::string("b");
    let table_value = build_hash_table_literal_value(
        HashTableTest::Equal,
        Some(intern("my-user-test")),
        Some(UserHashTableTest {
            cmp_function: Value::symbol("equal"),
            hash_function: Value::symbol("sxhash-equal"),
        }),
        2,
        None,
        vec![(key_a, Value::fixnum(1)), (key_b, Value::fixnum(2))],
    );
    table_value
        .with_hash_table_mut(|table| {
            let slot_a = table
                .data
                .slotted_entries_in_slot_order()
                .find(|(_, e)| e.key.bits() == key_a.bits())
                .map(|(slot, _)| slot)
                .expect("key_a must be present");
            assert_eq!(
                table.data.remove_user_slot(slot_a, key_a),
                Some(Value::fixnum(1))
            );
            assert_eq!(table.data.len(), 1);
        })
        .expect("table must be a hash table");

    // Also exercise the fallback path where a slot was filed under a non-`eq`
    // hash: `remove_user_slot` must fall back to linear unlink without panicking.
    let mut storage = HashTableStorage::default();
    let key = Value::string("fallback-key");
    let slot = storage.insert_absent(equal_value_hash(key), key, Value::fixnum(99));
    assert_eq!(storage.remove_user_slot(slot, key), Some(Value::fixnum(99)));
    assert!(storage.is_empty());
}

#[test]
fn hydrate_pending_preserves_deep_colliding_equal_keys() {
    let make_deep = |leaf: i64| {
        let mut node = Value::fixnum(leaf);
        for _ in 0..210 {
            node = Value::vector(vec![Value::fixnum(0), node]);
        }
        node
    };
    let deep_a = make_deep(1);
    let deep_b = make_deep(2);
    assert_eq!(equal_value_hash(deep_a), equal_value_hash(deep_b));

    let mut table = LispHashTable::new(HashTableTest::Equal);
    table.set_pending_dump_entries(vec![
        (deep_a, Value::fixnum(10)),
        (deep_b, Value::fixnum(20)),
    ]);
    table.hydrate_pending();

    assert_eq!(
        table.data.len(),
        2,
        "neither colliding deep entry may be dropped"
    );
    let entries: Vec<(usize, Value)> = table
        .entries_in_slot_order()
        .map(|entry| (entry.key.bits(), entry.value))
        .collect();
    assert_eq!(
        entries,
        vec![
            (deep_a.bits(), Value::fixnum(10)),
            (deep_b.bits(), Value::fixnum(20)),
        ]
    );
    assert_eq!(table.get_value(deep_a), Some(&Value::fixnum(10)));
    assert!(
        table.try_get_value(deep_b).is_err(),
        "probing deep_b past deep_a in the same bucket signals equal overflow"
    );
}

#[test]
fn unbound_value_works_as_hash_table_key() {
    // GNU uses `INVALID_LISP_VALUE` (`HASH_UNUSED_ENTRY_KEY`) rather than
    // `Qunbound`, so `Value::UNBOUND` (exposed by `backtrace--locals`) must be
    // stored, updated, looked up, iterated, and removed like any other key.
    let mut table = LispHashTable::new(HashTableTest::Eq);
    assert_eq!(
        table
            .insert_value(Value::UNBOUND, Value::fixnum(1))
            .unwrap(),
        None
    );
    assert_eq!(table.data.len(), 1);
    assert_eq!(table.get_value(Value::UNBOUND), Some(&Value::fixnum(1)));
    assert_eq!(
        table.next_entry_from_slot(0),
        Some(MaphashSlotEntry {
            next_slot: 1,
            key: Value::UNBOUND,
            value: Value::fixnum(1),
        })
    );

    // Overwriting does not duplicate the entry.
    assert_eq!(
        table
            .insert_value(Value::UNBOUND, Value::fixnum(2))
            .unwrap(),
        Some(Value::fixnum(1))
    );
    assert_eq!(table.data.len(), 1);
    assert_eq!(table.get_value(Value::UNBOUND), Some(&Value::fixnum(2)));

    // Removal vacates the slot cleanly.
    assert_eq!(
        table
            .data
            .remove_by_value(Value::UNBOUND, HashTableTest::Eq, false),
        Some(Value::fixnum(2))
    );
    assert_eq!(table.data.len(), 0);
    assert_eq!(table.get_value(Value::UNBOUND), None);
    assert_eq!(table.next_entry_from_slot(0), None);
}
