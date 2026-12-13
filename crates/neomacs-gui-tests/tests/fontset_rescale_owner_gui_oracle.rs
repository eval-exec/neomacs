#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
//! The opened size belongs to the font open, and the default face owns
//! FRAME_FONT (#966 review items R1-R6).
//!
//! GNU `font_open_for_lface` (`src/font.c:3384-3427`) multiplies a requested
//! size by `font_rescale_ratio` when the entity size is not a positive
//! pixel fixnum; `font_score` rescales the requested size for candidates.
//! `realize_default_face` (`src/xfaces.c:6025`) gives the default face
//! FRAME_FONT, and `realize_face` (`src/xfaces.c:6297-6302`) reuses
//! `default_face->font` when `lface_same_font_attributes_p`. Changing
//! `face-font-rescale-alist` invalidates nothing by itself: `clear-face-cache`
//! makes non-default faces realize again under the binding, while the default
//! face keeps FRAME_FONT. The binding is dynamically scoped, so a `let`
//! around one open is invisible to a later one.
//!
//! The fixture measures `font-at` and `frame-char-height` in seven rows and
//! compares the whole JSON against the attested oracle.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    GuiArtifactSet, GuiBackend, GuiCommandRunner, GuiRunOptions, GuiRunStatus, GuiScenario,
    GuiTestPlan, ProcessGuiCommandRunner,
};
use serde_json::Value;
use std::{fs, path::PathBuf, time::Duration};

#[derive(Clone, Copy)]
enum Engine {
    Neomacs,
    Gnu,
}

const SCENARIO: &str = "fontset-rescale-owner";
const FIXTURE: &str = "fontset-rescale-owner.el";

#[test]
fn fontset_rescale_owner_matches_gnu() {
    let mut run_scratch = Vec::new();
    let native = run(Engine::Neomacs, &mut run_scratch);
    let gnu = run(Engine::Gnu, &mut run_scratch);
    eprintln!("FONTSET_RESCALE native={native} gnu={gnu}");
    assert_eq!(gnu["passed"], true, "GNU contract failed: {gnu}");
    assert_eq!(native["passed"], true, "Neomacs contract failed: {native}");

    // Row i: a frame font opened under a rule keeps its opened size; a later
    // fontset change must not scale it again.
    assert_eq!(gnu["i-deffont"], 19, "GNU: 10 pt * 1.5 = 19 px: {gnu}");
    assert_eq!(
        gnu["i-at"], gnu["i-deffont"],
        "GNU font-at is FRAME_FONT: {gnu}"
    );
    assert_eq!(gnu["i-charh"], 23, "{gnu}");
    for key in [
        "i-deffont",
        "i-at",
        "i-charh",
        "i2-deffont",
        "i2-at",
        "i2-charh",
    ] {
        assert_eq!(native[key], gnu[key], "{key}: {native} vs {gnu}");
    }

    // Row e: set-fontset-font and set-face-attribute on the default face must
    // not rescale it, before or after clear-face-cache.
    for key in [
        "e0-at", "e0-charh", "e1-at", "e1-charh", "e1-alpha", "e2-at", "e2-charh", "e3-at",
        "e3-charh",
    ] {
        assert_eq!(native[key], gnu[key], "{key}: {native} vs {gnu}");
    }

    // Rows a/a2: realization under the binding, clear-face-cache, then removal.
    for key in ["a0", "a1", "a2a", "a2b", "a3a", "a3b", "a2r0", "a2r1"] {
        assert_eq!(native[key], gnu[key], "{key}: {native} vs {gnu}");
    }

    // Row b: the let binding is not retained by an open without a redisplay.
    for key in [
        "b0",
        "b1",
        "b3-deffont",
        "b3-charh",
        "b4-deffont",
        "b4-charh",
    ] {
        assert_eq!(native[key], gnu[key], "{key}: {native} vs {gnu}");
    }

    // Row c: spec keys keep every slot font_match_p reads.
    for key in ["c0", "c1", "c2"] {
        assert_eq!(native[key], gnu[key], "{key}: {native} vs {gnu}");
    }

    // Row j: an integer size multiplies by a Lisp double and truncates.
    assert_eq!(gnu["j-alpha"], 13, "GNU 10 * 1.3 truncates to 13: {gnu}");
    assert_eq!(gnu["j-zhe"], 26, "GNU 20 * 1.3 truncates to 26: {gnu}");
    for key in ["j-alpha", "j-zhe"] {
        assert_eq!(native[key], gnu[key], "{key}: {native} vs {gnu}");
    }

    // Row d: a fontset name as the frame font opens its ASCII font through
    // `set-face-attribute :font`; the frame fontset and the frame's `font`
    // parameter do not move.
    for key in [
        "d-fontset",
        "d-fontparam",
        "d-deffont",
        "d-zhe",
        "d-alpha",
        "d-fontset2",
    ] {
        assert_eq!(native[key], gnu[key], "{key}: {native} vs {gnu}");
    }
    assert_eq!(
        gnu["d-fontset"], gnu["d-fontset2"],
        "GNU: setting a fontset's rules does not move FRAME_FONTSET: {gnu}"
    );

    // Row g (review item M2): `set-fontset-font nil 'latin` is ascii_changed.
    // GNU opens the spec on the default face, keeps FRAME_FONTSET, and saves
    // the opened XLFD in the `font` parameter. Exact match — no normalizers.
    for key in [
        "g0-fontset",
        "g-at",
        "g-deffont",
        "g-fontset",
        "g-fontparam",
    ] {
        assert_eq!(native[key], gnu[key], "{key}: {native} vs {gnu}");
    }
    assert_eq!(
        gnu["g-fontset"], gnu["g0-fontset"],
        "GNU keeps the frame fontset: {gnu}"
    );

    // Row h (review item M1): `check_fontset_name` signals through `error`,
    // whose message carries the effective text-quoting-style.
    assert_eq!(gnu["h-car"], "error", "GNU signals error: {gnu}");
    assert_eq!(native["h-car"], gnu["h-car"], "{native} vs {gnu}");
    assert_eq!(
        native["h-msg"], gnu["h-msg"],
        "the signal data must match GNU's quoting: {native} vs {gnu}"
    );

    // Row k (B4): default-face fontset fallback without `:size' gets rescaled.
    assert_eq!(
        gnu["k-alpha"], 24,
        "GNU rescales default-face fallback: {gnu}"
    );
    for key in ["k-at", "k-alpha", "k-beta", "k-charh"] {
        assert_eq!(native[key], gnu[key], "{key}: {native} vs {gnu}");
    }

    // Row l & l2 (B2 + G3): `:height 200' keeps `:font' as an opened object,
    // and `:font' without size inherits the face's `:height'.
    for key in [
        "l2b-objp",
        "l2b-size",
        "l2c-objp",
        "l2c-size",
        "l2c-at",
        "l2d-param",
        "l1-deffont",
        "l1-height",
        "l1-at",
        "l1-charh",
        "l2-rvl-font",
        "l2-rvl-height",
        "l3-rvl",
    ] {
        assert_eq!(native[key], gnu[key], "{key}: {native} vs {gnu}");
    }

    // Row n (G2): FreeSerif foundry `"GNU "` is preserved verbatim.
    assert_eq!(gnu["n-foundry"], "GNU ", "GNU keeps trailing space: {gnu}");
    for key in ["n-foundry", "n-face-foundry", "n-param", "n-fontset"] {
        assert_eq!(native[key], gnu[key], "{key}: {native} vs {gnu}");
    }

    // Row o (G1): auto_fontset_alist keyed by copy_font_spec (:user-spec).
    assert_ne!(
        gnu["o2-fs"], gnu["o0-fs"],
        "GNU allocates a new auto fontset for a different :user-spec: {gnu}"
    );
    assert_eq!(
        gnu["o3-fs"], gnu["o2-fs"],
        "GNU keeps the current fontset when its ASCII font matches: {gnu}"
    );
    for key in [
        "o0-fs",
        "o0-uspec",
        "o0-alpha-fam",
        "o2-fs",
        "o2-uspec",
        "o2-alpha-fam",
        "o3-fs",
        "o3-uspec",
        "o3-alpha-fam",
    ] {
        assert_eq!(native[key], gnu[key], "{key}: {native} vs {gnu}");
    }
}

/// The pinned faces the fixture names: DejaVu Sans Mono for the frame font,
/// DejaVu Sans for the script row, and FreeSerif for every realized face.
fn copy_rescale_fonts(fonts: &std::path::Path) {
    let desktop = neomacs_test_fonts::desktop_fonts().directory();
    for name in [
        "DejaVuSansMono.ttf",
        "DejaVuSansMono-Bold.ttf",
        "DejaVuSans.ttf",
    ] {
        copy_fixture(&desktop.join(name), &fonts.join(name));
    }
    copy_fixture(
        neomacs_test_fonts::free_serif(),
        &fonts.join("FreeSerif.ttf"),
    );
}

fn copy_fixture(source: &std::path::Path, destination: &std::path::Path) {
    let _ = fs::remove_file(destination);
    fs::copy(source, destination)
        .unwrap_or_else(|error| panic!("copy {}: {error}", source.display()));
}

fn run(engine: Engine, run_scratch: &mut Vec<neomacs_test_env::TestScratchDir>) -> Value {
    let root = neomacs_infra::workspace_root();
    let binary = match engine {
        Engine::Neomacs => {
            let binary = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
                .map(PathBuf::from)
                .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
            let stamp = neomacs_test_env::fresh_build_stamp::verify(&binary, &root.join("lisp"))
                .expect("native GUI binary requires its matching fresh-build stamp");
            assert!(matches!(
                stamp,
                neomacs_test_env::fresh_build_stamp::StampVerdict::Verified { .. }
            ));
            binary
        }
        Engine::Gnu => {
            let oracle = neomacs_test_oracle::gnu::gnu_oracle();
            assert!(
                oracle.is_attested(),
                "GNU control requires the pinned reference"
            );
            let binary = oracle.executable_path();
            let prefix = binary.parent().unwrap().parent().unwrap();
            let check = std::process::Command::new("bash")
                .arg(root.join("scripts/ci/check-gnu-oracle.sh"))
                .arg(&binary)
                .arg("31.1")
                .arg(prefix.join("share/gnu-emacs-oracle/build-manifest"))
                .arg("a360712c9d272d950d8d8255ef74570f7e90b7d9")
                .output()
                .expect("run prescribed GNU oracle check");
            assert!(
                check.status.success(),
                "GNU oracle check failed:\n{}\n{}",
                String::from_utf8_lossy(&check.stdout),
                String::from_utf8_lossy(&check.stderr)
            );
            binary
        }
    };
    let artifacts = neomacs_test_env::TestScratchDir::new(&format!("gui-{SCENARIO}"))
        .expect("create owned GUI scratch");
    run_scratch.push(artifacts.clone());
    let fonts = artifacts.join("fonts");
    fs::create_dir_all(&fonts).unwrap();
    copy_rescale_fonts(&fonts);
    let cache = artifacts.join("fontconfig-cache");
    fs::create_dir_all(&cache).unwrap();
    let config = artifacts.join("fonts.conf");
    fs::write(
        &config,
        format!(
            "<fontconfig><dir>{}</dir><cachedir>{}</cachedir></fontconfig>",
            fonts.display(),
            cache.display()
        ),
    )
    .unwrap();
    let session = neomacs_infra::display::start_xvfb_with_dpi(&artifacts, 1280, 960, 96).unwrap();
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        &root,
        &artifacts,
        GuiScenario::new(
            SCENARIO,
            root.join("crates/neomacs-gui-tests/fixtures").join(FIXTURE),
        ),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_env("FONTCONFIG_FILE", config.display().to_string())
    .with_env("GDK_BACKEND", "x11")
    .with_env("WINIT_UNIX_BACKEND", "x11");
    for (key, value) in session.env() {
        plan = plan.with_env(key, value);
    }
    let options = GuiRunOptions::with_timeout(Duration::from_secs(90));
    match engine {
        Engine::Neomacs => {
            let result = plan
                .run_with(&mut ProcessGuiCommandRunner, options)
                .unwrap();
            assert_eq!(result.status, GuiRunStatus::Passed, "{result:#?}");
            assert_eq!(result.exit_code, Some(0), "{result:#?}");
            assert!(!result.timed_out, "{result:#?}");
            read_state(&result.artifacts.gui_state)
        }
        Engine::Gnu => {
            let artifacts = GuiArtifactSet::new(&artifacts, GuiBackend::LinuxX11, SCENARIO);
            fs::create_dir_all(artifacts.json.parent().unwrap()).unwrap();
            let mut command = plan.command_spec();
            command
                .env
                .retain(|(key, _)| !key.starts_with("NEOMACS_") || key == "NEOMACS_GUI_STATE_JSON");
            let output = ProcessGuiCommandRunner
                .run(&command, &artifacts, &options)
                .unwrap();
            fs::write(&artifacts.stdout, &output.stdout).unwrap();
            fs::write(&artifacts.stderr, &output.stderr).unwrap();
            assert!(!output.timed_out, "GNU rescale-owner probe timed out");
            assert_eq!(
                output.exit_code,
                Some(0),
                "GNU rescale-owner probe failed:\n{}\n{}",
                output.stdout,
                output.stderr
            );
            read_state(&artifacts.gui_state)
        }
    }
}

fn read_state(path: &std::path::Path) -> Value {
    serde_json::from_slice(
        &fs::read(path).unwrap_or_else(|error| panic!("missing {}: {error}", path.display())),
    )
    .unwrap()
}
