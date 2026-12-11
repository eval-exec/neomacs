use super::*;

#[test]
fn bounded_lru_cache_edge_cases_and_eviction_order() {
    // cap == 0: no-op inserts, always misses, never panics.
    let mut zero = BoundedLruCache::<u32, u32>::new(0);
    zero.insert(1, 10);
    assert_eq!(zero.get(&1), None);
    assert_eq!(zero.len(), 0, "cap 0 never stores an entry");

    // cap == 1: single slot, evicts immediately on distinct key, supports in-place overwrite & clear.
    let mut one = BoundedLruCache::<u32, u32>::new(1);
    one.insert(1, 10);
    assert_eq!(one.get(&1), Some(&10));
    one.insert(1, 11);
    assert_eq!(one.get(&1), Some(&11));
    assert_eq!(one.len(), 1, "overwriting a key does not add an entry");
    one.insert(2, 20);
    assert_eq!(one.get(&1), None);
    assert_eq!(one.get(&2), Some(&20));
    assert_eq!(one.len(), 1, "eviction keeps the cache at capacity");
    one.clear();
    assert_eq!(one.get(&2), None);
    assert_eq!(one.len(), 0);
    one.insert(3, 30);
    assert_eq!(one.get(&3), Some(&30));

    // Exact boundary cap == 3: 3 inserts = 0 evictions; 4th evicts LRU (not MRU or untouched middle).
    let mut three = BoundedLruCache::<u32, u32>::new(3);
    three.insert(0, 100);
    three.insert(1, 101);
    three.insert(2, 102);
    assert_eq!(three.len(), 3);
    // Order MRU->LRU: [2, 1, 0]. Touch 0 -> [0, 2, 1].
    assert_eq!(three.get(&0), Some(&100));
    // Insert 3 -> evicts 1 (LRU), retains 0 (touched) AND 2 (untouched survivor).
    three.insert(3, 103);
    assert_eq!(three.len(), 3, "the cap+1 insert evicts exactly one entry");
    assert_eq!(three.get(&1), None, "LRU key 1 must be evicted on cap+1");
    assert_eq!(three.get(&0), Some(&100), "touched key 0 must survive");
    assert_eq!(
        three.get(&2),
        Some(&102),
        "untouched survivor key 2 must survive (rules out clear-all)"
    );
    assert_eq!(three.get(&3), Some(&103));
    // After the three gets above, MRU->LRU order is [3, 2, 0]. Overwriting
    // existing key 0 updates its value and promotes it to MRU -> [0, 3, 2],
    // making key 2 the LRU entry.
    three.insert(0, 200);
    assert_eq!(three.len(), 3);
    // Inserting key 4 evicts LRU key 2, retaining 4, 0, and 3.
    three.insert(4, 104);
    assert_eq!(
        three.get(&2),
        None,
        "LRU key 2 must be evicted after overwriting key 0 promoted 0 to MRU"
    );
    assert_eq!(three.get(&3), Some(&103), "key 3 must survive");
    assert_eq!(
        three.get(&0),
        Some(&200),
        "overwritten key 0 must survive with updated value"
    );
    assert_eq!(three.get(&4), Some(&104));
    assert_eq!(three.len(), 3);
    three.clear();
    assert_eq!(three.get(&0), None);
    assert_eq!(three.len(), 0);
    three.insert(9, 900);
    assert_eq!(three.get(&9), Some(&900));
}
