//! Proof 2 layout pins for the hash-table object.
//!
//! The authority word and the user-test depth live on `HashTableObj`, beside
//! the payload. The JIT reads `switch_epoch` through
//! [`super::switch_plan::SWITCH_EPOCH_OFFSET`], which is `offset_of` the real
//! field. The numbers below are pinned so a reorder fails here.

use super::*;

/// The authority word's reserved bits, as in `table_authority.rs`.
const WRITER: u64 = 1 << 63;

#[test]
fn p2ht_layout_pins_the_jit_read_offset() {
    use std::mem::{offset_of, size_of};

    // Measured after dropping obsolete rehash_size/rehash_threshold, boxing
    // cold custom-test/pending metadata into Option<Box<HashTableExtra>>,
    // compacting SwitchPlanCache to an 8-byte AtomicPtr, using 16-byte
    // sentinel HashTableSlot entries, and replacing free_slots: Vec<HashSlot>
    // with a 4-byte intrusive freelist head (Option<FreeSlotNode>):
    //   HashTableStorage = 88B  (down from 104B / 192B)
    //   LispHashTable    = 104B (down from 120B / 264B)
    //   HashTableObj     = 144B (down from 160B / 304B, 24B header + 104B
    //                      payload + 8B authority + 1B test_depth + 7B pad) —
    //                      drops into glibc's 160B chunk class (usable 152B).
    assert_eq!(size_of::<HashTableSlot>(), 16);
    assert_eq!(size_of::<HashTableObj>(), 144);
    assert!(
        size_of::<HashTableObj>() <= 152,
        "glibc 160-byte chunk usable payload is 152"
    );
    assert_eq!(size_of::<LispHashTable>(), 104);
    assert_eq!(size_of::<HashTableStorage>(), 88);

    let epoch_offset = offset_of!(HashTableObj, table.data.switch_epoch);
    assert_eq!(
        switch_plan::SWITCH_EPOCH_OFFSET,
        epoch_offset,
        "the JIT const must name the real field"
    );
    assert_eq!(offset_of!(HashTableObj, authority), 128);
    assert_eq!(offset_of!(HashTableObj, test_depth), 136);
}

#[test]
fn p2ht_payload_replace_keeps_writer_and_depth_and_a_new_object_starts_clear() {
    let mut object = HashTableObj::new(LispHashTable::new_with_options(HashTableTest::Eq, 0, None));
    object
        .authority
        .store(WRITER | 7, std::sync::atomic::Ordering::Relaxed);
    object
        .test_depth
        .store(2, std::sync::atomic::Ordering::Relaxed);
    object.table = LispHashTable::new(HashTableTest::Eql);
    assert_eq!(
        object.authority.load(std::sync::atomic::Ordering::Relaxed),
        WRITER | 7,
        "replacing the payload keeps the writer word"
    );
    assert_eq!(
        object.test_depth.load(std::sync::atomic::Ordering::Relaxed),
        2,
        "replacing the payload keeps the user-test depth"
    );
    assert_eq!(object.table.test, HashTableTest::Eql);

    // A cloned payload wrapped in a new object starts quiescent and at
    // depth zero. The copy does not inherit this object's in-flight state.
    let fresh = HashTableObj::new(object.table.clone());
    assert_eq!(
        fresh.authority.load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert_eq!(
        fresh.test_depth.load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}

#[test]
fn p2ht_fresh_constructions_are_quiescent() {
    // Every constructor the engine reaches a new table through starts the
    // object word and the depth at zero.
    let fresh = HashTableObj::new(LispHashTable::new_with_options(HashTableTest::Eq, 4, None));
    assert_eq!(
        fresh.authority.load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert_eq!(
        fresh.test_depth.load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}

/// B5r: `sealed_storage_bytes` must count the growth sources that
/// `known_storage_bytes`'s Vec-capacity accounting misses — specifically the
/// user-hash memo maps (`user_hashes` and `user_buckets`). Index entries are
/// 16-byte `Copy` POD (`{ hash: u64, slot: HashSlot }`), so ordinary tables
/// never materialize boxed key objects beyond `known_storage_bytes()`.
#[test]
fn p2ht_sealed_storage_bytes_counts_memo_maps_and_index_entries_are_pod() {
    assert_eq!(
        std::mem::size_of::<hash_index::IndexEntry>(),
        16,
        "IndexEntry must remain a 16-byte Copy POD without heap-allocated keys"
    );

    let mut storage = HashTableStorage::default();
    let base = storage.sealed_storage_bytes();
    assert_eq!(base, storage.known_storage_bytes());

    // Inserting into the index never adds hidden heap bytes outside
    // `known_storage_bytes` (only Vec/hashbrown backing capacity).
    let slot = storage.insert_absent(
        eq_value_hash(Value::fixnum(42)),
        Value::fixnum(42),
        Value::T,
    );
    assert_eq!(
        storage.sealed_storage_bytes(),
        storage.known_storage_bytes(),
        "ordinary index entries carry zero boxed heap bytes"
    );
    let with_index = storage.sealed_storage_bytes();

    // The user-hash memo maps are outside `known_storage_bytes` (a user-test
    // table's growth source), while the `HashTableExtra` box itself is counted
    // once in `known_storage_bytes` when allocated.
    storage.set_user_hash(slot, 7);
    let known_with_extra = storage.known_storage_bytes();
    assert_eq!(
        known_with_extra,
        with_index + std::mem::size_of::<HashTableExtra>(),
        "HashTableExtra box extent must be counted once in known_storage_bytes"
    );
    let with_memos = storage.sealed_storage_bytes();
    assert!(with_memos > known_with_extra);
}
