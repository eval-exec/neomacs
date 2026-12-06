//! Validated child names for paths beneath an independently retained owner.

use std::io;
use std::path::{Component, Path, PathBuf};

/// A nonempty relative child path without roots, prefixes or parent components.
///
/// Validation owns the checked bytes and permits only normal and current-directory
/// components, including at least one normal component. Joining this value cannot
/// lexically replace a base or walk above it. Native path syntax applies: this is
/// not a portable filename policy or protection against symlink traversal.
///
/// This value owns no directory and extends no cleanup lifetime. Keep the
/// [`crate::TestScratchDir`], `tempfile::TempDir`, or other directory owner alive
/// through every use of the resulting path.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub struct RelativeTestPath(PathBuf);

impl RelativeTestPath {
    /// Validate and copy a relative descendant before using it with `Path::join`.
    pub fn new(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let mut has_child = false;
        for component in path.components() {
            match component {
                Component::Normal(_) => has_child = true,
                Component::CurDir => {}
                Component::Prefix(_) | Component::RootDir | Component::ParentDir => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "test child path must not contain a root, prefix or parent: {path:?}"
                        ),
                    ));
                }
            }
        }
        if !has_child {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "test child path must contain a normal component",
            ));
        }
        Ok(Self(path))
    }
}

impl AsRef<Path> for RelativeTestPath {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::RelativeTestPath;
    use std::io;
    use std::path::Path;

    #[test]
    fn relative_test_path_preserves_valid_child_bytes() {
        for child in [
            "file.txt",
            "nested/file.txt",
            "./nested/./file",
            "with spaces",
            "名字",
        ] {
            let relative = RelativeTestPath::new(child).expect("valid relative child");
            assert_eq!(relative.as_ref().as_os_str(), Path::new(child).as_os_str());
            let base = Path::new("owned-root");
            assert!(base.join(relative).starts_with(base));
        }
    }

    #[test]
    fn relative_test_path_rejects_roots_parents_and_empty_children() {
        for child in [
            "",
            ".",
            "././",
            "..",
            "../outside",
            "child/../outside",
            "/outside",
        ] {
            assert_eq!(
                RelativeTestPath::new(child)
                    .expect_err("invalid child")
                    .kind(),
                io::ErrorKind::InvalidInput,
                "{child:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn relative_test_path_preserves_non_unicode_native_bytes() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let child = OsString::from_vec(b"child-\xff/file".to_vec());
        let relative = RelativeTestPath::new(Path::new(&child)).expect("native child bytes");
        assert_eq!(relative.as_ref().as_os_str(), child);
    }

    #[cfg(windows)]
    #[test]
    fn relative_test_path_rejects_windows_root_and_prefix_forms() {
        for child in [
            r"C:child",
            r"C:\child",
            r"\child",
            r"\\server\share\child",
            r"\\?\C:\child",
        ] {
            assert_eq!(
                RelativeTestPath::new(child)
                    .expect_err("root or prefix")
                    .kind(),
                io::ErrorKind::InvalidInput,
                "{child:?}"
            );
        }
    }
}
