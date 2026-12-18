#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use std::ffi::OsString;
use std::fs;

use super::support::*;
use crate::*;

#[test]
fn check_reports_bootstrap_needed_when_stamp_missing_or_xtask_input_drifts() {
    let (root, lisp) = check_fixture("COMPILE_FIRST =\nMAIN_FIRST =\n");
    write_fresh_elc(&lisp.join("loadup.el"));
    let xtask_src = root.join("crates/xtask/src/main.rs");
    fs::create_dir_all(xtask_src.parent().unwrap()).unwrap();
    fs::write(&xtask_src, "// generator v1\n").unwrap();

    let options = check_options(&root);
    // Missing stamp on an otherwise fresh Lisp tree must report work needed
    // because a default fresh-build will auto-escalate to bootstrap-clean.
    let missing_report = crate::rebuild_check::check(&options).unwrap();
    assert!(
        missing_report.has_work(),
        "missing fresh-build stamp must report bootstrap work needed"
    );
    assert!(missing_report.bootstrap_needed());
    assert!(matches!(
        missing_report.bootstrap_drift,
        bootstrap_inputs::BootstrapInputDrift::StampMissing { .. }
    ));

    // Once stamped, --check settles to up-to-date.
    write_matching_bootstrap_stamp(&options);
    let clean_report = crate::rebuild_check::check(&options).unwrap();
    assert!(!clean_report.has_work(), "{clean_report:?}");
    assert!(!clean_report.bootstrap_needed());

    // Mutate a bootstrap-sensitive Rust input -> --check reports bootstrap
    // needed and names the drifted path.
    fs::write(&xtask_src, "// generator v2\n").unwrap();
    let drifted_report = crate::rebuild_check::check(&options).unwrap();
    assert!(drifted_report.has_work());
    assert!(drifted_report.bootstrap_needed());
    assert_eq!(
        drifted_report.bootstrap_drift.changed_paths(),
        &["crates/xtask/src/main.rs".to_string()]
    );
    let summary = drifted_report
        .bootstrap_drift
        .drift_summary(&root)
        .expect("drift summary");
    assert!(
        summary.contains("inputs drifted") && summary.contains("crates/xtask/src/main.rs"),
        "{summary}"
    );

    // Explicit --incremental --check reflects the opt-out (does not report
    // bootstrap work when Lisp artifacts themselves are fresh).
    let inc_check_options = FreshBuildOptions::parse_with_env(
        root.path().to_path_buf(),
        ["--check", "--incremental"].into_iter().map(OsString::from),
        ParseEnv::default(),
    )
    .unwrap();
    let opt_out_report = crate::rebuild_check::check(&inc_check_options).unwrap();
    assert!(!opt_out_report.bootstrap_needed());
    assert!(!opt_out_report.has_work(), "{opt_out_report:?}");
}

/// TDD case (1): changing any bootstrap-sensitive Rust or reference input on
/// an incremental tree invalidates ONLY the exact domain(s) governed by that
/// input class (never nuking unrelated generated trees like Unidata, LEIM,
/// semantic grammars, or Info manuals), and updates the stamp so the next run
/// settles back to pure incremental.
#[test]
fn default_fresh_build_auto_escalates_on_bootstrap_sensitive_input_drift_and_settles() {
    use bootstrap_inputs::{InvalidationDomain, InvalidationSet};

    let (root, lisp, options, paths) = bootstrap_escalation_fixture();

    for (rel, updated, expected_domains) in [
        (
            "crates/xtask/src/main.rs",
            "// xtask generator v2\n",
            InvalidationSet::ALL,
        ),
        (
            "crates/neovm-core/build.rs",
            "// neovm-core build.rs v2\n",
            InvalidationSet::ALL,
        ),
        (
            "crates/neovm-eval/src/emacs_core/runtime/pdump/mod.rs",
            "// pdump v2\n",
            InvalidationSet::singleton(InvalidationDomain::Bytecode),
        ),
        (
            "crates/neovm-eval/src/upper_subrs.generated.rs",
            "// upper subrs v2\n",
            InvalidationSet::singleton(InvalidationDomain::Bytecode),
        ),
        (
            "leim/leim-ext.el",
            ";; leim ext v2\n",
            InvalidationSet::singleton(InvalidationDomain::Leim),
        ),
        (
            "admin/grammars/c.by",
            ";; c.by v2\n",
            InvalidationSet::singleton(InvalidationDomain::SemanticGrammars),
        ),
        (
            "lisp/cus-dep.el",
            ";; cus-dep v2\n",
            InvalidationSet::singleton(InvalidationDomain::CustomFinder),
        ),
    ] {
        // Restore generated artifacts before each sub-case so we prove the
        // sweep removes ONLY the affected domain's artifacts and leaves
        // unrelated generated domains intact.
        write_fresh_elc(&lisp.join("leaf.el"));
        fs::write(lisp.join("cus-load.el"), ";; generated custom\n").unwrap();
        fs::write(lisp.join("leim/quail/Punct.el"), ";; generated leim\n").unwrap();
        fs::write(
            lisp.join("cedet/semantic/bovine/c-by.el"),
            ";; generated semantic\n",
        )
        .unwrap();

        fs::write(root.join(rel), updated).unwrap();

        let (plan, resolution) = resolve_bootstrap_plan(&options, &paths).unwrap();
        assert_eq!(
            plan.invalidated_domains(),
            expected_domains,
            "editing {rel} must invalidate exactly {expected_domains}, got {}",
            plan.invalidated_domains()
        );
        match &resolution.decision {
            BootstrapPlanDecision::AutoEscalatedBootstrapClean(drift) => {
                assert_eq!(drift.changed_paths(), &[rel.to_string()]);
                let reason = drift.escalation_reason(&root).unwrap();
                assert!(
                    reason.contains(rel) && reason.contains("changed since last stamp"),
                    "{reason}"
                );
            }
            other => panic!("expected AutoEscalatedBootstrapClean for {rel}, got {other:?}"),
        }

        // Domain-scoped sweep removes ONLY the invalidated domain's outputs.
        apply_bootstrap_clean_sweep(&plan, &options, &paths).unwrap();
        assert_eq!(
            !lisp.join("leaf.elc").exists(),
            expected_domains.contains(InvalidationDomain::Bytecode),
            "leaf.elc deletion must match Bytecode invalidation ({rel})"
        );
        assert_eq!(
            !lisp.join("cus-load.el").exists(),
            expected_domains.contains(InvalidationDomain::CustomFinder),
            "cus-load.el deletion must match CustomFinder invalidation ({rel})"
        );
        assert_eq!(
            !lisp.join("leim/quail/Punct.el").exists(),
            expected_domains.contains(InvalidationDomain::Leim),
            "LEIM deletion must match Leim invalidation ({rel})"
        );
        assert_eq!(
            !lisp.join("cedet/semantic/bovine/c-by.el").exists(),
            expected_domains.contains(InvalidationDomain::SemanticGrammars),
            "semantic grammar deletion must match SemanticGrammars invalidation ({rel})"
        );

        // Writing the final stamp updates the recorded fingerprint so a
        // subsequent default run settles back to pure Incremental.
        finalize_fresh_build_stamp(&paths, &resolution).unwrap();
        let (next_plan, next_resolution) = resolve_bootstrap_plan(&options, &paths).unwrap();
        assert!(
            !next_plan.has_forced_invalidation(),
            "after stamp update, the next default run must settle back to Incremental ({rel})"
        );
        assert_eq!(
            next_resolution.decision,
            BootstrapPlanDecision::IncrementalClean
        );
    }
}

/// TDD case (2): a pure leaf `lisp/*.el` edit does NOT escalate to Bootstrap
/// (stays Incremental and keeps unrelated `.elc` and generated sources intact),
/// and build-generated outputs inside `admin/unidata/` do not cause false drift.
#[test]
fn pure_leaf_lisp_edit_and_unidata_outputs_do_not_escalate() {
    let (root, lisp, options, paths) = bootstrap_escalation_fixture();

    // Mutate a leaf Lisp source (and create build-generated outputs inside
    // admin/unidata that fresh-build itself writes during a run).
    write_file_newer_than(
        &lisp.join("leaf.el"),
        "(provide 'leaf) ;; edited",
        &lisp.join("leaf.elc"),
    );
    fs::write(root.join("admin/unidata/unidata.txt"), "generated\n").unwrap();
    fs::write(root.join("admin/unidata/unidata-gen.elc"), ";ELC\n").unwrap();

    let (plan, resolution) = resolve_bootstrap_plan(&options, &paths).unwrap();
    assert!(
        !plan.has_forced_invalidation(),
        "a leaf lisp/*.el edit must stay Incremental"
    );
    assert_eq!(resolution.decision, BootstrapPlanDecision::IncrementalClean);

    // Incremental sweep leaves existing .elc and generated sources untouched.
    apply_bootstrap_clean_sweep(&plan, &options, &paths).unwrap();
    assert!(lisp.join("loadup.elc").is_file());
    assert!(lisp.join("cus-load.el").is_file());
    assert!(lisp.join("leim/quail/Punct.el").is_file());

    // --check agrees: no bootstrap needed, only leaf.el needs byte-compilation.
    let report = crate::rebuild_check::check(&check_options(&root)).unwrap();
    assert!(!report.bootstrap_needed());
    assert_eq!(report.compile_main.files, vec![lisp.join("leaf.el")]);
}

/// TDD case (3): a missing stamp or an unreadable (legacy/unknown-header) stamp
/// escalates once to full bootstrap and then settles back to Incremental once a
/// valid stamp is written.
#[test]
fn missing_or_legacy_stamp_escalates_once_then_settles() {
    let (_root, lisp, options, paths) = bootstrap_escalation_fixture();

    // Case 3a: stamp missing.
    fs::remove_file(neomacs_test_env::fresh_build_stamp::stamp_path(
        &paths.final_bin,
    ))
    .unwrap();
    let (plan, resolution) = resolve_bootstrap_plan(&options, &paths).unwrap();
    assert!(plan.is_full_bootstrap_clean());
    assert!(matches!(
        resolution.decision,
        BootstrapPlanDecision::AutoEscalatedBootstrapClean(
            bootstrap_inputs::BootstrapInputDrift::StampMissing { .. }
        )
    ));
    apply_bootstrap_clean_sweep(&plan, &options, &paths).unwrap();
    assert!(!lisp.join("leaf.elc").exists());

    finalize_fresh_build_stamp(&paths, &resolution).unwrap();
    let (settled_plan, settled_res) = resolve_bootstrap_plan(&options, &paths).unwrap();
    assert!(!settled_plan.has_forced_invalidation());
    assert_eq!(
        settled_res.decision,
        BootstrapPlanDecision::IncrementalClean
    );

    // Case 3b: a legacy/unknown stamp header is unreadable, so it escalates.
    fs::write(
        neomacs_test_env::fresh_build_stamp::stamp_path(&paths.final_bin),
        "NEOMACS-FRESH-BUILD-STAMP v1\nbinary_sha256 00\nlisp_manifest_sha256 00\nlisp_files 0\n",
    )
    .unwrap();
    let (v1_plan, v1_res) = resolve_bootstrap_plan(&options, &paths).unwrap();
    assert!(v1_plan.is_full_bootstrap_clean());
    assert!(matches!(
        v1_res.decision,
        BootstrapPlanDecision::AutoEscalatedBootstrapClean(
            bootstrap_inputs::BootstrapInputDrift::StampUnreadable { .. }
        )
    ));
    finalize_fresh_build_stamp(&paths, &v1_res).unwrap();
    let (settled_plan, settled_res) = resolve_bootstrap_plan(&options, &paths).unwrap();
    assert!(!settled_plan.has_forced_invalidation());
    assert_eq!(
        settled_res.decision,
        BootstrapPlanDecision::IncrementalClean
    );
}

/// Explicit `--incremental` opts out of auto-escalation when bootstrap inputs
/// drifted, keeps existing outputs, and preserves the prior stamp fingerprint
/// so the next default run still sees the un-bootstrapped drift.
#[test]
fn explicit_incremental_honors_opt_out_without_clearing_drift() {
    let (root, lisp, auto_options, paths) = bootstrap_escalation_fixture();
    let inc_options = FreshBuildOptions::parse_with_env(
        root.path().to_path_buf(),
        ["--release", "--incremental"]
            .into_iter()
            .map(OsString::from),
        ParseEnv::default(),
    )
    .unwrap();

    fs::write(root.join("crates/xtask/src/main.rs"), "// drifted\n").unwrap();

    let (plan, resolution) = resolve_bootstrap_plan(&inc_options, &paths).unwrap();
    assert!(
        !plan.has_forced_invalidation(),
        "--incremental must honor explicit opt-out"
    );
    assert!(matches!(
        resolution.decision,
        BootstrapPlanDecision::ExplicitIncrementalOptOut(
            bootstrap_inputs::BootstrapInputDrift::InputsChanged { .. }
        )
    ));
    apply_bootstrap_clean_sweep(&plan, &inc_options, &paths).unwrap();
    assert!(
        lisp.join("leaf.elc").is_file(),
        "--incremental opt-out must keep existing bytecode"
    );

    // Finalizing the stamp after an opt-out must preserve the old bootstrap
    // fingerprint so the next default run still escalates.
    finalize_fresh_build_stamp(&paths, &resolution).unwrap();
    let (next_auto_plan, next_auto_res) = resolve_bootstrap_plan(&auto_options, &paths).unwrap();
    assert!(
        next_auto_plan.is_full_bootstrap_clean(),
        "an --incremental opt-out must not silently mark drifted bootstrap inputs clean"
    );
    assert!(matches!(
        next_auto_res.decision,
        BootstrapPlanDecision::AutoEscalatedBootstrapClean(
            bootstrap_inputs::BootstrapInputDrift::InputsChanged { .. }
        )
    ));
}

/// r3 Finding #1 (RED before fix): editing a COMPILE_FIRST byte-compiler file
/// declared in lisp/Makefile.in must invalidate `Bytecode` (without forcing
/// unrelated domains like `Unidata`) and report work needed in --check.
#[test]
fn compile_first_byte_compiler_edit_auto_escalates() {
    use bootstrap_inputs::{InvalidationDomain, InvalidationSet};

    let (root, lisp) = check_fixture(
        "COMPILE_FIRST = $(lisp)/emacs-lisp/macroexp.elc \\\n\
         \t$(lisp)/emacs-lisp/bytecomp.elc\n\
         MAIN_FIRST =\n",
    );
    fs::create_dir_all(lisp.join("emacs-lisp")).unwrap();
    write_fresh_elc(&lisp.join("loadup.el"));
    for name in ["emacs-lisp/macroexp.el", "emacs-lisp/bytecomp.el"] {
        fs::write(lisp.join(name), ";; compiler v1\n").unwrap();
        write_fresh_elc(&lisp.join(name));
    }
    let options = FreshBuildOptions::parse_with_env(
        root.path().to_path_buf(),
        ["--release"].into_iter().map(OsString::from),
        ParseEnv::default(),
    )
    .unwrap();
    let paths = pipeline_paths(&options);
    write_matching_bootstrap_stamp(&options);

    fs::write(lisp.join("emacs-lisp/bytecomp.el"), ";; compiler v2\n").unwrap();

    let (plan, resolution) = resolve_bootstrap_plan(&options, &paths).unwrap();
    assert_eq!(
        plan.invalidated_domains(),
        InvalidationSet::singleton(InvalidationDomain::Bytecode),
        "editing COMPILE_FIRST bytecomp.el must invalidate Bytecode without forcing Unidata/LEIM/Info"
    );
    assert_eq!(
        match &resolution.decision {
            BootstrapPlanDecision::AutoEscalatedBootstrapClean(drift) => drift.changed_paths(),
            other => panic!("expected AutoEscalatedBootstrapClean, got {other:?}"),
        },
        &["lisp/emacs-lisp/bytecomp.el".to_string()]
    );
    let report = crate::rebuild_check::check(&check_options(&root)).unwrap();
    assert!(report.bootstrap_needed());
    assert!(report.has_work());
}

/// r3 Finding #2 (RED before fix): editing crates/xtask/compile-deps.el or
/// crates/xtask/Cargo.toml must auto-escalate default fresh-build to full
/// bootstrap (`InvalidationSet::ALL`).
#[test]
fn xtask_compile_deps_el_and_cargo_toml_edits_auto_escalate() {
    let (root, _lisp, options, paths) = bootstrap_escalation_fixture();
    fs::write(root.join("crates/xtask/compile-deps.el"), ";; deps v1\n").unwrap();
    fs::write(
        root.join("crates/xtask/Cargo.toml"),
        "[package]\nname = \"xtask\"\n",
    )
    .unwrap();
    write_matching_bootstrap_stamp(&options);

    for (rel, updated) in [
        ("crates/xtask/compile-deps.el", ";; deps v2\n"),
        (
            "crates/xtask/Cargo.toml",
            "[package]\nname = \"xtask\"\nversion = \"0.0.22\"\n",
        ),
    ] {
        fs::write(root.join(rel), updated).unwrap();
        let (plan, resolution) = resolve_bootstrap_plan(&options, &paths).unwrap();
        assert!(
            plan.is_full_bootstrap_clean(),
            "editing {rel} must auto-escalate to full Bootstrap"
        );
        match &resolution.decision {
            BootstrapPlanDecision::AutoEscalatedBootstrapClean(drift) => {
                assert_eq!(drift.changed_paths(), &[rel.to_string()]);
            }
            other => panic!("expected AutoEscalatedBootstrapClean for {rel}, got {other:?}"),
        }
        let report = crate::rebuild_check::check(&check_options(&root)).unwrap();
        assert!(report.bootstrap_needed(), "--check must report {rel} drift");
        finalize_fresh_build_stamp(&paths, &resolution).unwrap();
    }
}

/// r3 Findings #3, #5, and Item 8: direct Lisp generator modules, outer
/// dump-path Rust sources, and non-generated preloaded core Lisp files must
/// invalidate their exact domain, while generated preloaded outputs never
/// trigger self-drift.
#[test]
fn direct_lisp_generators_outer_dump_sources_and_preloaded_macros_auto_escalate() {
    use bootstrap_inputs::{InvalidationDomain, InvalidationSet};

    let (root, lisp, options, paths) = bootstrap_escalation_fixture();
    fs::write(
        lisp.join("loadup.el"),
        "(load \"subr\")\n(load \"international/cp51932\")\n(load \"international/charprop\")\n",
    )
    .unwrap();
    write_fresh_elc(&lisp.join("loadup.el"));

    let watched = [
        (
            "lisp/cedet/semantic/grammar.el",
            ";; semantic grammar v1\n",
            InvalidationSet::singleton(InvalidationDomain::SemanticGrammars),
        ),
        (
            "lisp/cedet/semantic/grm-wy-boot.el",
            ";; grm-wy-boot v1\n",
            InvalidationSet::singleton(InvalidationDomain::SemanticGrammars),
        ),
        (
            "lisp/emacs-lisp/generate-lisp-file.el",
            ";; gen v1\n",
            InvalidationSet::singleton(InvalidationDomain::Bytecode),
        ),
        (
            "lisp/emacs-lisp/lisp-mnt.el",
            ";; lisp-mnt v1\n",
            InvalidationSet::singleton(InvalidationDomain::Bytecode),
        ),
        (
            "lisp/international/emoji.el",
            ";; emoji v1\n",
            InvalidationSet::singleton(InvalidationDomain::Unidata),
        ),
        (
            "lisp/subr.el",
            ";; subr v1\n",
            InvalidationSet::singleton(InvalidationDomain::Bytecode),
        ),
        (
            "lisp/emacs-lisp/cl-macs.el",
            ";; cl-macs v1\n",
            InvalidationSet::singleton(InvalidationDomain::Bytecode),
        ),
        (
            "lisp/emacs-lisp/rx.el",
            ";; rx v1\n",
            InvalidationSet::singleton(InvalidationDomain::Bytecode),
        ),
        (
            "crates/neovm-core/src/emacs_core/commands/system_entries/mod.rs",
            "// dump-emacs-portable v1\n",
            InvalidationSet::singleton(InvalidationDomain::Bytecode),
        ),
        (
            "crates/neovm-eval/src/emacs_core/runtime/jit/aot.rs",
            "// aot preload v1\n",
            InvalidationSet::singleton(InvalidationDomain::Bytecode),
        ),
    ];
    for (rel, content, _) in watched {
        let full = root.join(rel);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(&full, content).unwrap();
    }
    write_matching_bootstrap_stamp(&options);

    // Generated outputs named in loadup.el must NOT cause self-drift when
    // created or rewritten during a build.
    fs::create_dir_all(lisp.join("international")).unwrap();
    fs::write(lisp.join("loaddefs.el"), ";; generated loaddefs\n").unwrap();
    fs::write(lisp.join("international/cp51932.el"), ";; gen cp51932\n").unwrap();
    fs::write(lisp.join("international/charprop.el"), ";; gen charprop\n").unwrap();
    let (plan, res) = resolve_bootstrap_plan(&options, &paths).unwrap();
    assert!(
        !plan.has_forced_invalidation(),
        "generated preloaded outputs must not cause self-drift: {:?}",
        res.decision
    );

    for (rel, initial, expected_domains) in watched {
        fs::write(root.join(rel), format!("{initial};; edited\n")).unwrap();
        let (plan, resolution) = resolve_bootstrap_plan(&options, &paths).unwrap();
        assert_eq!(
            plan.invalidated_domains(),
            expected_domains,
            "editing {rel} must invalidate {expected_domains}"
        );
        match &resolution.decision {
            BootstrapPlanDecision::AutoEscalatedBootstrapClean(drift) => {
                assert_eq!(drift.changed_paths(), &[rel.to_string()]);
            }
            other => panic!("expected AutoEscalatedBootstrapClean for {rel}, got {other:?}"),
        }
        finalize_fresh_build_stamp(&paths, &resolution).unwrap();
    }
}

/// r3 Finding #4 (RED before fix): an escalated or explicit Bootstrap plan
/// must force `admin/unidata/` regeneration (unidata.txt, unidata-gen.elc,
/// uni-*.el, charprop.el, and extra unidata files) even when all existing
/// outputs have newer mtimes than the inputs (e.g. after git checkout/revert
/// or rsync -a).
#[cfg(unix)]
#[test]
fn bootstrap_plan_forces_unidata_regeneration_even_when_outputs_are_newer() {
    use std::os::unix::fs::PermissionsExt;

    let (root, lisp, options, paths) = bootstrap_escalation_fixture();
    let admin = root.join("admin/unidata");
    let intl = lisp.join("international");
    fs::create_dir_all(&admin).unwrap();
    fs::create_dir_all(&intl).unwrap();

    // Minimal unidata-gen.el declaring one uni-name.el target (must start its
    // own line to match unidata_generated_lisp_file_names_from_str).
    fs::write(
        admin.join("unidata-gen.el"),
        "(defconst unidata-gen-table\n  '(\n    (\"uni-name.el\" name)\n    (\"uni-category.el\" category)))\n",
    )
    .unwrap();
    for input in [
        "UnicodeData.txt",
        "BidiMirroring.txt",
        "BidiBrackets.txt",
        "emoji-test.txt",
        "Scripts.txt",
        "ScriptExtensions.txt",
        "PropertyValueAliases.txt",
        "confusables.txt",
        "IdnaMappingTable.txt",
    ] {
        fs::write(admin.join(input), format!("input {input}\n")).unwrap();
    }
    fs::write(intl.join("emoji.el"), ";; emoji\n").unwrap();

    // Create ALL outputs with timestamps strictly NEWER than every input so
    // an mtime-only check considers every unidata output up to date.
    let sentinel_input = admin.join("IdnaMappingTable.txt");
    write_file_newer_than(
        &admin.join("unidata.txt"),
        "STALE_UNIDATA_TXT",
        &sentinel_input,
    );
    write_file_newer_than(&admin.join("unidata-gen.elc"), "STALE_ELC", &sentinel_input);
    for out in [
        "uni-name.el",
        "uni-category.el",
        "charprop.el",
        "emoji-labels.el",
        "uni-scripts.el",
        "uni-confusable.el",
        "idna-mapping.el",
    ] {
        write_file_newer_than(&intl.join(out), ";; stale", &sentinel_input);
    }

    // Install a stub bootstrap-neomacs that logs invocations and writes
    // markers to outputs.
    let log_file = root.join("bootstrap-calls.log");
    fs::create_dir_all(paths.bootstrap.parent().unwrap()).unwrap();
    fs::write(
        &paths.bootstrap,
        format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> \"{}\"\n\
             case \"$*\" in\n\
               *batch-byte-compile*) printf 'RECOMPILED_ELC\\n' > \"{}/unidata-gen.elc\" ;;\n\
               *unidata-gen-file*) printf ';; fresh unifile\\n' > \"${{10}}\" ;;\n\
               *unidata-gen-charprop*) printf ';; fresh charprop\\n' > \"${{10}}\" ;;\n\
               *emoji--generate-file*) printf ';; fresh emoji\\n' > \"$8\" ;;\n\
               *unidata-gen-scripts*) printf ';; fresh scripts\\n' > \"${{10}}\" ;;\n\
               *unidata-gen-confusable*) printf ';; fresh confusable\\n' > \"${{10}}\" ;;\n\
               *unidata-gen-idna-mapping*) printf ';; fresh idna\\n' > \"${{10}}\" ;;\n\
             esac\n\
             exit 0\n",
            log_file.display(),
            admin.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&paths.bootstrap, fs::Permissions::from_mode(0o755)).unwrap();

    // Force-bootstrap run must regenerate ALL unidata artifacts despite
    // outputs having newer mtimes than every input.
    let force_opts = FreshBuildOptions {
        bootstrap_clean_mode: BootstrapCleanMode::ForceBootstrapClean,
        ..options.clone()
    };
    let (bootstrap_plan, _) =
        BytecodePlan::resolve(&force_opts, bootstrap_inputs::BootstrapInputDrift::Clean);
    run_unidata_lisp_generation(&force_opts, &paths, &[], &bootstrap_plan).unwrap();

    let unidata_txt = fs::read_to_string(admin.join("unidata.txt")).unwrap();
    assert!(
        !unidata_txt.contains("STALE_UNIDATA_TXT"),
        "Bootstrap must regenerate admin/unidata/unidata.txt regardless of mtime"
    );
    assert_eq!(
        fs::read_to_string(admin.join("unidata-gen.elc")).unwrap(),
        "RECOMPILED_ELC\n",
        "Bootstrap must recompile admin/unidata/unidata-gen.elc regardless of mtime"
    );
    assert_eq!(
        fs::read_to_string(intl.join("uni-name.el")).unwrap(),
        ";; fresh unifile\n",
        "Bootstrap must overwrite stale uni-name.el regardless of mtime"
    );
    assert_eq!(
        fs::read_to_string(intl.join("charprop.el")).unwrap(),
        ";; fresh charprop\n",
        "Bootstrap must overwrite stale charprop.el regardless of mtime"
    );
    let calls = fs::read_to_string(&log_file).unwrap_or_default();
    for expected in [
        "batch-byte-compile",
        "unidata-gen-file",
        "unidata-gen-charprop",
        "emoji--generate-file",
        "unidata-gen-scripts",
        "unidata-gen-confusable",
        "unidata-gen-idna-mapping",
    ] {
        assert!(
            calls.contains(expected),
            "Bootstrap must invoke {expected} even when outputs are newer:\n{calls}"
        );
    }

    // Conversely, Incremental (or a Bytecode-only drift like pdump/subr.el)
    // with newer outputs must NOT re-run unidata.
    fs::remove_file(&log_file).unwrap();
    let (inc_plan, _) =
        BytecodePlan::resolve(&options, bootstrap_inputs::BootstrapInputDrift::Clean);
    run_unidata_lisp_generation(&options, &paths, &[], &inc_plan).unwrap();
    assert!(
        !log_file.exists(),
        "Incremental must skip up-to-date unidata outputs"
    );

    let bytecode_only_plan =
        BytecodePlan::scoped_for_test(bootstrap_inputs::InvalidationSet::singleton(
            bootstrap_inputs::InvalidationDomain::Bytecode,
        ));
    run_unidata_lisp_generation(&options, &paths, &[], &bytecode_only_plan).unwrap();
    assert!(
        !log_file.exists(),
        "Bytecode-only invalidation (e.g. pdump/compiler edit) must NOT regenerate up-to-date unidata outputs"
    );
}

/// Additional hardening: a corrupted/unreadable stamp auto-escalates and
/// `--no-byte-compile` never clears un-bootstrapped input drift.
#[test]
fn corrupted_stamp_auto_escalates_and_no_byte_compile_preserves_prior_fingerprint() {
    let (root, _lisp, options, paths) = bootstrap_escalation_fixture();

    // 1. Corrupt the stamp -> Auto must escalate with StampUnreadable.
    let stamp = neomacs_test_env::fresh_build_stamp::stamp_path(&paths.final_bin);
    fs::write(&stamp, "NEOMACS-FRESH-BUILD-STAMP v2\nbroken\n").unwrap();
    let (plan, resolution) = resolve_bootstrap_plan(&options, &paths).unwrap();
    assert!(plan.is_full_bootstrap_clean());
    assert!(matches!(
        resolution.decision,
        BootstrapPlanDecision::AutoEscalatedBootstrapClean(
            bootstrap_inputs::BootstrapInputDrift::StampUnreadable { .. }
        )
    ));
    finalize_fresh_build_stamp(&paths, &resolution).unwrap();

    // 2. Drift a bootstrap-sensitive input, then run --no-byte-compile ->
    // stays KeepExisting and preserves the prior stamp fingerprint so a
    // subsequent default run still detects the drift and escalates.
    fs::write(root.join("crates/xtask/src/main.rs"), "// drifted again\n").unwrap();
    let nbc_options = FreshBuildOptions::parse_with_env(
        root.path().to_path_buf(),
        ["--release", "--no-byte-compile"]
            .into_iter()
            .map(OsString::from),
        ParseEnv::default(),
    )
    .unwrap();
    let (nbc_plan, nbc_res) = resolve_bootstrap_plan(&nbc_options, &paths).unwrap();
    assert!(!nbc_plan.has_forced_invalidation());
    assert_eq!(nbc_res.decision, BootstrapPlanDecision::KeepExisting);
    finalize_fresh_build_stamp(&paths, &nbc_res).unwrap();

    let (after_plan, after_res) = resolve_bootstrap_plan(&options, &paths).unwrap();
    assert!(
        after_plan.is_full_bootstrap_clean(),
        "--no-byte-compile must not silently clear un-bootstrapped input drift"
    );
    assert!(matches!(
        after_res.decision,
        BootstrapPlanDecision::AutoEscalatedBootstrapClean(
            bootstrap_inputs::BootstrapInputDrift::InputsChanged { .. }
        )
    ));
}

/// r4 Item 8: the entire `lisp/emacs-lisp/` compiler/macro tree, semantic
/// grammar drivers, and `crates/neovm-core/build_support/` must invalidate
/// their exact respective domains, while generated outputs inside
/// `lisp/emacs-lisp/` never cause self-drift.
#[test]
fn emacs_lisp_macro_tree_semantic_drivers_and_build_support_auto_escalate() {
    use bootstrap_inputs::{InvalidationDomain, InvalidationSet};

    let (root, lisp, options, paths) = bootstrap_escalation_fixture();

    let watched = [
        (
            "lisp/emacs-lisp/pcase.el",
            ";; pcase v1\n",
            InvalidationSet::singleton(InvalidationDomain::Bytecode),
        ),
        (
            "lisp/emacs-lisp/gv.el",
            ";; gv v1\n",
            InvalidationSet::singleton(InvalidationDomain::Bytecode),
        ),
        (
            "lisp/emacs-lisp/subr-x.el",
            ";; subr-x v1\n",
            InvalidationSet::singleton(InvalidationDomain::Bytecode),
        ),
        (
            "lisp/emacs-lisp/cl-lib.el",
            ";; cl-lib v1\n",
            InvalidationSet::singleton(InvalidationDomain::Bytecode),
        ),
        (
            "lisp/emacs-lisp/inline.el",
            ";; inline v1\n",
            InvalidationSet::singleton(InvalidationDomain::Bytecode),
        ),
        (
            "lisp/cedet/semantic/bovine/grammar.el",
            ";; bovine v1\n",
            InvalidationSet::singleton(InvalidationDomain::SemanticGrammars),
        ),
        (
            "lisp/cedet/semantic/wisent/grammar.el",
            ";; wisent v1\n",
            InvalidationSet::singleton(InvalidationDomain::SemanticGrammars),
        ),
        (
            "crates/neovm-core/build_support/generated_lisp.rs",
            "// generated_lisp v1\n",
            InvalidationSet::ALL,
        ),
    ];
    for (rel, content, _) in watched {
        let full = root.join(rel);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(&full, content).unwrap();
    }
    write_matching_bootstrap_stamp(&options);

    // Generated outputs inside lisp/emacs-lisp/ must NOT cause self-drift.
    fs::write(lisp.join("emacs-lisp/cl-loaddefs.el"), ";; generated\n").unwrap();
    fs::write(lisp.join("emacs-lisp/subdirs.el"), ";; generated\n").unwrap();
    fs::write(lisp.join("emacs-lisp/pcase.elc"), ";ELC\n").unwrap();
    let (clean_plan, clean_res) = resolve_bootstrap_plan(&options, &paths).unwrap();
    assert!(
        !clean_plan.has_forced_invalidation(),
        "generated files under lisp/emacs-lisp/ must not trigger self-drift: {:?}",
        clean_res.decision
    );

    for (rel, initial, expected_domains) in watched {
        fs::write(root.join(rel), format!("{initial};; edited\n")).unwrap();
        let (plan, resolution) = resolve_bootstrap_plan(&options, &paths).unwrap();
        assert_eq!(
            plan.invalidated_domains(),
            expected_domains,
            "editing {rel} must invalidate {expected_domains}"
        );
        match &resolution.decision {
            BootstrapPlanDecision::AutoEscalatedBootstrapClean(drift) => {
                assert_eq!(drift.changed_paths(), &[rel.to_string()]);
            }
            other => panic!("expected AutoEscalatedBootstrapClean for {rel}, got {other:?}"),
        }
        let report = crate::rebuild_check::check(&check_options(&root)).unwrap();
        assert!(report.bootstrap_needed(), "--check must report {rel} drift");
        finalize_fresh_build_stamp(&paths, &resolution).unwrap();
    }
}

/// Editing a pure-library preloaded Lisp file in `lisp/loadup.el` (like
/// `lisp/term/neo-preload.el`) must force-recompile ONLY that file (leaving
/// Unidata, LEIM, semantic grammars, Info manuals, and unrelated `.elc` files
/// intact). Adding a compile-time macro (`defmacro`) promotes it to `Bytecode`
/// while still keeping Unidata/LEIM/grammars/Info intact.
#[test]
fn preloaded_library_without_macros_forces_only_that_source_while_macro_addition_invalidates_bytecode()
 {
    use bootstrap_inputs::{InvalidationDomain, InvalidationSet};

    let (_root, lisp, options, paths) = bootstrap_escalation_fixture();
    fs::create_dir_all(lisp.join("term")).unwrap();
    let neo_preload = lisp.join("term/neo-preload.el");
    fs::write(&neo_preload, "(defun neo-preload-fn () 1)\n").unwrap();
    write_fresh_elc(&neo_preload);
    fs::write(lisp.join("loadup.el"), "(load \"term/neo-preload\")\n").unwrap();
    write_fresh_elc(&lisp.join("loadup.el"));
    write_matching_bootstrap_stamp(&options);

    // 1. Edit pure library preloaded file (no macros/inlines).
    fs::write(&neo_preload, "(defun neo-preload-fn () 2)\n").unwrap();
    let (plan, resolution) = resolve_bootstrap_plan(&options, &paths).unwrap();
    assert_eq!(
        plan.invalidated_domains(),
        InvalidationSet::EMPTY,
        "editing a pure library preloaded file must not invalidate whole domains"
    );
    assert!(
        plan.is_forced_preloaded(&lisp, &neo_preload),
        "edited preloaded file must be marked for forced recompile even if mtime is unchanged"
    );
    assert!(!plan.invalidates(InvalidationDomain::Unidata));
    assert!(!plan.invalidates(InvalidationDomain::Bytecode));
    assert!(!plan.invalidates(InvalidationDomain::InfoManuals));
    apply_bootstrap_clean_sweep(&plan, &options, &paths).unwrap();
    assert!(
        lisp.join("leaf.elc").is_file(),
        "pure preloaded library edit must not delete unrelated .elc files"
    );
    finalize_fresh_build_stamp(&paths, &resolution).unwrap();

    // 2. Adding a compile-time macro promotes it to Bytecode (still skipping
    // Unidata, LEIM, semantic grammars, CustomFinder, and InfoManuals).
    fs::write(&neo_preload, "(defmacro neo-preload-mac (x) `(list ,x))\n").unwrap();
    let (macro_plan, _) = resolve_bootstrap_plan(&options, &paths).unwrap();
    assert_eq!(
        macro_plan.invalidated_domains(),
        InvalidationSet::singleton(InvalidationDomain::Bytecode)
    );
    assert!(!macro_plan.invalidates(InvalidationDomain::Unidata));
    assert!(!macro_plan.invalidates(InvalidationDomain::InfoManuals));
}

/// Switching profiles (e.g. `release-fast` -> `dev`) on a shared `lisp/` tree
/// reuses a verified sibling stamp whose `lisp_manifest_sha256` matches disk,
/// avoiding a redundant full bootstrap-clean, while rejecting any sibling
/// stamp whose `lisp_manifest_sha256` does not match the current `lisp/` tree.
#[test]
fn missing_profile_stamp_reuses_verified_sibling_profile_stamp_and_rejects_mismatched_manifest() {
    let (root, lisp, release_options, _release_paths) = bootstrap_escalation_fixture();
    let dev_options = FreshBuildOptions::parse_with_env(
        root.path().to_path_buf(),
        ["--profile", "dev"].into_iter().map(OsString::from),
        ParseEnv::default(),
    )
    .unwrap();
    let dev_paths = pipeline_paths(&dev_options);
    fs::create_dir_all(dev_paths.final_bin.parent().unwrap()).unwrap();
    fs::write(&dev_paths.final_bin, b"dev-binary").unwrap();

    // `target/release/neomacs.fresh-build-stamp` exists and attests the exact
    // current `lisp/` manifest; `target/debug/neomacs.fresh-build-stamp` does
    // not exist yet.
    assert!(!neomacs_test_env::fresh_build_stamp::stamp_path(&dev_paths.final_bin).exists());
    let _ = release_options;

    let (dev_plan, dev_res) = resolve_bootstrap_plan(&dev_options, &dev_paths).unwrap();
    assert!(
        !dev_plan.has_forced_invalidation(),
        "switching to --profile dev with a verified sibling stamp must stay incremental: {:?}",
        dev_res.decision
    );
    assert_eq!(dev_res.decision, BootstrapPlanDecision::IncrementalClean);

    // If `lisp/` diverges from the sibling stamp's recorded manifest, sibling
    // reuse is rejected and the missing stamp safely escalates to full bootstrap.
    fs::write(lisp.join("extra-untracked.el"), ";; modified tree\n").unwrap();
    let (drifted_plan, drifted_res) = resolve_bootstrap_plan(&dev_options, &dev_paths).unwrap();
    assert!(
        drifted_plan.is_full_bootstrap_clean(),
        "sibling stamp with mismatched lisp_manifest_sha256 must not be reused"
    );
    assert!(matches!(
        drifted_res.decision,
        BootstrapPlanDecision::AutoEscalatedBootstrapClean(
            bootstrap_inputs::BootstrapInputDrift::StampMissing { .. }
        )
    ));
}

/// r4 real-workspace sanity guard (RED before fix): compute the bootstrap
/// fingerprint on the actual checkout and assert that compiler/macro libraries,
/// derived COMPILE_FIRST/preloaded/semantic drivers, and Rust generator/dumper
/// sources are present while generated outputs and ordinary leaf Lisp files
/// outside `lisp/emacs-lisp/` are absent.
#[test]
fn real_workspace_bootstrap_fingerprint_covers_compiler_macros_and_excludes_generated_and_leaf() {
    let repo = repository_root();
    let options = FreshBuildOptions::parse_with_env(
        repo.clone(),
        ["--release"].into_iter().map(OsString::from),
        ParseEnv::default(),
    )
    .unwrap();
    let paths = pipeline_paths(&options);
    let fp = bootstrap_inputs::compute_fingerprint(&options, &paths).unwrap();

    for required in [
        // COMPILE_FIRST compiler infrastructure
        "lisp/emacs-lisp/macroexp.el",
        "lisp/emacs-lisp/cconv.el",
        "lisp/emacs-lisp/byte-opt.el",
        "lisp/emacs-lisp/bytecomp.el",
        "lisp/emacs-lisp/loaddefs-gen.el",
        "lisp/emacs-lisp/radix-tree.el",
        // Core macro/inline libraries missed by loadup.el sed parsing
        "lisp/emacs-lisp/pcase.el",
        "lisp/emacs-lisp/gv.el",
        "lisp/emacs-lisp/subr-x.el",
        "lisp/emacs-lisp/cl-lib.el",
        "lisp/emacs-lisp/inline.el",
        "lisp/emacs-lisp/cl-macs.el",
        "lisp/emacs-lisp/rx.el",
        "lisp/emacs-lisp/generate-lisp-file.el",
        "lisp/emacs-lisp/lisp-mnt.el",
        // Preloaded core Lisp outside lisp/emacs-lisp/
        "lisp/subr.el",
        "lisp/custom.el",
        "lisp/emacs-lisp/byte-run.el",
        "lisp/emacs-lisp/backquote.el",
        "lisp/emacs-lisp/cl-preloaded.el",
        "lisp/emacs-lisp/oclosure.el",
        // Semantic grammar drivers and generator control files
        "lisp/cedet/semantic/grammar.el",
        "lisp/cedet/semantic/grm-wy-boot.el",
        "lisp/cedet/semantic/bovine/grammar.el",
        "lisp/cedet/semantic/wisent/grammar.el",
        "lisp/international/emoji.el",
        // Rust xtask / build.rs / build_support / pdump / outer dump paths
        "crates/xtask/compile-deps.el",
        "crates/xtask/Cargo.toml",
        "crates/neovm-core/build.rs",
        "crates/neovm-core/build_support/generated_lisp.rs",
        "crates/neovm-core/src/emacs_core/commands/system_entries/mod.rs",
        "crates/neovm-eval/src/emacs_core/runtime/jit/aot.rs",
        "crates/neovm-eval/src/emacs_core/runtime/pdump/mod.rs",
    ] {
        assert!(
            fp.entries.contains_key(required),
            "real-tree bootstrap fingerprint must include {required}"
        );
    }

    // Native-comp COMPILE_FIRST files are included too (both via lisp/emacs-lisp/
    // and parse_compile_first_sources when --native-comp is enabled).
    let native_options = FreshBuildOptions::parse_with_env(
        repo,
        ["--release", "--native-comp"]
            .into_iter()
            .map(OsString::from),
        ParseEnv::default(),
    )
    .unwrap();
    let native_fp =
        bootstrap_inputs::compute_fingerprint(&native_options, &pipeline_paths(&native_options))
            .unwrap();
    for native_file in [
        "lisp/emacs-lisp/comp.el",
        "lisp/emacs-lisp/comp-cstr.el",
        "lisp/emacs-lisp/comp-common.el",
        "lisp/emacs-lisp/comp-run.el",
    ] {
        assert!(
            native_fp.entries.contains_key(native_file),
            "native-comp bootstrap fingerprint must include {native_file}"
        );
    }

    // Generated outputs must never appear (prevents self-drift).
    for generated in [
        "lisp/loaddefs.el",
        "lisp/ldefs-boot.el",
        "lisp/emacs-lisp/cl-loaddefs.el",
        "lisp/emacs-lisp/subdirs.el",
        "lisp/international/charprop.el",
        "lisp/international/cp51932.el",
        "lisp/international/eucjp-ms.el",
        "lisp/international/charscript.el",
        "lisp/international/emoji-zwj.el",
        "admin/unidata/unidata.txt",
        "admin/unidata/unidata-gen.elc",
    ] {
        assert!(
            !fp.entries.contains_key(generated),
            "real-tree bootstrap fingerprint must exclude generated file {generated}"
        );
    }
    assert!(
        !fp.entries.keys().any(|k| k.ends_with(".elc")),
        "real-tree bootstrap fingerprint must never hash .elc files"
    );

    // Demand-loaded leaf Lisp files outside lisp/emacs-lisp/ must stay absent
    // so ordinary Lisp edits stay Incremental.
    for leaf in [
        "lisp/progmodes/python.el",
        "lisp/dired.el",
        "lisp/org/org.el",
        "lisp/eshell/eshell.el",
        "lisp/vc/vc-git.el",
    ] {
        assert!(
            !fp.entries.contains_key(leaf),
            "ordinary leaf Lisp file {leaf} must stay incremental (not in bootstrap set)"
        );
    }
}
