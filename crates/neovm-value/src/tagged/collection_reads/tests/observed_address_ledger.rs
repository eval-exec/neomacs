//! Issues #767 & #1167: live publication must neither shift the retained sorted
//! bulk nor incur O(n) periodic merge stalls as observed addresses grow.
//!
//! The ledger serves exact predecessor/successor queries for the native-store
//! gate. A two-level chunked leaf directory keeps every query O(log n) and
//! every insert bounded without O(n) full-ledger merges.

use super::{LEAF_CAPACITY, SortedAddressLedger};

const BASE: usize = 0x10_0000;
const STRIDE: usize = 16;

fn below(index: usize) -> usize {
    BASE - (index + 1) * STRIDE
}

fn len(ledger: &SortedAddressLedger) -> usize {
    ledger.leaves.iter().map(Vec::len).sum()
}

fn assert_invariants(ledger: &SortedAddressLedger) {
    assert_eq!(ledger.keys.len(), ledger.leaves.len());
    let mut prev_max: Option<usize> = None;
    for (key, leaf) in ledger.keys.iter().zip(ledger.leaves.iter()) {
        assert!(!leaf.is_empty(), "empty leaf must never stay in directory");
        assert!(
            leaf.len() < LEAF_CAPACITY,
            "full leaf must split immediately"
        );
        assert_eq!(*key, leaf[0], "directory key must equal leaf minimum");
        assert!(leaf.windows(2).all(|pair| pair[0] < pair[1]));
        if let Some(prev) = prev_max {
            assert!(prev < leaf[0], "leaves must be strictly ordered");
        }
        prev_max = leaf.last().copied();
    }
}

#[test]
fn inserting_below_the_retained_bulk_is_bounded() {
    const BULK: usize = 200_000;
    const INSERTED: usize = 20_000;

    let mut ledger = SortedAddressLedger::new();
    for index in 0..BULK {
        assert!(ledger.insert(BASE + index * STRIDE));
    }
    assert_invariants(&ledger);
    let retained = len(&ledger);
    assert_eq!(retained, BULK);
    assert!(
        ledger.leaves.len() > 1,
        "retained population must span multiple leaves"
    );

    // The old single-Vec insert moved (retained - index) slots on every one of
    // these insertions, i.e. INSERTED * retained with an index near the front.
    let old_cost = INSERTED * retained;
    let mut moved = 0;
    for index in 0..INSERTED {
        let (inserted, elements) = ledger.insert_inner::<true>(below(index));
        assert!(inserted);
        moved += elements;
    }
    assert!(
        moved < old_cost / 8,
        "issue #767: {INSERTED} insertions below {retained} retained addresses \
         moved {moved} slots; the old single-Vec insertion moved {old_cost}"
    );
    eprintln!(
        "issue #767 ledger: retained={retained} inserted={INSERTED} moved={moved} \
         old_tail_shift={old_cost} reduction={:.1}x",
        old_cost as f64 / moved as f64
    );

    assert_invariants(&ledger);
    assert_eq!(len(&ledger), BULK + INSERTED);
    for index in 0..BULK {
        assert!(ledger.contains(BASE + index * STRIDE));
    }
    for index in 0..INSERTED {
        assert!(ledger.contains(below(index)));
    }

    // Exact predecessor/successor queries must cross leaf boundaries. +1
    // points at the gap immediately above each observed address.
    assert_eq!(
        ledger.neighbors(BASE + 1),
        (Some(BASE), Some(BASE + STRIDE))
    );
    assert_eq!(ledger.neighbors(below(0) + 1), (Some(below(0)), Some(BASE)));
    assert_eq!(
        ledger.neighbors(below(INSERTED - 1) + 1),
        (Some(below(INSERTED - 1)), Some(below(INSERTED - 2)))
    );
    assert_eq!(
        ledger.neighbors(below(INSERTED - 1) - 1),
        (None, Some(below(INSERTED - 1)))
    );
    assert_eq!(
        ledger.neighbors(BASE + BULK * STRIDE),
        (Some(BASE + (BULK - 1) * STRIDE), None)
    );
}

/// Deterministic xorshift64 so the model test needs no extra dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}

fn model_neighbors(
    model: &std::collections::BTreeSet<usize>,
    address: usize,
) -> (Option<usize>, Option<usize>) {
    (
        model.range(..address).next_back().copied(),
        model.range(address..).next().copied(),
    )
}

/// The chunked leaf ledger must answer every query exactly as one ordered set
/// would across splits, leaf-boundary predecessor/successor queries, and
/// reclamation that filters and coalesces leaves in place.
#[test]
fn chunked_ledger_matches_an_ordered_set_model() {
    const SPAN: usize = 1 << 16;
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut ledger = SortedAddressLedger::new();
    let mut model = std::collections::BTreeSet::new();
    let mut cross_leaf_queries = 0usize;
    for round in 0..40 {
        for _ in 0..(LEAF_CAPACITY * 5) {
            let address = rng.below(SPAN) * STRIDE;
            assert_eq!(ledger.insert(address), model.insert(address));
        }
        assert_invariants(&ledger);
        assert_eq!(len(&ledger), model.len());
        assert!(ledger.iter().eq(model.iter().copied()));

        for _ in 0..512 {
            // Probe both observed addresses and the gaps beside them.
            let probe = rng.below(SPAN) * STRIDE + rng.below(2) * (STRIDE / 2);
            assert_eq!(ledger.contains(probe), model.contains(&probe));
            if model.contains(&probe) {
                continue;
            }
            let expected = model_neighbors(&model, probe);
            assert_eq!(
                ledger.neighbors(probe),
                expected,
                "round {round} probe {probe:#x}"
            );
            if let (Some(previous), Some(next)) = expected {
                let prev_leaf = ledger.keys.partition_point(|&min| min <= previous) - 1;
                let next_leaf = ledger.keys.partition_point(|&min| min <= next) - 1;
                if prev_leaf != next_leaf {
                    cross_leaf_queries += 1;
                }
            }
        }

        // Reclamation filters and coalesces leaves in place; the survivors
        // must still answer every query exactly.
        let modulus = 2 + round % 5;
        ledger.retain(|address| !(address / STRIDE).is_multiple_of(modulus));
        model.retain(|address| !(address / STRIDE).is_multiple_of(modulus));
        assert_invariants(&ledger);
        assert_eq!(len(&ledger), model.len());
    }
    assert!(
        cross_leaf_queries > 0,
        "the model test must exercise predecessor/successor pairs split across leaf boundaries"
    );
}

#[test]
fn sustained_growth_avoids_linear_merge_stalls_1167() {
    const INITIAL: usize = 200_000;
    const EXTRA: usize = 10_000;

    let mut ledger = SortedAddressLedger::new();
    for index in 0..INITIAL {
        assert!(ledger.insert(BASE + index * STRIDE));
    }

    let mut max_single_move = 0usize;
    let mut total_moved = 0usize;
    for index in 0..EXTRA {
        let (inserted, moved) = ledger.insert_inner::<true>(BASE + (INITIAL + index) * STRIDE);
        assert!(inserted);
        max_single_move = max_single_move.max(moved);
        total_moved += moved;
    }

    assert!(
        max_single_move < 4_096,
        "issue #1167: single insert moved {max_single_move} slots (O(N) merge stall); expected < 4096"
    );
    assert!(
        total_moved < EXTRA * 32,
        "issue #1167: {EXTRA} ascending inserts moved {total_moved} total slots"
    );
}

#[test]
fn ledger_handles_empty_single_and_full_drain_boundaries_1167() {
    let mut ledger = SortedAddressLedger::new();
    assert_invariants(&ledger);
    assert!(!ledger.contains(BASE));
    assert_eq!(ledger.neighbors(BASE), (None, None));
    assert_eq!(ledger.iter().count(), 0);

    // Single-element ledger boundaries.
    assert!(ledger.insert(BASE));
    assert!(!ledger.insert(BASE));
    assert_invariants(&ledger);
    assert!(ledger.contains(BASE));
    assert!(!ledger.contains(BASE - 1));
    assert!(!ledger.contains(BASE + 1));
    assert_eq!(ledger.neighbors(BASE - 1), (None, Some(BASE)));
    assert_eq!(ledger.neighbors(BASE + 1), (Some(BASE), None));

    // Full drain followed by reinsertion must reuse recycled leaves cleanly.
    for i in 1..(LEAF_CAPACITY * 3) {
        assert!(ledger.insert(BASE + i * STRIDE));
    }
    assert_invariants(&ledger);
    ledger.retain(|_| false);
    assert_invariants(&ledger);
    assert_eq!(len(&ledger), 0);
    assert_eq!(ledger.neighbors(BASE), (None, None));
    assert!(!ledger.contains(BASE));

    assert!(ledger.insert(BASE + STRIDE));
    assert!(ledger.insert(BASE));
    assert_invariants(&ledger);
    assert_eq!(
        ledger.neighbors(BASE + 1),
        (Some(BASE), Some(BASE + STRIDE))
    );
}
