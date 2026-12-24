use std::ffi::OsString;
use std::path::PathBuf;

use super::support::*;
#[cfg(target_os = "linux")]
use crate::fresh_build::production_capabilities::CargoCapability;
use crate::*;

#[test]
fn parse_without_release_is_rejected() {
    let result = FreshBuildOptions::parse(PathBuf::from("/repo"), std::iter::empty::<OsString>());
    let err = result.unwrap_err().to_string();
    for expected in [
        "--release",
        "--profile release-fast",
        "--profile dev",
        "--profile profiling",
    ] {
        assert!(
            err.contains(expected),
            "fresh-build without a profile must hint `{expected}`; got: {err}"
        );
    }
}

#[test]
fn parse_release_uses_release_bin_dir() {
    let options = parse_options(&["--release"]);
    assert_eq!(options.profile, BuildProfile::Release);
    assert_eq!(options.bin_dir, PathBuf::from("/repo/target/release"));
}

#[test]
fn parse_release_fast_uses_release_fast_bin_dir() {
    let options = parse_options(&["--profile", "release-fast"]);
    assert_eq!(options.profile, BuildProfile::ReleaseFast);
    assert_eq!(options.bin_dir, PathBuf::from("/repo/target/release-fast"));
}

#[test]
fn parse_release_profiles_keep_exact_names_and_output_directories() {
    for (name, expected) in [
        ("release", BuildProfile::Release),
        ("release-pgo", BuildProfile::ReleasePgo),
        ("release-pgo-profiling", BuildProfile::ReleasePgoProfiling),
        ("profiling", BuildProfile::Profiling),
    ] {
        let options = parse_options(&["--profile", name]);
        assert_eq!(options.profile, expected);
        assert_eq!(options.bin_dir, PathBuf::from("/repo/target").join(name));
        assert!(
            initial_cargo_build_args(&options)
                .ends_with(&[OsString::from("--profile"), OsString::from(name),])
        );
    }
}

#[test]
fn workspace_profiles_preserve_shipping_fast_and_oracle_contracts() {
    let manifest: toml::Value = toml::from_str(include_str!("../../../../Cargo.toml")).unwrap();
    let profiles = manifest["profile"].as_table().unwrap();
    let names = profiles
        .keys()
        .map(String::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        names,
        [
            "dev",
            "test",
            "release",
            "release-fast",
            "release-pgo",
            "release-pgo-profiling",
            "profiling"
        ]
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>()
    );
    let release = &profiles["release"];
    assert_eq!(release["lto"].as_str(), Some("fat"));
    assert_eq!(release["codegen-units"].as_integer(), Some(1));
    assert_eq!(release["opt-level"].as_integer(), Some(3));
    assert_eq!(release["incremental"].as_bool(), Some(false));
    assert_eq!(release["debug"].as_bool(), Some(false));
    assert_eq!(release["strip"].as_str(), Some("none"));
    let fast = &profiles["release-fast"];
    assert_eq!(fast["inherits"].as_str(), Some("release"));
    assert_eq!(fast["lto"].as_bool(), Some(false));
    assert_eq!(fast["codegen-units"].as_integer(), Some(16));
    assert_eq!(fast["incremental"].as_bool(), Some(true));
    assert_eq!(fast["debug"].as_bool(), Some(false));
    assert_eq!(fast["strip"].as_str(), Some("none"));
    assert_eq!(
        profiles["release-pgo"]["inherits"].as_str(),
        Some("release")
    );
    for (name, parent) in [
        ("release-pgo-profiling", "release-pgo"),
        ("profiling", "release"),
    ] {
        assert_eq!(profiles[name]["inherits"].as_str(), Some(parent));
        assert_eq!(profiles[name]["debug"].as_bool(), Some(false));
        assert_eq!(profiles[name]["strip"].as_str(), Some("none"));
    }
    assert_eq!(
        release["package"]["neovm-oracle-tests"]["opt-level"].as_integer(),
        Some(0)
    );
    assert_eq!(
        profiles["test"]["package"]["neovm-oracle-tests"]["opt-level"].as_integer(),
        Some(0)
    );
    let dev = &profiles["dev"];
    assert_eq!(dev["opt-level"].as_integer(), Some(2));
    assert_eq!(dev["debug"].as_str(), Some("line-tables-only"));
    assert_eq!(dev["split-debuginfo"].as_str(), Some("unpacked"));
    for settings in [&dev["package"]["*"], &dev["build-override"]] {
        assert_eq!(settings["opt-level"].as_integer(), Some(3));
        assert_eq!(settings["debug"].as_bool(), Some(false));
        assert_eq!(settings["strip"].as_str(), Some("none"));
        assert_eq!(settings["debug-assertions"].as_bool(), Some(false));
        assert_eq!(settings["overflow-checks"].as_bool(), Some(false));
        assert_eq!(settings["codegen-units"].as_integer(), Some(16));
        assert_eq!(settings["incremental"].as_bool(), Some(false));
    }
}

#[test]
fn parse_custom_profile_preserves_user_defined_names() {
    let options = parse_options(&["--profile", "custom-optimized"]);
    assert_eq!(
        options.profile,
        BuildProfile::Custom("custom-optimized".to_owned())
    );
    assert_eq!(
        options.bin_dir,
        PathBuf::from("/repo/target/custom-optimized")
    );
}

#[test]
fn parse_dev_allows_byte_compile() {
    // `dev` may byte-compile: the penalty is hardware-dependent (measured
    // minutes, not hours), so the pipeline warns instead of refusing.
    let options = parse_options(&["--profile", "dev"]);
    assert_eq!(options.profile, BuildProfile::Dev);
    assert!(!options.no_byte_compile);
    assert_eq!(options.bin_dir, PathBuf::from("/repo/target/debug"));

    let options = parse_options(&["--profile", "dev", "--no-byte-compile"]);
    assert_eq!(options.profile, BuildProfile::Dev);
    assert!(options.no_byte_compile);
    assert_eq!(options.bin_dir, PathBuf::from("/repo/target/debug"));
}

#[test]
fn parse_debug_is_rejected_with_dev_hint() {
    let err = FreshBuildOptions::parse(
        PathBuf::from("/repo"),
        ["--profile", "debug", "--no-byte-compile"]
            .into_iter()
            .map(OsString::from),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("--profile dev"), "{err}");
    assert!(err.contains("release-fast"), "{err}");
}

#[test]
fn parse_check_needs_no_profile() {
    let options = parse_options(&["--check"]);
    assert!(options.check);
    assert_eq!(options.profile, BuildProfile::Release);
    assert_eq!(options.bin_dir, PathBuf::from("/repo/target/release"));
}

#[test]
fn parse_check_rejects_dry_run() {
    let err = FreshBuildOptions::parse_with_env(
        PathBuf::from("/repo"),
        ["--check", "--dry-run"].into_iter().map(OsString::from),
        ParseEnv::default(),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("--check"), "{err}");
    assert!(err.contains("--dry-run"), "{err}");
}

#[test]
fn parse_incremental_is_the_default() {
    let options = parse_options(&["--release"]);
    assert_eq!(options.bootstrap_clean_mode, BootstrapCleanMode::Auto);
    assert!(!options.no_byte_compile);

    let explicit = parse_options(&["--release", "--incremental"]);
    assert_eq!(
        explicit.bootstrap_clean_mode,
        BootstrapCleanMode::ExplicitIncremental
    );
}

#[test]
fn parse_bootstrap_clean_is_accepted() {
    let options = parse_options(&["--release", "--bootstrap-clean"]);
    assert_eq!(
        options.bootstrap_clean_mode,
        BootstrapCleanMode::ForceBootstrapClean
    );
    assert!(!options.no_byte_compile);
}

#[test]
fn parse_bootstrap_clean_rejects_incremental() {
    let err = FreshBuildOptions::parse_with_env(
        PathBuf::from("/repo"),
        ["--release", "--bootstrap-clean", "--incremental"]
            .into_iter()
            .map(OsString::from),
        ParseEnv::default(),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("--bootstrap-clean"), "{err}");
    assert!(err.contains("--incremental"), "{err}");
}

#[test]
fn parse_incremental_rejects_no_byte_compile() {
    let err = FreshBuildOptions::parse_with_env(
        PathBuf::from("/repo"),
        ["--release", "--incremental", "--no-byte-compile"]
            .into_iter()
            .map(OsString::from),
        ParseEnv::default(),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("--incremental"), "{err}");
    assert!(err.contains("--no-byte-compile"), "{err}");
}

#[test]
fn bytecode_plan_defaults_to_incremental_and_opts_into_bootstrap_clean() {
    let incremental = BytecodePlan::of(&parse_options(&["--release"]));
    assert!(!incremental.is_full_bootstrap_clean());
    assert!(!incremental.has_forced_invalidation());
    assert!(incremental.bootstrap_clean_proof().is_none());

    let explicit = BytecodePlan::of(&parse_options(&["--release", "--incremental"]));
    assert!(!explicit.is_full_bootstrap_clean());
    assert!(!explicit.has_forced_invalidation());

    let bootstrap = BytecodePlan::of(&parse_options(&["--release", "--bootstrap-clean"]));
    assert!(bootstrap.is_full_bootstrap_clean());
    assert!(bootstrap.bootstrap_clean_proof().is_some());

    let keep = BytecodePlan::of(&parse_options(&["--release", "--no-byte-compile"]));
    assert!(!keep.is_full_bootstrap_clean());
    assert!(!keep.has_forced_invalidation());
    assert!(keep.bootstrap_clean_proof().is_none());
}

/// GNU's `make bootstrap` removes the Info files before building
/// (doc/misc/Makefile.in:297), so every manual is compiled again; plain `make`
/// recompiles only what the prerequisites select.  Only plans that invalidate
/// [`bootstrap_inputs::InvalidationDomain::InfoManuals`] (explicit
/// `--bootstrap-clean`, missing stamp, or xtask drift) rebuild all manuals;
/// narrower domain invalidations keep Info incremental.
#[test]
fn info_selection_follows_the_resolved_bootstrap_clean_build() {
    use bootstrap_inputs::{InvalidationDomain, InvalidationSet};

    let incremental = BytecodePlan::scoped_for_test(InvalidationSet::EMPTY);
    let bytecode_only =
        BytecodePlan::scoped_for_test(InvalidationSet::singleton(InvalidationDomain::Bytecode));
    let full_bootstrap = BytecodePlan::scoped_for_test(InvalidationSet::ALL);

    // An incremental build, bytecode-only drift, and one that keeps bytecode.
    assert_eq!(
        info_selection(&parse_options(&["--release"]), &incremental),
        InfoSelection::Stale
    );
    assert_eq!(
        info_selection(
            &parse_options(&["--release", "--incremental"]),
            &incremental
        ),
        InfoSelection::Stale
    );
    assert_eq!(
        info_selection(&parse_options(&["--release"]), &bytecode_only),
        InfoSelection::Stale
    );
    assert_eq!(
        info_selection(
            &parse_options(&["--release", "--no-byte-compile"]),
            &BytecodePlan::KeepExisting
        ),
        InfoSelection::Stale
    );

    // A build that escalated to full bootstrap (all domains), with no flag given.
    assert_eq!(
        info_selection(&parse_options(&["--release"]), &full_bootstrap),
        InfoSelection::All
    );
    // One asked for with the flag.
    assert_eq!(
        info_selection(
            &parse_options(&["--release", "--bootstrap-clean"]),
            &full_bootstrap
        ),
        InfoSelection::All
    );
    // The flag was asked for, whatever the bytecode plan makes of it.
    assert_eq!(
        info_selection(
            &parse_options(&["--release", "--bootstrap-clean", "--no-byte-compile"]),
            &BytecodePlan::KeepExisting
        ),
        InfoSelection::All
    );
}

#[test]
fn explicit_bin_dir_overrides_release_default() {
    let options = parse_options(&["--release", "--bin-dir", "out/neomacs-bin"]);
    assert_eq!(options.profile, BuildProfile::Release);
    assert_eq!(options.bin_dir, PathBuf::from("/repo/out/neomacs-bin"));
}

#[test]
fn explicit_bin_dir_before_release_stays_in_effect() {
    let options = parse_options(&["--bin-dir", "out/neomacs-bin", "--release"]);
    assert_eq!(options.profile, BuildProfile::Release);
    assert_eq!(options.bin_dir, PathBuf::from("/repo/out/neomacs-bin"));
}

/// The minimal product is retired: one product ships, and it always carries
/// the capabilities its platform declares. An unknown `--minimal` must be
/// rejected rather than silently ignored, so a stale caller fails loudly
/// instead of shipping a product nobody verified.
#[test]
fn the_minimal_product_flag_is_retired() {
    let error = FreshBuildOptions::parse(
        PathBuf::from("/repo"),
        ["--release", "--minimal"].into_iter().map(OsString::from),
    )
    .unwrap_err()
    .to_string();

    assert!(error.contains("unknown option: --minimal"), "{error}");
}

#[test]
#[cfg(target_os = "linux")]
fn linux_production_capabilities_come_from_typed_workspace_metadata() {
    let capabilities = ProductionCapabilities::for_host().unwrap();

    assert_eq!(
        capabilities.cargo_features(),
        &[CargoCapability::Video, CargoCapability::Webview]
    );
    assert_eq!(
        capabilities.video_backend(),
        ProductionVideoBackend::LinkedGstreamer
    );
}

#[test]
fn low_memory_build_owns_a_single_cargo_job_budget() {
    let options = parse_options(&["--release", "--low-memory"]);

    assert_eq!(
        options.cargo_jobs,
        CargoJobBudget::Explicit(CargoJobCount::new(1).unwrap())
    );
    assert!(
        initial_cargo_build_args(&options)
            .windows(2)
            .any(|args| args == [OsString::from("--jobs"), OsString::from("1")])
    );
}

#[test]
fn explicit_zero_cargo_jobs_is_rejected() {
    let error = FreshBuildOptions::parse(
        PathBuf::from("/repo"),
        ["--release", "--jobs", "0"].into_iter().map(OsString::from),
    )
    .unwrap_err()
    .to_string();

    assert!(error.contains("positive"), "unexpected error: {error}");
}

#[test]
#[cfg(target_os = "linux")]
fn initial_cargo_build_enables_video_by_default_on_linux() {
    let options = parse_options(&["--release"]);
    let args = initial_cargo_build_args(&options);

    assert_eq!(
        args,
        vec![
            OsString::from("build"),
            OsString::from("--verbose"),
            OsString::from("-p"),
            OsString::from("neomacs"),
            OsString::from("--features"),
            OsString::from("video,webview"),
            OsString::from("--profile"),
            OsString::from("release"),
        ]
    );
}

#[test]
fn cargo_build_environment_carries_the_exact_selected_profile() {
    let options = parse_options(&["--profile", "release-pgo-profiling"]);
    let base = [(
        OsString::from("RUSTFLAGS"),
        OsString::from("-Cprofile-use=profile.profdata"),
    )];

    let envs = cargo_build_envs(&options, &base);

    assert_eq!(envs[0], base[0]);
    assert_eq!(
        envs[1],
        (
            OsString::from("NEOMACS_BUILD_PROFILE"),
            OsString::from("release-pgo-profiling"),
        )
    );
}

#[test]
fn initial_cargo_build_passes_webview_when_requested() {
    let options = parse_options(&["--features", "webview", "--release"]);
    let args = initial_cargo_build_args(&options);

    assert_eq!(
        args,
        vec![
            OsString::from("build"),
            OsString::from("--verbose"),
            OsString::from("-p"),
            OsString::from("neomacs"),
            OsString::from("--features"),
            OsString::from(if cfg!(target_os = "linux") {
                "video,webview"
            } else if cfg!(target_os = "windows") {
                "webview,windows-tools"
            } else {
                "webview"
            }),
            OsString::from("--profile"),
            OsString::from("release"),
        ]
    );
}

/// macOS production builds ship the native `WKWebView` inline browser, so the
/// darwin capability row in the workspace manifest requests `webview` and the
/// stage-1 build carries it without anyone passing `--features`.  This is what
/// `xwidget-internal` advertises to Lisp on macOS; a darwin build without the
/// feature would provide the symbol and have no backend behind it.
#[test]
#[cfg(target_os = "macos")]
fn initial_cargo_build_passes_webview_on_darwin() {
    let options = parse_options(&["--release"]);
    let args = initial_cargo_build_args(&options);

    assert_eq!(
        args,
        vec![
            OsString::from("build"),
            OsString::from("--verbose"),
            OsString::from("-p"),
            OsString::from("neomacs"),
            OsString::from("--features"),
            OsString::from("webview"),
            OsString::from("--profile"),
            OsString::from("release"),
        ]
    );
}

#[test]
#[cfg(target_os = "windows")]
fn initial_cargo_build_enables_windows_helpers_on_windows() {
    let options = parse_options(&["--release"]);
    let args = initial_cargo_build_args(&options);

    assert_eq!(
        args,
        vec![
            OsString::from("build"),
            OsString::from("--verbose"),
            OsString::from("-p"),
            OsString::from("neomacs"),
            OsString::from("--features"),
            OsString::from("webview,windows-tools"),
            OsString::from("--profile"),
            OsString::from("release"),
        ]
    );
}

#[test]
fn compile_main_uses_final_dumped_emacs() {
    let options = parse_options(&["--release"]);
    let paths = pipeline_paths(&options);

    assert_eq!(compile_main_emacs(&paths), paths.final_bin.as_path());
    assert_ne!(compile_main_emacs(&paths), paths.bootstrap.as_path());
}

#[test]
fn gen_lisp_bootstrap_byte_compile_uses_bootstrap_emacs() {
    let options = parse_options(&["--release"]);
    let paths = pipeline_paths(&options);

    assert_eq!(
        bootstrap_byte_compile_emacs(&paths),
        paths.bootstrap.as_path()
    );
    assert_ne!(
        bootstrap_byte_compile_emacs(&paths),
        paths.final_bin.as_path()
    );
}

#[test]
fn usage_places_preloaded_lisp_compile_before_final_pdump() {
    let usage = usage_text();
    let preloaded = usage
        .find("bootstrap-neomacs byte-compiles the GNU src/lisp.mk preloaded Lisp set")
        .unwrap();
    let pdump = usage.find("neomacs-temacs --temacs=pdump").unwrap();
    let compile_main = usage
        .find("neomacs byte-compiles the GNU compile-main")
        .unwrap();

    assert!(preloaded < pdump);
    assert!(pdump < compile_main);
}
