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
//! including on a crash, so there is no stale-lock protocol.
//!
//! The OS lock is the only authority on a local filesystem. The owner record is
//! diagnostic: it names the holder to a human, is rewritten by the next holder,
//! and is removed on a clean release while the lock is still held. It is
//! consulted for refusal only where the lock cannot be trusted, i.e. when the
//! slot lives on a network filesystem (`FilesystemTrust::Network`); there a
//! record naming another host refuses the slot while its liveness stamp is
//! fresh. A stale record never refuses a slot, and the default policy moves on
//! to the next slot instead of failing.
//!
//! The lock file itself carries no data: Windows byte-range locks are
//! mandatory, so a second handle cannot read a locked file even to learn who
//! holds it. The owner record is a sibling file published through the atomic
//! publication seam (it is the cross-check the network branch relies on).

use std::cell::Cell;
use std::fmt;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::model::ProfileSlotPolicy;

/// How many slots one root may fan out to before acquisition fails.
pub(crate) const SLOT_LIMIT: u32 = 16;
pub(crate) const LOCK_FILE_NAME: &str = ".neomacs-profile.lock";
pub(crate) const OWNER_FILE_NAME: &str = ".neomacs-profile.owner";

/// A live holder on a network filesystem refreshes its record's liveness stamp
/// once per minute. Refreshes are driven by the platform's event loop, never by
/// a dedicated sleep loop.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(60);
/// A network record older than this is stale: three consecutive refreshes were
/// missed, so its holder cannot be live. The interval is used ONLY in the
/// network branch, where a cross-host OS lock cannot be trusted; on a local
/// filesystem the lock alone decides and the record is never a refusal reason.
const HEARTBEAT_STALE_AFTER: Duration = Duration::from_secs(180);

/// Whether a slot's filesystem is one whose cross-host OS lock can be trusted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FilesystemTrust {
    /// The OS lock is authoritative; the owner record is diagnostic only.
    Local,
    /// A network filesystem (NFS/SMB/CIFS or a mapped/UNC drive): another
    /// host's lock may not be enforced here, so a live foreign record refuses
    /// the slot even when the local lock succeeds.
    Network,
}

impl FilesystemTrust {
    pub(crate) fn of(path: &Path) -> Self {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt;
            const NFS_SUPER_MAGIC: i64 = 0x6969;
            const SMB_SUPER_MAGIC: i64 = 0x517b;
            const SMB2_MAGIC: i64 = 0xfe53_4d42;
            const CIFS_MAGIC: i64 = 0xff53_4d42;
            let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
                return Self::Local;
            };
            // SAFETY: `c_path` is a NUL-terminated path and `statfs` writes the
            // whole struct on success.
            let mut status: libc::statfs = unsafe { std::mem::zeroed() };
            if unsafe { libc::statfs(c_path.as_ptr(), &mut status) } != 0 {
                return Self::Local;
            }
            let kind = status.f_type as i64;
            if kind == NFS_SUPER_MAGIC
                || kind == SMB_SUPER_MAGIC
                || kind == SMB2_MAGIC
                || kind == CIFS_MAGIC
            {
                Self::Network
            } else {
                Self::Local
            }
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::ffi::OsStrExt;
            let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
                return Self::Local;
            };
            // SAFETY: `c_path` is a NUL-terminated path and `statfs` writes the
            // whole struct on success.
            let mut status: libc::statfs = unsafe { std::mem::zeroed() };
            if unsafe { libc::statfs(c_path.as_ptr(), &mut status) } != 0 {
                return Self::Local;
            }
            let name = status
                .f_fstypename
                .iter()
                .map(|byte| *byte as u8)
                .take_while(|byte| *byte != 0)
                .collect::<Vec<u8>>();
            match name.as_slice() {
                b"nfs" | b"smbfs" | b"afpfs" | b"webdav" => Self::Network,
                _ => Self::Local,
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            let text = path.as_os_str().to_string_lossy();
            if text.starts_with(r"\\") {
                return Self::Network;
            }
            let mut root: Vec<u16> = text
                .chars()
                .take(3)
                .collect::<String>()
                .encode_utf16()
                .collect();
            if root.len() != 3 {
                return Self::Local;
            }
            root.push(0);
            // SAFETY: `root` is a NUL-terminated wide string.
            let kind = unsafe {
                windows::Win32::Storage::FileSystem::GetDriveTypeW(windows::core::PCWSTR(
                    root.as_ptr(),
                ))
            };
            if kind == windows::Win32::System::WindowsProgramming::DRIVE_REMOTE {
                Self::Network
            } else {
                Self::Local
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        {
            let _ = path;
            Self::Local
        }
    }
}

/// An owned lease on one profile directory. The lock is held for as long as
/// this value lives; it is released (by the OS) when the value drops or the
/// process exits.
#[derive(Debug)]
pub(crate) struct ProfileSlot {
    #[cfg(any(not(target_os = "macos"), test))]
    directory: PathBuf,
    #[cfg(target_os = "macos")]
    index: u32,
    owner_path: PathBuf,
    // RAII lock guard held for the lifetime of this ProfileSlot.
    _lock: neomacs_atomic_publish::LockFile,
    heartbeat: Cell<Option<SystemTime>>,
}

/// The last writer of a slot's owner file. Chromium's ProcessSingleton, the
/// Firefox parent.lock, and Electron's requestSingleInstanceLock all carry
/// this kind of owner record; here it is a diagnostic and the network
/// filesystem cross-check, never the lease itself.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SlotOwner {
    pub(crate) pid: u32,
    pub(crate) host: String,
    pub(crate) since_unix: u64,
    pub(crate) version: String,
}

/// The owner record's final line, so a torn read is rejected rather than
/// parsed as a complete record.
const OWNER_END_MARKER: &str = "end=1";

impl SlotOwner {
    fn read(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let mut pid = None;
        let mut host = None;
        let mut since_unix = None;
        let mut version = None;
        let mut ended = false;
        for line in text.lines() {
            if let Some(value) = line.strip_prefix("pid=") {
                pid = value.parse().ok();
            } else if let Some(value) = line.strip_prefix("host=") {
                host = Some(value.to_string());
            } else if let Some(value) = line.strip_prefix("since=") {
                since_unix = value.parse().ok();
            } else if let Some(value) = line.strip_prefix("version=") {
                version = Some(value.to_string());
            } else if line == OWNER_END_MARKER {
                ended = true;
            }
        }
        if !ended {
            return None;
        }
        Some(Self {
            pid: pid?,
            host: host?,
            since_unix: since_unix?,
            version: version.unwrap_or_default(),
        })
    }

    fn write(&self, path: &Path) -> std::io::Result<()> {
        let record = format!(
            "pid={}\nhost={}\nsince={}\nversion={}\n{OWNER_END_MARKER}\n",
            self.pid, self.host, self.since_unix, self.version
        );
        neomacs_atomic_publish::write_atomically(path, record.as_bytes())
            .map_err(|error| error.into_io_error())
    }
}

/// Whether a record written by another host was refreshed recently enough to
/// be a live holder. Only meaningful in the network-filesystem branch.
fn record_is_live(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|modified| {
            SystemTime::now()
                .duration_since(modified)
                .map_or(true, |age| age <= HEARTBEAT_STALE_AFTER)
        })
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

/// The WKWebsiteDataStore identifier payload for (slot index, profile id).
///
/// Slot 1 keeps the legacy derivation exactly (`high = profile >> 48`,
/// `low = profile & 0xffff_ffff_ffff`), so an existing macOS 14+ user keeps
/// cookies and logins. Later slots use a fixed SHA-256 mapping over the slot
/// index and profile, never the absolute path: it is stable across Rust
/// releases and a home-directory rename does not re-key the store.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn store_uuid_parts(index: u32, profile: u64) -> (u16, u64) {
    if index == 1 {
        return (
            ((profile >> 48) & 0xffff) as u16,
            profile & 0x0000_ffff_ffff_ffff,
        );
    }
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"neomacs-webview-slot");
    hasher.update(index.to_be_bytes());
    hasher.update(profile.to_be_bytes());
    let digest = hasher.finalize();
    (
        u16::from_be_bytes([digest[0], digest[1]]),
        u64::from_be_bytes([
            0, 0, digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
        ]),
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HeldReason {
    /// Another instance holds the lock (or a live same-host lease).
    InUse,
    /// A live owner on another host is recorded and this slot's filesystem
    /// cannot enforce the OS lock across hosts.
    NetworkUnenforced,
}

#[derive(Debug)]
pub(crate) enum ProfileSlotError {
    Held {
        directory: PathBuf,
        owner: Option<SlotOwner>,
        reason: HeldReason,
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
                reason,
            } => {
                let why = match reason {
                    HeldReason::InUse => "is in use by",
                    HeldReason::NetworkUnenforced => "is owned on another host by",
                };
                write!(
                    formatter,
                    "webview profile directory {} {why} pid {} on {} since {} (neomacs {})",
                    directory.display(),
                    owner.pid,
                    owner.host,
                    owner.since_unix,
                    owner.version
                )?;
                if matches!(reason, HeldReason::NetworkUnenforced) {
                    write!(
                        formatter,
                        "; the slot is on a network filesystem, where cross-host locks may not be enforced"
                    )?;
                }
                Ok(())
            }
            Self::Held {
                directory,
                owner: None,
                reason,
            } => write!(
                formatter,
                "webview profile directory {} {} (no owner record in the slot)",
                directory.display(),
                match reason {
                    HeldReason::InUse => "is locked by another running Neomacs instance",
                    HeldReason::NetworkUnenforced => {
                        "is on a network filesystem and locked elsewhere"
                    }
                }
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
    Busy {
        owner: Option<SlotOwner>,
        /// A live foreign record on a network filesystem, where the lock that
        /// just succeeded cannot be trusted across hosts.
        network_conflict: bool,
    },
}

impl ProfileSlot {
    /// Acquire the first lockable slot for `root`.
    ///
    /// `FirstFree` tries slot 1 and then `root-2`, `root-3`, ...; `Exclusive`
    /// tries only slot 1 and reports `Held` when another live instance has it.
    /// A live owner on another host refuses a slot only when the slot is on a
    /// network filesystem; everywhere else the OS lock decides.
    pub(crate) fn acquire(
        root: &Path,
        policy: ProfileSlotPolicy,
    ) -> Result<Self, ProfileSlotError> {
        Self::acquire_with_trust(root, policy, |directory| FilesystemTrust::of(directory))
    }

    fn acquire_with_trust(
        root: &Path,
        policy: ProfileSlotPolicy,
        trust_of: impl Fn(&Path) -> FilesystemTrust,
    ) -> Result<Self, ProfileSlotError> {
        let limit = match policy {
            ProfileSlotPolicy::Exclusive => 1,
            ProfileSlotPolicy::FirstFree => SLOT_LIMIT,
        };
        for index in 1..=limit {
            let directory = slot_directory(root, index);
            let trust = trust_of(&directory);
            match Self::try_slot(&directory, trust, index)? {
                SlotAttempt::Acquired(slot) => return Ok(slot),
                SlotAttempt::Busy {
                    owner,
                    network_conflict,
                } => {
                    if matches!(policy, ProfileSlotPolicy::Exclusive) {
                        // An explicit root names the one slot the caller
                        // wants: report the live owner instead of silently
                        // taking a sibling slot. On a network filesystem the
                        // record is the only cross-host evidence; elsewhere
                        // the OS lock itself is the proof.
                        return Err(ProfileSlotError::Held {
                            directory,
                            owner,
                            reason: if network_conflict {
                                HeldReason::NetworkUnenforced
                            } else {
                                HeldReason::InUse
                            },
                        });
                    }
                    // FirstFree moves on to the next slot.
                }
            }
        }
        Err(ProfileSlotError::Exhausted {
            root: root.to_path_buf(),
        })
    }

    /// The leased directory. This is the webview backend's user-data
    /// directory (WebView2 appends its own `EBWebView` below it).
    #[cfg(any(not(target_os = "macos"), test))]
    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    /// The slot index: 1 for the configured root, k for `<root>-k`.
    #[cfg(target_os = "macos")]
    pub(crate) fn index(&self) -> u32 {
        self.index
    }

    /// Refresh the owner record's liveness stamp, at most once per
    /// [`HEARTBEAT_INTERVAL`]. Called from the platform's existing event loop;
    /// the stamp matters only to another host reading this record through a
    /// network filesystem.
    pub(crate) fn refresh_heartbeat(&self) {
        let now = SystemTime::now();
        let due = self.heartbeat.get().is_none_or(|last| {
            now.duration_since(last)
                .map_or(true, |age| age >= HEARTBEAT_INTERVAL)
        });
        if !due {
            return;
        }
        // Write access is what carries FILE_WRITE_ATTRIBUTES on Windows;
        // a read-only handle cannot move the record's mtime there.
        #[expect(
            clippy::disallowed_methods,
            reason = "the owner record's liveness stamp is moved in place; coordination data, not a published artifact."
        )]
        if let Ok(file) = File::options().write(true).open(&self.owner_path)
            && file.set_modified(now).is_ok()
        {
            self.heartbeat.set(Some(now));
        }
    }

    fn try_slot(
        directory: &Path,
        trust: FilesystemTrust,
        index: u32,
    ) -> Result<SlotAttempt, ProfileSlotError> {
        std::fs::create_dir_all(directory).map_err(|source| ProfileSlotError::Io {
            path: directory.to_path_buf(),
            source,
        })?;
        let lock_path = directory.join(LOCK_FILE_NAME);
        let owner_path = directory.join(OWNER_FILE_NAME);
        let lock = neomacs_atomic_publish::open_lock_file(&lock_path).map_err(|source| {
            ProfileSlotError::Io {
                path: lock_path.clone(),
                source,
            }
        })?;
        let existing = SlotOwner::read(&owner_path);
        match fs4::FileExt::try_lock(lock.file()) {
            Ok(()) => {
                let foreign = existing
                    .as_ref()
                    .is_some_and(|owner| owner.host != own_host());
                if trust == FilesystemTrust::Network && foreign && record_is_live(&owner_path) {
                    // The local lock succeeded, but this filesystem does not
                    // enforce it across hosts and a live holder elsewhere is
                    // recorded. `lock` drops here, releasing our lock.
                    return Ok(SlotAttempt::Busy {
                        owner: existing,
                        network_conflict: true,
                    });
                }
                // The OS lock is the authority: the slot is ours, and the
                // record is rewritten (also clearing a crashed holder's).
                let owner = SlotOwner {
                    pid: std::process::id(),
                    host: own_host(),
                    since_unix: SystemTime::now()
                        .duration_since(SystemTime::UNIX_EPOCH)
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
                #[cfg(not(target_os = "macos"))]
                let _ = index;
                Ok(SlotAttempt::Acquired(Self {
                    #[cfg(any(not(target_os = "macos"), test))]
                    directory: directory.to_path_buf(),
                    #[cfg(target_os = "macos")]
                    index,
                    owner_path,
                    _lock: lock,
                    heartbeat: Cell::new(None),
                }))
            }
            Err(fs4::TryLockError::WouldBlock) => Ok(SlotAttempt::Busy {
                owner: existing,
                network_conflict: false,
            }),
            Err(fs4::TryLockError::Error(source)) => Err(ProfileSlotError::Io {
                path: lock_path,
                source,
            }),
        }
    }
}

impl Drop for ProfileSlot {
    fn drop(&mut self) {
        // A clean release clears the record while the lock is still held; a
        // crash leaves it, and the next local holder overwrites it.
        let _ = std::fs::remove_file(&self.owner_path);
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
#[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
mod tests {
    use super::*;
    use crate::ProfileSlotPolicy;

    fn scratch(label: &str) -> (neomacs_test_env::TestScratchDir, PathBuf) {
        let directory = neomacs_test_env::TestScratchDir::new(label).expect("scratch dir");
        let root = directory.path().join("profile");
        (directory, root)
    }

    fn write_foreign_record(root: &Path, host: &str, age: Duration) {
        std::fs::create_dir_all(root).unwrap();
        let path = root.join(OWNER_FILE_NAME);
        std::fs::write(
            &path,
            format!(
                "pid=4242\nhost={host}\nsince=1700000000\nversion=0.0.22\n{OWNER_END_MARKER}\n"
            ),
        )
        .unwrap();
        let stamp = SystemTime::now() - age;
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(stamp)
            .unwrap();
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
    fn slot_one_keeps_the_legacy_store_identifier() {
        let profile = 0x1234_5678_9abc_def0;
        assert_eq!(
            store_uuid_parts(1, profile),
            (0x1234, 0x5678_9abc_def0),
            "slot 1 must map to exactly today's WKWebsiteDataStore"
        );
        assert_eq!(
            store_uuid_parts(1, 7),
            (0, 7),
            "the legacy derivation ignores the slot path"
        );
    }

    #[test]
    fn later_slots_use_a_fixed_derivation_independent_of_the_path() {
        let (high, low) = store_uuid_parts(2, 42);
        assert_ne!((high, low), store_uuid_parts(1, 42));
        assert_eq!(
            (high, low),
            store_uuid_parts(2, 42),
            "the derivation is fixed"
        );
        assert_eq!(low >> 48, 0, "low is a 48-bit payload");
    }

    #[test]
    fn first_free_skips_a_root_held_by_another_lease() {
        let (_scratch, root) = scratch("webview-slot-first-free");
        let first = ProfileSlot::acquire(&root, ProfileSlotPolicy::FirstFree).expect("slot 1");
        assert_eq!(first.directory(), root);
        let second = ProfileSlot::acquire(&root, ProfileSlotPolicy::FirstFree).expect("slot 2");
        assert_eq!(second.directory(), slot_directory(&root, 2));
        assert_ne!(first.directory(), second.directory());
    }

    #[test]
    fn a_clean_release_removes_the_owner_record() {
        let (_scratch, root) = scratch("webview-slot-clean-release");
        let slot = ProfileSlot::acquire(&root, ProfileSlotPolicy::Exclusive).expect("slot 1");
        assert!(root.join(OWNER_FILE_NAME).is_file());
        drop(slot);
        assert!(
            !root.join(OWNER_FILE_NAME).exists(),
            "the record is removed while the lock is still held"
        );
    }

    #[test]
    fn a_stale_foreign_record_on_a_local_filesystem_does_not_refuse_the_slot() {
        let (_scratch, root) = scratch("webview-slot-stale-local");
        write_foreign_record(&root, "another-host", Duration::from_secs(86_400));
        let slot = ProfileSlot::acquire_with_trust(&root, ProfileSlotPolicy::Exclusive, |_| {
            FilesystemTrust::Local
        })
        .expect("a local lock is the only authority");
        assert_eq!(slot.directory(), root);
        let owner = SlotOwner::read(&root.join(OWNER_FILE_NAME)).expect("rewritten record");
        assert_eq!(owner.host, own_host());
    }

    #[test]
    fn a_live_foreign_record_on_a_network_filesystem_refuses_an_explicit_root() {
        let (_scratch, root) = scratch("webview-slot-network-live");
        write_foreign_record(&root, "another-host", Duration::from_secs(1));
        let error = ProfileSlot::acquire_with_trust(&root, ProfileSlotPolicy::Exclusive, |_| {
            FilesystemTrust::Network
        })
        .expect_err("a live foreign record on a network filesystem refuses the slot");
        let message = error.to_string();
        assert!(message.contains("another host"), "{message}");
        assert!(
            message.contains("cross-host locks may not be enforced"),
            "{message}"
        );
    }

    #[test]
    fn a_stale_foreign_record_on_a_network_filesystem_is_taken_over() {
        let (_scratch, root) = scratch("webview-slot-network-stale");
        write_foreign_record(
            &root,
            "another-host",
            HEARTBEAT_STALE_AFTER + Duration::from_secs(60),
        );
        let slot = ProfileSlot::acquire_with_trust(&root, ProfileSlotPolicy::Exclusive, |_| {
            FilesystemTrust::Network
        })
        .expect("a stale record does not refuse the slot");
        assert_eq!(slot.directory(), root);
    }

    #[test]
    fn first_free_moves_past_a_network_foreign_record_to_the_next_slot() {
        let (_scratch, root) = scratch("webview-slot-network-first-free");
        write_foreign_record(&root, "another-host", Duration::from_secs(1));
        let slot = ProfileSlot::acquire_with_trust(&root, ProfileSlotPolicy::FirstFree, |_| {
            FilesystemTrust::Network
        })
        .expect("the default policy moves on to the next slot");
        assert_eq!(slot.directory(), slot_directory(&root, 2));
    }

    #[test]
    fn the_heartbeat_refreshes_the_record_liveness_stamp() {
        let (_scratch, root) = scratch("webview-slot-heartbeat");
        let slot = ProfileSlot::acquire(&root, ProfileSlotPolicy::Exclusive).expect("slot 1");
        let record = root.join(OWNER_FILE_NAME);
        let old = SystemTime::now() - HEARTBEAT_INTERVAL;
        File::options()
            .write(true)
            .open(&record)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let before = std::fs::metadata(&record).unwrap().modified().unwrap();
        slot.refresh_heartbeat();
        let after = std::fs::metadata(&record).unwrap().modified().unwrap();
        assert!(after > before, "the heartbeat advances the record mtime");
    }

    #[test]
    fn an_exclusive_slot_reports_the_live_local_owner() {
        let (_scratch, root) = scratch("webview-slot-exclusive-owner");
        let held = ProfileSlot::acquire(&root, ProfileSlotPolicy::Exclusive)
            .expect("first exclusive lease");
        let error = ProfileSlot::acquire(&root, ProfileSlotPolicy::Exclusive)
            .expect_err("a second exclusive lease on the same root must be refused");
        match error {
            ProfileSlotError::Held { owner, reason, .. } => {
                assert_eq!(reason, HeldReason::InUse);
                assert_eq!(
                    owner.expect("the holder's record names it").pid,
                    std::process::id()
                );
            }
            other => panic!("expected a held slot naming the owner, got {other:?}"),
        }
        drop(held);
    }
}
