#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! Architecture guard for `neovm-core`'s `trybuild` compile-fail contract runners.
//!
//! `trybuild 1.0.121` (`src/flock.rs:89-136`) coordinates concurrent contract
//! processes using a 1.5-second mtime-busted `set_len(0)` spinlock rather than
//! an OS kernel file lock. Under 24-way `nextest` parallelism on low-vCPU
//! runners (such as 3-vCPU macOS CI runners), starving the `trybuild-flock`
//! heartbeat thread for >1.5s lets waiting contract processes bust `.lock`,
//! overwrite `target/tests/trybuild/neovm-core/Cargo.toml` with another runner's
//! `trybuildNNN` bin list, and cross-contaminate compile-fail/pass outcomes.
//!
//! Every `neovm-core` `trybuild` runner therefore MUST enter through
//! `tests/thread_safety_ui/support/trybuild_lock.rs::with_cases`, which holds a
//! real OS kernel exclusive lock (`std::fs::File::lock`, `flock(2)` on Unix /
//! `LockFileEx` on Windows) around `trybuild::TestCases` until after its `Drop`
//! implementation finishes `cargo check`.

use std::fs::{self, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

fn collect_neovm_core_contract_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).expect("read tests dir");
    for entry in entries {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            // Skip isolated sub-crates that carry their own Cargo.toml and
            // target/tests/trybuild directory (e.g. `nmjit-type-contracts`).
            if path.join("Cargo.toml").exists() {
                continue;
            }
            collect_neovm_core_contract_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

#[test]
fn all_neovm_core_trybuild_drivers_use_os_kernel_lock() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let tests_dir = manifest.join("tests");
    let lock_helper = tests_dir.join("thread_safety_ui/support/trybuild_lock.rs");
    assert!(
        lock_helper.exists(),
        "missing shared OS trybuild lock helper at {}",
        lock_helper.display()
    );

    let mut files = Vec::new();
    collect_neovm_core_contract_rs_files(&tests_dir, &mut files);
    files.sort();

    let mut direct_callers = Vec::new();
    for path in files {
        if path == lock_helper {
            continue;
        }
        let source = fs::read_to_string(&path).expect("read contract test source");
        for (idx, line) in source.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") {
                continue;
            }
            if trimmed.contains("trybuild::TestCases::new(") {
                direct_callers.push(format!("{}:{}", path.display(), idx + 1));
            }
        }
    }

    assert!(
        direct_callers.is_empty(),
        "neovm-core trybuild drivers must use trybuild_lock::with_cases instead of direct trybuild::TestCases::new(): {direct_callers:#?}"
    );
}

#[test]
fn os_file_lock_holds_past_trybuild_stale_threshold_without_busting() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "os_file_lock_holds_past_trybuild_stale_threshold_without_bus",
    )
    .expect("create owned test scratch");
    let lock_path = scratch.path().to_path_buf().join(format!(
        "neovm-trybuild-os-lock-test-{}-{:?}.lock",
        std::process::id(),
        std::thread::current().id()
    ));

    let holder = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .expect("open lock file (holder)");
    holder.lock().expect("acquire OS exclusive lock");

    let probe = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .expect("open lock file (probe)");
    assert!(
        matches!(probe.try_lock(), Err(TryLockError::WouldBlock)),
        "separate open file description must immediately observe WouldBlock while locked"
    );

    // Hold strictly longer than trybuild 1.0.121's 1.5s stale-lock busting
    // threshold (`flock.rs:117`) without touching mtime; a real kernel lock
    // must NOT be busted.
    let barrier = Arc::new(Barrier::new(2));
    let waiter_barrier = Arc::clone(&barrier);
    let waiter_path = lock_path.clone();
    let waiter = std::thread::spawn(move || {
        let waiter_file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&waiter_path)
            .expect("open lock file (waiter)");
        waiter_barrier.wait();
        let t0 = Instant::now();
        waiter_file.lock().expect("acquire OS lock after release");
        t0.elapsed()
    });

    barrier.wait();
    std::thread::sleep(Duration::from_millis(1650));
    assert!(
        matches!(probe.try_lock(), Err(TryLockError::WouldBlock)),
        "OS kernel lock must stay held past trybuild's 1.5s stale threshold"
    );
    drop(holder);

    let waited = waiter.join().expect("waiter thread joined");
    assert!(
        waited >= Duration::from_millis(1500),
        "waiter must block for full hold duration past 1.5s, waited {waited:?}"
    );

    let _ = fs::remove_file(&lock_path);
}
