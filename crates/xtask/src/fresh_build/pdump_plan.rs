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

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

/// Pre-computed summary of which `bootstrap-neomacs` consumers actually have
/// work to do in this pipeline run.
#[derive(Debug, Clone, Default)]
pub(crate) struct BootstrapConsumerWork {
    pub(crate) compile_first: Vec<PathBuf>,
    pub(crate) unidata_needed: bool,
    pub(crate) gen_lisp_needed: bool,
    pub(crate) custom_finder_needed: bool,
    pub(crate) loaddefs_needed: bool,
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
        let loaddefs_needed = options.dry_run
            || loaddefs_needs_scan(
                paths,
                loaddefs_dirs,
                loaddefs_gen,
                bytecode_plan,
                generators_will_run,
            )?;
        let preloaded_compile_needed = preloaded_lisp_needs_compile(options, paths, bytecode_plan)?;

        Ok(Self {
            compile_first,
            unidata_needed,
            gen_lisp_needed,
            custom_finder_needed,
            loaddefs_needed,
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
            || self.loaddefs_needed
            || self.preloaded_compile_needed
    }

    /// True when any generator or clean sweep may rewrite generated `.el`
    /// files, requiring the `UnchangedSourceMtimes` capture/restore guard.
    pub(crate) fn needs_unchanged_mtime_guard(&self, bytecode_plan: &BytecodePlan) -> bool {
        self.unidata_needed
            || self.gen_lisp_needed
            || self.custom_finder_needed
            || self.loaddefs_needed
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

/// Path to the persisted loaddefs scan-start watermark beside `final_bin`.
///
/// Records the `SystemTime` captured immediately BEFORE a successful
/// `loaddefs-generate--emacs-batch` run so that:
/// - edits made *after* a scan starts (even while `compile-main` is still
///   running before `neomacs.fresh-build-stamp` is written) are always
///   detected on the next build, and
/// - sources already scanned before that watermark whose autoloads did not
///   change (leaving `loaddefs.el` untouched) do not re-trigger scans forever.
pub(crate) fn loaddefs_scan_watermark_path(final_bin: &Path) -> PathBuf {
    let mut name = final_bin.as_os_str().to_os_string();
    name.push(".loaddefs-scan-stamp");
    PathBuf::from(name)
}

/// Persist the scan-start watermark after `loaddefs-generate--emacs-batch`
/// succeeds.
pub(crate) fn write_loaddefs_scan_watermark(
    final_bin: &Path,
    scan_started_at: SystemTime,
) -> Result<()> {
    let elapsed = scan_started_at
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO);
    let body = format!("{}.{}\n", elapsed.as_secs(), elapsed.subsec_nanos());
    let path = loaddefs_scan_watermark_path(final_bin);
    neomacs_atomic_publish::write_atomically(&path, body.as_bytes())?;
    Ok(())
}

/// Read the previously persisted loaddefs scan-start watermark, if present and
/// well-formed.
pub(crate) fn read_loaddefs_scan_watermark(final_bin: &Path) -> Option<SystemTime> {
    let contents = fs::read_to_string(loaddefs_scan_watermark_path(final_bin)).ok()?;
    let trimmed = contents.trim();
    let (secs, nanos) = trimmed.split_once('.')?;
    let secs: u64 = secs.parse().ok()?;
    let nanos: u32 = nanos.parse().ok()?;
    if nanos >= 1_000_000_000 {
        return None;
    }
    UNIX_EPOCH.checked_add(Duration::new(secs, nanos))
}

/// True when `loaddefs-generate--emacs-batch` must run to refresh autoloads.
///
/// Mirrors GNU's incremental autoload scan while skipping the subprocess when:
/// - `Bytecode` is not invalidated and no generator will run,
/// - primary `loaddefs.el` and `theme-loaddefs.el` exist,
/// - no recorded loaddefs source is missing from disk,
/// - a persisted scan-start watermark exists from a prior successful scan,
/// - `loaddefs-gen` and every non-generated `.el` file under `loaddefs_dirs`
///   is no newer than `scan_watermark`, and
/// - no directory in `loaddefs_dirs` changed since the previous `fresh-build`
///   stamp was written (catching added/deleted/renamed files, including copies
///   with preserved old mtimes, without false-triggering on `.elc` writes from
///   the prior build's `compile-main`).
pub(crate) fn loaddefs_needs_scan(
    paths: &PipelinePaths,
    loaddefs_dirs: &[PathBuf],
    loaddefs_gen: &Path,
    bytecode_plan: &BytecodePlan,
    generators_will_run: bool,
) -> Result<bool> {
    if !bytecode_plan.uses_incremental_loaddefs() || generators_will_run {
        return Ok(true);
    }
    let loaddefs_el = paths.lisp_root.join("loaddefs.el");
    let theme_loaddefs_el = paths.lisp_root.join("theme-loaddefs.el");
    if !loaddefs_el.is_file() || !theme_loaddefs_el.is_file() {
        return Ok(true);
    }
    if !loaddefs_files_with_missing_sources(paths)?.is_empty() {
        return Ok(true);
    }

    let Some(scan_watermark) = read_loaddefs_scan_watermark(&paths.final_bin) else {
        return Ok(true);
    };
    let stamp = neomacs_test_env::fresh_build_stamp::stamp_path(&paths.final_bin);
    let Ok(stamp_mtime) = fs::metadata(&stamp).and_then(|m| m.modified()) else {
        return Ok(true);
    };
    // Sources and `loaddefs-gen` are checked against the scan-start watermark
    // (not `loaddefs.el` or the later build-completion stamp) so an edit made
    // during the scan or while compile-main was running is never treated as
    // already scanned.
    if path_newer_than(loaddefs_gen, scan_watermark) {
        return Ok(true);
    }

    for dir in loaddefs_dirs {
        if path_newer_than(dir, stamp_mtime) {
            return Ok(true);
        }
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(_) => return Ok(true),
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
            if path_newer_than(&path, scan_watermark) {
                return Ok(true);
            }
        }
    }

    Ok(false)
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
