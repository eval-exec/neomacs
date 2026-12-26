//! Shared binary resolution and probe harness for out-of-process CLI, daemon,
//! signal, and launcher integration tests.
//!
//! All tests in this crate resolve `neomacs` and its sibling companion binaries
//! (`neomacsclient`, `runneomacs`, `cmdproxy`) through `neomacs_test_env`
//! (`NEOMACS_BIN`, defaulting to `<workspace_root>/target/release/neomacs[.exe]`)
//! rather than Cargo's compile-time `CARGO_BIN_EXE_*` variables. That keeps
//! `crates/neomacs` free of `[[test]]` targets so running
//! `cargo nextest run --workspace` never rebuilds or overwrites the stamped
//! release binary produced by `cargo xtask fresh-build`.

pub mod probes;

use std::path::PathBuf;

use neomacs_test_env::{CompanionBinary, NEOMACS_BIN_ENV};

/// Resolve the under-test `neomacs` executable and verify it exists on disk.
pub fn neomacs_binary() -> PathBuf {
    let path = neomacs_test_env::neomacs_binary_path(neomacs_infra::workspace_root());
    assert!(
        path.is_file(),
        "missing neomacs binary at {}; build it with \
         `cargo xtask fresh-build --release` or set {NEOMACS_BIN_ENV}",
        path.display(),
    );
    path
}

/// Resolve a sibling companion executable (`neomacsclient`, `runneomacs`,
/// `cmdproxy`) beside the under-test `neomacs` binary and verify it exists on
/// disk.
pub fn companion_binary(binary: CompanionBinary) -> PathBuf {
    let path =
        neomacs_test_env::neomacs_companion_binary_path(neomacs_infra::workspace_root(), binary);
    assert!(
        path.is_file(),
        "missing companion binary `{binary}` at {}; build it alongside neomacs \
         (for example `cargo xtask fresh-build --release`, or `cargo build -p neomacs \
         --bin neomacs --bin {}`) or set {NEOMACS_BIN_ENV}",
        path.display(),
        binary.binary_name(),
    );
    path
}

/// Resolve the sibling `neomacsclient` executable paired with [`neomacs_binary`].
pub fn neomacsclient_binary() -> PathBuf {
    companion_binary(CompanionBinary::NeomacsClient)
}

/// Resolve the sibling `runneomacs` launcher executable paired with
/// [`neomacs_binary`].
pub fn runneomacs_binary() -> PathBuf {
    companion_binary(CompanionBinary::RunNeomacs)
}
