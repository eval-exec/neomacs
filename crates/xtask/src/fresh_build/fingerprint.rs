//! Binary pdump fingerprint calculation, in-place slot patching, and
//! executable role-image copying (`neomacs` -> `neomacs-temacs`, `bootstrap-neomacs`).

use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write as IoWrite};
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::Result;
use crate::fresh_build::options::{FreshBuildOptions, PipelinePaths};
use crate::process::print_synthetic_step;

pub(crate) const FINGERPRINT_MAGIC_START: &[u8; 16] = b"NEOMACS-FP-START";
pub(crate) const FINGERPRINT_MAGIC_END: &[u8; 16] = b"NEOMACS-FP-END!!";
pub(crate) const FINGERPRINT_PLACEHOLDER: &[u8; 32] = b"NEOMACS_PDUMP_FINGERPRINT_SLOT!!";
pub(crate) const FINGERPRINT_RECORD_LEN: usize =
    FINGERPRINT_MAGIC_START.len() + FINGERPRINT_PLACEHOLDER.len() + FINGERPRINT_MAGIC_END.len();

#[derive(Debug)]
pub(crate) struct ExecutableFingerprintImage {
    pub(crate) normalized: Vec<u8>,
    pub(crate) slots: Vec<usize>,
    existing_slots: Vec<[u8; 32]>,
}

/// Result of verifying/patching the primary executable's embedded pdump
/// fingerprint slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FingerprintPatchState {
    DryRun,
    /// Every slot in the binary already held the exact computed SHA-256
    /// fingerprint; the file was not reopened for writing and its mtime was
    /// preserved (GNU `src/Makefile.in:718` only runs `make-fingerprint` when
    /// `temacs` relinks).
    AlreadyCurrent {
        fingerprint: [u8; 32],
    },
    /// One or more slots were updated in place.
    Patched {
        fingerprint: [u8; 32],
    },
}

impl FingerprintPatchState {
    pub(crate) fn fingerprint(self) -> Option<[u8; 32]> {
        match self {
            Self::DryRun => None,
            Self::AlreadyCurrent { fingerprint } | Self::Patched { fingerprint } => {
                Some(fingerprint)
            }
        }
    }

    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn was_mutated(self) -> bool {
        matches!(self, Self::Patched { .. })
    }
}

/// Verified fingerprint state and slot offsets for the primary executable.
#[derive(Debug, Clone)]
pub(crate) struct PatchedExecutable {
    pub(crate) state: FingerprintPatchState,
    pub(crate) slots: Vec<usize>,
}

/// Whether a build-role executable (`neomacs-temacs` or `bootstrap-neomacs`)
/// was copied from `neomacs` or reused as already identical.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RoleImageSyncOutcome {
    DryRun,
    AlreadyCurrent,
    Copied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RoleImagesSync {
    pub(crate) temacs: RoleImageSyncOutcome,
    pub(crate) bootstrap: RoleImageSyncOutcome,
}

pub(crate) fn patch_primary_executable_fingerprint(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<PatchedExecutable> {
    // GNU Emacs hashes and patches the just-linked temacs image, then copies
    // that same executable image for bootstrap-emacs/emacs. Cargo links the
    // user-facing neomacs binary, so treat it as the primary linked image and
    // create the build-role executable names by copying it after patching.
    print_synthetic_step("patch executable pdump fingerprint");
    if options.dry_run {
        println!("  would patch: {}", paths.final_bin.display());
        return Ok(PatchedExecutable {
            state: FingerprintPatchState::DryRun,
            slots: Vec::new(),
        });
    }

    if !paths.final_bin.exists() {
        return Err(format!("missing required path: {}", paths.final_bin.display()).into());
    }
    let image = load_executable_fingerprint_image(&paths.final_bin)?;
    let fingerprint = executable_fingerprint_from_image(&image);
    let already_patched = image.existing_slots.iter().all(|slot| slot == &fingerprint);
    if already_patched {
        println!(
            "  INFO  pdump fingerprint {} already current",
            uppercase_hex(&fingerprint)
        );
        return Ok(PatchedExecutable {
            state: FingerprintPatchState::AlreadyCurrent { fingerprint },
            slots: image.slots,
        });
    }

    // Cargo publishes `target/<profile>/neomacs` as a hard link to its
    // deps/<name>-<hash> artifact and re-links that path on every build of the
    // bin unit. Patch the image in place through its inode, before any
    // consumer runs: a rename-replace would give this path a new inode, and
    // the next plain `cargo build` would restore the unpatched deps artifact
    // over it, leaving an executable that does not match its pdump.
    patch_executable_fingerprint_slots(&paths.final_bin, &image.slots, &fingerprint)?;
    println!(
        "  INFO  patched pdump fingerprint {}",
        uppercase_hex(&fingerprint)
    );
    Ok(PatchedExecutable {
        state: FingerprintPatchState::Patched { fingerprint },
        slots: image.slots,
    })
}

pub(crate) fn copy_executable_role_images(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    patched: &PatchedExecutable,
) -> Result<RoleImagesSync> {
    print_synthetic_step("copy executable role images");
    let temacs = sync_role_image(options, &paths.final_bin, &paths.temacs, patched)?;
    let bootstrap = sync_role_image(options, &paths.final_bin, &paths.bootstrap, patched)?;
    if temacs == RoleImageSyncOutcome::AlreadyCurrent
        && bootstrap == RoleImageSyncOutcome::AlreadyCurrent
    {
        println!("  INFO  executable role images are up to date");
    }
    Ok(RoleImagesSync { temacs, bootstrap })
}

fn sync_role_image(
    options: &FreshBuildOptions,
    source: &Path,
    destination: &Path,
    patched: &PatchedExecutable,
) -> Result<RoleImageSyncOutcome> {
    if options.dry_run {
        println!(
            "  would copy: {} -> {}",
            source.display(),
            destination.display()
        );
        return Ok(RoleImageSyncOutcome::DryRun);
    }
    if let Some(fingerprint) = patched.state.fingerprint()
        && role_image_matches_source(source, destination, &patched.slots, &fingerprint)
    {
        return Ok(RoleImageSyncOutcome::AlreadyCurrent);
    }
    copy_executable_role_image(source, destination)?;
    Ok(RoleImageSyncOutcome::Copied)
}

/// True when `destination` is already an independent (non-hardlinked) copy of
/// `source` with matching length, mtime >= `source`, and identical patched
/// fingerprint records at every slot offset.
pub(crate) fn role_image_matches_source(
    source: &Path,
    destination: &Path,
    slots: &[usize],
    fingerprint: &[u8; 32],
) -> bool {
    if source == destination || slots.is_empty() {
        return false;
    }
    let Ok(src_meta) = fs::metadata(source) else {
        return false;
    };
    let Ok(dst_meta) = fs::symlink_metadata(destination) else {
        return false;
    };
    if !dst_meta.is_file() || dst_meta.len() != src_meta.len() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if dst_meta.dev() == src_meta.dev() && dst_meta.ino() == src_meta.ino() {
            return false;
        }
    }
    let (Ok(src_mtime), Ok(dst_mtime)) = (src_meta.modified(), dst_meta.modified()) else {
        return false;
    };
    if dst_mtime < src_mtime {
        return false;
    }

    let Ok(mut file) = fs::File::open(destination) else {
        return false;
    };
    let mut record = [0u8; FINGERPRINT_RECORD_LEN];
    for &slot in slots {
        let Some(record_start) = slot.checked_sub(FINGERPRINT_MAGIC_START.len()) else {
            return false;
        };
        let Ok(offset) = u64::try_from(record_start) else {
            return false;
        };
        if file.seek(SeekFrom::Start(offset)).is_err() || file.read_exact(&mut record).is_err() {
            return false;
        }
        let magic_start = &record[..FINGERPRINT_MAGIC_START.len()];
        let slot_bytes = &record
            [FINGERPRINT_MAGIC_START.len()..FINGERPRINT_MAGIC_START.len() + fingerprint.len()];
        let magic_end = &record[FINGERPRINT_MAGIC_START.len() + fingerprint.len()..];
        if magic_start != FINGERPRINT_MAGIC_START
            || slot_bytes != fingerprint
            || magic_end != FINGERPRINT_MAGIC_END
        {
            return false;
        }
    }
    true
}

pub(crate) fn copy_executable_role_image(source: &Path, destination: &Path) -> Result<()> {
    if source == destination {
        return Ok(());
    }
    // The role image is a published artifact: stage the copy and replace the
    // destination through the shared seam (which preserves permissions).
    neomacs_atomic_publish::copy_atomically(source, destination)?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn executable_fingerprint(binary: &Path) -> Result<[u8; 32]> {
    let image = load_executable_fingerprint_image(binary)?;
    Ok(executable_fingerprint_from_image(&image))
}

pub(crate) fn load_executable_fingerprint_image(
    binary: &Path,
) -> Result<ExecutableFingerprintImage> {
    let mut normalized = fs::read(binary)?;
    let slots = executable_fingerprint_slots(&normalized);
    if slots.is_empty() {
        return Err(format!("missing pdump fingerprint record in {}", binary.display()).into());
    }
    let mut existing_slots = Vec::with_capacity(slots.len());
    for &slot in &slots {
        let mut current = [0u8; 32];
        current.copy_from_slice(&normalized[slot..slot + FINGERPRINT_PLACEHOLDER.len()]);
        existing_slots.push(current);
        normalized[slot..slot + FINGERPRINT_PLACEHOLDER.len()]
            .copy_from_slice(FINGERPRINT_PLACEHOLDER);
    }

    Ok(ExecutableFingerprintImage {
        normalized,
        slots,
        existing_slots,
    })
}

pub(crate) fn executable_fingerprint_from_image(image: &ExecutableFingerprintImage) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(&image.normalized);

    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

#[cfg(test)]
pub(crate) fn patch_executable_fingerprint(path: &Path, fingerprint: &[u8; 32]) -> Result<()> {
    let bytes = fs::read(path)?;
    let slots = executable_fingerprint_slots(&bytes);
    if slots.is_empty() {
        return Err(format!("missing pdump fingerprint record in {}", path.display()).into());
    }
    patch_executable_fingerprint_slots(path, &slots, fingerprint)?;
    Ok(())
}

pub(crate) fn patch_executable_fingerprint_slots(
    path: &Path,
    slots: &[usize],
    fingerprint: &[u8; 32],
) -> Result<()> {
    #[expect(
        clippy::disallowed_methods,
        reason = "Cargo owns this inode (target/<profile>/neomacs is a hard link to deps/<name>-<hash>); the fingerprint is patched in place before any consumer runs, and renaming the path would break cargo's link."
    )]
    let mut file = fs::OpenOptions::new().write(true).open(path)?;
    for slot in slots {
        file.seek(SeekFrom::Start((*slot).try_into()?))?;
        file.write_all(fingerprint)?;
    }
    Ok(())
}

pub(crate) fn executable_fingerprint_slots(bytes: &[u8]) -> Vec<usize> {
    let mut slots = Vec::new();
    let mut start = 0usize;
    while let Some(relative) = find_bytes(&bytes[start..], FINGERPRINT_MAGIC_START) {
        let record_start = start + relative;
        let slot_start = record_start + FINGERPRINT_MAGIC_START.len();
        let record_end = record_start + FINGERPRINT_RECORD_LEN;
        if record_end <= bytes.len()
            && &bytes[slot_start + FINGERPRINT_PLACEHOLDER.len()..record_end]
                == FINGERPRINT_MAGIC_END
        {
            slots.push(slot_start);
            start = record_end;
        } else {
            start = record_start + 1;
        }
    }
    slots
}

pub(crate) fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

pub(crate) fn uppercase_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut out, "{byte:02X}").expect("write to string");
    }
    out
}
