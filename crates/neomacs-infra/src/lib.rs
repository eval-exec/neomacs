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

use std::path::{Path, PathBuf};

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
/// target directory keeps its caches with it. A relative one is taken from the
/// workspace root, since a test runs in its crate's directory.
pub fn melpa_cache_root() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into());
    workspace_root().join(target).join("melpa")
}

/// The outermost ancestor of `path` that carries a checkout marker.
///
/// The walk is lexical. Canonicalizing first would follow a
/// `<worktree>/target` symlink onto another volume and miss the checkout that
/// owns the link. Marker checks still use [`Path::exists`], which follows a
/// symlink at the marker itself, matching `file-exists-p` in the
/// auto-save-buffers-enhanced fixture.
///
/// The marker set and the "outermost wins" rule match the fixtures that read
/// a checkout out of the sandbox path: auto-save-buffers-enhanced walks the
/// whole ancestor chain and keeps the LAST `.git'/`.svn'/`.cvs' it sees
/// (`auto-save-buffers-enhanced.el:288-305`), not the nearest one
/// `locate-dominating-file` would return.
pub fn outermost_checkout_root(path: &Path) -> Option<PathBuf> {
    let mut directory = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()?.to_path_buf()
    };
    let mut outermost = None;
    loop {
        if [".git", ".svn", ".cvs"]
            .iter()
            .any(|marker| directory.join(marker).exists())
        {
            outermost = Some(directory.clone());
        }
        match directory.parent() {
            Some(parent) if parent != directory => directory = parent.to_path_buf(),
            _ => break,
        }
    }
    outermost
}

/// Resolved base directory for an ephemeral per-case MELPA sandbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckoutSandboxBase {
    /// Persistent MELPA cache root (`<target>/melpa`), used whenever the
    /// path from the workspace root to the cache crosses no symlink (or when
    /// the cache root is outside any checkout, so `require_checkout_root`
    /// still refuses an out-of-checkout `CARGO_TARGET_DIR`).
    CacheRoot(PathBuf),
    /// Physical checkout scratch directory (`<checkout>/tmp/melpa-sandboxes`),
    /// used when `<checkout>/target` (or a component below it) is a symlink.
    ///
    /// Keeping ephemeral per-test sandboxes off the symlink guarantees that
    /// POSIX `getcwd()`, `file-truename`, `git rev-parse --show-toplevel`,
    /// `project-root`, and logical `default-directory` agree byte-for-byte
    /// while persistent caches remain in [`melpa_cache_root`].
    PhysicalCheckoutScratch(PathBuf),
}

impl CheckoutSandboxBase {
    pub fn resolve(workspace: &Path, cache_root: &Path) -> Self {
        if outermost_checkout_root(cache_root).is_none() {
            return Self::CacheRoot(cache_root.to_path_buf());
        }
        let Ok(canonical_workspace) = std::fs::canonicalize(workspace) else {
            return Self::CacheRoot(cache_root.to_path_buf());
        };
        let mut existing = cache_root;
        while !existing.exists() {
            let Some(parent) = existing.parent() else {
                return Self::CacheRoot(cache_root.to_path_buf());
            };
            existing = parent;
        }
        let Ok(relative) = existing.strip_prefix(workspace) else {
            return Self::CacheRoot(cache_root.to_path_buf());
        };
        let Ok(canonical_existing) = std::fs::canonicalize(existing) else {
            return Self::CacheRoot(cache_root.to_path_buf());
        };
        let expected_canonical = canonical_workspace.join(relative);
        if canonical_existing != expected_canonical {
            let physical_root = strip_windows_verbatim_prefix(&canonical_workspace);
            Self::PhysicalCheckoutScratch(physical_root.join("tmp").join("melpa-sandboxes"))
        } else {
            Self::CacheRoot(cache_root.to_path_buf())
        }
    }

    pub fn path(&self) -> &Path {
        match self {
            Self::CacheRoot(path) | Self::PhysicalCheckoutScratch(path) => path,
        }
    }

    pub fn into_path_buf(self) -> PathBuf {
        match self {
            Self::CacheRoot(path) | Self::PhysicalCheckoutScratch(path) => path,
        }
    }
}

/// Base directory for a scenario's ephemeral case root.
///
/// Normally this returns [`melpa_cache_root`].  When `<worktree>/target` is a
/// symlink onto another volume, [`CheckoutSandboxBase::resolve`] keeps
/// persistent caches in [`melpa_cache_root`] while placing the short-lived
/// per-case sandboxes in `<checkout>/tmp/melpa-sandboxes` so POSIX `getcwd()`
/// and `file-truename` match the logical sandbox path.  An out-of-checkout
/// `CARGO_TARGET_DIR` is never redirected, so `require_checkout_root` still
/// refuses it with an actionable message.
pub fn checkout_sandbox_base() -> PathBuf {
    CheckoutSandboxBase::resolve(&workspace_root(), &melpa_cache_root()).into_path_buf()
}

#[cfg(any(windows, test))]
fn strip_windows_verbatim_prefix_str(raw: &str) -> std::borrow::Cow<'_, str> {
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        if rest
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"UNC\"))
            && rest.len() > 4
        {
            return std::borrow::Cow::Owned(format!(r"\\{}", &rest[4..]));
        }
        let bytes = rest.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\'
        {
            return std::borrow::Cow::Borrowed(rest);
        }
    }
    std::borrow::Cow::Borrowed(raw)
}

fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(raw) = path.to_str() {
            return PathBuf::from(strip_windows_verbatim_prefix_str(raw).as_ref());
        }
    }
    path.to_path_buf()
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

#[cfg(test)]
mod tests {
    use super::strip_windows_verbatim_prefix_str;

    #[test]
    fn strip_windows_verbatim_prefix_preserves_unc_and_volume_paths() {
        assert_eq!(
            strip_windows_verbatim_prefix_str(r"\\?\C:\Users\dev\neomacs"),
            r"C:\Users\dev\neomacs"
        );
        assert_eq!(
            strip_windows_verbatim_prefix_str(r"\\?\UNC\server\share\neomacs"),
            r"\\server\share\neomacs"
        );
        assert_eq!(
            strip_windows_verbatim_prefix_str(r"\\?\unc\server\share\neomacs"),
            r"\\server\share\neomacs"
        );
        assert_eq!(
            strip_windows_verbatim_prefix_str(r"\\?\Unc\server\share\neomacs"),
            r"\\server\share\neomacs"
        );
        assert_eq!(strip_windows_verbatim_prefix_str(r"\\?\UNC\"), r"\\?\UNC\");
        assert_eq!(
            strip_windows_verbatim_prefix_str(
                r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\neomacs"
            ),
            r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\neomacs"
        );
        assert_eq!(
            strip_windows_verbatim_prefix_str(r"C:\Users\dev\neomacs"),
            r"C:\Users\dev\neomacs"
        );
        assert_eq!(
            strip_windows_verbatim_prefix_str("/home/dev/neomacs"),
            "/home/dev/neomacs"
        );
    }
}
