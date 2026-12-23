//! Generated-Lisp build domains (charsets, unidata, LEIM, semantic grammars,
//! custom/finder/loaddefs) and shared parallel job runner + unchanged-mtime guard.

pub(crate) mod charsets;
pub(crate) mod custom_finder;
pub(crate) mod leim;
pub(crate) mod semantic_grammars;
pub(crate) mod unidata;

// SINGLE SOURCE OF TRUTH (ledger 206): the recipe for every Lisp file this
// build generates by running one of GNU's own awk scripts.  The same file is
// `#[path]`-included by `neovm-core/build.rs`, so the two build paths cannot
// produce different bytes for one artifact.
#[path = "../../../../neovm-core/build_support/generated_lisp.rs"]
pub(crate) mod generated_lisp;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::Instant;

use rayon::prelude::*;
use sha2::{Digest, Sha256};

use crate::Result;
use crate::fresh_build::compile::compile_main_jobs;
use crate::fresh_build::options::{FreshBuildOptions, PipelinePaths};
use crate::process::{run_captured_wave_job, run_command};

#[derive(Debug)]
pub(crate) struct GeneratedLispJob {
    pub(crate) name: String,
    pub(crate) args: Vec<OsString>,
    /// The file this job writes, when there is exactly one. A FAILED job's
    /// output is deleted so a partial write can never mtime-pass as fresh
    /// on the next build (generation overwrites in place; there is no
    /// pre-deleting clean step to fall back on).
    pub(crate) output: Option<PathBuf>,
}

pub(crate) fn run_generated_lisp_jobs(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    jobs: Vec<GeneratedLispJob>,
) -> Result<Vec<String>> {
    if options.dry_run {
        return Ok(jobs
            .iter()
            .filter_map(|job| {
                run_command(
                    options,
                    &options.repo_root,
                    &paths.bootstrap,
                    &job.args,
                    envs,
                )
                .err()
                .map(|err| format!("{} ({err})", job.name))
            })
            .collect());
    }

    let started = Instant::now();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(jobs.len().min(compile_main_jobs()).max(1))
        .build()?;
    let errors: Vec<String> = pool.install(|| {
        jobs.par_iter()
            .filter_map(|job| {
                run_captured_wave_job(
                    options,
                    &options.repo_root,
                    &paths.bootstrap,
                    &job.args,
                    envs,
                )
                .err()
                .map(|err| {
                    // Never leave a failed job's partial output with a
                    // fresh mtime — the next build would skip regenerating
                    // it (see `GeneratedLispJob::output`).
                    if let Some(output) = &job.output {
                        let _ = fs::remove_file(output);
                    }
                    format!("{} ({err})", job.name)
                })
            })
            .collect()
    });
    println!(
        "  INFO  finished {} generated Lisp job{} ({} failed) in {}ms",
        jobs.len(),
        if jobs.len() == 1 { "" } else { "s" },
        errors.len(),
        started.elapsed().as_millis(),
    );
    Ok(errors)
}

pub(crate) fn generated_lisp_failure_summary(errors: &[String]) -> String {
    format!(
        "generated Lisp data failed for {} target{}",
        errors.len(),
        if errors.len() == 1 { "" } else { "s" }
    )
}

pub(crate) fn generated_outputs_need_rebuild(
    outputs: &[PathBuf],
    dependencies: &[PathBuf],
) -> bool {
    outputs
        .iter()
        .any(|output| generated_file_needs_rebuild(output, dependencies))
}

pub(crate) fn generated_file_needs_rebuild(output: &Path, dependencies: &[PathBuf]) -> bool {
    let Ok(output_meta) = fs::metadata(output) else {
        return true;
    };
    let Ok(output_mtime) = output_meta.modified() else {
        return true;
    };
    dependencies.iter().any(|dependency| {
        fs::metadata(dependency)
            .and_then(|metadata| metadata.modified())
            .map_or(true, |dependency_mtime| dependency_mtime > output_mtime)
    })
}

pub(crate) fn ensure_generation_input(path: &Path) -> Result<()> {
    if !path.is_file() {
        return Err(format!("missing generated-source input: {}", path.display()).into());
    }
    Ok(())
}

pub(crate) fn ensure_generation_inputs(paths: &[PathBuf]) -> Result<()> {
    for path in paths {
        ensure_generation_input(path)?;
    }
    Ok(())
}

pub(crate) fn ensure_output_parent(options: &FreshBuildOptions, output: &Path) -> Result<()> {
    let Some(parent) = output.parent() else {
        return Ok(());
    };
    if options.dry_run {
        return Ok(());
    }
    fs::create_dir_all(parent)?;
    Ok(())
}

pub(crate) fn make_output_writable(options: &FreshBuildOptions, output: &Path) -> Result<()> {
    if options.dry_run || !output.exists() {
        return Ok(());
    }
    let mut permissions = fs::metadata(output)?.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = permissions.mode();
        if mode & 0o200 != 0 {
            return Ok(());
        }
        permissions.set_mode(mode | 0o200);
    }
    #[cfg(not(unix))]
    {
        if !permissions.readonly() {
            return Ok(());
        }
        permissions.set_readonly(false);
    }
    fs::set_permissions(output, permissions)?;
    Ok(())
}

pub(crate) fn elisp_string_literal(path: &Path) -> String {
    let mut output = String::from("\"");
    for ch in path.to_string_lossy().chars() {
        match ch {
            '\\' => output.push_str("\\\\"),
            '"' => output.push_str("\\\""),
            _ => output.push(ch),
        }
    }
    output.push('"');
    output
}

/// GNU's `bootstrap-clean`: drop every generated `.elc` before the bootstrap
/// image is built.
///
/// Takes the proof by value rather than reading `options.no_byte_compile`.
/// The `if` this replaced was correct, and the two loaddefs steps written
/// after it were not -- which is the argument for the token: the next
/// `.elc`-removing step cannot be written without being handed one.
/// **A Lisp source whose bytes did not change must not come out of a build
/// with a new mtime.**
///
/// `fresh-build` regenerates a great many `.el` files that are not source:
/// LEIM tables, the CEDET semantic grammars (`*-by.el`/`*-wy.el`), the Unicode
/// property tables, `cus-load.el`, `finder-inf.el`, `leim-list.el`, the
/// loaddefs set.  Three of those steps DELETE their outputs first, deliberately
/// -- a stale grammar table that survives an engine change is a
/// hard-to-diagnose bootstrap failure -- and every one of them then writes the
/// same bytes back with a fresh timestamp.
///
/// That is invisible until something compares an `.el` against its `.elc`.
/// Ledger 202's refusal does, GNU's `Fload` does (`src/lread.c:1368-1398`), and
/// GNU's own `%.elc: %.el` rule does.  A peer session measured the cost:
/// `fresh-build --no-byte-compile` left about thirty regenerated-but-identical
/// `.el` newer than the `.elc` nobody recompiled, and the next suite reported
/// **2,384 failures**, every one of them the refusal firing correctly on a
/// build fault.
///
/// # Why the guard is here and not in each generator
///
/// `run_generated_lisp_jobs` is the one write path every generated-Lisp job
/// shares, and it would have been the obvious seam -- except that the
/// `remove_stale_*` steps have already deleted the previous file by the time a
/// job runs, so there is nothing left to compare against.  The comparison has
/// to span the whole generation phase, from before the first deletion to after
/// the last write.
///
/// So this is not a list of filenames, and it is not per-generator: it captures
/// **every `.el` under `lisp/`** and restores the mtime of every one whose
/// bytes are unchanged AND that has a sibling `.elc` file to protect from
/// false source-newer-than-bytecode staleness.  A generator added next year is
/// covered without being told about, because the guard works on the outcome
/// rather than on the producer -- the same reason ledger 197's feature scan
/// reads `features` out of a live runtime instead of grepping for `provide`.
///
/// `.elc` is deliberately NOT captured.  A recompiled `.elc` legitimately gets
/// a new timestamp, and restoring an old one could make it older than the `.el`
/// it was just compiled from, which is the exact bad state this prevents.
///
/// Ledger 206.
pub(crate) struct UnchangedSourceMtimes {
    pub(crate) entries: BTreeMap<PathBuf, ([u8; 32], std::time::SystemTime)>,
}

impl UnchangedSourceMtimes {
    /// Hash and stamp every `.el` under ROOT, before any generator runs.
    pub(crate) fn capture(root: &Path) -> Result<Self> {
        let mut files = Vec::new();
        collect_lisp_source_files(root, &mut files)?;
        let entries = files
            .into_par_iter()
            .filter_map(|path| {
                let digest = file_content_digest(&path).ok()?;
                let mtime = fs::metadata(&path).and_then(|meta| meta.modified()).ok()?;
                Some((path, (digest, mtime)))
            })
            .collect::<BTreeMap<_, _>>();
        Ok(Self { entries })
    }

    /// Put the recorded mtime back on every captured file whose bytes are
    /// still the ones that were recorded AND that has a sibling `.elc` file
    /// whose freshness would otherwise be invalidated.
    ///
    /// Generated `.el` files with no `.elc` sibling (such as `uni-*.el`,
    /// `charprop.el`, `cus-load.el`, and `finder-inf.el`) must keep their
    /// fresh post-generation mtime: rolling them back below a newer input
    /// (e.g. `admin/unidata/unidata.txt`) has no bytecode benefit and creates
    /// an infinite regeneration loop on every subsequent incremental build.
    ///
    /// Returns the paths whose mtimes were restored -- i.e. the pointless
    /// rewrites against compiled bytecode this build undid.
    pub(crate) fn restore_unchanged(&self) -> Result<Vec<PathBuf>> {
        let restored = self
            .entries
            .par_iter()
            .filter_map(|(path, (digest, mtime))| {
                // Only roll back mtimes when a compiled `.elc` sibling exists
                // to protect from false source-newer-than-bytecode staleness.
                if !path.with_extension("elc").is_file() {
                    return None;
                }
                let metadata = fs::metadata(path).ok()?;
                // Nothing to undo if the timestamp never moved.
                if metadata.modified().is_ok_and(|current| current == *mtime) {
                    return None;
                }
                if file_content_digest(path).ok().as_ref() != Some(digest) {
                    return None;
                }
                #[expect(clippy::disallowed_methods, reason = "Build-tooling in-place step on a generated build input or output; shipped artifacts are published through the seam.")]
                fs::File::options()
                    .write(true)
                    .open(path)
                    .and_then(|file| file.set_modified(*mtime))
                    .ok()?;
                Some(path.clone())
            })
            .collect();
        Ok(restored)
    }
}

pub(crate) fn collect_lisp_source_files(current: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let entries = match fs::read_dir(current) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };

    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_lisp_source_files(&path, out)?;
        } else if path.extension().is_some_and(|ext| ext == "el") {
            out.push(path);
        }
    }

    Ok(())
}

pub(crate) fn file_content_digest(path: &Path) -> std::io::Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut file = fs::File::open(path)?;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().into())
}

pub(crate) fn remove_file_if_exists(path: &Path) -> Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.into()),
    }
}
