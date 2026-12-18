//! GH #981: native font listing parity with the attested `macos-ns` GNU 31.1.
//!
//! `x-list-fonts` and `list-fonts` must enumerate the CoreText catalog that
//! `find-font` and `font-info` already use (GNU `Fx_list_fonts` ->
//! `Flist_fonts` -> `macfont_list`, `src/xfaces.c:1677`, `src/macfont.m:2275`),
//! and the name `font-info` returns must resolve back through
//! `x-resolve-font-name`, as Doom's `doom-font-exists-p` requires. Linux
//! Fontconfig listing is covered by `font_name_pattern_resize.rs`.
#![cfg(target_os = "macos")]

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

#[test]
fn native_font_listing_matches_gnu_on_macos() {
    let mut run_scratch = Vec::new();
    let gnu = run(Engine::Gnu, &mut run_scratch);
    let native = run(Engine::Neomacs, &mut run_scratch);

    assert_eq!(gnu["passed"], true, "GNU contract failed: {gnu}");
    assert_eq!(native["passed"], true, "Neomacs contract failed: {native}");
    assert_eq!(gnu["graphic"], true, "GNU must run on a graphic frame");
    assert_eq!(
        native["graphic"], true,
        "Neomacs must run on a graphic frame"
    );

    assert_eq!(
        native["listing-rules"], gnu["listing-rules"],
        "x-list-fonts/list-fonts rules diverged from GNU"
    );

    // Every key matches GNU for both families, except the full listings of a
    // family without real italic or bold faces (see `SyntheticStyles`).
    for (family, styles) in [
        ("Menlo", SyntheticStyles::NotNeeded),
        ("Monaco", SyntheticStyles::NotYetListed),
    ] {
        let listed = gnu[family]["x-list-fonts-family"]
            .as_array()
            .expect("GNU listing is an array");
        assert!(
            !listed.is_empty(),
            "the GNU control must list {family}: {gnu:#}"
        );
        for key in [
            "find-font",
            "font-info-name",
            "font-info-pixel-size",
            "x-list-fonts-maximum",
            "resolve-font-info-name",
            "resolve-sized-name",
            "doom-normalized",
            "find-font-size",
            "driver-chosen",
            "open-font",
        ] {
            assert_eq!(
                native[family][key], gnu[family][key],
                "{family} {key} diverged from GNU: native={:#} gnu={:#}",
                native[family], gnu[family]
            );
        }
        for key in [
            "x-list-fonts-family",
            "x-list-fonts-xlfd",
            "list-fonts-families",
        ] {
            match styles {
                SyntheticStyles::NotNeeded => assert_eq!(
                    native[family][key], gnu[family][key],
                    "{family} {key} diverged from GNU: native={:#} gnu={:#}",
                    native[family], gnu[family]
                ),
                SyntheticStyles::NotYetListed => assert_real_faces_listed_in_gnu_order(
                    family,
                    key,
                    &native[family][key],
                    &gnu[family][key],
                ),
            }
        }
    }
}

/// GNU `macfont_list` also lists synthesized italic, bold, and bold-italic
/// entities for a family that lacks those faces (`src/macfont.m:2510-2568`,
/// `macfont_descriptor_entity` at :974-982). Neomacs does not synthesize
/// styles yet, so for such a family it lists only the real faces.
#[derive(Clone, Copy)]
enum SyntheticStyles {
    /// The family ships every style GNU would list.
    NotNeeded,
    /// Known divergence: Neomacs lists the real faces, without the
    /// synthesized entities GNU adds.
    NotYetListed,
}

/// The native listing is non-empty and a subsequence of GNU's, in GNU order.
fn assert_real_faces_listed_in_gnu_order(family: &str, key: &str, native: &Value, gnu: &Value) {
    let native = native.as_array().expect("native listing is an array");
    let gnu = gnu.as_array().expect("GNU listing is an array");
    assert!(
        !native.is_empty(),
        "{family} {key}: Neomacs must list the real face GNU lists: gnu={gnu:?}"
    );
    let mut remaining = gnu.iter();
    for entry in native {
        assert!(
            remaining.any(|candidate| candidate == entry),
            "{family} {key}: {entry} is not in GNU's listing in GNU order: native={native:?} gnu={gnu:?}"
        );
    }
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
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-font-listing-oracle")
        .expect("create owned GUI scratch");
    run_scratch.push(artifacts.clone());
    let backend = GuiBackend::Macos;
    let plan = GuiTestPlan::new(
        backend,
        &root,
        &artifacts,
        GuiScenario::new(
            "font-listing",
            root.join("crates/neomacs-gui-tests/fixtures/font-listing-gui-oracle.el"),
        ),
    )
    .with_program(binary)
    .without_paint_proof();
    let options = GuiRunOptions::with_timeout(Duration::from_secs(60));
    match engine {
        Engine::Neomacs => {
            let result = plan
                .run_with(&mut ProcessGuiCommandRunner, options)
                .unwrap();
            assert_eq!(result.status, GuiRunStatus::Passed, "{result:#?}");
            assert_eq!(result.exit_code, Some(0), "{result:#?}");
            assert!(!result.timed_out, "{result:#?}");
            serde_json::from_slice(&fs::read(&result.artifacts.gui_state).unwrap()).unwrap()
        }
        Engine::Gnu => {
            let artifacts = GuiArtifactSet::new(&artifacts, backend, "font-listing");
            fs::create_dir_all(artifacts.json.parent().unwrap()).unwrap();
            let mut command = plan.command_spec();
            command
                .env
                .retain(|(key, _)| !key.starts_with("NEOMACS_") || key == "NEOMACS_GUI_STATE_JSON");
            let output = ProcessGuiCommandRunner
                .run(&command, &artifacts, &options)
                .unwrap();
            assert!(!output.timed_out, "GNU timed out: {output:#?}");
            assert_eq!(output.exit_code, Some(0), "GNU failed: {output:#?}");
            serde_json::from_slice(&fs::read(&artifacts.gui_state).unwrap()).unwrap()
        }
    }
}
