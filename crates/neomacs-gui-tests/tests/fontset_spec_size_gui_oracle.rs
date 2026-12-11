//! `set-fontset-font` must open a font-spec `:size`, not the face size.
//!
//! GNU `font_pixel_size` (`src/font.c`) keeps a fixnum as pixels and converts
//! a float with `POINT_TO_PIXEL` (`src/font.h`, `PT_PER_INCH` 72.27). The
//! frame face here is DejaVu Sans Mono-14, so an entry at `:size 9` is a
//! different opened font from the face. When Sarasa Mono SC is installed,
//! the same rule is checked on the CJK range from GitHub #966.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    GuiArtifactSet, GuiBackend, GuiCommandRunner, GuiRunOptions, GuiRunStatus, GuiScenario,
    GuiTestPlan, ProcessGuiCommandRunner,
};
use serde_json::Value;
use std::{fs, path::PathBuf, process::Command, time::Duration};

#[derive(Clone, Copy)]
enum Engine {
    Neomacs,
    Gnu,
}

#[test]
fn fontset_spec_size_matches_gnu() {
    let mut run_scratch = Vec::new();
    let sarasa = sarasa_mono_sc_file();
    let native = run(Engine::Neomacs, sarasa.as_ref(), &mut run_scratch);
    let gnu = run(Engine::Gnu, sarasa.as_ref(), &mut run_scratch);
    eprintln!("FONTSET_SIZE native={native} gnu={gnu}");
    assert_eq!(gnu["passed"], true, "GNU contract failed: {gnu}");
    assert_eq!(native["passed"], true, "Neomacs contract failed: {native}");
    assert_eq!(
        gnu["greek-px"], 9,
        "GNU integer :size 9 must open at 9 px: {gnu}"
    );
    assert_eq!(native["greek-px"], gnu["greek-px"], "{native} vs {gnu}");
    assert_eq!(
        native["greek-family"], gnu["greek-family"],
        "{native} vs {gnu}"
    );
    assert_ne!(
        native["ascii-px"], native["greek-px"],
        "the face size must stay distinct from the fontset :size: {native}"
    );
    assert_eq!(
        native["delta-px"], gnu["delta-px"],
        "float :size 9.0 must follow font_pixel_size: {native} vs {gnu}"
    );
    assert_eq!(
        native["delta-family"], gnu["delta-family"],
        "{native} vs {gnu}"
    );
    if sarasa.is_some() {
        assert_eq!(
            gnu["han-px"], 9,
            "GNU Sarasa :size 9 must open at 9 px: {gnu}"
        );
        assert_eq!(native["han-px"], gnu["han-px"], "{native} vs {gnu}");
        assert_eq!(native["han-family"], gnu["han-family"], "{native} vs {gnu}");
        assert_eq!(
            native["kana-px"], gnu["kana-px"],
            "float Sarasa :size 9.0: {native} vs {gnu}"
        );
        assert_eq!(
            native["kana-family"], gnu["kana-family"],
            "{native} vs {gnu}"
        );
    }
}

fn sarasa_mono_sc_file() -> Option<PathBuf> {
    let output = Command::new("fc-list")
        .args(["Sarasa Mono SC", "file"])
        .env_remove("FONTCONFIG_FILE")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()?
        .lines()
        .find_map(|line| {
            let path = line.split(':').next()?.trim();
            let path = PathBuf::from(path);
            path.is_file().then_some(path)
        })
}

fn run(
    engine: Engine,
    sarasa: Option<&PathBuf>,
    run_scratch: &mut Vec<neomacs_test_env::TestScratchDir>,
) -> Value {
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
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-fontset-spec-size")
        .expect("create owned GUI scratch");
    run_scratch.push(artifacts.clone());
    let fonts = artifacts.join("fonts");
    fs::create_dir_all(&fonts).unwrap();
    let desktop = neomacs_test_fonts::desktop_fonts_cached().directory();
    fs::copy(
        desktop.join("DejaVuSansMono.ttf"),
        fonts.join("DejaVuSansMono.ttf"),
    )
    .unwrap();
    if let Some(sarasa) = sarasa {
        let file_name = sarasa
            .file_name()
            .expect("Sarasa path has a file name")
            .to_os_string();
        fs::copy(sarasa, fonts.join(file_name)).unwrap();
    }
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
            "fontset-spec-size",
            root.join("crates/neomacs-gui-tests/fixtures/fontset-spec-size.el"),
        ),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_env("FONTCONFIG_FILE", config.display().to_string())
    .with_env("GDK_BACKEND", "x11")
    .with_env("WINIT_UNIX_BACKEND", "x11");
    if sarasa.is_some() {
        plan = plan.with_env("FONTSET_SIZE_SARASA", "1");
    }
    for (key, value) in session.env() {
        plan = plan.with_env(key, value);
    }
    let options = GuiRunOptions::with_timeout(Duration::from_secs(90));
    let state = match engine {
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
            let artifacts =
                GuiArtifactSet::new(&artifacts, GuiBackend::LinuxX11, "fontset-spec-size");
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
            assert!(!output.timed_out, "GNU fontset-size probe timed out");
            assert_eq!(
                output.exit_code,
                Some(0),
                "GNU fontset-size probe failed:\n{}\n{}",
                output.stdout,
                output.stderr
            );
            read_state(&artifacts.gui_state)
        }
    };
    state
}

fn read_state(path: &std::path::Path) -> Value {
    serde_json::from_slice(
        &fs::read(path).unwrap_or_else(|error| panic!("missing {}: {error}", path.display())),
    )
    .unwrap()
}
