use super::*;
use crate::tagged::collection_reads::allocation_tests::measured;

#[test]
fn diagnostics_hash_live_shared_dag_without_materializing_it() {
    let mut key = Value::fixnum(1);
    for _ in 0..17 {
        key = Value::cons(key, key);
    }

    let mut table = LispHashTable::new_with_options(HashTableTest::Equal, 1, None, 1.5, 0.8125);
    let HashProbe::Absent(hash) = table
        .data
        .try_probe_for_insert(key, HashTableTest::Equal, false)
        .expect("a shared acyclic key is valid")
    else {
        panic!("new table is empty");
    };
    table
        .data
        .insert_absent(hash, HashTableTest::Equal, false, key, Value::T);

    let (buckets, (_, bytes)) =
        measured(|| internal_hash_table_nonempty_buckets(&table, |_| String::new()));
    assert_eq!(buckets.len(), 1);
    assert_eq!(
        buckets[0][0].1 as u32,
        reduce_emacs_uint_to_hash_hash(sxhash_emacs_uint_for(
            &key,
            HashTableTest::Equal,
            SymbolMode::Bare,
        ))
    );
    assert!(bytes < 256 * 1024, "diagnostic allocated {bytes} bytes");
}
