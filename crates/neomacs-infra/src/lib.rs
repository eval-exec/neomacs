//! Shared test environment infrastructure for the neomacs test suites.
//!
//! The crate owns everything a test *mounts* that is not the code under
//! test:
//!
//! * [`config_env`] — GNU-bootstrapped, sealed, read-only editor
//!   configuration fixtures (Doom today, Spacemacs next) that suites
//!   mount per session;
//! * [`display`] — the deterministic, isolated display sessions
//!   (loopback-TCP Xvfb, weston-headless, sway) those suites run their
//!   scenarios on;
//! * [`runtime_image`] — the editor's bootstrap runtime image, provisioned
//!   on demand beside the editor binary and shared by every test process
//!   that boots a real daemon;
//! * [`workspace_root`] — the runtime-resolved workspace identity that
//!   archive-shipped binaries must use.
//!
//! The one test for whether something belongs here: is it environment a
//! test mounts, or assertion logic?  Assertion logic stays in the suite.

pub mod config_env;
pub mod display;
pub mod generated_images;
pub mod image_fixtures;
pub mod inventory;
pub mod packages;
pub mod pinned;
pub mod runtime_image;
pub mod tools;

pub use config_env::{
    ConfigEnvironment, DoomEnvironment, DoomSource, SpacemacsEnvironment, SpacemacsSource,
};

use std::path::PathBuf;

/// Whether a spawned child's address space can be capped with `RLIMIT_AS`.
///
/// Linux enforces `RLIMIT_AS`.  Darwin defines the resource but rejects every
/// finite value with EINVAL (measured on macOS 27: `bash -c 'ulimit -v 512000'`
/// fails, and only `unlimited` is accepted), so a `pre_exec`
/// `setrlimit (RLIMIT_AS)` aborts the spawn before `exec` and turns every
/// oracle run into "Invalid argument (os error 22)".  Harnesses that limit a
/// spawned GNU or Neomacs must ask this instead of applying the cap on every
/// Unix host.
pub const ADDRESS_SPACE_LIMIT_SUPPORTED: bool = !cfg!(target_os = "macos");

/// The workspace root baked in at compile time.
///
/// This is the **build** machine's path — for binaries shipped through
/// `cargo nextest archive`, wrong on every other runner.  Only
/// [`workspace_root`] should read it; call sites never choose it directly.
pub fn cargo_workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_WORKSPACE_DIR"))
}

/// The workspace root nextest exports at runtime: the live workspace on
/// the machine *running* the test, already adjusted by
/// `--workspace-remap`.  `None` outside nextest (`cargo test`, plain
/// `cargo run`).
pub fn nextest_workspace_root() -> Option<PathBuf> {
    std::env::var_os("NEXTEST_WORKSPACE_ROOT").map(PathBuf::from)
}

/// The workspace root of the machine *running* the test: nextest's
/// runtime value when present, the compile-time constant otherwise.
///
/// One archive job landing on a runner pool with a different home
/// (`/home/ubuntu` vs `/home/runner`) turned every downstream artifact
/// write into EACCES and wiped out a whole CI run — which is why this
/// fallback order lives here, once, instead of at each call site.
pub fn workspace_root() -> PathBuf {
    nextest_workspace_root().unwrap_or_else(cargo_workspace_root)
}

/// Root of the prepared-artifact caches the package suites build up.
///
/// Package sources, prepared install trees, tool runtimes: every byte under
/// here is derived from a pin and can be rebuilt, so it lives with the rest of
/// the build output instead of in the source tree.  `cargo clean` removes it,
/// which is the reset gesture for a suite that has gone strange.
///
/// `CARGO_TARGET_DIR` is honored first, so a workspace that relocates its
/// target directory keeps its caches with it.
pub fn melpa_cache_root() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root().join("target"))
        .join("melpa")
}

/// The invoking crate's root directory, resolved on the machine *running*
/// the code.
///
/// `env!("CARGO_MANIFEST_DIR")` is the build machine's absolute path, and an
/// archive-shipped test binary runs where that path does not exist (nextest
/// `--workspace-remap`).  The compile-time manifest directory is folded into
/// its workspace-relative path and joined onto [`workspace_root`], so a test
/// in one crate can read another crate's fixtures without depending on the
/// running process's own `CARGO_MANIFEST_DIR`.
#[macro_export]
macro_rules! crate_root {
    () => {{
        let compiled = ::std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        match compiled.strip_prefix($crate::cargo_workspace_root()) {
            Ok(relative) => $crate::workspace_root().join(relative),
            Err(_) => compiled.to_path_buf(),
        }
    }};
}
