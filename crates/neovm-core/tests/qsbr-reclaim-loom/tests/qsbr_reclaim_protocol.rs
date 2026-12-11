//! Exhaustive Loom verification of the exact production G6 QSBR/epoch
//! reclamation protocol (`crates/neovm-value/src/tagged/gc/qsbr_reclaim/protocol.rs`).
//!
//! Covers all required G6 Loom proof rows and negative controls from
//! `PVM-ARCHITECTURE.md` r7 §5.5:
//! 1. Pin/unpin + publish-retire + `try_advance` (plus negative control).
//! 2. Inline-free vs concurrent participant registration (`qsbr_inline_free_vs_register`,
//!    plus negative control omitting the post-swap `registered_count` re-check).
//! 3. `NativeStopped` export pin surviving non-GC L0 stop (plus negative
//!    controls clearing pin on `NativeStopped` or force-draining on non-GC L0).
//! 4. Queued `RetireTraceDescriptor` surviving marker chunk unpin (plus
//!    negative control dropping trace lease before descriptor consumption).
//! 5. Backpressure wait vs lagging reader unpin/refresh (zero lost wakeups).

mod sync {
    pub(super) use loom::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, fence};
    pub(super) use loom::sync::{Arc, Condvar, Mutex};
}

#[allow(dead_code)]
#[path = "../../../../neovm-value/src/tagged/gc/qsbr_reclaim/protocol.rs"]
mod protocol;

use loom::model::Builder;
use loom::sync::Arc;
use loom::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use loom::thread;
use protocol::{
    EPOCH_INACTIVE, OrphanQueue, ParticipantRole, ReclaimCore, TraceDescriptorState, TraceLease,
};

fn check(default_bound: usize, body: impl Fn() + Sync + Send + 'static) {
    let bound = std::env::var("QSBR_PREEMPTIONS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(default_bound);
    let mut builder = Builder::new();
    builder.preemption_bound = Some(bound);
    builder.check(body);
}

/// 1. Pin/unpin + publish `B1` (`Release`) + `publish_retire_barrier()` +
/// `try_advance()`: reader pinned via `pin_slot` never reads a freed `B0`.
#[test]
fn qsbr_pin_unpin_and_try_advance_prevents_uaf() {
    check(3, || {
        let core = Arc::new(ReclaimCore::new());
        let main_slot = core.register(ParticipantRole::Main, None);
        let reader_slot = core.register(ParticipantRole::Owner, None);

        // Backing slot index: 0 = B0, 1 = B1.
        let published = Arc::new(AtomicUsize::new(0));
        let b0_freed = Arc::new(AtomicBool::new(false));

        let c_r = Arc::clone(&core);
        let pub_r = Arc::clone(&published);
        let freed_r = Arc::clone(&b0_freed);
        let slot_r = Arc::clone(&reader_slot);

        let reader = thread::spawn(move || {
            let _e = c_r.pin_slot(&slot_r);
            let idx = pub_r.load(Ordering::Acquire);
            if idx == 0 {
                assert!(
                    !freed_r.load(Ordering::Acquire),
                    "UAF: reader observed freed B0 while pinned"
                );
            }
            c_r.unpin_slot(&slot_r);
        });

        // Writer publishes B1, runs `publish_retire_barrier()`, captures
        // `retire_epoch`, and runs two `try_advance()` scans (crossbeam order:
        // scan 1 advances `E -> E+1`, scan 2 sees `current = E+1` so
        // `min_pinned = E+1 > E` iff no reader pinned at `E`).
        published.store(1, Ordering::Release);
        core.publish_retire_barrier();
        let retire_epoch = core.capture_retire_epoch_after_barrier();
        let _ = core.try_advance();
        let summary = core.try_advance();
        if core.entry_reclaimable(retire_epoch, summary.min_pinned, &TraceLease::None) {
            b0_freed.store(true, Ordering::Release);
        }

        reader.join().unwrap();

        // After reader unpins, subsequent `try_advance()` scans must make B0 reclaimable.
        if !b0_freed.load(Ordering::Acquire) {
            let _ = core.try_advance();
            let summary2 = core.try_advance();
            assert!(
                core.entry_reclaimable(retire_epoch, summary2.min_pinned, &TraceLease::None),
                "B0 must become reclaimable after all readers unpin"
            );
            b0_freed.store(true, Ordering::Release);
        }
        core.unregister(&reader_slot);
        core.unregister(&main_slot);
    });
}

/// 1b. Negative control: reader loads `B0` WITHOUT calling `pin_slot` first ->
/// Loom counterexample observes freed `B0` (UAF).
#[test]
fn qsbr_pin_negative_control_unpinned_reader_observes_freed_b0() {
    let saw_uaf = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw_uaf_inner = std::sync::Arc::clone(&saw_uaf);

    check(2, move || {
        let core = Arc::new(ReclaimCore::new());
        let main_slot = core.register(ParticipantRole::Main, None);
        let reader_slot = core.register(ParticipantRole::Owner, None);
        let published = Arc::new(AtomicUsize::new(0));
        let b0_freed = Arc::new(AtomicBool::new(false));

        let pub_r = Arc::clone(&published);
        let freed_r = Arc::clone(&b0_freed);
        let uaf_r = std::sync::Arc::clone(&saw_uaf_inner);

        let reader = thread::spawn(move || {
            // BUG (negative control): skips `pin_slot` before loading backing!
            let idx = pub_r.load(Ordering::Acquire);
            if idx == 0 && freed_r.load(Ordering::Acquire) {
                uaf_r.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        });

        published.store(1, Ordering::Release);
        core.publish_retire_barrier();
        let retire_epoch = core.capture_retire_epoch_after_barrier();
        let _ = core.try_advance();
        let summary = core.try_advance();
        if core.entry_reclaimable(retire_epoch, summary.min_pinned, &TraceLease::None) {
            b0_freed.store(true, Ordering::Release);
        }

        reader.join().unwrap();
        core.unregister(&reader_slot);
        core.unregister(&main_slot);
    });

    assert!(
        saw_uaf.load(std::sync::atomic::Ordering::Relaxed),
        "negative control must observe freed B0 when reader omits pin_slot"
    );
}

/// 2. Inline-free vs concurrent participant registration (`qsbr_inline_free_vs_register`):
/// Main swaps `B0 -> B1`, runs `publish_retire_barrier()`, re-checks
/// `can_free_inline_after_barrier()`, and frees `B0` inline iff true;
/// concurrent peer registers (`SeqCst`), pins, and loads backing -> zero UAF.
#[test]
fn qsbr_inline_free_vs_register_prevents_uaf() {
    check(3, || {
        let core = Arc::new(ReclaimCore::new());
        let main_slot = core.register(ParticipantRole::Main, None);
        let _ = core.pin_slot(&main_slot);

        let published = Arc::new(AtomicUsize::new(0));
        let b0_freed = Arc::new(AtomicBool::new(false));

        let c_p = Arc::clone(&core);
        let pub_p = Arc::clone(&published);
        let freed_p = Arc::clone(&b0_freed);

        let peer = thread::spawn(move || {
            let slot = c_p.register(ParticipantRole::Owner, None);
            let _ = c_p.pin_slot(&slot);
            let idx = pub_p.load(Ordering::Acquire);
            if idx == 0 {
                assert!(
                    !freed_p.load(Ordering::Acquire),
                    "UAF: newly registered peer observed inline-freed B0"
                );
            }
            c_p.unpin_slot(&slot);
            c_p.unregister(&slot);
        });

        published.store(1, Ordering::Release);
        core.publish_retire_barrier();
        if core.can_free_inline_after_barrier() {
            b0_freed.store(true, Ordering::Release);
        }

        peer.join().unwrap();
        core.unpin_slot(&main_slot);
        core.unregister(&main_slot);
    });
}

/// 2b. Negative control: writer checks `registered_count == 1` BEFORE
/// publishing `B1` and omits the post-swap `can_free_inline_after_barrier()`
/// re-check -> Loom counterexample observes freed `B0` (UAF).
#[test]
fn qsbr_inline_free_negative_control_omitting_post_swap_recheck_detects_uaf() {
    let saw_uaf = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw_uaf_inner = std::sync::Arc::clone(&saw_uaf);

    check(3, move || {
        let core = Arc::new(ReclaimCore::new());
        let main_slot = core.register(ParticipantRole::Main, None);
        let _ = core.pin_slot(&main_slot);

        let published = Arc::new(AtomicUsize::new(0));
        let b0_freed = Arc::new(AtomicBool::new(false));

        let c_p = Arc::clone(&core);
        let pub_p = Arc::clone(&published);
        let freed_p = Arc::clone(&b0_freed);
        let uaf_p = std::sync::Arc::clone(&saw_uaf_inner);

        let peer = thread::spawn(move || {
            let slot = c_p.register(ParticipantRole::Owner, None);
            let _ = c_p.pin_slot(&slot);
            let idx = pub_p.load(Ordering::Acquire);
            if idx == 0 && freed_p.load(Ordering::Acquire) {
                uaf_p.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            c_p.unpin_slot(&slot);
            c_p.unregister(&slot);
        });

        // BUG (negative control): checks `registered_count == 1` BEFORE
        // publishing B1 and omits post-swap `can_free_inline_after_barrier()`.
        let pre_solo = core.registered_count_seq_cst() == 1;
        published.store(1, Ordering::Release);
        if pre_solo {
            b0_freed.store(true, Ordering::Release);
        }

        peer.join().unwrap();
        core.unpin_slot(&main_slot);
        core.unregister(&main_slot);
    });

    assert!(
        saw_uaf.load(std::sync::atomic::Ordering::Relaxed),
        "negative control must observe freed B0 when post-swap re-check is omitted"
    );
}

/// 3. `NativeStopped` export pin survives non-GC L0 stop (R1c / R1d):
/// An owner holding an independent `ExportReader` slot enters `NativeStopped`
/// (clearing its `Owner` slot to `EPOCH_INACTIVE`) while a non-GC L0 stop runs
/// `try_advance()`. `B0` stays live until the `ExportReader` slot unpins.
/// Negative control: clearing the export slot on `NativeStopped` or force-
/// draining on non-GC L0 stop causes Loom to observe freed `B0`.
#[test]
fn qsbr_native_stopped_export_pin_survives_non_gc_l0_stop_and_negative_controls() {
    // Positive proof: independent ExportReader slot protects B0 across
    // Owner's NativeStopped transition and non-GC L0 stop.
    check(3, || {
        let core = Arc::new(ReclaimCore::new());
        let owner_slot = core.register(ParticipantRole::Owner, None);
        let export_slot = core.register(ParticipantRole::ExportReader, None);
        let published = Arc::new(AtomicUsize::new(0));
        let b0_freed = Arc::new(AtomicBool::new(false));

        let c_r = Arc::clone(&core);
        let pub_r = Arc::clone(&published);
        let freed_r = Arc::clone(&b0_freed);
        let owner_r = Arc::clone(&owner_slot);
        let export_r = Arc::clone(&export_slot);

        let reader = thread::spawn(move || {
            // Acquire export pin BEFORE first backing load, then owner enters
            // `NativeStopped` (clearing its own `Owner` slot).
            let _ = c_r.pin_slot(&export_r);
            let idx = pub_r.load(Ordering::Acquire);
            c_r.unpin_slot(&owner_r);
            if idx == 0 {
                assert!(
                    !freed_r.load(Ordering::Acquire),
                    "UAF: export-pinned B0 freed across NativeStopped / non-GC L0 stop"
                );
            }
            c_r.unpin_slot(&export_r);
        });

        published.store(1, Ordering::Release);
        core.publish_retire_barrier();
        let retire_epoch = core.capture_retire_epoch_after_barrier();
        // Non-GC L0 stop runs `try_advance()` (never force-draining).
        let _ = core.try_advance();
        let summary = core.try_advance();
        if core.entry_reclaimable(retire_epoch, summary.min_pinned, &TraceLease::None) {
            b0_freed.store(true, Ordering::Release);
        }

        reader.join().unwrap();
        core.unregister(&export_slot);
        core.unregister(&owner_slot);
    });

    // Negative control: clearing export pin on `NativeStopped` causes UAF.
    let saw_uaf = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw_uaf_inner = std::sync::Arc::clone(&saw_uaf);
    check(3, move || {
        let core = Arc::new(ReclaimCore::new());
        let export_slot = core.register(ParticipantRole::ExportReader, None);
        let published = Arc::new(AtomicUsize::new(0));
        let b0_freed = Arc::new(AtomicBool::new(false));

        let c_r = Arc::clone(&core);
        let pub_r = Arc::clone(&published);
        let freed_r = Arc::clone(&b0_freed);
        let export_r = Arc::clone(&export_slot);
        let uaf_r = std::sync::Arc::clone(&saw_uaf_inner);

        let reader = thread::spawn(move || {
            let _ = c_r.pin_slot(&export_r);
            let idx = pub_r.load(Ordering::Acquire);
            // BUG (negative control): clears export pin on NativeStopped before
            // finishing read!
            c_r.unpin_slot(&export_r);
            if idx == 0 && freed_r.load(Ordering::Acquire) {
                uaf_r.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        });

        published.store(1, Ordering::Release);
        core.publish_retire_barrier();
        let retire_epoch = core.capture_retire_epoch_after_barrier();
        let _ = core.try_advance();
        let summary = core.try_advance();
        if core.entry_reclaimable(retire_epoch, summary.min_pinned, &TraceLease::None) {
            b0_freed.store(true, Ordering::Release);
        }

        reader.join().unwrap();
        core.unregister(&export_slot);
    });
    assert!(
        saw_uaf.load(std::sync::atomic::Ordering::Relaxed),
        "negative control must detect UAF when NativeStopped clears export pin"
    );

    // Negative control 2: force-draining on a non-GC L0 stop (ignoring active
    // `ExportReader` pin) causes UAF.
    let saw_force_uaf = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw_force_uaf_inner = std::sync::Arc::clone(&saw_force_uaf);
    check(3, move || {
        let core = Arc::new(ReclaimCore::new());
        let export_slot = core.register(ParticipantRole::ExportReader, None);
        let published = Arc::new(AtomicUsize::new(0));
        let b0_freed = Arc::new(AtomicBool::new(false));

        let c_r = Arc::clone(&core);
        let pub_r = Arc::clone(&published);
        let freed_r = Arc::clone(&b0_freed);
        let export_r = Arc::clone(&export_slot);
        let uaf_r = std::sync::Arc::clone(&saw_force_uaf_inner);

        let reader = thread::spawn(move || {
            let _ = c_r.pin_slot(&export_r);
            let idx = pub_r.load(Ordering::Acquire);
            if idx == 0 && freed_r.load(Ordering::Acquire) {
                uaf_r.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            c_r.unpin_slot(&export_r);
        });

        published.store(1, Ordering::Release);
        core.publish_retire_barrier();
        let _ = core.capture_retire_epoch_after_barrier();
        // BUG (negative control): non-GC L0 stop unconditionally force-drains
        // without checking `entry_reclaimable(retire_epoch, min_pinned, ...)`.
        b0_freed.store(true, Ordering::Release);

        reader.join().unwrap();
        core.unregister(&export_slot);
    });
    assert!(
        saw_force_uaf.load(std::sync::atomic::Ordering::Relaxed),
        "negative control must detect UAF when non-GC L0 stop force-drains"
    );
}

/// 4. Queued `RetireTraceDescriptor` survives marker chunk unpin (R1d / R1g):
/// Even when the concurrent marker drops its per-chunk pin (`EPOCH_INACTIVE`)
/// and `try_advance()` advances `min_pinned > retire_epoch`, `B0` is NOT
/// reclaimable until the marker traces & discharges the descriptor.
/// Negative control: dropping the trace lease (`TraceLease::None`) while the
/// descriptor is still queued lets `B0` be freed before the marker reads it.
#[test]
fn qsbr_trace_descriptor_survives_marker_chunk_unpin_and_negative_control() {
    // Positive proof.
    check(3, || {
        let core = Arc::new(ReclaimCore::new());
        let cycle = core.begin_concurrent_mark();
        let marker_slot = core.register(ParticipantRole::ConcurrentMarker, None);
        let desc = Arc::new(TraceDescriptorState::new(cycle));
        let lease = TraceLease::Descriptor(Arc::clone(&desc));
        let b0_freed = Arc::new(AtomicBool::new(false));

        let c_m = Arc::clone(&core);
        let desc_m = Arc::clone(&desc);
        let freed_m = Arc::clone(&b0_freed);
        let slot_m = Arc::clone(&marker_slot);

        let marker = thread::spawn(move || {
            // Marker unpins between chunks, then re-pins and reads B0 via
            // queued `RetireTraceDescriptor`.
            c_m.unpin_slot(&slot_m);
            let _ = c_m.pin_slot(&slot_m);
            assert!(
                !freed_m.load(Ordering::Acquire),
                "UAF: B0 freed before queued RetireTraceDescriptor was traced"
            );
            desc_m.discharge();
            c_m.unpin_slot(&slot_m);
        });

        core.publish_retire_barrier();
        let retire_epoch = core.capture_retire_epoch_after_barrier();
        let _ = core.try_advance();
        let summary = core.try_advance();
        if core.entry_reclaimable(retire_epoch, summary.min_pinned, &lease) {
            b0_freed.store(true, Ordering::Release);
        }

        marker.join().unwrap();

        // After marker discharged the descriptor and unpinned, B0 MUST become reclaimable.
        let _ = core.try_advance();
        let summary2 = core.try_advance();
        assert!(core.entry_reclaimable(retire_epoch, summary2.min_pinned, &lease));
        core.finish_concurrent_mark(cycle);
        core.unregister(&marker_slot);
    });

    // Negative control: omitting `TraceLease::Descriptor` (`TraceLease::None`)
    // allows `B0` to be freed while marker is unpinned between chunks.
    let saw_uaf = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw_uaf_inner = std::sync::Arc::clone(&saw_uaf);
    check(3, move || {
        let core = Arc::new(ReclaimCore::new());
        let cycle = core.begin_concurrent_mark();
        let marker_slot = core.register(ParticipantRole::ConcurrentMarker, None);
        let b0_freed = Arc::new(AtomicBool::new(false));

        let c_m = Arc::clone(&core);
        let freed_m = Arc::clone(&b0_freed);
        let slot_m = Arc::clone(&marker_slot);
        let uaf_m = std::sync::Arc::clone(&saw_uaf_inner);

        let marker = thread::spawn(move || {
            c_m.unpin_slot(&slot_m);
            let _ = c_m.pin_slot(&slot_m);
            if freed_m.load(Ordering::Acquire) {
                uaf_m.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            c_m.unpin_slot(&slot_m);
        });

        core.publish_retire_barrier();
        let retire_epoch = core.capture_retire_epoch_after_barrier();
        let _ = core.try_advance();
        let summary = core.try_advance();
        // BUG (negative control): checks `TraceLease::None` instead of descriptor lease!
        if core.entry_reclaimable(retire_epoch, summary.min_pinned, &TraceLease::None) {
            b0_freed.store(true, Ordering::Release);
        }

        marker.join().unwrap();
        core.finish_concurrent_mark(cycle);
        core.unregister(&marker_slot);
    });
    assert!(
        saw_uaf.load(std::sync::atomic::Ordering::Relaxed),
        "negative control must detect UAF when descriptor trace lease is omitted"
    );
}

/// 5. Backpressure wait vs lagging reader unpin (`begin_backpressure_wait` /
/// `wait_backpressure_step` / `unpin_slot`): zero lost wakeups across every
/// interleaving.
#[test]
fn qsbr_backpressure_wait_has_no_lost_wakeup() {
    check(3, || {
        let core = Arc::new(ReclaimCore::new());
        let reader_slot = core.register(ParticipantRole::Owner, None);
        let _ = core.pin_slot(&reader_slot);

        core.publish_retire_barrier();
        let retire_epoch = core.capture_retire_epoch_after_barrier();

        let c_r = Arc::clone(&core);
        let slot_r = Arc::clone(&reader_slot);
        let reader = thread::spawn(move || {
            c_r.unpin_slot(&slot_r);
            assert_eq!(slot_r.load_epoch_acquire(), EPOCH_INACTIVE);
        });

        loop {
            let seq = core.begin_backpressure_wait();
            let summary = core.try_advance_arming_backpressure();
            if core.entry_reclaimable(retire_epoch, summary.min_pinned, &TraceLease::None) {
                core.end_backpressure_wait();
                break;
            }
            core.wait_backpressure_step(seq, None);
            core.end_backpressure_wait();
        }

        reader.join().unwrap();
        core.unregister(&reader_slot);
    });
}

/// 6. Orphan adoption (`ReclaimParticipant::drop`) racing production
/// `OrphanQueue::advance_and_split`: an orphan retired and adopted AFTER
/// another thread's `try_advance` scan must NEVER be judged against that
/// earlier scan's `min_pinned` (and a failed CAS in `try_advance` must NEVER
/// return an observed future epoch as `min_pinned`).
#[test]
fn qsbr_orphan_adoption_racing_try_advance_cannot_uaf() {
    check(3, || {
        let core = Arc::new(ReclaimCore::new());
        let orphans: Arc<OrphanQueue<(u64, TraceLease)>> = Arc::new(OrphanQueue::new());
        let published = Arc::new(AtomicUsize::new(0));
        let b0_freed = Arc::new(AtomicBool::new(false));
        let r_slot = core.register(ParticipantRole::Owner, None);
        let w_slot = core.register(ParticipantRole::Owner, None);

        // Thread O3: runs the exact production `OrphanQueue::advance_and_split`
        // (snapshots orphans BEFORE `try_advance`, then splits against `min_pinned`).
        let c_o3 = Arc::clone(&core);
        let o_o3 = Arc::clone(&orphans);
        let f_o3 = Arc::clone(&b0_freed);
        let o3 = thread::spawn(move || {
            let (_, freed) = o_o3.advance_and_split(&c_o3, false, |e| e.0, |e| &e.1);
            if !freed.is_empty() {
                f_o3.store(true, Ordering::Release);
            }
        });

        // Thread R: pins, loads published backing, verifies B0 not freed.
        let c_r = Arc::clone(&core);
        let p_r = Arc::clone(&published);
        let f_r = Arc::clone(&b0_freed);
        let r_slot_t = Arc::clone(&r_slot);
        let r = thread::spawn(move || {
            let _ = c_r.pin_slot(&r_slot_t);
            let idx = p_r.load(Ordering::Acquire);
            if idx == 0 {
                assert!(
                    !f_r.load(Ordering::Acquire),
                    "UAF: orphan B0 freed while reader R still pinned and reading B0"
                );
            }
            c_r.unpin_slot(&r_slot_t);
        });

        // Thread W (main): pins, publishes B1, retires B0, then drops
        // (unpin, unregister, advance, adopt remaining entries into `OrphanQueue`).
        let _ = core.pin_slot(&w_slot);
        published.store(1, Ordering::Release);
        core.publish_retire_barrier();
        let retire_epoch = core.capture_retire_epoch_after_barrier();
        core.unpin_slot(&w_slot);
        core.unregister(&w_slot);
        let w_summary = core.try_advance();
        if core.entry_reclaimable(retire_epoch, w_summary.min_pinned, &TraceLease::None) {
            b0_freed.store(true, Ordering::Release);
        } else {
            orphans.adopt(vec![(retire_epoch, TraceLease::None)]);
        }

        o3.join().unwrap();
        r.join().unwrap();
        core.unregister(&r_slot);

        // Once R unpinned and unregistered, draining orphans twice must free B0.
        if !b0_freed.load(Ordering::Acquire) {
            let (_, f1) = orphans.advance_and_split(&core, false, |e| e.0, |e| &e.1);
            let (_, f2) = orphans.advance_and_split(&core, false, |e| e.0, |e| &e.1);
            assert!(
                !f1.is_empty() || !f2.is_empty(),
                "adopted orphan must drain once all readers unpin"
            );
        }
    });
}

/// 7. `refresh_slot` safepoint refresh (`fence(SeqCst)` in `protocol.rs`):
/// a reader pinned at epoch 1 refreshes its slot to epoch 2 and loads the
/// published backing while a writer publishes `B1` and advances `1 -> 2 -> 3`:
/// `refresh_slot`'s `fence(SeqCst)` prevents `pub.load(Acquire)` from
/// reordering before the epoch store (`loom_negative_refresh_fence` catches
/// the UAF counterexample).
#[test]
fn qsbr_refresh_slot_prevents_uaf() {
    check(3, || {
        let core = Arc::new(ReclaimCore::new());
        let reader_slot = core.register(ParticipantRole::Owner, None);
        let _ = core.pin_slot(&reader_slot);
        let published = Arc::new(AtomicUsize::new(0));
        let b0_freed = Arc::new(AtomicBool::new(false));

        let c_r = Arc::clone(&core);
        let pub_r = Arc::clone(&published);
        let freed_r = Arc::clone(&b0_freed);
        let slot_r = Arc::clone(&reader_slot);

        let reader = thread::spawn(move || {
            // Refresh from epoch 1 -> 2 (after writer's first try_advance), then read backing.
            let _ = c_r.refresh_slot(&slot_r);
            let idx = pub_r.load(Ordering::Acquire);
            if idx == 0 {
                assert!(
                    !freed_r.load(Ordering::Acquire),
                    "UAF: reader observed freed B0 after refresh_slot"
                );
            }
            c_r.unpin_slot(&slot_r);
        });

        // Writer publishes B1, retires B0 at epoch 1, advances 1 -> 2, then
        // advances again once reader refreshes to 2 (`min_pinned = 2 > 1`)!
        published.store(1, Ordering::Release);
        core.publish_retire_barrier();
        let retire_epoch = core.capture_retire_epoch_after_barrier();
        let _ = core.try_advance();
        let summary = core.try_advance();
        if core.entry_reclaimable(retire_epoch, summary.min_pinned, &TraceLease::None) {
            b0_freed.store(true, Ordering::Release);
        }

        reader.join().unwrap();
        core.unregister(&reader_slot);
    });
}

/// 8. Separate-thread `try_advance()` (`fence(SeqCst)` in `try_advance_inner`):
/// Writer publishes `B1` (`Release`) and records `retire_epoch`, a separate
/// Advancer thread calls `try_advance()` (so `try_advance_inner`'s own
/// `fence(SeqCst)` is the sole writer-side `SeqCst` barrier against a
/// concurrent Reader's `pin_slot()` + `pub.load(Acquire)`).
/// `loom_negative_advance_fence` removes that fence in `protocol.rs` and
/// catches the UAF counterexample.
#[test]
fn qsbr_separate_advancer_try_advance_prevents_uaf() {
    check(3, || {
        let core = Arc::new(ReclaimCore::new());
        let reader_slot = core.register(ParticipantRole::Owner, None);
        let published = Arc::new(AtomicUsize::new(0));
        let retired_epoch = Arc::new(loom::sync::atomic::AtomicU64::new(0));
        let b0_freed = Arc::new(AtomicBool::new(false));

        let c_r = Arc::clone(&core);
        let pub_r = Arc::clone(&published);
        let freed_r = Arc::clone(&b0_freed);
        let slot_r = Arc::clone(&reader_slot);
        let reader = thread::spawn(move || {
            let _ = c_r.pin_slot(&slot_r);
            let idx = pub_r.load(Ordering::Acquire);
            if idx == 0 {
                assert!(
                    !freed_r.load(Ordering::Acquire),
                    "UAF: separate advancer freed B0 while reader pinned"
                );
            }
            c_r.unpin_slot(&slot_r);
        });

        let c_a = Arc::clone(&core);
        let ret_a = Arc::clone(&retired_epoch);
        let freed_a = Arc::clone(&b0_freed);
        let advancer = thread::spawn(move || {
            let re = ret_a.load(Ordering::Acquire);
            if re != 0 {
                let _ = c_a.try_advance();
                let s = c_a.try_advance();
                if c_a.entry_reclaimable(re, s.min_pinned, &TraceLease::None) {
                    freed_a.store(true, Ordering::Release);
                }
            }
        });

        published.store(1, Ordering::Release);
        let re = core.capture_retire_epoch_after_barrier();
        retired_epoch.store(re, Ordering::Release);

        advancer.join().unwrap();
        reader.join().unwrap();
        core.unregister(&reader_slot);
    });
}

/// 9. R1a registration handshake (`registered_count.fetch_add(1, SeqCst)` in
/// `protocol.rs::register`): verifies `register()`'s own `SeqCst` RMW pairs
/// directly with `publish_retire_barrier()` + `can_free_inline_after_barrier()`
/// even without relying on a subsequent `pin_slot()` fence.
/// `loom_negative_register_fence` downgrades `register()` to `Relaxed` in
/// `protocol.rs` and catches the UAF counterexample.
#[test]
fn qsbr_register_seqcst_handshake_prevents_inline_free_uaf() {
    check(3, || {
        let core = Arc::new(ReclaimCore::new());
        let main_slot = core.register(ParticipantRole::Main, None);
        let _ = core.pin_slot(&main_slot);
        let published = Arc::new(AtomicUsize::new(0));
        let b0_freed = Arc::new(AtomicBool::new(false));

        let c_p = Arc::clone(&core);
        let pub_p = Arc::clone(&published);
        let freed_p = Arc::clone(&b0_freed);
        let peer = thread::spawn(move || {
            let slot = c_p.register(ParticipantRole::Owner, None);
            let idx = pub_p.load(Ordering::Acquire);
            if idx == 0 {
                assert!(
                    !freed_p.load(Ordering::Acquire),
                    "UAF: newly registered participant observed inline-freed B0"
                );
            }
            c_p.unregister(&slot);
        });

        published.store(1, Ordering::Release);
        core.publish_retire_barrier();
        if core.can_free_inline_after_barrier() {
            b0_freed.store(true, Ordering::Release);
        }

        peer.join().unwrap();
        core.unpin_slot(&main_slot);
        core.unregister(&main_slot);
    });
}

/// N3 regression: `nudge_lagging_participants` racing with `unpin_slot` must
/// NEVER leave `has_pending_nudge_for` permanently `true` for an inactive slot
/// (which would re-raise `AsyncSource::EpochAdvance` forever and cause a Main
/// attention storm).
#[test]
fn qsbr_stale_nudge_cannot_cause_infinite_attention_storm() {
    check(2, || {
        let core = Arc::new(ReclaimCore::new());
        let main_slot = core.register(ParticipantRole::Main, None);
        let _ = core.pin_slot(&main_slot);

        let c_adv = Arc::clone(&core);
        let adv = thread::spawn(move || {
            c_adv.nudge_lagging_participants(u64::MAX);
        });

        core.unpin_slot(&main_slot);
        adv.join().unwrap();

        assert!(
            !core.has_pending_nudge_for(|r| matches!(r, ParticipantRole::Main)),
            "N3 attention storm: inactive Main slot still reports pending nudge"
        );
        assert!(
            !core.has_pending_context_nudge(),
            "N3 attention storm: inactive Main slot still reports pending context nudge"
        );
        // Re-pinning must clear any stale nudge left by the earlier unpin/nudge race.
        let _ = core.pin_slot(&main_slot);
        assert!(
            !core.has_pending_context_nudge(),
            "N3: fresh pin_slot failed to clear stale nudge from earlier unpin/nudge race"
        );
        core.unpin_slot(&main_slot);
        core.unregister(&main_slot);
    });
}
