//! `cargo xtask fresh-build` pipeline orchestration and domain submodules.

pub(crate) mod bootstrap_inputs;
pub(crate) mod compile;
pub(crate) mod fingerprint;
pub(crate) mod generators;
pub(crate) mod options;
pub(crate) mod pdump_plan;
pub(crate) mod plan;
pub(crate) mod production_capabilities;
pub(crate) mod rebuild_check;

#[cfg(target_os = "linux")]
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Result;
use crate::fresh_build::compile::makefile_parse::compile_first_args_for_source;
use crate::fresh_build::compile::{
    run_compile_main, run_preloaded_lisp_byte_compile, run_update_subdirs,
};
use crate::fresh_build::fingerprint::{
    copy_executable_role_images, patch_primary_executable_fingerprint,
};
use crate::fresh_build::generators::charsets::run_early_international_generation;
use crate::fresh_build::generators::custom_finder::{
    loaddefs_dirs, loaddefs_generation_args,
    remove_loaddefs_outputs_still_recording_a_removed_source,
    remove_primary_loaddefs_for_scan_mode, restore_tracked_ldefs_boot,
    run_custom_finder_generation, run_gen_lisp, validate_primary_loaddefs, write_ldefs_boot,
};
use crate::fresh_build::generators::unidata::run_unidata_lisp_generation;
use crate::fresh_build::generators::{UnchangedSourceMtimes, remove_file_if_exists};
use crate::fresh_build::options::{
    AotPreloadMode, FreshBuildOptions, PipelinePaths, RequestedCargoFeature, pipeline_paths,
};
use crate::fresh_build::pdump_plan::{
    BootstrapConsumerWork, DumpDecision, LoaddefsScanPlan, capture_loaddefs_scan_watermark,
    collect_secondary_loaddefs_outputs, plan_bootstrap_pdump, plan_final_pdump,
    write_loaddefs_scan_watermark,
};
use crate::fresh_build::plan::{
    apply_bootstrap_clean_sweep, finalize_fresh_build_stamp, info_selection,
    log_bootstrap_plan_decision, resolve_bootstrap_plan,
};
use crate::info_manuals;
use crate::pgo;
use crate::process::{
    cargo_program, configure_fresh_build_environment, print_command, print_synthetic_step,
    run_captured_step, run_command,
};

/// A skipped Rust build never starts instrumentation, training, or deletion.
pub(crate) fn run_fresh_build(options: &FreshBuildOptions) -> Result<()> {
    match pgo::FreshBuildOperation::for_options(options) {
        pgo::FreshBuildOperation::ExistingProduct | pgo::FreshBuildOperation::BuildProduct => {
            run_fresh_build_inner(options, &[])
        }
        pgo::FreshBuildOperation::NativePgo => pgo::run(options),
    }
}

/// Normal build-owned image producers omit volatile build metadata.
///
/// This process-local recipe holds no evaluator state and is shared by printed
/// plans and executed commands. Ordinary editor CLI invocations retain their
/// existing include-build-details default.
#[derive(Clone, Copy, Debug)]
pub(crate) enum DumpProducerStage {
    Bootstrap,
    Final,
}

pub(crate) fn dump_producer_args(stage: DumpProducerStage) -> [OsString; 5] {
    let mode = match stage {
        DumpProducerStage::Bootstrap => "--temacs=pbootstrap",
        DumpProducerStage::Final => "--temacs=pdump",
    };
    [
        OsString::from("--batch"),
        OsString::from("--no-build-details"),
        OsString::from("-l"),
        OsString::from("loadup"),
        OsString::from(mode),
    ]
}

pub(crate) fn run_fresh_build_inner(
    options: &FreshBuildOptions,
    build_envs: &[(OsString, OsString)],
) -> Result<()> {
    run_fresh_build_pipeline(options, build_envs, &[])
}

/// Extra runtime environment belongs only to this synchronous producer tree.
/// PGO uses it to keep preparation counters outside the two training passes.
pub(crate) fn run_fresh_build_pipeline(
    options: &FreshBuildOptions,
    build_envs: &[(OsString, OsString)],
    runtime_envs: &[(OsString, OsString)],
) -> Result<()> {
    let paths = pipeline_paths(options);
    ensure_runtime_inputs(&paths)?;

    // GNU src/Makefile.in makes temacs depend on the generated charset
    // translation tables plus the AWK-generated Unicode helpers needed by
    // early loadup.  Running them BEFORE `cargo build` ensures those files
    // already exist with final bytes before `neovm-core/build.rs` starts, so
    // `build.rs` sees them as Unchanged and does not self-dirty `neovm-core`
    // on the very next incremental build.
    run_early_international_generation(options, &paths)?;

    if !options.skip_build {
        let cargo_args = initial_cargo_build_args(options);
        let cargo_envs = cargo_build_envs(options, build_envs);
        run_command(
            options,
            &options.repo_root,
            &cargo_program(),
            &cargo_args,
            &cargo_envs,
        )?;
    }

    if !options.dry_run {
        verify_built_product(options, &paths.final_bin)?;
    }

    let patched = patch_primary_executable_fingerprint(options, &paths)?;
    let role_sync = copy_executable_role_images(options, &paths, &patched)?;
    #[cfg(not(target_os = "macos"))]
    let _ = role_sync;

    // macOS: re-sign any role binary that was patched or copied.  Patching the
    // pdump fingerprint modifies the executable image in-place, which
    // invalidates the code signature.  Without a fresh ad-hoc signature the
    // kernel sends SIGKILL when the binary is executed (exit status: signal 9).
    #[cfg(target_os = "macos")]
    {
        use crate::fresh_build::fingerprint::RoleImageSyncOutcome;
        for (bin, needs_sign) in [
            (&paths.final_bin, patched.state.was_mutated()),
            (
                &paths.temacs,
                role_sync.temacs == RoleImageSyncOutcome::Copied,
            ),
            (
                &paths.bootstrap,
                role_sync.bootstrap == RoleImageSyncOutcome::Copied,
            ),
        ] {
            if needs_sign && bin.exists() {
                let status = std::process::Command::new("codesign")
                    .args(["--force", "--sign", "-", bin.to_str().unwrap()])
                    .status()?;
                if !status.success() {
                    return Err(format!("codesign failed on {}", bin.display()).into());
                }
            }
        }
    }

    if !options.dry_run {
        ensure_binaries_exist(&paths)?;
    }

    // Materialize `etc/DOC` from the built binary's compiled-in GNU 31.1
    // section index + docstring tables before `loadup.el` calls
    // `(Snarf-documentation "DOC")`, mirroring GNU `src/Makefile.in`'s
    // `make-docfile` step. Byte-preserving so unchanged builds keep mtimes.
    let doc_file_path = options.runtime_root.join("etc/DOC");
    run_command(
        options,
        &options.repo_root,
        &paths.final_bin,
        &[
            OsString::from("--write-doc-file"),
            doc_file_path.as_os_str().to_os_string(),
        ],
        runtime_envs,
    )?;

    let mut envs = runtime_envs.to_vec();
    envs.push((
        OsString::from("NEOMACS_RUNTIME_ROOT"),
        options.runtime_root.as_os_str().to_os_string(),
    ));
    let loaddefs_el = paths.lisp_root.join("loaddefs.el");
    let theme_loaddefs_el = paths.lisp_root.join("theme-loaddefs.el");
    let ldefs_boot = paths.lisp_root.join("ldefs-boot.el");

    // Ledger 207.  Every step below that removes a `.elc` is handed this, and
    // can only act on the `Scoped` arm with `Bytecode` invalidated -- so
    // "delete bytecode this run will never rebuild" is not a state the pipeline
    // can reach.
    let (bytecode_plan, bootstrap_resolution) = resolve_bootstrap_plan(options, &paths)?;
    log_bootstrap_plan_decision(options, &bootstrap_resolution.decision);

    let loaddefs_gen = {
        let compiled = paths.lisp_root.join("emacs-lisp/loaddefs-gen.elc");
        if compiled.is_file() {
            compiled
        } else {
            paths.lisp_root.join("emacs-lisp/loaddefs-gen.el")
        }
    };
    let loaddefs_dirs = loaddefs_dirs(&paths.lisp_root)?;
    let work = BootstrapConsumerWork::compute(
        options,
        &paths,
        &bytecode_plan,
        &loaddefs_dirs,
        &loaddefs_gen,
    )?;

    // Before ANY generator runs, and before the three `remove_stale_*` steps
    // below destroy what it would be compared against: hash and stamp every
    // `.el` under lisp/ when a generator or clean sweep will actually execute,
    // so a file that is regenerated with identical bytes can have its timestamp
    // put back afterwards.  Ledger 206.
    let unchanged_source_mtimes =
        if options.dry_run || !work.needs_unchanged_mtime_guard(&bytecode_plan) {
            None
        } else {
            Some(UnchangedSourceMtimes::capture(&paths.lisp_root)?)
        };

    // lisp/ldefs-boot.el is the ONE tracked file this pipeline overwrites
    // (only when `Bytecode` is invalidated).  Capture it so we can restore the
    // tracked bytes before writing the fresh-build stamp.
    let tracked_ldefs_boot = if options.dry_run
        || !bytecode_plan.invalidates(bootstrap_inputs::InvalidationDomain::Bytecode)
    {
        None
    } else {
        fs::read(&ldefs_boot).ok()
    };

    apply_bootstrap_clean_sweep(&bytecode_plan, options, &paths)?;
    // GNU src/Makefile.in runs `make -C ../lisp update-subdirs` before
    // bootstrap-emacs is dumped, so the bootstrap load path sees current
    // generated subdirectory metadata.
    run_update_subdirs(options, &paths)?;

    match plan_bootstrap_pdump(
        options,
        &paths,
        &patched,
        &bytecode_plan,
        &work,
        runtime_envs,
    )? {
        DumpDecision::SkipUnusedBootstrap => {}
        DumpDecision::ReuseExisting { .. } => {
            println!("  INFO  bootstrap pdump is up to date");
        }
        DumpDecision::Rebuild(_) => {
            run_captured_step(
                options,
                &options.repo_root,
                &paths.temacs,
                &dump_producer_args(DumpProducerStage::Bootstrap),
                &envs,
            )?;
        }
    }

    if !options.no_byte_compile {
        // COMPILE_FIRST: byte-compile the compiler infrastructure one file at
        // a time, each in its own bootstrap-neomacs process, matching GNU's
        // lisp/Makefile.in suffix rule.
        for source in &work.compile_first {
            let compile_args = compile_first_args_for_source(options.native_comp, source);
            run_captured_step(
                options,
                &options.repo_root,
                &paths.bootstrap,
                &compile_args,
                &envs,
            )?;
        }
    }

    if work.unidata_needed {
        run_unidata_lisp_generation(options, &paths, &envs, &bytecode_plan)?;
    }

    if work.gen_lisp_needed {
        run_gen_lisp(options, &paths, &envs)?;
    }

    let mut pending_loaddefs_watermark = None;
    if let LoaddefsScanPlan::Run(scan_mode) = work.loaddefs_plan {
        // Re-check compiled loaddefs-gen.elc because COMPILE_FIRST above may
        // have just built it on a cold or Bytecode-invalidated run.
        let loaddefs_gen = {
            let compiled = paths.lisp_root.join("emacs-lisp/loaddefs-gen.elc");
            if compiled.is_file() {
                compiled
            } else {
                paths.lisp_root.join("emacs-lisp/loaddefs-gen.el")
            }
        };
        let loaddefs_args = loaddefs_generation_args(&loaddefs_gen, &loaddefs_dirs);
        remove_primary_loaddefs_for_scan_mode(
            &bytecode_plan,
            scan_mode,
            options,
            &paths,
            &loaddefs_el,
            &theme_loaddefs_el,
        )?;
        let captured_watermark = if !options.dry_run {
            capture_loaddefs_scan_watermark(&paths.lisp_root, &loaddefs_dirs)?
        } else {
            None
        };
        run_captured_step(
            options,
            &options.repo_root,
            &paths.bootstrap,
            &loaddefs_args,
            &envs,
        )?;
        remove_loaddefs_outputs_still_recording_a_removed_source(&bytecode_plan, options, &paths)?;

        if bytecode_plan.invalidates(bootstrap_inputs::InvalidationDomain::Bytecode) {
            print_synthetic_step(&format!(
                "generate {} from {}",
                ldefs_boot.display(),
                loaddefs_el.display()
            ));
            if !options.dry_run {
                validate_primary_loaddefs(&loaddefs_el)?;
                write_ldefs_boot(&loaddefs_el, &ldefs_boot)?;
            }
        } else if !options.dry_run {
            validate_primary_loaddefs(&loaddefs_el)?;
        }
        // Hold watermark publication until after `validate_primary_loaddefs`
        // succeeds AND `unchanged_source_mtimes.restore_unchanged()` finishes
        // below, so restored mtimes do not look like post-scan overwrites.
        pending_loaddefs_watermark = captured_watermark;
    }

    if work.custom_finder_needed {
        run_custom_finder_generation(options, &paths, &envs)?;
    }

    let restored_paths = if let Some(captured) = &unchanged_source_mtimes {
        let restored = captured.restore_unchanged()?;
        if !restored.is_empty() {
            print_synthetic_step("restore mtimes of regenerated-but-unchanged Lisp sources");
            println!(
                "  INFO  restored {} generated .el file{} that were rewritten with identical bytes",
                restored.len(),
                if restored.len() == 1 { "" } else { "s" }
            );
        }
        restored
    } else {
        Vec::new()
    };

    if let Some(mut watermark) = pending_loaddefs_watermark {
        watermark.refresh_restored_sources(&paths.lisp_root, &restored_paths);
        watermark.set_outputs(collect_secondary_loaddefs_outputs(
            &paths.lisp_root,
            &loaddefs_dirs,
        )?);
        write_loaddefs_scan_watermark(&paths.final_bin, &watermark)?;
    }

    if work.preloaded_compile_needed_after_generators(options, &paths, &bytecode_plan)? {
        touch_bootstrap_pdump(options, &paths.bootstrap)?;
        run_preloaded_lisp_byte_compile(options, &paths, &envs, &bytecode_plan)?;
    }

    // R2-B1 dry-run gate (resolution B): when `--aot-preload --dry-run`, run the
    // dump FOR REAL with `NEOVM_AOT_PRELOAD_DRY_RUN=1` so the in-neomacs producer
    // LOGS its candidates + dedup stats (skipping link/write), then stop.
    if options.aot_preload == AotPreloadMode::Explicit && options.dry_run {
        run_aot_preload_dry_run_gate(options, &paths, &envs)?;
        return Ok(());
    }

    match plan_final_pdump(options, &paths, &patched, &bytecode_plan, runtime_envs)? {
        DumpDecision::ReuseExisting { pdump_path } => {
            println!("  INFO  pdump {} is up to date", pdump_path.display());
        }
        DumpDecision::Rebuild(_) | DumpDecision::SkipUnusedBootstrap => {
            print_synthetic_step("dump final Emacs executable (GNU temacs --temacs=pdump)");
            let pdump_envs = aot_preload_dump_envs(options, &envs);
            prepare_aot_preload_artifacts(options, &paths)?;
            run_captured_step(
                options,
                &options.repo_root,
                &paths.temacs,
                &dump_producer_args(DumpProducerStage::Final),
                &pdump_envs,
            )?;

            if options.aot_preload.enabled() && !options.dry_run {
                verify_aot_preload_artifacts(&paths)?;
            }
        }
    }

    // GNU top-level Makefile.in makes `lisp' depend on `src', so the general
    // lisp/compile-main pass uses the final dumped src/emacs, not
    // bootstrap-emacs.  This matters for Unicode property users such as
    // sgml-mode and char-fold: charprop.el is generated after pbootstrap, then
    // loaded into the final pdump before the broad Lisp byte-compile pass.
    if !options.no_byte_compile {
        run_compile_main(options, &paths, &envs)?;
    }

    // GNU top-level Makefile.in makes `info` part of `actual-all`, after the
    // editor that exports the Org manuals exists (`misc-info: lisp`).  Each
    // `foo.info` is a file target there: only a manual whose prerequisites
    // changed is compiled again, and `--bootstrap-clean` compiles them all.
    info_manuals::build(
        &options.repo_root,
        &options.runtime_root,
        &paths.final_bin,
        options.dry_run,
        info_selection(options, &bytecode_plan),
    )?;

    // Put the tracked bootstrap autoloads back BEFORE the stamp hashes the
    // tree.  The final dump above ran loadup with loaddefs.el present, so it
    // consumed the generated autoloads; ldefs-boot.el is only the bootstrap
    // fallback, and the tree the stamp describes must be the checkout's.
    if let Some(original) = &tracked_ldefs_boot {
        if restore_tracked_ldefs_boot(original, &ldefs_boot)? {
            print_synthetic_step("restore the tracked lisp/ldefs-boot.el bytes");
            println!(
                "  INFO  the dump loaded the generated loaddefs.el; the tracked bootstrap autoloads are restored before the stamp"
            );
        }
    }

    // The fresh-build stamp attests this binary to the Lisp tree it was built
    // with and records the bootstrap-sensitive input fingerprint (`v2`) so the
    // next default run can stay incremental when those inputs did not move.
    // Written last, after the final dump and the compile-main pass, so both
    // the binary and every .elc are final.
    if !options.dry_run {
        let stamp = finalize_fresh_build_stamp(&paths, &bootstrap_resolution)?;
        println!("  INFO  stamp {}", stamp.display());
    }

    let mode = options.profile.as_name();
    println!(
        concat!(
            "+ xtask fresh-build finished successfully ({mode})\n",
            "  bin      = {bin}\n",
            "  runtime  = {rt}\n",
            "  repo     = {repo}\n",
            "  options  = skip_build={sb} no_byte_compile={nbc} aot_preload={aot} bootstrap_clean={bc}",
        ),
        mode = mode,
        bin = options.bin_dir.display(),
        rt = options.runtime_root.display(),
        repo = options.repo_root.display(),
        sb = options.skip_build,
        nbc = options.no_byte_compile,
        aot = options.aot_preload.enabled(),
        bc = bytecode_plan.is_full_bootstrap_clean(),
    );
    Ok(())
}

// R2-B1: dump-time AOT preload (resolution B). The producer lives ENTIRELY in
// neovm-core and runs INSIDE the neomacs `dump-emacs-portable` builtin (after the
// pdump is written), gated by the env vars below. That process owns the patched
// pdump fingerprint slot + the live obarray, so the emitted `.so` matches the
// runtime by construction; xtask only sets the env + verifies the artifacts.
// (xtask deliberately does NOT link neovm-core — it cannot satisfy the pdump
// fingerprint check, which is why the in-xtask-load approach was abandoned.)

/// Enable the in-neomacs preload producer for the dump process.
pub(crate) const AOT_PRELOAD_ENV: &str = "NEOVM_AOT_PRELOAD";
/// Make the in-neomacs producer LOG candidates + stats without linking/writing.
pub(crate) const AOT_PRELOAD_DRY_RUN_ENV: &str = "NEOVM_AOT_PRELOAD_DRY_RUN";
/// Artifact names the in-neomacs producer writes beside the pdump (must match
/// `aot::PRELOAD_SO_NAME` / `aot::PRELOAD_MANIFEST_NAME` in neovm-core).
pub(crate) const PRELOAD_SO_NAME: &str = "libneomacs-preload.so";
pub(crate) const PRELOAD_MANIFEST_NAME: &str = "libneomacs-preload.manifest";

/// Build the env for the `--temacs=pdump` step: the base `envs` plus
/// `LC_ALL=C` (matching GNU `src/Makefile.in` so `text_quoting_flag` stays
/// false during `loadup` and preloaded `(format-message ...)` values such as
/// `leim-list-header` keep ASCII quotes) and `NEOVM_AOT_PRELOAD=1` when
/// `--aot-preload` (real run). The dry-run gate uses a separate path
/// ([`run_aot_preload_dry_run_gate`]), so this only ever sets the real-build
/// flag.
pub(crate) fn aot_preload_dump_envs(
    options: &FreshBuildOptions,
    base: &[(OsString, OsString)],
) -> Vec<(OsString, OsString)> {
    let mut envs: Vec<(OsString, OsString)> = base
        .iter()
        .filter(|(k, _)| k != "LC_ALL")
        .cloned()
        .collect();
    envs.push((OsString::from("LC_ALL"), OsString::from("C")));
    if options.aot_preload.enabled() {
        envs.push((OsString::from(AOT_PRELOAD_ENV), OsString::from("1")));
    }
    envs
}

/// R2-B1 dry-run gate: run the `--temacs=pdump` dump FOR REAL with the preload
/// producer in DRY-RUN mode, so the in-neomacs builtin logs its AOT candidates +
/// dedup stats without linking/writing. This intentionally executes the dump even
/// under `--dry-run` (the only way to observe the producer enumeration needs a
/// live neomacs process); it is logged explicitly so it is not a silent break of
/// the global `--dry-run` "print, don't run" contract.
pub(crate) fn run_aot_preload_dry_run_gate(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    base_envs: &[(OsString, OsString)],
) -> Result<()> {
    print_synthetic_step(
        "AOT preload DRY-RUN gate: run --temacs=pdump with the in-neomacs producer in \
         dry-run mode (logs candidates + dedup stats, no link/write)",
    );
    println!(
        "  NOTE  --aot-preload --dry-run executes the dump for real (with \
         {AOT_PRELOAD_DRY_RUN_ENV}=1) so the producer can enumerate candidates"
    );
    let mut envs = base_envs.to_vec();
    envs.push((OsString::from(AOT_PRELOAD_ENV), OsString::from("1")));
    envs.push((OsString::from(AOT_PRELOAD_DRY_RUN_ENV), OsString::from("1")));
    // Run directly (NOT through run_command, which would skip under --dry-run).
    let args = dump_producer_args(DumpProducerStage::Final);
    print_command(paths.temacs.as_os_str(), &args);
    if !paths.temacs.exists() {
        return Err(format!(
            "aot-preload dry-run: missing {} (run a full build first, or drop --skip-build)",
            paths.temacs.display()
        )
        .into());
    }
    let mut command = Command::new(&paths.temacs);
    command.current_dir(&options.repo_root).args(&args);
    configure_fresh_build_environment(&mut command, &envs);
    let status = command.status()?;
    if !status.success() {
        return Err(format!(
            "aot-preload dry-run: --temacs=pdump exited with {}",
            status
                .code()
                .map_or_else(|| "signal".to_string(), |c| c.to_string())
        )
        .into());
    }
    Ok(())
}

pub(crate) fn aot_preload_artifact_paths(paths: &PipelinePaths) -> [PathBuf; 2] {
    let dir = paths
        .final_bin
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    [dir.join(PRELOAD_SO_NAME), dir.join(PRELOAD_MANIFEST_NAME)]
}

/// Remove only previous preload files before an enabled real final dump.
///
/// Producer errors leave the pdump usable but are swallowed by neovm-core. Old
/// artifacts must therefore be removed before dumping so verification cannot
/// report success for a producer that failed to regenerate them. A directory at
/// either artifact path fails the build instead of being removed recursively.
pub(crate) fn prepare_aot_preload_artifacts(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    if options.aot_preload.enabled() && !options.dry_run {
        for artifact in aot_preload_artifact_paths(paths) {
            remove_file_if_exists(&artifact)?;
        }
    }
    Ok(())
}

/// Verify the in-neomacs producer emitted regular preload files beside the final
/// pdump. The pdump lives in `bin_dir` next to `neomacs`, so the `.so` + manifest
/// land there too. Runtime fingerprint and ABI validation remain in neovm-core.
pub(crate) fn verify_aot_preload_artifacts(paths: &PipelinePaths) -> Result<()> {
    print_synthetic_step("AOT preload: verify libneomacs-preload.so + manifest");
    for artifact in aot_preload_artifact_paths(paths) {
        if !artifact.is_file() {
            return Err(format!(
                "aot-preload: expected artifact not found: {} (did the in-neomacs producer run? \
                 it is gated by {AOT_PRELOAD_ENV}=1 on the --temacs=pdump dump)",
                artifact.display()
            )
            .into());
        }
        println!("  OK    {}", artifact.display());
    }
    Ok(())
}

pub(crate) fn initial_cargo_build_args(options: &FreshBuildOptions) -> Vec<OsString> {
    let mut cargo_args = vec![
        OsString::from("build"),
        OsString::from("--verbose"),
        OsString::from("-p"),
        OsString::from("neomacs"),
    ];
    let mut features = options
        .production_capabilities
        .cargo_feature_names()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    features.extend(
        options
            .features
            .iter()
            .cloned()
            .map(RequestedCargoFeature::into_raw),
    );
    features.sort();
    features.dedup();
    if !features.is_empty() {
        cargo_args.push(OsString::from("--features"));
        cargo_args.push(OsString::from(features.join(",")));
    }
    options.cargo_jobs.append_to(&mut cargo_args);
    // `--profile release` is accepted by cargo and is equivalent to
    // `--release`, so one uniform flag covers every profile.
    cargo_args.push(OsString::from("--profile"));
    cargo_args.push(OsString::from(options.profile.as_name()));
    cargo_args
}

/// The Linux product declares `video`, so its executable must link GStreamer.
/// Nothing else is shipped, so this is the whole contract.
#[cfg(target_os = "linux")]
pub(crate) fn verify_built_product(_options: &FreshBuildOptions, binary: &Path) -> Result<()> {
    let expected = "LinkedGstreamer";
    // LC_ALL=C: readelf localizes the "Shared library: [...]" tag (e.g.
    // zh_CN prints "共享库"), which would break the English-only grep below
    // even when the binary is correctly linked.
    let output = Command::new("readelf")
        .env("LC_ALL", "C")
        .args([OsStr::new("--dynamic"), binary.as_os_str()])
        .output()
        .map_err(|error| {
            format!(
                "failed to inspect {} for the {expected} product contract: {error}",
                binary.display()
            )
        })?;
    if !output.status.success() {
        return Err(format!(
            "readelf could not inspect {} for the {expected} product contract: {}",
            binary.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    let dynamic = String::from_utf8_lossy(&output.stdout);
    let has_gstreamer = dynamic
        .lines()
        .any(|line| line.contains("Shared library: [libgst"));
    if !has_gstreamer {
        return Err(format!(
            "{} does not satisfy the {expected} product contract (GStreamer linkage present: {has_gstreamer})",
            binary.display()
        )
        .into());
    }
    let has_linked_wpe = dynamic.lines().any(|line| {
        line.contains("Shared library: [libWPE") || line.contains("Shared library: [libwpe")
    });
    if has_linked_wpe {
        return Err(format!(
            "{} must load WPE WebKit at runtime via dlopen instead of linking libWPE*/libwpe* via DT_NEEDED",
            binary.display()
        )
        .into());
    }
    println!(
        "+ verified {expected} product linkage (and zero DT_NEEDED WPE linkage) in {}",
        binary.display()
    );
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn verify_built_product(_options: &FreshBuildOptions, _binary: &Path) -> Result<()> {
    Ok(())
}

pub(crate) fn cargo_build_envs(
    options: &FreshBuildOptions,
    base: &[(OsString, OsString)],
) -> Vec<(OsString, OsString)> {
    let mut envs = base.to_vec();
    envs.push((
        OsString::from("NEOMACS_BUILD_PROFILE"),
        OsString::from(options.profile.as_name()),
    ));
    envs
}

/// Touch the pdump file so its timestamp is newer than all generated
/// .el files.  This matches GNU `make install` semantics: the binary
/// (dump) is always the last artifact, so `byte-compile-refresh-preloaded`
/// never finds stale files and never reloads source during compilation.
pub(crate) fn touch_bootstrap_pdump(
    options: &FreshBuildOptions,
    bootstrap_bin: &Path,
) -> Result<()> {
    let bin_name = bootstrap_bin
        .file_name()
        .unwrap_or(bootstrap_bin.as_os_str())
        .to_string_lossy();
    let parent = bootstrap_bin.parent().unwrap_or(Path::new("."));
    // pdump filenames are {binary}-{64-hex-chars}.pdump
    let prefix = format!("{bin_name}-");
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with(&*prefix) && name_str.ends_with(".pdump") {
            if options.dry_run {
                println!("  would touch: {}", entry.path().display());
            } else {
                #[cfg(unix)]
                {
                    let path = entry.path();
                    let status = std::process::Command::new("touch")
                        .arg("-m")
                        .arg(&path)
                        .status()?;
                    if !status.success() {
                        eprintln!("  WARN  touch {} failed", path.display());
                    }
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn ensure_runtime_inputs(paths: &PipelinePaths) -> Result<()> {
    for required in [
        paths.lisp_root.join("loadup.el"),
        paths.makefile_in.clone(),
        paths.lisp_root.join("emacs-lisp/loaddefs-gen.el"),
        paths.leim_root.join("Makefile.in"),
        paths.admin_charsets_root.join("Makefile.in"),
        paths.admin_grammars_root.join("Makefile.in"),
        paths.admin_unidata_root.join("Makefile.in"),
    ] {
        if !required.exists() {
            return Err(format!("missing required path: {}", required.display()).into());
        }
    }
    Ok(())
}

pub(crate) fn ensure_binaries_exist(paths: &PipelinePaths) -> Result<()> {
    for binary in [&paths.temacs, &paths.bootstrap, &paths.final_bin] {
        if !binary.exists() {
            return Err(format!("missing required path: {}", binary.display()).into());
        }
    }
    Ok(())
}
