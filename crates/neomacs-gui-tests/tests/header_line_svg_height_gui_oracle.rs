//! #982: a header line whose SVG is regenerated every 50 ms keeps one height.
//!
//! GNU `lookup_image` (`src/image.c`, pinned commit a360712c9d) loads and
//! sizes a cache miss before `display_line` keeps the glyph. Sampling
//! `window-header-line-height` every 30 ms on that build stays on the SVG
//! height. A pending 1 px extent published for one redisplay moves the body
//! by the difference.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Debug)]
struct SvgHeaderObservation {
    graphic: bool,
    samples: usize,
    header_min: i64,
    header_max: i64,
    body_min: i64,
    body_max: i64,
    rows: Vec<(i64, i64)>,
}

fn parse_observation(output: &str) -> SvgHeaderObservation {
    let summary = output
        .lines()
        .find_map(|line| line.strip_prefix("HEADER-SVG-SUMMARY "))
        .unwrap_or_else(|| panic!("missing summary\n{output}"));
    let mut graphic = false;
    let mut samples = 0i64;
    let mut header_min = 0i64;
    let mut header_max = 0i64;
    let mut body_min = 0i64;
    let mut body_max = 0i64;
    for field in summary.split_whitespace() {
        let Some((key, value)) = field.split_once('=') else {
            continue;
        };
        match key {
            "graphic" => graphic = value == "t",
            "samples" => samples = value.parse().expect(value),
            "header-min" => header_min = value.parse().expect(value),
            "header-max" => header_max = value.parse().expect(value),
            "body-min" => body_min = value.parse().expect(value),
            "body-max" => body_max = value.parse().expect(value),
            _ => {}
        }
    }
    let rows = output
        .lines()
        .filter_map(|line| line.strip_prefix("HEADER-SVG-SAMPLE "))
        .map(|record| {
            let mut parts = record.split_whitespace();
            let header = parts.next().unwrap().parse().unwrap();
            let body = parts.next().unwrap().parse().unwrap();
            (header, body)
        })
        .collect();
    SvgHeaderObservation {
        graphic,
        samples: samples as usize,
        header_min,
        header_max,
        body_min,
        body_max,
        rows,
    }
}

fn observe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    backend: GuiBackend,
    binary: &Path,
    session_env: &[(String, String)],
) -> SvgHeaderObservation {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/header-line-svg-height.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        artifacts,
        GuiScenario::new("header-line-svg-height", &fixture),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env(
        "NEOMACS_COMMIT_RESULT_FILE",
        result_path.to_string_lossy().into_owned(),
    )
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("RUST_LOG", "warn");
    if backend == GuiBackend::LinuxX11 {
        plan = plan.with_env("GDK_BACKEND", "x11");
    }
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(30)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{result:#?}\noutput:\n{output}\nstderr:\n{stderr}");
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(output.contains("HEADER-SVG-SUMMARY"), "{context}");
    parse_observation(&output)
}

fn header_line_svg_height_matches_gnu(neo_backend: GuiBackend) {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-header-line-svg-height-oracle")
        .expect("create owned GUI scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let stamp = neomacs_test_env::fresh_build_stamp::verify(&neo, &root.join("lisp"))
        .expect("native GUI binary requires its matching fresh-build stamp");
    assert!(
        matches!(
            stamp,
            neomacs_test_env::fresh_build_stamp::StampVerdict::Verified { .. }
        ),
        "native GUI binary stamp does not match this lisp tree: {stamp:?}"
    );

    let gnu_session = DisplayHarness::for_backend(neo_backend)
        .start_session(&artifacts.join("gnu-session"))
        .unwrap();
    let gnu_scratch = neomacs_test_env::TestScratchDir::new("gui-header-line-svg-height-gnu")
        .expect("create GNU scratch");
    let gnu = observe(
        &root,
        &gnu_scratch,
        neo_backend,
        &oracle.executable_path(),
        &gnu_session.env(),
    );
    drop(gnu_session);

    let neo_session = DisplayHarness::for_backend(neo_backend)
        .start_session(&artifacts.join("neo-session"))
        .unwrap();
    let neo_scratch = neomacs_test_env::TestScratchDir::new("gui-header-line-svg-height-neo")
        .expect("create Neomacs scratch");
    let actual = observe(&root, &neo_scratch, neo_backend, &neo, &neo_session.env());

    assert!(
        gnu.graphic && actual.graphic,
        "both sessions must be graphical"
    );
    assert!(gnu.samples >= 30, "GNU sample count {}", gnu.samples);
    assert!(
        actual.samples >= 30,
        "Neomacs sample count {}",
        actual.samples
    );
    assert_eq!(
        gnu.header_min, gnu.header_max,
        "GNU header height moved across {} samples: {:?}",
        gnu.samples, gnu.rows
    );
    assert_eq!(
        gnu.header_min, 40,
        "the 40 px SVG must be the header row height on GNU: {gnu:?}"
    );
    assert_eq!(
        actual.header_min, actual.header_max,
        "Neomacs header height collapsed across samples: {:?}",
        actual.rows
    );
    assert_eq!(
        actual.header_min, gnu.header_min,
        "Neomacs header height {} != GNU {}",
        actual.header_min, gnu.header_min
    );
    assert_eq!(
        gnu.body_min, gnu.body_max,
        "GNU body height moved across samples: {:?}",
        gnu.rows
    );
    assert_eq!(
        actual.body_min, actual.body_max,
        "Neomacs body height moved with the header: {:?}",
        actual.rows
    );
}

#[cfg(target_os = "linux")]
#[test]
fn header_line_svg_height_matches_gnu_on_x11() {
    header_line_svg_height_matches_gnu(GuiBackend::LinuxX11);
}

#[cfg(target_os = "macos")]
#[test]
fn header_line_svg_height_matches_gnu_on_macos() {
    header_line_svg_height_matches_gnu(GuiBackend::Macos);
}
