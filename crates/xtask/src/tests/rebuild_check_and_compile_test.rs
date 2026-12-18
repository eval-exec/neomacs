#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use super::support::*;
use crate::*;

/// The peer ruling for the fresh-build stamp: lisp/ldefs-boot.el is the one
/// tracked file the pipeline regenerates, and fresh-build restores its
/// pre-build bytes BEFORE stamping the tree.  Pin both directions: a changed
/// file is rewritten, an identical one is left alone (and reported as not
/// rewritten, so the pipeline only prints its INFO line when it acted).
#[test]
fn tracked_ldefs_boot_restore_rewrites_only_a_changed_file() {
    let tempdir = test_temp_dir();
    let path = tempdir.join("ldefs-boot.el");
    let tracked = b";; tracked bootstrap autoloads\n";
    fs::write(&path, b";; regenerated from loaddefs.el\n").unwrap();
    assert!(
        restore_tracked_ldefs_boot(tracked, &path).unwrap(),
        "a regenerated file must be restored"
    );
    assert_eq!(fs::read(&path).unwrap(), tracked);
    assert!(
        !restore_tracked_ldefs_boot(tracked, &path).unwrap(),
        "an already-tracked file must not be rewritten"
    );
}

#[test]
fn parse_preloaded_lisp_sources_matches_gnu_lisp_mk_shape() {
    let tempdir = test_temp_dir();
    let lisp_root = tempdir.join("lisp");
    fs::create_dir_all(lisp_root.join("progmodes")).unwrap();
    fs::create_dir_all(lisp_root.join("leim")).unwrap();
    fs::write(lisp_root.join("files.el"), "").unwrap();
    fs::write(lisp_root.join("progmodes/elisp-mode.el"), "").unwrap();
    fs::write(lisp_root.join("site-load.el"), "").unwrap();
    fs::write(lisp_root.join("leim/leim-list.el"), "").unwrap();
    fs::write(
        lisp_root.join("no-byte.el"),
        ";; Local Variables:\n;; no-byte-compile: t\n;; End:\n",
    )
    .unwrap();

    let contents = r#"
      (load "files")
(load "progmodes/elisp-mode")
(load "leim/leim-list.el" t)
(load "site-load" t)
(load "no-byte")
"#;

    let parsed = parse_preloaded_lisp_sources_from_str(contents, &lisp_root);

    assert_eq!(
        parsed,
        vec![
            lisp_root.join("files.el"),
            lisp_root.join("progmodes/elisp-mode.el"),
        ]
    );
}

#[test]
fn preloaded_characters_dependencies_match_gnu_makefile_rule() {
    let tempdir = test_temp_dir();
    let lisp_root = tempdir.join("lisp");
    fs::create_dir_all(lisp_root.join("international")).unwrap();
    fs::write(lisp_root.join("international/charscript.el"), "").unwrap();
    fs::write(lisp_root.join("international/emoji-zwj.el"), "").unwrap();

    assert_eq!(
        preloaded_characters_dependency_sources(&lisp_root),
        vec![
            lisp_root.join("international/charscript.el"),
            lisp_root.join("international/emoji-zwj.el"),
        ]
    );
}

#[test]
fn bytecode_rebuild_with_dependencies_follows_newer_dependency_elc() {
    let tempdir = test_temp_dir();
    let source = tempdir.join("characters.el");
    let dependency = tempdir.join("emoji-zwj.el");
    fs::write(&source, "").unwrap();
    fs::write(&dependency, "").unwrap();
    fs::write(source.with_extension("elc"), "target\n").unwrap();
    write_elc_newer_than(&dependency, &source.with_extension("elc"));

    assert!(bytecode_needs_rebuild_with_dependencies(
        &source,
        &[dependency]
    ));
}

#[test]
fn check_reports_missing_bytecode() {
    let (root, lisp) = check_fixture("COMPILE_FIRST =\nMAIN_FIRST =\n");
    write_fresh_elc(&lisp.join("loadup.el"));
    fs::write(lisp.join("foo.el"), "(provide 'foo)\n").unwrap();

    let report = crate::rebuild_check::check(&check_options(&root)).unwrap();

    assert!(report.has_work());
    assert_eq!(report.compile_main.files, vec![lisp.join("foo.el")]);
    assert_eq!(report.compile_main.total, 2, "loadup.el + foo.el");
}

#[test]
fn check_fresh_tree_has_no_work() {
    let (root, lisp) = check_fixture("COMPILE_FIRST =\nMAIN_FIRST =\n");
    write_fresh_elc(&lisp.join("loadup.el"));
    fs::write(lisp.join("foo.el"), "(provide 'foo)\n").unwrap();
    write_fresh_elc(&lisp.join("foo.el"));

    // A built tree has a matching v2 fresh-build stamp beside its binary;
    // without one, default fresh-build will auto-escalate to bootstrap-clean.
    let options = check_options(&root);
    write_matching_bootstrap_stamp(&options);

    let report = crate::rebuild_check::check(&options).unwrap();

    assert!(!report.has_work(), "{report:?}");
    assert!(!report.bootstrap_needed());
    assert!(report.compile_main.files.is_empty());
    assert!(report.subdirs_changed.is_empty());
}

#[test]
fn check_propagates_rebuild_to_transitive_dependents() {
    let (root, lisp) = check_fixture(
        "COMPILE_FIRST =\nMAIN_FIRST =\n\
         $(lisp)/foo.elc: $(lisp)/base.elc\n\
         $(lisp)/bar.elc: $(lisp)/foo.elc\n",
    );
    write_fresh_elc(&lisp.join("loadup.el"));
    fs::write(lisp.join("base.el"), "(provide 'base)\n").unwrap();
    fs::write(lisp.join("foo.el"), "(require 'base)\n").unwrap();
    write_fresh_elc(&lisp.join("foo.el"));
    fs::write(lisp.join("bar.el"), "(require 'foo)\n").unwrap();
    write_fresh_elc(&lisp.join("bar.el"));

    let report = crate::rebuild_check::check(&check_options(&root)).unwrap();
    let files = &report.compile_main.files;

    assert!(files.contains(&lisp.join("base.el")));
    assert!(
        files.contains(&lisp.join("foo.el")),
        "a stale dependency makes foo stale"
    );
    assert!(
        files.contains(&lisp.join("bar.el")),
        "the rebuild must propagate transitively"
    );
}

#[test]
fn check_compile_main_dependency_rule_selects_a_fresh_compile_first_source() {
    let (root, lisp) = check_fixture(
        "COMPILE_FIRST = $(lisp)/emacs-lisp/foo.elc\n\
         MAIN_FIRST =\n\
         $(lisp)/emacs-lisp/foo.elc: $(lisp)/base.elc\n",
    );
    fs::create_dir_all(lisp.join("emacs-lisp")).unwrap();
    write_fresh_elc(&lisp.join("loadup.el"));
    let foo = lisp.join("emacs-lisp/foo.el");
    fs::write(&foo, "(require 'base)\n").unwrap();
    let base = lisp.join("base.el");
    fs::write(&base, "(provide 'base)\n").unwrap();
    write_fresh_elc(&foo);
    // base.elc newer than foo.elc: COMPILE_FIRST's mtime check skips foo,
    // but compile-main's dependency rule selects it.
    write_elc_newer_than(&base, &foo.with_extension("elc"));

    let report = crate::rebuild_check::check(&check_options(&root)).unwrap();

    assert_eq!(report.compile_first.total, 1);
    assert!(
        report.compile_first.files.is_empty(),
        "COMPILE_FIRST only checks mtime, and foo.elc is current"
    );
    assert!(
        report.compile_main.files.contains(&foo),
        "compile-main's newer-dependency-bytecode rule must select foo"
    );
    assert_eq!(report.compile_main.total, 3, "loadup.el, base.el, foo.el");
}

#[test]
fn check_keeps_a_fresh_source_when_dependency_bytecode_is_older() {
    let (root, lisp) = check_fixture(
        "COMPILE_FIRST = $(lisp)/emacs-lisp/foo.elc\n\
         MAIN_FIRST =\n\
         $(lisp)/emacs-lisp/foo.elc: $(lisp)/base.elc\n",
    );
    fs::create_dir_all(lisp.join("emacs-lisp")).unwrap();
    write_fresh_elc(&lisp.join("loadup.el"));
    let foo = lisp.join("emacs-lisp/foo.el");
    fs::write(&foo, "(require 'base)\n").unwrap();
    let base = lisp.join("base.el");
    fs::write(&base, "(provide 'base)\n").unwrap();
    write_fresh_elc(&base);
    // foo.elc newer than base.elc: nothing is out of date.
    write_elc_newer_than(&foo, &base.with_extension("elc"));

    let report = crate::rebuild_check::check(&check_options(&root)).unwrap();

    assert!(
        report.compile_first.files.is_empty() && report.compile_main.files.is_empty(),
        "{report:?}"
    );
}

#[cfg(unix)]
#[test]
fn check_reports_a_dangling_subdirs_symlink() {
    use std::os::unix::fs::symlink;

    let (root, lisp) = check_fixture("COMPILE_FIRST =\nMAIN_FIRST =\n");
    write_fresh_elc(&lisp.join("loadup.el"));
    let pkg = lisp.join("pkg");
    fs::create_dir_all(&pkg).unwrap();
    #[expect(
        clippy::disallowed_methods,
        reason = "test stimulus: the dangling link is the condition under test; it is created in a fresh tempdir, not published."
    )]
    let created = symlink("missing-target", pkg.join("subdirs.el"));
    created.unwrap();

    let report = crate::rebuild_check::check(&check_options(&root)).unwrap();
    assert!(
        report.subdirs_changed.contains(&pkg),
        "the updater would remove the dangling link, so it is out of date: {report:?}"
    );

    update_subdirs_file(&pkg).unwrap();
    let report = crate::rebuild_check::check(&check_options(&root)).unwrap();
    assert!(
        !report.subdirs_changed.contains(&pkg),
        "the removed link must not be reported again: {report:?}"
    );
}

#[test]
fn check_reports_stale_leim_generation_and_its_bytecode() {
    let (root, lisp) = check_fixture("COMPILE_FIRST =\nMAIN_FIRST =\n");
    write_fresh_elc(&lisp.join("loadup.el"));
    let source = root.join("leim/CXTERM-DIC/Punct.tit");
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    // Older than the output, so only the dictionary change is stale.
    let converter = lisp.join("international/titdic-cnv.el");
    fs::create_dir_all(converter.parent().unwrap()).unwrap();
    fs::write(&converter, "").unwrap();
    let output = lisp.join("leim/quail/Punct.el");
    fs::create_dir_all(output.parent().unwrap()).unwrap();
    fs::write(&output, "(provide 'Punct)\n").unwrap();
    write_fresh_elc(&output);
    write_file_newer_than(&source, "tit", &output);

    let report = crate::rebuild_check::check(&check_options(&root)).unwrap();

    assert_eq!(report.generated.leim, vec![output.clone()]);
    assert_eq!(report.generated.leim_total, 1);
    assert!(
        report.compile_main.files.contains(&output),
        "a regenerated .el makes its current .elc stale"
    );
}

#[test]
fn check_reports_a_generated_output_missing_from_the_tree() {
    let (root, lisp) = check_fixture("COMPILE_FIRST =\nMAIN_FIRST =\n");
    write_fresh_elc(&lisp.join("loadup.el"));
    let source = root.join("leim/CXTERM-DIC/Punct.tit");
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    fs::write(&source, "tit\n").unwrap();
    let output = lisp.join("leim/quail/Punct.el");
    // The output does not exist: generation creates it, and compile-main must
    // then compile it even though compile_main_sources cannot see it yet.

    let report = crate::rebuild_check::check(&check_options(&root)).unwrap();

    assert!(report.generated.leim.contains(&output));
    assert!(report.compile_main.files.contains(&output), "{report:?}");
}

#[test]
fn check_reports_leim_list_when_a_dictionary_changes() {
    let (root, lisp) = check_fixture("COMPILE_FIRST =\nMAIN_FIRST =\n");
    write_fresh_elc(&lisp.join("loadup.el"));
    // Both prerequisites are present and older than the list below, so the
    // mtime rule is genuinely false before the dictionary changes.
    let converter = lisp.join("international/titdic-cnv.el");
    fs::create_dir_all(converter.parent().unwrap()).unwrap();
    fs::write(&converter, "").unwrap();
    fs::write(lisp.join("international/quail.el"), "").unwrap();
    for rule in crate::LEIM_GENERATION_RULES {
        for rel in rule.output_rels {
            let output = lisp.join(rel);
            fs::create_dir_all(output.parent().unwrap()).unwrap();
            fs::write(&output, "").unwrap();
        }
    }
    let ext = root.join("leim/leim-ext.el");
    fs::create_dir_all(ext.parent().unwrap()).unwrap();
    fs::write(&ext, "").unwrap();
    let list = lisp.join("leim/leim-list.el");
    write_file_newer_than(&list, "list", &ext);
    // Every prerequisite is older than the list, so the mtime rule alone
    // calls it current; the changed dictionary must still mark it stale.
    let source = root.join("leim/CXTERM-DIC/Punct.tit");
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    write_file_newer_than(&source, "tit", &lisp.join("leim/quail/Punct.el"));

    let report = crate::rebuild_check::check(&check_options(&root)).unwrap();

    assert!(
        report
            .generated
            .leim
            .contains(&lisp.join("leim/quail/Punct.el"))
    );
    assert!(report.generated.leim_list, "{report:?}");
}

#[test]
fn check_leim_converter_is_a_prerequisite() {
    let (root, lisp) = check_fixture("COMPILE_FIRST =\nMAIN_FIRST =\n");
    write_fresh_elc(&lisp.join("loadup.el"));
    let source = root.join("leim/CXTERM-DIC/Punct.tit");
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    fs::write(&source, "tit\n").unwrap();
    let output = lisp.join("leim/quail/Punct.el");
    fs::create_dir_all(output.parent().unwrap()).unwrap();
    fs::write(&output, "(provide 'Punct)\n").unwrap();
    write_fresh_elc(&output);
    let converter = lisp.join("international/titdic-cnv.el");
    fs::create_dir_all(converter.parent().unwrap()).unwrap();
    write_file_newer_than(&converter, "converter", &output);

    let report = crate::rebuild_check::check(&check_options(&root)).unwrap();

    assert_eq!(report.generated.leim, vec![output.clone()]);
    assert!(
        report.compile_main.files.contains(&output),
        "the regenerated dictionary's bytecode is stale"
    );
}

#[test]
fn check_leim_list_updater_is_a_prerequisite() {
    let (root, lisp) = check_fixture("COMPILE_FIRST =\nMAIN_FIRST =\n");
    write_fresh_elc(&lisp.join("loadup.el"));
    let converter = lisp.join("international/titdic-cnv.el");
    fs::create_dir_all(converter.parent().unwrap()).unwrap();
    fs::write(&converter, "").unwrap();
    for rule in crate::LEIM_GENERATION_RULES {
        for rel in rule.output_rels {
            let output = lisp.join(rel);
            fs::create_dir_all(output.parent().unwrap()).unwrap();
            fs::write(&output, "").unwrap();
        }
    }
    let ext = root.join("leim/leim-ext.el");
    fs::create_dir_all(ext.parent().unwrap()).unwrap();
    fs::write(&ext, "").unwrap();
    let list = lisp.join("leim/leim-list.el");
    write_file_newer_than(&list, "list", &ext);
    let quail = lisp.join("international/quail.el");
    write_file_newer_than(&quail, "quail", &list);

    let report = crate::rebuild_check::check(&check_options(&root)).unwrap();

    assert!(report.generated.leim.is_empty());
    assert!(
        report.generated.leim_list,
        "a newer list updater must mark the list stale"
    );
}

#[test]
fn loaddefs_contents_find_a_removed_source() {
    let tempdir = test_temp_dir();
    fs::write(tempdir.join("present.el"), "").unwrap();
    assert!(!loaddefs_contents_reference_missing_source(
        ";;; Generated autoloads from present.el\n",
        &tempdir
    ));
    assert!(loaddefs_contents_reference_missing_source(
        ";;; Generated autoloads from gone.el\n",
        &tempdir
    ));
    assert!(!loaddefs_contents_reference_missing_source(
        ";;; unrelated\n",
        &tempdir
    ));
}

#[test]
fn loaddefs_files_with_missing_sources_find_the_generated_file() {
    let (root, lisp) = check_fixture("COMPILE_FIRST =\nMAIN_FIRST =\n");
    write_fresh_elc(&lisp.join("loadup.el"));
    let pkg = lisp.join("pkg");
    fs::create_dir_all(&pkg).unwrap();
    fs::write(pkg.join("gone.el"), "").unwrap();
    let loaddefs = pkg.join("loaddefs.el");
    fs::write(&loaddefs, ";;; Generated autoloads from gone.el\n").unwrap();

    let options = check_options(&root);
    let paths = pipeline_paths(&options);
    assert!(
        loaddefs_files_with_missing_sources(&paths)
            .unwrap()
            .is_empty()
    );

    fs::remove_file(pkg.join("gone.el")).unwrap();
    let affected = loaddefs_files_with_missing_sources(&paths).unwrap();
    assert!(affected.contains(&loaddefs), "{affected:?}");
}

/// A source can select a named output with a file-local
/// `generated-autoload-file` or a `;;;###foo-autoload` cookie; that output is
/// not `<dir>/loaddefs.el` (`cl-loaddefs.el`, `calc-loaddefs.el`, ...).  It
/// records the same sections and must be scanned too.
#[test]
fn loaddefs_files_with_missing_sources_scan_named_secondary_outputs() {
    let (root, lisp) = check_fixture("COMPILE_FIRST =\nMAIN_FIRST =\n");
    write_fresh_elc(&lisp.join("loadup.el"));
    let generated = lisp.join("emacs-lisp");
    fs::create_dir_all(&generated).unwrap();
    fs::write(generated.join("cl-extra.el"), "").unwrap();
    let named = generated.join("cl-loaddefs.el");
    fs::write(&named, ";;; Generated autoloads from cl-extra.el\n").unwrap();

    let options = check_options(&root);
    let paths = pipeline_paths(&options);
    assert!(
        loaddefs_files_with_missing_sources(&paths)
            .unwrap()
            .is_empty(),
        "a present source must not invalidate the named output"
    );

    fs::remove_file(generated.join("cl-extra.el")).unwrap();
    let affected = loaddefs_files_with_missing_sources(&paths).unwrap();
    assert!(affected.contains(&named), "{affected:?}");
}

/// With the primary output still present the generator stays in update mode
/// and skips surviving sources older than it, so deleting only the affected
/// secondary file would rebuild that file without their sections.  A missing
/// recorded source must therefore force the full-regeneration path by
/// removing the primary sources, while secondary seeds and bytecode stay.
#[test]
fn incremental_missing_source_forces_full_regeneration_without_touching_bytecode() {
    let repo = test_temp_dir();
    let lisp = repo.join("lisp");
    fs::create_dir_all(lisp.join("emacs-lisp")).unwrap();
    for stem in ["loaddefs", "emacs-lisp/cl-loaddefs"] {
        fs::write(
            lisp.join(
                ::neomacs_test_env::RelativeTestPath::new(format!("{stem}.el"))
                    .expect("relative test fixture path"),
            ),
            ";; generated\n",
        )
        .unwrap();
        fs::write(
            lisp.join(
                ::neomacs_test_env::RelativeTestPath::new(format!("{stem}.elc"))
                    .expect("relative test fixture path"),
            ),
            ";ELC\n",
        )
        .unwrap();
    }
    fs::write(lisp.join("theme-loaddefs.el"), ";; themes\n").unwrap();
    fs::write(
        lisp.join("emacs-lisp/cl-loaddefs.el"),
        ";;; Generated autoloads from gone.el\n",
    )
    .unwrap();

    let options = FreshBuildOptions {
        repo_root: repo.path().to_path_buf(),
        runtime_root: repo.path().to_path_buf(),
        bin_dir: repo.join("target/release"),
        profile: BuildProfile::Release,
        production_capabilities: ProductionCapabilities::for_host().unwrap(),
        cargo_jobs: CargoJobBudget::Inherit,
        dry_run: false,
        check: false,
        bootstrap_clean_mode: BootstrapCleanMode::Auto,
        native_comp: false,
        skip_build: false,
        no_byte_compile: false,
        features: Vec::new(),
        aot_preload: AotPreloadMode::Disabled,
    };
    let paths = PipelinePaths {
        lisp_root: lisp.clone(),
        ..pipeline_paths(&options)
    };
    let plan = BytecodePlan::of(&options);

    remove_primary_loaddefs_for_scan_mode(
        &plan,
        LoaddefsScanMode::IncrementalUpdate,
        &options,
        &paths,
        &lisp.join("loaddefs.el"),
        &lisp.join("theme-loaddefs.el"),
    )
    .unwrap();

    assert!(
        !lisp.join("loaddefs.el").exists(),
        "the primary source must go so the generator stops updating in place"
    );
    assert!(!lisp.join("theme-loaddefs.el").exists());
    assert!(
        lisp.join("emacs-lisp/cl-loaddefs.el").is_file(),
        "secondary outputs must remain loadable seeds during the scrape"
    );
    assert!(
        lisp.join("loaddefs.elc").is_file(),
        "incremental mode never deletes bytecode it did not prove stale"
    );
}

/// An output that receives no surviving definitions is never rewritten by the
/// generator (it groups collected definitions by output file), so its section
/// for the deleted source would survive the full regeneration.  The
/// post-generation sweep must remove it while keeping healthy outputs.
#[test]
fn incremental_cleanup_removes_secondary_outputs_still_recording_a_removed_source() {
    let (root, lisp) = check_fixture("COMPILE_FIRST =\nMAIN_FIRST =\n");
    write_fresh_elc(&lisp.join("loadup.el"));
    let generated = lisp.join("emacs-lisp");
    fs::create_dir_all(&generated).unwrap();
    fs::write(generated.join("live.el"), "").unwrap();
    let healthy = generated.join("cl-loaddefs.el");
    fs::write(&healthy, ";;; Generated autoloads from live.el\n").unwrap();
    let orphaned = lisp.join("calc/calc-loaddefs.el");
    fs::create_dir_all(orphaned.parent().unwrap()).unwrap();
    fs::write(&orphaned, ";;; Generated autoloads from gone.el\n").unwrap();

    let mut options = check_options(&root);
    options.check = false;
    assert_eq!(
        options.bootstrap_clean_mode,
        BootstrapCleanMode::Auto,
        "auto-escalating incremental is the default"
    );
    let paths = pipeline_paths(&options);

    remove_loaddefs_outputs_still_recording_a_removed_source(
        &BytecodePlan::of(&options),
        &options,
        &paths,
    )
    .unwrap();

    assert!(
        !orphaned.exists(),
        "an output with no surviving definitions keeps its stale section \
         unless the sweep removes it"
    );
    assert!(
        healthy.is_file(),
        "an output that still records present sources must stay"
    );
}

#[test]
fn leim_list_generation_prefers_newer_sources_before_loading_quail() {
    let args = leim_list_generation_args(Path::new("lisp/leim"));
    let prefer_newer = args
        .iter()
        .position(|arg| arg == "(setq load-prefer-newer t)")
        .expect("the updater must not load a stale quail.elc");
    let load_quail = args
        .iter()
        .position(|arg| arg == "international/quail")
        .unwrap();
    assert!(
        prefer_newer < load_quail,
        "load-prefer-newer must be set before quail is loaded"
    );
}

/// The updater saves `leim-list.el` before returning, so a failed step can
/// leave a file that mtime-passes as current and skips the leim-ext.el
/// append on the next incremental run.  The failure must remove it.
#[cfg(unix)]
#[test]
fn failed_leim_list_generation_removes_the_partial_output() {
    use std::os::unix::fs::PermissionsExt;

    let repo = test_temp_dir();
    let lisp = repo.join("lisp");
    fs::create_dir_all(lisp.join("leim")).unwrap();
    fs::create_dir_all(repo.join("leim")).unwrap();
    fs::write(repo.join("leim/leim-ext.el"), "").unwrap();

    let bin_dir = repo.join("target/release");
    fs::create_dir_all(&bin_dir).unwrap();
    let bootstrap = bin_dir.join("bootstrap-neomacs");
    fs::write(
        &bootstrap,
        "#!/bin/sh\necho partial > lisp/leim/leim-list.el\nexit 3\n",
    )
    .unwrap();
    fs::set_permissions(&bootstrap, fs::Permissions::from_mode(0o755)).unwrap();

    let options = FreshBuildOptions {
        repo_root: repo.path().to_path_buf(),
        runtime_root: repo.path().to_path_buf(),
        bin_dir,
        profile: BuildProfile::Release,
        production_capabilities: ProductionCapabilities::for_host().unwrap(),
        cargo_jobs: CargoJobBudget::Inherit,
        dry_run: false,
        check: false,
        bootstrap_clean_mode: BootstrapCleanMode::Auto,
        native_comp: false,
        skip_build: false,
        no_byte_compile: false,
        features: Vec::new(),
        aot_preload: AotPreloadMode::Disabled,
    };
    let paths = pipeline_paths(&options);

    run_leim_list_generation(&options, &paths, &[]).expect_err("the step must fail");
    assert!(
        !lisp.join("leim/leim-list.el").exists(),
        "a failed update left a partial list that would pass an mtime check"
    );
}

#[test]
fn check_custom_finder_follows_gnu_file_presence() {
    let (root, lisp) = check_fixture("COMPILE_FIRST =\nMAIN_FIRST =\n");
    write_fresh_elc(&lisp.join("loadup.el"));
    fs::write(lisp.join("cus-dep.el"), "").unwrap();
    fs::write(lisp.join("finder.el"), "").unwrap();
    fs::write(lisp.join("cus-load.el"), "").unwrap();
    fs::write(lisp.join("finder-inf.el"), "").unwrap();

    let options = check_options(&root);
    let paths = pipeline_paths(&options);
    // GNU's cus-load.el and finder-inf.el rules have no prerequisites: a
    // completed tree is up to date, and only a missing output regenerates.
    assert!(
        custom_dependencies_generation_job(&paths)
            .unwrap()
            .is_none()
    );
    assert!(finder_data_generation_job(&paths).unwrap().is_none());
    let report = crate::rebuild_check::check(&options).unwrap();
    assert!(report.generated.custom_finder.is_empty(), "{report:?}");

    fs::remove_file(lisp.join("cus-load.el")).unwrap();
    assert!(
        custom_dependencies_generation_job(&paths)
            .unwrap()
            .is_some()
    );
    let report = crate::rebuild_check::check(&options).unwrap();
    assert_eq!(report.generated.custom_finder, vec!["cus-load.el"]);
}

#[test]
fn check_reports_stale_semantic_grammar() {
    let (root, lisp) = check_fixture("COMPILE_FIRST =\nMAIN_FIRST =\n");
    write_fresh_elc(&lisp.join("loadup.el"));
    let grammar = lisp.join("cedet/semantic/bovine/grammar.el");
    fs::create_dir_all(grammar.parent().unwrap()).unwrap();
    fs::write(&grammar, "(provide 'grammar)\n").unwrap();
    let output = lisp.join("cedet/semantic/bovine/c-by.el");
    fs::write(&output, "(provide 'c-by)\n").unwrap();
    let source = root.join("admin/grammars/c.by");
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    write_file_newer_than(&source, "grammar", &output);

    let report = crate::rebuild_check::check(&check_options(&root)).unwrap();

    assert_eq!(report.generated.semantic, vec![output]);
    assert_eq!(report.generated.semantic_total, 1);
}

#[test]
fn check_reports_leim_list_regeneration() {
    let (root, lisp) = check_fixture("COMPILE_FIRST =\nMAIN_FIRST =\n");
    write_fresh_elc(&lisp.join("loadup.el"));
    let leim_ext = root.join("leim/leim-ext.el");
    fs::create_dir_all(leim_ext.parent().unwrap()).unwrap();
    fs::write(&leim_ext, "").unwrap();

    let report = crate::rebuild_check::check(&check_options(&root)).unwrap();

    assert!(report.generated.leim_list);
}

#[test]
fn check_reports_subdirs_drift_and_round_trips_through_update() {
    let (root, lisp) = check_fixture("COMPILE_FIRST =\nMAIN_FIRST =\n");
    write_fresh_elc(&lisp.join("loadup.el"));
    fs::create_dir_all(lisp.join("pkg")).unwrap();

    let report = crate::rebuild_check::check(&check_options(&root)).unwrap();
    assert_eq!(report.subdirs_changed, vec![lisp.clone()]);
    assert_eq!(report.subdirs_total, 2, "lisp and lisp/pkg are scanned");

    update_subdirs_file(&lisp).unwrap();
    let report = crate::rebuild_check::check(&check_options(&root)).unwrap();
    assert!(
        report.subdirs_changed.is_empty(),
        "a freshly generated subdirs.el must be up to date"
    );
}

#[test]
fn parse_compile_first_skips_native_entries_by_default() {
    let tempdir = test_temp_dir();
    let lisp_root = tempdir.join("lisp");
    fs::create_dir_all(lisp_root.join("emacs-lisp")).unwrap();
    fs::write(lisp_root.join("emacs-lisp/early.el"), "").unwrap();
    fs::write(lisp_root.join("emacs-lisp/native-only.el"), "").unwrap();

    let contents = "\
COMPILE_FIRST = $(lisp)/emacs-lisp/early.elc \\
                $(lisp)/missing.elc
ifeq ($(HAVE_NATIVE_COMP),yes)
COMPILE_FIRST += $(lisp)/emacs-lisp/native-only.elc
endif
";

    let parsed = parse_compile_first_sources_from_str(contents, &lisp_root, false);
    assert_eq!(parsed, vec![lisp_root.join("emacs-lisp/early.el")]);
}

#[test]
fn parse_compile_first_includes_native_entries_when_enabled() {
    let tempdir = test_temp_dir();
    let lisp_root = tempdir.join("lisp");
    fs::create_dir_all(lisp_root.join("emacs-lisp")).unwrap();
    fs::write(lisp_root.join("emacs-lisp/early.el"), "").unwrap();
    fs::write(lisp_root.join("emacs-lisp/native-only.el"), "").unwrap();

    let contents = "\
ifeq ($(HAVE_NATIVE_COMP),yes)
COMPILE_FIRST += $(lisp)/emacs-lisp/native-only.elc
endif
COMPILE_FIRST += $(lisp)/emacs-lisp/early.elc
";

    let parsed = parse_compile_first_sources_from_str(contents, &lisp_root, true);
    assert_eq!(
        parsed,
        vec![
            lisp_root.join("emacs-lisp/native-only.el"),
            lisp_root.join("emacs-lisp/early.el"),
        ]
    );
}

#[test]
fn parse_main_first_sources_handles_gnu_multiline_list() {
    let lisp_root = PathBuf::from("/repo/lisp");
    let contents = "\
MAIN_FIRST = ./emacs-lisp/eieio.el ./emacs-lisp/eieio-base.el \\
  ./org/ox.el ./already-elc.elc
";

    let parsed = parse_main_first_sources_from_str(contents, &lisp_root);

    assert_eq!(
        parsed,
        vec![
            lisp_root.join("emacs-lisp/eieio.el"),
            lisp_root.join("emacs-lisp/eieio-base.el"),
            lisp_root.join("org/ox.el"),
            lisp_root.join("already-elc.el"),
        ]
    );
}

#[test]
fn parse_compile_main_dependencies_reads_gnu_makefile_rules() {
    let lisp_root = PathBuf::from("/repo/lisp");
    let contents = "\
$(lisp)/progmodes/cc-align.elc \\
  $(lisp)/progmodes/cc-cmds.elc: \\
  $(lisp)/progmodes/cc-bytecomp.elc $(lisp)/progmodes/cc-defs.elc
$(lisp)/progmodes/js.elc: $(lisp)/progmodes/cc-mode.elc $(srcdir)/ignored.elc
not-lisp.elc: $(lisp)/ignored.elc
";

    let deps = parse_compile_main_dependencies_from_str(contents, &lisp_root);

    let cc_bytecomp = lisp_root.join("progmodes/cc-bytecomp.el");
    let cc_defs = lisp_root.join("progmodes/cc-defs.el");
    assert_eq!(
        deps.get(&lisp_root.join("progmodes/cc-align.el")).unwrap(),
        &BTreeSet::from([cc_bytecomp.clone(), cc_defs.clone()])
    );
    assert_eq!(
        deps.get(&lisp_root.join("progmodes/cc-cmds.el")).unwrap(),
        &BTreeSet::from([cc_bytecomp, cc_defs])
    );
    assert_eq!(
        deps.get(&lisp_root.join("progmodes/js.el")).unwrap(),
        &BTreeSet::from([lisp_root.join("progmodes/cc-mode.el")])
    );
    assert!(!deps.contains_key(&lisp_root.join("ignored.el")));
}

#[test]
fn compile_main_dependency_waves_follow_gnu_cc_mode_rules() {
    let repo_root = repository_root();
    let lisp_root = repo_root.join("lisp");
    let contents = fs::read_to_string(lisp_root.join("Makefile.in")).unwrap();
    let deps = parse_compile_main_dependencies_from_str(&contents, &lisp_root);
    let source = |rel: &str| lisp_root.join(rel);
    let sources = vec![
        source("progmodes/cc-bytecomp.el"),
        source("progmodes/cc-defs.el"),
        source("progmodes/cc-vars.el"),
        source("progmodes/cc-langs.el"),
        source("progmodes/cc-engine.el"),
        source("progmodes/cc-align.el"),
        source("progmodes/cc-cmds.el"),
        source("progmodes/cc-menus.el"),
        source("progmodes/cc-styles.el"),
        source("progmodes/cc-mode.el"),
        source("progmodes/js.el"),
    ];

    let waves = compile_main_dependency_waves(sources, &deps);
    let wave_index = |path: PathBuf| {
        waves
            .iter()
            .position(|wave| wave.contains(&path))
            .unwrap_or_else(|| panic!("{} missing from dependency waves", path.display()))
    };

    let cc_bytecomp = wave_index(source("progmodes/cc-bytecomp.el"));
    let cc_defs = wave_index(source("progmodes/cc-defs.el"));
    let cc_vars = wave_index(source("progmodes/cc-vars.el"));
    let cc_langs = wave_index(source("progmodes/cc-langs.el"));
    let cc_engine = wave_index(source("progmodes/cc-engine.el"));
    let cc_align = wave_index(source("progmodes/cc-align.el"));
    let cc_cmds = wave_index(source("progmodes/cc-cmds.el"));
    let cc_menus = wave_index(source("progmodes/cc-menus.el"));
    let cc_styles = wave_index(source("progmodes/cc-styles.el"));
    let cc_mode = wave_index(source("progmodes/cc-mode.el"));
    let js = wave_index(source("progmodes/js.el"));

    assert!(cc_bytecomp < cc_defs);
    assert!(cc_defs < cc_vars);
    assert!(cc_vars < cc_langs);
    assert!(cc_langs < cc_engine);
    assert!(cc_engine < cc_align);
    assert!(cc_engine < cc_cmds);
    assert!(cc_align < cc_styles);
    for prerequisite in [
        cc_vars, cc_langs, cc_engine, cc_align, cc_cmds, cc_menus, cc_styles,
    ] {
        assert!(prerequisite < cc_mode);
    }
    assert!(cc_mode < js);
}

#[test]
fn compile_main_rebuild_closure_follows_gnu_make_prerequisites() {
    let repo_root = repository_root();
    let lisp_root = repo_root.join("lisp");
    let contents = fs::read_to_string(lisp_root.join("Makefile.in")).unwrap();
    let deps = parse_compile_main_dependencies_from_str(&contents, &lisp_root);
    let source = |rel: &str| lisp_root.join(rel);
    let sources = vec![
        source("progmodes/cc-bytecomp.el"),
        source("progmodes/cc-defs.el"),
        source("progmodes/cc-vars.el"),
        source("progmodes/cc-langs.el"),
        source("progmodes/cc-engine.el"),
        source("progmodes/cc-align.el"),
        source("progmodes/cc-cmds.el"),
        source("progmodes/cc-fonts.el"),
        source("progmodes/cc-menus.el"),
        source("progmodes/cc-styles.el"),
        source("progmodes/cc-mode.el"),
        source("progmodes/js.el"),
    ];

    let rebuild = compile_main_rebuild_closure(
        &sources,
        &deps,
        BTreeSet::from([source("progmodes/cc-vars.el")]),
    );

    for rel in [
        "progmodes/cc-vars.el",
        "progmodes/cc-langs.el",
        "progmodes/cc-engine.el",
        "progmodes/cc-align.el",
        "progmodes/cc-cmds.el",
        "progmodes/cc-fonts.el",
        "progmodes/cc-styles.el",
        "progmodes/cc-mode.el",
        "progmodes/js.el",
    ] {
        assert!(
            rebuild.contains(&source(rel)),
            "{rel} should rebuild after cc-vars.elc changes"
        );
    }

    assert!(!rebuild.contains(&source("progmodes/cc-bytecomp.el")));
    assert!(!rebuild.contains(&source("progmodes/cc-defs.el")));
    assert!(!rebuild.contains(&source("progmodes/cc-menus.el")));
}

#[test]
fn compile_main_sources_needing_rebuild_follows_newer_prerequisite_elc() {
    let tempdir = test_temp_dir();
    let lisp_root = tempdir.join("lisp");
    let progmodes = lisp_root.join("progmodes");
    fs::create_dir_all(&progmodes).unwrap();

    let source = |name: &str| {
        progmodes.join(
            ::neomacs_test_env::RelativeTestPath::new(format!("{name}.el"))
                .expect("relative test fixture path"),
        )
    };
    let dep = source("dep");
    let target = source("target");
    let downstream = source("downstream");
    for source in [&dep, &target, &downstream] {
        fs::write(source, ";;; source\n").unwrap();
    }

    fs::write(target.with_extension("elc"), "target\n").unwrap();
    write_elc_newer_than(&downstream, &target.with_extension("elc"));
    write_elc_newer_than(&dep, &downstream.with_extension("elc"));

    let deps = BTreeMap::from([
        (target.clone(), BTreeSet::from([dep.clone()])),
        (downstream.clone(), BTreeSet::from([target.clone()])),
    ]);
    let rebuild = compile_main_sources_needing_rebuild(
        vec![dep.clone(), target.clone(), downstream.clone()],
        &deps,
    );

    assert_eq!(rebuild, vec![target, downstream]);
}

#[test]
fn generated_lisp_bytecode_files_collects_nested_elc_files() {
    let tempdir = test_temp_dir();
    let lisp_root = tempdir.join("lisp");
    fs::create_dir_all(lisp_root.join("emacs-lisp")).unwrap();
    fs::create_dir_all(lisp_root.join("org")).unwrap();
    fs::write(lisp_root.join("emacs-lisp/macroexp.elc"), "").unwrap();
    fs::write(lisp_root.join("org/org.elc"), "").unwrap();
    fs::write(lisp_root.join("org/org.el"), "").unwrap();

    let files = generated_lisp_bytecode_files(&lisp_root).unwrap();

    assert_eq!(
        files,
        vec![
            lisp_root.join("emacs-lisp/macroexp.elc"),
            lisp_root.join("org/org.elc"),
        ]
    );
}

#[test]
fn generated_leim_source_files_match_gnu_bootstrap_clean_scope() {
    let repo_root = PathBuf::from("/repo");
    let paths = PipelinePaths {
        temacs: repo_root.join("target/debug/neomacs-temacs"),
        bootstrap: repo_root.join("target/debug/bootstrap-neomacs"),
        final_bin: repo_root.join("target/debug/neomacs"),
        etc_root: repo_root.join("etc"),
        lisp_root: repo_root.join("lisp"),
        leim_root: repo_root.join("leim"),
        admin_charsets_root: repo_root.join("admin/charsets"),
        admin_grammars_root: repo_root.join("admin/grammars"),
        admin_unidata_root: repo_root.join("admin/unidata"),
        makefile_in: repo_root.join("lisp/Makefile.in"),
    };

    let files = generated_leim_source_files(&paths);
    let relative = files
        .iter()
        .map(|path| {
            path.strip_prefix(repo_root.join("lisp"))
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect::<Vec<_>>();

    assert!(relative.contains(&"leim/quail/CTLau-b5.el".to_string()));
    assert!(relative.contains(&"language/pinyin.el".to_string()));
    assert!(relative.contains(&"leim/leim-list.el".to_string()));
    assert_eq!(files.len(), LEIM_GENERATION_RULES.len() + 3);
}

#[test]
fn generated_custom_finder_source_files_match_gnu_autogen_scope() {
    let repo_root = PathBuf::from("/repo");
    let paths = PipelinePaths {
        temacs: repo_root.join("target/debug/neomacs-temacs"),
        bootstrap: repo_root.join("target/debug/bootstrap-neomacs"),
        final_bin: repo_root.join("target/debug/neomacs"),
        etc_root: repo_root.join("etc"),
        lisp_root: repo_root.join("lisp"),
        leim_root: repo_root.join("leim"),
        admin_charsets_root: repo_root.join("admin/charsets"),
        admin_grammars_root: repo_root.join("admin/grammars"),
        admin_unidata_root: repo_root.join("admin/unidata"),
        makefile_in: repo_root.join("lisp/Makefile.in"),
    };

    assert_eq!(
        generated_custom_finder_source_files(&paths),
        vec![
            repo_root.join("lisp/cus-load.el"),
            repo_root.join("lisp/finder-inf.el"),
        ]
    );
}

#[test]
fn custom_and_finder_dirs_follow_gnu_subdir_filters() {
    let tempdir = test_temp_dir();
    let lisp_root = tempdir.join("lisp");
    fs::create_dir_all(&lisp_root).unwrap();
    for dir in [
        "calendar",
        "leim",
        "leim/quail",
        "obsolete",
        "term",
        "term/xterm",
    ] {
        fs::create_dir_all(lisp_root.join(
            ::neomacs_test_env::RelativeTestPath::new(dir).expect("relative test fixture path"),
        ))
        .unwrap();
    }

    let custom = lisp_dirs_for_custom_dependencies(&lisp_root)
        .unwrap()
        .into_iter()
        .map(|path| path.strip_prefix(&lisp_root).unwrap().to_path_buf())
        .collect::<Vec<_>>();
    assert!(custom.contains(&PathBuf::from("calendar")));
    assert!(custom.contains(&PathBuf::from("leim")));
    assert!(custom.contains(&PathBuf::from("leim/quail")));
    assert!(!custom.contains(&PathBuf::from("obsolete")));
    assert!(!custom.contains(&PathBuf::from("term")));
    assert!(custom.contains(&PathBuf::from("term/xterm")));

    let finder = lisp_dirs_for_finder_data(&lisp_root)
        .unwrap()
        .into_iter()
        .map(|path| path.strip_prefix(&lisp_root).unwrap().to_path_buf())
        .collect::<Vec<_>>();
    assert!(finder.contains(&PathBuf::from("calendar")));
    assert!(!finder.contains(&PathBuf::from("leim")));
    assert!(!finder.contains(&PathBuf::from("leim/quail")));
    assert!(!finder.contains(&PathBuf::from("obsolete")));
    assert!(!finder.contains(&PathBuf::from("term")));
    assert!(finder.contains(&PathBuf::from("term/xterm")));
}

#[test]
fn loaddefs_dirs_follow_gnu_subdirs_almost_filter() {
    let tempdir = test_temp_dir();
    let lisp_root = tempdir.join("lisp");
    fs::create_dir_all(&lisp_root).unwrap();
    for dir in [
        "calendar",
        "obsolete",
        "obsolete/child",
        "term",
        "term/xterm",
    ] {
        fs::create_dir_all(lisp_root.join(
            ::neomacs_test_env::RelativeTestPath::new(dir).expect("relative test fixture path"),
        ))
        .unwrap();
    }

    let dirs = loaddefs_dirs(&lisp_root)
        .unwrap()
        .into_iter()
        .map(|path| path.strip_prefix(&lisp_root).unwrap().to_path_buf())
        .collect::<Vec<_>>();

    assert!(dirs.contains(&PathBuf::from("")));
    assert!(dirs.contains(&PathBuf::from("calendar")));
    assert!(!dirs.contains(&PathBuf::from("obsolete")));
    assert!(dirs.contains(&PathBuf::from("obsolete/child")));
    assert!(!dirs.contains(&PathBuf::from("term")));
    assert!(dirs.contains(&PathBuf::from("term/xterm")));
}

#[test]
fn subdirs_update_dirs_follow_gnu_subdirs_subdirs_filter() {
    let tempdir = test_temp_dir();
    let lisp_root = tempdir.join("lisp");
    fs::create_dir_all(&lisp_root).unwrap();
    for dir in [
        "cedet",
        "cedet/semantic",
        "cedet-extra",
        "leim",
        "leim/quail",
        "leim-extra",
        "org",
        "org/sub",
        "term",
        "term/xterm",
    ] {
        fs::create_dir_all(lisp_root.join(
            ::neomacs_test_env::RelativeTestPath::new(dir).expect("relative test fixture path"),
        ))
        .unwrap();
    }

    let dirs = lisp_dirs_for_subdirs_update(&lisp_root)
        .unwrap()
        .into_iter()
        .map(|path| path.strip_prefix(&lisp_root).unwrap().to_path_buf())
        .collect::<Vec<_>>();

    assert!(dirs.contains(&PathBuf::from("")));
    assert!(dirs.contains(&PathBuf::from("org")));
    assert!(dirs.contains(&PathBuf::from("org/sub")));
    assert!(dirs.contains(&PathBuf::from("term")));
    assert!(dirs.contains(&PathBuf::from("term/xterm")));
    assert!(!dirs.contains(&PathBuf::from("cedet")));
    assert!(!dirs.contains(&PathBuf::from("cedet/semantic")));
    assert!(!dirs.contains(&PathBuf::from("cedet-extra")));
    assert!(!dirs.contains(&PathBuf::from("leim")));
    assert!(!dirs.contains(&PathBuf::from("leim/quail")));
    assert!(!dirs.contains(&PathBuf::from("leim-extra")));
}

#[test]
fn update_subdirs_file_matches_gnu_script_order_and_filters() {
    let tempdir = test_temp_dir();
    let lisp_root = tempdir.join("lisp");
    fs::create_dir_all(&lisp_root).unwrap();
    for dir in [
        ".hidden",
        "=scratch",
        "CVS",
        "Old",
        "RCS",
        "bad.orig",
        "bad.rej",
        "calc",
        "calendar",
        "compiled.elc",
        "obsolete",
        "source.el",
        "term",
        "vc",
        "work~",
    ] {
        fs::create_dir_all(lisp_root.join(
            ::neomacs_test_env::RelativeTestPath::new(dir).expect("relative test fixture path"),
        ))
        .unwrap();
    }

    let change = update_subdirs_file(&lisp_root).unwrap();
    assert_eq!(change, UpdateSubdirsChange::Written);
    assert_eq!(
        fs::read_to_string(lisp_root.join("subdirs.el")).unwrap(),
        update_subdirs_contents("\"vc\" \"calendar\" \"calc\"  \"obsolete\"")
    );
    assert!(!lisp_root.join("subdirs.el~").exists());

    let change = update_subdirs_file(&lisp_root).unwrap();
    assert_eq!(change, UpdateSubdirsChange::Unchanged);
    assert!(!lisp_root.join("subdirs.el~").exists());
}

#[test]
fn update_subdirs_file_removes_stale_file_when_no_subdirs_remain() {
    let tempdir = test_temp_dir();
    let lisp_root = tempdir.join("lisp");
    fs::create_dir_all(&lisp_root).unwrap();
    fs::create_dir_all(lisp_root.join("term")).unwrap();
    fs::write(lisp_root.join("subdirs.el"), "stale\n").unwrap();

    let change = update_subdirs_file(&lisp_root).unwrap();
    assert_eq!(change, UpdateSubdirsChange::Removed);
    assert!(!lisp_root.join("subdirs.el").exists());

    let change = update_subdirs_file(&lisp_root).unwrap();
    assert_eq!(change, UpdateSubdirsChange::Unchanged);
}

#[test]
fn compile_main_sources_follow_gnu_no_byte_compile_filter() {
    let tempdir = test_temp_dir();
    let lisp_root = tempdir.join("lisp");
    fs::create_dir_all(lisp_root.join("sub")).unwrap();
    fs::write(lisp_root.join("a.el"), "").unwrap();
    fs::write(lisp_root.join(".hidden.el"), "").unwrap();
    fs::write(
        lisp_root.join("skip.el"),
        ";;; skip.el -*- no-byte-compile: t -*-\n",
    )
    .unwrap();
    fs::write(
        lisp_root.join("skip-existing.el"),
        ";;; skip-existing.el -*- no-byte-compile: t -*-\n",
    )
    .unwrap();
    fs::write(lisp_root.join("skip-existing.elc"), "").unwrap();
    fs::write(lisp_root.join("sub/b.el"), "").unwrap();

    let sources = compile_main_sources(&lisp_root).unwrap();

    assert_eq!(
        sources,
        vec![
            lisp_root.join("a.el"),
            lisp_root.join("skip-existing.el"),
            lisp_root.join("sub/b.el"),
        ]
    );
}

#[test]
fn compile_main_failure_summary_reports_failed_file_count() {
    assert_eq!(
        compile_main_failure_summary(&["/repo/lisp/simple.el".to_string()]),
        "compile-main failed to byte-compile 1 file"
    );
    assert_eq!(
        compile_main_failure_summary(&[
            "/repo/lisp/simple.el".to_string(),
            "/repo/lisp/calendar/calendar.el".to_string(),
        ]),
        "compile-main failed to byte-compile 2 files"
    );
}

#[test]
fn gnu_no_byte_compile_marker_matches_makefile_grep_shape() {
    use compile_main_rule::gnu_no_byte_compile_marker_line;

    assert!(gnu_no_byte_compile_marker_line(
        ";;; file.el -*- no-byte-compile: t -*-"
    ));
    assert!(gnu_no_byte_compile_marker_line(
        ";; Local Variables: no-byte-compile: t"
    ));
    assert!(gnu_no_byte_compile_marker_line(
        ";; local-no-byte-compile: t"
    ));
    assert!(!gnu_no_byte_compile_marker_line(";; ano-byte-compile: t"));
    assert!(gnu_no_byte_compile_marker_line(
        ";; ano-byte-compile: t; no-byte-compile: t"
    ));
    assert!(!gnu_no_byte_compile_marker_line(
        ";;; file.el -*- no-byte-compile: nil -*-"
    ));
    assert!(!gnu_no_byte_compile_marker_line("(setq no-byte-compile t)"));
    // Ledger 207, the two places this used to be looser than GNU's regexp.
    // `^;` `.*` `[^a-zA-Z]` means the marker cannot begin at index 1: `.*`
    // starts after the anchored `;`, so something must stand between them.
    assert!(!gnu_no_byte_compile_marker_line(";no-byte-compile: t"));
    assert!(gnu_no_byte_compile_marker_line(";;no-byte-compile: t"));
    // `: *t' is spaces, not whitespace -- a tab does not satisfy GNU's grep.
    assert!(!gnu_no_byte_compile_marker_line(";; no-byte-compile:\tt"));
    assert!(gnu_no_byte_compile_marker_line(";; no-byte-compile:   t"));
}

#[test]
fn inject_no_byte_compile_matches_loaddefs_boot_intent() {
    let input = "\
;;; loaddefs.el --- generated -*- lexical-binding:t -*-
;; Local Variables:
;; version-control: never
;; End:
";
    let output = inject_no_byte_compile(input);
    assert!(output.contains(";; Local Variables:\n;; no-byte-compile: t\n"));
}

#[test]
fn validate_primary_loaddefs_accepts_gnu_docstring_layout() {
    let contents = format!(
        "\
;;; loaddefs.el --- generated

{}

\x0c
;;; End of scraped data
;; Local Variables:
;; End:
",
        GNU_EBROWSE_DECLARATION_AUTOLOAD
    );

    validate_primary_loaddefs_contents(&contents).unwrap();
}

#[test]
fn validate_primary_loaddefs_rejects_crlf_output_as_a_gnu_mismatch() {
    let contents = concat!(
        ";;; loaddefs.el --- generated\r\n",
        "\r\n",
        "(autoload 'ebrowse-tags-find-declaration \"ebrowse\"\r\n",
        "\"Find declaration of member at point.\" t)\r\n",
        "\r\n",
        "\x0c\r\n",
        ";;; End of scraped data\r\n",
        ";; Local Variables:\r\n",
        ";; coding: utf-8-emacs-unix\r\n",
        ";; End:\r\n",
    );

    let err = validate_primary_loaddefs_contents(contents).unwrap_err();
    assert!(
        err.to_string().contains("missing GNU end boundary"),
        "CRLF output must remain a surfaced GNU mismatch: {err}"
    );
}

#[test]
fn validate_primary_loaddefs_rejects_moved_docstring_layout() {
    let contents = "\
;;; loaddefs.el --- generated

(autoload 'ebrowse-tags-find-declaration \"ebrowse\" \"\\
 t)

Find declaration of member at point.\"\x0c
;;; End of scraped data
;; Local Variables:
;; End:
";

    let err = validate_primary_loaddefs_contents(contents).unwrap_err();
    assert!(
        err.to_string().contains("moved an ebrowse docstring"),
        "unexpected error: {err}"
    );
}

#[test]
fn compile_first_args_match_gnu_non_native_shape() {
    let args = compile_first_args_for_source(false, Path::new("/tmp/macroexp.el"));
    assert_eq!(
        args,
        vec![
            OsString::from("--batch"),
            OsString::from("-f"),
            OsString::from("batch-byte-compile"),
            OsString::from("/tmp/macroexp.el"),
        ]
    );
}

#[test]
fn compile_first_args_match_gnu_native_shape() {
    let args = compile_first_args_for_source(true, Path::new("/tmp/macroexp.el"));
    assert_eq!(
        args,
        vec![
            OsString::from("--batch"),
            OsString::from("-l"),
            OsString::from("comp"),
            OsString::from("-f"),
            OsString::from("batch-byte-compile"),
            OsString::from("/tmp/macroexp.el"),
        ]
    );
}

#[test]
fn compile_main_args_match_gnu_non_native_shape() {
    let args = compile_main_args_for_source(false, Path::new("/tmp/simple.el"));
    assert_eq!(
        args,
        vec![
            OsString::from("--batch"),
            OsString::from("--no-site-file"),
            OsString::from("--no-site-lisp"),
            OsString::from("--eval"),
            OsString::from("(setq load-prefer-newer t byte-compile-warnings 'all)"),
            OsString::from("--eval"),
            OsString::from("(setq org--inhibit-version-check t)"),
            OsString::from("-f"),
            OsString::from("batch-byte-compile"),
            OsString::from("/tmp/simple.el"),
        ]
    );
}

#[test]
fn compile_main_args_match_gnu_native_shape() {
    let args = compile_main_args_for_source(true, Path::new("/tmp/simple.el"));
    assert_eq!(
        args,
        vec![
            OsString::from("--batch"),
            OsString::from("--no-site-file"),
            OsString::from("--no-site-lisp"),
            OsString::from("--eval"),
            OsString::from("(setq load-prefer-newer t byte-compile-warnings 'all)"),
            OsString::from("--eval"),
            OsString::from("(setq org--inhibit-version-check t)"),
            OsString::from("-l"),
            OsString::from("comp"),
            OsString::from("-f"),
            OsString::from("batch-byte+native-compile"),
            OsString::from("/tmp/simple.el"),
        ]
    );
}

#[test]
fn preloaded_lisp_args_match_gnu_non_native_shape() {
    let args = preloaded_lisp_args_for_source(false, Path::new("/tmp/elisp-mode.el"));
    assert_eq!(
        args,
        vec![
            OsString::from("--batch"),
            OsString::from("--no-site-file"),
            OsString::from("--no-site-lisp"),
            OsString::from("--eval"),
            OsString::from("(setq load-prefer-newer t byte-compile-warnings 'all)"),
            OsString::from("--eval"),
            OsString::from("(setq org--inhibit-version-check t)"),
            OsString::from("-l"),
            OsString::from("bytecomp"),
            OsString::from("-f"),
            OsString::from("byte-compile-refresh-preloaded"),
            OsString::from("-f"),
            OsString::from("batch-byte-compile"),
            OsString::from("/tmp/elisp-mode.el"),
        ]
    );
}

#[test]
fn preloaded_lisp_args_match_gnu_native_shape() {
    let args = preloaded_lisp_args_for_source(true, Path::new("/tmp/elisp-mode.el"));
    assert_eq!(
        args,
        vec![
            OsString::from("--batch"),
            OsString::from("--no-site-file"),
            OsString::from("--no-site-lisp"),
            OsString::from("--eval"),
            OsString::from("(setq load-prefer-newer t byte-compile-warnings 'all)"),
            OsString::from("--eval"),
            OsString::from("(setq org--inhibit-version-check t)"),
            OsString::from("-l"),
            OsString::from("comp"),
            OsString::from("-f"),
            OsString::from("byte-compile-refresh-preloaded"),
            OsString::from("-f"),
            OsString::from("batch-byte+native-compile"),
            OsString::from("/tmp/elisp-mode.el"),
        ]
    );
}

#[test]
fn loaddefs_generation_args_use_gnu_emacs_batch_entrypoint() {
    let loaddefs_gen = Path::new("/repo/lisp/emacs-lisp/loaddefs-gen.el");
    let loaddefs_dirs = vec![
        PathBuf::from("/repo/lisp"),
        PathBuf::from("/repo/lisp/calendar"),
    ];
    let args = loaddefs_generation_args(loaddefs_gen, &loaddefs_dirs);
    let rendered = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();

    assert!(!rendered.contains(&"--eval".to_string()));
    assert!(rendered.contains(&"loaddefs-generate--emacs-batch".to_string()));
    assert_eq!(
        &rendered[rendered.len() - 2..],
        ["/repo/lisp", "/repo/lisp/calendar"]
    );
}

#[test]
fn custom_dependencies_generation_args_match_gnu_shape() {
    let dirs = vec![
        PathBuf::from("/repo/lisp"),
        PathBuf::from("/repo/lisp/calendar"),
    ];
    let args = custom_dependencies_generation_args(
        Path::new("/repo/lisp"),
        Path::new("/repo/lisp/cus-load.el"),
        &dirs,
    );

    assert_eq!(
        args,
        vec![
            OsString::from("--batch"),
            OsString::from("--no-site-file"),
            OsString::from("--no-site-lisp"),
            OsString::from("-l"),
            OsString::from("cus-dep"),
            OsString::from("--eval"),
            OsString::from(
                "(setq generated-custom-dependencies-file (unmsys--file-name \"/repo/lisp/cus-load.el\"))"
            ),
            OsString::from("-f"),
            OsString::from("custom-make-dependencies"),
            OsString::from("/repo/lisp"),
            OsString::from("/repo/lisp/calendar"),
        ]
    );
}

#[test]
fn finder_data_generation_args_match_gnu_shape() {
    let dirs = vec![
        PathBuf::from("/repo/lisp"),
        PathBuf::from("/repo/lisp/calendar"),
    ];
    let args = finder_data_generation_args(
        Path::new("/repo/lisp"),
        Path::new("/repo/lisp/finder-inf.el"),
        &dirs,
    );

    assert_eq!(
        args,
        vec![
            OsString::from("--batch"),
            OsString::from("--no-site-file"),
            OsString::from("--no-site-lisp"),
            OsString::from("-l"),
            OsString::from("finder"),
            OsString::from("--eval"),
            OsString::from(
                "(setq generated-finder-keywords-file (unmsys--file-name \"/repo/lisp/finder-inf.el\"))"
            ),
            OsString::from("-f"),
            OsString::from("finder-compile-keywords-make-dist"),
            OsString::from("/repo/lisp"),
            OsString::from("/repo/lisp/calendar"),
        ]
    );
}

#[test]
fn semantic_grammar_targets_follow_gnu_admin_grammars_makefile() {
    let outputs = SEMANTIC_GRAMMAR_TARGETS
        .iter()
        .map(|target| target.output_rel)
        .collect::<Vec<_>>();

    assert_eq!(
        outputs,
        vec![
            "cedet/semantic/bovine/c-by.el",
            "cedet/semantic/bovine/make-by.el",
            "cedet/semantic/bovine/scm-by.el",
            "cedet/semantic/grammar-wy.el",
            "cedet/semantic/wisent/javat-wy.el",
            "cedet/semantic/wisent/js-wy.el",
            "cedet/semantic/wisent/python-wy.el",
            "cedet/srecode/srt-wy.el",
        ]
    );
}

#[test]
fn semantic_grammar_args_match_gnu_wisent_shape() {
    let args = semantic_grammar_args(
        SemanticGrammarKind::Wisent,
        Path::new("/repo/lisp/cedet/srecode/srt-wy.el"),
        Path::new("/repo/admin/grammars/srecode-template.wy"),
    );

    assert_eq!(
        args,
        vec![
            OsString::from("--batch"),
            OsString::from("--no-site-file"),
            OsString::from("--no-site-lisp"),
            OsString::from("--eval"),
            OsString::from("(setq load-prefer-newer t)"),
            // cl-extra is loaded first so `cl-find-class` is defined on the
            // bootstrap neomacs (GNU relies on the fully-built emacs's autoloads).
            OsString::from("-l"),
            OsString::from("cl-extra"),
            OsString::from("-l"),
            OsString::from("semantic/wisent/grammar"),
            OsString::from("-f"),
            OsString::from("wisent-batch-make-parser"),
            OsString::from("-o"),
            OsString::from("/repo/lisp/cedet/srecode/srt-wy.el"),
            OsString::from("/repo/admin/grammars/srecode-template.wy"),
        ]
    );
}

#[test]
fn leim_generation_args_match_gnu_titdic_shape() {
    let args = leim_generation_args(
        LeimGenerationKind::TitDic,
        Path::new("/repo/lisp/leim/quail"),
        Path::new("/repo/leim/CXTERM-DIC/CCDOSPY.tit"),
        Path::new("/repo/lisp/leim/quail/CCDOSPY.el"),
    );

    assert_eq!(
        args,
        vec![
            OsString::from("--batch"),
            OsString::from("--no-site-file"),
            OsString::from("--no-site-lisp"),
            OsString::from("-l"),
            OsString::from("titdic-cnv"),
            OsString::from("-f"),
            OsString::from("batch-tit-dic-convert"),
            OsString::from("-dir"),
            OsString::from("/repo/lisp/leim/quail"),
            OsString::from("/repo/leim/CXTERM-DIC/CCDOSPY.tit"),
        ]
    );
}

#[test]
fn leim_ext_append_contents_matches_gnu_sed_filter() {
    let input = "\
plain-entry
;comment
;inc one-level
;;inc two-level
";

    assert_eq!(
        leim_ext_append_contents(input),
        "plain-entry\n; one-level\n;; two-level\n"
    );
}

/// **A generator that rewrites a file with identical bytes must not leave it
/// looking newer than the `.elc` compiled from it.**
///
/// The defect this pins, in its measured form: `cargo xtask fresh-build`
/// deletes and regenerates the CEDET semantic grammars, the LEIM tables and
/// the Unicode property tables on every run, and they come back byte for byte
/// the same with a fresh timestamp.  Nothing notices until an `.elc` is
/// compared against its `.el` -- and then everything does at once.  A peer
/// session measured **2,384 suite failures** thirty seconds after a
/// `--no-byte-compile` fresh-build, every one of them ledger 202's refusal
/// firing correctly on a build fault.
///
/// RED before ledger 206, produced exactly the way the fixture below does it:
/// rewrite two `.el` with their own bytes, and both become newer than the
/// `.elc` beside them, so a freshness sweep answers 2 where it should answer 0.
///
/// The guard is not a list of filenames and not per-generator: it captures
/// every `.el` under the tree and undoes the timestamp on any whose content is
/// unchanged, so a generator added later is covered without being registered.
#[test]
fn regenerating_a_lisp_source_with_identical_bytes_does_not_age_its_bytecode() {
    let root = test_temp_dir();
    let lisp = root.join("lisp");
    fs::create_dir_all(lisp.join("cedet/semantic/bovine")).unwrap();

    let unchanged = lisp.join("cedet/semantic/bovine/c-by.el");
    let changed = lisp.join("cedet/semantic/bovine/make-by.el");
    let untouched = lisp.join("subr.el");
    fs::write(
        &unchanged,
        ";; generated\n(provide 'semantic/bovine/c-by)\n",
    )
    .unwrap();
    fs::write(
        &changed,
        ";; generated\n(provide 'semantic/bovine/make-by)\n",
    )
    .unwrap();
    fs::write(&untouched, "(provide 'subr)\n").unwrap();

    // Their bytecode, compiled from exactly those bytes, one second later --
    // which is what a real build leaves behind.
    for source in [&unchanged, &changed, &untouched] {
        let compiled = source.with_extension("elc");
        fs::write(&compiled, "bytecode\n").unwrap();
        let stamp =
            fs::metadata(source).unwrap().modified().unwrap() + std::time::Duration::from_secs(1);
        fs::File::options()
            .write(true)
            .open(&compiled)
            .unwrap()
            .set_modified(stamp)
            .unwrap();
    }

    let captured = UnchangedSourceMtimes::capture(&lisp).unwrap();

    // The generators run.  One rewrites its output with the SAME bytes, one
    // with different bytes, and one is not regenerated at all.  Every rewrite
    // lands after the `.elc`, as a real regeneration does.
    let later =
        fs::metadata(&unchanged).unwrap().modified().unwrap() + std::time::Duration::from_secs(60);
    for (path, contents) in [
        (
            &unchanged,
            ";; generated\n(provide 'semantic/bovine/c-by)\n",
        ),
        (
            &changed,
            ";; generated\n(provide 'semantic/bovine/make-by)\n;; new\n",
        ),
    ] {
        fs::write(path, contents).unwrap();
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(later)
            .unwrap();
    }

    assert_eq!(
        stale_bytecode_count(&lisp),
        2,
        "the fixture must reproduce the defect before the guard runs, or the \
         assertion below proves nothing"
    );

    let restored = captured.restore_unchanged().unwrap();

    assert_eq!(
        restored.len(),
        1,
        "exactly the identical rewrite is undone; the real change and the file \
         nothing touched are left alone"
    );
    assert_eq!(
        stale_bytecode_count(&lisp),
        1,
        "only the file whose CONTENT changed may be newer than its bytecode"
    );
    assert!(
        fs::metadata(&changed).unwrap().modified().unwrap()
            > fs::metadata(changed.with_extension("elc"))
                .unwrap()
                .modified()
                .unwrap(),
        "a genuinely regenerated file must keep its new timestamp, or the next \
         build would not recompile it"
    );
}

/// The capture reads the whole tree, not a registry, so a generated file
/// nobody listed is still covered.
#[test]
fn the_mtime_capture_covers_every_el_under_the_tree_and_no_elc() {
    let root = test_temp_dir();
    let lisp = root.join("lisp");
    fs::create_dir_all(lisp.join("international")).unwrap();
    fs::create_dir_all(lisp.join("nested/deeper")).unwrap();
    fs::write(lisp.join("international/uni-name.el"), "(provide 'x)\n").unwrap();
    fs::write(
        lisp.join("nested/deeper/never-registered.el"),
        "(provide 'y)\n",
    )
    .unwrap();
    fs::write(lisp.join("international/uni-name.elc"), "bytecode\n").unwrap();

    let captured = UnchangedSourceMtimes::capture(&lisp).unwrap();
    let mut captured_paths: Vec<PathBuf> = captured.entries.keys().cloned().collect();
    captured_paths.sort();
    assert_eq!(
        captured_paths,
        vec![
            lisp.join("international/uni-name.el"),
            lisp.join("nested/deeper/never-registered.el"),
        ],
        "every .el and no .elc: a recompiled .elc legitimately gets a new \
         timestamp, and restoring an old one could make it older than the .el \
         it was just compiled from"
    );
}

/// Regression: generated `.el` files with NO `.elc` sibling (such as
/// `uni-*.el` and `charprop.el`) must NOT have their mtimes rolled backwards
/// below a newer intermediate input (e.g. `admin/unidata/unidata.txt`), which
/// otherwise causes every subsequent incremental build to regenerate all 18
/// Unicode files forever (~5-6s per build).
#[test]
fn unchanged_mtime_restore_does_not_roll_back_no_bytecode_generated_el_into_rebuild_loop() {
    let root = test_temp_dir();
    let admin = root.join("admin/unidata");
    let intl = root.join("lisp/international");
    fs::create_dir_all(&admin).unwrap();
    fs::create_dir_all(&intl).unwrap();

    let unidata_txt = admin.join("unidata.txt");
    let uni_name = intl.join("uni-name.el");
    fs::write(&uni_name, ";; uni-name bytes\n").unwrap();
    // Simulate a tree where unidata.txt is newer than uni-name.el (and
    // uni-name.el has NO .elc sibling, matching GNU Emacs).
    write_file_newer_than(&unidata_txt, "(#x0041 \"A\")\n", &uni_name);
    assert!(
        generated_file_needs_rebuild(&uni_name, std::slice::from_ref(&unidata_txt)),
        "precondition: uni-name.el starts older than unidata.txt"
    );

    let captured = UnchangedSourceMtimes::capture(&root.join("lisp")).unwrap();
    // Generator rewrites uni-name.el with IDENTICAL bytes and a fresh mtime
    // strictly newer than unidata.txt (so the digest check matches and ONLY the
    // `.elc`-sibling filter prevents rolling its mtime backwards).
    let unidata_mtime = fs::metadata(&unidata_txt).unwrap().modified().unwrap();
    let fresh_mtime = unidata_mtime + std::time::Duration::from_secs(2);
    fs::write(&uni_name, ";; uni-name bytes\n").unwrap();
    fs::File::options()
        .write(true)
        .open(&uni_name)
        .unwrap()
        .set_modified(fresh_mtime)
        .unwrap();
    let restored = captured.restore_unchanged().unwrap();
    assert_eq!(
        restored.len(),
        0,
        "generated .el with no .elc sibling must not have its mtime rolled back"
    );
    assert!(
        !generated_file_needs_rebuild(&uni_name, std::slice::from_ref(&unidata_txt)),
        "uni-name.el must stay newer than unidata.txt so the next incremental build settles"
    );

    // Also verify run_sed_unicode_data_to_output preserves mtime when bytes are
    // identical (write-if-changed).
    let unicode_data = admin.join("UnicodeData.txt");
    fs::write(&unicode_data, "0041;LATIN CAPITAL LETTER A\n").unwrap();
    let options = FreshBuildOptions::parse_with_env(
        root.path().to_path_buf(),
        ["--profile", "dev"].into_iter().map(OsString::from),
        ParseEnv::default(),
    )
    .unwrap();
    run_sed_unicode_data_to_output(&options, &unicode_data, &unidata_txt).unwrap();
    let first_mtime = fs::metadata(&unidata_txt).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    run_sed_unicode_data_to_output(&options, &unicode_data, &unidata_txt).unwrap();
    let second_mtime = fs::metadata(&unidata_txt).unwrap().modified().unwrap();
    assert_eq!(
        first_mtime, second_mtime,
        "identical sed output must not rewrite admin/unidata/unidata.txt or bump its mtime"
    );

    // Calling make_output_writable on an already-writable file must be a no-op
    // so it does not bump POSIX ctime on unchanged generated sources (such as
    // charscript.el / emoji-zwj.el) and trigger spurious loaddefs rescans.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let before = fs::metadata(&unidata_txt).unwrap();
        let before_ctime = (before.ctime(), before.ctime_nsec());
        std::thread::sleep(std::time::Duration::from_millis(20));
        make_output_writable(&options, &unidata_txt).unwrap();
        let after = fs::metadata(&unidata_txt).unwrap();
        let after_ctime = (after.ctime(), after.ctime_nsec());
        assert_eq!(
            before_ctime, after_ctime,
            "make_output_writable must not chmod (bump ctime) when the file is already writable"
        );
    }
}

// ---------------------------------------------------------------------------
// Ledger 207: a `.elc` may only be deleted by a run that will put it back.
// ---------------------------------------------------------------------------

/// **`--no-byte-compile` must not delete bytecode nothing will recompile.**
///
/// `remove_stale_lisp_bytecode`, the bootstrap-clean sweep, has always been
/// behind `if !options.no_byte_compile`.  Two loaddefs cleanup steps were
/// written later and were not: primary and secondary loaddefs had their `.elc`
/// deleted unconditionally, while `run_compile_main` -- the only thing that
/// recreates them -- is gated.
/// So a `--no-byte-compile` run left the whole generated loaddefs set as `.el`
/// with no `.elc`, permanently, and every later `load` of one of them takes
/// `load-with-code-conversion` and rewrites `last-coding-system-used` under
/// its caller (`src/lread.c:1400-1418` -> `src/fileio.c:5172`).
///
/// That is not hypothetical: it is the state a peer session was standing in
/// when `oracle_load_auto_detects_iso_2022_source_without_a_valid_cookie`
/// failed for months, because the missing-lexbind-cookie warning pulls
/// `warnings` -> `icons` -> `cl-lib` -> `cl-loaddefs` *inside* the load being
/// measured.  Ledger 206 §9.2 measured the deletion at 19 files and recorded
/// it; this is the guard.
///
/// RED before ledger 207.
#[test]
fn a_no_byte_compile_run_deletes_no_bytecode_it_will_not_put_back() {
    let repo = test_temp_dir();
    let lisp = repo.join("lisp");
    fs::create_dir_all(lisp.join("emacs-lisp")).unwrap();
    fs::create_dir_all(lisp.join("org")).unwrap();

    // The primary set, plus two secondaries, each as GNU ships it: a generated
    // `.el` with its `.elc` beside it.  `theme-loaddefs.el` is the one file
    // GNU deliberately leaves uncompiled, and it says so itself.
    let pairs = [
        "loaddefs",
        "emacs-lisp/cl-loaddefs",
        "org/org-loaddefs",
        "dired-loaddefs",
    ];
    for stem in pairs {
        fs::write(
            lisp.join(
                ::neomacs_test_env::RelativeTestPath::new(format!("{stem}.el"))
                    .expect("relative test fixture path"),
            ),
            ";; generated\n",
        )
        .unwrap();
        fs::write(
            lisp.join(
                ::neomacs_test_env::RelativeTestPath::new(format!("{stem}.elc"))
                    .expect("relative test fixture path"),
            ),
            ";ELC\n",
        )
        .unwrap();
    }
    fs::write(
        lisp.join("theme-loaddefs.el"),
        ";; Local Variables:\n;; no-byte-compile: t\n;; End:\n",
    )
    .unwrap();

    let options = FreshBuildOptions {
        repo_root: repo.path().to_path_buf(),
        runtime_root: repo.path().to_path_buf(),
        bin_dir: repo.join("target/release"),
        profile: BuildProfile::Release,
        production_capabilities: ProductionCapabilities::for_host().unwrap(),
        cargo_jobs: CargoJobBudget::Inherit,
        dry_run: false,
        check: false,
        bootstrap_clean_mode: BootstrapCleanMode::Auto,
        native_comp: false,
        skip_build: false,
        no_byte_compile: true,
        features: Vec::new(),
        aot_preload: AotPreloadMode::Disabled,
    };
    let paths = PipelinePaths {
        lisp_root: lisp.clone(),
        ..pipeline_paths(&options)
    };
    let plan = BytecodePlan::of(&options);

    remove_primary_loaddefs_for_scan_mode(
        &plan,
        LoaddefsScanMode::IncrementalUpdate,
        &options,
        &paths,
        &lisp.join("loaddefs.el"),
        &lisp.join("theme-loaddefs.el"),
    )
    .unwrap();
    let orphaned = pairs
        .iter()
        .filter(|stem| !lisp.join(format!("{stem}.elc")).is_file())
        .map(|stem| (*stem).to_string())
        .collect::<Vec<_>>();

    assert_eq!(
        orphaned,
        Vec::<String>::new(),
        "a --no-byte-compile run deleted bytecode it will never recompile; \
         those files now load as source through load-with-code-conversion, \
         which rewrites last-coding-system-used under whatever called `load'"
    );
}

/// On a run that WILL recompile, primary `.elc` files must go, while secondary
/// loaddefs remain as inputs until the scrape has completed.
///
/// Green before ledger 207 -- it states the behaviour the guard must not
/// break, and without it "never delete anything" would satisfy both.
#[test]
fn a_recompiling_run_clears_primary_but_keeps_secondary_loaddefs_bytecode() {
    let repo = test_temp_dir();
    let lisp = repo.join("lisp");
    fs::create_dir_all(lisp.join("emacs-lisp")).unwrap();
    fs::create_dir_all(lisp.join("org")).unwrap();
    for stem in ["loaddefs", "emacs-lisp/cl-loaddefs", "org/org-loaddefs"] {
        fs::write(
            lisp.join(
                ::neomacs_test_env::RelativeTestPath::new(format!("{stem}.el"))
                    .expect("relative test fixture path"),
            ),
            ";; generated\n",
        )
        .unwrap();
        fs::write(
            lisp.join(
                ::neomacs_test_env::RelativeTestPath::new(format!("{stem}.elc"))
                    .expect("relative test fixture path"),
            ),
            ";ELC\n",
        )
        .unwrap();
    }
    fs::write(lisp.join("theme-loaddefs.el"), ";; no-byte-compile: t\n").unwrap();

    let options = FreshBuildOptions {
        repo_root: repo.path().to_path_buf(),
        runtime_root: repo.path().to_path_buf(),
        bin_dir: repo.join("target/release"),
        profile: BuildProfile::Release,
        production_capabilities: ProductionCapabilities::for_host().unwrap(),
        cargo_jobs: CargoJobBudget::Inherit,
        dry_run: false,
        check: false,
        bootstrap_clean_mode: BootstrapCleanMode::ForceBootstrapClean,
        native_comp: false,
        skip_build: false,
        no_byte_compile: false,
        features: Vec::new(),
        aot_preload: AotPreloadMode::Disabled,
    };
    let paths = PipelinePaths {
        lisp_root: lisp.clone(),
        ..pipeline_paths(&options)
    };
    let plan = BytecodePlan::of(&options);

    remove_primary_loaddefs_for_scan_mode(
        &plan,
        LoaddefsScanMode::IncrementalUpdate,
        &options,
        &paths,
        &lisp.join("loaddefs.el"),
        &lisp.join("theme-loaddefs.el"),
    )
    .unwrap();
    assert!(!lisp.join("loaddefs.elc").is_file());
    assert!(!lisp.join("emacs-lisp/cl-loaddefs.elc").is_file());
    assert!(lisp.join("org/org-loaddefs.elc").is_file());
}

/// **Secondary loaddefs are inputs to the full autoload scrape, not merely
/// stale outputs.**
///
/// GNU's `autoloads-force` removes only `lisp/loaddefs.el`.  In particular it
/// leaves `net/tramp-loaddefs.el` loadable because `tramp-compat.el` requires
/// that generated seed while the scraper loads Tramp to expand its custom
/// autoload macros.  On Darwin, deleting the seed makes the load reach
/// `tramp-integration.el` before `tramp-local-host-names` has been defined and
/// fail with `(void-variable tramp-local-host-names)`.
///
/// Keep both source and bytecode until the producer has completed.  If stale
/// secondary outputs ever need pruning, that must be a post-success operation
/// driven by the producer's output manifest, never a pre-scrape filename scan.
///
/// RED before the loaddefs lifecycle fix.
#[test]
fn full_loaddefs_regeneration_keeps_secondary_bootstrap_seeds_loadable() {
    let repo = test_temp_dir();
    let lisp = repo.join("lisp");
    fs::create_dir_all(lisp.join("net")).unwrap();
    fs::write(lisp.join("loaddefs.el"), ";; generated primary\n").unwrap();
    fs::write(lisp.join("loaddefs.elc"), ";ELC\n").unwrap();
    fs::write(
        lisp.join("net/tramp-loaddefs.el"),
        "(defvar tramp-local-host-names nil)\n",
    )
    .unwrap();
    fs::write(lisp.join("net/tramp-loaddefs.elc"), ";ELC\n").unwrap();

    let options = FreshBuildOptions {
        repo_root: repo.path().to_path_buf(),
        runtime_root: repo.path().to_path_buf(),
        bin_dir: repo.join("target/release"),
        profile: BuildProfile::Release,
        production_capabilities: ProductionCapabilities::for_host().unwrap(),
        cargo_jobs: CargoJobBudget::Inherit,
        dry_run: false,
        check: false,
        bootstrap_clean_mode: BootstrapCleanMode::ForceBootstrapClean,
        native_comp: false,
        skip_build: false,
        no_byte_compile: false,
        features: Vec::new(),
        aot_preload: AotPreloadMode::Disabled,
    };
    let paths = PipelinePaths {
        lisp_root: lisp.clone(),
        ..pipeline_paths(&options)
    };
    let plan = BytecodePlan::of(&options);

    remove_primary_loaddefs_for_scan_mode(
        &plan,
        LoaddefsScanMode::IncrementalUpdate,
        &options,
        &paths,
        &lisp.join("loaddefs.el"),
        &lisp.join("theme-loaddefs.el"),
    )
    .unwrap();
    assert!(!lisp.join("loaddefs.el").exists());
    assert!(
        lisp.join("net/tramp-loaddefs.el").is_file(),
        "the source seed must remain loadable throughout the scrape"
    );
    assert!(
        lisp.join("net/tramp-loaddefs.elc").is_file(),
        "the compiled seed must remain loadable throughout the scrape"
    );
}

/// **GNU's `compile-main` rule has one home.**
///
/// `compile_main_should_consider` used to re-spell GNU's grep here while the
/// same question went unasked everywhere else.  Ledger 206's lesson was that
/// two producers of one fact is the defect; this is the same shape for a
/// predicate rather than a file, so xtask and the tree scan in `neovm-core`
/// now read `crates/neovm-core/build_support/compile_main_rule.rs`.
///
/// RED before ledger 207: the module did not exist.
#[test]
fn compile_main_reads_gnus_rule_from_the_shared_module() {
    use compile_main_rule::BytecodeCoverage;

    let repo = test_temp_dir();
    let lisp = repo.join("lisp");
    fs::create_dir_all(&lisp).unwrap();
    fs::write(lisp.join("plain.el"), ";;; plain.el\n").unwrap();
    fs::write(
        lisp.join("exempt.el"),
        ";;; exempt -*- no-byte-compile: t -*-\n",
    )
    .unwrap();
    fs::write(
        lisp.join("kept.el"),
        ";;; kept -*- no-byte-compile: t -*-\n",
    )
    .unwrap();
    fs::write(lisp.join("kept.elc"), ";ELC\n").unwrap();

    assert_eq!(
        BytecodeCoverage::of(&lisp.join("plain.el")).unwrap(),
        BytecodeCoverage::MissingBytecode
    );
    assert_eq!(
        BytecodeCoverage::of(&lisp.join("exempt.el")).unwrap(),
        BytecodeCoverage::ExemptBySourceCookie
    );
    // GNU's `test ! -f $${el}c &&` short-circuits, so a file that already has
    // a `.elc` is compiled again whatever its own text says.
    assert_eq!(
        BytecodeCoverage::of(&lisp.join("kept.el")).unwrap(),
        BytecodeCoverage::Compiled {
            compiled: lisp.join("kept.elc")
        }
    );

    assert!(compile_main_should_consider(&lisp.join("plain.el")).unwrap());
    assert!(!compile_main_should_consider(&lisp.join("exempt.el")).unwrap());
    assert!(compile_main_should_consider(&lisp.join("kept.el")).unwrap());
}
