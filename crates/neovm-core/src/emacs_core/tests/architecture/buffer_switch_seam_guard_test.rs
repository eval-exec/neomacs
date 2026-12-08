//! Exact call-site guard for the buffer-switch seam (Option S r2, lead
//! #21940/#21943).
//!
//! A Context changes its current buffer in one place,
//! `Context::select_current_buffer` (GNU `set_buffer_internal_2`,
//! src/buffer.c:2326-2395): the switch, the thread's buffer slot, and the
//! host mirrors of every variable bound locally in the buffer left or
//! entered. `BufferManagerMut` carries no production switch, so a split-borrow
//! helper cannot switch at all. The raw `BufferManager` switches stay
//! reachable through `Context::edit.buffers` (#844), so this guard pins
//! every production call of them: the seam itself, and the resume seams
//! that switch before `resume_owner` republishes every host mirror. A new
//! raw call fails here; route it through `select_current_buffer` (or one of
//! its wrappers) instead.
//!
//! Scope: the production source roots (`neovm-core` and the lower crates).
//! The `neomacs` binary crate is not a root; its startup switch uses the
//! seam.

use super::super::architecture_production_source_roots::production_source_files;
use super::{code_only, find_all, test_gated_ranges};

/// The raw switches of `BufferManager` (and its `set_current` alias).
const RAW_SWITCHES: [&str; 4] = [
    ".switch_current(",
    ".switch_current_unrecorded(",
    ".switch_current_as(",
    ".set_current(",
];

/// Every allowed production call: workspace-relative path, needle, count.
const ALLOWED: [(&str, &str, usize); 6] = [
    // The seam.
    (
        "neovm-eval/src/emacs_core/runtime/eval/gc_pacing.rs",
        ".switch_current_as(",
        1,
    ),
    // Resume seams: a Green owner coming back to a moved buffer, a serial
    // owner reattaching, and owner admission before the owner state exists.
    // Each republishes all host mirrors (`resume_owner`) before Lisp runs.
    (
        "neovm-eval/src/emacs_core/runtime/eval/green/switch.rs",
        ".switch_current_unrecorded(",
        1,
    ),
    (
        "neovm-eval/src/emacs_core/runtime/eval/parallel_entry/serial_detach.rs",
        ".switch_current_unrecorded(",
        1,
    ),
    (
        "neovm-eval/src/emacs_core/runtime/eval/parallel_entry/live_admission.rs",
        ".switch_current_unrecorded(",
        1,
    ),
    // `BufferManagerMut::adopt_current_buffer`: only from no current buffer
    // or to the buffer already current, so no local binding swaps.
    (
        "neovm-edit/src/buffer/manager_view.rs",
        ".switch_current(",
        1,
    ),
    // The `set_current` alias body.
    ("neovm-edit/src/buffer/buffer.rs", ".switch_current(", 1),
];

#[test]
fn every_raw_buffer_switch_is_a_pinned_seam() {
    let mut found: Vec<(String, &str, usize)> = Vec::new();
    for file in production_source_files() {
        // Test trees, `test_*` modules, and `*_test.rs` modules (declared
        // under `#[cfg(test)]` in their parent, which this per-file scan
        // does not see) are not production.
        if file.is_test_path() || file.relative.ends_with("_test.rs") {
            continue;
        }
        let relative = file.workspace_relative();
        let Ok(source) = std::fs::read_to_string(&file.path) else {
            continue;
        };
        let code = code_only(&source);
        let gated = test_gated_ranges(&code);
        for needle in RAW_SWITCHES {
            let count = find_all(&code, needle)
                .into_iter()
                // The leading `.` and the trailing `(` delimit the method
                // name, so a longer name never matches a needle.
                .filter(|&offset| {
                    !gated
                        .iter()
                        .any(|&(start, end)| start <= offset && offset <= end)
                })
                .count();
            if count > 0 {
                found.push((relative.clone(), needle, count));
            }
        }
    }
    let mut unexpected = Vec::new();
    for (path, needle, count) in &found {
        let allowed = ALLOWED
            .iter()
            .find(|(p, n, _)| p == path && n == needle)
            .map_or(0, |(_, _, c)| *c);
        if *count != allowed {
            unexpected.push(format!("{path}: {count} x {needle} (allowed {allowed})"));
        }
    }
    for (path, needle, count) in ALLOWED {
        if !found.iter().any(|(p, n, _)| p == path && *n == needle) {
            unexpected.push(format!(
                "{path}: 0 x {needle} (allowed {count}; stale entry)"
            ));
        }
    }
    assert!(
        unexpected.is_empty(),
        "raw buffer switches outside the pinned seams; route them through \
         Context::select_current_buffer:\n{}",
        unexpected.join("\n")
    );
}
