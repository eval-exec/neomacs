//! Exact call-site guard for the buffer-switch seam (Option S r2/r3, lead
//! #21940/#21943/#22079).
//!
//! A Context changes its current buffer in one place,
//! `Context::select_current_buffer` (GNU `set_buffer_internal_2`,
//! src/buffer.c:2326-2395): the switch, the thread's buffer slot, and the
//! host mirrors of every variable bound locally in the buffer left or
//! entered. `BufferManagerMut` carries no production switch, so a split-borrow
//! helper cannot switch at all. The raw `BufferManager` switches stay
//! reachable through `Context::edit.buffers` (#844), so this guard pins every
//! production mention of them: the seam itself, and the resume seams that
//! switch before `resume_owner` republishes every host mirror. A mention is
//! any use of the name after `.` or `::`, so a method call, a path call
//! (`BufferManager::switch_current(&mut buffers, id)`) and a function
//! reference (`.map(BufferManager::switch_current)`) all count. The private
//! writers under them, `switch_current_with_recording` and `set_current_id`,
//! are pinned by exact count in `buffer.rs`, so a new public wrapper around
//! them fails here too. A new raw use fails; route it through
//! `select_current_buffer` (or one of its wrappers) instead.
//!
//! Scope: the production source roots (`neovm-core` and the lower crates)
//! plus the other crates that can reach `Context::edit`: `neomacs`,
//! `neomacs-layout-engine`, `neovm-worker` and `neomacs-renderer-wgpu`.

use std::collections::BTreeMap;
use std::path::Path;

use super::super::architecture_production_source_roots::{crates_dir, production_source_files};
use super::{code_only, test_gated_ranges};

/// The raw switches of `BufferManager` (and its `set_current` alias).
const RAW_SWITCHES: [&str; 4] = [
    "switch_current",
    "switch_current_unrecorded",
    "switch_current_as",
    "set_current",
];

/// The private writers of the current buffer, which only `buffer.rs` uses.
const PRIVATE_WRITERS: [&str; 2] = ["switch_current_with_recording", "set_current_id"];

/// Crates outside the production roots that still reach `Context::edit`.
const EXTRA_ROOTS: [&str; 4] = [
    "neomacs",
    "neomacs-layout-engine",
    "neovm-worker",
    "neomacs-renderer-wgpu",
];

/// Every allowed production mention: workspace-relative path, name, count.
const ALLOWED: [(&str, &str, usize); 8] = [
    // The seam.
    (
        "neovm-eval/src/emacs_core/runtime/eval/gc_pacing.rs",
        "switch_current_as",
        1,
    ),
    // Resume seams: a Green owner coming back to a moved buffer, a serial
    // owner reattaching, and owner admission before the owner state exists.
    // Each republishes all host mirrors (`resume_owner`) before Lisp runs.
    (
        "neovm-eval/src/emacs_core/runtime/eval/green/switch.rs",
        "switch_current_unrecorded",
        1,
    ),
    (
        "neovm-eval/src/emacs_core/runtime/eval/parallel_entry/serial_detach.rs",
        "switch_current_unrecorded",
        1,
    ),
    (
        "neovm-eval/src/emacs_core/runtime/eval/parallel_entry/live_admission.rs",
        "switch_current_unrecorded",
        1,
    ),
    // `BufferManagerMut::adopt_current_buffer`: only from no current buffer
    // or to the buffer already current, so no local binding swaps.
    ("neovm-edit/src/buffer/manager_view.rs", "switch_current", 1),
    // The manager's own entry points and the `set_current` alias body.
    ("neovm-edit/src/buffer/buffer.rs", "switch_current", 1),
    (
        "neovm-edit/src/buffer/buffer.rs",
        "switch_current_with_recording",
        3,
    ),
    // `set_current_id` sites: construction from parts, clone, restore from
    // World parts, swap-text (same id, two), clearing a dead current, the
    // switch itself, the two kill retirements to None, and dump restore.
    ("neovm-edit/src/buffer/buffer.rs", "set_current_id", 10),
];

/// Whole-identifier uses of NAMES after `.` or `::` in CODE (comments and
/// strings already stripped), outside test-gated items, skipping a
/// declaration (`fn name`). Returns the count per name.
fn mentions(code: &str, names: &[&str]) -> BTreeMap<String, usize> {
    let gated = test_gated_ranges(code);
    let bytes = code.as_bytes();
    let is_ident = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let mut counts = BTreeMap::new();
    let mut at = 0;
    while at < bytes.len() {
        if !is_ident(bytes[at]) || (at > 0 && is_ident(bytes[at - 1])) {
            at += 1;
            continue;
        }
        let start = at;
        while at < bytes.len() && is_ident(bytes[at]) {
            at += 1;
        }
        let word = &code[start..at];
        if !names.contains(&word) {
            continue;
        }
        let before = code[..start].trim_end();
        let qualified = before.ends_with('.') || before.ends_with("::");
        if !qualified || gated.iter().any(|&(lo, hi)| lo <= start && start <= hi) {
            continue;
        }
        *counts.entry(word.to_owned()).or_insert(0) += 1;
    }
    counts
}

fn is_test_file(relative: &str) -> bool {
    relative.split('/').any(|part| part == "tests")
        || relative
            .rsplit('/')
            .next()
            .is_some_and(|name| name.starts_with("test_") || name.ends_with("_test.rs"))
}

fn collect_extra(root: &Path, dir: &Path, out: &mut Vec<(String, std::path::PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_extra(root, &path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let relative = path
                .strip_prefix(root)
                .expect("under its root")
                .to_string_lossy()
                .replace('\\', "/");
            out.push((relative, path));
        }
    }
}

/// Every production file this guard scans: workspace-relative path, file.
fn scanned_files() -> Vec<(String, std::path::PathBuf)> {
    let mut files: Vec<(String, std::path::PathBuf)> = production_source_files()
        .into_iter()
        .filter(|file| !file.is_test_path() && !file.relative.ends_with("_test.rs"))
        .map(|file| (file.workspace_relative(), file.path))
        .collect();
    let crates = crates_dir();
    for name in EXTRA_ROOTS {
        let src = crates.join(name).join("src");
        assert!(src.is_dir(), "{name}/src is missing");
        let mut extra = Vec::new();
        collect_extra(&src, &src, &mut extra);
        files.extend(
            extra
                .into_iter()
                .filter(|(relative, _)| !is_test_file(relative))
                .map(|(relative, path)| (format!("{name}/src/{relative}"), path)),
        );
    }
    files
}

#[test]
fn every_raw_buffer_switch_is_a_pinned_seam() {
    let names: Vec<&str> = RAW_SWITCHES
        .iter()
        .chain(PRIVATE_WRITERS.iter())
        .copied()
        .collect();
    let mut found: Vec<(String, String, usize)> = Vec::new();
    for (relative, path) in scanned_files() {
        let Ok(source) = std::fs::read_to_string(&path) else {
            continue;
        };
        for (name, count) in mentions(&code_only(&source), &names) {
            found.push((relative.clone(), name, count));
        }
    }
    let mut unexpected = Vec::new();
    for (path, name, count) in &found {
        let allowed = ALLOWED
            .iter()
            .find(|(p, n, _)| p == path && n == name)
            .map_or(0, |(_, _, c)| *c);
        if *count != allowed {
            unexpected.push(format!("{path}: {count} x {name} (allowed {allowed})"));
        }
    }
    for (path, name, count) in ALLOWED {
        if !found.iter().any(|(p, n, _)| p == path && n == name) {
            unexpected.push(format!("{path}: 0 x {name} (allowed {count}; stale entry)"));
        }
    }
    assert!(
        unexpected.is_empty(),
        "raw buffer switches outside the pinned seams; route them through \
         Context::select_current_buffer:\n{}",
        unexpected.join("\n")
    );
}

/// Negative control: the scanner finds every spelling the guard is for, and
/// skips what it must skip, so a green guard is not an empty scan.
#[test]
fn the_buffer_switch_guard_scanner_sees_every_spelling() {
    let source = r#"
        fn ok(buffers: &mut BufferManager, id: BufferId) {
            buffers.switch_current(id);
            BufferManager::switch_current_unrecorded(buffers, id);
            let _ = [id].map(|id| BufferManager::switch_current_as(buffers, id, r));
            let f = BufferManager::set_current;
            self.switch_current_with_recording(id, true);
            buffers
                .set_current_id(None);
        }
        // buffers.switch_current(id) in a comment is not code.
        fn switch_current(&mut self) {}
        fn not_a_switch(x: Foo) { x.switch_current_for_test(1); switch_current(); }
        #[cfg(test)]
        mod tests {
            fn gated(b: &mut BufferManager) { b.switch_current(1); }
        }
    "#;
    let names: Vec<&str> = RAW_SWITCHES
        .iter()
        .chain(PRIVATE_WRITERS.iter())
        .copied()
        .collect();
    let counts = mentions(&code_only(source), &names);
    let expected: BTreeMap<String, usize> = [
        ("set_current", 1),
        ("set_current_id", 1),
        ("switch_current", 1),
        ("switch_current_as", 1),
        ("switch_current_unrecorded", 1),
        ("switch_current_with_recording", 1),
    ]
    .into_iter()
    .map(|(name, count)| (name.to_owned(), count))
    .collect();
    assert_eq!(counts, expected);
    // Every extra root is really scanned.
    let scanned = scanned_files();
    for name in EXTRA_ROOTS {
        assert!(
            scanned
                .iter()
                .any(|(relative, _)| relative.starts_with(&format!("{name}/src/"))),
            "{name} is scanned"
        );
    }
}
