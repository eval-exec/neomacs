//! The lifecycle every configuration fixture shares, written once.
//!
//! A fixture is staged under `target/infra/<name>-<rev12>/`, bootstrapped
//! by GNU Emacs (so every derived file is canonical, not GNU-shaped
//! guesswork), recorded in a `MANIFEST`, and then **sealed** read-only —
//! after which any write from an editor mounting it fails loudly instead
//! of silently dirtying it for every other session.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Whether `root` carries the seal: every write bit cleared.
///
/// The seal is a Unix permission-bits property, so a host without them
/// cannot hold a sealed fixture.  Answering `false` there keeps the
/// fixture *absent* rather than accepted-unsealed, which is what lets an
/// environment's `open` skip instead of running a suite against a
/// writable tree.
pub fn is_sealed(root: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(root)
            .map(|meta| meta.permissions().mode() & 0o222 == 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        let _ = root;
        false
    }
}

/// Link `target` at `link`.
///
/// Unix has one call; Windows splits it into file and directory forms and
/// wants a privilege a fixture cannot assume.  The refusal is unreachable
/// today -- `seal` stops a materialization before any copying starts --
/// but the crate still has to compile for the workspace's Windows
/// `cargo check`.
#[cfg(unix)]
pub fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    #[expect(
        clippy::disallowed_methods,
        reason = "config-fixture seam: this is the crate's one symlink creation for a fixture tree it is materialising, before the tree is sealed."
    )]
    let created = std::os::unix::fs::symlink(target, link);
    created
}

#[cfg(not(unix))]
pub fn symlink(_target: &Path, _link: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "symlinks are unavailable on this platform",
    ))
}

/// Overrides the fixture cache location (defaults to
/// `<workspace>/target/infra`).
pub const INFRA_CACHE_OVERRIDE: &str = "NEOMACS_INFRA_CACHE";

/// The pinned provenance of one fixture, from its `<name>-spec.toml`
/// beside this crate's manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    pub repo: String,
    pub revision: String,
    /// The SHA-256 of the sealed fixture's `PACKAGES` record, from the
    /// legacy `packages = "<digest>"` line, which is the Linux pin only.
    /// `None` means no legacy Linux pin; a host's own pin lives in
    /// [`Self::platform_packages`] and is read through
    /// [`Self::host_packages`].
    pub packages: Option<String>,
    /// Host-scoped pins from `packages_<os> = "<digest>"` lines.
    ///
    /// A config framework installs OS-specific packages (Doom's straight
    /// recipes differ on Darwin and Windows), so one package identity
    /// cannot describe every host. The digest is whatever the bootstrap
    /// produced on that host family; an absent host pin is unpinned, and
    /// `infra status` reports it.
    pub platform_packages: BTreeMap<String, String>,
    /// Explicit per-repository git commit pins from an optional
    /// `[straight_pins]` table (e.g. `"dash.el" = "<40-hex-sha>"`).
    ///
    /// Seeded into `straight/versions/default.el` before `bin/doom sync` so
    /// even transitive dependencies with no upstream `:pin` check out their
    /// exact locked commit instead of floating on upstream `master`, and used
    /// by `check_package_pin_with_expected` to report per-repo drift on any
    /// pin mismatch.
    pub straight_pins: BTreeMap<String, String>,
}

fn is_valid_git_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Spec {
    pub fn load(name: &str) -> Result<Self, String> {
        Self::load_from(&crate::crate_root!(), name)
    }

    /// [`Self::load`] anchored at an explicit spec directory — the seam the
    /// pin tests use; production resolves against this crate's manifest.
    pub fn load_from(manifest_dir: &Path, name: &str) -> Result<Self, String> {
        let path = manifest_dir.join(format!("{name}-spec.toml"));
        let text = fs::read_to_string(&path)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        let mut repo = None;
        let mut revision = None;
        let mut packages = None;
        let mut platform_packages = BTreeMap::new();
        let mut straight_pins = BTreeMap::new();
        let mut in_straight_pins = false;
        for (line_no, raw_line) in text.lines().enumerate() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                let section = &line[1..line.len() - 1].trim();
                if *section == "straight_pins" {
                    in_straight_pins = true;
                    continue;
                }
                return Err(format!(
                    "{name}-spec.toml:{}: unknown section [{section}]",
                    line_no + 1
                ));
            }
            if in_straight_pins {
                let (raw_key, raw_val) = line.split_once(" = ").ok_or_else(|| {
                    format!(
                        "{name}-spec.toml:{}: invalid [straight_pins] entry {line:?}",
                        line_no + 1
                    )
                })?;
                let key = raw_key.trim().trim_matches('"');
                let val = raw_val.trim().trim_matches('"');
                if key.is_empty() || !is_valid_git_sha(val) {
                    return Err(format!(
                        "{name}-spec.toml:{}: [straight_pins] entry for {key:?} must be a 40-char lowercase hex git SHA, got {val:?}",
                        line_no + 1
                    ));
                }
                straight_pins.insert(key.to_owned(), val.to_owned());
                continue;
            }
            if let Some(value) = line.strip_prefix("repo = ") {
                repo = Some(value.trim_matches('"').to_owned());
            } else if let Some(value) = line.strip_prefix("revision = ") {
                revision = Some(value.trim_matches('"').to_owned());
            } else if let Some(value) = line.strip_prefix("packages = ") {
                packages = Some(value.trim_matches('"').to_owned());
            } else if let Some(rest) = line.strip_prefix("packages_")
                && let Some((host, value)) = rest.split_once(" = ")
            {
                platform_packages.insert(host.to_owned(), value.trim_matches('"').to_owned());
            }
        }
        Ok(Self {
            repo: repo.ok_or_else(|| format!("{name}-spec.toml: repo is missing"))?,
            revision: revision.ok_or_else(|| format!("{name}-spec.toml: revision is missing"))?,
            packages,
            platform_packages,
            straight_pins,
        })
    }

    /// The spec key that carries `host`'s package pin.
    ///
    /// Linux keeps the legacy `packages` line so existing specs retain their
    /// commitment; every other host uses `packages_<os>`. The writer and
    /// `packages_for` share this default so a pin written by `pin_packages`
    /// is readable by `host_packages`; the TOML loader recognizes the same
    /// two prefixes directly.
    pub fn package_pin_key(host: &str) -> String {
        if host == "linux" {
            "packages".to_owned()
        } else {
            format!("packages_{host}")
        }
    }

    /// The key a spec's existing pin for `host` lives under, following the
    /// same precedence as [`Self::packages_for`]: an explicit
    /// `packages_<host>` line wins, and Linux falls back to the legacy
    /// `packages` line. `None` means the spec has no pin line to rewrite.
    pub fn existing_package_pin_key(text: &str, host: &str) -> Option<String> {
        // `packages_<host>` is the explicit key even on Linux, where
        // `package_pin_key` names the legacy default.
        let platform_key = format!("packages_{host}");
        let has_key = |key: &str| {
            let prefix = format!("{key} =");
            text.lines()
                .any(|line| line.trim_start().starts_with(&prefix))
        };
        if has_key(&platform_key) {
            return Some(platform_key);
        }
        if host == "linux" && has_key("packages") {
            return Some("packages".to_owned());
        }
        None
    }

    /// The package pin that applies on `host` (a `std::env::consts::OS`
    /// spelling such as `linux`, `macos`, or `windows`).
    ///
    /// `packages_<host>` wins; the legacy `packages` line is the Linux pin
    /// so existing specs keep their commitment.
    pub fn packages_for(&self, host: &str) -> Option<&str> {
        self.platform_packages
            .get(host)
            .map(String::as_str)
            .or_else(|| {
                (Self::package_pin_key(host) == "packages")
                    .then_some(self.packages.as_deref())
                    .flatten()
            })
    }

    /// The package pin for the host running this process.
    pub fn host_packages(&self) -> Option<&str> {
        self.packages_for(std::env::consts::OS)
    }

    /// Record the fixture's package-identity pin in the spec, with a log
    /// line for the re-baseline.
    ///
    /// Re-pinning is its own explicit ceremony — the fixture-check side
    /// refuses divergences, so this is the only legitimate way the pin
    /// changes, and it always leaves the log behind `parity-reference.toml`
    /// leaves its.
    pub fn pin_packages(
        manifest_dir: &Path,
        name: &str,
        digest: &str,
        note: &str,
    ) -> Result<(), String> {
        Self::pin_packages_for_host(manifest_dir, name, digest, note, std::env::consts::OS)
    }

    /// [`Self::pin_packages`] with the host named explicitly, so tests can
    /// exercise a host other than the one running them.

    pub fn pin_packages_for_host(
        manifest_dir: &Path,
        name: &str,
        digest: &str,
        note: &str,
        host: &str,
    ) -> Result<(), String> {
        let path = manifest_dir.join(format!("{name}-spec.toml"));
        let text = fs::read_to_string(&path)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        // A package identity belongs to the host that produced it: Doom and
        // Spacemacs install OS-specific package sets. Rewrite whichever line
        // `packages_for(host)` selects — an explicit `packages_<os>` line,
        // otherwise Linux's legacy `packages` — and add `packages_<os>` for a
        // host that has no pin at all (Linux appends the legacy `packages`
        // line instead).
        let key = Self::existing_package_pin_key(&text, host)
            .unwrap_or_else(|| Self::package_pin_key(host));
        let pin_line = format!("{key} = \"{digest}\"");
        // Rewrite the host's pin line in place if present, else insert it at
        // the end of the top-level section (before any `[section]` table such
        // as `[straight_pins]`), then append the re-baseline log comment.
        let mut lines: Vec<String> = text.lines().map(|line| line.to_owned()).collect();
        let prefix = format!("{key} =");
        let first_section = lines
            .iter()
            .position(|line| line.trim_start().starts_with('['));
        let search_end = first_section.unwrap_or(lines.len());
        if let Some(existing) = lines[..search_end]
            .iter_mut()
            .find(|line| line.trim_start().starts_with(&prefix))
        {
            *existing = pin_line;
        } else if let Some(section_idx) = first_section {
            let mut insert_at = section_idx;
            while insert_at > 0 && lines[insert_at - 1].trim().is_empty() {
                insert_at -= 1;
            }
            lines.insert(insert_at, pin_line);
        } else {
            lines.push(pin_line);
        }
        let log_line = format!("#   {note}");
        if let Some(section_idx) = lines
            .iter()
            .position(|line| line.trim_start().starts_with('['))
        {
            let mut insert_at = section_idx;
            while insert_at > 0 && lines[insert_at - 1].trim().is_empty() {
                insert_at -= 1;
            }
            lines.insert(insert_at, log_line);
        } else {
            lines.push(log_line);
        }
        #[expect(
            clippy::disallowed_methods,
            reason = "Fixture package pin written into a new tree. The inventory and manifest that seal that tree use write_atomically."
        )]
        fs::write(&path, lines.join("\n") + "\n")
            .map_err(|error| format!("write {}: {error}", path.display()))
    }

    /// Record or replace the `[straight_pins]` table in `<name>-spec.toml`
    /// from a sealed Straight fixture's built-package repo list.

    pub fn pin_straight_repos(
        manifest_dir: &Path,
        name: &str,
        repos: &[super::package_state::RepoRevision],
    ) -> Result<(), String> {
        let path = manifest_dir.join(format!("{name}-spec.toml"));
        let text = fs::read_to_string(&path)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        let mut out: Vec<String> = Vec::new();
        let mut skipping = false;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed == "[straight_pins]" {
                skipping = true;
                continue;
            }
            if skipping {
                if trimmed.starts_with('[') && trimmed.ends_with(']') {
                    skipping = false;
                    out.push(line.to_owned());
                }
                continue;
            }
            out.push(line.to_owned());
        }
        while out.last().is_some_and(|line| line.trim().is_empty()) {
            out.pop();
        }
        out.push(String::new());
        out.push("[straight_pins]".to_owned());
        for repo in repos {
            out.push(format!("\"{}\" = \"{}\"", repo.name, repo.commit));
        }
        #[expect(
            clippy::disallowed_methods,
            reason = "Fixture straight-repo pin written into a new tree. The inventory and manifest that seal that tree use write_atomically."
        )]
        fs::write(&path, out.join("\n") + "\n")
            .map_err(|error| format!("write {}: {error}", path.display()))
    }
}

/// Format a per-repo diff between a sealed Straight identity and expected
/// `[straight_pins]` commits so CI logs pinpoint exact drifting repositories.
fn format_straight_pin_diff(
    identity: &super::package_state::PackageStateIdentity,
    expected: Option<&BTreeMap<String, String>>,
) -> String {
    let super::package_state::PackageStateIdentity::Straight { repos } = identity else {
        return String::new();
    };
    let Some(expected) = expected.filter(|pins| !pins.is_empty()) else {
        return String::new();
    };
    let observed: BTreeMap<&str, &str> = repos
        .iter()
        .map(|repo| (repo.name.as_str(), repo.commit.as_str()))
        .collect();
    let mut diffs = Vec::new();
    for (repo, pinned_commit) in expected {
        match observed.get(repo.as_str()) {
            Some(&obs_commit) if obs_commit != pinned_commit => {
                diffs.push(format!(
                    "  changed: {repo} pinned={pinned_commit} observed={obs_commit}"
                ));
            }
            None => {
                diffs.push(format!("  removed: {repo} pinned={pinned_commit}"));
            }
            _ => {}
        }
    }
    for (repo, obs_commit) in &observed {
        if !expected.contains_key(*repo) {
            diffs.push(format!("  added:   {repo} observed={obs_commit}"));
        }
    }
    if diffs.is_empty() {
        "\nrepo diff vs [straight_pins]: none (all listed repo commits match; \
         digest mismatch is from schema or stale digest)"
            .to_owned()
    } else {
        format!("\nrepo diff vs [straight_pins]:\n{}", diffs.join("\n"))
    }
}

/// The pin check a fixture must pass at open time: the fixture's sealed
/// `PACKAGES` digest must equal the spec's recorded pin.
///
/// An unpinned spec passes (nothing has committed to a package identity
/// yet — `infra status` surfaces it); a pinned divergence is an error that
/// names the ceremony, because silently mounting a re-built fixture is
/// exactly the divergence this exists to catch.
pub fn check_package_pin(
    pin: Option<&str>,
    name: &str,
    identity: &super::package_state::PackageStateIdentity,
) -> Result<(), String> {
    check_package_pin_with_expected(pin, name, identity, None)
}

/// Like [`check_package_pin`], additionally surfacing an exact per-repo diff
/// against `expected_straight_pins` and the observed `PACKAGES` record on
/// mismatch.
pub fn check_package_pin_with_expected(
    pin: Option<&str>,
    name: &str,
    identity: &super::package_state::PackageStateIdentity,
    expected_straight_pins: Option<&BTreeMap<String, String>>,
) -> Result<(), String> {
    let Some(pinned) = pin else {
        return Ok(());
    };
    let record = identity.to_record();
    let fixture_digest = super::package_state::digest(&record);
    if fixture_digest == *pinned {
        return Ok(());
    }
    let repo_diff = format_straight_pin_diff(identity, expected_straight_pins);
    Err(format!(
        "the fixture's package identity ({fixture_digest}) diverges from the \
         pinned identity ({pinned}); the spec was pinned against a different \
         package set{repo_diff}\n\
         observed PACKAGES:\n{record}\
         fix: re-materialize deliberately, then run \
         `cargo run -p xtask -- infra pin-packages {name}` to record it"
    ))
}

/// The fixture cache root: `$NEOMACS_INFRA_CACHE`, else the workspace's
/// `target/infra` (anchored at this crate's manifest, so every suite and
/// the xtask CLI resolve the same directory whatever their CWD).
pub fn cache_root() -> PathBuf {
    std::env::var_os(INFRA_CACHE_OVERRIDE).map_or_else(
        || {
            crate::crate_root!()
                .ancestors()
                .nth(2)
                .unwrap_or(Path::new("."))
                .join("target")
                .join("infra")
        },
        PathBuf::from,
    )
}

/// The sealed fixture directory for one name and spec revision.
pub fn fixture_root(name: &str, revision: &str) -> PathBuf {
    cache_root().join(format!("{name}-{}", &revision[..12.min(revision.len())]))
}

/// A fixture root is openable when its MANIFEST exists, its tree exists,
/// and the seal (read-only root) is in place.
pub fn is_open_fixture(root: &Path) -> bool {
    root.join("MANIFEST").is_file() && root.join("tree").is_dir() && is_sealed(root)
}

/// Shallow fetch-by-SHA into `tree`: exactly the pinned revision without
/// cloning history.  github.com serves allow-reachable-SHA fetches, which
/// both doomemacs/core and syl20bnr/spacemacs rely on here.
pub fn shallow_fetch(repo: &str, revision: &str, tree: &Path) -> Result<(), String> {
    for (program, args) in [
        ("git", vec!["init".to_owned(), "--quiet".to_owned()]),
        (
            "git",
            vec![
                "remote".to_owned(),
                "add".to_owned(),
                "origin".to_owned(),
                repo.to_owned(),
            ],
        ),
        (
            "git",
            vec![
                "fetch".to_owned(),
                "--depth".to_owned(),
                "1".to_owned(),
                "origin".to_owned(),
                revision.to_owned(),
            ],
        ),
        (
            "git",
            vec![
                "checkout".to_owned(),
                "--quiet".to_owned(),
                "--detach".to_owned(),
                "FETCH_HEAD".to_owned(),
            ],
        ),
    ] {
        let status = Command::new(program)
            .args(&args)
            .current_dir(tree)
            .status()
            .map_err(|error| format!("spawn git {args:?}: {error}"))?;
        if !status.success() {
            return Err(format!("git {args:?} failed during clone"));
        }
    }
    Ok(())
}

/// Recursive copy preserving directory structure and symlinks (straight
/// and elpa symlink per-version build directories; replicate the link
/// itself rather than copying through it).  Permissions default to the
/// process umask; the seal fixes the final modes.

pub fn copy_tree(source: &Path, destination: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(source)
        .map_err(|error| format!("stat {}: {error}", source.display()))?;
    if meta.is_symlink() {
        let target = fs::read_link(source)
            .map_err(|error| format!("readlink {}: {error}", source.display()))?;
        symlink(&target, destination).map_err(|error| {
            format!(
                "symlink {} -> {}: {error}",
                destination.display(),
                target.display()
            )
        })?;
        Ok(())
    } else if meta.is_dir() {
        fs::create_dir_all(destination)
            .map_err(|error| format!("create {}: {error}", destination.display()))?;
        let entries =
            fs::read_dir(source).map_err(|error| format!("read {}: {error}", source.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| format!("read {}: {error}", source.display()))?;
            copy_tree(&entry.path(), &destination.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        #[expect(
            clippy::disallowed_methods,
            reason = "User configuration materialization into the config tree; not the artifact publication seam."
        )]
        fs::copy(source, destination)
            .map_err(|error| {
                format!(
                    "copy {} -> {}: {error}",
                    source.display(),
                    destination.display()
                )
            })
            .map(|_| ())
    }
}

/// Copy a tree for per-session use: identical to [`copy_tree`], then
/// restore owner write bits on everything copied.  The sources are
/// sealed (read-only), and `fs::copy` reproduces their permission bits —
/// a session that legitimately rewrites one of these files (Spacemacs
/// re-saves `.cache/spacemacs-buffer.el` on every boot) would otherwise
/// hit EACCES from its own seeded state.
#[cfg(unix)]
pub fn copy_tree_writable(source: &Path, destination: &Path) -> Result<(), String> {
    copy_tree(source, destination)?;
    fn unwall(path: &Path) -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::symlink_metadata(path)
            .map_err(|error| format!("stat {}: {error}", path.display()))?;
        if meta.is_dir() {
            let mut permissions = meta.permissions();
            permissions.set_mode(meta.permissions().mode() | 0o700);
            fs::set_permissions(path, permissions)
                .map_err(|error| format!("unseal {}: {error}", path.display()))?;
            let entries =
                fs::read_dir(path).map_err(|error| format!("read {}: {error}", path.display()))?;
            for entry in entries {
                unwall(
                    &entry
                        .map_err(|error| format!("read {}: {error}", path.display()))?
                        .path(),
                )?;
            }
        } else if meta.is_file() {
            let mut permissions = meta.permissions();
            permissions.set_mode(meta.permissions().mode() | 0o600);
            fs::set_permissions(path, permissions)
                .map_err(|error| format!("unseal {}: {error}", path.display()))?;
        }
        Ok(())
    }
    unwall(destination)
}

/// A no-op where there are no permission bits to restore; the seal
/// refusal already prevents reaching here on such hosts.
#[cfg(not(unix))]
pub fn copy_tree_writable(source: &Path, destination: &Path) -> Result<(), String> {
    copy_tree(source, destination)
}

/// Remove a sealed (read-only) fixture directory tree cleanly by restoring
/// owner write/execute bits before unlinking. Used when `materialize`
/// encounters a fixture sealed under a retired `PACKAGES` schema.
#[cfg(unix)]
pub fn remove_sealed_tree(root: &Path) -> Result<(), String> {
    fn unwall(path: &Path) -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::symlink_metadata(path)
            .map_err(|error| format!("stat {}: {error}", path.display()))?;
        if meta.is_dir() {
            let mut permissions = meta.permissions();
            permissions.set_mode(meta.permissions().mode() | 0o700);
            fs::set_permissions(path, permissions)
                .map_err(|error| format!("unseal {}: {error}", path.display()))?;
            let entries =
                fs::read_dir(path).map_err(|error| format!("read {}: {error}", path.display()))?;
            for entry in entries {
                unwall(
                    &entry
                        .map_err(|error| format!("read {}: {error}", path.display()))?
                        .path(),
                )?;
            }
        } else if meta.is_file() {
            let mut permissions = meta.permissions();
            permissions.set_mode(meta.permissions().mode() | 0o600);
            fs::set_permissions(path, permissions)
                .map_err(|error| format!("unseal {}: {error}", path.display()))?;
        }
        Ok(())
    }
    if root.exists() {
        unwall(root)?;
        fs::remove_dir_all(root).map_err(|error| format!("remove {}: {error}", root.display()))?;
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn remove_sealed_tree(root: &Path) -> Result<(), String> {
    if root.exists() {
        fs::remove_dir_all(root).map_err(|error| format!("remove {}: {error}", root.display()))?;
    }
    Ok(())
}

/// Recursively strip every write bit under `root`, sealing the fixture
/// against writes from the editors that mount it.  This is failure
/// isolation between tests, not a security boundary: a process running as
/// the owning user could chmod the bits back, but editors do not.
#[cfg(unix)]
pub fn seal(root: &Path) -> Result<(), String> {
    fn walk(path: &Path) -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::symlink_metadata(path)
            .map_err(|error| format!("stat {}: {error}", path.display()))?;
        if meta.is_dir() {
            let mut permissions = meta.permissions();
            permissions.set_mode(meta.permissions().mode() & !0o222);
            fs::set_permissions(path, permissions)
                .map_err(|error| format!("seal {}: {error}", path.display()))?;
            let entries =
                fs::read_dir(path).map_err(|error| format!("read {}: {error}", path.display()))?;
            for entry in entries {
                walk(
                    &entry
                        .map_err(|error| format!("read {}: {error}", path.display()))?
                        .path(),
                )?;
            }
        } else if meta.is_file() {
            let mut permissions = meta.permissions();
            permissions.set_mode(meta.permissions().mode() & !0o222);
            fs::set_permissions(path, permissions)
                .map_err(|error| format!("seal {}: {error}", path.display()))?;
        }
        Ok(())
    }
    walk(root)
}

/// Write the MANIFEST, record the content inventory the fixture is verified
/// against, then seal — the tail every environment's materialize shares.
///
/// The identity chain is MANIFEST -> INVENTORY -> bytes: `INVENTORY` hashes
/// every fixture file, and `MANIFEST` records the digest of those hashes.
/// The two record files are excluded from their own content — a file cannot
/// contain a digest of itself, and the root of the chain is trusted the way
/// `parity-reference.toml` is — so verification rebuilds the current state
/// excluding `MANIFEST` and `INVENTORY` and compares those bytes only.
pub fn manifest_and_seal(root: &Path, name: &str, source_note: &str) -> Result<(), String> {
    // Hash the fixture content, excluding both record files.  Neither is
    // final yet, and their bytes are exactly what the two writes below fix.
    let inventory = super::inventory::Inventory::build_excluding(root, RECORD_FILES)?;
    let inventory_text = inventory.to_jsonl();
    let inventory_digest = super::inventory::sha256_hex(inventory_text.as_bytes());
    neomacs_atomic_publish::write_atomically(&root.join(INVENTORY_FILE), inventory_text.as_bytes())
        .map_err(|error| format!("write INVENTORY: {error}"))?;
    neomacs_atomic_publish::write_atomically(
        &root.join("MANIFEST"),
        format!("name = {name}\nsource = {source_note}\ninventory = {inventory_digest}\n")
            .as_bytes(),
    )
    .map_err(|error| format!("write MANIFEST: {error}"))?;
    seal(root)?;
    // Self-check: the sealed fixture must verify clean against the inventory
    // it was just recorded with.  A drift here means the bootstrap wrote
    // after the inventory was taken, or the seal missed a path -- fail
    // loudly now, not six hours later in a mysterious parity divergence.
    let drift = verify_sealed_fixture(root)?;
    if !drift.is_clean() {
        return Err(format!(
            "{name} fixture failed post-seal self-check: {} missing, {} modified, {} added",
            drift.missing.len(),
            drift.modified.len(),
            drift.added.len()
        ));
    }
    Ok(())
}

/// The file the fixture's sealed content inventory is recorded under.
pub const INVENTORY_FILE: &str = "INVENTORY";

/// The file the fixture's installed-package identity is recorded under.
pub const PACKAGES_FILE: &str = "PACKAGES";

/// Read the sealed `PACKAGES` record of a fixture, if it has one.
///
/// `Err` for a fixture that predates the record.
pub fn load_sealed_packages(
    root: &Path,
) -> Result<super::package_state::PackageStateIdentity, String> {
    let text = fs::read_to_string(root.join(PACKAGES_FILE)).map_err(|error| {
        format!(
            "{}: cannot read the sealed package record: {error}\n\
                 (a fixture without one does not record its package identity; \
                 re-materialize)",
            root.join(PACKAGES_FILE).display()
        )
    })?;
    super::package_state::PackageStateIdentity::parse_record(&text)
}

/// The two record files: the roots and subjects of the identity chain.
/// Both are excluded from content hashing — `INVENTORY` cannot contain its
/// own digest, and `MANIFEST` is written after the inventory walk — and
/// `MANIFEST` is trusted as the chain root, as `parity-reference.toml` is.
const RECORD_FILES: &[&str] = &["MANIFEST", INVENTORY_FILE];

/// Load the sealed content inventory of a fixture.
///
/// `Err` for a fixture that predates the inventory record — such a fixture
/// cannot prove byte-identity, and the honest answer is to re-materialize.
pub fn load_sealed_inventory(root: &Path) -> Result<super::inventory::Inventory, String> {
    let text = fs::read_to_string(root.join(INVENTORY_FILE)).map_err(|error| {
        format!(
            "{}: cannot read the sealed content inventory: {error}\n             (a fixture without one cannot prove byte-identity; re-materialize)",
            root.join(INVENTORY_FILE).display()
        )
    })?;
    let manifest = fs::read_to_string(root.join("MANIFEST"))
        .map_err(|error| format!("read MANIFEST: {error}"))?;
    let recorded_digest = manifest_field(&manifest, "inventory").ok_or_else(|| {
        "MANIFEST does not record an inventory digest; the fixture predates the \
         MANIFEST -> INVENTORY -> bytes chain and must be re-materialized"
    })?;
    if recorded_digest != super::inventory::sha256_hex(text.as_bytes()) {
        return Err(
            "the sealed content inventory does not match the digest MANIFEST \
             recorded for it; the fixture record was mutated after sealing"
                .to_owned(),
        );
    }
    super::inventory::Inventory::parse_jsonl(&text)
}

/// One `key = value` line from a MANIFEST, if present.
fn manifest_field(manifest: &str, key: &str) -> Option<String> {
    let line = manifest
        .lines()
        .find(|line| line.starts_with(key) && line[key.len()..].trim_start().starts_with('='))?;
    let value = line[line.find('=').unwrap() + 1..].trim();
    Some(value.to_owned())
}

/// Verify a fixture against the inventory it was sealed with.
///
/// Not "build an inventory and compare the tree against itself": the stored
/// record is the authority, so any post-seal mutation reports as drift.
pub fn verify_sealed_fixture(root: &Path) -> Result<super::inventory::Drift, String> {
    let inventory = load_sealed_inventory(root)?;
    super::inventory::verify_deep(root, &inventory, RECORD_FILES)
}

/// Build the content inventory of a sealed fixture root.
pub fn build_inventory(root: &Path) -> Result<super::inventory::Inventory, String> {
    super::inventory::Inventory::build(root)
}

/// Windows has no permission bits to clear, so the fixture cannot be
/// sealed -- and for the editors that mount it, being sealed is the
/// property that makes mounting safe.  Refusing keeps a host from
/// materializing a writable tree that `open` would then have to guess
/// about; `is_sealed` answers `false` for the same reason.  Unreachable
/// in the suites, which are Unix-only; the crate still has to compile
/// for the workspace's Windows `cargo check`.
#[cfg(not(unix))]
pub fn seal(_root: &Path) -> Result<(), String> {
    Err(
        "the fixture seal needs Unix permission bits; this platform \
         cannot materialize the fixture"
            .to_owned(),
    )
}
