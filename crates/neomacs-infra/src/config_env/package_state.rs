//! The installed-package identity of one sealed fixture.
//!
//! A fixture's provenance is two things: the pinned tree revision and the
//! package builds the GNU bootstrap produced.  The tree is pinned by
//! `<name>-spec.toml`; the packages came from live package archives and are
//! only reproducible as a *record*.  `PackageStateIdentity` is that record:
//! written into the sealed fixture as `PACKAGES`, hashable, and cross-checked
//! against the spec's pin, so a rebuild that silently pulled different
//! package versions fails at open time instead of diverging comparisons.
//!
//! The two supported layouts are the two distributions' shapes — package.el
//! `elpa/<emacs-version>/<name>-<version>/` (Spacemacs) and straight's
//! `repos/` builds (Doom).  The variant *is* the layout: no shape that was
//! never a real package state can be constructed.

use crate::inventory::sha256_hex;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path};
use std::process::Command;

/// One package build the bootstrap produced.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct InstalledPackage {
    pub name: String,
    pub version: String,
}

/// One straight repo checkout and the commit the bootstrap left it at.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct RepoRevision {
    pub name: String,
    pub commit: String,
}

/// The package-state identity of one sealed fixture, in its native layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackageStateIdentity {
    /// GNU package.el: `elpa/<emacs-version>/<kind>/<name>-<version>/`.
    Elpa {
        emacs_version: String,
        packages: Vec<InstalledPackage>,
    },
    /// Straight: `repos/<repo>/` git checkouts at their pinned commits.
    /// The commits are the reproducible provenance: the bootstrap leaves
    /// every repo at its recipe's pin, independent of the host Emacs
    /// build, while the generated build cache is host-local output.
    Straight { repos: Vec<RepoRevision> },
}

/// SHA-256 of a record — the pin the spec stores.
pub fn digest(text: &str) -> String {
    sha256_hex(text.as_bytes())
}

/// Parse `<name>-<version>` from a package build directory name.
///
/// Package names themselves may contain hyphens and dots (`dash.el`,
/// `let-alist`), so the version is found by scanning from the right for the
/// first hyphen whose suffix is digits-and-dots.
fn parse_package_dir(name: &str) -> Option<InstalledPackage> {
    let cut = name.rfind('-').filter(|at| {
        name[*at + 1..]
            .chars()
            .all(|ch| ch.is_ascii_digit() || ch == '.')
            && name[*at + 1..].contains(|ch: char| ch.is_ascii_digit())
    })?;
    let (name, version) = (&name[..cut], &name[cut + 1..]);
    (!name.is_empty()).then(|| InstalledPackage {
        name: name.to_owned(),
        version: (*version).to_owned(),
    })
}

/// Sorted subdirectory names of `dir`.
fn read_sorted_dirs(dir: &Path) -> Result<Vec<std::path::PathBuf>, String> {
    let items = fs::read_dir(dir).map_err(|error| format!("read {}: {error}", dir.display()))?;
    let mut paths: Vec<_> = items
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            fs::symlink_metadata(path)
                .map(|meta| meta.is_dir())
                .unwrap_or(false)
        })
        .collect();
    paths.sort();
    Ok(paths)
}

/// Sorted entry paths of `dir` (files and directories).
fn read_sorted_entries(dir: &Path) -> Result<Vec<std::path::PathBuf>, String> {
    let items = fs::read_dir(dir).map_err(|error| format!("read {}: {error}", dir.display()))?;
    let mut paths: Vec<_> = items
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    Ok(paths)
}

/// The commit one straight repo checkout is at, via `git rev-parse HEAD`.
/// Straight repos are real git checkouts even in a sealed fixture (the
/// seal only drops write bits), and the bootstrap leaves each at its
/// recipe's pin.
fn head_commit(repo: &Path) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|error| format!("run git rev-parse in {}: {error}", repo.display()))?;
    if !output.status.success() {
        return Err(format!(
            "{}: git rev-parse HEAD failed: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Collect the repository directory names under `canonical_repos` referenced
/// by symlinks anywhere beneath `pkg_dir`.
fn collect_symlinked_repos(
    pkg_dir: &Path,
    canonical_repos: &Path,
    out: &mut BTreeSet<String>,
) -> Result<(), String> {
    let mut pending = vec![pkg_dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in read_sorted_entries(&dir)? {
            let meta = fs::symlink_metadata(&entry)
                .map_err(|error| format!("stat {}: {error}", entry.display()))?;
            if meta.is_symlink() {
                let raw_target = fs::read_link(&entry)
                    .map_err(|error| format!("readlink {}: {error}", entry.display()))?;
                let joined = if raw_target.is_absolute() {
                    raw_target
                } else {
                    entry.parent().unwrap_or(pkg_dir).join(raw_target)
                };
                let canonical = fs::canonicalize(&joined).map_err(|error| {
                    format!(
                        "resolve straight build symlink {} -> {}: {error}",
                        entry.display(),
                        joined.display()
                    )
                })?;
                if let Ok(rel) = canonical.strip_prefix(canonical_repos)
                    && let Some(Component::Normal(repo_name)) = rel.components().next()
                {
                    out.insert(repo_name.to_string_lossy().into_owned());
                }
            } else if meta.is_dir() {
                pending.push(entry);
            }
        }
    }
    Ok(())
}

/// Format a `[straight_pins]` map as a canonical straight.el version lockfile
/// (`straight/versions/default.el`), read by `straight--lockfile-read-all`
/// during `straight-vc-clone` so even transitive packages without an upstream
/// Doom `:pin` check out their exact pinned commit.
pub fn format_straight_lockfile(pins: &BTreeMap<String, String>) -> String {
    let mut out = String::from(";; Generated from spec [straight_pins] by neomacs-infra.\n(\n");
    for (repo, commit) in pins {
        let escaped_repo = repo.replace('\\', "\\\\").replace('"', "\\\"");
        out.push_str(&format!(" (\"{escaped_repo}\" . \"{commit}\")\n"));
    }
    out.push_str(")\n:beta\n");
    out
}

impl PackageStateIdentity {
    /// Read the package state of a fixture root, detecting its layout.
    ///
    /// Spacemacs mounts through HOME (its tree *is* `.emacs.d`) and keeps
    /// package builds in `package-state/elpa/<emacs-version>/...`; Doom keeps
    /// straight builds inside the tree at `tree/.local/straight/`.  A root
    /// with neither is not a fixture we know how to describe.
    pub fn from_fixture(root: &Path) -> Result<Self, String> {
        let elpa = root.join("package-state/elpa");
        if elpa.is_dir() {
            return Self::from_elpa(&elpa);
        }
        let straight = root.join("tree/.local/straight");
        if straight.is_dir() {
            return Self::from_straight(&straight);
        }
        Err(format!(
            "{}: neither package-state/elpa nor tree/.local/straight present; \
             unknown package-state layout",
            root.display()
        ))
    }

    /// GNU package.el layout: one emacs-version directory whose descendants
    /// hold the `<name>-<version>` builds.
    fn from_elpa(elpa: &Path) -> Result<Self, String> {
        let versions = read_sorted_dirs(elpa)?;
        if versions.len() != 1 {
            return Err(format!(
                "{}: expected exactly one emacs version directory, found {}",
                elpa.display(),
                versions.len()
            ));
        }
        let emacs_version = versions
            .first()
            .and_then(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .ok_or_else(|| format!("{}: unreadable emacs version dir", elpa.display()))?;
        let mut packages = Vec::new();
        let mut pending = versions;
        while let Some(dir) = pending.pop() {
            for path in read_sorted_entries(&dir)? {
                let meta = fs::symlink_metadata(&path)
                    .map_err(|error| format!("stat {}: {error}", path.display()))?;
                if meta.is_dir() {
                    if let Some(package) = parse_package_dir(
                        &path
                            .file_name()
                            .map(|name| name.to_string_lossy())
                            .unwrap_or_default(),
                    ) {
                        packages.push(package);
                    } else {
                        // Layout scaffolding (e.g. `develop`, `archives`):
                        // descend, its children may be package builds.
                        pending.push(path);
                    }
                }
            }
        }
        packages.sort();
        Ok(Self::Elpa {
            emacs_version,
            packages,
        })
    }

    /// Straight layout: the sorted list of *built* package repos, each with
    /// the commit the bootstrap checked out (`schema = 3`).
    ///
    /// Built repos are discovered structurally by walking the single
    /// `straight/build-<emacs-version>/*/` directory and resolving every
    /// symlink back into `straight/repos/<repo>/`.  This excludes `:build nil`
    /// recipe-catalog repositories (`el-get`, `emacsmirror-mirror`,
    /// `gnu-elpa-mirror`, `melpa`, `nongnu-elpa`), which Doom unconditionally
    /// fast-forwards to live upstream heads during `doom sync` and never loads
    /// at runtime, while still covering every runtime package (including
    /// `straight.el` and transitive deps such as `dash.el` and `xref`).
    fn from_straight(straight: &Path) -> Result<Self, String> {
        let build_dirs: Vec<_> = read_sorted_dirs(straight)?
            .into_iter()
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("build-"))
            })
            .collect();
        if build_dirs.len() != 1 {
            return Err(format!(
                "{}: expected exactly one straight build-<version> directory, found {}",
                straight.display(),
                build_dirs.len()
            ));
        }
        let build_dir = &build_dirs[0];
        let repos_dir = straight.join("repos");
        let canonical_repos = fs::canonicalize(&repos_dir)
            .map_err(|error| format!("canonicalize {}: {error}", repos_dir.display()))?;
        let mut built_repo_names = BTreeSet::new();
        for pkg_dir in read_sorted_dirs(build_dir)? {
            let mut pkg_repos = BTreeSet::new();
            collect_symlinked_repos(&pkg_dir, &canonical_repos, &mut pkg_repos)?;
            if pkg_repos.is_empty() {
                return Err(format!(
                    "{}: built straight package directory contains no symlinks into {}",
                    pkg_dir.display(),
                    repos_dir.display()
                ));
            }
            built_repo_names.extend(pkg_repos);
        }
        if built_repo_names.is_empty() {
            return Err(format!(
                "{}: no built straight package directories found",
                build_dir.display()
            ));
        }
        let mut repos = Vec::with_capacity(built_repo_names.len());
        for name in built_repo_names {
            let commit = head_commit(&repos_dir.join(&name))?;
            repos.push(RepoRevision { name, commit });
        }
        Ok(Self::Straight { repos })
    }

    /// Serialize to the fixture's `PACKAGES` record (stable text).
    pub fn to_record(&self) -> String {
        match self {
            Self::Elpa {
                emacs_version,
                packages,
            } => {
                let mut out = format!(
                    "schema = 1\nlayout = elpa\nemacs_version = {emacs_version}\npackages = {}\n",
                    packages.len()
                );
                for package in packages {
                    out.push_str(&format!("{} {}\n", package.name, package.version));
                }
                out
            }
            Self::Straight { repos } => {
                let mut out = format!("schema = 3\nlayout = straight\nrepos = {}\n", repos.len());
                for repo in repos {
                    out.push_str(&repo.name);
                    out.push(' ');
                    out.push_str(&repo.commit);
                    out.push('\n');
                }
                out
            }
        }
    }

    /// Parse back a `PACKAGES` record.
    pub fn parse_record(text: &str) -> Result<Self, String> {
        let mut lines = text.lines();
        let schema = lines.next().ok_or("PACKAGES record is empty")?;
        let layout = lines
            .next()
            .and_then(|line| line.strip_prefix("layout = "))
            .ok_or("PACKAGES record missing layout")?;
        if layout == "straight" && schema != "schema = 3" {
            // `schema = 1` anchored host-local build-cache bytes; `schema = 2`
            // hashed every directory under `straight/repos/` including
            // `:build nil` recipe catalogs that float on upstream heads.
            // `schema = 3` scopes the identity to built package repos.
            return Err(format!(
                "PACKAGES record has {schema:?}, but straight records are \
                 `schema = 3` (built-package per-repo commits; retired \
                 schema = 1 build-cache and schema = 2 unbuilt recipe-catalog \
                 identities); re-materialize the fixture"
            ));
        }
        if layout == "elpa" && schema != "schema = 1" {
            return Err(format!("PACKAGES record has unknown {schema:?}"));
        }
        if layout != "elpa" && layout != "straight" {
            return Err(format!(
                "PACKAGES record has unknown layout {layout:?} (known: elpa, straight)"
            ));
        }
        match layout {
            "elpa" => {
                let emacs_version = lines
                    .next()
                    .and_then(|line| line.strip_prefix("emacs_version = "))
                    .ok_or("PACKAGES record missing emacs_version")?
                    .to_owned();
                let count: usize = lines
                    .next()
                    .and_then(|line| line.strip_prefix("packages = "))
                    .and_then(|count| count.parse().ok())
                    .ok_or("PACKAGES record missing packages count")?;
                let mut packages = Vec::with_capacity(count);
                for line in lines {
                    if line.is_empty() {
                        continue;
                    }
                    let (name, version) = line
                        .split_once(' ')
                        .ok_or_else(|| format!("PACKAGES line {line:?} is not `name version`"))?;
                    packages.push(InstalledPackage {
                        name: name.to_owned(),
                        version: version.to_owned(),
                    });
                }
                if packages.len() != count {
                    return Err(format!(
                        "PACKAGES records {count} packages but lists {}",
                        packages.len()
                    ));
                }
                Ok(Self::Elpa {
                    emacs_version,
                    packages,
                })
            }
            "straight" => {
                let count: usize = lines
                    .next()
                    .and_then(|line| line.strip_prefix("repos = "))
                    .and_then(|count| count.parse().ok())
                    .ok_or("PACKAGES record missing repos count")?;
                let mut repos = Vec::with_capacity(count);
                for line in lines {
                    if line.is_empty() {
                        continue;
                    }
                    let (name, commit) = line
                        .split_once(' ')
                        .ok_or_else(|| format!("PACKAGES line {line:?} is not `repo commit`"))?;
                    if commit.contains(' ') {
                        return Err(format!("PACKAGES line {line:?} is not `repo commit`"));
                    }
                    repos.push(RepoRevision {
                        name: name.to_owned(),
                        commit: commit.to_owned(),
                    });
                }
                if repos.len() != count {
                    return Err(format!(
                        "PACKAGES records {count} repos but lists {}",
                        repos.len()
                    ));
                }
                Ok(Self::Straight { repos })
            }
            other => Err(format!(
                "PACKAGES record has unknown layout {other:?} (known: elpa, straight)"
            )),
        }
    }
}
