//! Non-publishing filesystem operations, typed by the class of path they may
//! touch.
//!
//! The publication lint (`clippy::disallowed_methods` with the workspace
//! `clippy.toml`) rejects direct `std::fs` publication calls. Most of those
//! calls in the workspace are legitimate but do not publish an artifact:
//!
//! - a lock file whose bytes are irrelevant and whose inode carries the OS
//!   lock;
//! - a diagnostic log a developer asked for with an environment variable;
//! - a fixture, cache entry, or staged build input inside a directory this
//!   run created and owns;
//! - the file a GNU primitive (write-region, bookmark-save, a process's
//!   output file) writes at the path the user named.
//!
//! Routing those classes through this module keeps the lint inventory small
//! and, more importantly, puts the typed class at the call site instead of a
//! function-level `#[expect]` that would also silence a neighbouring
//! publication call.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

/// A file opened for advisory locking, not for publishing content.
///
/// Construct with [`open_lock_file`] or [`open_existing_lock_file`]. The bytes
/// of a lock file are never the point; the OS lock on this handle is.
#[derive(Debug)]
pub struct LockFile {
    file: File,
}

impl LockFile {
    /// The handle to pass to the advisory-locking API (`fs4`, `flock`).
    pub fn file(&self) -> &File {
        &self.file
    }
}

/// Open (creating if absent) the lock file at `path` read-write.
///
/// Creation is not truncation: an existing lock file keeps its inode so a
/// concurrent holder's lock is not replaced under it.
pub fn open_lock_file(path: impl AsRef<Path>) -> io::Result<LockFile> {
    let path = path.as_ref();
    #[expect(
        clippy::disallowed_methods,
        reason = "lock-file seam: opening the inode the OS lock lives on; no content is published."
    )]
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    Ok(LockFile { file })
}

/// Open an existing lock file read-write without creating it.
pub fn open_existing_lock_file(path: impl AsRef<Path>) -> io::Result<LockFile> {
    let path = path.as_ref();
    #[expect(
        clippy::disallowed_methods,
        reason = "lock-file seam: opening the inode the OS lock lives on; no content is published."
    )]
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    Ok(LockFile { file })
}

/// Append `bytes` to the diagnostic log at `path`, creating it if absent.
///
/// `path` is a diagnostic destination chosen by an environment knob or a
/// developer-facing debug switch; it is not a published artifact.
pub fn append_diagnostic(path: impl AsRef<Path>, bytes: &[u8]) -> io::Result<()> {
    let path = path.as_ref();
    #[expect(
        clippy::disallowed_methods,
        reason = "diagnostic seam: a log or stats file named by an environment knob, not published content."
    )]
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(bytes)
}

/// Open the diagnostic log at `path` for appending, creating it if absent.
///
/// The returned handle stays open for a long-lived diagnostic writer (one
/// record per line); callers that write one buffer use [`append_diagnostic`].
pub fn open_diagnostic_log(path: impl AsRef<Path>) -> io::Result<File> {
    let path = path.as_ref();
    #[expect(
        clippy::disallowed_methods,
        reason = "diagnostic seam: a log named by an environment knob, not published content."
    )]
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    Ok(file)
}

/// Create (or truncate) the diagnostic log at `path` and return its handle.
///
/// For a diagnostic the caller hands to a child process as its stdout or
/// stderr, or writes once.
pub fn create_diagnostic_log(path: impl AsRef<Path>) -> io::Result<File> {
    let path = path.as_ref();
    #[expect(
        clippy::disallowed_methods,
        reason = "diagnostic seam: a captured command log or report, not published content."
    )]
    let file = File::create(path)?;
    Ok(file)
}

/// Replace the diagnostic report at `path` with `bytes`.
///
/// Like [`append_diagnostic`], the destination is a developer-facing
/// diagnostic, not a published artifact.
pub fn write_diagnostic(path: impl AsRef<Path>, bytes: &[u8]) -> io::Result<()> {
    let path = path.as_ref();
    #[expect(
        clippy::disallowed_methods,
        reason = "diagnostic seam: a report or stats file named by an environment knob, not published content."
    )]
    let written = std::fs::write(path, bytes);
    written
}

/// A directory this run created and owns, into which fixtures, cache entries,
/// and staged build inputs are written.
///
/// The stage root is fixed at construction ([`StageDir::create`] or
/// [`StageDir::at`]); every method takes a path relative to it and rejects
/// absolute paths, prefixes, `.` and `..`, so a stage write cannot escape the
/// directory the caller owns.
#[derive(Debug)]
pub struct StageDir {
    path: PathBuf,
}

impl StageDir {
    /// Create the stage directory (and its parents) and take ownership of it.
    pub fn create(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let created = std::fs::create_dir_all(&path);
        created?;
        Ok(Self { path })
    }

    /// Adopt a directory that already exists and is owned by this run.
    ///
    /// Fails with `NotADirectory` when `path` is not a directory, so a
    /// `StageDir` always names an existing owned root.
    pub fn at(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let metadata = std::fs::metadata(&path)?;
        if !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("stage root is not a directory: {}", path.display()),
            ));
        }
        Ok(Self { path })
    }

    /// The stage root.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Resolve `relative` inside the stage, rejecting any path that could
    /// escape it.
    pub fn join(&self, relative: impl AsRef<Path>) -> io::Result<PathBuf> {
        let relative = relative.as_ref();
        let escapes = relative.as_os_str().is_empty()
            || relative
                .components()
                .any(|component| !matches!(component, Component::Normal(_)));
        if escapes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "stage path must be relative and stay inside the stage: {}",
                    relative.display()
                ),
            ));
        }
        Ok(self.path.join(relative))
    }

    /// Write `bytes` to `relative` inside the stage, creating its parent
    /// directories inside the stage as needed.
    pub fn write(&self, relative: impl AsRef<Path>, bytes: &[u8]) -> io::Result<()> {
        let destination = self.join(relative)?;
        self.ensure_parent(&destination)?;
        #[expect(
            clippy::disallowed_methods,
            reason = "owned-stage seam: a fixture or build input inside the directory this run created."
        )]
        let written = std::fs::write(destination, bytes);
        written
    }

    /// Create (or truncate) `relative` in the stage and return its handle.
    pub fn create_file(&self, relative: impl AsRef<Path>) -> io::Result<File> {
        let destination = self.join(relative)?;
        self.ensure_parent(&destination)?;
        #[expect(
            clippy::disallowed_methods,
            reason = "owned-stage seam: a file inside the directory this run created."
        )]
        let created = File::create(destination);
        created
    }

    /// Write `bytes` to the existing `path`, which must be inside the stage.
    pub fn write_at(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let relative = self.confine(path)?;
        self.write(relative, bytes)
    }

    /// Copy `from` to `relative` inside the stage.
    pub fn copy_in(&self, from: &Path, relative: impl AsRef<Path>) -> io::Result<u64> {
        let destination = self.join(relative)?;
        self.ensure_parent(&destination)?;
        #[expect(
            clippy::disallowed_methods,
            reason = "owned-stage seam: a fixture copy into the directory this run created."
        )]
        let copied = std::fs::copy(from, destination);
        copied
    }

    /// Hard-link `from` to `relative` inside the stage.
    pub fn hard_link_in(&self, from: &Path, relative: impl AsRef<Path>) -> io::Result<()> {
        let destination = self.join(relative)?;
        self.ensure_parent(&destination)?;
        #[expect(
            clippy::disallowed_methods,
            reason = "owned-stage seam: a fixture hard link inside the directory this run created."
        )]
        let linked = std::fs::hard_link(from, destination);
        linked
    }

    /// Rename `from` to `relative` inside the stage.
    pub fn rename_in(&self, from: &Path, relative: impl AsRef<Path>) -> io::Result<()> {
        let destination = self.join(relative)?;
        self.ensure_parent(&destination)?;
        #[expect(
            clippy::disallowed_methods,
            reason = "owned-stage seam: a fixture move inside the directory this run created."
        )]
        let renamed = std::fs::rename(from, destination);
        renamed
    }

    /// Rename `from` to `to`, both of which must be inside the stage.
    pub fn rename_at(&self, from: &Path, to: &Path) -> io::Result<()> {
        let from = self.confine(from)?;
        let to = self.confine(to)?;
        let from = self.path.join(from);
        let to = self.path.join(to);
        self.ensure_parent(&to)?;
        #[expect(
            clippy::disallowed_methods,
            reason = "owned-stage seam: a fixture move inside the directory this run created."
        )]
        let renamed = std::fs::rename(from, to);
        renamed
    }

    fn ensure_parent(&self, destination: &Path) -> io::Result<()> {
        let Some(parent) = destination.parent() else {
            return Ok(());
        };
        if parent == self.path {
            return Ok(());
        }
        let created = std::fs::create_dir_all(parent);
        created
    }

    fn confine<'a>(&self, path: &'a Path) -> io::Result<&'a Path> {
        let relative = path.strip_prefix(&self.path).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "path is outside the owned stage {}: {}",
                    self.path.display(),
                    path.display()
                ),
            )
        })?;
        if relative.as_os_str().is_empty()
            || relative
                .components()
                .any(|component| !matches!(component, Component::Normal(_)))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "path is not a file inside the owned stage {}: {}",
                    self.path.display(),
                    path.display()
                ),
            ));
        }
        Ok(relative)
    }
}

/// Write `bytes` to `relative` inside `stage`.
///
/// The free-function form matches the publication-seam vocabulary at call
/// sites that do not otherwise name the stage.
pub fn write_in_owned_stage(
    stage: &StageDir,
    relative: impl AsRef<Path>,
    bytes: &[u8],
) -> io::Result<()> {
    stage.write(relative, bytes)
}

/// Write the file a GNU primitive was asked to write at the user's path.
///
/// This is the seam for `write-region`, `bookmark-save`, a process's output
/// file, and `redirect-debugging-output`: GNU semantics apply to the exact
/// path the user named, so atomic publication onto a different path is not
/// what the primitive means.
pub fn gnu_user_file_write(path: impl AsRef<Path>, bytes: &[u8]) -> io::Result<()> {
    let path = path.as_ref();
    #[expect(
        clippy::disallowed_methods,
        reason = "GNU user-file seam: a primitive writes the exact path the user named, with GNU semantics."
    )]
    let written = std::fs::write(path, bytes);
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_file_creation_keeps_the_existing_inode() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("lock");
        let first = open_lock_file(&path).expect("create lock");
        #[cfg(unix)]
        let first_inode = {
            use std::os::unix::fs::MetadataExt;
            first.file().metadata().expect("metadata").ino()
        };
        drop(first);
        let second = open_lock_file(&path).expect("reopen lock");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                second.file().metadata().expect("metadata").ino(),
                first_inode
            );
        }
        assert!(open_existing_lock_file(&path).is_ok());
        let missing = directory.path().join("absent");
        assert_eq!(
            open_existing_lock_file(&missing)
                .expect_err("must not create")
                .kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn append_diagnostic_preserves_prior_bytes() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("stats.log");
        append_diagnostic(&path, b"one\n").expect("first append");
        append_diagnostic(&path, b"two\n").expect("second append");
        assert_eq!(std::fs::read(&path).expect("read"), b"one\ntwo\n");
        write_diagnostic(&path, b"replaced\n").expect("replace");
        assert_eq!(std::fs::read(&path).expect("read"), b"replaced\n");
    }

    #[test]
    fn stage_writes_stay_inside_the_owned_root() {
        let parent = tempfile::tempdir().expect("tempdir");
        let stage = StageDir::create(parent.path().join("stage")).expect("create stage");
        stage.write("fixture.el", b"(setq x 1)").expect("write");
        stage
            .write("nested/output.txt", b"nested")
            .expect("write nested");
        assert_eq!(
            std::fs::read(stage.path().join("fixture.el")).expect("read"),
            b"(setq x 1)"
        );
        let mut file = stage.create_file("empty.txt").expect("create file");
        file.write_all(b"bytes").expect("write file");
        stage
            .copy_in(&stage.path().join("fixture.el"), "copy.el")
            .expect("copy in");
        stage
            .hard_link_in(&stage.path().join("fixture.el"), "link.el")
            .expect("hard link in");
        stage
            .rename_in(&stage.path().join("copy.el"), "moved.el")
            .expect("rename in");
        stage
            .rename_at(
                &stage.path().join("moved.el"),
                &stage.path().join("nested/moved.el"),
            )
            .expect("rename at");
        for escape in ["/etc/passwd", "../outside", "nested/../../outside", "."] {
            assert!(
                stage.write(escape, b"x").is_err(),
                "stage accepted escaping path {escape}"
            );
        }
        assert!(
            stage
                .write_at(&parent.path().join("outside"), b"x")
                .is_err(),
            "write_at accepted a path outside the stage"
        );
        assert_eq!(
            StageDir::at(stage.path().join("fixture.el"))
                .expect_err("a file is not a stage root")
                .kind(),
            io::ErrorKind::NotADirectory
        );
    }

    #[test]
    fn gnu_user_file_write_writes_the_named_path() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("init.el");
        gnu_user_file_write(&path, b"(setq gnu t)").expect("write");
        assert_eq!(std::fs::read(&path).expect("read"), b"(setq gnu t)");
    }
}
