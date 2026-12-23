//! Custom/finder (`cus-load.el`, `finder-inf.el`) and primary loaddefs
//! (`loaddefs.el`, `ldefs-boot.el`) generation, validation, and clean sweeps.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::fresh_build::compile::lisp_dirs_matching_gnu_subdirs;
use crate::fresh_build::generators::leim::run_leim_generation;
use crate::fresh_build::generators::semantic_grammars::run_semantic_grammar_generation;
use crate::fresh_build::generators::{
    GeneratedLispJob, elisp_string_literal, generated_lisp_failure_summary, remove_file_if_exists,
    run_generated_lisp_jobs,
};
use crate::fresh_build::options::{FreshBuildOptions, PipelinePaths};
use crate::fresh_build::pdump_plan::{FullRegenerateReason, LoaddefsScanMode};
use crate::fresh_build::plan::{
    BytecodePlan, CustomFinderClean, DomainCleanPermit, remove_generated_bytecode,
};
use crate::process::print_synthetic_step;
use crate::{DynError, Result};

pub(crate) fn loaddefs_generation_args(
    loaddefs_gen: &Path,
    loaddefs_dirs: &[PathBuf],
) -> Vec<OsString> {
    let mut loaddefs_args = vec![
        OsString::from("--batch"),
        OsString::from("-l"),
        loaddefs_gen.as_os_str().to_os_string(),
        OsString::from("-f"),
        OsString::from("loaddefs-generate--emacs-batch"),
    ];
    loaddefs_args.extend(
        loaddefs_dirs
            .iter()
            .map(|path| path.as_os_str().to_os_string()),
    );
    loaddefs_args
}

pub(crate) fn run_gen_lisp(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
) -> Result<()> {
    run_leim_generation(options, paths, envs)?;
    run_semantic_grammar_generation(options, paths, envs)?;
    Ok(())
}

pub(crate) fn run_custom_finder_generation(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
) -> Result<()> {
    let mut jobs = Vec::new();
    if let Some(job) = custom_dependencies_generation_job(paths)? {
        jobs.push(job);
    }
    if let Some(job) = finder_data_generation_job(paths)? {
        jobs.push(job);
    }

    if jobs.is_empty() {
        return Ok(());
    }

    print_synthetic_step("generate custom/finder data (GNU lisp all)");
    println!(
        "  INFO  generating {} independent Lisp data target{} with {} parallel job{}",
        jobs.len(),
        if jobs.len() == 1 { "" } else { "s" },
        jobs.len(),
        if jobs.len() == 1 { "" } else { "s" }
    );
    let errors = run_generated_lisp_jobs(options, paths, envs, jobs)?;
    if !errors.is_empty() {
        eprintln!(
            "  ERROR  {} generated Lisp job{} failed:",
            errors.len(),
            if errors.len() == 1 { "" } else { "s" }
        );
        for error in &errors {
            eprintln!("    - {error}");
        }
        return Err(generated_lisp_failure_summary(&errors).into());
    }

    Ok(())
}

pub(crate) fn custom_dependencies_generation_job(
    paths: &PipelinePaths,
) -> Result<Option<GeneratedLispJob>> {
    let output = paths.lisp_root.join("cus-load.el");
    // GNU lisp/Makefile.in's `$(lisp)/cus-load.el` rule has no prerequisites:
    // `all` rebuilds it only when the file is missing (the phony `custom-deps`
    // target is the forced variant).  Matching that rule keeps the build and
    // `--check` in agreement and matches `make -q` on a completed tree.
    if output.is_file() {
        return Ok(None);
    }

    let dirs = lisp_dirs_for_custom_dependencies(&paths.lisp_root)?;
    let args = custom_dependencies_generation_args(&paths.lisp_root, &output, &dirs);
    Ok(Some(GeneratedLispJob {
        name: "lisp/cus-load.el (GNU custom-deps)".to_string(),
        args,
        output: Some(output),
    }))
}

pub(crate) fn finder_data_generation_job(
    paths: &PipelinePaths,
) -> Result<Option<GeneratedLispJob>> {
    let output = paths.lisp_root.join("finder-inf.el");
    // Same rule as cus-load.el: GNU's `$(lisp)/finder-inf.el` has no
    // prerequisites, so `all` rebuilds it only when the file is missing.
    if output.is_file() {
        return Ok(None);
    }

    let dirs = lisp_dirs_for_finder_data(&paths.lisp_root)?;
    let args = finder_data_generation_args(&paths.lisp_root, &output, &dirs);
    Ok(Some(GeneratedLispJob {
        name: "lisp/finder-inf.el (GNU finder-data)".to_string(),
        args,
        output: Some(output),
    }))
}

pub(crate) fn custom_dependencies_generation_args(
    lisp_root: &Path,
    output: &Path,
    dirs: &[PathBuf],
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("--batch"),
        OsString::from("--no-site-file"),
        OsString::from("--no-site-lisp"),
        OsString::from("-l"),
        OsString::from("cus-dep"),
        OsString::from("--eval"),
        OsString::from(format!(
            "(setq generated-custom-dependencies-file (unmsys--file-name {}))",
            elisp_string_literal(output)
        )),
        OsString::from("-f"),
        OsString::from("custom-make-dependencies"),
    ];
    args.extend(
        dirs.iter()
            .filter(|dir| dir.starts_with(lisp_root))
            .map(|dir| dir.as_os_str().to_os_string()),
    );
    args
}

pub(crate) fn finder_data_generation_args(
    lisp_root: &Path,
    output: &Path,
    dirs: &[PathBuf],
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("--batch"),
        OsString::from("--no-site-file"),
        OsString::from("--no-site-lisp"),
        OsString::from("-l"),
        OsString::from("finder"),
        OsString::from("--eval"),
        OsString::from(format!(
            "(setq generated-finder-keywords-file (unmsys--file-name {}))",
            elisp_string_literal(output)
        )),
        OsString::from("-f"),
        OsString::from("finder-compile-keywords-make-dist"),
    ];
    args.extend(
        dirs.iter()
            .filter(|dir| dir.starts_with(lisp_root))
            .map(|dir| dir.as_os_str().to_os_string()),
    );
    args
}

pub(crate) fn generated_custom_finder_source_files(paths: &PipelinePaths) -> Vec<PathBuf> {
    vec![
        paths.lisp_root.join("cus-load.el"),
        paths.lisp_root.join("finder-inf.el"),
    ]
}

pub(crate) fn remove_stale_generated_custom_finder_sources(
    _permit: DomainCleanPermit<CustomFinderClean>,
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    let files = generated_custom_finder_source_files(paths)
        .into_iter()
        .filter(|path| options.dry_run || path.exists())
        .collect::<Vec<_>>();
    if files.is_empty() {
        return Ok(());
    }

    print_synthetic_step("remove stale generated custom/finder sources");
    if options.dry_run {
        for file in &files {
            println!("  would remove: {}", file.display());
        }
        return Ok(());
    }

    let mut removed = 0usize;
    for file in &files {
        if remove_file_if_exists(file)? {
            removed += 1;
        }
    }
    println!("  INFO  removed {removed} stale generated custom/finder source files");
    Ok(())
}

pub(crate) fn remove_primary_loaddefs_for_scan_mode(
    plan: &BytecodePlan,
    scan_mode: LoaddefsScanMode,
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    loaddefs_el: &Path,
    theme_loaddefs_el: &Path,
) -> Result<()> {
    if plan.uses_incremental_loaddefs() {
        // A partial update keeps the section of every source it does not
        // find, and skips every source whose mtime is no newer than
        // `loaddefs.el` (`loaddefs-gen.el:594,602-620`). Removing the primary
        // source outputs makes `updating` nil and regenerates every output in
        // full (`loaddefs-gen.el:630-668`); the secondary outputs stay as
        // loadable seeds, and no bytecode is touched.
        match scan_mode {
            LoaddefsScanMode::IncrementalUpdate => {
                let affected = loaddefs_files_with_missing_sources(paths)?;
                if affected.is_empty() {
                    // GNU's plain `autoloads` target: the generator scans and
                    // rewrites only the files whose content changed.  Keeping
                    // the existing sources is what makes that path reachable.
                    print_synthetic_step("incremental loaddefs scan (existing sources kept)");
                    return Ok(());
                }
                print_synthetic_step("regenerate all loaddefs after a recorded source was removed");
                for file in &affected {
                    println!("  INFO  records a missing source: {}", file.display());
                }
            }
            LoaddefsScanMode::FullRegenerate(reason) => match reason {
                FullRegenerateReason::MissingRecordedSources => {
                    let affected = loaddefs_files_with_missing_sources(paths)?;
                    print_synthetic_step(
                        "regenerate all loaddefs after a recorded source was removed",
                    );
                    for file in &affected {
                        println!("  INFO  records a missing source: {}", file.display());
                    }
                }
                FullRegenerateReason::PrimaryRequired => {
                    print_synthetic_step("regenerate all loaddefs (primary outputs missing)");
                }
                FullRegenerateReason::MissingWatermark => {
                    print_synthetic_step("regenerate all loaddefs (no prior scan watermark)");
                }
                FullRegenerateReason::GeneratorChanged => {
                    print_synthetic_step("regenerate all loaddefs after loaddefs-gen changed");
                }
                FullRegenerateReason::MembershipOrOutputChanged => {
                    print_synthetic_step(
                        "regenerate all loaddefs after source membership or output changed",
                    );
                }
                FullRegenerateReason::PreservedOrStaleMtimeEdit => {
                    print_synthetic_step(
                        "regenerate all loaddefs after preserved-mtime or mid-scan source edit",
                    );
                }
            },
        }
        for file in [loaddefs_el, theme_loaddefs_el] {
            if options.dry_run {
                println!("  would remove: {}", file.display());
            } else {
                let _ = remove_file_if_exists(file)?;
            }
        }
        return Ok(());
    }
    print_synthetic_step("force full primary loaddefs regeneration");
    // The generated sources go unconditionally: GNU's `autoloads-force` rule
    // is `rm -f $(lisp)/loaddefs.el; $(MAKE) autoloads`, and a partial scrape
    // merged into a previous file is the bug that rule exists to prevent.
    let sources = [loaddefs_el.to_path_buf(), theme_loaddefs_el.to_path_buf()];
    // Their bytecode goes only if this run will recompile it.  Ledger 207:
    // under `--no-byte-compile` nothing downstream recreates these, and the
    // tree then loads `cl-loaddefs.el` through `load-with-code-conversion`,
    // which rewrites `last-coding-system-used` inside whatever called `load'.
    let bytecode = [
        loaddefs_el.with_extension("elc"),
        theme_loaddefs_el.with_extension("elc"),
        paths.lisp_root.join("ldefs-boot.elc"),
        paths.lisp_root.join("emacs-lisp/cl-loaddefs.elc"),
    ];
    let proof = plan.bootstrap_clean_proof();

    if options.dry_run {
        for file in &sources {
            println!("  would remove: {}", file.display());
        }
        for file in &bytecode {
            if proof.is_some() {
                println!("  would remove: {}", file.display());
            } else {
                println!("  would KEEP (--no-byte-compile): {}", file.display());
            }
        }
        return Ok(());
    }

    for file in &sources {
        let _ = remove_file_if_exists(file)?;
    }
    if let Some(proof) = proof {
        for file in &bytecode {
            let _ = remove_generated_bytecode(proof, file)?;
        }
    }
    Ok(())
}

/// After the incremental scan has run, remove any generated output that still
/// records a source that no longer exists.
///
/// The generator writes an output only when it received definitions for it
/// (`loaddefs-gen.el:610-676` groups the collected definitions by output file).
/// A named secondary file whose only source was deleted therefore receives
/// nothing and is never rewritten, so its section for the deleted file would
/// survive the full regeneration.  This sweep runs after the producer has
/// completed: the file stayed available as a loadable seed throughout the
/// scrape, and only a file that is still stale afterwards is removed.
pub(crate) fn remove_loaddefs_outputs_still_recording_a_removed_source(
    plan: &BytecodePlan,
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    if !plan.uses_incremental_loaddefs() {
        return Ok(());
    }
    let stale = loaddefs_files_with_missing_sources(paths)?;
    if stale.is_empty() {
        return Ok(());
    }
    print_synthetic_step("remove loaddefs outputs that still record a removed source");
    for file in &stale {
        if options.dry_run {
            println!("  would remove: {}", file.display());
        } else {
            let _ = remove_file_if_exists(file)?;
        }
    }
    Ok(())
}

pub(crate) fn loaddefs_dirs(lisp_root: &Path) -> Result<Vec<PathBuf>> {
    lisp_dirs_matching_gnu_subdirs(
        lisp_root,
        |relative| !matches!(relative, rel if rel == Path::new("obsolete") || rel == Path::new("term")),
    )
}

/// Generated loaddefs files that still record autoloads for a source file
/// that no longer exists.
///
/// GNU's partial update (`loaddefs-generate` with `updating` true) replaces
/// only the sections of files it finds and keeps every other section, so a
/// deleted or renamed autoloaded library leaves commands pointing at its old
/// filename.  Deleting the generated file forces the generator's
/// full-regeneration path for that directory.
pub(crate) fn loaddefs_files_with_missing_sources(paths: &PipelinePaths) -> Result<Vec<PathBuf>> {
    let mut affected = Vec::new();
    for dir in loaddefs_dirs(&paths.lisp_root)? {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            // Every generated output ends with `loaddefs.el`: the directory
            // file and named outputs a source selects with a file-local
            // `generated-autoload-file` (cl-loaddefs.el, calc-loaddefs.el,
            // foo-loaddefs.el from a cookie, theme-loaddefs.el).
            if !entry.file_type()?.is_file() || !name.ends_with("loaddefs.el") {
                continue;
            }
            let file = entry.path();
            let Ok(contents) = fs::read_to_string(&file) else {
                continue;
            };
            if loaddefs_contents_reference_missing_source(&contents, &dir) {
                affected.push(file);
            }
        }
    }
    affected.sort();
    Ok(affected)
}

pub(crate) fn loaddefs_contents_reference_missing_source(contents: &str, base: &Path) -> bool {
    const HEADER: &str = ";;; Generated autoloads from ";
    contents
        .lines()
        .filter_map(|line| line.strip_prefix(HEADER))
        .any(|relative| {
            let relative = relative.trim();
            !relative.is_empty() && !base.join(relative).is_file()
        })
}

pub(crate) fn lisp_dirs_for_custom_dependencies(lisp_root: &Path) -> Result<Vec<PathBuf>> {
    lisp_dirs_matching_gnu_subdirs(
        lisp_root,
        |relative| !matches!(relative, rel if rel == Path::new("obsolete") || rel == Path::new("term")),
    )
}

pub(crate) fn lisp_dirs_for_finder_data(lisp_root: &Path) -> Result<Vec<PathBuf>> {
    lisp_dirs_matching_gnu_subdirs(lisp_root, |relative| {
        !matches!(relative, rel if rel == Path::new("obsolete") || rel == Path::new("term"))
            && !matches!(
                relative
                    .components()
                    .next()
                    .and_then(|component| component.as_os_str().to_str()),
                Some("leim")
            )
    })
}

pub(crate) fn write_ldefs_boot(loaddefs_el: &Path, ldefs_boot: &Path) -> Result<()> {
    let input = fs::read_to_string(loaddefs_el)?;
    let output = inject_no_byte_compile(&input);
    neomacs_atomic_publish::write_atomically(ldefs_boot, output.as_bytes())?;
    Ok(())
}

/// Restore the tracked `lisp/ldefs-boot.el` bytes captured before the
/// generators ran.  Returns whether the file had to be rewritten.
///
/// The restore is deliberately a saved-bytes write rather than
/// `git checkout --`: a remote lane copy can be `.git`-less (or carry the
/// seed's `.git`, whose HEAD is a different tree), and the bytes the build
/// started from ARE the checkout's tracked bytes in a clean tree.
pub(crate) fn restore_tracked_ldefs_boot(original: &[u8], path: &Path) -> Result<bool> {
    if fs::read(path).ok().as_deref() == Some(original) {
        return Ok(false);
    }
    neomacs_atomic_publish::write_atomically(path, original)?;
    Ok(true)
}

pub(crate) const LOADDEFS_END_BOUNDARY: &str = "\n\x0c\n;;; End of scraped data";
// GNU Emacs 31.0.90's `loaddefs-generate` prints the autoload docstring on its
// own line (verified against the system emacs-31.0.90 binary), not the older
// `"\<newline>...` continuation style. neomacs's synced 31.0.90 loaddefs-gen
// matches GNU exactly; the previous expected layout was the pre-31.0.90 format.
pub(crate) const GNU_EBROWSE_DECLARATION_AUTOLOAD: &str = concat!(
    "(autoload 'ebrowse-tags-find-declaration \"ebrowse\"\n",
    "\"Find declaration of member at point.\" t)"
);
pub(crate) const MISPLACED_EBROWSE_DECLARATION_DOCSTRING: &str =
    "Find declaration of member at point.\"\x0c\n;;; End of scraped data";

pub(crate) fn validate_primary_loaddefs(loaddefs_el: &Path) -> Result<()> {
    let contents = fs::read_to_string(loaddefs_el)
        .map_err(|err| format!("read generated {}: {err}", loaddefs_el.display()))?;
    validate_primary_loaddefs_contents(&contents).map_err(|err| -> DynError {
        format!("validate generated {}: {err}", loaddefs_el.display()).into()
    })
}

pub(crate) fn validate_primary_loaddefs_contents(contents: &str) -> Result<()> {
    if contents.contains(MISPLACED_EBROWSE_DECLARATION_DOCSTRING) {
        return Err("generated loaddefs.el moved an ebrowse docstring to the final page".into());
    }

    if !contents.contains(LOADDEFS_END_BOUNDARY) {
        return Err(format!(
            "generated loaddefs.el is missing GNU end boundary {:?}",
            LOADDEFS_END_BOUNDARY
        )
        .into());
    }

    if !contents.contains(GNU_EBROWSE_DECLARATION_AUTOLOAD) {
        return Err(
            "generated loaddefs.el is missing GNU ebrowse autoload docstring layout".into(),
        );
    }

    Ok(())
}

pub(crate) fn inject_no_byte_compile(contents: &str) -> String {
    let needle = ";; Local Variables:";
    if let Some(index) = contents.find(needle) {
        let insert_at = index + needle.len();
        let mut output = String::with_capacity(contents.len() + 24);
        output.push_str(&contents[..insert_at]);
        output.push('\n');
        output.push_str(";; no-byte-compile: t");
        output.push_str(&contents[insert_at..]);
        output
    } else {
        let mut output = contents.to_string();
        if !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(";; Local Variables:\n");
        output.push_str(";; no-byte-compile: t\n");
        output.push_str(";; End:\n");
        output
    }
}
