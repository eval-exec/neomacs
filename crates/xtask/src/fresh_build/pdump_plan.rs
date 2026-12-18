//! GNU-aligned incremental planning for `pbootstrap`, `loaddefs`, and final
//! `pdump` stages of `cargo xtask fresh-build`.
//!
//! Mirrors GNU Emacs 31.1's `src/Makefile.in` rules:
//! - `$(lispsource)/loaddefs.el: | bootstrap-emacs $(bootstrap_pdmp) ...`
//!   (order-only prerequisite, `src/Makefile.in:951`): once `loaddefs.el` and
//!   compiled bootstrap prerequisites exist and no bootstrap consumer has work,
//!   `--temacs=pbootstrap` does not run at all.
//! - `$(pdmp): emacs$(EXEEXT) loaddefs.el loaddefs.elc`
//!   (`src/Makefile.in:651`): `--temacs=pdump` runs only when the binary,
//!   preloaded Lisp/bytecode, `loaddefs`, or early international tables changed
//!   relative to `<bin_dir>/neomacs-<FINGERPRINT>.pdump`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::Result;
use crate::fresh_build::bootstrap_inputs::{InvalidationDomain, InvalidationSet};
use crate::fresh_build::compile::makefile_parse::{
    compile_first_needs_rebuild, parse_compile_first_sources, parse_preloaded_lisp_sources,
};
use crate::fresh_build::compile::preloaded_lisp_needs_compile;
use crate::fresh_build::fingerprint::{PatchedExecutable, uppercase_hex};
use crate::fresh_build::generators::custom_finder::loaddefs_files_with_missing_sources;
use crate::fresh_build::generators::generated_lisp;
use crate::fresh_build::generators::unidata::unidata_lisp_needs_work;
use crate::fresh_build::options::{FreshBuildOptions, PipelinePaths};
use crate::fresh_build::plan::BytecodePlan;
use crate::fresh_build::rebuild_check;

/// Result of planning the `loaddefs-generate--emacs-batch` step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LoaddefsScanPlan {
    /// Primary loaddefs outputs exist and every eligible source matches the
    /// last completed scan watermark; skip `loaddefs-generate--emacs-batch`.
    #[default]
    Skip,
    /// Run `loaddefs-generate--emacs-batch` in GNU's incremental update mode
    /// (keeping existing `loaddefs.el` and `theme-loaddefs.el`), because
    /// eligible `.el` membership is unchanged and every modified source is
    /// newer than `loaddefs.el`.
    IncrementalUpdate,
    /// Remove primary `loaddefs.el` and `theme-loaddefs.el` before running
    /// `loaddefs-generate--emacs-batch` so GNU's generator performs a full
    /// regeneration (`updating = nil`). Required when source membership
    /// changed, a source changed with an mtime no newer than `loaddefs.el`
    /// (e.g. `cp -p` / archive extraction or an edit during a prior scan), a
    /// recorded source is missing, `loaddefs-gen` changed, or `Bytecode` was
    /// invalidated.
    FullRegenerate,
}

impl LoaddefsScanPlan {
    pub(crate) fn needs_scan(self) -> bool {
        !matches!(self, Self::Skip)
    }

    pub(crate) fn needs_primary_removal(self) -> bool {
        matches!(self, Self::FullRegenerate)
    }
}

/// Pre-computed summary of which `bootstrap-neomacs` consumers actually have
/// work to do in this pipeline run.
#[derive(Debug, Clone, Default)]
pub(crate) struct BootstrapConsumerWork {
    pub(crate) compile_first: Vec<PathBuf>,
    pub(crate) unidata_needed: bool,
    pub(crate) gen_lisp_needed: bool,
    pub(crate) custom_finder_needed: bool,
    pub(crate) loaddefs_plan: LoaddefsScanPlan,
    pub(crate) preloaded_compile_needed: bool,
}

impl BootstrapConsumerWork {
    pub(crate) fn compute(
        options: &FreshBuildOptions,
        paths: &PipelinePaths,
        bytecode_plan: &BytecodePlan,
        loaddefs_dirs: &[PathBuf],
        loaddefs_gen: &Path,
    ) -> Result<Self> {
        let domains = bytecode_plan.invalidated_domains();
        let compile_first = if options.no_byte_compile {
            Vec::new()
        } else {
            let sources = parse_compile_first_sources(
                &paths.makefile_in,
                &paths.lisp_root,
                options.native_comp,
            )?;
            if options.dry_run || domains.contains(InvalidationDomain::Bytecode) {
                sources
            } else {
                sources
                    .into_iter()
                    .filter(|source| compile_first_needs_rebuild(source))
                    .collect()
            }
        };

        let unidata_needed = options.dry_run || unidata_lisp_needs_work(paths, bytecode_plan)?;
        let generated = rebuild_check::generated_report(paths)?;
        let gen_lisp_needed = options.dry_run
            || domains.contains(InvalidationDomain::Leim)
            || domains.contains(InvalidationDomain::SemanticGrammars)
            || !generated.leim.is_empty()
            || generated.leim_list
            || !generated.semantic.is_empty();
        let custom_finder_needed = options.dry_run
            || domains.contains(InvalidationDomain::CustomFinder)
            || !generated.custom_finder.is_empty();
        let generators_will_run = unidata_needed || gen_lisp_needed || custom_finder_needed;
        let loaddefs_plan = if options.dry_run {
            if bytecode_plan.uses_incremental_loaddefs() {
                LoaddefsScanPlan::IncrementalUpdate
            } else {
                LoaddefsScanPlan::FullRegenerate
            }
        } else {
            plan_loaddefs_scan(
                paths,
                loaddefs_dirs,
                loaddefs_gen,
                bytecode_plan,
                generators_will_run,
            )?
        };
        let preloaded_compile_needed = preloaded_lisp_needs_compile(options, paths, bytecode_plan)?;

        Ok(Self {
            compile_first,
            unidata_needed,
            gen_lisp_needed,
            custom_finder_needed,
            loaddefs_plan,
            preloaded_compile_needed,
        })
    }

    /// True when at least one stage before the final dump will invoke
    /// `bootstrap-neomacs` (and therefore requires `bootstrap-neomacs.pdump`).
    pub(crate) fn needs_bootstrap_emacs(&self) -> bool {
        !self.compile_first.is_empty()
            || self.unidata_needed
            || self.gen_lisp_needed
            || self.custom_finder_needed
            || self.loaddefs_plan.needs_scan()
            || self.preloaded_compile_needed
    }

    /// True when any generator or clean sweep may rewrite generated `.el`
    /// files, requiring the `UnchangedSourceMtimes` capture/restore guard.
    pub(crate) fn needs_unchanged_mtime_guard(&self, bytecode_plan: &BytecodePlan) -> bool {
        self.unidata_needed
            || self.gen_lisp_needed
            || self.custom_finder_needed
            || self.loaddefs_plan.needs_scan()
            || !bytecode_plan.invalidated_domains().is_empty()
    }
}

/// Decision for a dump stage (`--temacs=pbootstrap` or `--temacs=pdump`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DumpDecision {
    /// Existing fingerprinted + canonical `.pdump` files already match the
    /// binary fingerprint and are at least as new as every prerequisite.
    ReuseExisting { pdump_path: PathBuf },
    /// No bootstrap consumer in this run invokes `bootstrap-neomacs` (GNU
    /// `src/Makefile.in:951` order-only prerequisite semantics).
    SkipUnusedBootstrap,
    /// Must execute `neomacs-temacs --temacs=<mode>`.
    Rebuild(DumpRebuildReason),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DumpRebuildReason {
    DryRun,
    AotPreloadRequested,
    CustomRuntimeEnv,
    DomainInvalidated(InvalidationSet),
    ForcedPreloadedSources,
    MissingPdump(PathBuf),
    BinaryNewerThanPdump,
    InputNewerThanPdump(PathBuf),
}

impl fmt::Display for DumpRebuildReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DryRun => f.write_str("dry-run"),
            Self::AotPreloadRequested => f.write_str("--aot-preload requested"),
            Self::CustomRuntimeEnv => f.write_str("custom runtime environment"),
            Self::DomainInvalidated(domains) => write!(f, "domain invalidation [{domains}]"),
            Self::ForcedPreloadedSources => f.write_str("forced preloaded Lisp recompile"),
            Self::MissingPdump(path) => write!(f, "missing {}", path.display()),
            Self::BinaryNewerThanPdump => f.write_str("binary newer than pdump"),
            Self::InputNewerThanPdump(path) => write!(f, "{} newer than pdump", path.display()),
        }
    }
}

/// Canonical and fingerprinted `.pdump` paths written by `lisp/loadup.el:594-638`.
pub(crate) fn pdump_paths(
    bin_dir: &Path,
    stem: &str,
    fingerprint: &[u8; 32],
) -> (PathBuf, PathBuf) {
    let canonical = bin_dir.join(format!("{stem}.pdump"));
    let fingerprinted = bin_dir.join(format!("{stem}-{}.pdump", uppercase_hex(fingerprint)));
    (fingerprinted, canonical)
}

const LOADDEFS_WATERMARK_VERSION: u32 = 2;

/// Per-file stamp recorded for each eligible `.el` source.
///
/// Captures `(len, mtime)` on all platforms, plus:
/// - on Unix: `(ctime, ino)`, because POSIX kernels unconditionally advance
///   `ctime` on any write, rename, or timestamp change (including `cp -p` /
///   `tar xf` preserving an older mtime and identical byte length) with zero
///   file reads;
/// - on non-Unix (e.g. Windows): `content_sha256` (computed in parallel via
///   `rayon`), so same-length overwrites preserving an older mtime are also
///   detected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SourceFileStamp {
    pub(crate) len: u64,
    pub(crate) mtime_secs: u64,
    pub(crate) mtime_nanos: u32,
    #[cfg(unix)]
    pub(crate) ctime_secs: i64,
    #[cfg(unix)]
    pub(crate) ctime_nanos: i64,
    #[cfg(unix)]
    pub(crate) ino: u64,
    #[cfg(not(unix))]
    pub(crate) content_sha256: [u8; 32],
}

#[cfg(any(not(unix), test))]
pub(crate) fn sha256_file(path: &Path) -> std::io::Result<[u8; 32]> {
    use sha2::{Digest, Sha256};
    use std::io::Read;

    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(hasher.finalize().into())
}

impl SourceFileStamp {
    fn from_path_and_metadata(path: &Path, meta: &fs::Metadata) -> Option<Self> {
        let modified = meta.modified().ok()?;
        let elapsed = modified
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let _ = path;
            Some(Self {
                len: meta.len(),
                mtime_secs: elapsed.as_secs(),
                mtime_nanos: elapsed.subsec_nanos(),
                ctime_secs: meta.ctime(),
                ctime_nanos: meta.ctime_nsec(),
                ino: meta.ino(),
            })
        }
        #[cfg(not(unix))]
        {
            let content_sha256 = sha256_file(path).ok()?;
            Some(Self {
                len: meta.len(),
                mtime_secs: elapsed.as_secs(),
                mtime_nanos: elapsed.subsec_nanos(),
                content_sha256,
            })
        }
    }

    fn mtime(self) -> Option<SystemTime> {
        UNIX_EPOCH.checked_add(Duration::new(self.mtime_secs, self.mtime_nanos))
    }
}

/// Snapshot of the loaddefs scan boundary captured immediately BEFORE
/// `loaddefs-generate--emacs-batch` runs and persisted only after it succeeds.
///
/// Pairing `scan_started_at` with per-file `SourceFileStamp` entries for every
/// eligible non-generated `.el` file under `loaddefs_dirs` guarantees:
/// - edits made *after* a scan starts (even during the scan or while
///   `compile-main` is still running) are detected on the next build,
/// - added, deleted, or renamed `.el` sources (including `cp -p` copies with
///   preserved older mtimes) change membership and trigger full regeneration,
/// - in-place overwrites with preserved older mtimes change `SourceFileStamp`
///   and trigger full regeneration so `loaddefs-gen.el`'s incremental mtime
///   gate cannot skip them, and
/// - unchanged sources whose autoloads did not change settle on the next build.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LoaddefsScanWatermark {
    pub(crate) version: u32,
    pub(crate) scan_started_secs: u64,
    pub(crate) scan_started_nanos: u32,
    pub(crate) sources: BTreeMap<String, SourceFileStamp>,
}

impl LoaddefsScanWatermark {
    pub(crate) fn new(
        scan_started_at: SystemTime,
        sources: BTreeMap<String, SourceFileStamp>,
    ) -> Self {
        let elapsed = scan_started_at
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO);
        Self {
            version: LOADDEFS_WATERMARK_VERSION,
            scan_started_secs: elapsed.as_secs(),
            scan_started_nanos: elapsed.subsec_nanos(),
            sources,
        }
    }

    pub(crate) fn scan_started_at(&self) -> Option<SystemTime> {
        if self.scan_started_nanos >= 1_000_000_000 {
            return None;
        }
        UNIX_EPOCH.checked_add(Duration::new(
            self.scan_started_secs,
            self.scan_started_nanos,
        ))
    }
}

/// Path to the persisted loaddefs scan watermark beside `final_bin`.
pub(crate) fn loaddefs_scan_watermark_path(final_bin: &Path) -> PathBuf {
    let mut name = final_bin.as_os_str().to_os_string();
    name.push(".loaddefs-scan-stamp");
    PathBuf::from(name)
}

fn source_key(rel: &Path) -> String {
    match rel.to_str() {
        Some(utf8) => format!("u:{utf8}"),
        None => {
            let mut hex = String::with_capacity(2 + rel.as_os_str().as_encoded_bytes().len() * 2);
            hex.push_str("b:");
            for byte in rel.as_os_str().as_encoded_bytes() {
                use fmt::Write as _;
                let _ = write!(&mut hex, "{byte:02X}");
            }
            hex
        }
    }
}

/// Enumerate all eligible non-generated `.el` files under `loaddefs_dirs` and
/// collect their `SourceFileStamp`s keyed by canonical `lisp_root`-relative
/// path.
///
/// Returns `Ok(None)` if any directory or file metadata cannot be read.
pub(crate) fn collect_loaddefs_scan_inputs(
    lisp_root: &Path,
    loaddefs_dirs: &[PathBuf],
) -> Result<Option<BTreeMap<String, SourceFileStamp>>> {
    let mut entries_to_stamp = Vec::new();
    for dir in loaddefs_dirs {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(_) => return Ok(None),
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("el") {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if is_generated_loaddefs_skip_name(name) {
                continue;
            }
            let Ok(meta) = fs::metadata(&path) else {
                return Ok(None);
            };
            let key = source_key(path.strip_prefix(lisp_root).unwrap_or(&path));
            entries_to_stamp.push((key, path, meta));
        }
    }

    #[cfg(unix)]
    let stamped: Option<BTreeMap<String, SourceFileStamp>> = entries_to_stamp
        .into_iter()
        .map(|(key, path, meta)| {
            SourceFileStamp::from_path_and_metadata(&path, &meta).map(|stamp| (key, stamp))
        })
        .collect();

    #[cfg(not(unix))]
    let stamped: Option<BTreeMap<String, SourceFileStamp>> = {
        use rayon::prelude::*;
        entries_to_stamp
            .into_par_iter()
            .map(|(key, path, meta)| {
                SourceFileStamp::from_path_and_metadata(&path, &meta).map(|stamp| (key, stamp))
            })
            .collect()
    };

    Ok(stamped)
}

/// Capture the pre-scan timestamp first, then snapshot all eligible `.el`
/// source stamps before `loaddefs-generate--emacs-batch` starts.
pub(crate) fn capture_loaddefs_scan_watermark(
    lisp_root: &Path,
    loaddefs_dirs: &[PathBuf],
) -> Result<Option<LoaddefsScanWatermark>> {
    let scan_started_at = SystemTime::now();
    let Some(sources) = collect_loaddefs_scan_inputs(lisp_root, loaddefs_dirs)? else {
        return Ok(None);
    };
    Ok(Some(LoaddefsScanWatermark::new(scan_started_at, sources)))
}

/// Persist the scan watermark after `loaddefs-generate--emacs-batch` succeeds.
pub(crate) fn write_loaddefs_scan_watermark(
    final_bin: &Path,
    watermark: &LoaddefsScanWatermark,
) -> Result<()> {
    let body = serde_json::to_vec(watermark)?;
    let path = loaddefs_scan_watermark_path(final_bin);
    neomacs_atomic_publish::write_atomically(&path, &body)?;
    Ok(())
}

/// Read the previously persisted loaddefs scan watermark, if present, current
/// schema version, and well-formed.
pub(crate) fn read_loaddefs_scan_watermark(final_bin: &Path) -> Option<LoaddefsScanWatermark> {
    let bytes = fs::read(loaddefs_scan_watermark_path(final_bin)).ok()?;
    let watermark: LoaddefsScanWatermark = serde_json::from_slice(&bytes).ok()?;
    if watermark.version != LOADDEFS_WATERMARK_VERSION {
        return None;
    }
    watermark.scan_started_at()?;
    Some(watermark)
}

/// Plan whether `loaddefs-generate--emacs-batch` can be skipped, run in GNU's
/// incremental update mode, or must perform a full regeneration.
pub(crate) fn plan_loaddefs_scan(
    paths: &PipelinePaths,
    loaddefs_dirs: &[PathBuf],
    loaddefs_gen: &Path,
    bytecode_plan: &BytecodePlan,
    generators_will_run: bool,
) -> Result<LoaddefsScanPlan> {
    if !bytecode_plan.uses_incremental_loaddefs() {
        return Ok(LoaddefsScanPlan::FullRegenerate);
    }
    let loaddefs_el = paths.lisp_root.join("loaddefs.el");
    let theme_loaddefs_el = paths.lisp_root.join("theme-loaddefs.el");
    let Ok(loaddefs_mtime) = fs::metadata(&loaddefs_el).and_then(|m| m.modified()) else {
        return Ok(LoaddefsScanPlan::FullRegenerate);
    };
    if !theme_loaddefs_el.is_file() {
        return Ok(LoaddefsScanPlan::FullRegenerate);
    }
    if !loaddefs_files_with_missing_sources(paths)?.is_empty() {
        return Ok(LoaddefsScanPlan::FullRegenerate);
    }

    let Some(watermark) = read_loaddefs_scan_watermark(&paths.final_bin) else {
        return Ok(LoaddefsScanPlan::IncrementalUpdate);
    };
    let Some(scan_started_at) = watermark.scan_started_at() else {
        return Ok(LoaddefsScanPlan::IncrementalUpdate);
    };

    if path_newer_than(loaddefs_gen, scan_started_at) {
        return Ok(LoaddefsScanPlan::FullRegenerate);
    }

    let Some(current_sources) = collect_loaddefs_scan_inputs(&paths.lisp_root, loaddefs_dirs)?
    else {
        return Ok(LoaddefsScanPlan::FullRegenerate);
    };
    if current_sources.len() != watermark.sources.len() {
        return Ok(LoaddefsScanPlan::FullRegenerate);
    }

    let mut needs_incremental = generators_will_run;
    for (key, current_stamp) in &current_sources {
        let Some(prev_stamp) = watermark.sources.get(key) else {
            return Ok(LoaddefsScanPlan::FullRegenerate);
        };
        let Some(current_mtime) = current_stamp.mtime() else {
            return Ok(LoaddefsScanPlan::FullRegenerate);
        };
        if prev_stamp != current_stamp || current_mtime > scan_started_at {
            // GNU's incremental update (`loaddefs-gen.el:594`) only parses
            // files strictly newer than `loaddefs.el`. Any modified source
            // whose mtime is not strictly newer than `loaddefs.el` (e.g. a
            // `cp -p` overwrite with a preserved older mtime or an edit made
            // during the previous scan) requires full regeneration.
            if current_mtime <= loaddefs_mtime {
                return Ok(LoaddefsScanPlan::FullRegenerate);
            }
            needs_incremental = true;
        }
    }

    if needs_incremental {
        Ok(LoaddefsScanPlan::IncrementalUpdate)
    } else {
        Ok(LoaddefsScanPlan::Skip)
    }
}

fn is_generated_loaddefs_skip_name(name: &str) -> bool {
    name.ends_with("-loaddefs.el")
        || matches!(
            name,
            "loaddefs.el" | "ldefs-boot.el" | "subdirs.el" | "cus-load.el" | "finder-inf.el"
        )
}

/// Decide whether `--temacs=pbootstrap` must run.
pub(crate) fn plan_bootstrap_pdump(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    patched: &PatchedExecutable,
    bytecode_plan: &BytecodePlan,
    work: &BootstrapConsumerWork,
    runtime_envs: &[(OsString, OsString)],
) -> Result<DumpDecision> {
    if options.dry_run {
        return Ok(DumpDecision::Rebuild(DumpRebuildReason::DryRun));
    }
    if !work.needs_bootstrap_emacs() {
        return Ok(DumpDecision::SkipUnusedBootstrap);
    }
    if !runtime_envs.is_empty() {
        return Ok(DumpDecision::Rebuild(DumpRebuildReason::CustomRuntimeEnv));
    }
    let domains = bytecode_plan.invalidated_domains();
    if domains.contains(InvalidationDomain::Bytecode)
        || domains.contains(InvalidationDomain::Charsets)
    {
        return Ok(DumpDecision::Rebuild(DumpRebuildReason::DomainInvalidated(
            domains,
        )));
    }
    let Some(fingerprint) = patched.state.fingerprint() else {
        return Ok(DumpDecision::Rebuild(DumpRebuildReason::DryRun));
    };
    let (fingerprinted, canonical) =
        pdump_paths(&options.bin_dir, "bootstrap-neomacs", &fingerprint);
    let Some(pdump_mtime) = existing_matching_pdump_mtime(&fingerprinted, &canonical) else {
        return Ok(DumpDecision::Rebuild(DumpRebuildReason::MissingPdump(
            fingerprinted,
        )));
    };
    if path_newer_than(&paths.bootstrap, pdump_mtime) || path_newer_than(&paths.temacs, pdump_mtime)
    {
        return Ok(DumpDecision::Rebuild(
            DumpRebuildReason::BinaryNewerThanPdump,
        ));
    }

    for input in bootstrap_dump_inputs(paths) {
        if input.exists() && path_newer_than(&input, pdump_mtime) {
            return Ok(DumpDecision::Rebuild(
                DumpRebuildReason::InputNewerThanPdump(input),
            ));
        }
    }

    Ok(DumpDecision::ReuseExisting {
        pdump_path: fingerprinted,
    })
}

/// Decide whether the final `--temacs=pdump` must run.
pub(crate) fn plan_final_pdump(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    patched: &PatchedExecutable,
    bytecode_plan: &BytecodePlan,
    runtime_envs: &[(OsString, OsString)],
) -> Result<DumpDecision> {
    if options.dry_run {
        return Ok(DumpDecision::Rebuild(DumpRebuildReason::DryRun));
    }
    if options.aot_preload.enabled() {
        return Ok(DumpDecision::Rebuild(
            DumpRebuildReason::AotPreloadRequested,
        ));
    }
    if !runtime_envs.is_empty() {
        return Ok(DumpDecision::Rebuild(DumpRebuildReason::CustomRuntimeEnv));
    }
    let domains = bytecode_plan.invalidated_domains();
    if domains.contains(InvalidationDomain::Bytecode)
        || domains.contains(InvalidationDomain::Unidata)
        || domains.contains(InvalidationDomain::Charsets)
    {
        return Ok(DumpDecision::Rebuild(DumpRebuildReason::DomainInvalidated(
            domains,
        )));
    }
    if bytecode_plan.has_forced_preloaded() {
        return Ok(DumpDecision::Rebuild(
            DumpRebuildReason::ForcedPreloadedSources,
        ));
    }
    let Some(fingerprint) = patched.state.fingerprint() else {
        return Ok(DumpDecision::Rebuild(DumpRebuildReason::DryRun));
    };
    let (fingerprinted, canonical) = pdump_paths(&options.bin_dir, "neomacs", &fingerprint);
    let Some(pdump_mtime) = existing_matching_pdump_mtime(&fingerprinted, &canonical) else {
        return Ok(DumpDecision::Rebuild(DumpRebuildReason::MissingPdump(
            fingerprinted,
        )));
    };
    if path_newer_than(&paths.final_bin, pdump_mtime) || path_newer_than(&paths.temacs, pdump_mtime)
    {
        return Ok(DumpDecision::Rebuild(
            DumpRebuildReason::BinaryNewerThanPdump,
        ));
    }

    for input in final_dump_inputs(paths)? {
        if input.exists() && path_newer_than(&input, pdump_mtime) {
            return Ok(DumpDecision::Rebuild(
                DumpRebuildReason::InputNewerThanPdump(input),
            ));
        }
    }

    Ok(DumpDecision::ReuseExisting {
        pdump_path: fingerprinted,
    })
}

fn bootstrap_dump_inputs(paths: &PipelinePaths) -> Vec<PathBuf> {
    let mut inputs = vec![
        paths.lisp_root.join("loadup.el"),
        paths.lisp_root.join("subdirs.el"),
        paths.lisp_root.join("ldefs-boot.el"),
    ];
    for recipe in generated_lisp::AWK_GENERATED_CHARSET_LISP {
        inputs.push(paths.lisp_root.join(recipe.output));
    }
    for recipe in generated_lisp::AWK_GENERATED_UNICODE_LISP {
        inputs.push(paths.lisp_root.join(recipe.output));
    }
    inputs
}

fn final_dump_inputs(paths: &PipelinePaths) -> Result<Vec<PathBuf>> {
    let loadup = paths.lisp_root.join("loadup.el");
    let mut inputs = vec![
        loadup.clone(),
        paths.lisp_root.join("subdirs.el"),
        paths.lisp_root.join("loaddefs.el"),
        paths.lisp_root.join("loaddefs.elc"),
        paths.lisp_root.join("theme-loaddefs.el"),
        paths.lisp_root.join("international/charprop.el"),
    ];
    for recipe in generated_lisp::AWK_GENERATED_CHARSET_LISP {
        inputs.push(paths.lisp_root.join(recipe.output));
    }
    for recipe in generated_lisp::AWK_GENERATED_UNICODE_LISP {
        inputs.push(paths.lisp_root.join(recipe.output));
    }
    for source in parse_preloaded_lisp_sources(&loadup, &paths.lisp_root)? {
        let elc = source.with_extension("elc");
        inputs.push(source);
        inputs.push(elc);
    }
    Ok(inputs)
}

/// Verify both `<stem>-<FP>.pdump` and `<stem>.pdump` exist and correspond to
/// the same dump image, returning the minimum of their mtimes.
fn existing_matching_pdump_mtime(fingerprinted: &Path, canonical: &Path) -> Option<SystemTime> {
    let fp_meta = fs::metadata(fingerprinted).ok()?;
    let can_meta = fs::metadata(canonical).ok()?;
    if !fp_meta.is_file() || !can_meta.is_file() || fp_meta.len() != can_meta.len() {
        return None;
    }
    let fp_mtime = fp_meta.modified().ok()?;
    let can_mtime = can_meta.modified().ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // `lisp/loadup.el:638` hard-links `<stem>-<FP>.pdump` to `<stem>.pdump`.
        // Requiring matching inode (or identical len + mtime if copied) ensures
        // `<stem>.pdump` was not overwritten by a different binary's dump.
        if (fp_meta.dev() != can_meta.dev() || fp_meta.ino() != can_meta.ino())
            && fp_mtime != can_mtime
        {
            return None;
        }
    }
    Some(fp_mtime.min(can_mtime))
}

fn path_newer_than(path: &Path, reference: SystemTime) -> bool {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .is_ok_and(|mtime| mtime > reference)
}
