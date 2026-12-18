#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! OS kernel file-lock serialization for `neovm-core`'s `trybuild` contract
//! runners.
//!
//! `trybuild 1.0.121` (`src/flock.rs:89-136`) coordinates concurrent contract
//! binaries via a 1.5-second mtime-busted `set_len(0)` spinlock and deletes
//! `.lock` on drop. Under `nextest` parallelism on low-vCPU runners (e.g.
//! 3-vCPU macOS CI runners), starving `trybuild-flock`'s heartbeat thread for
//! >1.5s lets waiting processes bust `.lock` and overwrite
//! `target/tests/trybuild/neovm-core/Cargo.toml` underneath each other.
//!
//! [`with_cases`] wraps [`trybuild::TestCases`] in both an intra-process
//! [`std::sync::Mutex`] (for multi-test contract binaries) and a real OS kernel
//! exclusive file lock ([`std::fs::File::lock`]: `flock(2)` on Unix,
//! `LockFileEx` on Windows) on `<target_dir>/tests/trybuild/neovm-core-os.lock`.
//! The lockfile is never unlinked (preserving inode identity across processes),
//! and `TestCases::drop` (which executes `cargo check`) always finishes before
//! the OS lock is released.

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

static IN_PROCESS_LOCK: Mutex<()> = Mutex::new(());

struct OsTrybuildGuard {
    _file: File,
    _in_process: MutexGuard<'static, ()>,
}

fn resolve_target_dir() -> PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .unwrap_or(manifest_dir);

    if let Some(raw) = std::env::var_os("CARGO_TARGET_DIR") {
        let p = PathBuf::from(raw);
        if p.is_absolute() {
            return p;
        }
        return workspace_root.join(p);
    }

    if let Ok(exe) = std::env::current_exe() {
        // Test binaries live at `<target_dir>/<profile>/deps/<bin>` (or
        // `<target_dir>/<target-triple>/<profile>/deps/<bin>`). Walking up
        // from `deps` to `<target_dir>` matches `trybuild`'s shared directory.
        for ancestor in exe.ancestors() {
            if ancestor.file_name().and_then(|n| n.to_str()) == Some("deps")
                && let Some(profile_dir) = ancestor.parent()
                && let Some(candidate) = profile_dir.parent()
            {
                return candidate.to_path_buf();
            }
        }
    }

    workspace_root.join("target")
}

fn acquire_os_lock() -> OsTrybuildGuard {
    let in_process = IN_PROCESS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let lock_dir = resolve_target_dir().join("tests").join("trybuild");
    fs::create_dir_all(&lock_dir).unwrap_or_else(|err| {
        panic!(
            "failed to create trybuild lock directory {}: {err}",
            lock_dir.display()
        )
    });
    let lock_path = lock_dir.join("neovm-core-os.lock");
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap_or_else(|err| {
            panic!(
                "failed to open trybuild OS lock file {}: {err}",
                lock_path.display()
            )
        });
    file.lock().unwrap_or_else(|err| {
        panic!(
            "failed to acquire trybuild OS kernel lock {}: {err}",
            lock_path.display()
        )
    });
    OsTrybuildGuard {
        _file: file,
        _in_process: in_process,
    }
}

/// Run `f` with a [`trybuild::TestCases`] serialized by a real OS kernel file
/// lock held until AFTER `TestCases::drop()` completes `cargo check`.
pub fn with_cases(f: impl FnOnce(&trybuild::TestCases)) {
    let _guard = acquire_os_lock();
    let cases = trybuild::TestCases::new();
    f(&cases);
    drop(cases);
}
