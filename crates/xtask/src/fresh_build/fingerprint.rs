//! Binary pdump fingerprint calculation, in-place slot patching, and
//! executable role-image copying (`neomacs` -> `neomacs-temacs`, `bootstrap-neomacs`).

use std::fmt::Write as _;
use std::fs;
use std::io::{Seek, SeekFrom, Write as IoWrite};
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
}

pub(crate) fn patch_primary_executable_fingerprint(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    // GNU Emacs hashes and patches the just-linked temacs image, then copies
    // that same executable image for bootstrap-emacs/emacs. Cargo links the
    // user-facing neomacs binary, so treat it as the primary linked image and
    // create the build-role executable names by copying it after patching.
    print_synthetic_step("patch executable pdump fingerprint");
    if options.dry_run {
        println!("  would patch: {}", paths.final_bin.display());
        return Ok(());
    }

    if !paths.final_bin.exists() {
        return Err(format!("missing required path: {}", paths.final_bin.display()).into());
    }
    let image = load_executable_fingerprint_image(&paths.final_bin)?;
    let fingerprint = executable_fingerprint_from_image(&image);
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
    Ok(())
}

pub(crate) fn copy_executable_role_images(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    print_synthetic_step("copy executable role images");
    for destination in [&paths.temacs, &paths.bootstrap] {
        if options.dry_run {
            println!(
                "  would copy: {} -> {}",
                paths.final_bin.display(),
                destination.display()
            );
        } else {
            copy_executable_role_image(&paths.final_bin, destination)?;
        }
    }
    Ok(())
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
    for slot in &slots {
        normalized[*slot..*slot + FINGERPRINT_PLACEHOLDER.len()]
            .copy_from_slice(FINGERPRINT_PLACEHOLDER);
    }

    Ok(ExecutableFingerprintImage { normalized, slots })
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
