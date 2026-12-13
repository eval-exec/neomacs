//! A stalled concurrent marker must not collapse several threshold crossings
//! into one completed cycle.
//!
//! GNU `maybe_garbage_collect` calls `garbage_collect` as soon as
//! `consing_until_gc` goes negative, and that collection finishes before the
//! mutator conses again (`src/alloc.c`). Each crossing therefore completes
//! one cycle. Neomacs marks concurrently, so this row holds the marker still
//! while the mutator crosses a fixed threshold 1, 2, 3, and 5 times. Before
//! the hold is released the completed count is the crossings already forced
//! to finish, and one mark is still in flight. Releasing the hold and
//! draining only that in-flight cycle must land on the same count GNU would
//! report, with the consing counter back under the threshold. Pumping until
//! the counter happens to catch up is not the assertion: a later cycle
//! started from leftover consing is an extra collection.

use crate::emacs_core::eval::Context;
use neovm_value::tagged::gc::{MarkPhase, MarkerFenceGuard};

/// One byte budget, distinct from a cycle count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ConsingBudget(usize);

impl ConsingBudget {
    fn bytes(self) -> usize {
        self.0
    }
}

/// How many times the mutator crossed the threshold while the marker was held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ThresholdCrossings(u32);

impl ThresholdCrossings {
    fn count(self) -> u32 {
        self.0
    }

    /// Cycles GNU has finished after this many synchronous collections.
    fn gnu_completed(self) -> u64 {
        u64::from(self.0)
    }

    /// Cycles finished while the newest mark is still held.
    fn completed_before_release(self) -> u64 {
        u64::from(self.0.saturating_sub(1))
    }
}

const BUDGET: ConsingBudget = ConsingBudget(256 * 1024);

/// The fields are the failure report. `Debug` prints them; the success path
/// does not read them.
#[derive(Debug)]
#[allow(dead_code)]
enum RowFailure {
    Threshold {
        heap: usize,
    },
    Park {
        crossings: u32,
        step: u32,
        completed: u64,
        wanted: u64,
        bytes: usize,
        threshold: usize,
        phase: MarkPhase,
    },
    ExtraCycle {
        crossings: u32,
        completed: u64,
        target: u64,
    },
    AfterRelease {
        crossings: u32,
        completed: u64,
        wanted: u64,
        bytes: usize,
        threshold: usize,
        phase: MarkPhase,
    },
}

fn fresh_context() -> Context {
    // The heap constructor reads these once. Zero minor cap: every due cycle
    // is a major, so a minor cannot absorb a crossing without bumping gcs-done.
    unsafe {
        std::env::set_var("NEOVM_GC_MAJOR_MAX_MINORS", "0");
        std::env::set_var("NEOVM_GC_MAJOR_GROWTH_PERCENT", "1000000");
    }
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    ev.gc_stress = false;
    ev.with_gc_inhibited(|ev| {
        ev.eval_str("(setq gc-cons-percentage 0.0 gc-cons-threshold 262144 post-gc-hook nil)")
            .expect("fixed threshold, no percentage growth, no post-gc allocation");
    });
    ev.sync_gc_threshold_from_runtime_settings();
    // Bootstrap is stop-the-world. Later automatic cycles are concurrent.
    ev.gc_collect_exact();
    // SAFETY: this test owns the context and only clears the consing counter.
    unsafe { ev.tagged_heap_mut() }.reset_bytes_since_gc();
    ev
}

fn safe_point(ev: &mut Context) {
    ev.maybe_gc_and_quit().expect("GC safe point");
}

fn charge(ev: &mut Context, budget: ConsingBudget) {
    // SAFETY: this test owns the context. The charge is the consing counter
    // only; the following safe point is what starts or finishes a cycle.
    unsafe { ev.tagged_heap_mut() }.charge_consing_for_test(budget.bytes());
}

/// Drive safe points until `wanted` cycles have completed and a mark is in
/// flight, or until the collector stops making progress.
fn pump_until_mark_held(
    ev: &mut Context,
    crossings: ThresholdCrossings,
    step: u32,
    wanted: u64,
) -> Result<(), RowFailure> {
    let mut still = 0u32;
    for _ in 0..10_000 {
        let completed = ev.gc_count_for_test();
        let phase = ev.tagged_heap.mark_phase();
        if completed == wanted && matches!(phase, MarkPhase::ConcurrentRunning) {
            return Ok(());
        }
        if completed > wanted {
            return Err(RowFailure::ExtraCycle {
                crossings: crossings.count(),
                completed,
                target: wanted,
            });
        }
        let before = (completed, phase, ev.tagged_heap.bytes_since_gc());
        safe_point(ev);
        let after = (
            ev.gc_count_for_test(),
            ev.tagged_heap.mark_phase(),
            ev.tagged_heap.bytes_since_gc(),
        );
        if before == after {
            still += 1;
            if still >= 8 {
                return Err(RowFailure::Park {
                    crossings: crossings.count(),
                    step,
                    completed: after.0,
                    wanted,
                    bytes: after.2,
                    threshold: ev.tagged_heap.gc_threshold(),
                    phase: after.1,
                });
            }
            std::thread::yield_now();
        } else {
            still = 0;
        }
    }
    Err(RowFailure::Park {
        crossings: crossings.count(),
        step,
        completed: ev.gc_count_for_test(),
        wanted,
        bytes: ev.tagged_heap.bytes_since_gc(),
        threshold: ev.tagged_heap.gc_threshold(),
        phase: ev.tagged_heap.mark_phase(),
    })
}

fn drain_in_flight_cycle(
    ev: &mut Context,
    crossings: ThresholdCrossings,
) -> Result<(), RowFailure> {
    let target = ev.gc_count_for_test().saturating_add(1);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let completed = ev.gc_count_for_test();
        let phase = ev.tagged_heap.mark_phase();
        if completed == target && matches!(phase, MarkPhase::Idle) {
            return Ok(());
        }
        if completed > target {
            return Err(RowFailure::ExtraCycle {
                crossings: crossings.count(),
                completed,
                target,
            });
        }
        if std::time::Instant::now() > deadline {
            return Err(RowFailure::AfterRelease {
                crossings: crossings.count(),
                completed,
                wanted: target,
                bytes: ev.tagged_heap.bytes_since_gc(),
                threshold: ev.tagged_heap.gc_threshold(),
                phase,
            });
        }
        safe_point(ev);
        std::thread::yield_now();
    }
}

fn drive(crossings: ThresholdCrossings) -> Result<(), RowFailure> {
    let mut ev = fresh_context();
    let threshold = ev.tagged_heap.gc_threshold();
    if threshold != BUDGET.bytes() {
        return Err(RowFailure::Threshold { heap: threshold });
    }
    let baseline = ev.gc_count_for_test();
    let mut fence = MarkerFenceGuard::hold();
    for step in 1..=crossings.count() {
        charge(&mut ev, BUDGET);
        let wanted = baseline + ThresholdCrossings(step).completed_before_release();
        pump_until_mark_held(&mut ev, crossings, step, wanted)?;
    }
    let parked = ev.gc_count_for_test();
    if parked != baseline + crossings.completed_before_release()
        || !matches!(ev.tagged_heap.mark_phase(), MarkPhase::ConcurrentRunning)
    {
        return Err(RowFailure::Park {
            crossings: crossings.count(),
            step: crossings.count(),
            completed: parked.saturating_sub(baseline),
            wanted: crossings.completed_before_release(),
            bytes: ev.tagged_heap.bytes_since_gc(),
            threshold,
            phase: ev.tagged_heap.mark_phase(),
        });
    }
    fence.release();
    drain_in_flight_cycle(&mut ev, crossings)?;
    let completed = ev.gc_count_for_test().saturating_sub(baseline);
    let bytes = ev.tagged_heap.bytes_since_gc();
    let phase = ev.tagged_heap.mark_phase();
    if completed != crossings.gnu_completed() || bytes >= threshold {
        return Err(RowFailure::AfterRelease {
            crossings: crossings.count(),
            completed,
            wanted: crossings.gnu_completed(),
            bytes,
            threshold,
            phase,
        });
    }
    Ok(())
}

#[test]
fn fenced_marker_completed_cycles_equal_threshold_crossings() {
    let mut failures = Vec::new();
    for crossings in [1, 2, 3, 5] {
        let crossings = ThresholdCrossings(crossings);
        if let Err(failure) = drive(crossings) {
            failures.push(failure);
        }
    }
    assert!(
        failures.is_empty(),
        "fenced marker crossings did not match GNU's one collection per crossing: {failures:?}"
    );
}
