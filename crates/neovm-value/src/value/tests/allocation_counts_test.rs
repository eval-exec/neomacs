use super::*;
use std::sync::mpsc::{self, Sender};

// The publication counter is process-wide. Isolate exact deltas from other
// tests' trees and TLS destructors without imposing a lock on production code.
fn isolated(name: &str, body: impl FnOnce()) {
    const CHILD: &str = "NEOVM_INTERVAL_ACCOUNTING_TEST_CHILD";
    if std::env::var_os(CHILD).as_deref() == Some(std::ffi::OsStr::new(name)) {
        body();
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env(CHILD, name)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "isolated test failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "isolated test was not selected: {}",
        String::from_utf8_lossy(&output.stdout),
    );
}

fn published_retirements() -> u64 {
    u64::MAX - text_props::intervals_live_from(u64::MAX)
}

#[derive(Debug)]
pub(super) struct LateAllocationReport {
    carrier_destroyed: bool,
    distinct_symbols: bool,
    counts: [u64; MEMORY_USE_COUNT_LEN],
    saved_counts: [u64; MEMORY_USE_COUNT_LEN],
    pending: u64,
    direct_retirements: u64,
}

pub(super) struct LateAllocationDrop {
    report: Sender<LateAllocationReport>,
}

impl Drop for LateAllocationDrop {
    fn drop(&mut self) {
        let carrier_destroyed = THREAD_LOCAL_ALLOCATION_COUNTS.try_with(|_| ()).is_err();
        let before = published_retirements();
        // Both calls allocate a fresh symbol through alloc_symbol's real
        // add_wrapping path, even though the names are identical. This avoids
        // depending on teardown ordering of the separate intern-query cache.
        let first = crate::intern::make_uninterned_symbol("late-allocation-counts-test");
        let second = crate::intern::make_uninterned_symbol("late-allocation-counts-test");
        let counts = thread_local_allocation_counts();
        let mut saved_counts = [11; MEMORY_USE_COUNT_LEN];
        swap_world_state(&mut saved_counts);
        retire_intervals(3);
        let pending = pending_interval_retirements_for_test();
        let direct_retirements = published_retirements() - before;
        self.report
            .send(LateAllocationReport {
                carrier_destroyed,
                distinct_symbols: first != second,
                counts,
                saved_counts,
                pending,
                direct_retirements,
            })
            .unwrap();
    }
}

#[test]
fn allocation_counts_support_allocations_after_tls_teardown() {
    isolated(
        "value::allocation_counts_tests::allocation_counts_support_allocations_after_tls_teardown",
        || {
            let (sender, receiver) = mpsc::channel();
            std::thread::spawn(move || {
                // TLS destructors run in reverse initialization order. The
                // late destructor is armed first, then the accounting carrier.
                LATE_ALLOCATION_DROP.with(|slot| {
                    *slot.borrow_mut() = Some(LateAllocationDrop { report: sender });
                });
                add_wrapping(MemoryUseCountSlot::Intervals, 1);
            })
            .join()
            .unwrap();
            let report = receiver.recv().unwrap();
            assert!(report.carrier_destroyed, "{report:?}");
            assert!(report.distinct_symbols, "{report:?}");
            assert_eq!(report.counts, [0; MEMORY_USE_COUNT_LEN]);
            assert_eq!(report.saved_counts, [11; MEMORY_USE_COUNT_LEN]);
            assert_eq!(report.pending, 0);
            assert_eq!(report.direct_retirements, 3);
        },
    );
}

#[test]
fn interval_retirements_flush_on_tls_drop() {
    isolated(
        "value::allocation_counts_tests::interval_retirements_flush_on_tls_drop",
        || {
            let before = published_retirements();
            std::thread::spawn(|| {
                retire_intervals(17);
                assert_eq!(pending_interval_retirements_for_test(), 17);
            })
            .join()
            .unwrap();
            assert_eq!(published_retirements() - before, 17);
            flush_interval_retirements();
            assert_eq!(published_retirements() - before, 17);
        },
    );
}

#[test]
fn world_swap_flushes_interval_retirements_without_double_counting() {
    isolated(
        "value::allocation_counts_tests::world_swap_flushes_interval_retirements_without_double_counting",
        || {
            let before = published_retirements();
            std::thread::spawn(move || {
                add_wrapping(MemoryUseCountSlot::Symbols, 13);
                let original = thread_local_allocation_counts();
                retire_intervals(7);
                let mut saved = [0; MEMORY_USE_COUNT_LEN];
                swap_world_state(&mut saved);
                assert_eq!(saved, original);
                assert_eq!(thread_local_allocation_counts(), [0; MEMORY_USE_COUNT_LEN]);
                assert_eq!(pending_interval_retirements_for_test(), 0);
                assert_eq!(published_retirements() - before, 7);

                swap_world_state(&mut saved);
                assert_eq!(thread_local_allocation_counts(), original);
                assert_eq!(saved, [0; MEMORY_USE_COUNT_LEN]);
                assert_eq!(published_retirements() - before, 7);

                retire_intervals(5);
                swap_world_state(&mut saved);
                swap_world_state(&mut saved);
                assert_eq!(thread_local_allocation_counts(), original);
                assert_eq!(published_retirements() - before, 12);
            })
            .join()
            .unwrap();
            assert_eq!(published_retirements() - before, 12);
        },
    );
}
