//! Canonical resolution of the Neomacs executable and pinned GNU Emacs 31.1
//! oracle under test.
//!
//! Every test harness in this workspace (`neovm-oracle-tests`,
//! `neomacs-tui-tests`, `neomacs-gui-tests`, `neomacs-melpa-test-support`,
//! `neomacs-cli-tests`, `neovm-core` soak tests) resolves:
//!
//! - Neomacs (and sibling companion binaries such as `neomacsclient`,
//!   `runneomacs`, and `cmdproxy`) through [`NEOMACS_BIN_ENV`] (`NEOMACS_BIN`),
//!   defaulting to `<workspace_root>/target/release/neomacs` (`neomacs.exe` on
//!   Windows).
//! - The pinned GNU Emacs 31.1 oracle through [`GNU_EMACS_ORACLE_BIN_ENV`]
//!   (`GNU_EMACS_ORACLE_BIN`), defaulting to
//!   `<workspace_root>/tmp/gnu-emacs-oracle/bin/emacs` (`emacs.exe` on
//!   Windows), without ever searching `PATH`.
//!
//! Having a single resolver prevents suites from drifting onto different
//! binaries (for example a stale `target/release-fast/neomacs` beside a freshly
//! built `target/release/neomacs`) and eliminates duplicate environment variable
//! names across harnesses and CI workflows.

use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};

/// The single canonical environment variable that overrides the Neomacs
/// executable path across every test harness in this workspace.
pub const NEOMACS_BIN_ENV: &str = "NEOMACS_BIN";

/// The single canonical environment variable that overrides the pinned GNU
/// Emacs 31.1 oracle executable path across every test harness in this
/// workspace.
pub const GNU_EMACS_ORACLE_BIN_ENV: &str = "GNU_EMACS_ORACLE_BIN";

/// Platform executable file name for the Neomacs binary.
#[cfg(windows)]
pub const NEOMACS_EXE_NAME: &str = "neomacs.exe";

/// Platform executable file name for the Neomacs binary.
#[cfg(not(windows))]
pub const NEOMACS_EXE_NAME: &str = "neomacs";

/// Sibling executables built and shipped alongside `neomacs` in the same
/// output directory (`<workspace_root>/target/release/` by default, or the
/// parent directory of [`NEOMACS_BIN_ENV`]).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum CompanionBinary {
    /// `neomacsclient` (`neomacsclient.exe` on Windows).
    NeomacsClient,
    /// `runneomacs` (`runneomacs.exe` on Windows).
    RunNeomacs,
    /// `cmdproxy` (`cmdproxy.exe` on Windows).
    CmdProxy,
}

impl CompanionBinary {
    /// Platform-independent Cargo binary target name.
    pub const fn binary_name(self) -> &'static str {
        match self {
            Self::NeomacsClient => "neomacsclient",
            Self::RunNeomacs => "runneomacs",
            Self::CmdProxy => "cmdproxy",
        }
    }

    /// Platform executable file name (including `.exe` on Windows).
    pub const fn executable_name(self) -> &'static str {
        #[cfg(windows)]
        {
            match self {
                Self::NeomacsClient => "neomacsclient.exe",
                Self::RunNeomacs => "runneomacs.exe",
                Self::CmdProxy => "cmdproxy.exe",
            }
        }
        #[cfg(not(windows))]
        {
            self.binary_name()
        }
    }
}

impl fmt::Display for CompanionBinary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.executable_name())
    }
}

/// A resolved sibling companion executable paired with a
/// [`ResolvedNeomacsBinary`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedCompanionBinary {
    binary: CompanionBinary,
    path: PathBuf,
    source: NeomacsBinarySource,
}

impl ResolvedCompanionBinary {
    /// Which companion executable was resolved.
    pub const fn binary(&self) -> CompanionBinary {
        self.binary
    }

    /// The resolved executable path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Consume the resolution and return the owned [`PathBuf`].
    pub fn into_path_buf(self) -> PathBuf {
        self.path
    }

    /// Provenance inherited from the paired [`ResolvedNeomacsBinary`].
    pub const fn source(&self) -> NeomacsBinarySource {
        self.source
    }
}

impl AsRef<Path> for ResolvedCompanionBinary {
    fn as_ref(&self) -> &Path {
        self.path()
    }
}

impl From<ResolvedCompanionBinary> for PathBuf {
    fn from(resolved: ResolvedCompanionBinary) -> Self {
        resolved.into_path_buf()
    }
}

/// Platform executable file name for the GNU Emacs oracle binary.
#[cfg(windows)]
pub const GNU_EMACS_EXE_NAME: &str = "emacs.exe";

/// Platform executable file name for the GNU Emacs oracle binary.
#[cfg(not(windows))]
pub const GNU_EMACS_EXE_NAME: &str = "emacs";

/// How [`resolve_neomacs_binary`] selected the Neomacs executable path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NeomacsBinarySource {
    /// Explicitly supplied via [`NEOMACS_BIN_ENV`] (`NEOMACS_BIN`).
    EnvOverride,
    /// Workspace default (`<workspace_root>/target/release/neomacs[.exe]`).
    WorkspaceReleaseDefault,
}

/// A resolved Neomacs executable path together with its selection provenance.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedNeomacsBinary {
    path: PathBuf,
    source: NeomacsBinarySource,
}

impl ResolvedNeomacsBinary {
    /// The resolved executable path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Consume the resolution and return the owned [`PathBuf`].
    pub fn into_path_buf(self) -> PathBuf {
        self.path
    }

    /// Whether the path came from [`NEOMACS_BIN_ENV`] or the workspace release
    /// default.
    pub const fn source(&self) -> NeomacsBinarySource {
        self.source
    }

    /// Resolve a sibling companion executable (`neomacsclient`, `runneomacs`,
    /// `cmdproxy`) in the same directory as this `neomacs` binary.
    pub fn companion(&self, binary: CompanionBinary) -> ResolvedCompanionBinary {
        let path = self
            .path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .map_or_else(
                || PathBuf::from(binary.executable_name()),
                |dir| dir.join(binary.executable_name()),
            );
        ResolvedCompanionBinary {
            binary,
            path,
            source: self.source,
        }
    }

    /// Convenience helper returning the sibling companion executable's
    /// [`PathBuf`].
    pub fn companion_path(&self, binary: CompanionBinary) -> PathBuf {
        self.companion(binary).into_path_buf()
    }
}

impl AsRef<Path> for ResolvedNeomacsBinary {
    fn as_ref(&self) -> &Path {
        self.path()
    }
}

impl From<ResolvedNeomacsBinary> for PathBuf {
    fn from(resolved: ResolvedNeomacsBinary) -> Self {
        resolved.into_path_buf()
    }
}

/// Default Neomacs executable path under `workspace_root`
/// (`<workspace_root>/target/release/neomacs[.exe]`).
pub fn default_neomacs_binary_path(workspace_root: impl AsRef<Path>) -> PathBuf {
    workspace_root
        .as_ref()
        .join("target")
        .join("release")
        .join(NEOMACS_EXE_NAME)
}

/// Resolve the Neomacs binary from an explicit optional override and a
/// workspace root, without reading the process environment.
///
/// An empty override (`Some("")`) is treated as unset and falls back to
/// [`default_neomacs_binary_path`], matching shell `${NEOMACS_BIN:-...}`
/// semantics.
pub fn resolve_neomacs_binary_from_override(
    override_value: Option<&OsStr>,
    workspace_root: impl AsRef<Path>,
) -> ResolvedNeomacsBinary {
    if let Some(path) = override_value.filter(|value| !value.is_empty()) {
        return ResolvedNeomacsBinary {
            path: PathBuf::from(path),
            source: NeomacsBinarySource::EnvOverride,
        };
    }

    ResolvedNeomacsBinary {
        path: default_neomacs_binary_path(workspace_root),
        source: NeomacsBinarySource::WorkspaceReleaseDefault,
    }
}

/// Resolve the Neomacs binary from [`NEOMACS_BIN_ENV`] (`NEOMACS_BIN`),
/// defaulting to `<workspace_root>/target/release/neomacs[.exe]`.
pub fn resolve_neomacs_binary(workspace_root: impl AsRef<Path>) -> ResolvedNeomacsBinary {
    let override_value = std::env::var_os(NEOMACS_BIN_ENV);
    resolve_neomacs_binary_from_override(override_value.as_deref(), workspace_root)
}

/// Convenience helper returning the resolved [`PathBuf`] from
/// [`resolve_neomacs_binary`].
pub fn neomacs_binary_path(workspace_root: impl AsRef<Path>) -> PathBuf {
    resolve_neomacs_binary(workspace_root).into_path_buf()
}

/// Resolve a sibling companion executable (`neomacsclient`, `runneomacs`,
/// `cmdproxy`) in the same directory as [`resolve_neomacs_binary`].
pub fn resolve_neomacs_companion_binary(
    workspace_root: impl AsRef<Path>,
    binary: CompanionBinary,
) -> ResolvedCompanionBinary {
    resolve_neomacs_binary(workspace_root).companion(binary)
}

/// Convenience helper returning the resolved [`PathBuf`] from
/// [`resolve_neomacs_companion_binary`].
pub fn neomacs_companion_binary_path(
    workspace_root: impl AsRef<Path>,
    binary: CompanionBinary,
) -> PathBuf {
    resolve_neomacs_companion_binary(workspace_root, binary).into_path_buf()
}

/// How [`resolve_gnu_oracle_binary`] selected the GNU Emacs oracle executable
/// path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GnuOracleBinarySource {
    /// Explicitly supplied via [`GNU_EMACS_ORACLE_BIN_ENV`]
    /// (`GNU_EMACS_ORACLE_BIN`).
    EnvOverride,
    /// Workspace default
    /// (`<workspace_root>/tmp/gnu-emacs-oracle/bin/emacs[.exe]`).
    WorkspaceTmpDefault,
}

/// A resolved GNU Emacs oracle executable path together with its selection
/// provenance.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedGnuOracleBinary {
    path: PathBuf,
    source: GnuOracleBinarySource,
}

impl ResolvedGnuOracleBinary {
    /// The resolved executable path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Consume the resolution and return the owned [`PathBuf`].
    pub fn into_path_buf(self) -> PathBuf {
        self.path
    }

    /// Whether the path came from [`GNU_EMACS_ORACLE_BIN_ENV`] or the
    /// workspace `tmp/gnu-emacs-oracle` default.
    pub const fn source(&self) -> GnuOracleBinarySource {
        self.source
    }
}

impl AsRef<Path> for ResolvedGnuOracleBinary {
    fn as_ref(&self) -> &Path {
        self.path()
    }
}

impl From<ResolvedGnuOracleBinary> for PathBuf {
    fn from(resolved: ResolvedGnuOracleBinary) -> Self {
        resolved.into_path_buf()
    }
}

/// Default GNU Emacs oracle executable path under `workspace_root`
/// (`<workspace_root>/tmp/gnu-emacs-oracle/bin/emacs[.exe]`).
pub fn default_gnu_oracle_binary_path(workspace_root: impl AsRef<Path>) -> PathBuf {
    workspace_root
        .as_ref()
        .join("tmp")
        .join("gnu-emacs-oracle")
        .join("bin")
        .join(GNU_EMACS_EXE_NAME)
}

/// Resolve the GNU Emacs oracle binary from an explicit optional override and
/// a workspace root, without reading the process environment or searching
/// `PATH`.
///
/// An empty override (`Some("")`) is treated as unset and falls back to
/// [`default_gnu_oracle_binary_path`], matching shell
/// `${GNU_EMACS_ORACLE_BIN:-...}` semantics.
pub fn resolve_gnu_oracle_binary_from_override(
    override_value: Option<&OsStr>,
    workspace_root: impl AsRef<Path>,
) -> ResolvedGnuOracleBinary {
    if let Some(path) = override_value.filter(|value| !value.is_empty()) {
        return ResolvedGnuOracleBinary {
            path: PathBuf::from(path),
            source: GnuOracleBinarySource::EnvOverride,
        };
    }

    ResolvedGnuOracleBinary {
        path: default_gnu_oracle_binary_path(workspace_root),
        source: GnuOracleBinarySource::WorkspaceTmpDefault,
    }
}

/// Resolve the GNU Emacs oracle binary from [`GNU_EMACS_ORACLE_BIN_ENV`]
/// (`GNU_EMACS_ORACLE_BIN`), defaulting to
/// `<workspace_root>/tmp/gnu-emacs-oracle/bin/emacs[.exe]`.
pub fn resolve_gnu_oracle_binary(workspace_root: impl AsRef<Path>) -> ResolvedGnuOracleBinary {
    let override_value = std::env::var_os(GNU_EMACS_ORACLE_BIN_ENV);
    resolve_gnu_oracle_binary_from_override(override_value.as_deref(), workspace_root)
}

/// Convenience helper returning the resolved [`PathBuf`] from
/// [`resolve_gnu_oracle_binary`].
pub fn gnu_oracle_binary_path(workspace_root: impl AsRef<Path>) -> PathBuf {
    resolve_gnu_oracle_binary(workspace_root).into_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_override_wins_with_env_override_provenance() {
        let workspace = Path::new("/workspace");
        let resolved = resolve_neomacs_binary_from_override(
            Some(OsStr::new("/custom/bin/neomacs")),
            workspace,
        );
        assert_eq!(resolved.path(), Path::new("/custom/bin/neomacs"));
        assert_eq!(resolved.source(), NeomacsBinarySource::EnvOverride);
    }

    #[test]
    fn unset_or_empty_override_defaults_to_workspace_release_binary() {
        let workspace = Path::new("/workspace");
        let expected = workspace
            .join("target")
            .join("release")
            .join(NEOMACS_EXE_NAME);

        let from_none = resolve_neomacs_binary_from_override(None, workspace);
        assert_eq!(from_none.path(), expected);
        assert_eq!(
            from_none.source(),
            NeomacsBinarySource::WorkspaceReleaseDefault
        );

        let from_empty = resolve_neomacs_binary_from_override(Some(OsStr::new("")), workspace);
        assert_eq!(from_empty.path(), expected);
        assert_eq!(
            from_empty.source(),
            NeomacsBinarySource::WorkspaceReleaseDefault
        );
    }

    #[test]
    fn gnu_oracle_explicit_override_wins_with_env_override_provenance() {
        let workspace = Path::new("/workspace");
        let resolved = resolve_gnu_oracle_binary_from_override(
            Some(OsStr::new("/opt/gnu-emacs-oracle/bin/emacs")),
            workspace,
        );
        assert_eq!(
            resolved.path(),
            Path::new("/opt/gnu-emacs-oracle/bin/emacs")
        );
        assert_eq!(resolved.source(), GnuOracleBinarySource::EnvOverride);
    }

    #[test]
    fn gnu_oracle_unset_or_empty_override_defaults_to_workspace_tmp_oracle() {
        let workspace = Path::new("/workspace");
        let expected = workspace
            .join("tmp")
            .join("gnu-emacs-oracle")
            .join("bin")
            .join(GNU_EMACS_EXE_NAME);

        let from_none = resolve_gnu_oracle_binary_from_override(None, workspace);
        assert_eq!(from_none.path(), expected);
        assert_eq!(
            from_none.source(),
            GnuOracleBinarySource::WorkspaceTmpDefault
        );

        let from_empty = resolve_gnu_oracle_binary_from_override(Some(OsStr::new("")), workspace);
        assert_eq!(from_empty.path(), expected);
        assert_eq!(
            from_empty.source(),
            GnuOracleBinarySource::WorkspaceTmpDefault
        );
    }

    #[test]
    fn companion_binaries_resolve_as_siblings_of_neomacs() {
        let workspace = Path::new("/workspace");

        let from_default = resolve_neomacs_binary_from_override(None, workspace);
        for companion in [
            CompanionBinary::NeomacsClient,
            CompanionBinary::RunNeomacs,
            CompanionBinary::CmdProxy,
        ] {
            let resolved = from_default.companion(companion);
            assert_eq!(resolved.binary(), companion);
            assert_eq!(
                resolved.source(),
                NeomacsBinarySource::WorkspaceReleaseDefault
            );
            assert_eq!(
                resolved.path(),
                workspace
                    .join("target")
                    .join("release")
                    .join(companion.executable_name())
            );
        }

        let from_override = resolve_neomacs_binary_from_override(
            Some(OsStr::new("/custom/bin/neomacs")),
            workspace,
        );
        let client = from_override.companion(CompanionBinary::NeomacsClient);
        assert_eq!(client.source(), NeomacsBinarySource::EnvOverride);
        assert_eq!(
            client.path(),
            Path::new("/custom/bin").join(CompanionBinary::NeomacsClient.executable_name())
        );

        let bare = resolve_neomacs_binary_from_override(Some(OsStr::new("neomacs")), workspace);
        assert_eq!(
            bare.companion_path(CompanionBinary::NeomacsClient),
            PathBuf::from(CompanionBinary::NeomacsClient.executable_name())
        );
    }
}
