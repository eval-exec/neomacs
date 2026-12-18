#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::support::*;
use crate::*;

#[test]
fn executable_fingerprint_patch_is_idempotent() {
    let tempdir = test_temp_dir();
    let binary = tempdir.join("neomacs");
    let mut contents = b"prefix".to_vec();
    contents.extend_from_slice(FINGERPRINT_MAGIC_START);
    contents.extend_from_slice(FINGERPRINT_PLACEHOLDER);
    contents.extend_from_slice(FINGERPRINT_MAGIC_END);
    contents.extend_from_slice(b"suffix");
    fs::write(&binary, contents).unwrap();

    let first = executable_fingerprint(binary.as_path()).unwrap();
    patch_executable_fingerprint(&binary, &first).unwrap();
    let patched_once = fs::read(&binary).unwrap();

    let second = executable_fingerprint(binary.as_path()).unwrap();
    assert_eq!(first, second);
    patch_executable_fingerprint(&binary, &second).unwrap();
    assert_eq!(patched_once, fs::read(&binary).unwrap());
}

#[test]
fn executable_fingerprint_patches_all_records() {
    let tempdir = test_temp_dir();
    let binary = tempdir.join("neomacs");
    let mut contents = Vec::new();
    for label in [b"one".as_slice(), b"two".as_slice()] {
        contents.extend_from_slice(label);
        contents.extend_from_slice(FINGERPRINT_MAGIC_START);
        contents.extend_from_slice(FINGERPRINT_PLACEHOLDER);
        contents.extend_from_slice(FINGERPRINT_MAGIC_END);
    }
    fs::write(&binary, contents).unwrap();

    let fingerprint = [0xA5; 32];
    patch_executable_fingerprint(&binary, &fingerprint).unwrap();
    let patched = fs::read(&binary).unwrap();

    for slot in executable_fingerprint_slots(&patched) {
        assert_eq!(&patched[slot..slot + 32], &fingerprint);
    }
}

#[test]
fn executable_role_copy_replaces_existing_file() {
    let tempdir = test_temp_dir();
    let source = tempdir.join("neomacs");
    let destination = tempdir.join("neomacs-temacs");
    fs::write(&source, b"primary executable").unwrap();
    fs::write(&destination, b"stale role executable").unwrap();

    copy_executable_role_image(&source, &destination).unwrap();

    assert_eq!(fs::read(&destination).unwrap(), b"primary executable");
}

#[cfg(unix)]
#[test]
fn executable_role_copy_breaks_existing_hardlink() {
    let tempdir = test_temp_dir();
    let source = tempdir.join("neomacs");
    let cargo_dep_artifact = tempdir.join("deps-neomacs-temacs");
    let destination = tempdir.join("neomacs-temacs");
    fs::write(&source, b"primary executable").unwrap();
    fs::write(&cargo_dep_artifact, b"old cargo artifact").unwrap();
    fs::hard_link(&cargo_dep_artifact, &destination).unwrap();

    copy_executable_role_image(&source, &destination).unwrap();

    assert_eq!(fs::read(&destination).unwrap(), b"primary executable");
    assert_eq!(
        fs::read(&cargo_dep_artifact).unwrap(),
        b"old cargo artifact"
    );
}

#[test]
fn executable_name_uses_platform_suffix() {
    assert_eq!(
        executable_name("neomacs"),
        format!("neomacs{}", std::env::consts::EXE_SUFFIX)
    );
}

#[test]
fn cargo_program_uses_path_lookup() {
    let cargo = cargo_program();
    assert!(cargo.is_absolute(), "{}", cargo.display());
    assert_eq!(
        cargo.file_name().unwrap(),
        executable_name("cargo").as_str()
    );
}

#[test]
fn resolve_program_on_path_returns_absolute_path_from_path() {
    let tempdir = test_temp_dir();
    let bin = tempdir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let cargo = bin.join(
        ::neomacs_test_env::RelativeTestPath::new(executable_name("cargo"))
            .expect("relative test fixture path"),
    );
    fs::write(&cargo, "").unwrap();

    assert_eq!(
        resolve_program_on_path("cargo", Some(bin.as_os_str()), Path::new("/unused")).unwrap(),
        cargo
    );
}

#[cfg(windows)]
#[test]
fn resolve_program_on_path_uses_pathext_before_extensionless_files() {
    let tempdir = test_temp_dir();
    let bin = tempdir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(bin.join("gunzip"), "not a Windows executable").unwrap();
    let gunzip_exe = bin.join("gunzip.exe");
    fs::write(&gunzip_exe, "").unwrap();

    assert_eq!(
        resolve_program_on_path("gunzip", Some(bin.as_os_str()), Path::new("/unused")).unwrap(),
        gunzip_exe
    );
}

#[test]
fn outer_cargo_env_filter_strips_package_build_vars_only() {
    for key in [
        "CARGO",
        "CARGO_BIN_EXE_xtask",
        "CARGO_CFG_TARGET_OS",
        "CARGO_CRATE_NAME",
        "CARGO_FEATURE_DEFAULT",
        "CARGO_MANIFEST_DIR",
        "CARGO_MANIFEST_LINKS",
        "CARGO_MANIFEST_PATH",
        "CARGO_PKG_NAME",
        "CARGO_PRIMARY_PACKAGE",
        "OUT_DIR",
    ] {
        assert!(should_remove_outer_cargo_env(OsStr::new(key)), "{key}");
    }

    for key in [
        "CARGO_BUILD_JOBS",
        "CARGO_HOME",
        "CARGO_NET_OFFLINE",
        "CARGO_PROFILE_RELEASE_LTO",
        "CARGO_TARGET_DIR",
        "CARGO_TERM_COLOR",
        "RUSTFLAGS",
    ] {
        assert!(!should_remove_outer_cargo_env(OsStr::new(key)), "{key}");
    }
}

#[test]
fn build_time_emacs_env_filter_covers_lisp_and_native_load_paths() {
    assert_eq!(
        BUILD_TIME_EMACS_ENV_VARS,
        ["EMACSLOADPATH", "EMACSNATIVELOADPATH"]
    );

    let mut command = Command::new("neomacs");
    for key in BUILD_TIME_EMACS_ENV_VARS {
        command.env(key, "/user/profile");
    }
    remove_build_time_emacs_env(&mut command);

    for key in BUILD_TIME_EMACS_ENV_VARS {
        assert!(
            command
                .get_envs()
                .any(|(candidate, value)| candidate == key && value.is_none()),
            "{key} should be explicitly removed from build subprocesses"
        );
    }
}

#[test]
fn unidata_generated_lisp_file_names_match_gnu_makefile_shape() {
    let contents = r#"
(defconst unidata-file-alist
  '(
    ("uni-name.el"
     name
     1)
    ("uni-category.el"
     category
     2)
    ("not-generated.el"
     ignored)
    ("uni-special-uppercase.el"
     special)))
"#;

    assert_eq!(
        unidata_generated_lisp_file_names_from_str(contents),
        vec![
            "uni-category.el".to_string(),
            "uni-name.el".to_string(),
            "uni-special-uppercase.el".to_string(),
        ]
    );
}

#[test]
fn unidata_generator_args_use_gnu_batch_shape() {
    let args = unidata_generator_args(
        &OsString::from("/repo/admin/unidata"),
        &OsString::from("/repo/admin/unidata/unidata-gen.el"),
        "unidata-gen-file",
    );

    assert_eq!(
        args,
        vec![
            OsString::from("--batch"),
            OsString::from("--no-site-file"),
            OsString::from("--no-site-lisp"),
            OsString::from("-L"),
            OsString::from("/repo/admin/unidata"),
            OsString::from("-l"),
            OsString::from("/repo/admin/unidata/unidata-gen.el"),
            OsString::from("-f"),
            OsString::from("unidata-gen-file"),
        ]
    );
}

#[test]
fn generated_unidata_source_files_match_gnu_gen_clean_shape() {
    let tempdir = test_temp_dir();
    let repo = tempdir.join("repo");
    let lisp = repo.join("lisp");
    let admin = repo.join("admin/unidata");
    fs::create_dir_all(&admin).unwrap();
    fs::write(
        admin.join("unidata-gen.el"),
        r#"
(defconst unidata-file-alist
  '(
    ("uni-name.el"
     name)
    ("uni-category.el"
     category)))
"#,
    )
    .unwrap();
    let options = FreshBuildOptions {
        repo_root: repo.clone(),
        runtime_root: repo.clone(),
        bin_dir: repo.join("target/debug"),
        profile: BuildProfile::Debug,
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
        admin_unidata_root: admin.clone(),
        ..pipeline_paths(&options)
    };

    let files = generated_unidata_source_files(&paths).unwrap();

    assert!(files.contains(&lisp.join("international/charscript.el")));
    assert!(files.contains(&lisp.join("international/emoji-zwj.el")));
    assert!(files.contains(&lisp.join("international/charprop.el")));
    assert!(files.contains(&lisp.join("international/uni-name.el")));
    assert!(files.contains(&lisp.join("international/uni-category.el")));
    assert!(files.contains(&lisp.join("international/emoji-labels.el")));
    assert!(files.contains(&lisp.join("international/idna-mapping.el")));
    assert!(files.contains(&lisp.join("international/uni-confusable.el")));
    assert!(files.contains(&lisp.join("international/uni-scripts.el")));
}

#[test]
fn generated_unidata_admin_files_match_gnu_clean_shape() {
    let options = parse_options(&["--release"]);
    let paths = pipeline_paths(&options);

    assert_eq!(
        generated_unidata_admin_files(&paths),
        vec![
            PathBuf::from("/repo/admin/unidata/unidata.txt"),
            PathBuf::from("/repo/admin/unidata/unidata-gen.elc"),
            PathBuf::from("/repo/admin/unidata/uvs.elc"),
        ]
    );
}

/// Cargo publishes `target/<profile>/<bin>` as a hard link to its
/// `deps/<bin>-<hash>` artifact and re-links that path on a plain build, fresh
/// or not. The fingerprint patch must therefore write through the shared
/// inode: re-linking the same inode keeps the patch, while a rename-replaced
/// path is overwritten by the unpatched artifact on the next `cargo build`.
#[cfg(unix)]
#[test]
fn fingerprint_patch_survives_a_plain_cargo_build_only_in_place() {
    use std::os::unix::fs::MetadataExt;

    let fixture = test_temp_dir();
    let project = fixture.join("fingerprint-toy");
    fs::create_dir_all(project.join("src")).unwrap();
    fs::write(
        project.join("Cargo.toml"),
        "[package]\nname = \"fp-toy\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n\
         [[bin]]\nname = \"fp-toy\"\npath = \"src/main.rs\"\n\n[workspace]\n",
    )
    .unwrap();
    fs::write(
        project.join("src/main.rs"),
        "fn main() { println!(\"toy\"); }\n",
    )
    .unwrap();
    let cargo = std::env::var_os("CARGO").map_or_else(|| OsString::from("cargo"), OsString::from);
    let build = || {
        let status = std::process::Command::new(&cargo)
            .args(["build", "--offline", "--quiet"])
            .current_dir(&project)
            .env("CARGO_TARGET_DIR", project.join("target"))
            .status()
            .expect("run cargo build");
        assert!(status.success(), "cargo build failed");
    };
    build();

    let binary = project.join("target/debug/fp-toy");
    let dep = fs::read_dir(project.join("target/debug/deps"))
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("fp_toy-"))
        })
        .expect("cargo keeps the bin unit in deps/");
    assert_eq!(
        fs::metadata(&binary).unwrap().ino(),
        fs::metadata(&dep).unwrap().ino(),
        "cargo publishes the bin as a hard link to its deps artifact"
    );

    let fingerprint = [0xAB_u8; 32];
    patch_executable_fingerprint_slots(&binary, &[0], &fingerprint).unwrap();
    build();
    assert_eq!(
        &fs::read(&binary).unwrap()[..32],
        &fingerprint,
        "an in-place patch writes through cargo's inode and survives a plain build"
    );

    // Red control: a rename-replaced path has a new inode, so cargo re-links
    // the unpatched deps artifact over it.
    let control = fixture.join("rename-control");
    fs::copy(&binary, &control).unwrap();
    let mut bytes = fs::read(&control).unwrap();
    bytes[0..32].copy_from_slice(&[0xCD_u8; 32]);
    fs::write(&control, &bytes).unwrap();
    fs::rename(&control, &binary).unwrap();
    build();
    assert_ne!(
        &fs::read(&binary).unwrap()[..32],
        &[0xCD_u8; 32],
        "cargo re-links the unpatched artifact over a rename-replaced path"
    );
}

fn write_fake_fingerprint_binary(path: &Path, payload: &[u8]) {
    let mut contents = payload.to_vec();
    contents.extend_from_slice(FINGERPRINT_MAGIC_START);
    contents.extend_from_slice(FINGERPRINT_PLACEHOLDER);
    contents.extend_from_slice(FINGERPRINT_MAGIC_END);
    contents.extend_from_slice(b"tail");
    fs::write(path, contents).unwrap();
}

#[test]
fn patch_primary_executable_and_role_sync_reuse_unchanged_binaries() {
    let fixture = test_temp_dir();
    let bin_dir = fixture.join("target/debug");
    fs::create_dir_all(&bin_dir).unwrap();
    let options = FreshBuildOptions::parse_with_env(
        fixture.path().to_path_buf(),
        ["--profile", "dev", "--bin-dir", bin_dir.to_str().unwrap()]
            .into_iter()
            .map(OsString::from),
        ParseEnv::default(),
    )
    .unwrap();
    let paths = pipeline_paths(&options);
    write_fake_fingerprint_binary(&paths.final_bin, b"binary-v1");

    // First run patches in place and copies both role executables.
    let first = patch_primary_executable_fingerprint(&options, &paths).unwrap();
    assert!(first.state.was_mutated());
    let fp1 = first.state.fingerprint().unwrap();
    let sync1 = copy_executable_role_images(&options, &paths, &first).unwrap();
    assert_eq!(sync1.temacs, RoleImageSyncOutcome::Copied);
    assert_eq!(sync1.bootstrap, RoleImageSyncOutcome::Copied);

    let mtime_after_first = fs::metadata(&paths.final_bin).unwrap().modified().unwrap();

    // Second run sees AlreadyCurrent (no write, mtime preserved) and reuses both role images.
    let second = patch_primary_executable_fingerprint(&options, &paths).unwrap();
    assert_eq!(
        second.state,
        FingerprintPatchState::AlreadyCurrent { fingerprint: fp1 }
    );
    assert!(!second.state.was_mutated());
    assert_eq!(
        fs::metadata(&paths.final_bin).unwrap().modified().unwrap(),
        mtime_after_first,
        "AlreadyCurrent must not touch final_bin mtime"
    );
    let sync2 = copy_executable_role_images(&options, &paths, &second).unwrap();
    assert_eq!(sync2.temacs, RoleImageSyncOutcome::AlreadyCurrent);
    assert_eq!(sync2.bootstrap, RoleImageSyncOutcome::AlreadyCurrent);

    // Replacing a role image with a hard link to final_bin must be rejected and broken.
    #[cfg(unix)]
    {
        fs::remove_file(&paths.temacs).unwrap();
        fs::hard_link(&paths.final_bin, &paths.temacs).unwrap();
        let sync3 = copy_executable_role_images(&options, &paths, &second).unwrap();
        assert_eq!(sync3.temacs, RoleImageSyncOutcome::Copied);
        assert_eq!(sync3.bootstrap, RoleImageSyncOutcome::AlreadyCurrent);
    }

    // Rebuilding final_bin with new bytes triggers a fresh patch and role copies.
    write_fake_fingerprint_binary(&paths.final_bin, b"binary-v2-changed");
    let third = patch_primary_executable_fingerprint(&options, &paths).unwrap();
    assert!(third.state.was_mutated());
    assert_ne!(third.state.fingerprint().unwrap(), fp1);
    let sync4 = copy_executable_role_images(&options, &paths, &third).unwrap();
    assert_eq!(sync4.temacs, RoleImageSyncOutcome::Copied);
    assert_eq!(sync4.bootstrap, RoleImageSyncOutcome::Copied);
}

#[test]
fn pdump_plan_skips_unused_bootstrap_and_reuses_current_final_pdump() {
    use bootstrap_inputs::{InvalidationDomain, InvalidationSet};

    let (root, lisp, options, paths) = bootstrap_escalation_fixture();
    write_fake_fingerprint_binary(&paths.final_bin, b"neomacs-bin");
    let patched = patch_primary_executable_fingerprint(&options, &paths).unwrap();
    copy_executable_role_images(&options, &paths, &patched).unwrap();
    let fp = patched.state.fingerprint().unwrap();

    fs::write(lisp.join("subdirs.el"), ";; subdirs\n").unwrap();
    fs::write(lisp.join("loaddefs.el"), ";; loaddefs\n").unwrap();
    fs::write(lisp.join("theme-loaddefs.el"), ";; theme\n").unwrap();

    let clean_plan = BytecodePlan::scoped_for_test(InvalidationSet::EMPTY);

    // 1. With zero bootstrap consumers, pbootstrap is skipped even when no
    //    bootstrap pdump exists (GNU src/Makefile.in:951 order-only rule).
    let no_work = BootstrapConsumerWork::default();
    assert_eq!(
        plan_bootstrap_pdump(&options, &paths, &patched, &clean_plan, &no_work, &[]).unwrap(),
        DumpDecision::SkipUnusedBootstrap
    );

    // 2. When a bootstrap consumer DOES need bootstrap-neomacs, a missing
    //    bootstrap pdump triggers Rebuild; creating a fresh matching pair
    //    switches it to ReuseExisting.
    let mut with_work = BootstrapConsumerWork::default();
    with_work.loaddefs_plan = LoaddefsScanPlan::IncrementalUpdate;
    assert!(matches!(
        plan_bootstrap_pdump(&options, &paths, &patched, &clean_plan, &with_work, &[]).unwrap(),
        DumpDecision::Rebuild(DumpRebuildReason::MissingPdump(_))
    ));
    let (boot_fp, boot_can) = pdump_paths(&options.bin_dir, "bootstrap-neomacs", &fp);
    write_file_newer_than(&boot_fp, "boot-pdump", &paths.bootstrap);
    #[cfg(unix)]
    fs::hard_link(&boot_fp, &boot_can).unwrap();
    #[cfg(not(unix))]
    fs::copy(&boot_fp, &boot_can).unwrap();
    assert_eq!(
        plan_bootstrap_pdump(&options, &paths, &patched, &clean_plan, &with_work, &[]).unwrap(),
        DumpDecision::ReuseExisting {
            pdump_path: boot_fp
        }
    );

    // 3. Final pdump: missing -> Rebuild; fresh matching pair -> ReuseExisting.
    assert!(matches!(
        plan_final_pdump(&options, &paths, &patched, &clean_plan, &[]).unwrap(),
        DumpDecision::Rebuild(DumpRebuildReason::MissingPdump(_))
    ));
    let (final_fp, final_can) = pdump_paths(&options.bin_dir, "neomacs", &fp);
    write_file_newer_than(&final_fp, "final-pdump", &paths.final_bin);
    #[cfg(unix)]
    fs::hard_link(&final_fp, &final_can).unwrap();
    #[cfg(not(unix))]
    fs::copy(&final_fp, &final_can).unwrap();
    assert_eq!(
        plan_final_pdump(&options, &paths, &patched, &clean_plan, &[]).unwrap(),
        DumpDecision::ReuseExisting {
            pdump_path: final_fp.clone()
        }
    );

    // 4. Updating loadup.el makes final pdump stale -> Rebuild(InputNewerThanPdump).
    write_file_newer_than(&lisp.join("loadup.el"), ";; updated loadup\n", &final_fp);
    assert!(matches!(
        plan_final_pdump(&options, &paths, &patched, &clean_plan, &[]).unwrap(),
        DumpDecision::Rebuild(DumpRebuildReason::InputNewerThanPdump(_))
    ));

    // 5. Invalidating Bytecode or passing custom runtime_envs forces Rebuild.
    let bytecode_plan =
        BytecodePlan::scoped_for_test(InvalidationSet::singleton(InvalidationDomain::Bytecode));
    assert!(matches!(
        plan_final_pdump(&options, &paths, &patched, &bytecode_plan, &[]).unwrap(),
        DumpDecision::Rebuild(DumpRebuildReason::DomainInvalidated(_))
    ));
    assert!(matches!(
        plan_final_pdump(
            &options,
            &paths,
            &patched,
            &clean_plan,
            &[(OsString::from("K"), OsString::from("V"))],
        )
        .unwrap(),
        DumpDecision::Rebuild(DumpRebuildReason::CustomRuntimeEnv)
    ));
    let _ = root;
}

#[test]
fn loaddefs_needs_scan_detects_source_edits_and_skips_when_current() {
    use bootstrap_inputs::InvalidationSet;

    let (_root, lisp, options, paths) = bootstrap_escalation_fixture();
    let loaddefs_gen = lisp.join("emacs-lisp/loaddefs-gen.el");
    fs::create_dir_all(lisp.join("emacs-lisp")).unwrap();
    fs::write(&loaddefs_gen, ";; gen\n").unwrap();
    fs::write(lisp.join("leaf.el"), "(defun leaf-a () 1)\n").unwrap();

    let loaddefs_el = lisp.join("loaddefs.el");
    let theme_loaddefs_el = lisp.join("theme-loaddefs.el");
    write_file_newer_than(&loaddefs_el, ";; loaddefs\n", &lisp.join("leaf.el"));
    write_file_newer_than(&theme_loaddefs_el, ";; theme\n", &loaddefs_el);

    let dirs = loaddefs_dirs(&lisp).unwrap();
    let initial_sources = collect_loaddefs_scan_inputs(&lisp, &dirs).unwrap().unwrap();
    let scan_started_at = fs::metadata(&theme_loaddefs_el)
        .unwrap()
        .modified()
        .unwrap();
    write_loaddefs_scan_watermark(
        &paths.final_bin,
        &LoaddefsScanWatermark::new(scan_started_at, initial_sources),
    )
    .unwrap();
    // Write a newer build-completion stamp AND a .elc file (simulating
    // compile-main finishing after loaddefs); neither must trigger a rescan.
    let stamp_path = neomacs_test_env::fresh_build_stamp::stamp_path(&paths.final_bin);
    write_file_newer_than(&lisp.join("leaf.elc"), ";ELC", &theme_loaddefs_el);
    write_file_newer_than(&stamp_path, "stamp\n", &lisp.join("leaf.elc"));

    let clean_plan = BytecodePlan::scoped_for_test(InvalidationSet::EMPTY);
    assert_eq!(
        plan_loaddefs_scan(&paths, &dirs, &loaddefs_gen, &clean_plan, false).unwrap(),
        LoaddefsScanPlan::Skip,
        "up-to-date tree with post-scan .elc outputs must skip loaddefs-generate--emacs-batch"
    );

    // Editing a .el file AFTER the scan started (mtime > loaddefs.el) but
    // BEFORE build completion must trigger an incremental update even when a
    // later build-completion stamp exists.
    write_file_newer_than(
        &lisp.join("leaf.el"),
        "(defun leaf-a () 2)\n",
        &theme_loaddefs_el,
    );
    write_file_newer_than(&stamp_path, "stamp-v2\n", &lisp.join("leaf.el"));
    assert_eq!(
        plan_loaddefs_scan(&paths, &dirs, &loaddefs_gen, &clean_plan, false).unwrap(),
        LoaddefsScanPlan::IncrementalUpdate,
        "post-scan edit newer than loaddefs.el must trigger IncrementalUpdate"
    );

    // Once a subsequent scan succeeds and records the post-edit source stamps
    // and watermark (even if loaddefs.el itself was unchanged), the next run
    // settles.
    let leaf_mtime = fs::metadata(lisp.join("leaf.el"))
        .unwrap()
        .modified()
        .unwrap();
    let settled_started_at = leaf_mtime + std::time::Duration::from_secs(1);
    let settled_sources = collect_loaddefs_scan_inputs(&lisp, &dirs).unwrap().unwrap();
    write_loaddefs_scan_watermark(
        &paths.final_bin,
        &LoaddefsScanWatermark::new(settled_started_at, settled_sources),
    )
    .unwrap();
    assert_eq!(
        plan_loaddefs_scan(&paths, &dirs, &loaddefs_gen, &clean_plan, false).unwrap(),
        LoaddefsScanPlan::Skip,
        "source scanned before the latest scan watermark must settle"
    );

    // Overwriting an existing .el file in-place with the EXACT same byte length
    // and an OLDER preserved mtime (<= loaddefs.el) must trigger FullRegenerate
    // so GNU's incremental mtime check cannot skip it.
    let hash_before = sha256_file(&lisp.join("leaf.el")).unwrap();
    let old_mtime = scan_started_at - std::time::Duration::from_secs(60);
    fs::write(lisp.join("leaf.el"), "(defun leaf-a () 3)\n").unwrap();
    fs::File::options()
        .write(true)
        .open(lisp.join("leaf.el"))
        .unwrap()
        .set_modified(old_mtime)
        .unwrap();
    assert_ne!(
        sha256_file(&lisp.join("leaf.el")).unwrap(),
        hash_before,
        "non-Unix content digest helper must detect same-length overwrites"
    );
    assert_eq!(
        plan_loaddefs_scan(&paths, &dirs, &loaddefs_gen, &clean_plan, false).unwrap(),
        LoaddefsScanPlan::FullRegenerate,
        "in-place overwrite with preserved older mtime must trigger FullRegenerate"
    );

    // Re-settle after the overwrite, then add a brand-new .el file with an
    // OLD preserved mtime (e.g. `cp -p` during compile-main). It must trigger
    // FullRegenerate AND remove primary loaddefs outputs before scanning.
    let post_overwrite_sources = collect_loaddefs_scan_inputs(&lisp, &dirs).unwrap().unwrap();
    write_loaddefs_scan_watermark(
        &paths.final_bin,
        &LoaddefsScanWatermark::new(settled_started_at, post_overwrite_sources),
    )
    .unwrap();
    assert_eq!(
        plan_loaddefs_scan(&paths, &dirs, &loaddefs_gen, &clean_plan, false).unwrap(),
        LoaddefsScanPlan::Skip
    );

    let preserved_copy = lisp.join("preserved-copy.el");
    fs::write(&preserved_copy, ";;;###autoload\n(defun copied () t)\n").unwrap();
    fs::File::options()
        .write(true)
        .open(&preserved_copy)
        .unwrap()
        .set_modified(old_mtime)
        .unwrap();
    write_file_newer_than(&stamp_path, "stamp-v3\n", &lisp);
    let scan_plan = plan_loaddefs_scan(&paths, &dirs, &loaddefs_gen, &clean_plan, false).unwrap();
    assert_eq!(
        scan_plan,
        LoaddefsScanPlan::FullRegenerate,
        "preserved-mtime .el added after scan must trigger FullRegenerate"
    );
    remove_primary_loaddefs_for_scan_plan(
        &clean_plan,
        scan_plan,
        &options,
        &paths,
        &loaddefs_el,
        &theme_loaddefs_el,
    )
    .unwrap();
    assert!(
        !loaddefs_el.exists() && !theme_loaddefs_el.exists(),
        "FullRegenerate must remove primary loaddefs outputs so loaddefs-gen.el runs in full mode"
    );
}
