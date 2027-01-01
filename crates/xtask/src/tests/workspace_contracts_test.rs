#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use super::support::*;
use crate::*;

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
    assert!(installed_desktop.contains("\nGenericName=Text Editor\n"));
    assert!(installed_desktop.contains("\nExec=neomacs %F\n"));
    assert!(installed_desktop.contains("\nIcon=neomacs\n"));

    let parse_mime_types = |contents: &str, label: &str| -> Vec<String> {
        let line = contents
            .lines()
            .find_map(|line| line.strip_prefix("MimeType="))
            .unwrap_or_else(|| panic!("{label} must define MimeType="));
        assert!(
            line.ends_with(';'),
            "{label} MimeType= must terminate with ';': {line:?}"
        );
        let items: Vec<String> = line
            .strip_suffix(';')
            .unwrap()
            .split(';')
            .map(str::to_owned)
            .collect();
        let unique: std::collections::BTreeSet<&str> = items.iter().map(String::as_str).collect();
        assert_eq!(
            unique.len(),
            items.len(),
            "{label} MimeType= must not contain duplicates: {items:?}"
        );
        assert!(
            items.iter().all(|item| {
                item.split_once('/')
                    .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty())
                    && !item.chars().any(char::is_whitespace)
            }),
            "{label} MimeType= contains malformed entry: {items:?}"
        );
        items
    };

    let gnu_desktop = fs::read_to_string(repo_root.join("etc/emacs.desktop")).unwrap();
    let gnu_mimes = parse_mime_types(&gnu_desktop, "etc/emacs.desktop");
    let neomacs_mimes = parse_mime_types(&installed_desktop, "neomacs.desktop");
    for mime in &gnu_mimes {
        assert!(
            neomacs_mimes.contains(mime),
            "neomacs.desktop must register GNU Emacs MIME type {mime:?} (found {neomacs_mimes:?})"
        );
    }

    let installed_client_desktop =
        fs::read_to_string(fixture.join("share/applications/neomacsclient.desktop")).unwrap();
    let canonical_client_desktop = fs::read_to_string(
        repo_root.join("crates/neomacs-display-runtime/assets/neomacsclient.desktop"),
    )
    .unwrap();
    assert_eq!(installed_client_desktop, canonical_client_desktop);
    assert!(installed_client_desktop.contains("\nGenericName=Text Editor\n"));
    assert!(installed_client_desktop.contains("\nIcon=neomacs\n"));
    assert!(installed_client_desktop.contains("\nStartupWMClass=neomacs\n"));
    assert!(installed_client_desktop.contains("\nActions=new-window;new-instance;\n"));
    assert!(
        installed_client_desktop
            .contains("Exec=neomacsclient --alternate-editor= --create-frame %F")
    );
    assert!(installed_client_desktop.contains("Exec=neomacs %F"));

    let gnu_client_desktop = fs::read_to_string(repo_root.join("etc/emacsclient.desktop")).unwrap();
    let gnu_client_mimes = parse_mime_types(&gnu_client_desktop, "etc/emacsclient.desktop");
    let neomacs_client_mimes = parse_mime_types(&installed_client_desktop, "neomacsclient.desktop");
    for mime in &gnu_client_mimes {
        assert!(
            neomacs_client_mimes.contains(mime),
            "neomacsclient.desktop must register GNU emacsclient MIME type {mime:?} (found {neomacs_client_mimes:?})"
        );
    }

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
        if name == "RPM" {
            assert!(
                script.contains("/usr/share/applications/neomacsclient.desktop"),
                "RPM packaging must list /usr/share/applications/neomacsclient.desktop in %files"
            );
        }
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

    let canonical = repository_root().join(crate::commands::window_icon::CANONICAL_ICON);
    assert!(
        canonical.is_file(),
        "{} must exist: the runtime embeds it with include_bytes!",
        canonical.display()
    );
}

#[test]
#[cfg(unix)]
fn macos_packaging_script_validates_custom_icon_override() {
    let script = repository_root().join("scripts/package-macos-app.sh");
    let dir = tempfile::tempdir().expect("tempdir for bogus icon");

    // Non-.icns file is rejected cleanly (including leading-dash filenames,
    // which must not be misinterpreted as flags by dirname/basename).
    for filename in ["not-an-icon.icns", "-leading-dash.icns"] {
        let bogus = dir.path().join(
            ::neomacs_test_env::RelativeTestPath::new(filename).expect("relative bogus icon name"),
        );
        fs::write(&bogus, b"\x00\x01\x02\x03not icns").expect("write bogus icon");

        let output = std::process::Command::new("bash")
            .current_dir(dir.path())
            .arg(&script)
            .arg("--icon")
            .arg(filename)
            .output()
            .expect("run package-macos-app.sh --icon");
        assert!(
            !output.status.success(),
            "package-macos-app.sh must reject non-icns --icon input `{filename}`"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("not a valid .icns"),
            "expected invalid .icns diagnostic for `{filename}`, got: {stderr}"
        );
    }

    // Verify the script stages the custom icon into temporary storage before
    // wiping the old .app bundle so reusing the bundle's own icon works.
    let contents = fs::read_to_string(&script).expect("read package-macos-app.sh");
    let stage_pos = contents
        .find("custom_icon_stage=")
        .expect("custom_icon_stage declaration");
    let mktemp_pos = contents
        .find("custom_icon_stage=\"$(mktemp")
        .expect("custom_icon_stage mktemp");
    let copy_pos = contents
        .find("cp \"$custom_icon\" \"$custom_icon_stage\"")
        .expect("custom_icon_stage copy");
    let wipe_pos = contents
        .find("rm -rf \"$app_bundle\"")
        .expect("app bundle wipe");
    assert!(
        stage_pos < mktemp_pos && mktemp_pos < copy_pos && copy_pos < wipe_pos,
        "custom icon must be staged and copied into temp storage before deleting $app_bundle"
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
    for package in ["liblcms2-dev", "libfaketime", "xvfb", "xauth", "x11-utils"] {
        assert!(oracle.lines().any(|candidate| candidate == package));
    }

    let fonts = packages("fonts");
    for package in ["fonts-noto-cjk", "xfonts-base"] {
        assert!(fonts.lines().any(|candidate| candidate == package));
    }

    // GNU Emacs is never an apt package: the apt emacs-nox (29.3 on
    // ubuntu-24.04) version-skews against the Emacs 31 reference the lisp
    // tree and parity-reference.toml track.  Every GNU-vs-Neomacs comparison
    // runs the build that .github/actions/setup-gnu-emacs installs.
    // Every profile setup-linux.sh defines. `--list` exits non-zero on an
    // unknown profile, so this list and the script's case arms must agree.
    for profile in ["build", "oracle", "ecosystem", "fonts", "release"] {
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
fn gnu_oracle_enables_xwidgets_on_linux_and_macos_only() {
    let build = gnu_oracle_build_recipe();
    let check = gnu_oracle_check_recipe();
    let action = gnu_oracle_ci_action();

    let linux_build = build
        .split("profile=linux-gtk3")
        .nth(1)
        .and_then(|tail| tail.split("esac").next())
        .expect("linux-gtk3 configure branch");
    assert!(
        linux_build
            .split_whitespace()
            .any(|w| w == "--with-xwidgets"),
        "linux-gtk3 oracle must configure --with-xwidgets"
    );

    let macos_ns_build = build
        .split("profile=macos-ns")
        .nth(1)
        .and_then(|tail| tail.split("elif ").next())
        .expect("macos-ns configure branch");
    assert!(
        macos_ns_build
            .split_whitespace()
            .any(|w| w == "--with-xwidgets"),
        "macos-ns oracle must configure --with-xwidgets"
    );

    let windows_build = build
        .split("profile=windows-w32")
        .nth(1)
        .and_then(|tail| tail.split(";;").next())
        .expect("windows-w32 configure branch");
    assert!(
        !windows_build
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .any(|line| line.split_whitespace().any(|w| w == "--with-xwidgets")),
        "windows-w32 oracle must not pass --with-xwidgets (unsupported by GNU Emacs 31.1 configure.ac)"
    );

    for profile_arm in ["linux-gtk3)", "macos-ns)"] {
        let block = check
            .split(profile_arm)
            .nth(1)
            .and_then(|tail| tail.split(";;").next())
            .expect("oracle check profile block");
        let want_section = block.split("for forbidden").next().expect("want loop");
        assert!(
            want_section.split_whitespace().any(|w| w == "XWIDGETS"),
            "{profile_arm} must require XWIDGETS in check-gnu-oracle.sh"
        );
    }

    let windows_check = check
        .split("\n    windows-w32)\n")
        .nth(1)
        .and_then(|tail| tail.split("\n        ;;\n").next())
        .expect("windows-w32 check block");
    let windows_forbidden = windows_check
        .split("for forbidden")
        .nth(1)
        .expect("windows-w32 forbidden loop");
    assert!(
        windows_forbidden
            .split_whitespace()
            .any(|w| w.trim_end_matches(';') == "XWIDGETS"),
        "windows-w32 must forbid XWIDGETS in check-gnu-oracle.sh"
    );

    let dependency_step = action
        .split("- name: Install the oracle's runtime dependencies")
        .nth(1)
        .and_then(|tail| tail.split("\n    - name:").next())
        .expect("unconditional runtime dependency step");
    for package in ["libwebkit2gtk-4.1-dev", "libxcomposite-dev"] {
        assert!(
            dependency_step
                .split_whitespace()
                .any(|word| word == package),
            "Linux oracle runtime deps must install {package} for --with-xwidgets"
        );
    }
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
    assert!(installer.contains(r#"!define PRODUCT_APP_USER_MODEL_ID "com.neomacs.Neomacs""#));
    assert!(installer.contains(
        r#"!insertmacro SetShortcutAppUserModelId "$SMPROGRAMS\${PRODUCT_NAME}\${PRODUCT_NAME}.lnk" "${PRODUCT_APP_USER_MODEL_ID}""#
    ));
    let windows_app_identity = include_str!(concat!(
        env!("CARGO_WORKSPACE_DIR"),
        "/crates/neomacs-display-protocol/src/windows_app_identity.rs"
    ));
    assert!(
        windows_app_identity.contains(r#"pub const NEOMACS: Self = Self("com.neomacs.Neomacs");"#),
        "Windows installer AppUserModelID must match WindowsAppUserModelId::NEOMACS"
    );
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
