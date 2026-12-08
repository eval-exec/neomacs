//! Attested X11 GUI oracle for per-buffer `DisplayVarFingerprint` (#18859).
//!
//! Verifies against the pinned GNU Emacs 31.1 oracle (`linux-gtk3`):
//! 1. All 4 multi-window granularity cases (diff-buf local write, same-buf
//!    local write, transient `let` query + unwind, and global `setq-default`
//!    with a local override in another window).
//! 2. All 4 destructive-mutation hazards (`remove-from-invisibility-spec`
//!    via `delete`, `setcdr`/`setcar` on `face-remapping-alist`, `aset` on
//!    `buffer-display-table` and `standard-display-table`, and `setcdr` on
//!    `char-property-alias-alist`) followed by bare `(redisplay)`.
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
    backend: GuiBackend,
    binary: PathBuf,
    session_env: &[(String, String)],
    extra_env: &[(&str, &str)],
) -> String {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/display-var-fingerprint-oracle.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        &artifacts,
        GuiScenario::new("display-var-fingerprint-oracle", &fixture),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env(
        "NEOMACS_DVF_ORACLE_RESULT_FILE",
        result_path.to_string_lossy().into_owned(),
    )
    .with_env("GSETTINGS_BACKEND", "memory");
    if backend == GuiBackend::LinuxX11 {
        plan = plan.with_env("GDK_BACKEND", "x11");
    }
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    for (key, value) in extra_env {
        plan = plan.with_env(*key, *value);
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
    assert!(output.contains("DVF-ORACLE-PASS"), "{context}");
    output
        .lines()
        .next()
        .unwrap_or_else(|| panic!("missing result line\n{context}"))
        .to_owned()
}

#[test]
fn display_var_fingerprint_multi_window_and_destructive_edits_match_gnu_gui_x11() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-display-var-fingerprint-gui-oracle")
        .expect("create owned GUI scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release/neomacs"));

    let gnu_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("gnu-session"))
        .unwrap();
    let run_scratch_1 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-display_var_fingerprint_gui_oracle-{}",
        "gnu"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_1.clone());
    let gnu = observe(
        &root,
        &run_scratch_1,
        GuiBackend::LinuxX11,
        oracle.executable_path(),
        &gnu_session.env(),
        &[],
    );
    drop(gnu_session);

    let neo_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("neo-session"))
        .unwrap();
    let run_scratch_2 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-display_var_fingerprint_gui_oracle-{}",
        "neo"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_2.clone());
    let actual = observe(
        &root,
        &run_scratch_2,
        GuiBackend::LinuxX11,
        neo.clone(),
        &neo_session.env(),
        &[],
    );
    drop(neo_session);

    assert_eq!(
        actual, gnu,
        "Neomacs GUI DisplayVarFingerprint multi-window/destructive-edit parity diverged from attested GNU Emacs 31.1"
    );

    let jit_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("neo-jit-session"))
        .unwrap();
    let run_scratch_3 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-display_var_fingerprint_gui_oracle-{}",
        "neo-jit"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_3.clone());
    let actual_jit = observe(
        &root,
        &run_scratch_3,
        GuiBackend::LinuxX11,
        neo,
        &jit_session.env(),
        &[("NEOVM_JIT_THRESHOLD", "1")],
    );
    drop(jit_session);

    assert_eq!(
        actual_jit, gnu,
        "Neomacs GUI DisplayVarFingerprint (JIT-on) diverged from attested GNU Emacs 31.1"
    );
}
