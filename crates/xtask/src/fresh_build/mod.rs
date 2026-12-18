//! `cargo xtask fresh-build` pipeline orchestration and domain submodules.

pub(crate) mod bootstrap_inputs;
pub(crate) mod compile;
pub(crate) mod fingerprint;
pub(crate) mod generators;
pub(crate) mod options;
pub(crate) mod plan;
pub(crate) mod production_capabilities;
pub(crate) mod rebuild_check;

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Result;
use crate::fresh_build::compile::makefile_parse::{
    compile_first_args_for_source, compile_first_needs_rebuild, parse_compile_first_sources,
};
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
    remove_primary_loaddefs_for_regeneration, restore_tracked_ldefs_boot,
    run_custom_finder_generation, run_gen_lisp, validate_primary_loaddefs, write_ldefs_boot,
};
use crate::fresh_build::generators::unidata::run_unidata_lisp_generation;
use crate::fresh_build::generators::{UnchangedSourceMtimes, remove_file_if_exists};
use crate::fresh_build::options::{
    AotPreloadMode, FreshBuildOptions, PipelinePaths, RequestedCargoFeature, pipeline_paths,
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

    patch_primary_executable_fingerprint(options, &paths)?;
    copy_executable_role_images(options, &paths)?;

    // macOS: re-sign all role binaries after patching.  Patching the pdump
    // fingerprint modifies the executable image in-place, which invalidates
    // the code signature.  Without a fresh ad-hoc signature the kernel sends
    // SIGKILL when the binary is executed (exit status: signal 9).
    #[cfg(target_os = "macos")]
    {
        for bin in [&paths.temacs, &paths.bootstrap, &paths.final_bin] {
            if bin.exists() {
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

    let mut envs = runtime_envs.to_vec();
    envs.push((
        OsString::from("NEOMACS_RUNTIME_ROOT"),
        options.runtime_root.as_os_str().to_os_string(),
    ));
    let loaddefs_el = paths.lisp_root.join("loaddefs.el");
    let theme_loaddefs_el = paths.lisp_root.join("theme-loaddefs.el");
    let ldefs_boot = paths.lisp_root.join("ldefs-boot.el");

    // Ledger 207.  Every step below that removes a `.elc` is handed this, and
    // can only act on the `Bootstrap` arm -- so "delete bytecode this run will
    // never rebuild" is not a state the pipeline can reach.  On a default run,
    // `resolve_bootstrap_plan` compares the bootstrap-sensitive input
    // fingerprint against the fresh-build stamp beside `paths.final_bin` and
    // promotes `Incremental -> Bootstrap` automatically when inputs drifted or
    // the stamp is missing.
    let (bytecode_plan, bootstrap_resolution) = resolve_bootstrap_plan(options, &paths)?;
    log_bootstrap_plan_decision(options, &bootstrap_resolution.decision);

    // Before ANY generator runs, and before the three `remove_stale_*` steps
    // below destroy what it would be compared against: hash and stamp every
    // `.el` under lisp/, so a file that is regenerated with identical bytes can
    // have its timestamp put back afterwards.  Without this, every fresh-build
    // hands ~30 unchanged grammar and Unicode tables a new mtime, and a
    // `--no-byte-compile` run leaves all of them newer than the `.elc` nobody
    // recompiled -- 2,384 correct refusals in a peer's suite.  Ledger 206.
    let unchanged_source_mtimes = if options.dry_run {
        None
    } else {
        Some(UnchangedSourceMtimes::capture(&paths.lisp_root)?)
    };

    // lisp/ldefs-boot.el is the ONE tracked file this pipeline overwrites: it
    // is the bootstrap fallback `(load "ldefs-boot.el")` used while loaddefs.el
    // does not exist yet, and GNU's comment in loadup.el keeps the tracked copy
    // as the repository's bootstrap autoload snapshot
    // (`admin/update_autogen` refreshes it periodically, not every build).
    // The final dump runs loadup AFTER loaddefs.el exists, so it loads the
    // generated loaddefs.el, not this file; restoring the tracked bytes after
    // the dump cannot change the runtime.  The local build scripts restored
    // this file with `git checkout --` after fresh-build, which would make the
    // fresh-build stamp's manifest stale; the restore belongs here, before the
    // stamp, and needs no `.git` (a remote lane copy has none).
    let tracked_ldefs_boot = if options.dry_run {
        None
    } else {
        fs::read(&ldefs_boot).ok()
    };

    apply_bootstrap_clean_sweep(&bytecode_plan, options, &paths)?;
    // GNU src/Makefile.in makes temacs depend on the generated charset
    // translation tables plus the AWK-generated Unicode helpers needed by
    // early loadup.  These are source artifacts in lisp/international/, but
    // they are intentionally not tracked in Git.
    run_early_international_generation(options, &paths)?;
    // GNU src/Makefile.in runs `make -C ../lisp update-subdirs` before
    // bootstrap-emacs is dumped, so the bootstrap load path sees current
    // generated subdirectory metadata.
    run_update_subdirs(options, &paths)?;

    run_captured_step(
        options,
        &options.repo_root,
        &paths.temacs,
        &dump_producer_args(DumpProducerStage::Bootstrap),
        &envs,
    )?;

    if !options.no_byte_compile {
        // ---------------------------------------------------------------
        // COMPILE_FIRST: byte-compile the compiler infrastructure.
        //
        // GNU lisp/Makefile.in compiles COMPILE_FIRST files ONE AT A TIME,
        // each in a SEPARATE emacs process, in the listed order:
        //   macroexp.elc → cconv.elc → byte-opt.elc → bytecomp.elc
        //   → loaddefs-gen.elc → radix-tree.elc
        //
        // This ordering is critical: each file is compiled with a compiler
        // that already has the previously-compiled .elc files loaded,
        // making each successive compilation faster.  The comment in GNU's
        // Makefile explains: "They're ordered by size, so we use the
        // slowest-compiler on the smallest file and move to larger files
        // as the compiler gets faster."
        //
        // This MUST run before loaddefs generation, because
        // loaddefs-generate--emacs-batch loads bytecomp.el which loads
        // byte-opt.el.  Without compiled .elc files, the pcase macro
        // expansion in byte-opt.el runs as interpreted elisp and hangs.
        // ---------------------------------------------------------------
        let compile_first_sources =
            parse_compile_first_sources(&paths.makefile_in, &paths.lisp_root, options.native_comp)?;
        let compile_first_sources: Vec<PathBuf> = compile_first_sources
            .into_iter()
            .filter(|source| options.dry_run || compile_first_needs_rebuild(source))
            .collect();
        // Compile one file at a time, each in its own bootstrap-neomacs
        // process.  This matches GNU's make suffix rule which runs
        // `$(emacs) -f batch-byte-compile $<` per file.  Each process
        // picks up the .elc files from previous compilations.
        for source in &compile_first_sources {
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

    // GNU src/Makefile.in generates the full Unicode data set with
    // bootstrap-emacs before final dumping and before Lisp files such as
    // ucs-normalize.el are byte-compiled.  On a Bootstrap plan, force
    // regeneration in-place regardless of mtimes so content-drifted unidata
    // inputs or an updated compiler/dumper cannot leave stale unidata outputs.
    run_unidata_lisp_generation(options, &paths, &envs, &bytecode_plan)?;

    // GNU lisp/Makefile.in makes both autoloads and compile-main depend on
    // gen-lisp.  This generates Lisp sources that are intentionally not
    // checked into the Neomacs tree, such as leim-list.el and CEDET parser
    // tables, before autoload scanning and byte compilation see the tree.
    run_gen_lisp(options, &paths, &envs)?;

    // ---------------------------------------------------------------
    // Loaddefs generation: uses the now-compiled .elc files.
    //
    // This mirrors GNU lisp/Makefile.in's `autoloads-force` target:
    // bootstrap-neomacs loads loaddefs-gen.elc and runs loaddefs-generate
    // with GENERATE-FULL non-nil.  The same call writes lisp/loaddefs.el,
    // lisp/theme-loaddefs.el, and secondary loaddefs such as
    // org/org-loaddefs.el and dired-loaddefs.el.
    // ---------------------------------------------------------------
    // GNU lisp/Makefile.in guarantees loaddefs-gen.elc exists here by make
    // dependency ($(lisp)/loaddefs.el depends on $(LOADDEFS_GEN), which the
    // compile rules build first).  A --no-byte-compile Neomacs pipeline
    // deliberately drops that guarantee, so on a pristine source-only tree
    // the .elc is absent; fall back to loading loaddefs-gen.el from source.
    //
    // THE FALLBACK IS NOT FAITHFUL, and the comment here used to say it was
    // ("produces the identical generated loaddefs set (only the scrape itself
    // runs slower)").  Ledger 206 §9.1 measured it dropping `\\{flymake-mode-map}`
    // and `\\{rectangle-mark-mode-map}` from the generated set; ledger 207
    // measured a --no-byte-compile tree's ldefs-boot.el at 1634580 bytes
    // against the full build's 1634631, and ledger 202's refusal named
    // lisp/loaddefs.el stale afterwards because the bytes had genuinely moved.
    // So a --no-byte-compile tree is not a cheap substitute for a full build
    // in any measurement, and this fallback is a way to finish, not a way to
    // get the same answer.  Correcting the claim rather than the fallback:
    // making it faithful means byte-compiling loaddefs-gen.el, which is the
    // one thing the flag exists to skip.
    let loaddefs_gen = {
        let compiled = paths.lisp_root.join("emacs-lisp/loaddefs-gen.elc");
        if compiled.is_file() {
            compiled
        } else {
            paths.lisp_root.join("emacs-lisp/loaddefs-gen.el")
        }
    };
    let loaddefs_dirs = loaddefs_dirs(&paths.lisp_root)?;
    let loaddefs_args = loaddefs_generation_args(&loaddefs_gen, &loaddefs_dirs);
    remove_primary_loaddefs_for_regeneration(
        &bytecode_plan,
        options,
        &paths,
        &loaddefs_el,
        &theme_loaddefs_el,
    )?;
    // GNU's `autoloads-force` removes only the primary `loaddefs.el` here.
    // Secondary loaddefs are also bootstrap inputs: custom autoload macros
    // can require their previous generated definitions while this full scrape
    // loads source files.  In particular, `tramp-compat.el` deliberately
    // requires `tramp-loaddefs` as its autoload-generation guard.  Keep every
    // secondary source and its bytecode loadable until the producer succeeds.
    //
    // A pre-generation filename sweep cannot distinguish a stale output from
    // a required seed.  If obsolete secondary outputs ever need pruning, the
    // generator must first expose a manifest and pruning must consume a
    // successful-generation proof after this command returns.
    run_captured_step(
        options,
        &options.repo_root,
        &paths.bootstrap,
        &loaddefs_args,
        &envs,
    )?;
    remove_loaddefs_outputs_still_recording_a_removed_source(&bytecode_plan, options, &paths)?;

    // GNU's plain `make` does not rebuild the tracked ldefs-boot.el: its rule
    // depends on autoloads-force, and `all` does not request it.  Only when
    // the `Bytecode` domain is invalidated do we refresh the bootstrap snapshot.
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

    // GNU lisp/Makefile.in's top-level `all' target explicitly includes
    // cus-load.el and finder-inf.el because ordinary dependencies do not
    // request them.  They are independent targets, and both generated files
    // mark themselves no-byte-compile, so run them together before the final
    // dump sees the completed generated-source set.
    run_custom_finder_generation(options, &paths, &envs)?;

    // Every generator has now run.  Undo the timestamp on each generated `.el`
    // whose bytes came out identical, BEFORE the byte-compile passes below read
    // those timestamps to decide what to recompile -- so "regenerated" means
    // "changed" again, which is what every mtime consumer here, in GNU's
    // `%.elc: %.el` rule, and in `Fload` already assumes.  Ledger 206.
    if let Some(captured) = &unchanged_source_mtimes {
        let restored = captured.restore_unchanged()?;
        if restored > 0 {
            print_synthetic_step("restore mtimes of regenerated-but-unchanged Lisp sources");
            println!(
                "  INFO  restored {restored} generated .el file{} that were rewritten with identical bytes",
                if restored == 1 { "" } else { "s" }
            );
        }
    }

    // GNU `make install` copies the binary last, so its timestamp is newer
    // than every .el file — `byte-compile-refresh-preloaded` never reloads
    // anything.  Loaddefs generation above wrote generated .el files (e.g.
    // ldefs-boot.el, theme-loaddefs.el) that are now newer than the pdump
    // created by the earlier pbootstrap step.  Touch the pdump to match
    // GNU's invariant: the dump is always the newest file.
    //
    // Without this, bootstrap-neomacs in the preloaded compile step would
    // detect those generated files as "stale" and reload them as source,
    // wasting ~200ms per file on the 3-pass load (full-file read + UTF-8
    // decode + eager macroexpand).
    touch_bootstrap_pdump(options, &paths.bootstrap)?;

    // GNU src/Makefile.in generates src/lisp.mk from loadup.el, then makes
    // the final emacs target depend on that preloaded Lisp set.  That means
    // loadup's libraries are byte-compiled by bootstrap-emacs before the final
    // pdump, while the broad lisp/compile-main pass still runs later.
    if !options.no_byte_compile {
        run_preloaded_lisp_byte_compile(options, &paths, &envs, &bytecode_plan)?;
    }

    // R2-B1 dry-run gate (resolution B): when `--aot-preload --dry-run`, run the
    // dump FOR REAL with `NEOVM_AOT_PRELOAD_DRY_RUN=1` so the in-neomacs producer
    // LOGS its candidates + dedup stats (skipping link/write), then stop. This is
    // the only way to observe the producer enumeration — it needs a live neomacs
    // process — so this combination intentionally executes the dump even under
    // `--dry-run` (logged explicitly below so it is not a silent contract break).
    if options.aot_preload == AotPreloadMode::Explicit && options.dry_run {
        run_aot_preload_dry_run_gate(options, &paths, &envs)?;
        return Ok(());
    }

    print_synthetic_step("dump final Emacs executable (GNU temacs --temacs=pdump)");
    // R2-B1: dump-time AOT preload (resolution B). The preload `.so` is built
    // INSIDE the neomacs dump process — `dump-emacs-portable`, after the pdump is
    // written, gated by `NEOVM_AOT_PRELOAD`. That process owns the patched
    // fingerprint slot + the live obarray (the #A eq-identity source), so the
    // emitted `.so`'s content-hashes + the manifest fingerprint match the runtime
    // by construction (xtask cannot satisfy the pdump fingerprint check itself).
    // xtask only sets the env here + verifies the artifacts afterward.
    let pdump_envs = aot_preload_dump_envs(options, &envs);
    prepare_aot_preload_artifacts(options, &paths)?;
    run_captured_step(
        options,
        &options.repo_root,
        &paths.temacs,
        &dump_producer_args(DumpProducerStage::Final),
        &pdump_envs,
    )?;

    // Verify the in-neomacs producer actually emitted the artifacts (real run).
    if options.aot_preload.enabled() && !options.dry_run {
        verify_aot_preload_artifacts(&paths)?;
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
/// `NEOVM_AOT_PRELOAD=1` when `--aot-preload` (real run). The dry-run gate uses a
/// separate path ([`run_aot_preload_dry_run_gate`]), so this only ever sets the
/// real-build flag.
pub(crate) fn aot_preload_dump_envs(
    options: &FreshBuildOptions,
    base: &[(OsString, OsString)],
) -> Vec<(OsString, OsString)> {
    let mut envs = base.to_vec();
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
    println!(
        "+ verified {expected} product linkage in {}",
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
