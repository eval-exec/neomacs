//! An exclusive, OS-locked lease on one webview profile directory.
//!
//! Two Neomacs instances must never share one browser-profile store: a shared
//! store means a WebView2 browser process (or a WebKitGTK website-data
//! directory, or a WKWebView data store) serves two owners, so one instance
//! can neither identify "its" processes by the profile directory nor tear them
//! down without touching the other's. The lease makes ownership a fact: the
//! slot directory can be named by exactly one live process.
//!
//! Slot 1 is the configured root itself, so existing users keep their cookies
//! and logins. Later slots are sibling directories `<root>-<n>`. The lock file
//! lives inside the slot; the OS releases the lock when the process exits,
//! including on a crash, so there is no stale-lock protocol. The owner record
//! only names the holder to a human; a stale one is replaced by the next
//! holder and never grants or denies the slot on its own.
//!
//! The lock file itself carries no data: Windows byte-range locks are
//! mandatory, so a second handle cannot read a locked file even to learn who
//! holds it. The owner record is a sibling `owner` file written by the
//! holder, readable while the lock is held, and replaced by the next holder.

use std::fmt;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use crate::model::ProfileSlotPolicy;

/// How many slots one root may fan out to before acquisition fails.
pub(crate) const SLOT_LIMIT: u32 = 16;
pub(crate) const LOCK_FILE_NAME: &str = ".neomacs-profile.lock";
pub(crate) const OWNER_FILE_NAME: &str = ".neomacs-profile.owner";

/// An owned lease on one profile directory. The lock is held for as long as
/// this value lives; it is released (by the OS) when the value drops or the
/// process exits.
#[derive(Debug)]
pub(crate) struct ProfileSlot {
    directory: PathBuf,
    _lock: File,
}

/// The last writer of a slot's owner file. Chromium's ProcessSingleton, the
/// Firefox parent.lock, and Electron's requestSingleInstanceLock all carry
/// this kind of owner record; it makes "in use" errors actionable and guards
/// the case where a network filesystem does not enforce the OS lock.
#[derive(Clone, Debug)]
pub(crate) struct SlotOwner {
    pub(crate) pid: u32,
    pub(crate) host: String,
    pub(crate) since_unix: u64,
    pub(crate) version: String,
}

impl SlotOwner {
    fn read(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let mut pid = None;
        let mut host = None;
        let mut since_unix = None;
        let mut version = None;
        for line in text.lines() {
            if let Some(value) = line.strip_prefix("pid=") {
                pid = value.parse().ok();
            } else if let Some(value) = line.strip_prefix("host=") {
                host = Some(value.to_string());
            } else if let Some(value) = line.strip_prefix("since=") {
                since_unix = value.parse().ok();
            } else if let Some(value) = line.strip_prefix("version=") {
                version = Some(value.to_string());
            }
        }
        Some(Self {
            pid: pid?,
            host: host?,
            since_unix: since_unix?,
            version: version.unwrap_or_default(),
        })
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "the owner record is diagnostic metadata beside the locked file; the OS lock is the lease and the record is replaced by the next holder."
    )]
    fn write(&self, path: &Path) -> std::io::Result<()> {
        std::fs::write(
            path,
            format!(
                "pid={}\nhost={}\nsince={}\nversion={}\n",
                self.pid, self.host, self.since_unix, self.version
            ),
        )
    }
}

fn own_host() -> String {
    #[cfg(unix)]
    {
        let mut buffer = [0_u8; 256];
        // SAFETY: `buffer` is a valid writable array and gethostname writes at
        // most its length.
        let result = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
        if result == 0 {
            let end = buffer
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(buffer.len());
            return String::from_utf8_lossy(&buffer[..end]).into_owned();
        }
    }
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default()
}

#[derive(Debug)]
pub(crate) enum ProfileSlotError {
    /// The slot is held (or its metadata names another host, where the OS
    /// lock may not be enforced). `owner` is present when the lock file
    /// carried owner metadata.
    Held {
        directory: PathBuf,
        owner: Option<SlotOwner>,
    },
    /// Every slot under this root is locked by a live instance.
    Exhausted { root: PathBuf },
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

impl fmt::Display for ProfileSlotError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Held {
                directory,
                owner: Some(owner),
            } if owner.host != own_host() => write!(
                formatter,
                "webview profile directory {} is owned by pid {} on {} since {} (neomacs {}); a different host holds it and network-filesystem locks may not be enforced here",
                directory.display(),
                owner.pid,
                owner.host,
                owner.since_unix,
                owner.version
            ),
            Self::Held {
                directory,
                owner: Some(owner),
            } => write!(
                formatter,
                "webview profile directory {} is in use by pid {} on {} since {} (neomacs {})",
                directory.display(),
                owner.pid,
                owner.host,
                owner.since_unix,
                owner.version
            ),
            Self::Held {
                directory,
                owner: None,
            } => write!(
                formatter,
                "webview profile directory {} is locked by another running Neomacs instance",
                directory.display()
            ),
            Self::Exhausted { root } => write!(
                formatter,
                "all {SLOT_LIMIT} webview profile slots under {} are in use by running Neomacs instances",
                root.display()
            ),
            Self::Io { path, source } => {
                write!(
                    formatter,
                    "failed to lock webview profile {path:?}: {source}"
                )
            }
        }
    }
}

impl std::error::Error for ProfileSlotError {}

enum SlotAttempt {
    Acquired(ProfileSlot),
    Busy(Option<SlotOwner>),
}

impl ProfileSlot {
    /// Acquire the first lockable slot for `root`.
    ///
    /// `FirstFree` tries slot 1 and then `root-2`, `root-3`, ...; `Exclusive`
    /// tries only slot 1 and reports `Held` when another live instance has it.
    /// A slot whose lock-file metadata names a different host is refused even
    /// when the OS lock succeeds: on NFS/SMB the lock may not be enforced
    /// across hosts, and the metadata is the cross-check.
    pub(crate) fn acquire(
        root: &Path,
        policy: ProfileSlotPolicy,
    ) -> Result<Self, ProfileSlotError> {
        let limit = match policy {
            ProfileSlotPolicy::Exclusive => 1,
            ProfileSlotPolicy::FirstFree => SLOT_LIMIT,
        };
        for index in 1..=limit {
            let directory = slot_directory(root, index);
            match Self::try_slot(&directory)? {
                SlotAttempt::Acquired(slot) => return Ok(slot),
                SlotAttempt::Busy(owner) => {
                    let foreign = owner.as_ref().is_some_and(|owner| owner.host != own_host());
                    if foreign || matches!(policy, ProfileSlotPolicy::Exclusive) {
                        return Err(ProfileSlotError::Held { directory, owner });
                    }
                    // A same-host live owner holds this slot; try the next.
                }
            }
        }
        Err(ProfileSlotError::Exhausted {
            root: root.to_path_buf(),
        })
    }

    /// The leased directory. This is the webview backend's user-data
    /// directory (WebView2 appends its own `EBWebView` below it).
    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "the profile lock file is opened in place so the OS lock is taken on the file itself; publishing it through the seam would release the lock"
    )]
    fn try_slot(directory: &Path) -> Result<SlotAttempt, ProfileSlotError> {
        std::fs::create_dir_all(directory).map_err(|source| ProfileSlotError::Io {
            path: directory.to_path_buf(),
            source,
        })?;
        let lock_path = directory.join(LOCK_FILE_NAME);
        let owner_path = directory.join(OWNER_FILE_NAME);
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|source| ProfileSlotError::Io {
                path: lock_path.clone(),
                source,
            })?;
        let existing = SlotOwner::read(&owner_path);
        match fs4::FileExt::try_lock(&lock) {
            Ok(()) => {
                if existing
                    .as_ref()
                    .is_some_and(|owner| owner.host != own_host())
                {
                    // The lock succeeded, but another host's lease record is
                    // still present: this filesystem did not enforce the lock
                    // across hosts. Refuse the slot.
                    return Ok(SlotAttempt::Busy(existing));
                }
                let owner = SlotOwner {
                    pid: std::process::id(),
                    host: own_host(),
                    since_unix: std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|elapsed| elapsed.as_secs())
                        .unwrap_or(0),
                    version: env!("CARGO_PKG_VERSION").to_string(),
                };
                owner
                    .write(&owner_path)
                    .map_err(|source| ProfileSlotError::Io {
                        path: owner_path.clone(),
                        source,
                    })?;
                Ok(SlotAttempt::Acquired(Self {
                    directory: directory.to_path_buf(),
                    _lock: lock,
                }))
            }
            Err(fs4::TryLockError::WouldBlock) => Ok(SlotAttempt::Busy(existing)),
            Err(fs4::TryLockError::Error(source)) => Err(ProfileSlotError::Io {
                path: lock_path,
                source,
            }),
        }
    }
}

/// Slot 1 is the root itself; later slots are siblings named `<root>-<n>`.
pub(crate) fn slot_directory(root: &Path, index: u32) -> PathBuf {
    debug_assert!(index >= 1);
    if index == 1 {
        return root.to_path_buf();
    }
    let name = root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "webview".to_string());
    root.with_file_name(format!("{name}-{index}"))
}

#[cfg(test)]
mod tests {
    #![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

    use super::*;
    use crate::ProfileSlotPolicy;

    fn scratch(label: &str) -> PathBuf {
        neomacs_test_env::TestScratchDir::new(label)
            .expect("scratch dir")
            .join("profile")
    }

    #[test]
    fn slot_one_is_the_configured_root() {
        assert_eq!(
            slot_directory(Path::new("/data/webview"), 1),
            Path::new("/data/webview")
        );
        assert_eq!(
            slot_directory(Path::new("/data/webview"), 2),
            Path::new("/data/webview-2")
        );
    }

    #[test]
    fn first_free_skips_a_root_held_by_another_lease() {
        let root = scratch("webview-slot-first-free");
        let first = ProfileSlot::acquire(&root, ProfileSlotPolicy::FirstFree).expect("slot 1");
        assert_eq!(first.directory(), root);
        let second = ProfileSlot::acquire(&root, ProfileSlotPolicy::FirstFree).expect("slot 2");
        assert_eq!(second.directory(), slot_directory(&root, 2));
        assert_ne!(first.directory(), second.directory());
    }

    #[test]
    fn foreign_host_metadata_refuses_a_slot_the_os_lock_did_not_enforce() {
        let root = scratch("webview-slot-foreign-owner");
        std::fs::create_dir_all(&root).expect("slot dir");
        std::fs::write(
            root.join(OWNER_FILE_NAME),
            "pid=4242\nhost=another-host\nsince=1700000000\nversion=0.0.22\n",
        )
        .expect("foreign owner metadata");
        let error = ProfileSlot::acquire(&root, ProfileSlotPolicy::Exclusive).expect_err("foreign");
        let message = error.to_string();
        assert!(message.contains("pid 4242 on another-host"), "{message}");
        assert!(
            message.contains("network-filesystem locks may not be enforced"),
            "{message}"
        );
    }

    #[test]
    fn an_explicit_root_held_elsewhere_is_an_error_naming_the_directory() {
        let root = scratch("webview-slot-explicit");
        let _held = ProfileSlot::acquire(&root, ProfileSlotPolicy::Exclusive).expect("slot 1");
        let error = ProfileSlot::acquire(&root, ProfileSlotPolicy::Exclusive).expect_err("held");
        let message = error.to_string();
        assert!(message.contains(&root.display().to_string()), "{message}");
        assert!(message.contains("in use by pid"), "{message}");
    }
}
