use crate::production_capabilities::CargoCapability;
use crate::*;
use neomacs_test_env::TestScratchDir;

/// `perf` and `pin-reference` are launched, not linked, and the launch must
/// not go through fresh-build's option parser (which would demand a profile).
/// Assert the command rather than run it: executing would build another crate
/// from inside a unit test.
#[test]
fn top_level_dispatch_launches_perf_without_parsing_fresh_build_options() {
    let command = workspace_cli_command(
        "neomacs-perf",
        &["--no-default-features"],
        [OsString::from("list")],
    );
    let args: Vec<_> = command.get_args().map(OsStr::to_os_string).collect();

    assert_eq!(
        args,
        [
            "run",
            "--quiet",
            "-p",
            "neomacs-perf",
            // The harness's own default features pull GStreamer; the linked
            // build never had them, so the launched one must not either.
            "--no-default-features",
            "--",
            "list",
        ]
        .map(OsString::from)
    );
}

#[test]
fn nix_runtime_closure_includes_the_cxx_standard_library() {
    let dependencies = include_str!(concat!(
        env!("CARGO_WORKSPACE_DIR"),
        "/nix/dependencies.nix"
    ));
    let dev_shell = include_str!(concat!(env!("CARGO_WORKSPACE_DIR"), "/nix/dev-shell.nix"));

    assert!(
        dependencies.contains("stdenv.cc.cc.lib"),
        "Neomacs links libstdc++, so the Nix runtime closure must own it"
    );
    assert!(
        dev_shell.contains("lib.remove pkgs.ncurses dependencies.developmentBuildInputs"),
        "the development LD_LIBRARY_PATH must derive from the packaged runtime closure"
    );
}

#[test]
#[cfg(unix)]
fn linux_desktop_assets_install_the_runtime_window_identity() {
    let repo_root = repository_root();
    let fixture = test_temp_dir();

    let output = Command::new("bash")
        .arg(repo_root.join("scripts/install-linux-desktop-assets.sh"))
        .arg(&fixture)
        .output()
        .expect("run Linux desktop asset installer");
    assert!(
        output.status.success(),
        "desktop asset installation failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let installed_desktop =
        fs::read_to_string(fixture.join("share/applications/neomacs.desktop")).unwrap();
    let canonical_desktop =
        fs::read_to_string(repo_root.join("crates/neomacs-display-runtime/assets/neomacs.desktop"))
            .unwrap();
    assert_eq!(installed_desktop, canonical_desktop);
    assert!(installed_desktop.contains("\nExec=neomacs %F\n"));
    assert!(installed_desktop.contains("\nIcon=neomacs\n"));

    let installed_icon =
        fs::read(fixture.join("share/icons/hicolor/scalable/apps/neomacs.svg")).unwrap();
    let runtime_icon =
        fs::read(repo_root.join("crates/neomacs-display-runtime/assets/window-icon.svg")).unwrap();
    assert_eq!(
        installed_icon, runtime_icon,
        "packaging must install the exact SVG embedded by the runtime"
    );
}

#[test]
fn every_linux_package_uses_the_canonical_desktop_asset_installer() {
    for (name, script) in [
        (
            "tar",
            include_str!(concat!(
                env!("CARGO_WORKSPACE_DIR"),
                "/scripts/package-release.sh"
            )),
        ),
        (
            "Debian",
            include_str!(concat!(
                env!("CARGO_WORKSPACE_DIR"),
                "/scripts/package-deb.sh"
            )),
        ),
        (
            "AppImage",
            include_str!(concat!(
                env!("CARGO_WORKSPACE_DIR"),
                "/scripts/package-appimage.sh"
            )),
        ),
        (
            "RPM",
            include_str!(concat!(
                env!("CARGO_WORKSPACE_DIR"),
                "/scripts/package-rpm.sh"
            )),
        ),
    ] {
        assert!(
            script.contains("scripts/install-linux-desktop-assets.sh"),
            "{name} packaging bypasses the canonical desktop assets"
        );
        assert!(
            !script.contains("assets/logo-128.png"),
            "{name} packaging still uses the legacy unrelated PNG"
        );
        assert!(
            !script.contains("[Desktop Entry]"),
            "{name} packaging duplicates the canonical desktop entry"
        );
    }
}

/// macOS has no SVG icon format and `sips` cannot read SVG, so the bundle
/// icon cannot be the canonical SVG directly; and the one bitmap the script
/// once shipped from (`assets/logo-128.png`) no longer exists.  Pin the
/// script to the canonical rasterizer: `cargo xtask render-window-icon`
/// renders the exact SVG the runtime embeds (`window_icon.rs`
/// `include_bytes!`s it), and `iconutil` assembles the `.icns` that
/// `CFBundleIconFile` names.
#[test]
fn the_macos_package_renders_the_canonical_window_icon() {
    let script = include_str!(concat!(
        env!("CARGO_WORKSPACE_DIR"),
        "/scripts/package-macos-app.sh"
    ));
    assert!(
        script.contains("cargo xtask render-window-icon"),
        "macOS packaging must render the app icon from the canonical window icon"
    );
    assert!(
        script.contains("iconutil -c icns"),
        "macOS packaging must assemble the .icns with iconutil"
    );
    assert!(
        script.contains(".VolumeIcon.icns") && script.contains("SetFile -a C"),
        "the DMG volume icon must be stamped the supported way: \
         `hdiutil create` has no icon option on current macOS"
    );
    assert!(
        !script.contains("assets/logo-128.png"),
        "macOS packaging still uses the removed legacy PNG"
    );

    let canonical = repository_root().join(crate::window_icon::CANONICAL_ICON);
    assert!(
        canonical.is_file(),
        "{} must exist: the runtime embeds it with include_bytes!",
        canonical.display()
    );
}

#[test]
#[cfg(unix)]
fn linux_ci_setup_profiles_expose_capabilities_and_reject_unknown_profiles() {
    let repo_root = repository_root();
    let script = repo_root.join("scripts/ci/setup-linux.sh");

    let packages = |profile: &str| {
        let output = Command::new("bash")
            .arg(&script)
            .args(["--list", profile])
            .output()
            .unwrap_or_else(|error| panic!("list {profile} Linux CI packages: {error}"));
        assert!(
            output.status.success(),
            "profile {profile} failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("package list must be UTF-8")
    };

    let build = packages("build");
    assert!(build.lines().any(|package| package == "liblcms2-dev"));
    assert!(build.lines().any(|package| package == "libncurses-dev"));
    assert!(
        build
            .lines()
            .any(|package| package == "libgstreamer1.0-dev")
    );
    assert!(!build.lines().any(|package| package == "emacs-nox"));

    let oracle = packages("oracle");
    for package in ["liblcms2-dev", "libfaketime"] {
        assert!(oracle.lines().any(|candidate| candidate == package));
    }

    // GNU Emacs is never an apt package: the apt emacs-nox (29.3 on
    // ubuntu-24.04) version-skews against the Emacs 31 reference the lisp
    // tree and parity-reference.toml track.  Every GNU-vs-Neomacs comparison
    // runs the build that .github/actions/setup-gnu-emacs installs.
    // Every profile setup-linux.sh defines. `--list` exits non-zero on an
    // unknown profile, so this list and the script's case arms must agree.
    for profile in ["build", "oracle", "ecosystem", "release"] {
        assert!(
            !packages(profile)
                .lines()
                .any(|package| package == "emacs-nox"),
            "profile {profile} must not install the apt emacs-nox"
        );
    }

    let ecosystem = packages("ecosystem");
    for package in [
        "gnupg",
        "xvfb",
        "xauth",
        "x11-utils",
        "xdotool",
        "imagemagick",
        "weston",
    ] {
        assert!(ecosystem.lines().any(|candidate| candidate == package));
    }

    let release = packages("release");
    for package in ["rpm", "binutils", "cpio", "file"] {
        assert!(release.lines().any(|candidate| candidate == package));
    }

    let invalid = Command::new("bash")
        .arg(script)
        .args(["--list", "typo"])
        .output()
        .expect("reject unknown Linux CI profile");
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("unknown profile: typo"));
}

fn gnu_oracle_ci_action() -> &'static str {
    include_str!(concat!(
        env!("CARGO_WORKSPACE_DIR"),
        "/.github/actions/setup-gnu-emacs/action.yml"
    ))
}

/// The configure/build recipe shared by CI and the local NixOS shell
/// (commit 3a8e3c21ea: one definition, no second copy to drift).
fn gnu_oracle_build_recipe() -> &'static str {
    include_str!(concat!(
        env!("CARGO_WORKSPACE_DIR"),
        "/scripts/ci/build-gnu-oracle.sh"
    ))
}

/// The configuration attestation shared by CI and the local NixOS shell.
fn gnu_oracle_check_recipe() -> &'static str {
    include_str!(concat!(
        env!("CARGO_WORKSPACE_DIR"),
        "/scripts/ci/check-gnu-oracle.sh"
    ))
}

#[test]
fn gnu_oracle_ci_requires_native_dbus() {
    // The single-recipe refactor (commit 3a8e3c21ea) moved the configure line
    // out of the action into scripts/ci/build-gnu-oracle.sh and the feature
    // attestation into scripts/ci/check-gnu-oracle.sh; assert the same
    // properties in their one definition.
    let build = gnu_oracle_build_recipe();
    let linux = build
        .split("profile=linux-gtk3")
        .nth(1)
        .and_then(|tail| tail.split("esac").next())
        .expect("linux-gtk3 configure branch");
    assert!(
        linux.split_whitespace().any(|word| word == "--with-dbus"),
        "the pinned GNU must require D-Bus at configure time for real notification tests"
    );
    assert!(!linux.contains("--without-dbus"));
    let check = gnu_oracle_check_recipe();
    let linux_features = check
        .split("linux-gtk3)")
        .nth(1)
        .and_then(|tail| tail.split(";;").next())
        .expect("linux-gtk3 required features");
    assert!(
        linux_features.split_whitespace().any(|word| word == "DBUS"),
        "the oracle attestation must require the DBUS configuration feature"
    );
    assert!(check.contains("(require 'dbus)"));
    for primitive in [
        "dbus-call-method",
        "dbus-register-method",
        "dbus-get-unique-name",
    ] {
        assert!(check.contains(primitive), "smoke must verify {primitive}");
    }
    assert!(
        check.contains("fboundp"),
        "smoke must check native functions exist"
    );
    assert!(
        check.contains("subrp"),
        "smoke must distinguish the native primitive"
    );
}

#[test]
fn gnu_oracle_ci_installs_dbus_dependencies_on_cache_hits() {
    // The single-recipe refactor split the old unconditional dependency step
    // into an unconditional RUNTIME step and a cache-miss-only BUILD step
    // (commit 3a8e3c21ea). The runtime step is the one a cache hit needs, and
    // it must stay unconditional and keep the D-Bus runtime packages.
    let action = gnu_oracle_ci_action();
    let dependency_step = action
        .split("- name: Install the oracle's runtime dependencies")
        .nth(1)
        .and_then(|tail| tail.split("\n    - name:").next())
        .expect("unconditional runtime dependency step");
    assert!(
        !dependency_step
            .lines()
            .any(|line| line.trim_start().starts_with("if:")),
        "runtime dependencies must install on cache hits too (no if:)"
    );
    for package in ["libdbus-1-dev", "dbus-daemon"] {
        assert!(
            dependency_step
                .split_whitespace()
                .any(|word| word == package),
            "cache hits need {package} for the private notification service"
        );
    }
}

#[test]
fn gnu_oracle_ci_keeps_build_scratch_in_workspace() {
    // The single-recipe refactor (commit 3a8e3c21ea) moved the checkout
    // workdir out of the action: CI passes a per-job RUNNER_TEMP scratch
    // directory, the recipe honors an explicit third argument first, and only
    // then falls back to EMACS_ORACLE_WORKDIR and TMPDIR. The historical test
    // name records the original workspace-tmp intent; the assertion pins the
    // current contract, which still keeps the checkout out of the source tree
    // and makes the directory selectable.
    let action = gnu_oracle_ci_action();
    assert!(
        action.contains("EMACS_ORACLE_WORKDIR=\"$RUNNER_TEMP\""),
        "CI must pass a per-job scratch directory to the oracle recipe"
    );
    let build = gnu_oracle_build_recipe();
    assert!(
        build.contains("readonly workdir=${3:-${EMACS_ORACLE_WORKDIR:-${TMPDIR:-/tmp}}}"),
        "the checkout workdir must be selectable (argument, env) with a safe default"
    );
    assert!(
        build.contains("mktemp -d \"$workdir/gnu-emacs-oracle.XXXXXX\""),
        "the GNU source checkout must use the selected scratch directory"
    );
}

/// LEAD 22:3xZ (xtask path tests r2): the D-Bus and attestation properties
/// are asserted in their single definition (the two scripts, above), but the
/// action must still WIRE those recipes. The build step invokes
/// scripts/ci/build-gnu-oracle.sh, the smoke step invokes
/// scripts/ci/check-gnu-oracle.sh with the build manifest, and the Linux job
/// sets no EMACS_ORACLE_PROFILE, so the recipe's linux-gtk3 default is
/// selected. The build writes the `profile=` line that check reads back.
#[test]
fn gnu_oracle_ci_action_wires_the_shared_recipes_and_profile() {
    let action = gnu_oracle_ci_action();
    let build_recipe = gnu_oracle_build_recipe();
    let check_recipe = gnu_oracle_check_recipe();

    let build_step = action
        .split("- name: Build GNU Emacs from the pinned commit")
        .nth(1)
        .and_then(|tail| tail.split("\n    - name:").next())
        .expect("the action has a 'Build GNU Emacs from the pinned commit' step");
    // (i) The build step invokes the one shared recipe, not a second copy.
    assert!(
        build_step.contains("\"$GITHUB_WORKSPACE/scripts/ci/build-gnu-oracle.sh\""),
        "the build step must invoke scripts/ci/build-gnu-oracle.sh"
    );
    assert!(
        build_step.contains("\"$EMACS_COMMIT\" /opt/gnu-emacs-oracle"),
        "the build step must pass the pinned commit and the install prefix to the recipe"
    );

    let smoke_step = action
        .split("- name: Put the oracle on PATH and prove it is the pinned build")
        .nth(1)
        .expect("the action has the oracle smoke/attestation step");
    // (iii) The smoke step invokes the one attestation recipe with the
    // manifest the build wrote.
    assert!(
        smoke_step.contains("\"$GITHUB_WORKSPACE/scripts/ci/check-gnu-oracle.sh\""),
        "the smoke step must invoke scripts/ci/check-gnu-oracle.sh"
    );
    const MANIFEST: &str = "/opt/gnu-emacs-oracle/share/gnu-emacs-oracle/build-manifest";
    assert!(
        smoke_step.contains(MANIFEST),
        "the smoke step must attest the build manifest"
    );

    // (iv) The build writes profile=<name> into that manifest and check
    // selects on the line.
    assert!(
        build_recipe.contains("printf 'profile=%s\\n' \"$profile\""),
        "build-gnu-oracle.sh must write the profile= line into the manifest"
    );
    assert!(
        check_recipe.contains("profile=*) profile=${line#profile=}"),
        "check-gnu-oracle.sh must select the profile from the manifest"
    );
    // The action builds into the prefix whose manifest the smoke step reads.
    assert!(
        build_step.contains("/opt/gnu-emacs-oracle"),
        "the build and the smoke attestation must agree on the install prefix"
    );

    // (ii) No profile override in the Linux action: the recipe's Linux
    // default selects linux-gtk3 and rejects any other override.
    assert!(
        !action.contains("EMACS_ORACLE_PROFILE"),
        "the Linux action must not set EMACS_ORACLE_PROFILE; an override would select another profile"
    );
    assert!(
        build_recipe.contains("if [[ -n $profile_override && $profile_override != linux-gtk3 ]]"),
        "the Linux recipe must reject a non-linux-gtk3 EMACS_ORACLE_PROFILE override"
    );
    assert!(
        build_recipe.contains("profile=linux-gtk3"),
        "the Linux recipe must select linux-gtk3"
    );
}

#[test]
fn cranelift_dependencies_are_workspace_owned_and_share_one_release_line() {
    let workspace_manifest = include_str!(concat!(env!("CARGO_WORKSPACE_DIR"), "/Cargo.toml"));
    let versions: Vec<(&str, &str)> = workspace_manifest
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("cranelift-"))
        .map(|line| {
            let (name, requirement) = line
                .split_once(" = ")
                .expect("Cranelift dependency must have an inline requirement");
            let version = requirement
                .strip_prefix('"')
                .and_then(|tail| tail.split('"').next())
                .or_else(|| {
                    requirement
                        .split_once("version = \"")
                        .and_then(|(_, tail)| tail.split('"').next())
                })
                .expect("Cranelift dependency must declare a version");
            (name, version)
        })
        .collect();

    assert_eq!(versions.len(), 6, "all Cranelift crates must be covered");
    let release_line = |version: &str| {
        version
            .rsplit_once('.')
            .map(|(line, _)| line.to_owned())
            .expect("Cranelift version must contain a patch component")
    };
    let expected = release_line(versions[0].1);
    assert!(
        versions
            .iter()
            .all(|(_, version)| release_line(version) == expected),
        "Cranelift crates form one API-coupled release train; found {versions:?}"
    );

    let crate_manifest = include_str!(concat!(
        env!("CARGO_WORKSPACE_DIR"),
        "/crates/neovm-core/Cargo.toml"
    ));
    let declarations: Vec<&str> = crate_manifest
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("cranelift-"))
        .collect();
    assert_eq!(
        declarations.len(),
        6,
        "all Cranelift crates must be covered"
    );
    assert!(
        declarations
            .iter()
            .all(|line| line.contains("workspace = true") && line.contains("optional = true")),
        "neovm-core must consume optional workspace-owned Cranelift dependencies: {declarations:?}"
    );
}

#[test]
fn every_workspace_package_has_one_predictable_home_under_crates() {
    let repo_root = repository_root();
    let workspace_manifest_text =
        fs::read_to_string(repo_root.join("Cargo.toml")).expect("read workspace manifest");
    let workspace_manifest: toml::Value =
        toml::from_str(&workspace_manifest_text).expect("parse workspace manifest");
    let members = workspace_manifest["workspace"]["members"]
        .as_array()
        .expect("workspace members must be an array");

    assert!(!members.is_empty(), "workspace must contain Cargo packages");
    let declared_members: BTreeSet<PathBuf> = members
        .iter()
        .map(|member| PathBuf::from(member.as_str().expect("workspace member must be a string")))
        .collect();
    let discovered_members: BTreeSet<PathBuf> = fs::read_dir(repo_root.join("crates"))
        .expect("read crates directory")
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().join("Cargo.toml").is_file())
        .map(|entry| PathBuf::from("crates").join(entry.file_name()))
        .collect();
    assert_eq!(
        declared_members, discovered_members,
        "workspace.members must exactly match the direct Cargo packages under crates/"
    );

    for relative in &declared_members {
        assert_eq!(
            relative.components().next(),
            Some(std::path::Component::Normal(OsStr::new("crates"))),
            "workspace package {} must live under crates/",
            relative.display()
        );
        assert_eq!(
            relative.components().count(),
            2,
            "workspace packages use the flat crates/<package> layout: {}",
            relative.display()
        );

        let package_manifest_text = fs::read_to_string(repo_root.join(relative).join("Cargo.toml"))
            .unwrap_or_else(|error| panic!("read {} manifest: {error}", relative.display()));
        let package_manifest: toml::Value = toml::from_str(&package_manifest_text)
            .unwrap_or_else(|error| panic!("parse {} manifest: {error}", relative.display()));
        let package_name = package_manifest["package"]["name"]
            .as_str()
            .expect("workspace member must declare package.name");
        assert_eq!(
            relative.file_name().and_then(OsStr::to_str),
            Some(package_name),
            "crate directory and Cargo package names must agree"
        );
    }
}

#[test]
#[cfg(unix)]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn doom_install_contract_uses_neomacs_in_an_isolated_home() {
    use std::os::unix::fs::PermissionsExt;

    let repo_root = repository_root();
    let fixture = test_temp_dir();
    let doom_repository = fixture.join("doomemacs");
    let doom_bin = doom_repository.join("bin");
    let fake_neomacs = fixture.join("neomacs");
    let caller_home = fixture.join("caller-home");
    let report = fixture.join("doom-contract-report");

    fs::create_dir_all(&doom_bin).unwrap();
    fs::create_dir_all(&caller_home).unwrap();
    fs::write(
        &fake_neomacs,
        "#!/usr/bin/env bash\nset -euo pipefail\ntest \"$1\" = --batch\n",
    )
    .unwrap();
    fs::set_permissions(&fake_neomacs, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        doom_bin.join("doom"),
        r#"#!/usr/bin/env bash
set -euo pipefail
test "$*" = "--force install"
test "$EMACS" = "$DOOM_TEST_EXPECTED_EMACS"
test "$HOME" != "$DOOM_TEST_CALLER_HOME"
test "$XDG_CONFIG_HOME" = "$HOME/.config"
test "$XDG_CACHE_HOME" = "$HOME/.cache"
test "$XDG_DATA_HOME" = "$HOME/.local/share"
test "$XDG_STATE_HOME" = "$HOME/.local/state"
test "$EMACSDIR" = "$XDG_CONFIG_HOME/emacs"
test "$DOOMDIR" = "$XDG_CONFIG_HOME/doom"
"$EMACS" --batch
mkdir -p "$DOOMDIR"
touch "$DOOMDIR/init.el" "$DOOMDIR/config.el" "$DOOMDIR/packages.el"
printf 'args=%s\nemacs=%s\nhome=%s\n' "$*" "$EMACS" "$HOME" > "$DOOM_TEST_REPORT"
"#,
    )
    .unwrap();
    fs::set_permissions(doom_bin.join("doom"), fs::Permissions::from_mode(0o755)).unwrap();

    for args in [
        ["init", "--initial-branch=main"].as_slice(),
        ["config", "user.email", "ci@example.invalid"].as_slice(),
        ["config", "user.name", "CI"].as_slice(),
        ["add", "."].as_slice(),
        ["commit", "-m", "fixture"].as_slice(),
    ] {
        let status = Command::new("git")
            .args(args)
            .current_dir(&doom_repository)
            .status()
            .expect("run git for Doom fixture");
        assert!(status.success(), "git {args:?} failed");
    }

    let output = Command::new("bash")
        .arg(repo_root.join("scripts/test-doom-install.sh"))
        .env("HOME", &caller_home)
        .env("NEOMACS_BIN", &fake_neomacs)
        .env("DOOM_REPOSITORY", &doom_repository)
        .env("DOOM_TEST_CALLER_HOME", &caller_home)
        .env("DOOM_TEST_EXPECTED_EMACS", &fake_neomacs)
        .env("DOOM_TEST_REPORT", &report)
        .output()
        .expect("run Doom installation contract");
    assert!(
        output.status.success(),
        "contract failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let report = fs::read_to_string(report).unwrap();
    assert!(report.contains("args=--force install\n"));
    assert!(report.contains(&format!("emacs={}\n", fake_neomacs.display())));
    assert!(!report.contains(&format!("home={}\n", caller_home.display())));
}

/// Every way a nextest config can make a test wait for pool slots: a
/// `threads-required` on a profile or override (any value: a number, including
/// one equal to the pool, `"num-cpus"` or `"num-test-threads"`), a
/// `test-group` assignment, a `max-threads` key, any `[test-groups]` table
/// (top level or per profile), or a profile with `test-threads <= 1` (nextest
/// reads `n <= 0` as `num_cpus + n`, clamped to 1).  Parsed as TOML, so comments, spacing and
/// inline-table overrides cannot hide a key.
fn nextest_pool_slot_reservations(nextest: &str) -> Vec<String> {
    const RESERVATION_KEYS: [&str; 3] = ["threads-required", "test-group", "max-threads"];
    let config: toml::Table = toml::from_str(nextest).expect("nextest config parses as TOML");
    let mut found = Vec::new();
    if let Some(groups) = config.get("test-groups") {
        found.push(format!("[test-groups] = {groups}"));
    }
    let Some(profiles) = config.get("profile").and_then(toml::Value::as_table) else {
        return found;
    };
    for (name, profile) in profiles {
        let Some(profile) = profile.as_table() else {
            continue;
        };
        // nextest reads a non-positive count as num_cpus + n, clamped to 1, so
        // `test-threads = -999` is as sequential as `test-threads = 1`.
        if let Some(threads) = profile
            .get("test-threads")
            .and_then(toml::Value::as_integer)
            .filter(|&n| n <= 1)
        {
            found.push(format!("[profile.{name}] test-threads = {threads}"));
        }
        if let Some(groups) = profile.get("test-groups") {
            found.push(format!("[profile.{name}.test-groups] = {groups}"));
        }
        for key in RESERVATION_KEYS {
            if let Some(value) = profile.get(key) {
                found.push(format!("[profile.{name}] {key} = {value}"));
            }
        }
        let overrides = profile
            .get("overrides")
            .and_then(toml::Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        for entry in overrides.iter().filter_map(toml::Value::as_table) {
            for key in RESERVATION_KEYS {
                if let Some(value) = entry.get(key) {
                    let filter = entry
                        .get("filter")
                        .map(ToString::to_string)
                        .unwrap_or_default();
                    found.push(format!(
                        "[profile.{name}.overrides] {filter}: {key} = {value}"
                    ));
                }
            }
        }
    }
    found
}

#[test]
fn nextest_never_reserves_the_whole_test_pool() {
    let nextest = include_str!(concat!(
        env!("CARGO_WORKSPACE_DIR"),
        "/.config/nextest.toml"
    ));
    assert!(nextest.contains("filter = 'package(neomacs-melpa-tests)'"));
    // Every test runs in parallel: a family that is sensitive to contention
    // must have its test fixed, not reserve pool slots (whole or numeric).
    let reserving = nextest_pool_slot_reservations(nextest);
    assert!(
        reserving.is_empty(),
        "pool-slot reservations: {reserving:?}"
    );
}

#[test]
fn nextest_pool_slot_guard_rejects_every_reservation_shape() {
    let rejected = [
        // numeric, below the pool
        "[[profile.default.overrides]]\nfilter = 'test(a)'\nthreads-required = 4\n",
        // numeric, equal to the pool: drains it like num-test-threads
        "[profile.default]\ntest-threads = 24\n[[profile.default.overrides]]\nfilter = 'test(a)'\nthreads-required = 24\n",
        "[[profile.default.overrides]]\nfilter = 'test(a)'\nthreads-required = \"num-cpus\"\n",
        "[[profile.default.overrides]]\nfilter = 'test(a)'\nthreads-required = \"num-test-threads\"\n",
        // a non-default profile
        "[[profile.oracle-slow.overrides]]\nfilter = 'test(a)'\nthreads-required = 2\n",
        // on the profile itself
        "[profile.ci]\nthreads-required = 2\n",
        // test groups
        "[test-groups]\nserial = { max-threads = 1 }\n",
        "[[profile.default.overrides]]\nfilter = 'test(a)'\ntest-group = 'serial'\n",
        "[[profile.default.overrides]]\nfilter = 'test(a)'\nmax-threads = 1\n",
        // a sequential profile
        "[profile.ci]\ntest-threads = 1\n",
        // nextest clamps num_cpus + n to 1, so these are sequential too
        "[profile.ci]\ntest-threads = 0\n",
        "[profile.ci]\ntest-threads = -999\n",
        // a per-profile group table, whether or not nextest accepts it
        "[profile.ci.test-groups]\nserial = { max-threads = 1 }\n",
        // inline-table overrides and odd spacing
        "[profile.default]\noverrides = [ { filter = 'test(a)', \"threads-required\"=3 } ]\n",
    ];
    for shape in rejected {
        assert!(
            !nextest_pool_slot_reservations(shape).is_empty(),
            "guard accepted a reservation shape:\n{shape}"
        );
    }
    let accepted = [
        "[profile.default]\ntest-threads = 24\n",
        "[profile.default]\ntest-threads = \"num-cpus\"\n",
        "# threads-required = 4 in a comment is not a key\n[[profile.default.overrides]]\nfilter = 'test(a)'\nslow-timeout = { period = \"60s\", terminate-after = 1 }\n",
    ];
    for shape in accepted {
        assert_eq!(
            nextest_pool_slot_reservations(shape),
            Vec::<String>::new(),
            "guard rejected a non-reservation:\n{shape}"
        );
    }
}

#[test]
fn windows_installer_removes_the_legacy_path_rewrite_implementation() {
    let installer = include_str!(concat!(
        env!("CARGO_WORKSPACE_DIR"),
        "/assets/windows-installer.nsi"
    ));

    for forbidden in [
        "ENVIRONMENT_KEY",
        "WriteRegExpandStr",
        "AddToSystemPath",
        "RemoveFromSystemPath",
        "AddedToPath",
    ] {
        assert!(
            !installer.contains(forbidden),
            "legacy whole-PATH rewrite marker must stay removed; found {forbidden}"
        );
    }
}

#[test]
fn windows_installer_defaults_to_a_non_elevated_user_scope() {
    let installer = include_str!(concat!(
        env!("CARGO_WORKSPACE_DIR"),
        "/assets/windows-installer.nsi"
    ));

    assert!(installer.contains("RequestExecutionLevel user"));
    assert!(installer.contains(r#"InstallDir "$LOCALAPPDATA\Programs\${PRODUCT_NAME}""#));
    assert!(installer.contains("SetShellVarContext current"));
    assert!(
        !installer.lines().any(|line| {
            let line = line.trim_start();
            line.starts_with("ReadRegStr HKLM")
                || line.starts_with("WriteRegStr HKLM")
                || line.starts_with("WriteRegDWORD HKLM")
                || line.starts_with("DeleteRegKey HKLM")
        }),
        "default Windows installer must not mutate machine-scoped registration"
    );
}

#[test]
fn windows_installer_owns_app_paths_for_both_commands() {
    let installer = include_str!(concat!(
        env!("CARGO_WORKSPACE_DIR"),
        "/assets/windows-installer.nsi"
    ));

    for executable in ["neomacs.exe", "neomacsclient.exe"] {
        let app_path = format!(r#"App Paths\{executable}"#);
        let installed_executable = format!(r#"$INSTDIR\bin\{executable}"#);
        assert!(
            installer.contains(&app_path),
            "installer must register {executable} with Windows App Paths"
        );
        assert!(
            installer.contains(&installed_executable),
            "App Paths registration must resolve to {installed_executable}"
        );
    }

    assert!(installer.contains("!macro RemoveOwnedAppPath KEY EXECUTABLE"));
    assert!(installer.contains("DeleteRegKey /ifempty HKCU \"${KEY}\""));
    assert!(
        installer.contains(
            "!insertmacro RemoveOwnedAppPath \"${NEOMACS_APP_PATH_KEY}\" \"neomacs.exe\""
        )
    );
    assert!(installer.contains(
        "!insertmacro RemoveOwnedAppPath \"${NEOMACSCLIENT_APP_PATH_KEY}\" \"neomacsclient.exe\""
    ));
}

#[test]
fn windows_installer_owns_current_user_start_menu_shortcuts() {
    let installer = include_str!(concat!(
        env!("CARGO_WORKSPACE_DIR"),
        "/assets/windows-installer.nsi"
    ));

    assert!(installer.contains(
        r#"CreateShortcut "$SMPROGRAMS\${PRODUCT_NAME}\${PRODUCT_NAME}.lnk" "$INSTDIR\bin\runneomacs.exe""#
    ));
    assert!(installer.contains(
        r#"CreateShortcut "$SMPROGRAMS\${PRODUCT_NAME}\Uninstall ${PRODUCT_NAME}.lnk" "$INSTDIR\uninstall.exe""#
    ));
    assert!(installer.contains(r#"Delete "$SMPROGRAMS\${PRODUCT_NAME}\${PRODUCT_NAME}.lnk""#));
    assert!(
        installer.contains(r#"Delete "$SMPROGRAMS\${PRODUCT_NAME}\Uninstall ${PRODUCT_NAME}.lnk""#)
    );
    assert!(installer.contains("Function un.onInit"));
    assert_eq!(installer.matches("SetShellVarContext current").count(), 2);
}

#[test]
fn windows_installer_publishes_complete_owned_uninstall_metadata() {
    let installer = include_str!(concat!(
        env!("CARGO_WORKSPACE_DIR"),
        "/assets/windows-installer.nsi"
    ));

    for field in [
        "DisplayName",
        "DisplayVersion",
        "Publisher",
        "URLInfoAbout",
        "InstallLocation",
        "DisplayIcon",
        "UninstallString",
        "QuietUninstallString",
        "EstimatedSize",
        "NoModify",
        "NoRepair",
    ] {
        assert!(
            installer.contains(&format!(r#""{field}""#)),
            "Apps & Features metadata must include {field}"
        );
    }
    assert!(installer.contains(r#"!define PRODUCT_REGISTRATION_NAME "${PRODUCT_NAME} (User)""#));
    assert!(installer.contains(r#"'"$INSTDIR\uninstall.exe"'"#));
}

#[test]
fn windows_installer_removes_the_previous_owned_payload_before_replacement() {
    let installer = include_str!(concat!(
        env!("CARGO_WORKSPACE_DIR"),
        "/assets/windows-installer.nsi"
    ));

    assert!(installer.contains("Function RemovePreviousUserInstallation"));
    assert!(installer.contains(r#"ExecWait '"$R0\uninstall.exe" /S _?=$R0' $R1"#));

    let initialization = installer
        .split_once("Function .onInit")
        .and_then(|(_, rest)| rest.split_once("FunctionEnd"))
        .map(|(body, _)| body)
        .expect("installer must define .onInit");
    assert!(
        !initialization.contains("Call RemovePreviousUserInstallation"),
        "opening and cancelling the installer must not remove the current version"
    );

    let install_section = installer
        .split_once(r#"Section "!${PRODUCT_NAME}" SEC_MAIN"#)
        .and_then(|(_, rest)| rest.split_once("SectionEnd"))
        .map(|(body, _)| body)
        .expect("installer must define its main installation section");
    let first_instruction = install_section
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .expect("main installation section must not be empty");
    assert_eq!(first_instruction, "Call RemovePreviousUserInstallation");
}

#[test]
#[cfg(unix)]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn windows_uninstall_manifest_names_only_packaged_files_and_empty_directories() {
    let repo_root = repository_root();
    let fixture = test_temp_dir();
    let package = fixture.join("package");
    let output = fixture.join("uninstall-files.nsh");
    fs::create_dir_all(package.join("bin")).unwrap();
    fs::create_dir_all(package.join("share/neomacs/lisp")).unwrap();
    fs::write(package.join("bin/neomacs.exe"), b"fixture").unwrap();
    fs::write(package.join("share/neomacs/lisp/startup.el"), b"fixture").unwrap();

    let result = Command::new("bash")
        .arg(repo_root.join("scripts/generate-nsis-uninstall-include.sh"))
        .arg(&package)
        .arg(&output)
        .output()
        .expect("run uninstall-manifest generator");
    assert!(
        result.status.success(),
        "generator failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );

    let manifest = fs::read_to_string(output).unwrap();
    assert!(manifest.contains(r#"Delete "$INSTDIR\bin\neomacs.exe""#));
    assert!(manifest.contains(r#"Delete "$INSTDIR\share\neomacs\lisp\startup.el""#));
    assert!(manifest.contains(r#"RMDir "$INSTDIR\share\neomacs\lisp""#));
    assert!(manifest.contains(r#"RMDir "$INSTDIR""#));
    assert!(
        !manifest.contains("RMDir /r"),
        "uninstaller must preserve files not owned by its package manifest"
    );
}

#[test]
#[cfg(unix)]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn windows_gstreamer_packager_accepts_official_pango_runtime_shape() {
    let repo_root = repository_root();
    let fixture = test_temp_dir();
    let gst_root = fixture.join("gstreamer");
    let gst_bin = gst_root.join("bin");
    let package_root = fixture.join("package");
    fs::create_dir_all(&gst_bin).unwrap();
    fs::create_dir_all(&package_root).unwrap();

    // This is the Pango runtime shape shipped by GStreamer 1.28.6's official
    // Windows MSVC installer.  Windows uses the native Pangowin32 backend;
    // the package intentionally does not contain the Unix PangoFT2 backend.
    let runtime_dlls = [
        "glib-2.0-0.dll",
        "gobject-2.0-0.dll",
        "gstreamer-1.0-0.dll",
        "gstvideo-1.0-0.dll",
        "cairo-2.dll",
        "pango-1.0-0.dll",
        "pangocairo-1.0-0.dll",
        "pangowin32-1.0-0.dll",
    ];
    for dll in runtime_dlls {
        fs::write(
            gst_bin.join(
                ::neomacs_test_env::RelativeTestPath::new(dll).expect("relative test fixture path"),
            ),
            b"fixture",
        )
        .unwrap();
    }

    let output = Command::new("bash")
        .arg(repo_root.join("scripts/vendor-windows-gstreamer-runtime.sh"))
        .arg("--package-root")
        .arg(&package_root)
        .arg("--bin-dir")
        .arg(&package_root)
        .env("GSTREAMER_ROOT", &gst_root)
        .output()
        .expect("run Windows GStreamer runtime packager");

    assert!(
        output.status.success(),
        "official Windows Pango runtime shape must be packageable; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    for dll in runtime_dlls {
        assert!(
            package_root.join(dll).is_file(),
            "packager must copy {dll} beside neomacs.exe"
        );
    }
}

fn parse_options(args: &[&str]) -> FreshBuildOptions {
    // Hermetic: the parser's environment inputs are injected, so an ambient
    // CARGO_TARGET_DIR (the P2 baseline's path-test failure) cannot change
    // the expected `/repo/target/<profile>` result.
    FreshBuildOptions::parse_with_env(
        PathBuf::from("/repo"),
        args.iter().map(OsString::from),
        ParseEnv::default(),
    )
    .unwrap()
}

#[test]
fn parse_without_release_is_rejected() {
    let result = FreshBuildOptions::parse(PathBuf::from("/repo"), std::iter::empty::<OsString>());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("--release"),
        "fresh-build without --release must be rejected with a --release hint; got: {err}"
    );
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
    assert!(!incremental.is_bootstrap_clean());
    assert!(incremental.bootstrap_clean_proof().is_none());

    let explicit = BytecodePlan::of(&parse_options(&["--release", "--incremental"]));
    assert!(!explicit.is_bootstrap_clean());

    let bootstrap = BytecodePlan::of(&parse_options(&["--release", "--bootstrap-clean"]));
    assert!(bootstrap.is_bootstrap_clean());
    assert!(bootstrap.bootstrap_clean_proof().is_some());

    let keep = BytecodePlan::of(&parse_options(&["--release", "--no-byte-compile"]));
    assert!(!keep.is_bootstrap_clean());
    assert!(keep.bootstrap_clean_proof().is_none());
}

/// GNU's `make bootstrap` removes the Info files before building
/// (doc/misc/Makefile.in:297), so every manual is compiled again; plain `make`
/// recompiles only what the prerequisites select.
#[test]
fn info_selection_follows_the_resolved_bootstrap_clean_build() {
    use BytecodePlan::{Bootstrap, Incremental, KeepExisting};

    // An incremental build, and one that keeps the bytecode.
    assert_eq!(
        info_selection(
            &parse_options(&["--release"]),
            Incremental(WillRecompileLisp(()))
        ),
        InfoSelection::Stale
    );
    assert_eq!(
        info_selection(
            &parse_options(&["--release", "--incremental"]),
            Incremental(WillRecompileLisp(()))
        ),
        InfoSelection::Stale
    );
    assert_eq!(
        info_selection(
            &parse_options(&["--release", "--no-byte-compile"]),
            KeepExisting
        ),
        InfoSelection::Stale
    );

    // A build that escalated to a bootstrap-clean sweep, with no flag given.
    assert_eq!(
        info_selection(
            &parse_options(&["--release"]),
            Bootstrap(WillRecompileLisp(()))
        ),
        InfoSelection::All
    );
    // One asked for with the flag.
    assert_eq!(
        info_selection(
            &parse_options(&["--release", "--bootstrap-clean"]),
            Bootstrap(WillRecompileLisp(()))
        ),
        InfoSelection::All
    );
    // The flag was asked for, whatever the bytecode plan makes of it.
    assert_eq!(
        info_selection(
            &parse_options(&["--release", "--bootstrap-clean", "--no-byte-compile"]),
            KeepExisting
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

    assert_eq!(capabilities.cargo_features(), &[CargoCapability::Video]);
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
            OsString::from("video"),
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
            OsString::from("windows-tools"),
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

/// The peer ruling for the fresh-build stamp: lisp/ldefs-boot.el is the one
/// tracked file the pipeline regenerates, and fresh-build restores its
/// pre-build bytes BEFORE stamping the tree.  Pin both directions: a changed
/// file is rewritten, an identical one is left alone (and reported as not
/// rewritten, so the pipeline only prints its INFO line when it acted).
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
    symlink("missing-target", pkg.join("subdirs.el")).unwrap();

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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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

    remove_primary_loaddefs_for_regeneration(
        plan,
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
        BytecodePlan::of(&options),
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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

// ---------------------------------------------------------------------------
// Ledger 210: the motion-parity harness must publish the frame it swept.
//
// `scripts/motion-parity-audit.el' asks 3312 questions about windows of a
// particular width, and the answers change with the terminal: the same tree
// answers COLD 130 / WARM 352 at 160 columns and COLD 160 / WARM 444 at 80.
// Ledger 205 published the first pair and ledger 209 the second, and the
// difference was read as a 30-cold / 92-warm motion regression that never
// existed.  The comparator used to SKIP the `CONFIG' lines, so neither its
// output nor its exit status could tell the two sweeps apart.
//
// The rule the fix installs is one sentence: a divergence count taken across
// two geometries is not a parity number, whatever made them differ.  So the two
// files must agree about the frame AND about every window they describe, or the
// comparison is refused -- with the disagreeing rows printed, so a real
// window-geometry divergence stays visible instead of being swallowed.
// ---------------------------------------------------------------------------

/// One `scripts/motion-parity-audit.el` output holding a single probe.
fn motion_parity_fixture(frame: (u32, u32), width: u32, height: u32, value: &str) -> String {
    format!(
        "GEOMETRY frame-width={} frame-height={} probes=1\n\
         CONFIG full-wrap width={width} height={height} tl=nil ww=nil tpww=50 vlm=nil\n\
         full-wrap|1|vm0|{value}\n",
        frame.0, frame.1
    )
}

fn run_motion_parity_compare(
    repo_root: &Path,
    gnu: &Path,
    neo: &Path,
    flags: &[&str],
) -> std::process::Output {
    let mut command = Command::new("python3");
    command
        .arg(repo_root.join("scripts/motion-parity-compare.py"))
        .arg(gnu)
        .arg(neo);
    for flag in flags {
        command.arg(flag);
    }
    command.output().expect("run motion-parity-compare.py")
}

fn motion_parity_repo_root() -> PathBuf {
    repository_root()
}

#[test]
#[cfg(unix)]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn motion_parity_compare_refuses_two_sweeps_of_different_frames() {
    let fixture = test_temp_dir();
    let wide = fixture.join("gnu-160.txt");
    let narrow = fixture.join("neo-80.txt");
    fs::write(&wide, motion_parity_fixture((160, 49), 160, 47, "(0 1)")).unwrap();
    fs::write(&narrow, motion_parity_fixture((80, 23), 80, 21, "(0 1)")).unwrap();

    let output = run_motion_parity_compare(&motion_parity_repo_root(), &wide, &narrow, &[]);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        output.status.code(),
        Some(2),
        "a count taken across two frames is not a parity number, so the \
         comparator must refuse it:\n{combined}"
    );
    assert!(
        combined.contains("frame 160x49") && combined.contains("frame 80x23"),
        "the refusal must name both frames:\n{combined}"
    );
}

#[test]
#[cfg(unix)]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn motion_parity_compare_allows_a_geometry_mismatch_only_when_asked() {
    let fixture = test_temp_dir();
    let wide = fixture.join("gnu-160.txt");
    let narrow = fixture.join("neo-80.txt");
    fs::write(&wide, motion_parity_fixture((160, 49), 160, 47, "(0 1)")).unwrap();
    fs::write(&narrow, motion_parity_fixture((80, 23), 80, 21, "(0 1)")).unwrap();

    let output = run_motion_parity_compare(
        &motion_parity_repo_root(),
        &wide,
        &narrow,
        &["--allow-geometry-mismatch"],
    );
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "the override must let a deliberate geometry study proceed:\n{stdout}"
    );
    assert!(
        stdout.contains("GEOMETRY MISMATCH"),
        "and the headline must keep saying the count is suspect:\n{stdout}"
    );
}

#[test]
#[cfg(unix)]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn motion_parity_compare_headline_carries_the_frame_it_measured() {
    let fixture = test_temp_dir();
    let gnu = fixture.join("gnu.txt");
    let neo = fixture.join("neo.txt");
    fs::write(&gnu, motion_parity_fixture((80, 23), 80, 21, "(0 1)")).unwrap();
    fs::write(&neo, motion_parity_fixture((80, 23), 80, 21, "(0 8)")).unwrap();

    let output = run_motion_parity_compare(&motion_parity_repo_root(), &gnu, &neo, &[]);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "one frame, one sweep, one comparison:\n{stdout}"
    );
    let headline = stdout.lines().next().unwrap_or_default();
    assert!(
        headline.contains("divergent=1"),
        "the probe still has to be counted:\n{stdout}"
    );
    assert!(
        headline.contains("frame 80x23"),
        "a pasted count must carry the frame it was measured in:\n{stdout}"
    );
}

#[test]
#[cfg(unix)]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn motion_parity_compare_refuses_when_the_two_editors_describe_different_windows() {
    let fixture = test_temp_dir();
    let gnu = fixture.join("gnu.txt");
    let neo = fixture.join("neo.txt");
    // Same frame -- the same question -- but the two editors answer it with
    // different window heights.  A count over windows of different heights is
    // still not a parity number, so it is refused; the row is printed so a real
    // window-geometry divergence stays visible instead of being swallowed.
    fs::write(&gnu, motion_parity_fixture((80, 23), 80, 20, "(0 1)")).unwrap();
    fs::write(&neo, motion_parity_fixture((80, 23), 80, 21, "(0 1)")).unwrap();

    let output = run_motion_parity_compare(&motion_parity_repo_root(), &gnu, &neo, &[]);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        output.status.code(),
        Some(2),
        "windows of different heights are different questions:\n{combined}"
    );
    assert!(
        combined.contains("!! full-wrap"),
        "and the disagreeing row must be shown, marked the way ledger 201's \
         comparator marks its own:\n{combined}"
    );
    assert!(
        combined.contains("height=20") && combined.contains("height=21"),
        "with both answers named:\n{combined}"
    );
}

#[test]
#[cfg(unix)]
fn motion_parity_pty_driver_reports_the_editor_exit_status() {
    // Ledger 210: this driver used to end in an unconditional `sys.exit(0)',
    // so an editor that crashed, was missing, or died on a signal was reported
    // as a successful sweep.  A driver that cannot fail is a false-green
    // generator, and the sweep runner's failure detection sits on top of it.
    let driver = motion_parity_repo_root().join("scripts/motion-parity-pty.py");
    let cases: [(&[&str], i32); 4] = [
        (&["/bin/sh", "-c", "exit 0"], 0),
        (&["/bin/sh", "-c", "exit 3"], 3),
        (&["/bin/sh", "-c", "kill -TERM $$"], 143),
        (&["/bin/no-such-editor"], 127),
    ];
    for (argv, expected) in cases {
        let output = Command::new("python3")
            .arg(&driver)
            .args(argv)
            .output()
            .expect("run motion-parity-pty.py");
        assert_eq!(
            output.status.code(),
            Some(expected),
            "the driver must report {argv:?}'s own status, not its own optimism"
        );
    }
}

#[test]
#[cfg(unix)]
fn motion_parity_audit_run_fails_when_the_sweep_wrote_no_probes() {
    // A sweep that wrote nothing is a failed sweep, even when the editor exits
    // 0 -- the question a check must answer is what it reports when the
    // artifact is EMPTY, not only when it is absent.
    let repo_root = motion_parity_repo_root();
    let fixture = test_temp_dir();
    let out = fixture.join("no-probes.txt");
    let output = Command::new("bash")
        .arg(repo_root.join("scripts/l205-audit-run.sh"))
        .args(["/bin/sh", "scripts/motion-parity-audit.el", "L195_OUT"])
        .arg(&out)
        .args(["L195_REDISPLAY", "0", "80", "24"])
        .current_dir(&repo_root)
        .output()
        .expect("run l205-audit-run.sh");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output.status.success(),
        "an empty sweep must not be reported as a good one:\n{combined}"
    );
    assert!(
        combined.contains("produced no probes"),
        "and it must say which editor produced nothing:\n{combined}"
    );
}

#[test]
#[cfg(unix)]
fn motion_parity_audit_run_says_when_the_editor_itself_could_not_be_run() {
    // Ledger 211, from a real incident.  A rebuild in the SHARED GNU mirror
    // deleted `src/emacs' mid-session, so the shared user-level `emacs' symlink became
    // a broken symlink and the sweep's GNU side exited 127 with an EMPTY pty
    // log.
    //
    // Ledger 210's guards did their job and this test is not about them: the
    // driver reported 127 instead of 0, the runner failed instead of
    // publishing, and the sweep printed `SWEEP FAILED (gnu)' -- naming the
    // SIDE -- and `SWEEP INCOMPLETE'.  Nothing was published.  What the runner
    // did NOT do was say WHY: it knows the editor's exit status and does not
    // interpret it, so a missing editor reads as the same generic "produced no
    // probes" as an editor that ran and wrote nothing.  Those are different
    // failures and only one of them is about the sweep.
    //
    // 127 is the shell's own answer for "not found or not executable", and it
    // is what scripts/motion-parity-pty.py deliberately exits with.
    let repo_root = motion_parity_repo_root();
    let fixture = test_temp_dir();
    let out = fixture.join("missing-editor.txt");
    let missing = fixture.join("no-such-editor");
    let output = Command::new("bash")
        .arg(repo_root.join("scripts/l205-audit-run.sh"))
        .arg(&missing)
        .args(["scripts/motion-parity-audit.el", "L195_OUT"])
        .arg(&out)
        .args(["L195_REDISPLAY", "0", "80", "24"])
        .current_dir(&repo_root)
        .output()
        .expect("run l205-audit-run.sh");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        output.status.code(),
        Some(127),
        "a missing editor must keep the shell's own status:\n{combined}"
    );
    assert!(
        combined.contains("could not be RUN"),
        "and the runner must say the EDITOR could not be run, not merely that \
         the sweep is empty -- those are different failures:\n{combined}"
    );
    assert!(
        combined.contains(&missing.display().to_string()),
        "naming the editor it could not run:\n{combined}"
    );
}

#[test]
fn motion_parity_sweep_publishes_every_documented_geometry() {
    // Ledger 210: one width cannot be the whole answer -- at 160 columns the
    // divergent set is a strict subset of the 80-column one -- so the sweep
    // that produces publishable numbers runs a documented SET.
    let sweep = include_str!(concat!(
        env!("CARGO_WORKSPACE_DIR"),
        "/scripts/motion-parity-sweep.sh"
    ));
    assert!(
        sweep.contains("WIDTH_SET=\"80x24 160x50\""),
        "80 for coverage, 160 for continuity with every number already published"
    );
    assert!(
        sweep.contains("for prot in cold warm"),
        "both protocols, because a defect in the scanner is invisible under WARM"
    );
    assert!(
        !sweep.contains("--allow-geometry-mismatch"),
        "the sweep that produces published numbers must never override the guard"
    );
    assert!(
        sweep.contains("SWEEP INCOMPLETE -- do not publish a partial set"),
        "a refused or failed cell has to stop the sweep being quoted"
    );
}

#[test]
#[cfg(unix)]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn motion_parity_compare_refuses_a_sweep_that_did_not_write_its_probes() {
    // The most dangerous answer a comparator can give is a perfect one taken
    // from nothing.  Two empty files used to score `divergent=0' with exit 0,
    // and a header-only file -- geometry stamped, no probes -- did the same
    // while looking legitimate.  Ledger 210.
    let repo_root = motion_parity_repo_root();
    let fixture = test_temp_dir();

    let empty_a = fixture.join("empty-a.txt");
    let empty_b = fixture.join("empty-b.txt");
    fs::write(&empty_a, "").unwrap();
    fs::write(&empty_b, "").unwrap();
    let output = run_motion_parity_compare(&repo_root, &empty_a, &empty_b, &[]);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        output.status.code(),
        Some(3),
        "an empty sweep must not score at all:\n{combined}"
    );
    assert!(
        combined.contains("0 probes"),
        "and it must say the sweep wrote nothing:\n{combined}"
    );

    // A sweep that wrote SOME of its probes is just as failed, and the file
    // says so itself: `probes=' is what the sweep declares it wrote.
    let full = fixture.join("full.txt");
    let short = fixture.join("short.txt");
    fs::write(&full, motion_parity_fixture((80, 23), 80, 21, "(0 1)")).unwrap();
    fs::write(
        &short,
        "GEOMETRY frame-width=80 frame-height=23 probes=2\n\
         CONFIG full-wrap width=80 height=21 tl=nil ww=nil tpww=50 vlm=nil\n\
         full-wrap|1|vm0|(0 1)\n",
    )
    .unwrap();
    let output = run_motion_parity_compare(&repo_root, &full, &short, &[]);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        output.status.code(),
        Some(3),
        "a truncated sweep must not score either:\n{combined}"
    );
    assert!(
        combined.contains("1 probes, but the sweep says it wrote 2"),
        "and the file's own declaration is what catches it:\n{combined}"
    );
}

#[test]
fn motion_parity_audit_stamps_the_frame_and_the_window_height() {
    let audit = include_str!(concat!(
        env!("CARGO_WORKSPACE_DIR"),
        "/scripts/motion-parity-audit.el"
    ));
    assert!(
        audit.contains("\"GEOMETRY frame-width=%s frame-height=%s probes=%s\""),
        "the sweep must record the frame it ran in, because the answers depend on it"
    );
    assert!(
        audit.contains("CONFIG %s width=%s height=%s"),
        "and the window height too: `move-to-window-line' with nil asks for the \
         MIDDLE row, so a taller window is a different question"
    );
}

/// A minimal Lisp tree for `--check`: `lisp/Makefile.in`, `lisp/loadup.el`,
/// and whatever sources the test adds under `lisp/`.
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn check_fixture(makefile: &str) -> (TestScratchDir, PathBuf) {
    let root = test_temp_dir();
    let lisp = root.join("lisp");
    fs::create_dir_all(&lisp).unwrap();
    fs::write(lisp.join("Makefile.in"), makefile).unwrap();
    fs::write(lisp.join("loadup.el"), "").unwrap();
    (root, lisp)
}

fn check_options(root: &Path) -> FreshBuildOptions {
    FreshBuildOptions::parse_with_env(
        root.to_path_buf(),
        ["--check"].into_iter().map(OsString::from),
        ParseEnv::default(),
    )
    .unwrap()
}

fn write_fresh_elc(source: &Path) {
    write_elc_newer_than(source, source);
}

#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn write_file_newer_than(path: &Path, contents: &str, older: &Path) {
    let older_mtime = fs::metadata(older).unwrap().modified().unwrap();
    for attempt in 0..200 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        fs::write(path, format!("{contents} {attempt}\n")).unwrap();
        if fs::metadata(path).unwrap().modified().unwrap() > older_mtime {
            return;
        }
    }
    panic!(
        "{} did not become newer than {}",
        path.display(),
        older.display()
    );
}

fn test_temp_dir() -> TestScratchDir {
    TestScratchDir::new_in(repository_root().join("tmp"), "xtask-tests")
        .expect("create xtask test scratch")
}

#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn write_elc_newer_than(source: &Path, older: &Path) {
    let older_mtime = fs::metadata(older).unwrap().modified().unwrap();
    let elc = source.with_extension("elc");
    for attempt in 0..200 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        fs::write(&elc, format!("elc {attempt}\n")).unwrap();
        let elc_mtime = fs::metadata(&elc).unwrap().modified().unwrap();
        if elc_mtime > older_mtime {
            return;
        }
    }
    panic!(
        "{} did not become newer than {}",
        elc.display(),
        older.display()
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
        restored, 1,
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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

/// Count `.elc` under ROOT whose `.el` sibling is strictly newer -- the same
/// predicate `neovm-core`'s `stale_lisp_bytecode` and GNU's `%.elc: %.el` use.
fn stale_bytecode_count(root: &Path) -> usize {
    let mut compiled = Vec::new();
    collect_lisp_bytecode_files(root, &mut compiled).unwrap();
    compiled
        .into_iter()
        .filter(|path| {
            let source = path.with_extension("el");
            let Ok(source_mtime) = fs::metadata(&source).and_then(|meta| meta.modified()) else {
                return false;
            };
            let Ok(compiled_mtime) = fs::metadata(path).and_then(|meta| meta.modified()) else {
                return false;
            };
            source_mtime > compiled_mtime
        })
        .count()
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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

    remove_primary_loaddefs_for_regeneration(
        plan,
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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

    remove_primary_loaddefs_for_regeneration(
        plan,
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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

    remove_primary_loaddefs_for_regeneration(
        plan,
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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

// ---------------------------------------------------------------------------
// Ledger 211: a parity count going DOWN is not evidence that a change helped.
//
// A behaviour change in the motion engines can fix twelve probes and break
// three, and the comparator's headline `divergent=' will still fall.  The
// number such a change owes its reader is NEWLY DIVERGENT -- probes the two
// editors agreed on before and disagree on after -- and it must be zero.
// `scripts/motion-parity-delta.py' computes it, and it inherits every refusal
// ledger 210 built into the comparator, because it asks a strictly harder
// question: two EMPTY files must not score `newly divergent 0', and a BEFORE
// taken at 160 columns against an AFTER taken at 80 is a geometry difference
// wearing a regression's clothes.
// ---------------------------------------------------------------------------

/// One `scripts/motion-parity-audit.el` output holding several probes.
fn motion_parity_fixture_probes(
    frame: (u32, u32),
    width: u32,
    height: u32,
    probes: &[(&str, &str)],
) -> String {
    let mut out = format!(
        "GEOMETRY frame-width={} frame-height={} probes={}\n\
         CONFIG full-wrap width={width} height={height} tl=nil ww=nil tpww=50 vlm=nil\n",
        frame.0,
        frame.1,
        probes.len()
    );
    for (motion, value) in probes {
        out.push_str(&format!("full-wrap|1|{motion}|{value}\n"));
    }
    out
}

fn run_motion_parity_delta(
    repo_root: &Path,
    before_gnu: &Path,
    before_neo: &Path,
    after_gnu: &Path,
    after_neo: &Path,
) -> std::process::Output {
    Command::new("python3")
        .arg(repo_root.join("scripts/motion-parity-delta.py"))
        .arg(before_gnu)
        .arg(before_neo)
        .arg(after_gnu)
        .arg(after_neo)
        .output()
        .expect("run motion-parity-delta.py")
}

fn motion_parity_delta_output(output: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
#[cfg(unix)]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn motion_parity_delta_refuses_a_sweep_that_wrote_nothing() {
    let fixture = test_temp_dir();
    let before_gnu = fixture.join("before-gnu.txt");
    let before_neo = fixture.join("before-neo.txt");
    let after_gnu = fixture.join("after-gnu.txt");
    let after_neo = fixture.join("after-neo.txt");
    let probes = motion_parity_fixture_probes((80, 23), 80, 21, &[("vm0", "(0 1)")]);
    fs::write(&before_gnu, &probes).unwrap();
    fs::write(&before_neo, &probes).unwrap();
    // The dangerous answer is available here: two EMPTY files hold no
    // disagreements, so a naive delta would report `newly divergent 0' -- a
    // perfect result taken from nothing.
    fs::write(&after_gnu, "").unwrap();
    fs::write(&after_neo, "").unwrap();

    let output = run_motion_parity_delta(
        &motion_parity_repo_root(),
        &before_gnu,
        &before_neo,
        &after_gnu,
        &after_neo,
    );
    let combined = motion_parity_delta_output(&output);
    assert_eq!(
        output.status.code(),
        Some(3),
        "an empty AFTER sweep must be refused, not scored as a clean delta:\n{combined}"
    );
    assert!(
        combined.contains("the sweep wrote nothing"),
        "the refusal must say the sweep wrote nothing:\n{combined}"
    );
}

#[test]
#[cfg(unix)]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn motion_parity_delta_refuses_a_before_and_after_taken_in_different_frames() {
    let fixture = test_temp_dir();
    let before_gnu = fixture.join("before-gnu.txt");
    let before_neo = fixture.join("before-neo.txt");
    let after_gnu = fixture.join("after-gnu.txt");
    let after_neo = fixture.join("after-neo.txt");
    let wide = motion_parity_fixture_probes((160, 49), 160, 47, &[("vm0", "(0 1)")]);
    let narrow = motion_parity_fixture_probes((80, 23), 80, 21, &[("vm0", "(0 1)")]);
    fs::write(&before_gnu, &wide).unwrap();
    fs::write(&before_neo, &wide).unwrap();
    fs::write(&after_gnu, &narrow).unwrap();
    fs::write(&after_neo, &narrow).unwrap();

    let output = run_motion_parity_delta(
        &motion_parity_repo_root(),
        &before_gnu,
        &before_neo,
        &after_gnu,
        &after_neo,
    );
    let combined = motion_parity_delta_output(&output);
    assert_eq!(
        output.status.code(),
        Some(2),
        "a delta taken across two frames is a geometry difference, not a \
         regression, and must be refused:\n{combined}"
    );
    assert!(
        combined.contains("frame 160x49") && combined.contains("frame 80x23"),
        "the refusal must name both frames:\n{combined}"
    );
}

#[test]
#[cfg(unix)]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn motion_parity_delta_fails_when_a_probe_that_agreed_becomes_divergent() {
    let fixture = test_temp_dir();
    let before_gnu = fixture.join("before-gnu.txt");
    let before_neo = fixture.join("before-neo.txt");
    let after_gnu = fixture.join("after-gnu.txt");
    let after_neo = fixture.join("after-neo.txt");
    let gnu =
        motion_parity_fixture_probes((80, 23), 80, 21, &[("vm0", "(0 1)"), ("eovl", "(0 80)")]);
    fs::write(&before_gnu, &gnu).unwrap();
    fs::write(&after_gnu, &gnu).unwrap();
    // Before: `vm0' diverges and `eovl' agrees.  After: `vm0' is fixed and
    // `eovl' is broken.  The headline count is 1 in both, which is exactly the
    // case a headline cannot report.
    fs::write(
        &before_neo,
        motion_parity_fixture_probes((80, 23), 80, 21, &[("vm0", "(0 8)"), ("eovl", "(0 80)")]),
    )
    .unwrap();
    fs::write(
        &after_neo,
        motion_parity_fixture_probes((80, 23), 80, 21, &[("vm0", "(0 1)"), ("eovl", "(0 79)")]),
    )
    .unwrap();

    let output = run_motion_parity_delta(
        &motion_parity_repo_root(),
        &before_gnu,
        &before_neo,
        &after_gnu,
        &after_neo,
    );
    let combined = motion_parity_delta_output(&output);
    assert_eq!(
        output.status.code(),
        Some(4),
        "a probe that became divergent must fail the delta even though the \
         headline count did not move:\n{combined}"
    );
    assert!(
        combined.contains("NEWLY DIVERGENT  = 1") && combined.contains("full-wrap|1|eovl"),
        "the failure must count and NAME the newly divergent probe:\n{combined}"
    );
}

#[test]
#[cfg(unix)]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn motion_parity_delta_scores_a_fixed_probe_as_fixed() {
    let fixture = test_temp_dir();
    let before_gnu = fixture.join("before-gnu.txt");
    let before_neo = fixture.join("before-neo.txt");
    let after_gnu = fixture.join("after-gnu.txt");
    let after_neo = fixture.join("after-neo.txt");
    let gnu = motion_parity_fixture_probes((80, 23), 80, 21, &[("vm0", "(0 1)")]);
    fs::write(&before_gnu, &gnu).unwrap();
    fs::write(&after_gnu, &gnu).unwrap();
    fs::write(
        &before_neo,
        motion_parity_fixture_probes((80, 23), 80, 21, &[("vm0", "(0 8)")]),
    )
    .unwrap();
    fs::write(&after_neo, &gnu).unwrap();

    let output = run_motion_parity_delta(
        &motion_parity_repo_root(),
        &before_gnu,
        &before_neo,
        &after_gnu,
        &after_neo,
    );
    let combined = motion_parity_delta_output(&output);
    assert_eq!(
        output.status.code(),
        Some(0),
        "a delta that fixes a probe and breaks none must pass:\n{combined}"
    );
    assert!(
        combined.contains("fixed            = 1")
            && combined.contains("NEWLY DIVERGENT  = 0")
            && combined.contains("[frame 80x23]"),
        "the delta must report the fix, the zero, and the frame:\n{combined}"
    );
}

#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn write_matching_bootstrap_stamp(options: &FreshBuildOptions) {
    let paths = pipeline_paths(options);
    fs::create_dir_all(paths.final_bin.parent().unwrap()).unwrap();
    if !paths.final_bin.exists() {
        fs::write(&paths.final_bin, b"fake neomacs binary\n").unwrap();
    }
    let fingerprint = bootstrap_inputs::compute_fingerprint(options, &paths).unwrap();
    neomacs_test_env::fresh_build_stamp::write_stamp_with_bootstrap_inputs(
        &paths.final_bin,
        &paths.lisp_root,
        &fingerprint,
    )
    .unwrap();
}

/// Build a hermetic repo fixture with NO `.git` directory, fresh Lisp bytecode,
/// generated outputs, bootstrap-sensitive Rust/reference inputs, and a matching
/// `v2` fresh-build stamp.
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn bootstrap_escalation_fixture() -> (TestScratchDir, PathBuf, FreshBuildOptions, PipelinePaths) {
    let (root, lisp) = check_fixture("COMPILE_FIRST =\nMAIN_FIRST =\n");
    write_fresh_elc(&lisp.join("loadup.el"));
    fs::write(lisp.join("leaf.el"), "(provide 'leaf)\n").unwrap();
    write_fresh_elc(&lisp.join("leaf.el"));
    fs::write(
        lisp.join("cus-load.el"),
        ";; generated custom -*- no-byte-compile: t -*-\n",
    )
    .unwrap();
    fs::write(
        lisp.join("finder-inf.el"),
        ";; generated finder -*- no-byte-compile: t -*-\n",
    )
    .unwrap();
    fs::create_dir_all(lisp.join("leim/quail")).unwrap();
    fs::write(lisp.join("leim/quail/Punct.el"), ";; generated leim\n").unwrap();
    write_fresh_elc(&lisp.join("leim/quail/Punct.el"));
    fs::write(
        lisp.join("leim/leim-list.el"),
        ";; generated leim list -*- no-byte-compile: t -*-\n",
    )
    .unwrap();
    fs::create_dir_all(lisp.join("cedet/semantic/bovine")).unwrap();
    fs::write(
        lisp.join("cedet/semantic/bovine/c-by.el"),
        ";; generated semantic\n",
    )
    .unwrap();
    write_fresh_elc(&lisp.join("cedet/semantic/bovine/c-by.el"));

    // Bootstrap-sensitive Rust inputs across xtask, build.rs, pdump, and *generated*.rs.
    let xtask_src = root.join("crates/xtask/src/main.rs");
    fs::create_dir_all(xtask_src.parent().unwrap()).unwrap();
    fs::write(&xtask_src, "// xtask generator v1\n").unwrap();

    let core_build_rs = root.join("crates/neovm-core/build.rs");
    fs::create_dir_all(core_build_rs.parent().unwrap()).unwrap();
    fs::write(&core_build_rs, "// neovm-core build.rs v1\n").unwrap();

    let pdump_src = root.join("crates/neovm-eval/src/emacs_core/runtime/pdump/mod.rs");
    fs::create_dir_all(pdump_src.parent().unwrap()).unwrap();
    fs::write(&pdump_src, "// pdump v1\n").unwrap();

    let generated_rs = root.join("crates/neovm-eval/src/upper_subrs.generated.rs");
    fs::create_dir_all(generated_rs.parent().unwrap()).unwrap();
    fs::write(&generated_rs, "// upper subrs v1\n").unwrap();

    // Reference inputs read by the generators.
    let leim_ext = root.join("leim/leim-ext.el");
    fs::create_dir_all(leim_ext.parent().unwrap()).unwrap();
    fs::write(&leim_ext, ";; leim ext v1\n").unwrap();

    let grammar = root.join("admin/grammars/c.by");
    fs::create_dir_all(grammar.parent().unwrap()).unwrap();
    fs::write(&grammar, ";; c.by v1\n").unwrap();

    let cus_dep = lisp.join("cus-dep.el");
    fs::write(&cus_dep, ";; cus-dep v1\n").unwrap();
    write_fresh_elc(&cus_dep);

    let unidata_src = root.join("admin/unidata/UnicodeData.txt");
    fs::create_dir_all(unidata_src.parent().unwrap()).unwrap();
    fs::write(&unidata_src, "0041;LATIN CAPITAL LETTER A\n").unwrap();

    let options = FreshBuildOptions::parse_with_env(
        root.path().to_path_buf(),
        ["--release"].into_iter().map(OsString::from),
        ParseEnv::default(),
    )
    .unwrap();
    let paths = pipeline_paths(&options);
    assert!(
        !root.join(".git").exists(),
        "escalation must work without a .git directory"
    );
    write_matching_bootstrap_stamp(&options);
    (root, lisp, options, paths)
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
/// an incremental tree promotes default `fresh-build` to `Bootstrap`, performs
/// the full clean sweep, and updates the stamp so the next run settles back to
/// `Incremental`.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn default_fresh_build_auto_escalates_on_bootstrap_sensitive_input_drift_and_settles() {
    let (root, lisp, options, paths) = bootstrap_escalation_fixture();

    for (rel, updated) in [
        ("crates/xtask/src/main.rs", "// xtask generator v2\n"),
        ("crates/neovm-core/build.rs", "// neovm-core build.rs v2\n"),
        (
            "crates/neovm-eval/src/emacs_core/runtime/pdump/mod.rs",
            "// pdump v2\n",
        ),
        (
            "crates/neovm-eval/src/upper_subrs.generated.rs",
            "// upper subrs v2\n",
        ),
        ("leim/leim-ext.el", ";; leim ext v2\n"),
        ("admin/grammars/c.by", ";; c.by v2\n"),
        ("lisp/cus-dep.el", ";; cus-dep v2\n"),
    ] {
        // Restore generated artifacts before each sub-case so we prove the
        // clean sweep removes them again on each drift class.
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
        assert!(
            plan.is_bootstrap_clean(),
            "editing {rel} must auto-escalate default fresh-build to Bootstrap"
        );
        match &resolution.decision {
            BootstrapPlanDecision::AutoEscalatedBootstrapClean(drift) => {
                assert_eq!(drift.changed_paths(), &[rel.to_string()]);
                let reason = drift.escalation_reason(&root).unwrap();
                assert!(
                    reason.contains("auto-escalated to bootstrap-clean:")
                        && reason.contains(rel)
                        && reason.contains("changed since last stamp"),
                    "{reason}"
                );
            }
            other => panic!("expected AutoEscalatedBootstrapClean for {rel}, got {other:?}"),
        }

        // The bootstrap-clean sweep removes existing bytecode and generated
        // Lisp sources before regeneration.
        apply_bootstrap_clean_sweep(plan, &options, &paths).unwrap();
        assert!(
            !lisp.join("leaf.elc").exists(),
            "escalated bootstrap sweep must delete existing .elc ({rel})"
        );
        assert!(!lisp.join("cus-load.el").exists());
        assert!(!lisp.join("leim/quail/Punct.el").exists());
        assert!(!lisp.join("cedet/semantic/bovine/c-by.el").exists());

        // Writing the final stamp updates the recorded fingerprint so a
        // subsequent default run settles back to Incremental.
        finalize_fresh_build_stamp(&paths, &resolution).unwrap();
        let (next_plan, next_resolution) = resolve_bootstrap_plan(&options, &paths).unwrap();
        assert!(
            !next_plan.is_bootstrap_clean(),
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
        !plan.is_bootstrap_clean(),
        "a leaf lisp/*.el edit must stay Incremental"
    );
    assert_eq!(resolution.decision, BootstrapPlanDecision::IncrementalClean);

    // Incremental sweep leaves existing .elc and generated sources untouched.
    apply_bootstrap_clean_sweep(plan, &options, &paths).unwrap();
    assert!(lisp.join("loadup.elc").is_file());
    assert!(lisp.join("cus-load.el").is_file());
    assert!(lisp.join("leim/quail/Punct.el").is_file());

    // --check agrees: no bootstrap needed, only leaf.el needs byte-compilation.
    let report = crate::rebuild_check::check(&check_options(&root)).unwrap();
    assert!(!report.bootstrap_needed());
    assert_eq!(report.compile_main.files, vec![lisp.join("leaf.el")]);
}

/// TDD case (3): a missing stamp or an unreadable (legacy/unknown-header) stamp
/// escalates once and then settles back to Incremental once a valid stamp is
/// written.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn missing_or_legacy_stamp_escalates_once_then_settles() {
    let (_root, lisp, options, paths) = bootstrap_escalation_fixture();

    // Case 3a: stamp missing.
    fs::remove_file(neomacs_test_env::fresh_build_stamp::stamp_path(
        &paths.final_bin,
    ))
    .unwrap();
    let (plan, resolution) = resolve_bootstrap_plan(&options, &paths).unwrap();
    assert!(plan.is_bootstrap_clean());
    assert!(matches!(
        resolution.decision,
        BootstrapPlanDecision::AutoEscalatedBootstrapClean(
            bootstrap_inputs::BootstrapInputDrift::StampMissing { .. }
        )
    ));
    apply_bootstrap_clean_sweep(plan, &options, &paths).unwrap();
    assert!(!lisp.join("leaf.elc").exists());

    finalize_fresh_build_stamp(&paths, &resolution).unwrap();
    let (settled_plan, settled_res) = resolve_bootstrap_plan(&options, &paths).unwrap();
    assert!(!settled_plan.is_bootstrap_clean());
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
    assert!(v1_plan.is_bootstrap_clean());
    assert!(matches!(
        v1_res.decision,
        BootstrapPlanDecision::AutoEscalatedBootstrapClean(
            bootstrap_inputs::BootstrapInputDrift::StampUnreadable { .. }
        )
    ));
    finalize_fresh_build_stamp(&paths, &v1_res).unwrap();
    let (settled_plan, settled_res) = resolve_bootstrap_plan(&options, &paths).unwrap();
    assert!(!settled_plan.is_bootstrap_clean());
    assert_eq!(
        settled_res.decision,
        BootstrapPlanDecision::IncrementalClean
    );
}

/// Explicit `--incremental` opts out of auto-escalation when bootstrap inputs
/// drifted, keeps existing outputs, and preserves the prior stamp fingerprint
/// so the next default run still sees the un-bootstrapped drift.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
        !plan.is_bootstrap_clean(),
        "--incremental must honor explicit opt-out"
    );
    assert!(matches!(
        resolution.decision,
        BootstrapPlanDecision::ExplicitIncrementalOptOut(
            bootstrap_inputs::BootstrapInputDrift::InputsChanged { .. }
        )
    ));
    apply_bootstrap_clean_sweep(plan, &inc_options, &paths).unwrap();
    assert!(
        lisp.join("leaf.elc").is_file(),
        "--incremental opt-out must keep existing bytecode"
    );

    // Finalizing the stamp after an opt-out must preserve the old bootstrap
    // fingerprint so the next default run still escalates.
    finalize_fresh_build_stamp(&paths, &resolution).unwrap();
    let (next_auto_plan, next_auto_res) = resolve_bootstrap_plan(&auto_options, &paths).unwrap();
    assert!(
        next_auto_plan.is_bootstrap_clean(),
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
/// declared in lisp/Makefile.in must auto-escalate default fresh-build to
/// Bootstrap and report bootstrap needed in --check.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn compile_first_byte_compiler_edit_auto_escalates() {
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
    assert!(
        plan.is_bootstrap_clean(),
        "editing COMPILE_FIRST bytecomp.el must auto-escalate to Bootstrap"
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
/// crates/xtask/Cargo.toml must auto-escalate default fresh-build to Bootstrap.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
            plan.is_bootstrap_clean(),
            "editing {rel} must auto-escalate to Bootstrap"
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

/// r3 Findings #3, #5, and Item 8 (RED before fix): direct Lisp generator
/// modules, outer dump-path Rust sources, and non-generated preloaded core
/// Lisp files must auto-escalate, while generated preloaded outputs never
/// trigger self-drift.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn direct_lisp_generators_outer_dump_sources_and_preloaded_macros_auto_escalate() {
    let (root, lisp, options, paths) = bootstrap_escalation_fixture();
    fs::write(
        lisp.join("loadup.el"),
        "(load \"subr\")\n(load \"international/cp51932\")\n(load \"international/charprop\")\n",
    )
    .unwrap();
    write_fresh_elc(&lisp.join("loadup.el"));

    let watched = [
        ("lisp/cedet/semantic/grammar.el", ";; semantic grammar v1\n"),
        ("lisp/cedet/semantic/grm-wy-boot.el", ";; grm-wy-boot v1\n"),
        ("lisp/emacs-lisp/generate-lisp-file.el", ";; gen v1\n"),
        ("lisp/emacs-lisp/lisp-mnt.el", ";; lisp-mnt v1\n"),
        ("lisp/international/emoji.el", ";; emoji v1\n"),
        ("lisp/subr.el", ";; subr v1\n"),
        ("lisp/emacs-lisp/cl-macs.el", ";; cl-macs v1\n"),
        ("lisp/emacs-lisp/rx.el", ";; rx v1\n"),
        (
            "crates/neovm-core/src/emacs_core/commands/system_entries/mod.rs",
            "// dump-emacs-portable v1\n",
        ),
        (
            "crates/neovm-eval/src/emacs_core/runtime/jit/aot.rs",
            "// aot preload v1\n",
        ),
    ];
    for (rel, content) in watched {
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
        !plan.is_bootstrap_clean(),
        "generated preloaded outputs must not cause self-drift: {:?}",
        res.decision
    );

    for (rel, initial) in watched {
        fs::write(root.join(rel), format!("{initial};; edited\n")).unwrap();
        let (plan, resolution) = resolve_bootstrap_plan(&options, &paths).unwrap();
        assert!(
            plan.is_bootstrap_clean(),
            "editing {rel} must auto-escalate to Bootstrap"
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
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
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
    run_unidata_lisp_generation(&force_opts, &paths, &[], bootstrap_plan).unwrap();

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

    // Conversely, Incremental with newer outputs must NOT re-run unidata.
    fs::remove_file(&log_file).unwrap();
    let (inc_plan, _) =
        BytecodePlan::resolve(&options, bootstrap_inputs::BootstrapInputDrift::Clean);
    run_unidata_lisp_generation(&options, &paths, &[], inc_plan).unwrap();
    assert!(
        !log_file.exists(),
        "Incremental must skip up-to-date unidata outputs"
    );
}

/// Additional hardening: a corrupted/unreadable stamp auto-escalates and
/// `--no-byte-compile` never clears un-bootstrapped input drift.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn corrupted_stamp_auto_escalates_and_no_byte_compile_preserves_prior_fingerprint() {
    let (root, _lisp, options, paths) = bootstrap_escalation_fixture();

    // 1. Corrupt the stamp -> Auto must escalate with StampUnreadable.
    let stamp = neomacs_test_env::fresh_build_stamp::stamp_path(&paths.final_bin);
    fs::write(&stamp, "NEOMACS-FRESH-BUILD-STAMP v2\nbroken\n").unwrap();
    let (plan, resolution) = resolve_bootstrap_plan(&options, &paths).unwrap();
    assert!(plan.is_bootstrap_clean());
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
    assert!(!nbc_plan.is_bootstrap_clean());
    assert_eq!(nbc_res.decision, BootstrapPlanDecision::KeepExisting);
    finalize_fresh_build_stamp(&paths, &nbc_res).unwrap();

    let (after_plan, after_res) = resolve_bootstrap_plan(&options, &paths).unwrap();
    assert!(
        after_plan.is_bootstrap_clean(),
        "--no-byte-compile must not silently clear un-bootstrapped input drift"
    );
    assert!(matches!(
        after_res.decision,
        BootstrapPlanDecision::AutoEscalatedBootstrapClean(
            bootstrap_inputs::BootstrapInputDrift::InputsChanged { .. }
        )
    ));
}

/// r4 Item 8 (RED before fix): the entire `lisp/emacs-lisp/` compiler/macro
/// tree (including pcase, gv, subr-x, cl-lib, inline — closed as a class),
/// semantic grammar drivers (`bovine/grammar.el`, `wisent/grammar.el`), and
/// `crates/neovm-core/build_support/` must auto-escalate on edit, while
/// generated outputs inside `lisp/emacs-lisp/` (`cl-loaddefs.el`, `subdirs.el`,
/// `*.elc`) must never cause self-drift.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn emacs_lisp_macro_tree_semantic_drivers_and_build_support_auto_escalate() {
    let (root, lisp, options, paths) = bootstrap_escalation_fixture();

    let watched = [
        ("lisp/emacs-lisp/pcase.el", ";; pcase v1\n"),
        ("lisp/emacs-lisp/gv.el", ";; gv v1\n"),
        ("lisp/emacs-lisp/subr-x.el", ";; subr-x v1\n"),
        ("lisp/emacs-lisp/cl-lib.el", ";; cl-lib v1\n"),
        ("lisp/emacs-lisp/inline.el", ";; inline v1\n"),
        ("lisp/cedet/semantic/bovine/grammar.el", ";; bovine v1\n"),
        ("lisp/cedet/semantic/wisent/grammar.el", ";; wisent v1\n"),
        (
            "crates/neovm-core/build_support/generated_lisp.rs",
            "// generated_lisp v1\n",
        ),
    ];
    for (rel, content) in watched {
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
        !clean_plan.is_bootstrap_clean(),
        "generated files under lisp/emacs-lisp/ must not trigger self-drift: {:?}",
        clean_res.decision
    );

    for (rel, initial) in watched {
        fs::write(root.join(rel), format!("{initial};; edited\n")).unwrap();
        let (plan, resolution) = resolve_bootstrap_plan(&options, &paths).unwrap();
        assert!(
            plan.is_bootstrap_clean(),
            "editing {rel} must auto-escalate to Bootstrap"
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
