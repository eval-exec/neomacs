//! Architecture tripwire enforcing one canonical Neomacs binary environment
//! variable (`NEOMACS_BIN`) across crates, CI workflows, scripts, and nextest
//! configuration.
//!
//! Harnesses previously read five different names for the same executable path,
//! which caused paired suites in the same test run to spawn different binaries
//! (e.g. `target/release-fast/neomacs` beside `target/release/neomacs`).  Every
//! harness now resolves through `neomacs_test_env::neomacs_binary_path`
//! (`NEOMACS_BIN`, defaulting to `<workspace_root>/target/release/neomacs[.exe]`).

use std::path::{Path, PathBuf};

/// Legacy binary-override variable names that were deleted when all harnesses
/// unified on `NEOMACS_BIN`.
///
/// Split with `concat!` so this guard file does not carry the raw identifiers.
const FORBIDDEN_LEGACY_VARS: &[&str] = &[
    concat!("NEOMACS_TUI_", "NEOMACS_BIN"),
    concat!("NEOVM_", "BINARY_PATH"),
    concat!("NEOMACS_GUI_", "TEST_BINARY"),
    concat!("NEOMACS_", "BINARY_PATH"),
    concat!("SOAK_", "BIN"),
];

const SCANNED_DIRS: &[&str] = &["crates", ".github", "scripts", ".config"];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crate lives at <repo>/crates/neomacs-test-env")
        .to_path_buf()
}

fn collect_checked_files(root: &Path, files: &mut Vec<PathBuf>) {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) => panic!("scan {}: {error}", root.display()),
    };
    for entry in entries {
        let path = entry.expect("read directory entry").path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if path.is_dir() {
            if matches!(name, "target" | ".git" | "tmp" | "node_modules") {
                continue;
            }
            collect_checked_files(&path, files);
        } else {
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            if matches!(ext, "rs" | "sh" | "py" | "yml" | "yaml" | "toml") {
                files.push(path);
            }
        }
    }
}

#[test]
fn no_legacy_neomacs_binary_env_vars_remain() {
    let root = repo_root();
    let mut files = Vec::new();
    for dir in SCANNED_DIRS {
        collect_checked_files(&root.join(dir), &mut files);
    }
    assert!(
        files.len() > 100,
        "expected >100 scanned files, found {}",
        files.len()
    );

    let mut violations = Vec::new();
    for file in &files {
        let relative = file
            .strip_prefix(&root)
            .expect("scanned file is inside the repository")
            .to_string_lossy()
            .replace('\\', "/");
        if relative == "crates/neomacs-test-env/src/binary_env_architecture_test.rs" {
            continue;
        }
        let Ok(source) = std::fs::read_to_string(file) else {
            continue;
        };
        for (index, line) in source.lines().enumerate() {
            for &legacy in FORBIDDEN_LEGACY_VARS {
                if line.contains(legacy) {
                    violations.push(format!(
                        "{}:{}: forbidden legacy binary env var `{legacy}` (use `NEOMACS_BIN` / `neomacs_test_env::neomacs_binary_path`)",
                        relative,
                        index + 1
                    ));
                }
            }
        }
    }

    assert!(
        violations.is_empty(),
        "legacy Neomacs binary env vars were reintroduced; use `{}` instead:\n{}",
        crate::NEOMACS_BIN_ENV,
        violations.join("\n")
    );
}
