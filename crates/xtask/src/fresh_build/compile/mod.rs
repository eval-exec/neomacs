//! Lisp byte-compilation (`COMPILE_FIRST`, preloaded, `compile-main`),
//! `subdirs.el` updates, and stale bytecode sweeps.

pub(crate) mod makefile_parse;
pub(crate) mod wave;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Instant;

use rayon::prelude::*;

use crate::Result;
use crate::fresh_build::compile::makefile_parse::{
    bytecode_needs_rebuild, bytecode_needs_rebuild_with_dependencies, collect_lisp_dirs,
    compile_main_args_for_source, compile_main_needs_rebuild, compile_main_sources,
    parse_compile_main_dependencies, parse_main_first_sources, parse_preloaded_lisp_sources,
    preloaded_characters_dependency_sources, preloaded_lisp_args_for_source,
};
use crate::fresh_build::compile::wave as compile_wave;
use crate::fresh_build::generators::{elisp_string_literal, remove_file_if_exists};
use crate::fresh_build::options::{FreshBuildOptions, PipelinePaths};
use crate::fresh_build::plan::{BytecodePlan, WillRecompileLisp, remove_generated_bytecode};
use crate::process::{print_synthetic_step, run_captured_step, run_captured_wave_job};

pub(crate) fn remove_stale_lisp_bytecode(
    _proof: WillRecompileLisp,
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    let files = generated_lisp_bytecode_files(&paths.lisp_root)?;
    if files.is_empty() {
        return Ok(());
    }

    print_synthetic_step("remove stale Lisp bytecode");
    if options.dry_run {
        println!(
            "  would remove {} .elc files under {}",
            files.len(),
            paths.lisp_root.display()
        );
        return Ok(());
    }

    let mut removed = 0usize;
    for file in &files {
        if remove_generated_bytecode(_proof, file)? {
            removed += 1;
        }
    }
    println!("  INFO  removed {removed} stale .elc files");
    Ok(())
}

pub(crate) fn generated_lisp_bytecode_files(lisp_root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    collect_lisp_bytecode_files(lisp_root, &mut files)?;
    files.sort();
    Ok(files)
}

pub(crate) fn collect_lisp_bytecode_files(current: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let entries = match fs::read_dir(current) {
        Ok(e) => e,
        Err(_) => return Ok(()),
    };

    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_lisp_bytecode_files(&path, out)?;
        } else if path.extension().is_some_and(|ext| ext == "elc") {
            out.push(path);
        }
    }

    Ok(())
}

pub(crate) fn remove_lisp_bytecode_without_source(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    let files = generated_lisp_bytecode_files(&paths.lisp_root)?
        .into_iter()
        .filter(|file| !file.with_extension("el").is_file())
        .collect::<Vec<_>>();
    if files.is_empty() {
        return Ok(());
    }

    print_synthetic_step("compile-main clean stale Lisp bytecode");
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
    println!("  INFO  removed {removed} stale compile-main .elc files");
    Ok(())
}

pub(crate) fn lisp_dirs_for_subdirs_update(lisp_root: &Path) -> Result<Vec<PathBuf>> {
    lisp_dirs_matching_gnu_subdirs(lisp_root, |relative| {
        let relative = relative.as_os_str().to_string_lossy();
        !relative.starts_with("cedet") && !relative.starts_with("leim")
    })
}

pub(crate) fn lisp_dirs_matching_gnu_subdirs(
    lisp_root: &Path,
    include_relative: impl Fn(&Path) -> bool,
) -> Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    collect_lisp_dirs(lisp_root, &mut dirs)?;
    dirs.retain(|dir| dir.strip_prefix(lisp_root).map_or(true, &include_relative));
    dirs.sort();
    Ok(dirs)
}

pub(crate) fn run_update_subdirs(options: &FreshBuildOptions, paths: &PipelinePaths) -> Result<()> {
    print_synthetic_step("update subdirs.el files");
    if options.dry_run {
        return Ok(());
    }

    let mut scanned = 0;
    let mut written = 0;
    let mut removed = 0;
    for dir in lisp_dirs_for_subdirs_update(&paths.lisp_root)? {
        scanned += 1;
        match update_subdirs_file(&dir)? {
            UpdateSubdirsChange::Unchanged => {}
            UpdateSubdirsChange::Written => written += 1,
            UpdateSubdirsChange::Removed => removed += 1,
        }
    }

    println!("  INFO  update-subdirs scanned {scanned} dirs, wrote {written}, removed {removed}");
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpdateSubdirsChange {
    Unchanged,
    Written,
    Removed,
}

pub(crate) fn update_subdirs_file(dir: &Path) -> Result<UpdateSubdirsChange> {
    let subdirs = update_subdirs_expression(dir)?;
    let target = dir.join("subdirs.el");
    if subdirs.is_empty() {
        match fs::remove_file(&target) {
            Ok(()) => return Ok(UpdateSubdirsChange::Removed),
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(UpdateSubdirsChange::Unchanged);
            }
            Err(err) => return Err(format!("remove {}: {err}", target.display()).into()),
        }
    }

    let contents = update_subdirs_contents(&subdirs);
    let temp = dir.join("subdirs.el~");
    match fs::remove_file(&temp) {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(format!("remove {}: {err}", temp.display()).into()),
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "build-tooling step in update_subdirs_file: writes a run-owned build tree, command log, or staged input; shipped artifacts publish through the seam."
    )]
    fs::write(&temp, contents.as_bytes())
        .map_err(|err| format!("write {}: {err}", temp.display()))?;

    let existing = fs::read(&target).ok();
    if existing.as_deref() == Some(contents.as_bytes()) {
        fs::remove_file(&temp).map_err(|err| format!("remove {}: {err}", temp.display()))?;
        Ok(UpdateSubdirsChange::Unchanged)
    } else {
        neomacs_atomic_publish::publish_staged_path(&temp, &target)
            .map_err(|err| format!("rename {} to {}: {err}", temp.display(), target.display()))?;
        Ok(UpdateSubdirsChange::Written)
    }
}

pub(crate) fn update_subdirs_expression(dir: &Path) -> Result<String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(String::new()),
        Err(err) => return Err(format!("read {}: {err}", dir.display()).into()),
    };
    let mut entries = entries.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());

    let mut subdirs = String::new();
    for entry in entries {
        if !entry.path().is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| format!("non-utf8 Lisp subdirectory under {}", dir.display()))?;
        if update_subdirs_ignores_name(name) {
            continue;
        }

        if name == "obsolete" {
            write!(&mut subdirs, " \"{name}\"").expect("write to string");
        } else {
            subdirs = format!("\"{name}\" {subdirs}");
        }
    }

    Ok(subdirs)
}

pub(crate) fn update_subdirs_ignores_name(name: &str) -> bool {
    name.starts_with('.')
        || name.ends_with(".elc")
        || name.ends_with(".el")
        || name == "term"
        || name == "RCS"
        || name == "CVS"
        || name == "Old"
        || name.starts_with('=')
        || name.ends_with('~')
        || name.ends_with(".orig")
        || name.ends_with(".rej")
}

pub(crate) fn update_subdirs_contents(subdirs: &str) -> String {
    format!(
        ";; In load-path, after this directory should come  -*- lexical-binding: t -*-\n\
;; certain of its subdirectories.  Here we specify them.\n\
(normal-top-level-add-to-load-path '({subdirs}))\n\
;; Local Variables:\n\
;; version-control: never\n\
;; no-byte-compile: t\n\
;; no-update-autoloads: t\n\
;; End:\n"
    )
}

pub(crate) fn run_compile_main(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
) -> Result<()> {
    remove_lisp_bytecode_without_source(options, paths)?;

    let main_first_sources = parse_main_first_sources(&paths.makefile_in, &paths.lisp_root)?;
    let mut seen = BTreeSet::new();
    let mut main_first = Vec::new();
    for source in main_first_sources {
        push_compile_main_source(source, &mut seen, &mut main_first)?;
    }
    let mut general = Vec::new();
    for source in compile_main_sources(&paths.lisp_root)? {
        if seen.contains(&source) {
            continue;
        }
        push_compile_main_source(source, &mut seen, &mut general)?;
    }
    let dependencies = parse_compile_main_dependencies(&paths.makefile_in, &paths.lisp_root)?;

    let main_first = main_first
        .into_iter()
        .filter(|source| compile_main_needs_rebuild(source))
        .collect::<Vec<_>>();
    let general = compile_main_sources_needing_rebuild(general, &dependencies);

    if main_first.is_empty() && general.is_empty() {
        return Ok(());
    }

    print_synthetic_step("compile Lisp bytecode (GNU compile-main)");
    println!(
        "  INFO  byte-compiling {} .el files",
        main_first.len() + general.len()
    );
    let mut errors = Vec::new();
    let jobs = compile_main_jobs();

    if !main_first.is_empty() {
        println!(
            "  INFO  byte-compiling {} MAIN_FIRST .el files sequentially",
            main_first.len(),
        );
        errors.extend(run_compile_main_serial(options, paths, envs, main_first));
    }

    if !general.is_empty() {
        println!(
            "  INFO  byte-compiling {} general .el files with {jobs} parallel jobs",
            general.len()
        );
        // GNU make lets a compiler see whatever bytecode happens to exist;
        // order instead by what each compile loads, so every file compiles
        // against published dependency bytecode and the result does not
        // depend on timing.  The Makefile prerequisites stay in the graph.
        let mut order = scan_compile_main_load_dependencies(options, paths, envs, &general)?;
        for (source, deps) in &dependencies {
            order
                .entry(source.clone())
                .or_default()
                .extend(deps.iter().cloned());
        }
        errors.extend(run_compile_main_parallel(
            options, paths, envs, general, &order, jobs,
        )?);
    }

    if !errors.is_empty() {
        eprintln!("  ERROR  {} files failed to byte-compile:", errors.len());
        for e in &errors {
            eprintln!("    - {}", e);
        }
        return Err(compile_main_failure_summary(&errors).into());
    }

    Ok(())
}

pub(crate) fn compile_main_failure_summary(errors: &[String]) -> String {
    format!(
        "compile-main failed to byte-compile {} file{}",
        errors.len(),
        if errors.len() == 1 { "" } else { "s" }
    )
}

/// Whether `run_preloaded_lisp_byte_compile` has any preloaded `.el` (or
/// `characters.el` Unicode dependency) that needs byte-compilation.
pub(crate) fn preloaded_lisp_needs_compile(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    bytecode_plan: &BytecodePlan,
) -> Result<bool> {
    if options.no_byte_compile {
        return Ok(false);
    }
    if options.dry_run
        || bytecode_plan
            .invalidates(crate::fresh_build::bootstrap_inputs::InvalidationDomain::Bytecode)
        || bytecode_plan.has_forced_preloaded()
    {
        return Ok(true);
    }
    let all_sources =
        parse_preloaded_lisp_sources(&paths.lisp_root.join("loadup.el"), &paths.lisp_root)?;
    let characters_source = paths.lisp_root.join("international/characters.el");
    let unicode_deps = preloaded_characters_dependency_sources(&paths.lisp_root);
    if all_sources.contains(&characters_source)
        && unicode_deps
            .iter()
            .any(|source| bytecode_needs_rebuild(source))
    {
        return Ok(true);
    }
    for source in &all_sources {
        let needs = if source == &characters_source {
            bytecode_needs_rebuild_with_dependencies(source, &unicode_deps)
        } else {
            bytecode_needs_rebuild(source)
        };
        if needs {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn run_preloaded_lisp_byte_compile(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    bytecode_plan: &BytecodePlan,
) -> Result<()> {
    print_synthetic_step("byte-compile loadup preloaded Lisp (GNU src/lisp.mk)");
    let all_sources =
        parse_preloaded_lisp_sources(&paths.lisp_root.join("loadup.el"), &paths.lisp_root)?;
    let characters_source = paths.lisp_root.join("international/characters.el");
    let unicode_deps = preloaded_characters_dependency_sources(&paths.lisp_root);
    if all_sources.contains(&characters_source) {
        let deps_to_compile = unicode_deps
            .iter()
            .filter(|source| {
                options.dry_run
                    || bytecode_needs_rebuild(source)
                    || bytecode_plan.is_forced_preloaded(&paths.lisp_root, source)
            })
            .collect::<Vec<_>>();
        for source in deps_to_compile {
            run_preloaded_lisp_byte_compile_source(options, paths, envs, source)?;
        }
    }

    let sources = all_sources
        .into_iter()
        .filter(|source| {
            options.dry_run
                || bytecode_plan.is_forced_preloaded(&paths.lisp_root, source)
                || if *source == characters_source {
                    bytecode_needs_rebuild_with_dependencies(source, &unicode_deps)
                } else {
                    bytecode_needs_rebuild(source)
                }
        })
        .collect::<Vec<_>>();

    if sources.is_empty() {
        println!("  INFO  loadup preloaded .elc files are up to date");
        return Ok(());
    }

    let jobs = compile_main_jobs();
    println!(
        "  INFO  byte-compiling {} loadup preloaded .el files with {jobs} parallel jobs",
        sources.len()
    );

    if options.dry_run {
        for source in &sources {
            run_preloaded_lisp_byte_compile_source(options, paths, envs, source)?;
        }
    } else {
        let started = Instant::now();
        let pool = rayon::ThreadPoolBuilder::new().num_threads(jobs).build()?;
        let wave = compile_wave::PlannedWave::create(&paths.lisp_root, &sources)?;
        let errors: Vec<String> = pool.install(|| {
            wave.jobs()
                .par_iter()
                .filter_map(|job| {
                    run_preloaded_lisp_pending_source(options, paths, envs, job)
                        .err()
                        .map(|err| format!("{} ({err})", job.source().display()))
                })
                .collect()
        });
        println!(
            "  INFO  finished {} loadup preloaded .el job{} ({} failed) in {}ms",
            sources.len(),
            if sources.len() == 1 { "" } else { "s" },
            errors.len(),
            started.elapsed().as_millis(),
        );

        if !errors.is_empty() {
            let retained = wave.retain();
            eprintln!(
                "  ERROR  {} preloaded .el file{} failed to byte-compile:",
                errors.len(),
                if errors.len() == 1 { "" } else { "s" }
            );
            for error in &errors {
                eprintln!("    - {error}");
            }
            return Err(format!(
                "{} preloaded file{} failed to byte-compile; unpublished wave retained at {}",
                errors.len(),
                if errors.len() == 1 { "" } else { "s" },
                retained.display()
            )
            .into());
        }
        wave.validate()?.publish()?.finish()?;
    }

    Ok(())
}

pub(crate) fn compile_main_jobs() -> usize {
    std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .max(1)
}

/// Run `compile-deps.el` with the final binary to list the files each of
/// `sources` loads while it is byte-compiled, as edges between `sources`.

pub(crate) fn scan_compile_main_load_dependencies(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    sources: &[PathBuf],
) -> Result<BTreeMap<PathBuf, BTreeSet<PathBuf>>> {
    let scratch = tempfile::Builder::new()
        .prefix("neomacs-compile-deps-")
        .tempdir()?;
    let program = scratch.path().join("compile-deps.el");
    let input = scratch.path().join("sources");
    let output = scratch.path().join("edges");
    #[expect(
        clippy::disallowed_methods,
        reason = "Load-scan program and source list written into a tempdir. Those paths are not published."
    )]
    fs::write(&program, compile_wave::LOAD_SCAN_PROGRAM)?;
    let mut listing = String::new();
    for source in sources {
        let source = source
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 Lisp source path: {}", source.display()))?;
        listing.push_str(source);
        listing.push('\n');
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "Load-scan program and source list written into a tempdir. Those paths are not published."
    )]
    fs::write(&input, listing)?;

    let args = [
        OsString::from("--batch"),
        OsString::from("--no-site-file"),
        OsString::from("--no-site-lisp"),
        OsString::from("-l"),
        program.into_os_string(),
        OsString::from("--eval"),
        OsString::from(format!(
            "(xtask-compile-deps-batch {} {})",
            elisp_string_literal(&input),
            elisp_string_literal(&output)
        )),
    ];
    run_captured_step(
        options,
        &options.repo_root,
        compile_main_emacs(paths),
        &args,
        envs,
    )?;
    if options.dry_run {
        return Ok(BTreeMap::new());
    }
    let edges = compile_wave::parse_load_dependencies(&fs::read_to_string(&output)?, sources);
    println!(
        "  INFO  compile-main load scan: {} edges among {} files",
        edges.values().map(BTreeSet::len).sum::<usize>(),
        sources.len()
    );
    Ok(edges)
}

pub(crate) fn run_compile_main_parallel(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    sources: Vec<PathBuf>,
    dependencies: &BTreeMap<PathBuf, BTreeSet<PathBuf>>,
    jobs: usize,
) -> Result<Vec<String>> {
    let pool = rayon::ThreadPoolBuilder::new().num_threads(jobs).build()?;
    let waves = compile_main_dependency_waves(sources, dependencies);
    println!(
        "  INFO  compile-main dependency order: {} waves of {:?} files",
        waves.len(),
        waves.iter().map(Vec::len).collect::<Vec<_>>()
    );
    let mut errors = Vec::new();

    for sources in waves {
        if options.dry_run {
            errors.extend(sources.iter().filter_map(|source| {
                run_final_compile_main_source(options, paths, envs, source)
                    .err()
                    .map(|err| format!("{} ({err})", source.display()))
            }));
            continue;
        }
        let wave_started = Instant::now();
        let wave = compile_wave::PlannedWave::create(&paths.lisp_root, &sources)?;
        let wave_errors: Vec<String> = pool.install(|| {
            wave.jobs()
                .par_iter()
                .filter_map(|job| {
                    run_final_compile_main_pending_source(options, paths, envs, job)
                        .err()
                        .map(|err| format!("{} ({err})", job.source().display()))
                })
                .collect()
        });
        println!(
            "  INFO  finished compile-main wave of {} .el file{} ({} failed) in {}ms",
            sources.len(),
            if sources.len() == 1 { "" } else { "s" },
            wave_errors.len(),
            wave_started.elapsed().as_millis(),
        );
        if !wave_errors.is_empty() {
            let retained = wave.retain();
            errors.extend(wave_errors);
            errors.push(format!(
                "unpublished bytecode wave retained at {}",
                retained.display()
            ));
            break;
        }
        wave.validate()?.publish()?.finish()?;
    }

    Ok(errors)
}

pub(crate) fn run_compile_main_serial(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    sources: Vec<PathBuf>,
) -> Vec<String> {
    sources
        .iter()
        .filter_map(|source| {
            run_final_compile_main_source(options, paths, envs, source)
                .err()
                .map(|err| format!("{} ({err})", source.display()))
        })
        .collect()
}

pub(crate) fn compile_main_dependency_waves(
    sources: Vec<PathBuf>,
    dependencies: &BTreeMap<PathBuf, BTreeSet<PathBuf>>,
) -> Vec<Vec<PathBuf>> {
    compile_wave::dependency_waves(sources, dependencies)
}

pub(crate) fn compile_main_sources_needing_rebuild(
    sources: Vec<PathBuf>,
    dependencies: &BTreeMap<PathBuf, BTreeSet<PathBuf>>,
) -> Vec<PathBuf> {
    let initial_rebuild = sources
        .iter()
        .filter(|source| {
            compile_main_needs_rebuild(source)
                || compile_main_dependency_bytecode_newer(source, dependencies)
        })
        .cloned()
        .collect::<BTreeSet<_>>();
    let rebuild = compile_main_rebuild_closure(&sources, dependencies, initial_rebuild);

    sources
        .into_iter()
        .filter(|source| rebuild.contains(source))
        .collect()
}

pub(crate) fn compile_main_rebuild_closure(
    sources: &[PathBuf],
    dependencies: &BTreeMap<PathBuf, BTreeSet<PathBuf>>,
    mut rebuild: BTreeSet<PathBuf>,
) -> BTreeSet<PathBuf> {
    let source_set = sources.iter().cloned().collect::<BTreeSet<_>>();

    loop {
        let mut changed = false;
        for source in sources {
            if rebuild.contains(source) {
                continue;
            }
            let dependency_will_rebuild = dependencies.get(source).is_some_and(|deps| {
                deps.iter()
                    .any(|dep| source_set.contains(dep) && rebuild.contains(dep))
            });
            if dependency_will_rebuild {
                changed |= rebuild.insert(source.clone());
            }
        }
        if !changed {
            break;
        }
    }

    rebuild
}

pub(crate) fn compile_main_dependency_bytecode_newer(
    source: &Path,
    dependencies: &BTreeMap<PathBuf, BTreeSet<PathBuf>>,
) -> bool {
    let Some(deps) = dependencies.get(source) else {
        return false;
    };
    let target_elc = source.with_extension("elc");
    let Ok(target_mtime) = fs::metadata(&target_elc).and_then(|metadata| metadata.modified())
    else {
        return true;
    };

    deps.iter().any(|dep| {
        let dep_elc = dep.with_extension("elc");
        fs::metadata(&dep_elc)
            .and_then(|metadata| metadata.modified())
            .map_or_else(
                |_| dep.is_file() && compile_main_needs_rebuild(dep),
                |dep_mtime| dep_mtime > target_mtime,
            )
    })
}

pub(crate) fn run_bootstrap_byte_compile_source(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    source: &Path,
) -> Result<()> {
    run_byte_compile_source_with(options, bootstrap_byte_compile_emacs(paths), envs, source)
}

pub(crate) fn run_preloaded_lisp_byte_compile_source(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    source: &Path,
) -> Result<()> {
    let args = preloaded_lisp_args_for_source(options.native_comp, source);
    run_captured_step(
        options,
        &options.repo_root,
        bootstrap_byte_compile_emacs(paths),
        &args,
        envs,
    )
}

pub(crate) fn run_final_compile_main_source(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    source: &Path,
) -> Result<()> {
    run_byte_compile_source_with(options, compile_main_emacs(paths), envs, source)
}

pub(crate) fn run_byte_compile_source_with(
    options: &FreshBuildOptions,
    program: &Path,
    envs: &[(OsString, OsString)],
    source: &Path,
) -> Result<()> {
    let args = compile_main_args_for_source(options.native_comp, source);
    run_captured_step(options, &options.repo_root, program, &args, envs)
}

pub(crate) fn run_preloaded_lisp_pending_source(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    pending: &compile_wave::PendingOutput,
) -> Result<()> {
    let mut args = preloaded_lisp_args_for_source(options.native_comp, pending.source());
    pending.redirect_args(&mut args)?;
    run_captured_wave_job(
        options,
        &options.repo_root,
        bootstrap_byte_compile_emacs(paths),
        &args,
        envs,
    )
}

pub(crate) fn run_final_compile_main_pending_source(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    pending: &compile_wave::PendingOutput,
) -> Result<()> {
    let mut args = compile_main_args_for_source(options.native_comp, pending.source());
    pending.redirect_args(&mut args)?;
    run_captured_wave_job(
        options,
        &options.repo_root,
        compile_main_emacs(paths),
        &args,
        envs,
    )
}

pub(crate) fn compile_main_emacs(paths: &PipelinePaths) -> &Path {
    &paths.final_bin
}

pub(crate) fn bootstrap_byte_compile_emacs(paths: &PipelinePaths) -> &Path {
    &paths.bootstrap
}

pub(crate) fn push_compile_main_source(
    source: PathBuf,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) -> Result<()> {
    if !source.is_file() {
        return Err(format!("compile-main source does not exist: {}", source.display()).into());
    }

    if seen.insert(source.clone()) {
        out.push(source);
    }
    Ok(())
}
