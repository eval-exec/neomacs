//! `font-family-list` on an X11 frame concatenates GNU's frame drivers'
//! `list_family` results without removing duplicates (`Ffont_family_list`,
//! src/font.c:4442-4462): Fontconfig per font, the X server's core-font
//! families, then Fontconfig again.  Verified against attested GNU Emacs 31.1.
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
    binary: &Path,
    editor: &str,
) -> Vec<String> {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/font-family-list-composition.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .unwrap();
    let result_path = artifacts.join("records.txt");
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        &artifacts,
        GuiScenario::new("font-family-list-composition", &fixture),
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
    .with_env("GDK_BACKEND", "x11");
    for (key, value) in session.env() {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let records = fs::read_to_string(&result_path).unwrap_or_default();
    assert!(
        !result.timed_out && result.exit_code == Some(0),
        "{editor}: {result:#?}\nrecords:\n{records}\nstderr:\n{stderr}"
    );
    records
        .lines()
        .filter_map(|line| line.strip_prefix("FAMILY-LIST "))
        .map(str::to_owned)
        .collect()
}

#[test]
fn font_family_list_concatenates_every_frame_driver_like_gnu_on_x11() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let _artifacts =
        neomacs_test_env::TestScratchDir::new("gui-font-family-list-composition-gui-oracle")
            .expect("create owned GUI scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let run_scratch_1 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-font_family_list_composition_gui_oracle-{}",
        "gnu"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_1.clone());
    let gnu = observe(&root, &run_scratch_1, &oracle.executable_path(), "gnu");
    assert!(
        gnu.len() > 1,
        "oracle recorded its family list: {}",
        gnu.len()
    );
    let run_scratch_2 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-font_family_list_composition_gui_oracle-{}",
        "neo"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_2.clone());
    let actual = observe(&root, &run_scratch_2, &neo, "neo");
    if actual != gnu {
        let first = actual
            .iter()
            .zip(&gnu)
            .position(|(neo, gnu)| neo != gnu)
            .unwrap_or_else(|| actual.len().min(gnu.len()));
        let window = |rows: &[String]| rows[first..rows.len().min(first + 5)].to_vec();
        panic!(
            "font-family-list diverged from GNU Emacs 31.1 at row {first} \
             (neo {} rows, gnu {} rows)\nneo: {:#?}\ngnu: {:#?}",
            actual.len(),
            gnu.len(),
            window(&actual),
            window(&gnu)
        );
    }
}
