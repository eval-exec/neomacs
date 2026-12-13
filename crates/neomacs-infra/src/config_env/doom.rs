//! The Doom Emacs fixture: a GNU-bootstrapped (`bin/doom sync`), sealed
//! Doom checkout that sessions mount via `--init-directory`, with
//! writable state redirected through Doom's native `DOOMLOCALDIR`.

use super::ConfigEnvironment;
use super::common::{self, Spec};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Environment variable naming an operator's Doom checkout to copy instead
/// of cloning the pinned spec.  The operator's tree is never sealed or
/// written: materialization copies it into the cache first.
pub const DOOM_ROOT_OVERRIDE: &str = "NEOMACS_INFRA_DOOM_ROOT";

/// The pinned provenance of the Doom fixture, from `doom-spec.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoomSpec {
    pub repo: String,
    pub revision: String,
    /// The `PACKAGES` pin from the spec, if one is recorded.
    pub packages: Option<String>,
    /// Explicit per-repo commit lock table from `[straight_pins]` in
    /// `doom-spec.toml`, seeded into `straight/versions/default.el` prior to
    /// `bin/doom sync`.
    pub straight_pins: BTreeMap<String, String>,
}

impl DoomSpec {
    fn load() -> Result<Self, String> {
        let spec = Spec::load("doom")?;
        // The pin that applies to this host; a macOS or Windows bootstrap
        // installs a different package set from Linux.
        let packages = spec.host_packages().map(str::to_owned);
        Ok(Self {
            repo: spec.repo,
            revision: spec.revision,
            packages,
            straight_pins: spec.straight_pins,
        })
    }
}

/// Where a materialization takes the Doom tree from.
#[derive(Debug, Clone)]
pub enum DoomSource {
    /// Clone the pinned `doom-spec.toml` revision (network).
    Pinned,
    /// Copy an operator's checkout (its provenance is recorded, but the
    /// fixture identity is still the pinned revision).
    Operator(PathBuf),
}

impl DoomSource {
    /// The source a bare `materialize` uses: the operator override when
    /// set, else the pinned spec.
    pub fn resolve() -> Result<Self, String> {
        match std::env::var_os(DOOM_ROOT_OVERRIDE) {
            Some(path) => Ok(Self::Operator(PathBuf::from(path))),
            None => Ok(Self::Pinned),
        }
    }
}

/// A materialized, sealed Doom fixture.  Cheap to reopen: [`Self::open`]
/// only checks the manifest and the seal.
#[derive(Debug, Clone)]
pub struct DoomEnvironment {
    pub(super) root: PathBuf,
}

impl DoomEnvironment {
    /// The sealed fixture for the pinned revision, if materialized.
    /// `None` makes callers skip fast rather than build.
    pub fn open() -> Option<Self> {
        let spec = DoomSpec::load().ok()?;
        let root = common::fixture_root("doom", &spec.revision);
        if !common::is_open_fixture(&root) {
            return None;
        }
        // The pin is load-bearing: a fixture that exists but no longer
        // matches the recorded package identity must stop the suite, not
        // skip it, so `open` panics with the fix named rather than
        // answering None (which callers read as "fixture absent").
        let identity = common::load_sealed_packages(&root)
            .unwrap_or_else(|error| panic!("doom fixture unusable: {error}"));
        if let Err(error) = common::check_package_pin_with_expected(
            spec.packages.as_deref(),
            "doom",
            &identity,
            Some(&spec.straight_pins),
        ) {
            panic!("doom fixture unusable: {error}");
        }
        Some(Self { root })
    }

    /// Bootstrap the fixture with GNU Emacs and seal it.  Safe to re-run:
    /// an already-sealed fixture for the pinned revision is reused.

    pub fn materialize(source: DoomSource) -> Result<Self, String> {
        let spec = DoomSpec::load()?;
        let root = common::fixture_root("doom", &spec.revision);
        if common::is_open_fixture(&root) {
            if common::load_sealed_packages(&root).is_ok() {
                return Ok(Self { root });
            }
            // A fixture sealed under a retired PACKAGES schema (schema 1 or 2)
            // cannot be opened or re-pinned; unseal and rebuild it cleanly.
            common::remove_sealed_tree(&root)?;
        }
        if root.exists() {
            // An unsealed leftover of a failed materialization.
            common::remove_sealed_tree(&root)?;
        }
        let tree = root.join("tree");
        let home = root.join("home");
        fs::create_dir_all(&tree).map_err(|error| format!("create {}: {error}", tree.display()))?;
        fs::create_dir_all(&home).map_err(|error| format!("create {}: {error}", home.display()))?;

        match source {
            DoomSource::Pinned => common::shallow_fetch(&spec.repo, &spec.revision, &tree)?,
            DoomSource::Operator(ref path) => {
                common::copy_tree(path, &tree)?;
            }
        }

        // Files copied from an operator checkout bake the operator's
        // absolute paths and system fingerprint into the generated
        // profile/envvar state, which then dangles or trips "system has
        // changed" prompts once the tree lives here.  Drop every
        // generated child of .local — keeping only the straight/ package
        // builds — so the sync below regenerates them at the fixture's
        // own location.
        let local = tree.join(".local");
        fs::create_dir_all(&local)
            .map_err(|error| format!("create {}: {error}", local.display()))?;
        let entries =
            fs::read_dir(&local).map_err(|error| format!("read {}: {error}", local.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| format!("read {}: {error}", local.display()))?;
            if entry.file_name() == "straight" {
                continue;
            }
            let path = entry.path();
            fs::remove_dir_all(&path)
                .map_err(|error| format!("remove {}: {error}", path.display()))?;
        }

        // Seed straight.el's version lockfile (`versions/default.el`) from
        // `doom-spec.toml`'s `[straight_pins]` BEFORE `bin/doom sync` so even
        // transitive dependencies that Doom does not `:pin` explicitly (e.g.
        // `dash.el` from `smartparens`, `xref` from `project`) check out their
        // exact pinned commits rather than floating on upstream `master`.
        if !spec.straight_pins.is_empty() {
            let versions_dir = local.join("straight/versions");
            fs::create_dir_all(&versions_dir)
                .map_err(|error| format!("create {}: {error}", versions_dir.display()))?;
            let lockfile = versions_dir.join("default.el");
            #[expect(
                clippy::disallowed_methods,
                reason = "Doom fixture content written into a new tree before seal. The seal records use write_atomically."
            )]
            fs::write(
                &lockfile,
                super::package_state::format_straight_lockfile(&spec.straight_pins),
            )
            .map_err(|error| format!("write {}: {error}", lockfile.display()))?;
        }

        // GNU Emacs generates every derived file — autoloads, package
        // builds, caches — so the fixture is canonical, not GNU-shaped
        // guesswork.  HOME and DOOMLOCALDIR keep the bootstrap inside the
        // fixture.  A full `doom sync` regenerates the wiped profile; the
        // one prompt it can raise ("system has changed … rebuild?") is
        // answered by piped stdin, and answering yes rebuilds the
        // packages against this fixture's Emacs — the canonicalization
        // this step exists for.
        let local_dir = tree.join(".local");
        let mut child = Command::new("sh")
            .arg(tree.join("bin/doom"))
            .args(["sync"])
            .env("EMACSDIR", &tree)
            .env("HOME", &home)
            .env("DOOMLOCALDIR", &local_dir)
            .env_remove("DOOMDIR")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .map_err(|error| format!("spawn bin/doom sync: {error}"))?;
        use std::io::Write as _;
        if let Some(stdin) = child.stdin.as_mut() {
            writeln!(stdin, "y").map_err(|error| format!("answer bin/doom prompt: {error}"))?;
        }
        let status = child
            .wait()
            .map_err(|error| format!("wait bin/doom sync: {error}"))?;
        if !status.success() {
            return Err("bin/doom sync failed during materialization".to_owned());
        }

        let source_note = match &source {
            DoomSource::Pinned => format!("{} @ {}", spec.repo, spec.revision),
            DoomSource::Operator(path) => {
                format!("operator copy of {} (@ {})", path.display(), spec.revision)
            }
        };
        // Record the installed-package identity before sealing: the
        // INVENTORY covers the record itself, and this is the only honest
        // moment to observe what the bootstrap actually produced.
        let packages = super::package_state::PackageStateIdentity::from_fixture(&root)?;
        #[expect(
            clippy::disallowed_methods,
            reason = "Doom fixture content written into a new tree before seal. The seal records use write_atomically."
        )]
        fs::write(root.join(common::PACKAGES_FILE), packages.to_record())
            .map_err(|error| format!("write {}: {error}", common::PACKAGES_FILE))?;
        common::manifest_and_seal(&root, "doom", &source_note)?;
        common::is_open_fixture(&root)
            .then_some(Self { root })
            .ok_or_else(|| "sealed fixture did not reopen".to_owned())
    }
}

impl ConfigEnvironment for DoomEnvironment {
    fn name(&self) -> &'static str {
        "doom"
    }

    fn tree(&self) -> PathBuf {
        self.root.join("tree")
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    /// Seed one session's state directory.  [`Self::session_env`] points
    /// the session's `DOOMLOCALDIR` at `<state>/.doom-local`; Doom reads
    /// its per-Emacs-version profile init and loaddefs from there, so a
    /// fresh directory reads as "never synced".  The fixture's small
    /// generated state (`.local/{cache,etc,state}`, a few MB) is copied
    /// in, while the multi-hundred-MB `straight/` package builds are
    /// shared by symlink.
    fn prepare_session_state(&self, session_state: &Path) -> Result<(), String> {
        let local = session_state.join(".doom-local");
        fs::create_dir_all(&local)
            .map_err(|error| format!("create {}: {error}", local.display()))?;
        for name in ["cache", "etc", "state"] {
            let source = self.tree().join(".local").join(name);
            if source.is_dir() {
                common::copy_tree_writable(&source, &local.join(name))?;
            }
        }
        let straight = self.tree().join(".local").join("straight");
        let link = local.join("straight");
        if straight.is_dir() && !link.exists() {
            super::common::symlink(&straight, &link)
                .map_err(|error| format!("symlink {}: {error}", link.display()))?;
        }
        Ok(())
    }

    fn session_env(&self, session_state: &Path) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
        let mut env = vec![
            ("HOME".into(), self.home().as_os_str().to_owned()),
            (
                "DOOMLOCALDIR".into(),
                session_state.join(".doom-local").into_os_string(),
            ),
        ];
        env.extend(super::session_xdg_env(session_state));
        env
    }

    fn session_args(&self) -> Vec<String> {
        vec![
            "--init-directory".to_owned(),
            self.tree().to_string_lossy().into_owned(),
        ]
    }

    fn package_state(
        &self,
    ) -> Result<crate::config_env::package_state::PackageStateIdentity, String> {
        common::load_sealed_packages(&self.root)
    }

    fn verify_deep(&self) -> Result<crate::config_env::inventory::Drift, String> {
        common::verify_sealed_fixture(&self.root)
    }
}

/// [`DoomEnvironment::open`] for callers that want the resolution status.
pub fn doom_status() -> Result<String, String> {
    if DoomEnvironment::open().is_some() {
        return Ok("materialized and sealed".to_owned());
    }
    DoomSpec::load()?;
    match DoomSource::resolve() {
        Ok(source) => Err(format!(
            "not materialized (would build from {})",
            match source {
                DoomSource::Pinned => "the pinned doom-spec.toml clone".to_owned(),
                DoomSource::Operator(path) => format!("operator checkout {}", path.display()),
            }
        )),
        Err(error) => Err(error),
    }
}
