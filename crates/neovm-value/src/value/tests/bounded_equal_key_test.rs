//! `equal` hash tables index live `Value`s with bounded `sxhash` and never
//! materialize a structural `HashKey` tree per entry (Issue #590).
//!
//! A shared cons DAG has `2^n` unfolded tree nodes for `n` conses. Matching
//! GNU Emacs's `struct Lisp_Hash_Table`, insertion computes only the bounded
//! `equal_value_hash` (`SXHASH_MAX_DEPTH` / `SXHASH_MAX_LEN`) and stores a
//! 16-byte `Copy` `IndexEntry { hash, slot }` pointing to the live `Value` in
//! `slots`. Neither DAGs nor huge vectors materialize any per-entry structural
//! key copy.
use super::super::*;

/// A shared cons DAG: `2^n` unfolded nodes for `n` conses.
fn shared_dag(depth: usize) -> Value {
    let mut value = Value::fixnum(1);
    for _ in 0..depth {
        value = Value::cons(value, value);
    }
    value
}

#[test]
fn equal_table_indexes_shared_dag_without_materializing_structural_key() {
    // Depth 40 unfolds to 2^40 (~1 trillion) tree nodes; inserting it must be
    // O(1) and allocate zero structural key heap bytes.
    let dag = shared_dag(40);
    let table = Value::hash_table(HashTableTest::Equal);
    table.with_hash_table_mut(|table| {
        table
            .insert_value(dag, Value::fixnum(42))
            .expect("inserting a shared DAG into an equal table succeeds");
        assert_eq!(
            table.data.sealed_storage_bytes(),
            table.data.known_storage_bytes(),
            "equal table must not materialize boxed HashKey heap bytes"
        );
        assert_eq!(
            table.get_value(dag),
            Some(&Value::fixnum(42)),
            "identical shared DAG lookup hits in O(1) via pointer equality"
        );
    });
}

#[test]
fn equal_table_indexes_huge_vector_without_copying_elements() {
    let huge = Value::vector(vec![Value::fixnum(9); 100_000]);
    let copy = Value::vector(vec![Value::fixnum(9); 100_000]);
    let table = Value::hash_table(HashTableTest::Equal);
    table.with_hash_table_mut(|table| {
        let before_bytes = table.data.sealed_storage_bytes();
        table
            .insert_value(huge, Value::fixnum(99))
            .expect("inserting a 100k-element vector succeeds");
        let after_bytes = table.data.sealed_storage_bytes();
        assert_eq!(
            after_bytes,
            table.data.known_storage_bytes(),
            "equal table stores only the 16-byte IndexEntry and 16-byte slot"
        );
        assert!(
            after_bytes - before_bytes < 4096,
            "inserting one 100k-element vector must not scale with vector length (delta={})",
            after_bytes - before_bytes
        );
        assert_eq!(table.get_value(huge), Some(&Value::fixnum(99)));
        assert_eq!(table.get_value(copy), Some(&Value::fixnum(99)));
        assert_eq!(
            table
                .data
                .remove_by_value(copy, HashTableTest::Equal, false),
            Some(Value::fixnum(99))
        );
        assert_eq!(table.get_value(huge), None);
    });
}

#[test]
fn equal_shared_dags_find_and_update_their_entry() {
    // Depth 24 already unfolds to 2^24 nodes. `equal` itself costs GNU and
    // Neomacs alike binomial work in depth here, so a deeper DAG would only
    // make the non-identical comparison slow, not more discriminating.
    let dag = shared_dag(24);
    let table = Value::hash_table(HashTableTest::Equal);
    table.with_hash_table_mut(|table| {
        let probe = table
            .data
            .try_probe_for_insert(dag, HashTableTest::Equal, false)
            .expect("an equal table has no user hash function to signal");
        let HashProbe::Absent(hash) = probe else {
            panic!("the table is empty");
        };
        table.data.insert_absent(hash, dag, Value::fixnum(7));

        assert_eq!(
            table.data.lookup(dag, HashTableTest::Equal, false),
            Some(&Value::fixnum(7)),
            "identical DAG hits immediately"
        );
        // An equal but non-identical DAG is the same table key in GNU.
        let equal_dag = shared_dag(24);
        assert_eq!(
            table.data.lookup(equal_dag, HashTableTest::Equal, false),
            Some(&Value::fixnum(7))
        );
        // Overwriting via an equal copy updates the existing slot in place.
        assert_eq!(
            table.insert_value(equal_dag, Value::fixnum(8)).unwrap(),
            Some(Value::fixnum(7))
        );
        assert_eq!(table.data.len(), 1);
        assert_eq!(table.get_value(dag), Some(&Value::fixnum(8)));
    });
}
