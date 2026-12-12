//! Scoped test scratch, with failure retention explicitly requested by the user.

use std::ffi::OsStr;
use std::io;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const ROOT_NAME: &str = "test-scratch";
const RANDOM_SUFFIX_BYTES: usize = 6;

fn scratch_prefix(label: &str) -> String {
    let label: String = label
        .chars()
        .take(20)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("nmts-{label}-")
}

#[cfg(unix)]
fn dir_identity(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::symlink_metadata(path)?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(unix)]
fn root_removed_or_replaced(root: &Path, before: (u64, u64)) -> bool {
    match dir_identity(root) {
        Ok(after) => after != before,
        Err(error) if error.kind() == io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

const SHARED_ROOT_ATTEMPTS: u32 = 64;

/// Retry a Windows sharing violation on the shared placement root.
///
/// Concurrent owners create a leaf and then `remove_dir` the empty root.
/// Win32 reports that overlap as `ERROR_ACCESS_DENIED` (5) or
/// `ERROR_SHARING_VIOLATION` (32), where macOS APFS reports `EINVAL` and
/// other Unix hosts report `ENOENT`. The numeric codes are Win32 values:
/// Unix errno 5 is `EIO` and is not this race. The last attempt returns
/// false so a real denial is returned unchanged instead of being relabeled.
#[cfg(windows)]
const WINDOWS_ERROR_ACCESS_DENIED: i32 = 5;
#[cfg(windows)]
const WINDOWS_ERROR_SHARING_VIOLATION: i32 = 32;

fn retry_shared_root_sharing(error: &io::Error, attempt: u32) -> bool {
    #[cfg(windows)]
    {
        if matches!(
            error.raw_os_error(),
            Some(WINDOWS_ERROR_ACCESS_DENIED) | Some(WINDOWS_ERROR_SHARING_VIOLATION)
        ) && attempt + 1 < SHARED_ROOT_ATTEMPTS
        {
            if attempt < 8 {
                std::thread::yield_now();
            } else {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            return true;
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (error, attempt);
    }
    false
}

fn remove_placement_root(root: &Path) {
    for attempt in 0..SHARED_ROOT_ATTEMPTS {
        match std::fs::remove_dir(root) {
            Ok(()) => return,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                ) =>
            {
                return;
            }
            Err(error) => {
                if retry_shared_root_sharing(&error, attempt) {
                    continue;
                }
                eprintln!(
                    "could not remove empty test scratch root {}: {error}",
                    root.display()
                );
                return;
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Retention {
    Remove,
    RequestedFailure,
    Diagnostic,
}

impl Retention {
    fn for_test() -> Self {
        if std::env::var_os("NEOMACS_KEEP_TEST_SCRATCH").is_some_and(|value| value == "1") {
            Self::RequestedFailure
        } else {
            Self::Remove
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum RootAccess {
    Placement,
    #[cfg(unix)]
    PrivateSystem {
        uid: libc::uid_t,
    },
}

impl RootAccess {
    fn namespace(self) -> String {
        match self {
            Self::Placement => ROOT_NAME.to_owned(),
            #[cfg(unix)]
            Self::PrivateSystem { uid } => format!("nmts-{uid}"),
        }
    }

    fn prepare(self, root: &Path) -> io::Result<()> {
        match self {
            Self::Placement => std::fs::create_dir_all(root),
            #[cfg(unix)]
            Self::PrivateSystem { uid } => {
                use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

                // Set private permissions in the mkdir itself: there must be
                // no writable-parent window before a later chmod.
                match std::fs::DirBuilder::new().mode(0o700).create(root) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error),
                }
                let metadata = std::fs::symlink_metadata(root)?;
                if !metadata.file_type().is_dir()
                    || metadata.uid() != uid
                    || metadata.permissions().mode() & 0o777 != 0o700
                {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!(
                            "test scratch namespace {} must be a real private directory owned by uid {uid}",
                            root.display()
                        ),
                    ));
                }
                Ok(())
            }
        }
    }

    #[cfg(unix)]
    fn trusted_base(self, candidate: &Path) -> io::Result<PathBuf> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let Self::PrivateSystem { uid } = self else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a private system namespace is required",
            ));
        };
        let base = std::fs::canonicalize(candidate)?;
        // Canonical spelling prevents symlink aliases from changing the path
        // seen by the editors. Every containing directory must prevent an
        // unrelated uid from replacing a trusted directory entry. A root- or
        // current-user-owned sticky directory (such as /tmp) permits shared
        // creation without permitting replacement of this uid's entries.
        for ancestor in base.ancestors() {
            let metadata = std::fs::symlink_metadata(ancestor)?;
            let mode = metadata.permissions().mode();
            let trusted_owner = metadata.uid() == uid || metadata.uid() == 0;
            let protected_entries = mode & 0o022 == 0 || mode & 0o1000 != 0;
            if !metadata.file_type().is_dir() || !trusted_owner || !protected_entries {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "test scratch base {} has an untrusted containing directory {}",
                        base.display(),
                        ancestor.display()
                    ),
                ));
            }
        }
        Ok(base)
    }
}

#[derive(Debug)]
struct ScratchOwner {
    directory: Option<tempfile::TempDir>,
    path: PathBuf,
    root: PathBuf,
    access: RootAccess,
    retention: Retention,
    failed: AtomicBool,
}

/// A unique test directory removed when its last owner leaves scope.
///
/// Keep an owner alive through child teardown and the assertions that consume
/// artifacts. Clones share ownership; cloning a path does not. Ordinary failure
/// also cleans up. `NEOMACS_KEEP_TEST_SCRATCH=1` retains failed scratch and prints
/// its path. Panics are detected on unwind; Result-based harnesses should call
/// [`Self::mark_failed`] before returning an error.
#[must_use = "keep the scratch owner alive until children and assertions finish"]
#[derive(Debug, Clone)]
pub struct TestScratchDir {
    owner: Arc<ScratchOwner>,
}

impl TestScratchDir {
    /// Create beneath the checkout's single `tmp/test-scratch` root.
    pub fn new(label: &str) -> io::Result<Self> {
        let workspace = std::env::var_os("NEXTEST_WORKSPACE_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_WORKSPACE_DIR")));
        Self::new_in(workspace.join("tmp"), label)
    }

    /// Use a placement-sensitive base, retaining the common scratch namespace.
    ///
    /// MELPA backup/project-root fixtures require a checkout-backed base;
    /// socket fixtures require a short one. The caller supplies that existing
    /// placement policy; this type owns the unique leaf and its lifetime.
    /// Shared system temporary bases should use [`Self::bounded`] instead.
    pub fn new_in(base: impl AsRef<Path>, label: &str) -> io::Result<Self> {
        Self::create(base.as_ref(), label, Retention::for_test())
    }

    /// Use a private short-path namespace for Unix sockets and bounded HOME paths.
    ///
    /// On Unix, only the unique test leaf is scoped. Its private per-uid OS
    /// container remains so another uid cannot replace it between constructors.
    pub fn bounded(label: &str) -> io::Result<Self> {
        #[cfg(unix)]
        {
            // Safety: geteuid has no arguments or memory requirements.
            let access = RootAccess::PrivateSystem {
                uid: unsafe { libc::geteuid() },
            };
            let namespace = access.namespace();
            let workspace = std::env::var_os("NEXTEST_WORKSPACE_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(env!("CARGO_WORKSPACE_DIR")));
            let checkout_tmp = std::fs::canonicalize(workspace.join("tmp")).ok();
            // Reserve every byte, including the per-uid namespace and a
            // caller's `/tmp` child, before choosing the base and label length.
            let suffix = 1
                + namespace.len()
                + 1
                + scratch_prefix(label).len()
                + RANDOM_SUFFIX_BYTES
                + "/tmp".len();
            let base = match access.trusted_base(&crate::bounded_temp_base()) {
                Ok(base)
                    if checkout_tmp
                        .as_ref()
                        .is_none_or(|root| !base.starts_with(root))
                        && base.as_os_str().len() + suffix
                            <= crate::CanonicalEnvironment::MAX_TEMP_ROOT_BYTES =>
                {
                    base
                }
                _ => access.trusted_base(Path::new("/tmp"))?,
            };
            let fixed = 1
                + namespace.len()
                + 1
                + scratch_prefix("").len()
                + RANDOM_SUFFIX_BYTES
                + "/tmp".len();
            let label_limit = crate::CanonicalEnvironment::MAX_TEMP_ROOT_BYTES
                .checked_sub(base.as_os_str().len() + fixed)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "no private test scratch namespace fits the canonical temporary-path budget",
                    )
                })?
                .min(20);
            let label: String = label.chars().take(label_limit).collect();
            Self::create_with_access(&base, &label, Retention::for_test(), access)
        }
        #[cfg(not(unix))]
        {
            Self::new_in(crate::bounded_temp_base(), label)
        }
    }

    fn create(base: &Path, label: &str, retention: Retention) -> io::Result<Self> {
        Self::create_with_access(base, label, retention, RootAccess::Placement)
    }

    fn create_with_access(
        base: &Path,
        label: &str,
        retention: Retention,
        access: RootAccess,
    ) -> io::Result<Self> {
        let root = base.join(access.namespace());
        let prefix = scratch_prefix(label);
        // Another owner may remove the empty shared root between mkdir and
        // leaf creation. Retry that race, including the Windows sharing
        // violation it produces, without hiding other I/O errors.
        for attempt in 0..SHARED_ROOT_ATTEMPTS {
            match access.prepare(&root) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    match std::fs::metadata(&root) {
                        Ok(metadata) if metadata.is_dir() => continue,
                        Err(missing) if missing.kind() == io::ErrorKind::NotFound => continue,
                        _ => return Err(error),
                    }
                }
                Err(error) => {
                    if retry_shared_root_sharing(&error, attempt) {
                        continue;
                    }
                    return Err(error);
                }
            }
            #[cfg(unix)]
            let root_before = match dir_identity(&root) {
                Ok(id) => id,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            match tempfile::Builder::new()
                .prefix(&prefix)
                .rand_bytes(RANDOM_SUFFIX_BYTES)
                .tempdir_in(&root)
            {
                Ok(directory) => {
                    let path = directory.path().to_path_buf();
                    return Ok(Self {
                        owner: Arc::new(ScratchOwner {
                            directory: Some(directory),
                            path,
                            root,
                            access,
                            retention,
                            failed: AtomicBool::new(false),
                        }),
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                // On macOS APFS, mkdir inside a parent directory concurrently
                // unlinked by another owner's remove_dir(&self.root) can fail
                // with EINVAL (InvalidInput) instead of ENOENT. Only treat it
                // as the shared-root teardown race when root actually vanished
                // or was replaced by a different inode, so genuine InvalidInput
                // errors on an intact root are never hidden.
                #[cfg(unix)]
                Err(error)
                    if error.kind() == io::ErrorKind::InvalidInput
                        && root_removed_or_replaced(&root, root_before) =>
                {
                    continue;
                }
                Err(error) => {
                    if retry_shared_root_sharing(&error, attempt) {
                        continue;
                    }
                    return Err(error);
                }
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "test scratch root repeatedly disappeared during creation",
        ))
    }

    pub fn path(&self) -> &Path {
        &self.owner.path
    }

    /// Record a Result-based or subprocess failure before releasing this owner.
    pub fn mark_failed(&self) {
        self.owner.failed.store(true, Ordering::Relaxed);
    }
}

impl Drop for TestScratchDir {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.mark_failed();
        }
    }
}

impl Drop for ScratchOwner {
    fn drop(&mut self) {
        let Some(directory) = self.directory.take() else {
            return;
        };
        let keep = match self.retention {
            Retention::Remove => false,
            Retention::RequestedFailure => self.failed.load(Ordering::Relaxed),
            Retention::Diagnostic => true,
        };
        if keep {
            let path = directory.keep();
            eprintln!("retained test scratch: {}", path.display());
            return;
        }
        if let Err(error) = directory.close() {
            eprintln!(
                "could not remove test scratch {}: {error}",
                self.path.display()
            );
        }
        // A validated private OS container must keep its inode: removing it
        // would let a different uid replace it between another constructor's
        // validation and unique-leaf mkdir. Only per-test leaves are scoped.
        match self.access {
            RootAccess::Placement => {}
            #[cfg(unix)]
            RootAccess::PrivateSystem { .. } => return,
        }
        remove_placement_root(&self.root);
    }
}

impl Deref for TestScratchDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        self.path()
    }
}

impl AsRef<Path> for &TestScratchDir {
    fn as_ref(&self) -> &Path {
        self.path()
    }
}

impl AsRef<OsStr> for &TestScratchDir {
    fn as_ref(&self) -> &OsStr {
        self.path().as_os_str()
    }
}

impl PartialEq for TestScratchDir {
    fn eq(&self, other: &Self) -> bool {
        self.path() == other.path()
    }
}

impl Eq for TestScratchDir {}

/// Explicit output ownership for a manual diagnostic that must remain on disk.
///
/// Tests should use [`TestScratchDir`]; this type is for a diagnostic command's
/// requested deliverable. Its retained path is always printed.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticScratchDir(TestScratchDir);

impl DiagnosticScratchDir {
    pub fn new(label: &str) -> io::Result<Self> {
        let workspace = std::env::var_os("NEXTEST_WORKSPACE_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_WORKSPACE_DIR")));
        Self::new_in(workspace.join("tmp"), label)
    }

    pub fn new_in(base: impl AsRef<Path>, label: &str) -> io::Result<Self> {
        TestScratchDir::create(base.as_ref(), label, Retention::Diagnostic).map(Self)
    }

    pub fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Deref for DiagnosticScratchDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        self.path()
    }
}

impl AsRef<Path> for DiagnosticScratchDir {
    fn as_ref(&self) -> &Path {
        self.path()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_scratch_cleans_the_checkout_namespace() {
        let scratch = TestScratchDir::new("default").unwrap();
        let path = scratch.path().to_path_buf();
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("nmts-default-")
        );
        drop(scratch);
        assert!(!path.exists());
    }

    #[test]
    fn last_owner_removes_nested_artifacts_and_empty_root() {
        let base = tempfile::tempdir().unwrap();
        let scratch = TestScratchDir::new_in(base.path(), "nested").unwrap();
        let path = scratch.path().to_path_buf();
        std::fs::create_dir_all(path.join("nested/deeper")).unwrap();
        std::fs::write(path.join("nested/deeper/output"), "artifact").unwrap();
        let final_owner = scratch.clone();
        drop(scratch);
        assert!(path.exists(), "a live owner still needs its artifacts");
        drop(final_owner);
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(base.path()).unwrap().count(), 0);
    }

    fn failure_fixture(keep: bool, panic: bool) {
        let base = tempfile::tempdir().unwrap();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "scratch::tests::scratch_failure_fixture",
                "--nocapture",
            ])
            .env("NEOMACS_SCRATCH_FIXTURE_BASE", base.path())
            .env(
                "NEOMACS_SCRATCH_FIXTURE_FAILURE",
                if panic { "panic" } else { "result" },
            );
        if keep {
            command.env("NEOMACS_KEEP_TEST_SCRATCH", "1");
        } else {
            command.env_remove("NEOMACS_KEEP_TEST_SCRATCH");
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.success(), !panic);
        let root = base.path().join(ROOT_NAME);
        if keep {
            assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
            assert!(String::from_utf8_lossy(&output.stderr).contains("retained test scratch:"));
        } else {
            assert!(!root.exists(), "failure cleanup is the default");
        }
    }

    #[test]
    fn failure_cleanup_is_default_and_retention_requires_opt_in() {
        for panic in [false, true] {
            failure_fixture(false, panic);
            failure_fixture(true, panic);
        }
    }

    #[test]
    fn scratch_failure_fixture() {
        let Some(base) = std::env::var_os("NEOMACS_SCRATCH_FIXTURE_BASE") else {
            return;
        };
        if std::env::var_os("NEOMACS_SCRATCH_FIXTURE_FAILURE").is_some_and(|v| v == "bounded") {
            let scratch = TestScratchDir::bounded("01234567890123456789").unwrap();
            let bytes = scratch.join("tmp").as_os_str().len();
            assert!(
                bytes <= crate::CanonicalEnvironment::MAX_TEMP_ROOT_BYTES,
                "bounded scratch plus tmp uses {bytes} bytes"
            );
            return;
        }
        let scratch = TestScratchDir::new_in(base, "failure").unwrap();
        std::fs::write(scratch.join("failure.log"), "evidence").unwrap();
        if std::env::var_os("NEOMACS_SCRATCH_FIXTURE_FAILURE").is_some_and(|v| v == "panic") {
            panic!("intentional scratch retention fixture");
        }
        scratch.mark_failed();
    }

    #[test]
    #[cfg(unix)]
    fn bounded_scratch_preserves_canonical_temp_budget_with_long_ambient_base() {
        let base = tempfile::Builder::new()
            .prefix("budget-")
            .tempdir_in(std::fs::canonicalize("/tmp").unwrap())
            .unwrap();
        let length = base.path().as_os_str().len();
        assert!(length < 31);
        let ambient = base.path().join("x".repeat(32 - length - 1));
        std::fs::create_dir(&ambient).unwrap();
        assert_eq!(ambient.as_os_str().len(), 32);
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "scratch::tests::scratch_failure_fixture",
                "--nocapture",
            ])
            .env("TMPDIR", &ambient)
            .env("NEOMACS_SCRATCH_FIXTURE_BASE", &ambient)
            .env("NEOMACS_SCRATCH_FIXTURE_FAILURE", "bounded")
            .env_remove("NEOMACS_KEEP_TEST_SCRATCH")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn concurrent_scopes_leave_no_scratch_entries() {
        let base = tempfile::tempdir().unwrap();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let base = base.path();
                scope.spawn(move || {
                    for _ in 0..256 {
                        let scratch = TestScratchDir::new_in(base, "parallel").unwrap();
                        std::fs::write(scratch.join("output"), "data").unwrap();
                    }
                });
            }
        });
        assert_eq!(std::fs::read_dir(base.path()).unwrap().count(), 0);
    }

    #[test]
    fn shared_root_sharing_retries_only_windows_denial_codes() {
        let denied = io::Error::from_raw_os_error(5);
        let sharing = io::Error::from_raw_os_error(32);
        let missing = io::Error::new(io::ErrorKind::NotFound, "gone");
        let exists = io::Error::from_raw_os_error(183);
        #[cfg(windows)]
        {
            assert!(retry_shared_root_sharing(&denied, 0));
            assert!(retry_shared_root_sharing(&sharing, 0));
            assert!(!retry_shared_root_sharing(
                &denied,
                SHARED_ROOT_ATTEMPTS - 1
            ));
            assert!(!retry_shared_root_sharing(&missing, 0));
            assert!(!retry_shared_root_sharing(&exists, 0));
        }
        #[cfg(not(windows))]
        {
            assert!(!retry_shared_root_sharing(&denied, 0));
            assert!(!retry_shared_root_sharing(&sharing, 0));
            assert!(!retry_shared_root_sharing(&missing, 0));
            assert!(!retry_shared_root_sharing(&exists, 0));
        }
    }

    #[test]
    fn an_existing_file_is_not_replaced_or_hidden_by_root_retries() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join(ROOT_NAME);
        std::fs::write(&root, "existing data").unwrap();
        let error = TestScratchDir::new_in(base.path(), "refuse-file").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&root).unwrap(), "existing data");
    }

    #[test]
    #[cfg(unix)]
    fn root_removed_or_replaced_distinguishes_intact_removed_and_recreated_roots() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join(ROOT_NAME);
        std::fs::create_dir(&root).unwrap();
        let before = dir_identity(&root).unwrap();
        assert!(!root_removed_or_replaced(&root, before));

        // Two live directories cannot share an inode. Create the sibling while
        // the original still exists so ext4 and APFS reuse after unlink cannot
        // make them look identical.
        let other = base.path().join("other-root");
        std::fs::create_dir(&other).unwrap();
        let other_id = dir_identity(&other).unwrap();
        assert_ne!(other_id, before);
        assert!(root_removed_or_replaced(&other, before));

        std::fs::remove_dir(&root).unwrap();
        assert!(root_removed_or_replaced(&root, before));

        std::fs::create_dir(&root).unwrap();
        let after = dir_identity(&root).unwrap();
        // Same (dev, ino) is not an observable replacement. APFS and ext4 may
        // recycle the inode of the directory just removed.
        assert_eq!(root_removed_or_replaced(&root, before), after != before);
    }

    #[test]
    fn explicit_diagnostic_retains_and_reports_its_artifact() {
        let base = tempfile::tempdir().unwrap();
        let diagnostic = DiagnosticScratchDir::new_in(base.path(), "manual").unwrap();
        let path = diagnostic.path().to_path_buf();
        drop(diagnostic);
        assert!(path.exists());
    }
    #[cfg(unix)]
    fn namespace_fixture(mode: &str) {
        let base = tempfile::Builder::new()
            .prefix("n-")
            .tempdir_in(std::fs::canonicalize("/tmp").unwrap())
            .unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "scratch::tests::bounded_namespace_security_fixture",
                "--nocapture",
            ])
            .env("TMPDIR", base.path())
            .env("NEOMACS_NAMESPACE_FIXTURE_MODE", mode)
            .env("NEOMACS_NAMESPACE_FIXTURE_BASE", base.path())
            .env_remove("NEOMACS_KEEP_TEST_SCRATCH")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "namespace fixture {mode} failed:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    #[cfg(unix)]
    fn bounded_namespace_is_private_even_with_permissive_umask() {
        namespace_fixture("private");
    }

    #[test]
    #[cfg(unix)]
    fn bounded_namespace_refuses_symlink_without_touching_target() {
        namespace_fixture("symlink");
    }

    #[test]
    #[cfg(unix)]
    fn bounded_namespace_refuses_unsafe_permissions_without_taking_ownership() {
        namespace_fixture("unsafe-permissions");
    }

    #[test]
    #[cfg(unix)]
    fn bounded_namespace_stays_private_across_leaf_lifetimes() {
        namespace_fixture("persistent");
    }

    #[test]
    #[cfg(unix)]
    fn bounded_namespace_security_fixture() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let Some(mode) = std::env::var_os("NEOMACS_NAMESPACE_FIXTURE_MODE") else {
            return;
        };
        let base = PathBuf::from(std::env::var_os("NEOMACS_NAMESPACE_FIXTURE_BASE").unwrap());
        // The parent reexecutes exactly this fixture in a private short base;
        // no other test body runs here while the process-wide umask changes.
        // Safety: umask has no pointer arguments and this child is isolated.
        let previous_umask = unsafe { libc::umask(0) };
        struct RestoreUmask(libc::mode_t);
        impl Drop for RestoreUmask {
            fn drop(&mut self) {
                // Safety: this isolated fixture restores its original mask.
                unsafe { libc::umask(self.0) };
            }
        }
        let _restore_umask = RestoreUmask(previous_umask);
        let scratch = TestScratchDir::bounded("probe").unwrap();
        let namespace = scratch.path().parent().unwrap().to_path_buf();
        assert_eq!(namespace.parent(), Some(base.as_path()));
        if mode == "persistent" {
            let before = std::fs::symlink_metadata(&namespace).unwrap();
            let leaf = scratch.path().to_path_buf();
            drop(scratch);
            assert!(!leaf.exists(), "the per-test leaf must be removed");
            let after = std::fs::symlink_metadata(&namespace).unwrap();
            assert_eq!((after.dev(), after.ino()), (before.dev(), before.ino()));
            assert_eq!(after.uid(), before.uid());
            assert_eq!(after.permissions().mode() & 0o777, 0o700);
            assert_eq!(std::fs::read_dir(&namespace).unwrap().count(), 0);
            let second = TestScratchDir::bounded("probe").unwrap();
            assert_eq!(second.path().parent(), Some(namespace.as_path()));
            drop(second);
            let final_metadata = std::fs::symlink_metadata(&namespace).unwrap();
            assert_eq!(
                (
                    final_metadata.dev(),
                    final_metadata.ino(),
                    final_metadata.uid()
                ),
                (before.dev(), before.ino(), before.uid())
            );
            assert_eq!(final_metadata.permissions().mode() & 0o777, 0o700);
            assert_eq!(std::fs::read_dir(&namespace).unwrap().count(), 0);
            return;
        }
        if mode == "private" {
            let metadata = std::fs::symlink_metadata(&namespace).unwrap();
            assert!(metadata.file_type().is_dir());
            // Safety: geteuid has no arguments or memory requirements.
            assert_eq!(metadata.uid(), unsafe { libc::geteuid() });
            assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
            assert!(
                scratch.join("tmp").as_os_str().len()
                    <= crate::CanonicalEnvironment::MAX_TEMP_ROOT_BYTES
            );
            return;
        }
        let leaf = scratch.path().to_path_buf();
        drop(scratch);
        assert!(
            !leaf.exists(),
            "the first scope must release its unique leaf"
        );
        // This is a private fixture base, not the shared system namespace.
        // Remove only the derived empty container to simulate poisoned reuse.
        match std::fs::remove_dir(&namespace) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => panic!("remove private fixture namespace: {error}"),
        }
        if mode == "symlink" {
            let target = base.join("do-not-touch");
            std::fs::create_dir(&target).unwrap();
            std::fs::write(target.join("sentinel"), "foreign evidence").unwrap();
            std::os::unix::fs::symlink(&target, &namespace).unwrap();
            let result = TestScratchDir::bounded("probe");
            assert!(
                result.is_err(),
                "a namespace symlink must be rejected: {result:?}"
            );
            assert!(
                std::fs::symlink_metadata(&namespace)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(std::fs::read_link(&namespace).unwrap(), target);
            assert_eq!(
                std::fs::read_to_string(target.join("sentinel")).unwrap(),
                "foreign evidence"
            );
            assert_eq!(std::fs::read_dir(&target).unwrap().count(), 1);
        } else {
            assert_eq!(mode, "unsafe-permissions");
            std::fs::create_dir(&namespace).unwrap();
            std::fs::set_permissions(&namespace, std::fs::Permissions::from_mode(0o777)).unwrap();
            std::fs::write(namespace.join("sentinel"), "foreign evidence").unwrap();
            let result = TestScratchDir::bounded("probe");
            assert!(
                result.is_err(),
                "an unsafe namespace must be rejected: {result:?}"
            );
            assert_eq!(
                std::fs::symlink_metadata(&namespace)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o777
            );
            assert_eq!(
                std::fs::read_to_string(namespace.join("sentinel")).unwrap(),
                "foreign evidence"
            );
            assert_eq!(std::fs::read_dir(&namespace).unwrap().count(), 1);
        }
    }
}
