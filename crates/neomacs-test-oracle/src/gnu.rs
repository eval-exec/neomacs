//! The checked GNU Emacs resolver shared by live oracle comparisons.
//!
//! `GNU_EMACS_ORACLE_BIN` is the single executable override; when unset or
//! empty, the resolver defaults to
//! `<workspace_root>/tmp/gnu-emacs-oracle/bin/emacs` (`emacs.exe` on Windows).
//! The resolver never searches PATH and never accepts the unattested opt-out.
//! It checks the release and dump, the installed recipe manifest through
//! `check-gnu-oracle.sh`, and the preloaded Lisp doc-slot shape. Historical
//! executable hashes identify a previous build, so a same-source rebuild is
//! not rejected for changing them.
//!
//! [`gnu_oracle`] always requires GNU, including when a GUI or TUI comparison
//! runs under the default snapshot mode. Only [`try_gnu_oracle_for_mode`] lets
//! an explicitly snapshot-aware caller avoid resolving an executable.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use neomacs_parity_reference::{AttestationDepth, ReferenceUse, load_manifest, manifest_path};
use neomacs_test_env::{CanonicalEnvironment, CanonicalProfile};

#[cfg(test)]
#[path = "gnu_tests.rs"]
mod tests;

/// The explicit filesystem path override for the GNU Emacs oracle executable.
pub const ENV_OVERRIDE: &str = neomacs_test_env::GNU_EMACS_ORACLE_BIN_ENV;

/// The one recipe that builds the reference oracle.
pub const BUILD_SCRIPT: &str = "scripts/ci/build-gnu-oracle.sh";
const CHECK_SCRIPT: &str = "scripts/ci/check-gnu-oracle.sh";
// The data-manifest override must never select executable checker code. Embed
// the same recipe checker CI uses; this also survives nextest archive remaps.
const RECIPE_CHECKER: &str = include_str!("../../../scripts/ci/check-gnu-oracle.sh");

/// Whether a comparison uses checked-in expectations or executes GNU.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OracleMode {
    Snapshot,
    Verify,
    Refresh,
    Live,
}

impl OracleMode {
    /// Read the mode using the existing batch oracle aliases and default.
    pub fn from_env() -> Result<Self, String> {
        let mode = match std::env::var("NEOVM_ORACLE_MODE") {
            Ok(mode) => mode,
            Err(std::env::VarError::NotPresent) => "snapshot".to_owned(),
            Err(error) => return Err(format!("invalid NEOVM_ORACLE_MODE: {error}")),
        };
        Self::parse(&mode)
    }

    fn parse(mode: &str) -> Result<Self, String> {
        match mode.to_ascii_lowercase().as_str() {
            "snapshot" | "snap" | "expected" => Ok(Self::Snapshot),
            "verify" => Ok(Self::Verify),
            "refresh" | "bless" | "update" => Ok(Self::Refresh),
            "live" => Ok(Self::Live),
            _ => Err(format!(
                "unknown NEOVM_ORACLE_MODE={mode:?}; expected snapshot, verify, refresh, or live"
            )),
        }
    }
}

/// A GNU executable whose source recipe and preloaded Lisp tree were checked.
#[derive(Debug)]
pub struct GnuOracle {
    reference: ReferenceUse,
    recipe_check_output: String,
}

impl GnuOracle {
    /// The canonical path of the checked executable.
    pub fn executable(&self) -> &Path {
        self.reference.executable()
    }

    /// The checked executable as an owned path for spawned comparisons.
    pub fn executable_path(&self) -> PathBuf {
        self.executable().to_path_buf()
    }

    /// The release/dump reference, retained for existing batch adapters.
    pub fn reference(&self) -> &ReferenceUse {
        &self.reference
    }

    /// A successfully constructed oracle is always attested.
    pub fn is_attested(&self) -> bool {
        self.reference.is_attested()
    }

    /// The recipe check's profile, feature and artifact evidence.
    pub fn recipe_check_output(&self) -> &str {
        &self.recipe_check_output
    }

    /// The checked identity for a comparison's log header.
    pub fn stamp(&self) -> String {
        format!(
            "{} recipe=checked doc-tree=lazy-doc-ref",
            self.reference.stamp()
        )
    }

    fn try_resolve() -> Result<Self, String> {
        Self::try_resolve_with_checker(RECIPE_CHECKER)
    }

    // Only tests pass a different checker explicitly. No environment variable
    // or manifest value can replace the production checker's implementation.
    fn try_resolve_with_checker(checker: &str) -> Result<Self, String> {
        if std::env::var_os(neomacs_parity_reference::OPT_OUT_VAR).is_some() {
            return Err(refusal(format!(
                "{} must be unset: an UNATTESTED opt-out cannot supply a checked oracle",
                neomacs_parity_reference::OPT_OUT_VAR
            )));
        }
        let pin = load_manifest().map_err(|error| refusal(error.to_string()))?;
        let root = manifest_path()
            .parent()
            .and_then(|path| std::fs::canonicalize(path).ok())
            .ok_or_else(|| refusal("cannot locate the workspace beside parity-reference.toml"))?;
        let resolved = neomacs_test_env::resolve_gnu_oracle_binary(&root);
        // Canonicalize before the lower-level attestor, which also serves
        // unrelated callers and permits bare command names on PATH.
        let executable = std::fs::canonicalize(resolved.path()).map_err(|error| {
            match resolved.source() {
                neomacs_test_env::GnuOracleBinarySource::EnvOverride => refusal(format!(
                    "{ENV_OVERRIDE}={:?} cannot be resolved as a filesystem path (PATH is not searched): {error}",
                    resolved.path()
                )),
                neomacs_test_env::GnuOracleBinarySource::WorkspaceTmpDefault => refusal(format!(
                    "{ENV_OVERRIDE} is unset or empty and the default oracle {} cannot be resolved (PATH is not searched): {error}",
                    resolved.path().display()
                )),
            }
        })?;
        let reference =
            neomacs_parity_reference::attest(&executable, AttestationDepth::Fingerprint)
                .map_err(|error| refusal(error.to_string()))?;
        if !reference.is_attested() {
            return Err(refusal("the lower-level reference is UNATTESTED"));
        }
        let prefix = executable.parent().and_then(Path::parent).ok_or_else(|| {
            refusal(format!(
                "{} has no installation prefix",
                executable.display()
            ))
        })?;
        let installed_manifest = prefix.join("share/gnu-emacs-oracle/build-manifest");
        let directory = neomacs_test_env::bounded_temp_dir("gnu-oracle-probe-")
            .map_err(|error| refusal(format!("create oracle probe directory: {error}")))?;
        let home = directory.path().join("home");
        let temporary = directory.path().join("tmp");
        for path in [&home, &temporary] {
            std::fs::create_dir_all(path).map_err(|error| {
                refusal(format!(
                    "create oracle probe directory {}: {error}",
                    path.display()
                ))
            })?;
        }
        // Preserve the TUI identity probe's canonical environment when moving
        // it here: account, locale and EMACSLOADPATH cannot alter the probe.
        let environment = CanonicalEnvironment::new(CanonicalProfile::Tui, home, temporary, &root)
            .map_err(|error| refusal(format!("canonical oracle probe environment: {error}")))?;
        // Run the embedded checker from a file, not `bash -c`: an MSYS `bash`
        // rebuilds argv from the Windows command line and drops the double
        // quotes inside script text passed as an argument.
        let checker_file = directory.path().join("check-gnu-oracle.sh");
        #[expect(
            clippy::disallowed_methods,
            reason = "scratch input in this probe's private temp directory, not a publication"
        )]
        std::fs::write(&checker_file, checker).map_err(|error| {
            refusal(format!(
                "write {CHECK_SCRIPT} to {}: {error}",
                checker_file.display()
            ))
        })?;
        let check = environment
            .command("bash")
            .arg(BashPathArg::of(&checker_file).as_os_str())
            .arg(BashPathArg::of(&executable).as_os_str())
            .arg(&pin.emacs_version)
            .arg(BashPathArg::of(&installed_manifest).as_os_str())
            .arg(&pin.mirror_commit)
            .output()
            .map_err(|error| refusal(format!("run {CHECK_SCRIPT}: {error}")))?;
        let recipe_check_output = String::from_utf8_lossy(&check.stdout).into_owned();
        if !check.status.success() {
            return Err(refusal(format!(
                "{CHECK_SCRIPT} refused {} with installed manifest {} (status {}):\n{}\n{}",
                executable.display(),
                installed_manifest.display(),
                check.status,
                recipe_check_output,
                String::from_utf8_lossy(&check.stderr)
            )));
        }
        check_canonical_doc_tree(&environment, &executable, &pin.emacs_version)?;
        Ok(Self {
            reference,
            recipe_check_output,
        })
    }
}

/// A filesystem path spelled as an argument the checker's `bash` reads back as
/// the same path.
///
/// On Windows that `bash` is an MSYS2 or Cygwin program, whose runtime
/// rebuilds `argv` from the native command line and treats a backslash as an
/// escape, so `C:\Users\x` arrives as `C:Usersx`.  `canonicalize` also returns
/// verbatim paths (`\\?\C:\...`), which MSYS does not map.  Forward slashes
/// in the ordinary drive (`C:/...`) or UNC (`//server/share/...`) form are
/// read unchanged.  Elsewhere the path is passed as it is.
struct BashPathArg(std::ffi::OsString);

impl BashPathArg {
    fn of(path: &Path) -> Self {
        if cfg!(windows) {
            Self(msys_path_spelling(&path.to_string_lossy()).into())
        } else {
            Self(path.as_os_str().to_owned())
        }
    }

    fn as_os_str(&self) -> &std::ffi::OsStr {
        &self.0
    }
}

/// The MSYS-readable spelling of a Windows path: no verbatim prefix, forward
/// slashes.
fn msys_path_spelling(path: &str) -> String {
    let ordinary = if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(drive) = path.strip_prefix(r"\\?\") {
        drive.to_owned()
    } else {
        path.to_owned()
    };
    ordinary.replace('\\', "/")
}

/// Resolve once per process, returning a diagnostic instead of panicking.
pub fn try_gnu_oracle() -> Result<&'static GnuOracle, &'static str> {
    static ORACLE: OnceLock<Result<GnuOracle, String>> = OnceLock::new();
    ORACLE
        .get_or_init(GnuOracle::try_resolve)
        .as_ref()
        .map_err(String::as_str)
}

/// Resolve a live GNU comparison, regardless of `NEOVM_ORACLE_MODE`.
///
/// Missing explicit paths and failed checks panic; a comparison must not skip.
pub fn gnu_oracle() -> &'static GnuOracle {
    match try_gnu_oracle() {
        Ok(oracle) => oracle,
        Err(message) => panic!("{message}"),
    }
}

/// Snapshot callers need no GNU executable, manifest or running process.
/// Every mode that actually executes GNU uses the same strict resolver.
pub fn try_gnu_oracle_for_mode(
    mode: OracleMode,
) -> Result<Option<&'static GnuOracle>, &'static str> {
    match mode {
        OracleMode::Snapshot => Ok(None),
        OracleMode::Verify | OracleMode::Refresh | OracleMode::Live => try_gnu_oracle().map(Some),
    }
}

const DOC_SLOT_PROBE: &str = "(progn \
     (princ emacs-version) \
     (princ \" \") \
     (let ((f (and (fboundp 'file-remote-p) (symbol-function 'file-remote-p)))) \
       (princ (cond ((not (byte-code-function-p f)) \"non-bytecode\") \
                    ((< (length f) 5) \"short-bytecode\") \
                    ((stringp (aref f 4)) \"inline-docstring\") \
                    ((and (consp (aref f 4)) \
                          (stringp (car (aref f 4))) \
                          (integerp (cdr (aref f 4)))) \
                     (if (equal (file-name-nondirectory (car (aref f 4))) \
                                \"files.elc\") \
                         \"lazy-doc-ref\" \
                       \"lazy-doc-ref-other\")) \
                    (t \"unknown-doc-slot\")))))";

fn check_canonical_doc_tree(
    environment: &CanonicalEnvironment,
    program: &Path,
    pinned_version: &str,
) -> Result<(), String> {
    let output = environment
        .command(program)
        .args(["--batch", "--quick", "--eval", DOC_SLOT_PROBE])
        .output()
        .map_err(|error| {
            refusal(format!(
                "{} could not run the canonical doc-slot probe: {error}",
                program.display()
            ))
        })?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() {
        return Err(refusal(format!(
            "{} failed the canonical doc-slot probe (status {}):\n{}\n{}",
            program.display(),
            output.status,
            stdout,
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    check_doc_identity(program, pinned_version, &stdout)
}

fn check_doc_identity(program: &Path, pinned_version: &str, probe: &str) -> Result<(), String> {
    let tokens: Vec<_> = probe.split_whitespace().collect();
    match tokens.as_slice() {
        [version, "lazy-doc-ref"] if *version == pinned_version => Ok(()),
        _ => Err(refusal(format!(
            "{} has non-canonical preloaded Lisp: doc-slot probe returned {probe:?}; expected \"{pinned_version} lazy-doc-ref\" (file-remote-p's lazy files.elc doc reference)",
            program.display()
        ))),
    }
}

fn refusal(detail: impl std::fmt::Display) -> String {
    let exe = neomacs_test_env::GNU_EMACS_EXE_NAME;
    format!(
        "no checked GNU Emacs oracle could be resolved: {detail}.\n\
         Comparisons require {ENV_OVERRIDE}=<prefix>/bin/{exe} (or a checked build at ./tmp/gnu-emacs-oracle/bin/{exe}); an unattested editor cannot substitute.\n\
         Build the pinned oracle with {BUILD_SCRIPT} <mirror_commit> <prefix>, \
         then check it with {CHECK_SCRIPT}."
    )
}
