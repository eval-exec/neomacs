//! Loom verification of the EXACT production `RuntimeState` `nmjit` loop slot
//! seqlock (`crates/neovm-value/src/value/jit_runtime/nmjit_slot_protocol.rs`).
//!
//! Includes `nmjit_slot_protocol.rs` directly via `#[path]` compiled against
//! `loom::sync` so Loom verifies the production implementation rather than a
//! hand-copied model.
//!
//! Verifies:
//! 1. Two registries A and B concurrently publishing to the same shared
//!    `NmjitLoopSlot` under the process-wide writer mutex never expose a
//!    mismatched `(epoch, ptr)` pair to a lock-free `probe` reader.
//! 2. `mark_ineligible_with_lock` racing `publish_with_lock` preserves
//!    permanence: once any reader observes `Ineligible`, no later probe can
//!    observe `Compiled`.
//! 3. `clear_for_retire_with_lock` followed by same-epoch `publish_with_lock`
//!    never suffers sequence ABA against a concurrent lock-free reader.
//! 4. Negative controls fail under Loom when:
//!    - the writer mutex is removed (`negative_control_unserialized_publish_can_tear`),
//!    - the writer mutex is kept WITHOUT the seqlock sequence check
//!      (`negative_control_mutex_without_seqlock_can_tear`), proving the mutex
//!      alone is insufficient for lock-free readers, or
//!    - publish overwrites `META_INELIGIBLE`.

mod support;

mod sync {
    pub(super) use loom::sync::Mutex;
    pub(super) use loom::sync::atomic::{AtomicU64, Ordering};
}

#[allow(dead_code)]
#[path = "../../../../neovm-value/src/value/jit_runtime/nmjit_slot_protocol.rs"]
mod nmjit_slot_protocol;

use loom::sync::atomic::{AtomicU64, Ordering};
use loom::sync::{Arc, Mutex};
use loom::thread;

use nmjit_slot_protocol::{NmjitLoopSlot, NmjitLoopSlotProbe};

struct ProductionSlotFixture {
    slot: NmjitLoopSlot,
    publish_lock: Mutex<()>,
}

impl ProductionSlotFixture {
    fn new() -> Self {
        Self {
            slot: NmjitLoopSlot::new(),
            publish_lock: Mutex::new(()),
        }
    }
}

/// Negative-control harness without seqlock or without mutex to prove BOTH the
/// writer mutex AND the lock-free seqlock check are necessary.
struct BuggySlotFixture {
    slot: AtomicU64,
    meta: AtomicU64,
    publish_lock: Mutex<()>,
}

impl BuggySlotFixture {
    fn new() -> Self {
        Self {
            slot: AtomicU64::new(0),
            meta: AtomicU64::new(0),
            publish_lock: Mutex::new(()),
        }
    }

    /// Buggy baseline 1: unserialized two-word publish without the writer mutex.
    fn publish_unserialized_buggy(&self, word: u64, epoch: u32) {
        self.meta.store(0, Ordering::Release);
        self.slot.store(word, Ordering::Release);
        self.meta.store((epoch as u64) << 32, Ordering::Release);
    }

    /// Buggy baseline 2: writer mutex WITHOUT seqlock odd/even bracket or
    /// reader `meta2 == meta1` recheck — lock-free reader checks `epoch`,
    /// then loads `slot` while a second serialized writer overwrites `slot`.
    fn publish_mutex_without_seqlock_buggy(&self, word: u64, epoch: u32) {
        let _guard = self.publish_lock.lock().unwrap();
        self.slot.store(word, Ordering::Release);
        self.meta.store((epoch as u64) << 32, Ordering::Release);
    }

    fn probe_without_seqlock_buggy(&self, expected_epoch: u32) -> Option<u64> {
        let m1 = self.meta.load(Ordering::Acquire);
        if m1 >= 2 && (m1 >> 32) as u32 == expected_epoch {
            let ptr = self.slot.load(Ordering::Acquire);
            if ptr >= 2 {
                return Some(ptr);
            }
        }
        None
    }

    /// Buggy baseline 3: overwrites `META_INELIGIBLE` on publish.
    fn publish_overwriting_ineligible_buggy(&self, word: u64, epoch: u32) {
        let _guard = self.publish_lock.lock().unwrap();
        self.meta.store(1 << 1 | 1, Ordering::Release);
        self.slot.store(word, Ordering::Release);
        self.meta
            .store(((epoch as u64) << 32) | (1 << 1), Ordering::Release);
    }
}

#[test]
fn two_registries_publishing_never_tear_epoch_and_pointer() {
    support::check(3, || {
        let fx = Arc::new(ProductionSlotFixture::new());
        let fx_a = Arc::clone(&fx);
        let fx_b = Arc::clone(&fx);

        let t_a = thread::spawn(move || {
            assert!(fx_a.slot.publish_with_lock(&fx_a.publish_lock, 0x1000, 1));
        });
        let t_b = thread::spawn(move || {
            assert!(fx_b.slot.publish_with_lock(&fx_b.publish_lock, 0x2000, 2));
        });

        for (expected_epoch, expected_ptr) in [(1u32, 0x1000u64), (2u32, 0x2000u64)] {
            if let NmjitLoopSlotProbe::Compiled(ptr) = fx.slot.probe(expected_epoch) {
                assert_eq!(
                    ptr, expected_ptr,
                    "epoch {expected_epoch} observed mismatched pointer {ptr:#x}"
                );
            }
        }

        t_a.join().unwrap();
        t_b.join().unwrap();

        let p1 = fx.slot.probe(1);
        let p2 = fx.slot.probe(2);
        assert!(
            (p1 == NmjitLoopSlotProbe::Compiled(0x1000) && p2 == NmjitLoopSlotProbe::Stale)
                || (p2 == NmjitLoopSlotProbe::Compiled(0x2000) && p1 == NmjitLoopSlotProbe::Stale),
            "quiescent state must match one registry cleanly: p1={p1:?} p2={p2:?}"
        );
    });
}

#[test]
fn ineligible_is_absorbing_against_concurrent_publish() {
    support::check(3, || {
        let fx = Arc::new(ProductionSlotFixture::new());
        let fx_pub = Arc::clone(&fx);
        let fx_inel = Arc::clone(&fx);

        let t_pub = thread::spawn(move || {
            let _ = fx_pub.slot.publish_with_lock(&fx_pub.publish_lock, 0x3000, 1);
        });
        let t_inel = thread::spawn(move || {
            fx_inel.slot.mark_ineligible_with_lock(&fx_inel.publish_lock);
        });

        let first = fx.slot.probe(1);
        let second = fx.slot.probe(1);
        if first == NmjitLoopSlotProbe::Ineligible {
            assert_eq!(
                second,
                NmjitLoopSlotProbe::Ineligible,
                "once Ineligible is observed, later probes must never return {second:?}"
            );
        }

        t_pub.join().unwrap();
        t_inel.join().unwrap();

        if first == NmjitLoopSlotProbe::Ineligible {
            assert_eq!(fx.slot.probe(1), NmjitLoopSlotProbe::Ineligible);
        } else {
            let final_probe = fx.slot.probe(1);
            assert!(
                matches!(
                    final_probe,
                    NmjitLoopSlotProbe::Ineligible | NmjitLoopSlotProbe::Compiled(0x3000)
                ),
                "unexpected final probe state: {final_probe:?}"
            );
        }
    });
}

#[test]
fn retire_then_republish_same_epoch_never_exposes_aba_tear() {
    support::check(2, || {
        let fx = Arc::new(ProductionSlotFixture::new());
        assert!(fx.slot.publish_with_lock(&fx.publish_lock, 0x1000, 1));

        let fx_w = Arc::clone(&fx);
        let t_w = thread::spawn(move || {
            assert!(
                fx_w.slot
                    .clear_for_retire_with_lock(&fx_w.publish_lock, 0x1000)
            );
            assert!(fx_w.slot.publish_with_lock(&fx_w.publish_lock, 0x2000, 1));
        });

        // A concurrent reader probing epoch 1 must observe either the live
        // pre-retire pointer, Stale during retirement/republish, or the new
        // post-republish pointer — and once it observes Stale or 0x2000, it
        // must NEVER observe the retired 0x1000 pointer again.
        let p1 = fx.slot.probe(1);
        let p2 = fx.slot.probe(1);
        if matches!(
            p1,
            NmjitLoopSlotProbe::Stale | NmjitLoopSlotProbe::Compiled(0x2000)
        ) {
            assert_ne!(
                p2,
                NmjitLoopSlotProbe::Compiled(0x1000),
                "retired pointer 0x1000 re-observed after {p1:?}"
            );
        }

        t_w.join().unwrap();
        assert_eq!(fx.slot.probe(1), NmjitLoopSlotProbe::Compiled(0x2000));
    });
}

#[test]
fn negative_control_unserialized_publish_can_tear() {
    support::negative(
        3,
        "NEGATIVE CONTROL: unserialized publish tore epoch and pointer",
        || {
            let fx = Arc::new(BuggySlotFixture::new());
            let fx_a = Arc::clone(&fx);
            let fx_b = Arc::clone(&fx);

            let t_a = thread::spawn(move || {
                fx_a.publish_unserialized_buggy(0x1000, 1);
            });
            let t_b = thread::spawn(move || {
                fx_b.publish_unserialized_buggy(0x2000, 2);
            });

            t_a.join().unwrap();
            t_b.join().unwrap();

            let meta = fx.meta.load(Ordering::Acquire);
            let ptr = fx.slot.load(Ordering::Acquire);
            let epoch = (meta >> 32) as u32;
            if (epoch == 1 && ptr != 0x1000) || (epoch == 2 && ptr != 0x2000) {
                panic!("NEGATIVE CONTROL: unserialized publish tore epoch and pointer");
            }
        },
    );
}

#[test]
fn negative_control_mutex_without_seqlock_can_tear() {
    support::negative(
        2,
        "NEGATIVE CONTROL: mutex without seqlock tore epoch and pointer",
        || {
            let fx = Arc::new(BuggySlotFixture::new());
            // Seed registry A (epoch 1 -> 0x1000).
            fx.publish_mutex_without_seqlock_buggy(0x1000, 1);

            // Registry B publishes (epoch 2 -> 0x2000) under the writer mutex,
            // WITHOUT a seqlock bracket. A concurrent lock-free reader probing
            // epoch 1 can read meta == epoch 1 and then load B's 0x2000 pointer.
            let fx_b = Arc::clone(&fx);
            let t_b = thread::spawn(move || {
                fx_b.publish_mutex_without_seqlock_buggy(0x2000, 2);
            });

            if let Some(ptr) = fx.probe_without_seqlock_buggy(1)
                && ptr != 0x1000
            {
                panic!("NEGATIVE CONTROL: mutex without seqlock tore epoch and pointer");
            }

            t_b.join().unwrap();
        },
    );
}

#[test]
fn negative_control_overwriting_ineligible_violates_permanence() {
    support::negative(
        2,
        "NEGATIVE CONTROL: publish overwrote Ineligible",
        || {
            let fx = Arc::new(BuggySlotFixture::new());
            fx.slot.store(1, Ordering::Release);
            fx.meta.store(1, Ordering::Release);

            let fx_pub = Arc::clone(&fx);
            let t_pub = thread::spawn(move || {
                fx_pub.publish_overwriting_ineligible_buggy(0x3000, 1);
            });

            let before = fx.meta.load(Ordering::Acquire);
            t_pub.join().unwrap();
            let after = fx.meta.load(Ordering::Acquire);
            if before == 1 && after != 1 {
                panic!("NEGATIVE CONTROL: publish overwrote Ineligible");
            }
        },
    );
}
