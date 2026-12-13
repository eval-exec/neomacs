#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use std::ffi::OsStr;
#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

#[cfg(unix)]
use neomacs_melpa_test_support::MelpaSandbox;

use super::{
    DisplayCheckpoint, PackageDisplayContract, PairTimeout, SymmetricDisplayEnvironment,
    TerminalProfile, canonical_executable_identity, validate_distinct_editor_identities,
};

#[test]
fn terminal_profile_owns_the_symmetric_display_environment() {
    let display = SymmetricDisplayEnvironment::from(TerminalProfile::TrueColor);
    assert_eq!(
        display
            .set_entries()
            .map(|(key, value)| (key.to_str(), value.to_str()))
            .collect::<Vec<_>>(),
        vec![(Some("COLORTERM"), Some("truecolor"))]
    );
    assert_eq!(display.removed_entries().count(), 0);

    let removed = SymmetricDisplayEnvironment::from(TerminalProfile::Indexed256);
    assert_eq!(removed.set_entries().count(), 0);
    assert_eq!(
        removed
            .removed_entries()
            .map(OsStr::to_str)
            .collect::<Vec<_>>(),
        vec![Some("COLORTERM")]
    );
    assert_eq!(TerminalProfile::default(), TerminalProfile::TrueColor);
}

#[test]
fn package_display_contract_defaults_to_resolved_rgb_exact_display() {
    assert_eq!(
        PackageDisplayContract::default(),
        PackageDisplayContract::ExactDisplay
    );
    assert_eq!(
        DisplayCheckpoint::new("visible screen").contract,
        PackageDisplayContract::ExactDisplay
    );
    assert_eq!(
        DisplayCheckpoint::raw_terminal("wire state").contract,
        PackageDisplayContract::RawTerminal
    );
}

#[test]
fn pair_timeout_requires_asymmetry_to_be_explicit() {
    let same = std::time::Duration::from_secs(8);
    assert_eq!(PairTimeout::same(same).split(), (same, same));

    let gnu = std::time::Duration::from_secs(6);
    let neomacs = std::time::Duration::from_secs(12);
    assert_eq!(
        PairTimeout::per_editor(gnu, neomacs).split(),
        (gnu, neomacs)
    );
}

#[test]
#[should_panic(expected = "MIN_HANG_CAP")]
fn pair_timeout_rejects_sub_floor_duration() {
    let _ = PairTimeout::same(std::time::Duration::from_millis(200));
}

#[test]
fn editor_identity_rejects_accidental_same_binary_but_allows_calibration() {
    let gnu = Path::new("/canonical/gnu-emacs");
    let neo = Path::new("/canonical/neomacs");
    assert!(validate_distinct_editor_identities(gnu, neo, false).is_ok());
    assert!(validate_distinct_editor_identities(gnu, gnu, false).is_err());
    assert!(validate_distinct_editor_identities(gnu, gnu, true).is_ok());
}

#[cfg(unix)]
#[test]
fn editor_identity_canonicalizes_symlink_aliases_before_comparison() {
    let sandbox = MelpaSandbox::new("tui-editor-identity-contract")
        .expect("create owned executable-identity sandbox below ./tmp");
    let executable = sandbox.root().join("real-editor");
    let alias = sandbox.root().join("editor-alias");
    fs::write(&executable, b"#!/bin/sh\nexit 0\n").expect("write owned executable fixture");
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))
        .expect("make owned fixture executable");
    symlink(&executable, &alias).expect("create owned executable symlink alias");

    let executable = canonical_executable_identity(&executable)
        .expect("canonicalize the real executable fixture");
    let alias =
        canonical_executable_identity(&alias).expect("canonicalize the executable symlink alias");
    assert_eq!(alias, executable);
    assert!(validate_distinct_editor_identities(&executable, &alias, false).is_err());
}

#[cfg(unix)]
#[test]
fn editor_launch_strips_host_dbus_session_env_for_both_editors() {
    use neomacs_melpa_test_support::{EmacsRuntime, PreparedPackageSet};

    let root = tempfile::tempdir().expect("create package scenario tempdir");
    let package_dir = root.path().join("elpa/example-1.0.0");
    fs::create_dir_all(&package_dir).expect("create package dir");
    fs::write(package_dir.join("example.el"), "(provide 'example)\n")
        .expect("write package source");
    let packages =
        PreparedPackageSet::from_package_dir(("example", "1.0.0"), "example.el", package_dir)
            .expect("describe prepared package");
    let startup = packages
        .write_startup_file(root.path())
        .expect("write startup file");
    let sandbox =
        MelpaSandbox::new_with_short_home("tui-dbus-isolation-contract").expect("create sandbox");
    let display = SymmetricDisplayEnvironment::from(TerminalProfile::TrueColor);

    for gnu in [true, false] {
        let launch = super::editor_launch(
            EmacsRuntime::new("fake-emacs", root.path().join("fake-emacs")),
            &sandbox,
            &packages,
            &startup,
            &display,
            gnu,
        );
        for leak in [
            "DBUS_SESSION_BUS_ADDRESS",
            "DBUS_STARTER_ADDRESS",
            "DBUS_STARTER_BUS_TYPE",
        ] {
            assert!(
                launch
                    .env_remove
                    .iter()
                    .any(|entry| entry.as_os_str() == OsStr::new(leak)),
                "editor_launch (gnu={gnu}) must remove host D-Bus leak `{leak}`, env_remove={:?}",
                launch.env_remove
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn package_tui_scenario_opts_into_compiled_bytecomp_without_mutating_caller_packages() {
    use neomacs_melpa_test_support::{LoadSuffixes, PreparedPackageSet};

    let root = tempfile::tempdir().expect("create package scenario tempdir");
    let package_dir = root.path().join("elpa/example-1.0.0");
    fs::create_dir_all(&package_dir).expect("create package dir");
    fs::write(package_dir.join("example.el"), "(provide 'example)\n")
        .expect("write package source");
    let packages =
        PreparedPackageSet::from_package_dir(("example", "1.0.0"), "example.el", package_dir)
            .expect("describe prepared package")
            .with_load_suffixes(LoadSuffixes::Source);
    let batch_startup = fs::read_to_string(
        packages
            .write_startup_file(&root.path().join("batch"))
            .expect("write batch startup"),
    )
    .expect("read batch startup");
    assert!(
        !batch_startup.contains("(require 'bytecomp)"),
        "default PreparedPackageSet must leave bytecomp unloaded for batch harnesses:\n{batch_startup}"
    );

    let scenario = super::PackageTuiScenario::new("example", &packages);
    let tui_startup = fs::read_to_string(
        scenario
            .packages
            .write_startup_file(&root.path().join("tui"))
            .expect("write tui startup"),
    )
    .expect("read tui startup");
    assert!(
        tui_startup.contains("(require 'bytecomp)"),
        "PackageTuiScenario must opt into preloading compiled bytecomp:\n{tui_startup}"
    );
}
