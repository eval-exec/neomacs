//! GNU fixed optional scroll-bar type slots are NIL when omitted.
//!
//! Pinned GNU `window.c:8740-8908` stores NIL for disabled bars and T for
//! frame-default bars. Compare those raw type slots and persistence after
//! every optional tail, on a real graphical window large enough for bars.
//! Return values are recorded in the fixture, but the separate existing
//! changed-state/return-value divergence is outside this NIL-default row.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

fn observe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: PathBuf,
    session_env: &[(String, String)],
) -> (Vec<String>, String) {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/optional-scroll-bar-defaults.el");
    fs::create_dir_all(artifacts).unwrap();
    let result_path = artifacts.join("probe-result.txt");
    let _ = fs::remove_file(&result_path);
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        &artifacts,
        GuiScenario::new("optional-scroll-bar-defaults", &fixture),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env(
        "NEOMACS_SCROLL_DEFAULTS_RESULT_FILE",
        result_path.to_string_lossy().into_owned(),
    )
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("GDK_BACKEND", "x11");
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{result:#?}\noutput:\n{output}\nstderr:\n{stderr}");
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(output.contains("SCROLL-DEFAULTS-PASS"), "{context}");
    let rows: Vec<String> = output
        .lines()
        .filter(|line| line.starts_with("SCROLL-DEFAULTS "))
        .map(str::to_owned)
        .collect();
    assert_eq!(rows.len(), 8, "expected every optional tail\n{context}");
    (rows, output)
}

#[test]
fn omitted_scroll_bar_type_slots_match_nil_in_gnu_gui() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts =
        neomacs_test_env::TestScratchDir::new("gui-optional-scroll-bar-defaults-gui-oracle")
            .expect("create owned GUI scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(artifacts.join("session"))
        .unwrap();
    let run_scratch_1 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-optional_scroll_bar_defaults_gui_oracle-{}",
        "gnu"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_1.clone());
    let (gnu, gnu_output) = observe(
        &root,
        &run_scratch_1,
        oracle.executable_path(),
        &session.env(),
    );
    let run_scratch_2 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-optional_scroll_bar_defaults_gui_oracle-{}",
        "neo"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_2.clone());
    let (actual, neo_output) = observe(&root, &run_scratch_2, neo, &session.env());
    assert_eq!(
        gnu,
        [
            "SCROLL-DEFAULTS omit1 (nil nil nil)",
            "SCROLL-DEFAULTS omit2 (nil nil nil)",
            "SCROLL-DEFAULTS omit3 (nil nil nil)",
            "SCROLL-DEFAULTS omit4 (t nil nil)",
            "SCROLL-DEFAULTS five-t-t (t t nil)",
            "SCROLL-DEFAULTS all-nil (nil nil nil)",
            "SCROLL-DEFAULTS six-t-t (t t t)",
            "SCROLL-DEFAULTS explicit-sides (right bottom t)",
        ],
        "GNU control did not establish the source contract\n{gnu_output}"
    );
    assert_eq!(
        actual, gnu,
        "omitted scroll-bar type slots differ from GNU NIL defaults\n\
         GNU:\n{gnu_output}\nNeo:\n{neo_output}"
    );
}
