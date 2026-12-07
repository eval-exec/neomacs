//! Loom concurrency proofs for the production `EraConsPoolCore` protocol.
//!
//! Includes `crates/neovm-value/src/tagged/gc/era_cons_pool/protocol.rs`
//! directly (no copy) so Loom verifies the exact shared atomic pacing CAS
//! loop, two-phase lock-outside-alloc handout, `frozen_for_stop` /
//! `stop_generation` ABA handshake, panic-safe budget refund, and
//! `drain_for_finish` zero-retention teardown compiled into production.

#[path = "../../../../neovm-value/src/tagged/gc/era_cons_pool/protocol.rs"]
mod protocol;

use loom::model::Builder;
use loom::sync::Arc;
use loom::sync::atomic::{AtomicUsize, Ordering};
use loom::thread;
use protocol::{EraConsPoolCore, HandoutOutcome};

const BLOCK_BYTES: usize = 100;

#[derive(Debug, PartialEq, Eq)]
struct FakeBlock {
    id: usize,
}

#[derive(Debug, PartialEq, Eq)]
struct FakeLease {
    owner: usize,
    blocks: Vec<usize>,
}

fn bound() -> usize {
    std::env::var("ERA_CONS_POOL_PREEMPTIONS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2)
}

fn model_builder() -> Builder {
    let mut builder = Builder::new();
    builder.preemption_bound = Some(bound());
    builder
}

/// Model 1: Parallel owner (`try_handout`) racing Main's lock-free allocation
/// slow path (`EraPoolShared::debit_bytes`) for a 1-block shared pacing budget.
///
/// Proves the single shared atomic pacing CAS never over-allocates beyond the
/// budget across Main and owners: total claimed bytes (`owner_blocks *
/// BLOCK_BYTES + main_debited`) is at most `BLOCK_BYTES`, `in_flight_handouts`
/// returns to `0`, and `begin_stop_adoption` adopts exactly the owner's
/// granted blocks.
///
/// Negative control: `loom_negative_non_atomic_budget_reserve`.
#[test]
fn concurrent_owners_respect_atomic_pacing_budget() {
    model_builder().check(|| {
        let pool = Arc::new(EraConsPoolCore::<FakeBlock, FakeLease>::new(
            BLOCK_BYTES,
            BLOCK_BYTES,
        ));
        let next_id = Arc::new(AtomicUsize::new(1));

        let owner_pool = Arc::clone(&pool);
        let owner_next = Arc::clone(&next_id);
        let owner = thread::spawn(move || {
            owner_pool.try_handout(
                2,
                || FakeBlock {
                    id: owner_next.fetch_add(1, Ordering::Relaxed),
                },
                |b| b.id,
                |ids| {
                    Ok(Some(FakeLease {
                        owner: 1,
                        blocks: ids.to_vec(),
                    }))
                },
            )
        });

        let main_shared = pool.shared();
        let main = thread::spawn(move || main_shared.debit_bytes(BLOCK_BYTES));

        let r_owner = owner.join().unwrap();
        let main_debited = main.join().unwrap();

        assert_eq!(pool.in_flight_handouts(), 0);

        let owner_blocks = match &r_owner {
            HandoutOutcome::Granted(ids) => ids.len(),
            HandoutOutcome::BudgetExhausted => 0,
            other => panic!("unexpected outcome: {other:?}"),
        };
        let total_claimed = owner_blocks * BLOCK_BYTES + main_debited;

        assert!(
            total_claimed <= BLOCK_BYTES,
            "INVARIANT VIOLATION: pacing budget over-allocated by concurrent owners (claimed {total_claimed} > {BLOCK_BYTES})"
        );
        assert_eq!(
            total_claimed, BLOCK_BYTES,
            "exactly one of owner or Main must claim the single block budget"
        );
        assert_eq!(pool.pacing_budget_remaining(), 0);

        let batch = pool.begin_stop_adoption();
        assert_eq!(batch.blocks.len(), owner_blocks);
        assert_eq!(batch.leases.len(), owner_blocks);
    });
}

/// Model 2: Owner in Phase-1 (outside the pool lock) racing keeper's
/// `begin_stop_adoption`.
///
/// Proves that once the keeper sets `frozen_for_stop = true` and drains
/// `pending_adoption`, NO concurrent owner can slip an unadopted block into
/// `pending_adoption`, AND if the owner's Phase-2 aborts on `frozen_for_stop`,
/// its pacing budget is refunded without loss and its block is recycled (or
/// adopted if it committed before the freeze).
///
/// Negative controls:
/// - `loom_negative_skip_frozen_recheck`
/// - `loom_negative_skip_budget_refund_on_freeze`
#[test]
fn owner_handout_racing_keeper_freeze_preserves_adoption_and_budget() {
    model_builder().check(|| {
        let initial_budget = 2 * BLOCK_BYTES;
        let pool = Arc::new(EraConsPoolCore::<FakeBlock, FakeLease>::new(
            initial_budget,
            BLOCK_BYTES,
        ));
        let next_id = Arc::new(AtomicUsize::new(1));

        let owner_pool = Arc::clone(&pool);
        let owner_next = Arc::clone(&next_id);
        let owner = thread::spawn(move || {
            owner_pool.try_handout(
                1,
                || FakeBlock {
                    id: owner_next.fetch_add(1, Ordering::Relaxed),
                },
                |b| b.id,
                |ids| {
                    Ok(Some(FakeLease {
                        owner: 1,
                        blocks: ids.to_vec(),
                    }))
                },
            )
        });

        let keeper_pool = Arc::clone(&pool);
        let keeper = thread::spawn(move || keeper_pool.begin_stop_adoption());

        let owner_res = owner.join().unwrap();
        let batch = keeper.join().unwrap();

        assert_eq!(pool.in_flight_handouts(), 0);

        // While still frozen after both threads finish, NO unadopted block may
        // linger in `pending_adoption`: either the owner committed BEFORE
        // `begin_stop_adoption` (so it is in `batch.blocks`) or it observed
        // `frozen_for_stop` and aborted (so it returned `Frozen`).
        assert_eq!(
            pool.pending_adoption_len(),
            0,
            "INVARIANT VIOLATION: unadopted block committed after begin_stop_adoption froze the pool"
        );

        match owner_res {
            HandoutOutcome::Granted(ids) => {
                assert_eq!(ids.len(), 1);
                assert_eq!(batch.blocks.len(), 1);
                assert_eq!(batch.blocks[0].id, ids[0]);
                assert_eq!(batch.leases.len(), 1);
                assert_eq!(pool.pacing_budget_remaining(), BLOCK_BYTES);
            }
            HandoutOutcome::Frozen => {
                assert!(batch.blocks.is_empty());
                assert!(batch.leases.is_empty());
                // Unfreeze (non-collecting stop): budget MUST be conserved.
                pool.unfreeze_after_stop();
                assert_eq!(
                    pool.pacing_budget_remaining(),
                    initial_budget,
                    "INVARIANT VIOLATION: aborted freeze handout leaked pacing budget"
                );
            }
            other => panic!("unexpected owner outcome: {other:?}"),
        }
    });
}

/// Model 3: Repeated `begin_stop_adoption` calls within one `AllStopped`
/// boundary (e.g., `should_collect_stopped` followed by `collect_stopped_kind`)
/// followed by production's exact two-step `refresh_budget_while_frozen` +
/// `unfreeze_after_stop` sequence.
#[test]
fn repeated_begin_stop_adoption_is_idempotent_and_refreshes_cleanly() {
    model_builder().check(|| {
        let pool = Arc::new(EraConsPoolCore::<FakeBlock, FakeLease>::new(
            BLOCK_BYTES,
            BLOCK_BYTES,
        ));
        let next_id = Arc::new(AtomicUsize::new(1));

        let owner_pool = Arc::clone(&pool);
        let owner_next = Arc::clone(&next_id);
        let t1 = thread::spawn(move || {
            owner_pool.try_handout(
                1,
                || FakeBlock {
                    id: owner_next.fetch_add(1, Ordering::Relaxed),
                },
                |b| b.id,
                |ids| {
                    Ok(Some(FakeLease {
                        owner: 1,
                        blocks: ids.to_vec(),
                    }))
                },
            )
        });
        let r1 = t1.join().unwrap();
        assert!(matches!(r1, HandoutOutcome::Granted(_)));
        assert_eq!(pool.in_flight_handouts(), 0);

        let first = pool.begin_stop_adoption();
        assert_eq!(first.blocks.len(), 1);
        assert_eq!(first.leases.len(), 1);

        let second = pool.begin_stop_adoption();
        assert!(second.blocks.is_empty());
        assert!(second.leases.is_empty());

        // Production keeper sequence: refresh budget while frozen, then
        // unfreeze in `prepare_complete` under a separate lock acquisition.
        pool.refresh_budget_while_frozen(2 * BLOCK_BYTES);
        assert!(pool.is_frozen());
        pool.unfreeze_after_stop();
        assert!(!pool.is_frozen());
        assert_eq!(pool.pacing_budget_remaining(), 2 * BLOCK_BYTES);

        let r2 = pool.try_handout(
            2,
            || FakeBlock {
                id: next_id.fetch_add(1, Ordering::Relaxed),
            },
            |b| b.id,
            |ids| {
                Ok(Some(FakeLease {
                    owner: 2,
                    blocks: ids.to_vec(),
                }))
            },
        );
        match r2 {
            HandoutOutcome::Granted(ids) => assert_eq!(ids.len(), 2),
            other => panic!("expected 2-block grant after refresh, got {other:?}"),
        }
        assert_eq!(pool.in_flight_handouts(), 0);
    });
}

/// Model 4: Two concurrent owners racing keeper's `drain_for_finish` teardown.
///
/// Proves that after `drain_for_finish` completes and all threads join:
/// - `pending_adoption` is empty (no block slipped past teardown),
/// - `recycled` is empty (zero blocks retained past the era, even if an owner
///   aborted Phase-2 against `drained_for_finish`),
/// - `pacing_budget_remaining` is 0 and `unfreeze_after_stop` cannot re-open a
///   drained pool,
/// - every block ever handed out as `Granted` is accounted for in the drained
///   batch.
#[test]
fn concurrent_owners_racing_drain_for_finish_retain_zero_blocks() {
    model_builder().check(|| {
        let pool = Arc::new(EraConsPoolCore::<FakeBlock, FakeLease>::new(
            2 * BLOCK_BYTES,
            BLOCK_BYTES,
        ));
        let next_id = Arc::new(AtomicUsize::new(1));

        let spawn_owner = |owner_id: usize| {
            let pool = Arc::clone(&pool);
            let next_id = Arc::clone(&next_id);
            thread::spawn(move || {
                pool.try_handout(
                    1,
                    || FakeBlock {
                        id: next_id.fetch_add(1, Ordering::Relaxed),
                    },
                    |b| b.id,
                    |ids| {
                        Ok(Some(FakeLease {
                            owner: owner_id,
                            blocks: ids.to_vec(),
                        }))
                    },
                )
            })
        };

        let t1 = spawn_owner(1);
        let t2 = spawn_owner(2);
        let keeper_pool = Arc::clone(&pool);
        let tk = thread::spawn(move || keeper_pool.drain_for_finish());

        let r1 = t1.join().unwrap();
        let r2 = t2.join().unwrap();
        let drained = tk.join().unwrap();

        assert_eq!(pool.in_flight_handouts(), 0);

        let mut granted_ids = Vec::new();
        for r in [r1, r2] {
            match r {
                HandoutOutcome::Granted(ids) => granted_ids.extend(ids),
                HandoutOutcome::Frozen | HandoutOutcome::BudgetExhausted => {}
                other => panic!("unexpected outcome: {other:?}"),
            }
        }
        granted_ids.sort_unstable();
        let mut drained_ids: Vec<usize> = drained.blocks.iter().map(|b| b.id).collect();
        drained_ids.sort_unstable();

        assert_eq!(
            drained_ids, granted_ids,
            "every granted block must be drained at teardown"
        );
        assert_eq!(
            pool.pending_adoption_len(),
            0,
            "no unadopted block may remain after drain_for_finish"
        );
        assert_eq!(
            pool.recycled_len(),
            0,
            "drain_for_finish must retain zero recycled blocks past the era"
        );
        assert_eq!(
            pool.pacing_budget_remaining(),
            0,
            "drain_for_finish must leave pacing budget at 0 (no stale-cycle refund)"
        );

        // Unfreeze must be a no-op after drain_for_finish.
        pool.unfreeze_after_stop();
        assert!(pool.is_frozen());
    });
}

/// Model 5: Partial-tail budget (0 < budget < block_bytes) grants exactly 1
/// final block and conserves the exact deducted remainder on freeze abort.
#[test]
fn partial_tail_budget_grants_one_block_and_conserves_exact_remainder() {
    model_builder().check(|| {
        let initial_budget = 40; // < BLOCK_BYTES (100)
        let pool = Arc::new(EraConsPoolCore::<FakeBlock, FakeLease>::new(
            initial_budget,
            BLOCK_BYTES,
        ));
        let next_id = Arc::new(AtomicUsize::new(1));

        let owner_pool = Arc::clone(&pool);
        let owner_next = Arc::clone(&next_id);
        let owner = thread::spawn(move || {
            owner_pool.try_handout(
                4,
                || FakeBlock {
                    id: owner_next.fetch_add(1, Ordering::Relaxed),
                },
                |b| b.id,
                |ids| {
                    Ok(Some(FakeLease {
                        owner: 1,
                        blocks: ids.to_vec(),
                    }))
                },
            )
        });

        let keeper_pool = Arc::clone(&pool);
        let keeper = thread::spawn(move || keeper_pool.begin_stop_adoption());

        let res = owner.join().unwrap();
        let batch = keeper.join().unwrap();

        assert_eq!(pool.in_flight_handouts(), 0);

        match res {
            HandoutOutcome::Granted(ids) => {
                assert_eq!(ids.len(), 1);
                assert_eq!(batch.blocks.len(), 1);
                assert_eq!(pool.pacing_budget_remaining(), 0);
            }
            HandoutOutcome::Frozen => {
                assert!(batch.blocks.is_empty());
                pool.unfreeze_after_stop();
                assert_eq!(
                    pool.pacing_budget_remaining(),
                    initial_budget,
                    "refund on freeze must restore exact partial remainder (40), never block_bytes (100)"
                );
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    });
}

/// Model 6: ABA freeze -> `refresh_budget_while_frozen` -> `unfreeze_after_stop`
/// completing while an owner is in Phase 1d (outside the pool lock).
///
/// Proves that `stop_generation` detects the intervening stop boundary and
/// aborts the stale-cycle handout cleanly, AND that `budget_generation`
/// prevents the aborted old-cycle reservation from inflating the new cycle's
/// refreshed budget:
///   `pacing_budget_remaining() + pending_adoption_len() * BLOCK_BYTES == NEW_BUDGET`
/// holds across every interleaving.
///
/// Negative control: `loom_negative_skip_aba_generation_check`.
#[test]
fn aba_freeze_refresh_unfreeze_during_phase_1d_aborts_stale_handout_without_inflating_budget() {
    model_builder().check(|| {
        const NEW_BUDGET: usize = 2 * BLOCK_BYTES;
        let pool = Arc::new(EraConsPoolCore::<FakeBlock, FakeLease>::new(
            BLOCK_BYTES,
            BLOCK_BYTES,
        ));
        let next_id = Arc::new(AtomicUsize::new(1));

        let owner_pool = Arc::clone(&pool);
        let owner_next = Arc::clone(&next_id);
        let owner = thread::spawn(move || {
            owner_pool.try_handout(
                1,
                || FakeBlock {
                    id: owner_next.fetch_add(1, Ordering::Relaxed),
                },
                |b| b.id,
                |ids| {
                    Ok(Some(FakeLease {
                        owner: 1,
                        blocks: ids.to_vec(),
                    }))
                },
            )
        });

        let keeper_pool = Arc::clone(&pool);
        let keeper = thread::spawn(move || {
            let batch = keeper_pool.begin_stop_adoption();
            keeper_pool.refresh_budget_while_frozen(NEW_BUDGET);
            keeper_pool.unfreeze_after_stop();
            batch
        });

        let owner_res = owner.join().unwrap();
        let batch = keeper.join().unwrap();

        assert_eq!(pool.in_flight_handouts(), 0);
        assert!(!pool.is_frozen());

        let post_stop_committed = pool.pending_adoption_len();
        assert_eq!(
            pool.pacing_budget_remaining() + post_stop_committed * BLOCK_BYTES,
            NEW_BUDGET,
            "INVARIANT VIOLATION: ABA freeze/refresh/unfreeze committed stale handout or inflated new-cycle budget"
        );

        match owner_res {
            HandoutOutcome::Granted(ids) => {
                assert_eq!(ids.len(), 1);
                assert_eq!(batch.blocks.len() + post_stop_committed, 1);
            }
            HandoutOutcome::Frozen => {
                assert!(batch.blocks.is_empty());
                assert_eq!(post_stop_committed, 0);
                assert_eq!(pool.pacing_budget_remaining(), NEW_BUDGET);
            }
            other => panic!("unexpected owner outcome: {other:?}"),
        }
    });
}
