use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::{
    QUIET_NATIVE_COMP_EVAL, RawTerminalSnapshot, TuiLaunch, TuiRecordingScope, TuiSession,
    assert_raw_terminal_snapshots_eq, compare_session_displays,
};

use neomacs_melpa_test_support::{EmacsRuntime, MelpaSandbox, PreparedPackageSet};

use crate::git_fixture::{GIT_ENV_LEAKS, GIT_FIXTURE_ENV, GitFixture, GitFixtureSpec};

/// Terminal color capability shared by both editors in a package parity pair.
///
/// Keeping the supported profiles closed prevents a test from accidentally
/// changing GNU and Neomacs through unrelated environment overrides.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TerminalProfile {
    Indexed256,
    #[default]
    TrueColor,
}

/// Observable terminal-state contract for a package display checkpoint.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum PackageDisplayContract {
    /// Compare visible text, geometry, cursor, faces, and resolved RGB colors.
    #[default]
    ExactDisplay,
    /// Compare the terminal's raw cell state, including indexed color values.
    RawTerminal,
}

/// Startup deadlines for a symmetric package TUI pair.
///
/// Most scenarios should use [`Self::same`]. A slower Neomacs startup must be
/// declared explicitly at the call site instead of being hidden in the
/// harness.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PairTimeout {
    Same(Duration),
    PerEditor { gnu: Duration, neomacs: Duration },
}

impl PairTimeout {
    pub const fn same(timeout: Duration) -> Self {
        assert!(
            timeout.checked_sub(crate::MIN_HANG_CAP).is_some(),
            "PairTimeout::same requires a hang-cap >= MIN_HANG_CAP (5s)"
        );
        Self::Same(timeout)
    }

    pub const fn per_editor(gnu: Duration, neomacs: Duration) -> Self {
        assert!(
            gnu.checked_sub(crate::MIN_HANG_CAP).is_some()
                && neomacs.checked_sub(crate::MIN_HANG_CAP).is_some(),
            "PairTimeout::per_editor requires hang-caps >= MIN_HANG_CAP (5s)"
        );
        Self::PerEditor { gnu, neomacs }
    }

    const fn split(self) -> (Duration, Duration) {
        let (gnu, neomacs) = match self {
            Self::Same(timeout) => (timeout, timeout),
            Self::PerEditor { gnu, neomacs } => (gnu, neomacs),
        };
        assert!(
            gnu.checked_sub(crate::MIN_HANG_CAP).is_some()
                && neomacs.checked_sub(crate::MIN_HANG_CAP).is_some(),
            "PairTimeout requires hang-caps >= MIN_HANG_CAP (5s)"
        );
        (gnu, neomacs)
    }
}

/// The startup observation that makes a spawned pair safe to drive.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReadinessCheckpoint {
    description: String,
    timeout: PairTimeout,
}

impl ReadinessCheckpoint {
    pub fn new(description: impl Into<String>, timeout: PairTimeout) -> Self {
        Self {
            description: description.into(),
            timeout,
        }
    }
}

/// A complete-display assertion selected deliberately by a package scenario.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DisplayCheckpoint {
    label: String,
    contract: PackageDisplayContract,
}

impl DisplayCheckpoint {
    /// Create the ordinary complete-screen contract: exact visible display
    /// parity after terminal colors have been resolved to RGB.
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            contract: PackageDisplayContract::ExactDisplay,
        }
    }

    pub fn raw_terminal(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            contract: PackageDisplayContract::RawTerminal,
        }
    }
}

/// Builder for one package fixture launched against GNU Emacs and Neomacs.
pub struct PackageTuiScenario {
    label: String,
    packages: PreparedPackageSet,
    terminal_profile: TerminalProfile,
    git_fixture: Option<GitFixtureSpec>,
}

impl PackageTuiScenario {
    pub fn new(label: impl Into<String>, packages: &PreparedPackageSet) -> Self {
        Self {
            label: label.into(),
            // Interactive TUI package scenarios (such as Magit) load packages
            // from `.el` source while invoking `byte-compile` via `cl-generic`;
            // preload the editor's compiled byte-compiler before restricting
            // `load-suffixes` to avoid GNU's load-time self-compilation noise
            // without changing batch MELPA parity harnesses.
            packages: packages.clone().with_preloaded_compiled_bytecomp(),
            terminal_profile: TerminalProfile::default(),
            git_fixture: None,
        }
    }

    #[must_use]
    pub fn terminal_profile(mut self, terminal_profile: TerminalProfile) -> Self {
        self.terminal_profile = terminal_profile;
        self
    }

    /// Build `spec`'s repository inside each peer's sandbox before it boots and
    /// point that peer's prelude at it through [`GIT_FIXTURE_ENV`].
    ///
    /// Each peer gets its own repository -- a pair must not share a working
    /// tree -- and the sandbox's drop removes it, so the fixture is never
    /// visible outside the test that asked for it.
    #[must_use]
    pub fn git_fixture(mut self, spec: GitFixtureSpec) -> Self {
        self.git_fixture = Some(spec);
        self
    }

    /// Spawn both peers, but expose no sessions until readiness is observed.
    fn spawn(self) -> Result<StartingPackageTuiPair, String> {
        StartingPackageTuiPair::spawn(
            &self.label,
            &self.packages,
            self.terminal_profile,
            self.git_fixture,
        )
    }

    pub fn spawn_when_ready<F>(
        self,
        checkpoint: ReadinessCheckpoint,
        predicate: F,
    ) -> Result<PackageTuiPair, String>
    where
        F: Fn(&[String]) -> bool,
    {
        self.spawn()?.wait_until_ready(checkpoint, predicate)
    }
}

/// A pair whose processes exist but have not both reached their first screen.
///
/// Its sessions are deliberately private. Consuming
/// [`Self::wait_until_ready`] is the only conversion to a drivable pair.
struct StartingPackageTuiPair {
    label: String,
    gnu: TuiSession,
    neo: TuiSession,
    gnu_sandbox: MelpaSandbox,
    neo_sandbox: MelpaSandbox,
}

pub struct PackageTuiPair {
    /// Direct oracle access for package-specific asynchronous observation.
    /// Prefer the symmetric helpers for ordinary actions.
    pub gnu: TuiSession,
    /// Direct implementation access for package-specific asynchronous
    /// observation. Prefer the symmetric helpers for ordinary actions.
    pub neo: TuiSession,
    label: String,
    _gnu_sandbox: MelpaSandbox,
    _neo_sandbox: MelpaSandbox,
}

impl StartingPackageTuiPair {
    fn spawn(
        label: &str,
        packages: &PreparedPackageSet,
        terminal_profile: TerminalProfile,
        git_fixture: Option<GitFixtureSpec>,
    ) -> Result<Self, String> {
        let display_env = SymmetricDisplayEnvironment::from(terminal_profile);
        let gnu_runtime = EmacsRuntime::gnu_emacs();
        let neo_runtime = EmacsRuntime::neomacs();
        let gnu_identity = canonical_executable_identity(&gnu_runtime.executable)?;
        let neo_identity = canonical_executable_identity(&neo_runtime.executable)?;
        validate_distinct_editor_identities(
            &gnu_identity,
            &neo_identity,
            env::var_os("UPDATE_EXPECT").as_deref() == Some(OsStr::new("1")),
        )?;
        let gnu_sandbox = MelpaSandbox::new_with_short_home(&format!("{label}-tui-gnu"))?;
        let neo_sandbox = MelpaSandbox::new_with_short_home(&format!("{label}-tui-neo"))?;
        let gnu_startup_file = packages.write_startup_file(gnu_sandbox.root())?;
        let neo_startup_file = packages.write_startup_file(neo_sandbox.root())?;
        let gnu_git = create_git_fixture(&gnu_sandbox, git_fixture)?;
        let neo_git = create_git_fixture(&neo_sandbox, git_fixture)?;

        let gnu_launch = with_git_fixture(
            editor_launch(
                gnu_runtime,
                &gnu_sandbox,
                packages,
                &gnu_startup_file,
                &display_env,
                true,
            ),
            gnu_git.as_ref(),
        );
        let neo_launch = with_git_fixture(
            editor_launch(
                neo_runtime,
                &neo_sandbox,
                packages,
                &neo_startup_file,
                &display_env,
                false,
            ),
            neo_git.as_ref(),
        );

        let recording_scope = TuiRecordingScope::new("neomacs-melpa-tests", label);
        Ok(Self {
            label: label.to_owned(),
            gnu: TuiSession::spawn_launch_in_scope(gnu_launch, "GNU", recording_scope.clone()),
            neo: TuiSession::spawn_launch_in_scope(neo_launch, "NEO", recording_scope),
            gnu_sandbox,
            neo_sandbox,
        })
    }

    pub fn wait_until_ready<F>(
        mut self,
        checkpoint: ReadinessCheckpoint,
        predicate: F,
    ) -> Result<PackageTuiPair, String>
    where
        F: Fn(&[String]) -> bool,
    {
        let (gnu_timeout, neomacs_timeout) = checkpoint.timeout.split();
        wait_session_until(&mut self.gnu, gnu_timeout, &predicate);
        wait_session_until(&mut self.neo, neomacs_timeout, &predicate);

        let gnu_grid = self.gnu.text_grid();
        let neo_grid = self.neo.text_grid();
        let mut failures = Vec::new();
        if !predicate(&gnu_grid) {
            failures.push(format!("GNU screen:\n{}", gnu_grid.join("\n")));
        }
        if !predicate(&neo_grid) {
            failures.push(format!("Neomacs screen:\n{}", neo_grid.join("\n")));
        }
        if !failures.is_empty() {
            return Err(format!(
                "package TUI scenario {:?} timed out waiting for {}:\n{}",
                self.label,
                checkpoint.description,
                failures.join("\n\n")
            ));
        }

        let marker = format!("ready: {}", checkpoint.description);
        self.gnu.mark_recording(&marker);
        self.neo.mark_recording(&marker);

        Ok(PackageTuiPair {
            label: self.label,
            gnu: self.gnu,
            neo: self.neo,
            _gnu_sandbox: self.gnu_sandbox,
            _neo_sandbox: self.neo_sandbox,
        })
    }
}

fn wait_session_until<F>(session: &mut TuiSession, timeout: Duration, predicate: &F)
where
    F: Fn(&[String]) -> bool,
{
    session.read_until(timeout, predicate);
}

impl PackageTuiPair {
    /// Apply the same operation to GNU Emacs and Neomacs, in that order.
    pub fn drive_both(&mut self, mut operation: impl FnMut(&mut TuiSession)) {
        operation(&mut self.gnu);
        operation(&mut self.neo);
    }

    pub fn resize_both(&mut self, rows: u16, columns: u16) {
        self.drive_both(|session| session.resize(rows, columns));
    }

    pub fn send_both(&mut self, input: &[u8]) {
        self.drive_both(|session| session.send(input));
    }

    pub fn send_key_both(&mut self, key: &str) {
        self.drive_both(|session| session.send_key(key));
    }

    pub fn send_keys_both(&mut self, keys: &str) {
        self.drive_both(|session| session.send_keys(keys));
    }

    pub fn settle_both(&mut self, timeout: Duration) {
        self.drive_both(|session| session.read(timeout));
    }

    pub fn assert_display(&mut self, checkpoint: DisplayCheckpoint) {
        let label = format!(
            "{}: {} ({}; {})",
            self.label, checkpoint.label, self.gnu.name, self.neo.name
        );
        let marker = format!("display: {}", checkpoint.label);
        self.gnu.mark_recording(&marker);
        self.neo.mark_recording(&marker);
        match checkpoint.contract {
            PackageDisplayContract::ExactDisplay => {
                let report = compare_session_displays(&self.gnu, &self.neo);
                assert!(
                    report.is_satisfied(),
                    "{label} violated exact display parity:\n{:#?}",
                    report.unexpected()
                );
            }
            PackageDisplayContract::RawTerminal => {
                let gnu = RawTerminalSnapshot::capture_full_screen(self.gnu.screen());
                let neomacs = RawTerminalSnapshot::capture_full_screen(self.neo.screen());
                assert_raw_terminal_snapshots_eq(&label, &gnu, &neomacs);
            }
        }
    }
}

fn canonical_executable_identity(executable: &Path) -> Result<PathBuf, String> {
    let resolved = if executable.components().count() > 1 || executable.is_absolute() {
        executable.to_path_buf()
    } else {
        let path = env::var_os("PATH").ok_or_else(|| {
            format!("package TUI cannot resolve executable {executable:?}: PATH is absent")
        })?;
        env::split_paths(&path)
            .map(|directory| directory.join(executable))
            .find(|candidate| candidate.is_file())
            .ok_or_else(|| {
                format!("package TUI cannot resolve executable {executable:?} through PATH")
            })?
    };
    fs::canonicalize(&resolved).map_err(|error| {
        format!(
            "package TUI cannot canonicalize editor executable {}: {error}",
            resolved.display()
        )
    })
}

fn validate_distinct_editor_identities(
    gnu: &Path,
    neo: &Path,
    allow_equal_for_expect_update: bool,
) -> Result<(), String> {
    if gnu == neo && !allow_equal_for_expect_update {
        return Err(format!(
            "package TUI GNU and Neo executables resolve to the same binary {}; set UPDATE_EXPECT=1 only for deliberate GNU snapshot calibration",
            gnu.display()
        ));
    }
    Ok(())
}

/// A validated display environment applied identically to both real editors.
///
/// The PTY owner already fixes `TERM`; package tests may only make `COLORTERM`
/// explicit or deliberately remove its inherited value.  One owned plan is
/// shared by both launch builders so the type prevents accidentally configuring
/// just one peer.
#[derive(Debug, Default, Eq, PartialEq)]
struct SymmetricDisplayEnvironment {
    set: Vec<(OsString, OsString)>,
    remove: Vec<OsString>,
}

impl From<TerminalProfile> for SymmetricDisplayEnvironment {
    fn from(profile: TerminalProfile) -> Self {
        match profile {
            TerminalProfile::Indexed256 => Self {
                set: Vec::new(),
                remove: vec![OsString::from("COLORTERM")],
            },
            TerminalProfile::TrueColor => Self {
                set: vec![(OsString::from("COLORTERM"), OsString::from("truecolor"))],
                remove: Vec::new(),
            },
        }
    }
}

impl SymmetricDisplayEnvironment {
    fn set_entries(&self) -> impl Iterator<Item = (&OsStr, &OsStr)> {
        self.set
            .iter()
            .map(|(key, value)| (key.as_os_str(), value.as_os_str()))
    }

    fn removed_entries(&self) -> impl Iterator<Item = &OsStr> {
        self.remove.iter().map(OsString::as_os_str)
    }
}

/// Create the scenario's git fixture inside `sandbox`, when it asked for one.
///
/// The sandbox owns the tree, so the fixture needs no guard of its own: the
/// pair's drop removes the repository along with everything else in it.
fn create_git_fixture(
    sandbox: &MelpaSandbox,
    spec: Option<GitFixtureSpec>,
) -> Result<Option<GitFixture>, String> {
    spec.map(|spec| GitFixture::create(sandbox.root(), &spec))
        .transpose()
}

/// Hand a peer the path of its fixture, for the prelude to read.
fn with_git_fixture(launch: TuiLaunch, fixture: Option<&GitFixture>) -> TuiLaunch {
    match fixture {
        Some(fixture) => launch.env(GIT_FIXTURE_ENV, fixture.path()),
        None => launch,
    }
}

/// Host desktop D-Bus session variables that must not leak into package TUI
/// sandboxes.  A leaked `DBUS_SESSION_BUS_ADDRESS` lets GNU Emacs's
/// `tramp-gvfs.el:121-129` connect to the host bus on lazy Tramp loads (e.g.
/// the first `M-x helm-pydoc`) and run `tramp-process-running-p`
/// (`lisp/net/tramp.el:7342-7356`) three times over every PID on the host in
/// interpreted Elisp (>2 s idle, >12 s under parallel suite load).  Tests that
/// intentionally exercise D-Bus (such as `clatter_test`) spawn their own
/// private bus instead of using `PackageTuiScenario`.
const DBUS_ENV_LEAKS: &[&str] = &[
    "DBUS_SESSION_BUS_ADDRESS",
    "DBUS_STARTER_ADDRESS",
    "DBUS_STARTER_BUS_TYPE",
];

fn editor_launch(
    runtime: EmacsRuntime,
    sandbox: &MelpaSandbox,
    packages: &PreparedPackageSet,
    startup_file: &Path,
    display_env: &SymmetricDisplayEnvironment,
    gnu: bool,
) -> TuiLaunch {
    let mut launch = TuiLaunch::new(runtime.executable.as_os_str())
        .with_uncertified_startup()
        .args(["-nw", "-Q"]);
    if gnu {
        launch = launch
            .arg("-no-comp-spawn")
            .arg(QUIET_NATIVE_COMP_EVAL)
            .args(crate::gnu_whole_paste_args());
    }
    let mut launch = launch
        .arg("--load")
        .arg(startup_file.as_os_str())
        .envs(sandbox.process_environment())
        .envs(packages.process_environment())
        .envs(display_env.set_entries())
        .env_remove("EMACSLOADPATH")
        .env("TERM", "screen-256color")
        .current_dir(sandbox.root());
    for key in display_env.removed_entries() {
        launch = launch.env_remove(key);
    }
    // The host's git redirects must not reach the editor either: a leaked
    // `GIT_DIR` aims magit's own git commands at another repository, and the
    // system gitconfig can change what the expected grids show.
    for leak in GIT_ENV_LEAKS {
        launch = launch.env_remove(*leak);
    }
    for leak in DBUS_ENV_LEAKS {
        launch = launch.env_remove(*leak);
    }
    launch.env("GIT_CONFIG_NOSYSTEM", "1")
}

#[cfg(test)]
#[path = "package_scenario/tests/package_scenario_test.rs"]
mod tests;
