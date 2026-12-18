//! Attested GUI oracle for synchronous `set-frame-size` geometry parity on X11.
//!
//! GNU Emacs 31.1 (`src/frame.c:4621-4642, 929-999`, `src/xterm.c:28565-28593`,
//! `src/gtkutil.c:1262-1275`) calls `x_wait_for_event (f, ConfigureNotify)` and
//! `do_pending_window_change (false)` before `set-frame-size` returns on a
//! visible X11 frame, so `(frame-width)`, `(frame-pixel-width)`,
//! `(window-body-width)`, and `(window-total-width)` reflect the new size
//! immediately with no redisplay and no wait.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

fn parse_prefixed_records(output: &str, prefix: &str) -> Vec<String> {
    output
        .lines()
        .filter(|line| line.starts_with(prefix))
        .map(str::to_owned)
        .collect()
}

fn observe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    backend: GuiBackend,
    binary: PathBuf,
    session_env: &[(String, String)],
) -> (Vec<String>, Vec<String>) {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/set-frame-size-sync-oracle.el");
    let binary_label = binary.display().to_string();
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        &artifacts,
        GuiScenario::new("set-frame-size-sync-oracle", &fixture),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env(
        "NEOMACS_SFS_SYNC_RESULT_FILE",
        result_path.to_string_lossy().into_owned(),
    )
    .with_env("GSETTINGS_BACKEND", "memory");
    if backend == GuiBackend::LinuxX11 {
        plan = plan.with_env("GDK_BACKEND", "x11");
    }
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
    eprintln!(
        "SFS timing ({binary_label}): {:?}",
        parse_prefixed_records(&output, "SFS-TIMING ")
    );
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(output.contains("SFS-SYNC-PASS"), "{context}");
    let top = parse_prefixed_records(&output, "SFS-TOP ");
    assert_eq!(top.len(), 2, "expected 2 top-level snapshots\n{context}");
    let sync = parse_prefixed_records(&output, "SFS-SYNC ");
    assert_eq!(sync.len(), 12, "expected 12 geometry snapshots\n{context}");
    (top, sync)
}

#[test]
fn set_frame_size_immediate_geometry_matches_gnu_gui_x11() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-set-frame-size-sync-gui-oracle")
        .expect("create owned GUI scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));

    let gnu_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("gnu-session"))
        .unwrap();
    let run_scratch_1 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-set_frame_size_sync_gui_oracle-{}",
        "gnu"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_1.clone());
    let (_gnu_top, gnu) = observe(
        &root,
        &run_scratch_1,
        GuiBackend::LinuxX11,
        oracle.executable_path(),
        &gnu_session.env(),
    );
    drop(gnu_session);

    let neo_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("neo-session"))
        .unwrap();
    let run_scratch_2 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-set_frame_size_sync_gui_oracle-{}",
        "neo"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_2.clone());
    let (actual_top, actual) = observe(
        &root,
        &run_scratch_2,
        GuiBackend::LinuxX11,
        neo,
        &neo_session.env(),
    );
    drop(neo_session);

    // On Neomacs, the top-level startup `(scroll-bar-mode -1)` +
    // `(set-frame-size (selected-frame) 80 24)` must ALREADY match GNU's
    // settled 80x24 geometry immediately, with zero wait and zero redisplay.
    let gnu_80x24 = gnu[0]
        .strip_prefix("SFS-SYNC idle-after-sfs-80x24 ")
        .expect("idle-after-sfs-80x24 prefix");
    assert_eq!(
        actual_top[0]
            .strip_prefix("SFS-TOP top-after-sfs-80x24 ")
            .expect("top-after-sfs-80x24 prefix"),
        gnu_80x24,
        "Neomacs top-level startup set-frame-size 80x24 did not settle immediately"
    );
    assert_eq!(
        actual_top[1]
            .strip_prefix("SFS-TOP top-after-sfs-80x24-repeat ")
            .expect("top-after-sfs-80x24-repeat prefix"),
        gnu_80x24,
        "Neomacs repeated top-level set-frame-size 80x24 regressed"
    );

    assert_eq!(
        actual, gnu,
        "Neomacs immediate post-set-frame-size geometry diverged from attested GNU Emacs 31.1"
    );
}

/// Neomacs ruling regression (not a GNU paired oracle): GNU `x_wait_for_event`
/// (`src/xterm.c:18944-18945`, `src/gtkutil.c:1274`) ends its wait on any
/// `ConfigureNotify` for the frame, whereas Neomacs enforces a stricter
/// retire-on-own-evidence rule to eliminate resize-completion domino races.
/// Asserts `dt < 1.0` on both phases to distinguish size/serial retirement from
/// the fixture's 2.0 s timeout bound.
#[test]
fn set_frame_size_after_delayed_noop_and_earlier_resize_settles_to_target_on_x11() {
    let mut case_scratch = Vec::new();
    let parse_dt = |line: &str, context: &str| -> f64 {
        line.split_whitespace()
            .find_map(|tok| tok.strip_prefix("dt="))
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or_else(|| panic!("missing numeric dt= in {line}\n{context}"))
    };
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-set-frame-size-sync-gui-oracle")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&artifacts).unwrap();
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/set-frame-size-domino-x11.el");
    let result_path = artifacts.join("probe-result.txt");

    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("neo-session"))
        .unwrap();
    let plan_scratch = neomacs_test_env::TestScratchDir::new("gui-editor-run").unwrap();
    case_scratch.push(plan_scratch.clone());
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        &root,
        &plan_scratch,
        GuiScenario::new("set-frame-size-domino-x11", &fixture),
    )
    .without_paint_proof()
    .with_program(neo)
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env(
        "NEOMACS_SFS_DOMINO_RESULT_FILE",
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
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{result:#?}\noutput:\n{output}\nstderr:\n{stderr}");
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(output.contains("DOMINO-PASS"), "{context}");

    let noop_line = output
        .lines()
        .find(|line| line.starts_with("DOMINO-NOOP "))
        .unwrap_or_else(|| panic!("missing DOMINO-NOOP\n{context}"));
    assert!(
        noop_line.contains("fw=60 fh=20"),
        "post-adoption delayed no-op must not prematurely retire set-frame-size 60 20: {noop_line}\n{context}"
    );
    let noop_dt = parse_dt(noop_line, &context);
    assert!(
        noop_dt < 1.0,
        "DOMINO-NOOP must retire by size/serial match (<1.0s), not 2.0s timeout: {noop_line}\n{context}"
    );
    let real_line = output
        .lines()
        .find(|line| line.starts_with("DOMINO-REAL "))
        .unwrap_or_else(|| panic!("missing DOMINO-REAL\n{context}"));
    assert!(
        real_line.contains("fw=60 fh=20"),
        "delayed earlier resize must not prematurely retire set-frame-size 60 20: {real_line}\n{context}"
    );
    let real_dt = parse_dt(real_line, &context);
    assert!(
        real_dt < 1.0,
        "DOMINO-REAL must retire by size/serial match (<1.0s), not 2.0s timeout: {real_line}\n{context}"
    );
}
