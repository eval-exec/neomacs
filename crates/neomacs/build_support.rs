use std::{
    path::{Path, PathBuf},
    str,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OwnedGitWorktree(PathBuf);

impl OwnedGitWorktree {
    pub(crate) fn from_canonical_roots(
        workspace_root: PathBuf,
        discovered_git_root: &Path,
        workspace_manifests_are_tracked: bool,
    ) -> Option<Self> {
        (workspace_manifests_are_tracked && workspace_root == discovered_git_root)
            .then_some(Self(workspace_root))
    }

    pub(crate) fn as_path(&self) -> &Path {
        &self.0
    }

    pub(crate) fn into_path_buf(self) -> PathBuf {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CargoProfileName<'a>(&'a str);

impl<'a> CargoProfileName<'a> {
    pub(crate) fn from_build_inputs(
        out_dir: &'a Path,
        explicitly_selected_profile: Option<&'a str>,
    ) -> Option<Self> {
        let artifact_directory = out_dir
            .ancestors()
            .nth(3)?
            .file_name()?
            .to_str()
            .filter(|name| !name.is_empty())?;

        if let Some(profile) = explicitly_selected_profile.filter(|profile| !profile.is_empty()) {
            let expected_artifact_directory = match profile {
                "dev" | "test" => "debug",
                "release" | "bench" => "release",
                custom => custom,
            };
            return (expected_artifact_directory == artifact_directory).then_some(Self(profile));
        }

        // Cargo exposes only the shared artifact directory for its built-in
        // aliases: dev/test use `debug`, and release/bench use `release`.
        // Never guess between them. Neomacs' build driver supplies the exact
        // selection; direct Cargo invocations without that hint report the
        // honest class. Custom profiles keep their exact directory/name.
        Some(Self(match artifact_directory {
            "debug" => "dev/test",
            "release" => "release/bench",
            custom => custom,
        }))
    }

    pub(crate) const fn as_str(self) -> &'a str {
        self.0
    }
}

/// Where the commit that `HEAD` names is recorded.  This decides what Cargo
/// must watch for a new commit to regenerate the embedded provenance: on a
/// branch `HEAD` is only a symbolic pointer that a commit never touches, so
/// the ref file it names -- or `packed-refs`, once that ref has been packed --
/// is the file that changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HeadTarget {
    /// A detached `HEAD` holds the commit id itself.
    Detached,
    /// The branch ref is a loose file at this absolute path.
    LooseRef(PathBuf),
    /// The branch ref exists only in `packed-refs` at this absolute path.
    PackedRef(PathBuf),
}

impl HeadTarget {
    /// `symbolic_ref` is the output of `git symbolic-ref -q HEAD`, `None` for
    /// a detached `HEAD`.  `loose_ref` and `packed_refs` are the locations
    /// `git rev-parse --path-format=absolute --git-path` reports for the named
    /// ref and for `packed-refs`.
    pub(crate) fn resolve(
        symbolic_ref: Option<&str>,
        loose_ref: PathBuf,
        packed_refs: Option<PathBuf>,
    ) -> Self {
        if symbolic_ref.is_none() {
            return Self::Detached;
        }
        if loose_ref.is_file() {
            return Self::LooseRef(loose_ref);
        }
        match packed_refs.filter(|path| path.is_file()) {
            Some(packed_refs) => Self::PackedRef(packed_refs),
            // Stored nowhere yet: watch where the next commit writes the ref.
            // Cargo treats a watched path that appears as a change.
            None => Self::LooseRef(loose_ref),
        }
    }
}

/// The paths a change to which can alter the embedded commit identity and
/// dirty state: `HEAD` plus wherever it resolves, and the index that
/// `git status --porcelain --untracked-files=no` reads the worktree against.
/// The tracked files themselves are the remaining input; see
/// [`tracked_file_paths`].
pub(crate) fn git_provenance_watches(
    head: PathBuf,
    target: HeadTarget,
    index: Option<PathBuf>,
) -> Vec<PathBuf> {
    let mut paths = vec![head];
    paths.extend(match target {
        HeadTarget::Detached => None,
        HeadTarget::LooseRef(path) | HeadTarget::PackedRef(path) => Some(path),
    });
    paths.extend(index);
    paths
}

/// The tracked files of a worktree as absolute paths, from `git ls-files -z`.
///
/// These are the worktree inputs of the embedded dirty state, which vergen
/// computes with `git status --porcelain --untracked-files=no`.  Naming the
/// files is what keeps that watch exact: a `rerun-if-changed` on a directory
/// compares the mtime of every entry beneath it, so watching `lisp` or
/// `crates` also watched the build outputs fresh-build writes there after
/// Cargo has finished (`lisp/**/*.elc`, the bytecode-wave staging directory,
/// the regenerated loaddefs), and every fresh-build re-armed the next one.
pub(crate) fn tracked_file_paths(
    nul_separated_paths: &[u8],
    root: &Path,
) -> Result<Vec<PathBuf>, str::Utf8Error> {
    nul_separated_paths
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| str::from_utf8(path).map(|path| root.join(path)))
        .collect()
}
