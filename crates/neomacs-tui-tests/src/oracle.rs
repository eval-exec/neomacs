//! Checked GNU oracle resolution and Neomacs runtime attestation for TUI tests.
//!
//! GNU identity, recipe profile and canonical Lisp checks belong to the shared
//! resolver. TUI comparisons use that same explicit executable as GUI tests.
//! The Neomacs checks below additionally require its matching final image and
//! the fresh-build stamp for the runtime Lisp tree.

use std::path::{Path, PathBuf};

/// Canonical environment for the Neomacs runtime identity probe.
/// Its temporary directories live as long as the process.
fn tui_probe_environment() -> &'static neomacs_test_env::CanonicalEnvironment {
    static ENVIRONMENT: std::sync::OnceLock<neomacs_test_env::CanonicalEnvironment> =
        std::sync::OnceLock::new();
    ENVIRONMENT.get_or_init(|| {
        let home = neomacs_test_env::bounded_temp_base()
            .join(format!("tui-oracle-home-{}", std::process::id()));
        let tmp = neomacs_test_env::bounded_temp_base()
            .join(format!("tui-oracle-tmp-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap_or_else(|error| {
            panic!(
                "create canonical TUI probe HOME {}: {error}",
                home.display()
            )
        });
        std::fs::create_dir_all(&tmp).unwrap_or_else(|error| {
            panic!(
                "create canonical TUI probe TMPDIR {}: {error}",
                tmp.display()
            )
        });
        neomacs_test_env::CanonicalEnvironment::new(
            neomacs_test_env::CanonicalProfile::Tui,
            home,
            tmp,
            super::workspace_root(),
        )
        .unwrap_or_else(|error| panic!("canonical TUI probe environment: {error}"))
    })
}

/// The shared checked GNU executable for an always-live TUI comparison.
pub fn gnu_oracle_program() -> PathBuf {
    neomacs_test_oracle::gnu::gnu_oracle().executable_path()
}

/// The shared GNU identity for gate log headers.
pub fn gnu_oracle_stamp() -> String {
    neomacs_test_oracle::gnu::gnu_oracle().stamp()
}

/// Refuse a Neomacs binary that would boot by sourcing the Lisp tree.
///
/// `pdumper-stats` is non-nil only when the shipped dump was found and its
/// fingerprint matched; a missing or mismatched dump silently falls back to a
/// source bootstrap, which is a different startup state and not what a TUI
/// oracle comparison may measure.
///
/// # Panics
///
/// When the binary cannot run or does not report a loaded pdump.
pub fn assert_neomacs_dumped_runtime(program: &Path) {
    let output = tui_probe_environment()
        .command(program)
        .args([
            "--batch",
            "--no-build-details",
            "--eval",
            "(princ (if (pdumper-stats) \"NEOMACS-PDUMPED\" \"NEOMACS-SOURCE-BOOTSTRAP\"))",
        ])
        .output()
        .unwrap_or_else(|error| {
            panic!(
                "could not run the Neomacs binary {} to check its pdump: \
                 {error}\nSet NEOMACS_TUI_NEOMACS_BIN to a runtime produced by \
                 cargo xtask fresh-build --profile release-fast.",
                program.display()
            )
        });
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.success() && stdout.contains("NEOMACS-PDUMPED") {
        assert_fresh_build_stamp(program);
        return;
    }
    let tail = |text: &str| {
        let mut lines: Vec<&str> = text.lines().rev().take(8).collect();
        lines.reverse();
        lines.join("\n")
    };
    panic!(
        "the Neomacs binary {} did not boot from its matching pdump \
         (status {:?}); it would source-bootstrap the Lisp tree instead.\n\
         A source bootstrap runs with `purify-flag` nil, so dumped-state \
         observables differ from the shipped runtime (lazy doc references \
         become absolute paths, preloaded dump state is absent) and the TUI \
         oracle would compare the bootstrap, not the product.\n\
         Point NEOMACS_TUI_NEOMACS_BIN at a runtime produced by \
         cargo xtask fresh-build --profile release-fast (binary plus its pdump).\n\
         stdout tail:\n{}\nstderr tail:\n{}",
        program.display(),
        output.status.code(),
        tail(&stdout),
        tail(&stderr)
    );
}

/// Refuse an editor whose binary and Lisp tree did not come from the same
/// `cargo xtask fresh-build` run.
///
/// Same attestation as the Elisp oracle harness
/// (`neomacs_test_env::fresh_build_stamp`): the binary's SHA-256 and the
/// generated-Lisp manifest must match the stamp beside the binary, and every
/// preloaded `.el` from `loadup.el` must have its `.elc`.  A pdumped binary
/// over a tree whose bytecode was deleted still boots, but it loads sources
/// and the comparison measures the bootstrap.  One full check runs per nextest
/// run; later test processes reuse the cached verdict.
///
/// `NEOVM_SKIP_FRESH_BUILD_STAMP=<non-empty>` is the documented override and
/// its value is echoed by the verifier.
fn assert_fresh_build_stamp(program: &Path) {
    static ATTESTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    ATTESTED.get_or_init(|| {
        // The Lisp tree under test is the runtime root's, not necessarily the
        // workspace's: a staged install or an out-of-tree runtime is selected
        // with NEOMACS_RUNTIME_ROOT, and the spawned editor reads that tree.
        let runtime_root = std::env::var_os("NEOMACS_RUNTIME_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(crate::workspace_root);
        let lisp_root = runtime_root.join("lisp");
        match neomacs_test_env::fresh_build_stamp::verify(program, &lisp_root) {
            Ok(neomacs_test_env::fresh_build_stamp::StampVerdict::Verified { .. }) => {}
            Ok(neomacs_test_env::fresh_build_stamp::StampVerdict::Overridden { .. }) => {}
            Err(message) => panic!("{message}"),
        }
    });
}
