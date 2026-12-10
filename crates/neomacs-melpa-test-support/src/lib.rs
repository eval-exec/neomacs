//! Shared preparation support for Neomacs MELPA compatibility tests.
//!
//! This crate owns revision-pinned package acquisition, deterministic package
//! process setup, and filesystem isolation. Its opt-in `tui` feature composes
//! those package fixtures with `neomacs-tui-tests` into a reusable, symmetric
//! GNU Emacs/Neomacs scenario pipeline. Batch/value comparison remains in
//! `neomacs-melpa-tests`, while the generic PTY/grid adapter remains in
//! `neomacs-tui-tests`.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use command_group::{CommandGroup, GroupChild};
use neomacs_test_env::{CanonicalEnvironment, PinnedCommand};
use wait_timeout::ChildExt;

#[cfg(target_os = "linux")]
pub mod clatter_notification;

mod package_archive;
mod prepared_package_set;
mod source_lock;
mod tree_sitter_grammar;
pub use package_archive::{GNU_ELPA_LABEL, GnuElpaPackage, prepare_cached_gnu_elpa_package};
pub use prepared_package_set::{
    LoadSuffixes, PackageActivation, PreparedPackageSet, package_activation_elisp,
};
pub use source_lock::{
    CLATTER_PIN, LockedPackageSource, PreparedSourceInstall, SHALLOW_GIT_FETCH_ARGS, SourceBuild,
    locked_melpa_install_plan, locked_melpa_source, locked_melpa_sources,
    preflight_locked_melpa_packages, prepare_cached_locked_melpa_package,
    prepare_cached_locked_package_plan,
};
pub use tree_sitter_grammar::{
    EXTRA_TREE_SITTER_GRAMMAR_PINS, ExtraTreeSitterGrammarPin, GNU31_TREE_SITTER_GRAMMARS,
    GrammarSourceDirectory, TreeSitterGrammarCase, cached_tree_sitter_grammar,
    extra_tree_sitter_grammar_pin, prefetch_cached_tree_sitter_grammar,
    prefetch_cached_tree_sitter_grammar_from_subdirectory,
};

pub const DEFAULT_PROCESS_TIMEOUT: Duration = Duration::from_secs(300);

/// Root of the melpa caches.  Re-exported so a crate that depends on this
/// one but not on `neomacs-infra` still resolves the same directory.
pub use neomacs_infra::melpa_cache_root;

/// Resolve the checkout used by a normal Cargo run or an extracted Nextest
/// archive.
pub fn workspace_root() -> PathBuf {
    if let Some(root) = std::env::var_os("NEXTEST_WORKSPACE_ROOT") {
        return PathBuf::from(root);
    }
    PathBuf::from(env!("CARGO_WORKSPACE_DIR"))
}

/// Per-scenario filesystem and subprocess isolation.
pub struct MelpaSandbox {
    case_root: tempfile::TempDir,
    home: PathBuf,
    tmp: PathBuf,
    runtime: RuntimeDirectory,
    /// The package profile's canonical environment for this case: identity
    /// pins plus this sandbox's HOME/TMPDIR/XDG/test roots.
    environment: CanonicalEnvironment,
}

enum RuntimeDirectory {
    #[cfg(unix)]
    ShortSocketPath(tempfile::TempDir),
    #[cfg(not(unix))]
    InSandbox(PathBuf),
}

/// Byte budget for the `XDG_RUNTIME_DIR/emacs/server` socket path.
///
/// The harness contract (`harness_contract`, PEER 5832) requires the path
/// below `XDG_RUNTIME_DIR` to stay at most 100 bytes: GNU appends
/// `emacs/<server-name>` before binding an AF_UNIX socket, and `sun_path` is
/// 108 bytes on Linux (104 on some BSDs). Keep the same bound as the contract
/// test so a deep `TMPDIR` cannot silently violate it.
#[cfg(unix)]
const SOCKET_PATH_BUDGET: usize = 100;

/// `tempfile` appends six random bytes to the "nmr-" prefix; the contract
/// checks `base/nmr-XXXXXX/emacs/server`.
#[cfg(unix)]
const RUNTIME_DIR_SUFFIX_BYTES: usize = 1 + "nmr-".len() + 6 + "/emacs/server".len();

/// Base directory for the short `XDG_RUNTIME_DIR`.
///
/// Prefer the caller's `TMPDIR` scratch location when it leaves enough socket
/// headroom; otherwise use `/tmp`. Refuse when neither does: falling back to
/// the deep directory would make every editor fail to bind its server socket,
/// which is exactly the class of host-dependent skew this harness refuses
/// instead of recording.
#[cfg(unix)]
fn socket_safe_runtime_base() -> Result<PathBuf, String> {
    let fits =
        |base: &Path| base.as_os_str().len() + RUNTIME_DIR_SUFFIX_BYTES <= SOCKET_PATH_BUDGET;
    let ambient = std::env::temp_dir();
    if fits(&ambient) {
        return Ok(ambient);
    }
    let slash_tmp = PathBuf::from("/tmp");
    if fits(&slash_tmp) {
        return Ok(slash_tmp);
    }
    Err(format!(
        "MELPA harness has no socket-safe XDG_RUNTIME_DIR base: TMPDIR {} and \
         /tmp leave less than the {SOCKET_PATH_BUDGET}-byte budget for \
         `emacs/<server-name>` (AF_UNIX sun_path is 108 bytes). Set TMPDIR to a \
         short path (CI uses a short workspace TMPDIR) or unset CARGO_TARGET_DIR \
         and run from a shallower checkout.",
        ambient.display()
    ))
}

impl RuntimeDirectory {
    fn new(_case_root: &Path) -> Result<Self, String> {
        #[cfg(unix)]
        {
            // GNU Emacs appends `emacs/<server-name>` to XDG_RUNTIME_DIR
            // before binding an AF_UNIX socket. Avoid the deeper CASE_ROOT
            // path, while honoring the caller's TMPDIR scratch location when
            // it is short enough and refusing a base that is not.
            let base = socket_safe_runtime_base()?;
            let directory = tempfile::Builder::new()
                .prefix("nmr-")
                .tempdir_in(&base)
                .map_err(|error| {
                    format!(
                        "failed to create short MELPA runtime directory in {}: {error}",
                        base.display()
                    )
                })?;
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).map_err(
                |error| format!("failed to secure isolated XDG runtime directory: {error}"),
            )?;
            Ok(Self::ShortSocketPath(directory))
        }
        #[cfg(not(unix))]
        {
            let directory = _case_root.join("xdg/runtime");
            fs::create_dir_all(&directory).map_err(|error| {
                format!(
                    "failed to create MELPA runtime directory {}: {error}",
                    directory.display()
                )
            })?;
            Ok(Self::InSandbox(directory))
        }
    }

    fn path(&self) -> &Path {
        match self {
            #[cfg(unix)]
            Self::ShortSocketPath(directory) => directory.path(),
            #[cfg(not(unix))]
            Self::InSandbox(directory) => directory,
        }
    }
}

/// The largest sandbox HOME path the package-TUI prompt row can display.
///
/// The save stage writes `Write file: <home>/.gitignore` on one 160-column
/// row (`helm_gitignore_test/harness.rs`), so a deeper HOME cannot be typed.
/// Keep a margin for the prompt and the tempfile suffix.
const MAX_SANDBOX_HOME: usize = 120;

/// Base directory for a scenario's ephemeral case root.
///
/// Every sandbox lives below the MELPA cache root, which is inside the
/// checkout, so the editor derives the same filesystem context for a case on
/// every host.  That matters because observable editor state depends on the
/// sandbox path: `normal-backup-enable-predicate' (GNU `files.el') suppresses
/// backups below `temporary-file-directory' and `/tmp', and the
/// auto-save-buffers-enhanced checkout fixture resolves its root by walking
/// above the sandbox for a `.git'/`.svn'/`.cvs' marker.  A sandbox under
/// `/tmp' turns both into host-path-dependent state that the recorded
/// snapshots did not see.
///
/// The MELPA cache root follows `CARGO_TARGET_DIR`, so this is inside the
/// checkout only when that variable is unset.  A `<worktree>/target` symlink
/// to another volume still counts: the checkout walk is logical.  Differential
/// parity probes do not rely on that silently: they call [`require_checkout_root`]
/// and refuse an out-of-checkout base with an actionable message.
///
/// Package-TUI scenarios need a short HOME instead; see
/// [`short_home_sandbox_base`].
fn checkout_sandbox_base() -> PathBuf {
    neomacs_infra::melpa_cache_root()
}

/// Base directory for the package-TUI scenarios, whose HOME is typed into a
/// 160-column prompt row.
///
/// Choose the MELPA cache root when its path leaves the HOME short enough;
/// a deep worktree or CI sandbox falls back to the system temporary directory
/// (and, on Unix, `/tmp' as the last resort).  This is the same shape as the
/// socket fixtures' sun_path handling: the harness, not the caller's path,
/// picks a location the fixture can display and type.
fn short_home_sandbox_base(label: &str) -> PathBuf {
    // tempfile appends six random characters to the prefix.
    let prefix_and_suffix = sanitize_label(label).len() + 1 + 6;
    let needed = prefix_and_suffix + "/home".len();
    let fits = |base: &Path| base.as_os_str().len() + 1 + needed <= MAX_SANDBOX_HOME;

    let cache_root = neomacs_infra::melpa_cache_root();
    if fits(&cache_root) {
        return cache_root;
    }
    let system_tmp = std::env::temp_dir();
    if fits(&system_tmp) {
        return system_tmp;
    }
    #[cfg(unix)]
    {
        let slash_tmp = PathBuf::from("/tmp");
        if fits(&slash_tmp) {
            return slash_tmp;
        }
    }
    cache_root
}

impl MelpaSandbox {
    /// Create a sandbox below the melpa cache root inside the checkout.
    pub fn new(label: &str) -> Result<Self, String> {
        Self::with_base(label, checkout_sandbox_base())
    }

    /// Create a sandbox whose HOME fits the package-TUI prompt row.
    ///
    /// Only the PTY package scenarios that render `Write file: <home>/...'
    /// need this shorter layout; every other caller uses [`Self::new`].
    pub fn new_with_short_home(label: &str) -> Result<Self, String> {
        Self::with_base(label, short_home_sandbox_base(label))
    }

    fn with_base(label: &str, base: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&base).map_err(|error| {
            format!(
                "failed to create MELPA scratch directory {}: {error}",
                base.display()
            )
        })?;
        let prefix = format!("{}-", sanitize_label(label));
        let case_root = tempfile::Builder::new()
            .prefix(&prefix)
            .tempdir_in(&base)
            .map_err(|error| {
                format!(
                    "failed to create MELPA scenario directory in {}: {error}",
                    base.display()
                )
            })?;
        let home = case_root.path().join("home");
        let tmp = case_root.path().join("tmp");
        let xdg_config = case_root.path().join("xdg/config");
        let xdg_cache = case_root.path().join("xdg/cache");
        let xdg_data = case_root.path().join("xdg/data");
        let xdg_state = case_root.path().join("xdg/state");
        for directory in [&home, &tmp, &xdg_config, &xdg_cache, &xdg_data, &xdg_state] {
            fs::create_dir_all(directory).map_err(|error| {
                format!(
                    "failed to create MELPA sandbox directory {}: {error}",
                    directory.display()
                )
            })?;
        }
        let runtime = RuntimeDirectory::new(case_root.path())?;
        fs::create_dir_all(home.join(".emacs.d"))
            .map_err(|error| format!("failed to create isolated .emacs.d: {error}"))?;
        let environment = neomacs_infra::packages::install::package_environment_with_runtime(
            case_root.path(),
            &home,
            &tmp,
            runtime.path(),
        )?;

        Ok(Self {
            case_root,
            home,
            tmp,
            runtime,
            environment,
        })
    }

    pub fn root(&self) -> &Path {
        self.case_root.path()
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn tmp_dir(&self) -> &Path {
        &self.tmp
    }

    /// The canonical environment for this case.
    pub fn environment(&self) -> &CanonicalEnvironment {
        &self.environment
    }

    /// Deterministic environment entries for adapters that do not use
    /// [`std::process::Command`] directly, such as a PTY launcher.
    pub fn process_environment(&self) -> Vec<PackageEnvironmentEntry> {
        self.environment
            .env_pairs()
            .into_iter()
            .map(|(name, value)| (OsString::from(name), value))
            .collect()
    }

    /// A canonically pinned command for RUNTIME, running in this sandbox.
    ///
    /// This is the only editor-command constructor a package scenario needs:
    /// the environment (identity pins and this case's roots) is applied by the
    /// type, and the command starts in the scenario root.
    pub fn command(&self, runtime: &EmacsRuntime) -> PinnedCommand {
        let mut command = runtime.command(&self.environment);
        self.configure(&mut command);
        command
    }

    /// Finish a command built by [`Self::command`]: start it in the scenario
    /// root.
    ///
    /// The environment is not re-applied here.  `command()` builds it from
    /// this sandbox's [`CanonicalEnvironment`], and the pin guards refuse a
    /// second raw application; a deliberate per-case change is an
    /// `override_pin` statement at the call site.
    pub fn configure(&self, command: &mut PinnedCommand) {
        command.current_dir(self.root());
    }
}

/// A canonical package environment for an editor probe rooted at `root`.
///
/// For probes that are not a [`MelpaSandbox`] but still spawn an editor (the
/// GUI font checks keep their own display and control directories): the
/// per-case HOME, TMPDIR and XDG runtime roots are created below `root`, and
/// the workspace/cache roots come from the same resolvers the package drivers
/// use.
pub fn package_environment_at(root: &Path) -> Result<CanonicalEnvironment, String> {
    let home = root.join("home");
    let tmp = root.join("tmp");
    let runtime = root.join("runtime");
    for directory in [&home, &tmp, &runtime] {
        std::fs::create_dir_all(directory)
            .map_err(|error| format!("create {}: {error}", directory.display()))?;
    }
    neomacs_infra::packages::install::package_environment_with_runtime(root, &home, &tmp, &runtime)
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

/// Require `path` to live inside a checkout, for a caller whose observable
/// behavior derives from the sandbox location.
///
/// GNU `files.el' disables backups below `temporary-file-directory' and
/// `/tmp' (`normal-backup-enable-predicate'), and checkout fixtures resolve
/// their root by walking above the sandbox.  A sandbox outside the checkout
/// therefore makes a path-independent contract depend on the host.  The
/// harness refuses such a layout instead of silently recording it.
pub fn require_checkout_root(path: &Path) -> Result<PathBuf, String> {
    outermost_checkout_root(path).ok_or_else(|| {
        format!(
            "sandbox {} is not inside a checkout (no .git/.svn/.cvs above it); \
             run the MELPA suite with CARGO_TARGET_DIR unset so the MELPA cache \
             root, and every case root below it, lives inside the checkout. \
             If build output must live on another volume, leave CARGO_TARGET_DIR \
             unset and point <worktree>/target at that directory with a symlink; \
             the checkout walk uses that logical path. An absolute CARGO_TARGET_DIR \
             outside the checkout is refused. GNU backup policy and the checkout \
             fixtures derive observable state from that path.",
            path.display()
        )
    })
}

pub fn sanitize_label(label: &str) -> String {
    let sanitized = label
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' {
                character
            } else {
                '-'
            }
        })
        .collect::<String>();
    if sanitized.is_empty() {
        "scenario".to_string()
    } else {
        sanitized
    }
}

/// An editor executable used to prepare or exercise a package scenario.
#[derive(Clone, Debug)]
pub struct EmacsRuntime {
    pub name: String,
    pub executable: PathBuf,
    extra_env: Vec<(OsString, OsString)>,
    pub timeout: Duration,
    /// Set only by [`EmacsRuntime::gnu_emacs`], and only when a reference was
    /// actually attested.  `None` on this port's own runtime, where no pin
    /// applies.
    reference: Option<neomacs_parity_reference::ReferenceUse>,
}

impl EmacsRuntime {
    pub fn new(name: impl Into<String>, executable: impl Into<PathBuf>) -> Self {
        Self {
            name: name.into(),
            executable: executable.into(),
            extra_env: Vec::new(),
            timeout: DEFAULT_PROCESS_TIMEOUT,
            reference: None,
        }
    }

    pub fn neomacs() -> Self {
        Self::new("neomacs", neomacs_binary())
    }

    /// GNU Emacs oracle resolved by the workspace's one resolver and attested
    /// against `parity-reference.toml`.
    ///
    /// `neomacs_test_oracle::gnu` owns the only two inputs ---
    /// `NEOVM_FORCE_ORACLE_PATH`, else the pinned reference check on the
    /// `emacs` found on `PATH` --- and PANICS when no attested oracle is
    /// available.  Every caller is a parity test whose only possible response
    /// to an absent or mismatched oracle is to stop: a skip here would be a
    /// green run that measured nothing.
    pub fn gnu_emacs() -> Self {
        let oracle = neomacs_test_oracle::gnu::gnu_oracle();
        let mut runtime = Self::new("gnu-emacs", oracle.executable_path());
        runtime.reference = Some(oracle.reference().clone());
        runtime
    }

    /// Fallible version of [`Self::gnu_emacs`].
    pub fn try_gnu_emacs() -> Result<Self, String> {
        let oracle = neomacs_test_oracle::gnu::try_gnu_oracle().map_err(str::to_owned)?;
        let mut runtime = Self::new("gnu-emacs", oracle.executable_path());
        runtime.reference = Some(oracle.reference().clone());
        Ok(runtime)
    }

    /// What this runtime was attested to be, when it is GNU and was checked.
    ///
    /// This is what a published melpa or TUI number carries, the way ledger 210
    /// made every motion count carry its geometry.
    pub fn reference(&self) -> Option<&neomacs_parity_reference::ReferenceUse> {
        self.reference.as_ref()
    }

    pub fn with_env(mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.extra_env.push((name.into(), value.into()));
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// A command for this editor carrying ENVIRONMENT's canonical pins and
    /// this runtime's extra environment.
    pub fn command(&self, environment: &CanonicalEnvironment) -> PinnedCommand {
        let mut command = environment.command(&self.executable);
        for (name, value) in &self.extra_env {
            command.env(name, value);
        }
        command
    }
}

#[derive(Debug)]
pub enum CommandError {
    Launch(std::io::Error),
    TimedOut(Output),
    Capture(String),
}

pub fn output_with_timeout(
    command: &mut Command,
    timeout: Duration,
) -> Result<Output, CommandError> {
    output_with_timeout_in_scope(command, timeout, ProcessScope::Single)
}

/// Capture a command with a deadline that terminates its complete process tree.
///
/// Use this for adapters that intentionally launch profilers, PTYs, or
/// compositors. Ordinary single-process package probes retain
/// [`output_with_timeout`]'s narrower process ownership.
pub fn group_output_with_timeout(
    command: &mut Command,
    timeout: Duration,
) -> Result<Output, CommandError> {
    output_with_timeout_in_scope(command, timeout, ProcessScope::Group)
}

#[derive(Clone, Copy)]
enum ProcessScope {
    Single,
    Group,
}

enum ManagedChild {
    Single(std::process::Child),
    Group(GroupChild),
}

impl ManagedChild {
    fn process(&mut self) -> &mut std::process::Child {
        match self {
            Self::Single(child) => child,
            Self::Group(child) => child.inner(),
        }
    }

    fn kill(&mut self) -> std::io::Result<()> {
        match self {
            Self::Single(child) => child.kill(),
            Self::Group(child) => child.kill(),
        }
    }

    fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        match self {
            Self::Single(child) => child.wait(),
            Self::Group(child) => child.wait(),
        }
    }

    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        match self {
            Self::Single(child) => child.try_wait(),
            Self::Group(child) => child.try_wait(),
        }
    }

    fn wait_for_exit_and_output(
        &mut self,
        scope: ProcessScope,
        timeout: Duration,
        stdout_reader: &thread::JoinHandle<std::io::Result<Vec<u8>>>,
        stderr_reader: &thread::JoinHandle<std::io::Result<Vec<u8>>>,
    ) -> std::io::Result<Option<std::process::ExitStatus>> {
        match scope {
            ProcessScope::Single => self.process().wait_timeout(timeout),
            ProcessScope::Group => {
                let started = Instant::now();
                let mut leader_status = None;
                loop {
                    if leader_status.is_none() {
                        leader_status = self.try_wait()?;
                    }
                    if leader_status.is_some()
                        && stdout_reader.is_finished()
                        && stderr_reader.is_finished()
                    {
                        return Ok(leader_status);
                    }
                    let elapsed = started.elapsed();
                    let Some(remaining) = timeout.checked_sub(elapsed) else {
                        return Ok(None);
                    };
                    thread::sleep(remaining.min(Duration::from_millis(10)));
                }
            }
        }
    }
}

fn output_with_timeout_in_scope(
    command: &mut Command,
    timeout: Duration,
    scope: ProcessScope,
) -> Result<Output, CommandError> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match scope {
        ProcessScope::Single => {
            ManagedChild::Single(command.spawn().map_err(CommandError::Launch)?)
        }
        ProcessScope::Group => {
            ManagedChild::Group(command.group_spawn().map_err(CommandError::Launch)?)
        }
    };
    let stdout = child
        .process()
        .stdout
        .take()
        .ok_or_else(|| CommandError::Capture("stdout pipe was not created".to_string()))?;
    let stderr = child
        .process()
        .stderr
        .take()
        .ok_or_else(|| CommandError::Capture("stderr pipe was not created".to_string()))?;
    let stdout_reader = thread::spawn(move || read_pipe(stdout));
    let stderr_reader = thread::spawn(move || read_pipe(stderr));

    let status = match child
        .wait_for_exit_and_output(scope, timeout, &stdout_reader, &stderr_reader)
        .map_err(CommandError::Launch)?
    {
        Some(status) => status,
        None => {
            // For grouped children this terminates the complete process group
            // (or Windows job), so descendants cannot retain the output pipes.
            let _ = child.kill();
            let status = child.wait().map_err(CommandError::Launch)?;
            let stdout = stdout_reader
                .join()
                .map_err(|_| CommandError::Capture("stdout reader panicked".to_string()))?
                .map_err(|error| {
                    CommandError::Capture(format!("failed to read stdout: {error}"))
                })?;
            let stderr = stderr_reader
                .join()
                .map_err(|_| CommandError::Capture("stderr reader panicked".to_string()))?
                .map_err(|error| {
                    CommandError::Capture(format!("failed to read stderr: {error}"))
                })?;
            return Err(CommandError::TimedOut(Output {
                status,
                stdout,
                stderr,
            }));
        }
    };
    let stdout = stdout_reader
        .join()
        .map_err(|_| CommandError::Capture("stdout reader panicked".to_string()))?
        .map_err(|error| CommandError::Capture(format!("failed to read stdout: {error}")))?;
    let stderr = stderr_reader
        .join()
        .map_err(|_| CommandError::Capture("stderr reader panicked".to_string()))?
        .map_err(|error| CommandError::Capture(format!("failed to read stderr: {error}")))?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// [`output_with_timeout`] for a canonically pinned editor command.
///
/// The pinned form owns a `std::process::Command` privately, so it cannot be
/// handed to the group-scope runner; editor probes use single-process
/// ownership anyway (a package scenario's editor does not fork a tree the
/// harness has to reap).
pub fn output_with_timeout_pinned(
    command: &mut PinnedCommand,
    timeout: Duration,
) -> Result<Output, CommandError> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = ManagedChild::Single(command.spawn().map_err(CommandError::Launch)?);
    let stdout = child
        .process()
        .stdout
        .take()
        .ok_or_else(|| CommandError::Capture("stdout pipe was not created".to_string()))?;
    let stderr = child
        .process()
        .stderr
        .take()
        .ok_or_else(|| CommandError::Capture("stderr pipe was not created".to_string()))?;
    let stdout_reader = thread::spawn(move || read_pipe(stdout));
    let stderr_reader = thread::spawn(move || read_pipe(stderr));

    let status = match child
        .wait_for_exit_and_output(
            ProcessScope::Single,
            timeout,
            &stdout_reader,
            &stderr_reader,
        )
        .map_err(CommandError::Launch)?
    {
        Some(status) => status,
        None => {
            let _ = child.kill();
            let status = child.wait().map_err(CommandError::Launch)?;
            let stdout = stdout_reader
                .join()
                .map_err(|_| CommandError::Capture("stdout reader panicked".to_string()))?
                .map_err(|error| {
                    CommandError::Capture(format!("failed to read stdout: {error}"))
                })?;
            let stderr = stderr_reader
                .join()
                .map_err(|_| CommandError::Capture("stderr reader panicked".to_string()))?
                .map_err(|error| {
                    CommandError::Capture(format!("failed to read stderr: {error}"))
                })?;
            return Err(CommandError::TimedOut(Output {
                status,
                stdout,
                stderr,
            }));
        }
    };
    let stdout = stdout_reader
        .join()
        .map_err(|_| CommandError::Capture("stdout reader panicked".to_string()))?
        .map_err(|error| CommandError::Capture(format!("failed to read stdout: {error}")))?;
    let stderr = stderr_reader
        .join()
        .map_err(|_| CommandError::Capture("stderr reader panicked".to_string()))?
        .map_err(|error| CommandError::Capture(format!("failed to read stderr: {error}")))?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn read_pipe(mut pipe: impl Read) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub use neomacs_infra::packages::elisp_string;
pub use neomacs_infra::packages::install::{
    deterministic_process_environment, package_preparation_run_id,
    publish_package_preparation_failure,
};
/// The path to the `neomacs` binary.
///
/// `NEOMACS_BIN` wins. Otherwise `NEOVM_BINARY_PATH` is the oracle harness
/// path, so a private `CARGO_TARGET_DIR` does not fall through to the
/// worktree `target/release-fast` stamp. The workspace binary is the last resort.
///
/// The resolved binary is attested against its fresh-build stamp before it is
/// returned.  A MELPA/treesit probe that spawns an editor whose Lisp tree was
/// synced, stripped or regenerated after the build measures a bootstrap, not
/// the product: the treesit oracle family once spawned an unattested editor
/// from an ad-hoc nextest filter because this resolver read `NEOMACS_BIN`
/// without checking the stamp, and six oracle tests appeared to diverge from
/// GNU until a fresh build was run.  The check is the same cached verification
/// the oracle and TUI harnesses use: one full content check per nextest run,
/// keyed by the stamp's sha256 and `NEXTEST_RUN_ID`;
/// `NEOVM_SKIP_FRESH_BUILD_STAMP=<non-empty>` is the shared documented
/// override and its value is echoed.
pub fn neomacs_binary() -> PathBuf {
    let neomacs_bin = std::env::var_os("NEOMACS_BIN");
    let neovm_binary_path = std::env::var_os("NEOVM_BINARY_PATH");
    let cargo_target_dir = std::env::var_os("CARGO_TARGET_DIR");
    let binary = resolve_neomacs_binary(
        neomacs_bin.as_deref(),
        neovm_binary_path.as_deref(),
        cargo_target_dir.as_deref(),
        &workspace_root(),
    );
    attested_neomacs_binary(binary)
}

/// Pick the editor binary without reading the process environment.
///
/// Split from [`neomacs_binary`] so the order can be tested without the
/// attestation cache, which records one verdict per process.
pub(crate) fn resolve_neomacs_binary(
    neomacs_bin: Option<&OsStr>,
    neovm_binary_path: Option<&OsStr>,
    cargo_target_dir: Option<&OsStr>,
    workspace: &Path,
) -> PathBuf {
    neomacs_bin
        .map(PathBuf::from)
        .or_else(|| neovm_binary_path.map(PathBuf::from))
        .unwrap_or_else(|| {
            neomacs_test_env::default_neomacs_binary_in(
                workspace,
                cargo_target_dir,
                std::env::consts::EXE_SUFFIX,
            )
        })
}

/// [`neomacs_binary`]'s attestation half, split out so the pinning test can
/// point it at a temporary binary and Lisp tree without mutating the process
/// environment.
pub(crate) fn attest_binary(binary: &Path, runtime_root: &Path) -> Result<(), String> {
    let lisp_root = runtime_root.join("lisp");
    neomacs_test_env::fresh_build_stamp::verify(binary, &lisp_root).map(|_| ())
}

fn attested_neomacs_binary(binary: PathBuf) -> PathBuf {
    static ATTESTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    ATTESTED.get_or_init(|| {
        // The runtime tree is the one the spawned editor reads: an
        // out-of-tree or staged runtime is selected by NEOMACS_RUNTIME_ROOT.
        let runtime_root = std::env::var_os("NEOMACS_RUNTIME_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(workspace_root);
        if let Err(message) = attest_binary(&binary, &runtime_root) {
            panic!("{message}");
        }
    });
    binary
}

/// Environment entry exported by a prepared package set.
pub type PackageEnvironmentEntry = (OsString, OsString);

pub(crate) fn os_string(value: &OsStr) -> OsString {
    value.to_os_string()
}

#[cfg(test)]
mod tests;
