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

/// Why a full primary `loaddefs.el` + `theme-loaddefs.el` regeneration is
/// required instead of GNU's incremental update mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FullRegenerateReason {
    /// `Bytecode` domain was invalidated or primary loaddefs outputs are missing.
    PrimaryRequired,
    /// One or more existing loaddefs files record a source file that no longer exists.
    MissingRecordedSources,
    /// No valid persisted scan watermark exists from a previous completed scan.
    MissingWatermark,
    /// `loaddefs-gen.el` or `loaddefs-gen.elc` changed since the last scan.
    GeneratorChanged,
    /// Eligible `.el` source membership (under `lisp/` or `etc/themes/`) or a
    /// recorded secondary `*-loaddefs.el` output changed.
    MembershipOrOutputChanged,
    /// An eligible `.el` source changed with an mtime no newer than its target
    /// loaddefs output (e.g. `cp -p` preserved mtime or a mid-scan edit), so
    /// GNU's incremental mtime check (`loaddefs-gen.el:594`) would skip it.
    PreservedOrStaleMtimeEdit,
}

/// How `loaddefs-generate--emacs-batch` should run when a scan is needed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoaddefsScanMode {
    /// Keep existing primary outputs; every changed source is newer than its
    /// loaddefs output so GNU's incremental update mode will parse it.
    IncrementalUpdate,
    /// Remove primary `loaddefs.el` and `theme-loaddefs.el` before scanning so
    /// GNU's generator runs with `updating = nil`.
    FullRegenerate(FullRegenerateReason),
}

/// Result of planning the `loaddefs-generate--emacs-batch` step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LoaddefsScanPlan {
    /// Primary and secondary loaddefs outputs exist and every eligible source
    /// matches the last completed scan watermark; skip the subprocess.
    #[default]
    Skip,
    /// Run `loaddefs-generate--emacs-batch` in the selected mode.
    Run(LoaddefsScanMode),
}

impl LoaddefsScanPlan {
    pub(crate) fn needs_scan(self) -> bool {
        matches!(self, Self::Run(_))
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
    /// Snapshot of `preloaded_lisp_needs_compile` taken before generators run.
    /// Kept private so post-generator phases must call
    /// [`Self::preloaded_compile_needed_after_generators`] instead of reading a
    /// stale pre-loaddefs boolean.
    preloaded_compile_initial: bool,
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
                LoaddefsScanPlan::Run(LoaddefsScanMode::IncrementalUpdate)
            } else {
                LoaddefsScanPlan::Run(LoaddefsScanMode::FullRegenerate(
                    FullRegenerateReason::PrimaryRequired,
                ))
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
        let preloaded_compile_initial =
            preloaded_lisp_needs_compile(options, paths, bytecode_plan)?;

        Ok(Self {
            compile_first,
            unidata_needed,
            gen_lisp_needed,
            custom_finder_needed,
            loaddefs_plan,
            preloaded_compile_initial,
        })
    }

    /// True when at least one stage before the final dump will invoke
    /// `bootstrap-neomacs` (and therefore requires `bootstrap-neomacs.pdump`).
    pub(crate) fn needs_bootstrap_emacs(&self) -> bool {
        !self.compile_first.is_empty()
            || self.any_generator_needed()
            || self.preloaded_compile_initial
    }

    /// True when any generator stage (`unidata`, `gen_lisp`, `custom_finder`,
    /// or `loaddefs`) runs in this pipeline invocation. All four stages invoke
    /// `bootstrap-neomacs` and may rewrite generated `.el` files.
    fn any_generator_needed(&self) -> bool {
        self.unidata_needed
            || self.gen_lisp_needed
            || self.custom_finder_needed
            || self.loaddefs_plan.needs_scan()
    }

    /// Whether `run_preloaded_lisp_byte_compile` must run before dumping the
    /// final `neomacs.pdump`.
    ///
    /// Re-checks preloaded `.el` freshness whenever a generator stage ran so
    /// newly regenerated `lisp/loaddefs.el` (or Unicode tables) are compiled
    /// into `.elc` before `loadup.el` loads them into the final dump.
    pub(crate) fn preloaded_compile_needed_after_generators(
        &self,
        options: &FreshBuildOptions,
        paths: &PipelinePaths,
        bytecode_plan: &BytecodePlan,
    ) -> Result<bool> {
        if options.no_byte_compile {
            return Ok(false);
        }
        if self.preloaded_compile_initial {
            return Ok(true);
        }
        if self.any_generator_needed() {
            return preloaded_lisp_needs_compile(options, paths, bytecode_plan);
        }
        Ok(false)
    }

    /// True when any generator or clean sweep may rewrite generated `.el`
    /// files, requiring the `UnchangedSourceMtimes` capture/restore guard.
    pub(crate) fn needs_unchanged_mtime_guard(&self, bytecode_plan: &BytecodePlan) -> bool {
        self.any_generator_needed() || !bytecode_plan.invalidated_domains().is_empty()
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

const LOADDEFS_WATERMARK_VERSION: u32 = 3;

/// Validated `(secs, nanos)` Unix timestamp with consistent `nanos < 1e9`
/// checks across serialization boundaries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct UnixTimestamp {
    secs: u64,
    nanos: u32,
}

impl UnixTimestamp {
    fn from_system_time(time: SystemTime) -> Self {
        let elapsed = time.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
        Self {
            secs: elapsed.as_secs(),
            nanos: elapsed.subsec_nanos(),
        }
    }

    fn to_system_time(self) -> Option<SystemTime> {
        if self.nanos >= 1_000_000_000 {
            return None;
        }
        UNIX_EPOCH.checked_add(Duration::new(self.secs, self.nanos))
    }
}

/// Per-file stamp recorded for each eligible `.el` source.
///
/// Captures `(len, mtime)` on all platforms, plus:
/// - on Unix: `(ctime, ino)`, because POSIX kernels unconditionally advance
///   `ctime` on any write, rename, or timestamp change (including `cp -p` /
///   `tar xf` preserving an older mtime and identical byte length) with zero
///   file reads;
/// - on non-Unix (e.g. Windows): `content_sha256` (computed in parallel via
///   `rayon` using `generators::file_content_digest`), so same-length
///   overwrites preserving an older mtime are also detected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SourceFileStamp {
    len: u64,
    mtime: UnixTimestamp,
    #[cfg(unix)]
    ctime_secs: i64,
    #[cfg(unix)]
    ctime_nanos: i64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(not(unix))]
    content_sha256: [u8; 32],
}

impl SourceFileStamp {
    fn from_path_and_metadata(path: &Path, meta: &fs::Metadata) -> Option<Self> {
        let modified = meta.modified().ok()?;
        let mtime = UnixTimestamp::from_system_time(modified);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let _ = path;
            Some(Self {
                len: meta.len(),
                mtime,
                ctime_secs: meta.ctime(),
                ctime_nanos: meta.ctime_nsec(),
                ino: meta.ino(),
            })
        }
        #[cfg(not(unix))]
        {
            let content_sha256 = crate::fresh_build::generators::file_content_digest(path).ok()?;
            Some(Self {
                len: meta.len(),
                mtime,
                content_sha256,
            })
        }
    }

    fn mtime(self) -> Option<SystemTime> {
        self.mtime.to_system_time()
    }
}

/// Snapshot of the loaddefs scan boundary captured immediately BEFORE
/// `loaddefs-generate--emacs-batch` runs and persisted only after it succeeds,
/// validates `loaddefs.el`, and finishes `UnchangedSourceMtimes` restoration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LoaddefsScanWatermark {
    version: u32,
    scan_started: UnixTimestamp,
    sources: BTreeMap<String, SourceFileStamp>,
    theme_sources: BTreeMap<String, SourceFileStamp>,
    outputs: Vec<String>,
}

impl LoaddefsScanWatermark {
    pub(crate) fn new(
        scan_started_at: SystemTime,
        sources: BTreeMap<String, SourceFileStamp>,
        theme_sources: BTreeMap<String, SourceFileStamp>,
        outputs: Vec<String>,
    ) -> Self {
        Self {
            version: LOADDEFS_WATERMARK_VERSION,
            scan_started: UnixTimestamp::from_system_time(scan_started_at),
            sources,
            theme_sources,
            outputs,
        }
    }

    pub(crate) fn scan_started_at(&self) -> Option<SystemTime> {
        self.scan_started.to_system_time()
    }

    /// Update entries whose mtimes were intentionally rolled back by
    /// `UnchangedSourceMtimes::restore_unchanged` (which only touches files
    /// whose bytes are identical to pre-generation), so the post-restore
    /// `mtime`/`ctime` does not trigger a spurious `FullRegenerate` on the
    /// next incremental build.
    pub(crate) fn refresh_restored_sources(&mut self, lisp_root: &Path, restored: &[PathBuf]) {
        for path in restored {
            let rel = path.strip_prefix(lisp_root).unwrap_or(path);
            let key = source_key(rel);
            if !self.sources.contains_key(&key) {
                continue;
            }
            if let Ok(meta) = fs::metadata(path)
                && meta.is_file()
                && let Some(stamp) = SourceFileStamp::from_path_and_metadata(path, &meta)
            {
                self.sources.insert(key, stamp);
            }
        }
    }

    /// Record the secondary `*-loaddefs.el` outputs present on disk after
    /// `loaddefs-generate--emacs-batch` finishes so deleting any of them
    /// forces regeneration on the next build.
    pub(crate) fn set_outputs(&mut self, outputs: Vec<String>) {
        self.outputs = outputs;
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

/// Directory GNU's `loaddefs-generate--emacs-batch` scans to produce
/// `theme-loaddefs.el` (`lisp/emacs-lisp/loaddefs-gen.el:765`).
pub(crate) fn loaddefs_themes_dir(lisp_root: &Path) -> Option<PathBuf> {
    let themes = lisp_root.parent()?.join("etc/themes");
    themes.is_dir().then_some(themes)
}

/// Enumerate eligible `.el` files under `dirs` and collect their
/// `SourceFileStamp`s keyed by `base_root`-relative path.
///
/// Mirrors GNU's `loaddefs-generate` file filter (`loaddefs-gen.el:565`):
/// ignores names starting with `.` or `=` (including Emacs `.#foo.el` dangling
/// lockfile symlinks) and skips non-regular files.
pub(crate) fn collect_el_stamps_in_dirs(
    base_root: &Path,
    dirs: &[PathBuf],
    skip_generated_names: bool,
) -> Result<Option<BTreeMap<String, SourceFileStamp>>> {
    let mut entries_to_stamp = Vec::new();
    for dir in dirs {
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
            // Match `loaddefs-gen.el:565`: `\A[^=.].*\.el\z` skips lockfiles
            // like `.#foo.el` and dotfiles.
            if name.starts_with('.') || name.starts_with('=') {
                continue;
            }
            if skip_generated_names && is_generated_loaddefs_skip_name(name) {
                continue;
            }
            let Ok(meta) = fs::metadata(&path) else {
                // Skip dangling symlinks rather than failing the whole scan.
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let key = source_key(path.strip_prefix(base_root).unwrap_or(&path));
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

/// Enumerate eligible non-generated `.el` files under `loaddefs_dirs`.
pub(crate) fn collect_loaddefs_scan_inputs(
    lisp_root: &Path,
    loaddefs_dirs: &[PathBuf],
) -> Result<Option<BTreeMap<String, SourceFileStamp>>> {
    collect_el_stamps_in_dirs(lisp_root, loaddefs_dirs, true)
}

/// Enumerate eligible `.el` theme files under `../etc/themes/` when present.
pub(crate) fn collect_theme_loaddefs_scan_inputs(
    lisp_root: &Path,
) -> Result<Option<BTreeMap<String, SourceFileStamp>>> {
    let Some(themes_dir) = loaddefs_themes_dir(lisp_root) else {
        return Ok(Some(BTreeMap::new()));
    };
    collect_el_stamps_in_dirs(&themes_dir, &[themes_dir.clone()], false)
}

/// Collect sorted `lisp_root`-relative paths of secondary `*-loaddefs.el`
/// outputs (excluding `theme-loaddefs.el`, checked separately as primary).
pub(crate) fn collect_secondary_loaddefs_outputs(
    lisp_root: &Path,
    loaddefs_dirs: &[PathBuf],
) -> Result<Vec<String>> {
    let mut outputs = Vec::new();
    for dir in loaddefs_dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name == "theme-loaddefs.el" || !name.ends_with("-loaddefs.el") {
                continue;
            }
            if !path.is_file() {
                continue;
            }
            if let Ok(rel) = path.strip_prefix(lisp_root)
                && let Some(rel_str) = rel.to_str()
            {
                outputs.push(rel_str.to_string());
            }
        }
    }
    outputs.sort();
    outputs.dedup();
    Ok(outputs)
}

/// Capture the pre-scan timestamp first, then snapshot all eligible `.el`
/// source stamps (both `lisp/` and `etc/themes/`) before
/// `loaddefs-generate--emacs-batch` starts.
pub(crate) fn capture_loaddefs_scan_watermark(
    lisp_root: &Path,
    loaddefs_dirs: &[PathBuf],
) -> Result<Option<LoaddefsScanWatermark>> {
    let scan_started_at = SystemTime::now();
    let Some(sources) = collect_loaddefs_scan_inputs(lisp_root, loaddefs_dirs)? else {
        return Ok(None);
    };
    let Some(theme_sources) = collect_theme_loaddefs_scan_inputs(lisp_root)? else {
        return Ok(None);
    };
    Ok(Some(LoaddefsScanWatermark::new(
        scan_started_at,
        sources,
        theme_sources,
        Vec::new(),
    )))
}

/// Persist the scan watermark after `loaddefs-generate--emacs-batch` succeeds
/// and validation/restoration complete.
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

fn compare_source_map(
    current: &BTreeMap<String, SourceFileStamp>,
    recorded: &BTreeMap<String, SourceFileStamp>,
    scan_started_at: SystemTime,
    target_output_mtime: SystemTime,
) -> LoaddefsScanPlan {
    if current.len() != recorded.len() {
        return LoaddefsScanPlan::Run(LoaddefsScanMode::FullRegenerate(
            FullRegenerateReason::MembershipOrOutputChanged,
        ));
    }
    let mut needs_incremental = false;
    for (key, current_stamp) in current {
        let Some(prev_stamp) = recorded.get(key) else {
            return LoaddefsScanPlan::Run(LoaddefsScanMode::FullRegenerate(
                FullRegenerateReason::MembershipOrOutputChanged,
            ));
        };
        let Some(current_mtime) = current_stamp.mtime() else {
            return LoaddefsScanPlan::Run(LoaddefsScanMode::FullRegenerate(
                FullRegenerateReason::PreservedOrStaleMtimeEdit,
            ));
        };
        if prev_stamp != current_stamp || current_mtime > scan_started_at {
            // GNU's incremental update (`loaddefs-gen.el:594`) only parses
            // files strictly newer than `output-file`. Any modified source
            // whose mtime is not strictly newer than its target output
            // (e.g. `cp -p` preserved mtime or a mid-scan edit) requires
            // full regeneration.
            if current_mtime <= target_output_mtime {
                return LoaddefsScanPlan::Run(LoaddefsScanMode::FullRegenerate(
                    FullRegenerateReason::PreservedOrStaleMtimeEdit,
                ));
            }
            needs_incremental = true;
        }
    }
    if needs_incremental {
        LoaddefsScanPlan::Run(LoaddefsScanMode::IncrementalUpdate)
    } else {
        LoaddefsScanPlan::Skip
    }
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
        return Ok(LoaddefsScanPlan::Run(LoaddefsScanMode::FullRegenerate(
            FullRegenerateReason::PrimaryRequired,
        )));
    }
    let loaddefs_el = paths.lisp_root.join("loaddefs.el");
    let theme_loaddefs_el = paths.lisp_root.join("theme-loaddefs.el");
    let Ok(loaddefs_mtime) = fs::metadata(&loaddefs_el).and_then(|m| m.modified()) else {
        return Ok(LoaddefsScanPlan::Run(LoaddefsScanMode::FullRegenerate(
            FullRegenerateReason::PrimaryRequired,
        )));
    };
    let Ok(theme_loaddefs_mtime) = fs::metadata(&theme_loaddefs_el).and_then(|m| m.modified())
    else {
        return Ok(LoaddefsScanPlan::Run(LoaddefsScanMode::FullRegenerate(
            FullRegenerateReason::PrimaryRequired,
        )));
    };
    if !loaddefs_files_with_missing_sources(paths)?.is_empty() {
        return Ok(LoaddefsScanPlan::Run(LoaddefsScanMode::FullRegenerate(
            FullRegenerateReason::MissingRecordedSources,
        )));
    }

    let Some(watermark) = read_loaddefs_scan_watermark(&paths.final_bin) else {
        // Without a watermark we cannot prove that preserved-older-mtime
        // sources are already reflected in `loaddefs.el`; do a one-time full
        // regeneration before writing a fresh watermark.
        return Ok(LoaddefsScanPlan::Run(LoaddefsScanMode::FullRegenerate(
            FullRegenerateReason::MissingWatermark,
        )));
    };
    let Some(scan_started_at) = watermark.scan_started_at() else {
        return Ok(LoaddefsScanPlan::Run(LoaddefsScanMode::FullRegenerate(
            FullRegenerateReason::MissingWatermark,
        )));
    };

    // Check both `loaddefs-gen.el` source AND the resolved `loaddefs_gen`
    // (`.elc` when present), because `COMPILE_FIRST` has not recompiled a
    // stale `.elc` yet at planning time.
    let loaddefs_gen_el = paths.lisp_root.join("emacs-lisp/loaddefs-gen.el");
    if path_newer_than(loaddefs_gen, scan_started_at)
        || path_newer_than(&loaddefs_gen_el, scan_started_at)
    {
        return Ok(LoaddefsScanPlan::Run(LoaddefsScanMode::FullRegenerate(
            FullRegenerateReason::GeneratorChanged,
        )));
    }

    if watermark
        .outputs
        .iter()
        .any(|rel| !paths.lisp_root.join(rel).is_file())
    {
        return Ok(LoaddefsScanPlan::Run(LoaddefsScanMode::FullRegenerate(
            FullRegenerateReason::MembershipOrOutputChanged,
        )));
    }

    let Some(current_sources) = collect_loaddefs_scan_inputs(&paths.lisp_root, loaddefs_dirs)?
    else {
        return Ok(LoaddefsScanPlan::Run(LoaddefsScanMode::FullRegenerate(
            FullRegenerateReason::MembershipOrOutputChanged,
        )));
    };
    let Some(current_theme_sources) = collect_theme_loaddefs_scan_inputs(&paths.lisp_root)? else {
        return Ok(LoaddefsScanPlan::Run(LoaddefsScanMode::FullRegenerate(
            FullRegenerateReason::MembershipOrOutputChanged,
        )));
    };

    let lisp_plan = compare_source_map(
        &current_sources,
        &watermark.sources,
        scan_started_at,
        loaddefs_mtime,
    );
    if matches!(
        lisp_plan,
        LoaddefsScanPlan::Run(LoaddefsScanMode::FullRegenerate(_))
    ) {
        return Ok(lisp_plan);
    }

    let theme_plan = compare_source_map(
        &current_theme_sources,
        &watermark.theme_sources,
        scan_started_at,
        theme_loaddefs_mtime,
    );
    if matches!(
        theme_plan,
        LoaddefsScanPlan::Run(LoaddefsScanMode::FullRegenerate(_))
    ) {
        return Ok(theme_plan);
    }

    if generators_will_run || lisp_plan.needs_scan() || theme_plan.needs_scan() {
        Ok(LoaddefsScanPlan::Run(LoaddefsScanMode::IncrementalUpdate))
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
