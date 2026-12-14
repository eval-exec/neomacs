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

fn observe_event_point(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    backend: GuiBackend,
    binary: PathBuf,
    session_env: &[(String, String)],
) -> (Vec<String>, Vec<String>) {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/set-frame-size-event-point-x11.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        artifacts,
        GuiScenario::new("set-frame-size-event-point-x11", &fixture),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env(
        "NEOMACS_SFE_RESULT_FILE",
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
            GuiRunOptions::with_timeout(Duration::from_secs(120)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{result:#?}\noutput:\n{output}\nstderr:\n{stderr}");
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(output.contains("SFE-PASS"), "{context}");
    let immediate: Vec<String> = output
        .lines()
        .filter(|line| line.starts_with("SFE-IMMEDIATE "))
        .map(str::to_owned)
        .collect();
    let settled: Vec<String> = output
        .lines()
        .filter(|line| line.starts_with("SFE-SETTLED "))
        .map(str::to_owned)
        .collect();
    assert_eq!(
        immediate.len(),
        1,
        "expected 1 immediate snapshot\n{context}"
    );
    assert_eq!(settled.len(), 2, "expected 2 settled snapshots\n{context}");
    (immediate, settled)
}

/// Attested GUI oracle for GNU's ConfigureNotify event-point adoption:
/// with `x-wait-for-event-timeout` nil, `set-frame-size` returns without
/// reading X events (src/xterm.c:28434-28435, src/gtkutil.c:1262-1275) and
/// the committed geometry readers still report the old size; the queued
/// ConfigureNotify is adopted at the next event point (sit-for ->
/// gobble_input, src/dispnew.c:7003, src/keyboard.c:8072).
#[test]
fn set_frame_size_event_point_adoption_matches_gnu_gui_x11() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-set-frame-size-event-point")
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
    let gnu_scratch = neomacs_test_env::TestScratchDir::new("gui-event-point-gnu").unwrap();
    let (_gnu_immediate, gnu_settled) = observe_event_point(
        &root,
        &gnu_scratch,
        GuiBackend::LinuxX11,
        oracle.executable_path(),
        &gnu_session.env(),
    );
    drop(gnu_session);

    // GNU determinism boundary (measured on the attested oracle): with
    // x-wait-for-event-timeout nil, xg_frame_set_char_size still calls
    // gtk_events_pending/gdk_flush and x_set_window_size calls unblock_input ->
    // process_pending_signals -> gobble_input before do_pending_window_change
    // (src/xterm.c:28560-28561, src/gtkutil.c:1262-1275). If the X reply is
    // already available at that unblock_input boundary, GNU processes the
    // ConfigureNotify (change_frame_size delay=true) and applies it inside the
    // call, so GNU's immediate readers can report either the old 80x24 or the
    // new 60x20 state (and a multi-reader snapshot can even mix them). The
    // settled post-event-point snapshots are deterministic and are compared
    // byte-for-byte below. The Neomacs ruling (pure readers, adoption only at
    // the event point) is asserted on the Neomacs immediate snapshot.
    let after_event_point = |lines: &[String]| -> String {
        lines
            .iter()
            .find(|line| line.contains("after-event-point-60x20"))
            .unwrap_or_else(|| panic!("missing after-event-point line: {lines:?}"))
            .clone()
    };
    let baseline_80x24 = |lines: &[String]| -> String {
        lines
            .iter()
            .find(|line| line.contains("settled-80x24"))
            .unwrap_or_else(|| panic!("missing settled-80x24 line: {lines:?}"))
            .clone()
    };

    // GNU: the sit-for event point ends with the queued 60x20 ConfigureNotify
    // adopted (fw=60 fh=20 are font-independent columns/lines).
    assert!(
        after_event_point(&gnu_settled).contains("fw=60 fh=20"),
        "GNU event point must adopt the queued 60x20 ConfigureNotify: {gnu_settled:?}"
    );

    let neo_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("neo-session"))
        .unwrap();
    let neo_scratch = neomacs_test_env::TestScratchDir::new("gui-event-point-neo").unwrap();
    let (neo_immediate, neo_settled) = observe_event_point(
        &root,
        &neo_scratch,
        GuiBackend::LinuxX11,
        neo,
        &neo_session.env(),
    );
    drop(neo_session);

    // Neomacs ruling: nil-timeout set-frame-size waits nothing and reads no
    // events, so the immediate committed readers stay at the settled 80x24
    // baseline until the sit-for event point adopts the 60x20 request.
    let neo_baseline = baseline_80x24(&neo_settled);
    assert!(
        neo_immediate[0].contains("fw=80 fh=24"),
        "Neomacs nil-timeout set-frame-size must keep the committed 80x24 text geometry: {}",
        neo_immediate[0]
    );
    for field in neo_immediate[0].split_whitespace().filter(|token| {
        token.starts_with("fpx=")
            || token.starts_with("fpy=")
            || token.starts_with("fnw=")
            || token.starts_with("fnh=")
            || token.starts_with("ftw=")
            || token.starts_with("fth=")
            || token.starts_with("wbw=")
            || token.starts_with("wtw=")
    }) {
        assert!(
            neo_baseline.contains(field),
            "Neomacs immediate reader {field} must equal the committed baseline: {neo_baseline}"
        );
    }
    assert!(
        after_event_point(&neo_settled).contains("fw=60 fh=20"),
        "Neomacs event point must adopt the queued 60x20 ConfigureNotify: {neo_settled:?}"
    );
    assert_eq!(
        neo_settled, gnu_settled,
        "Neomacs event-point settled geometry diverged from attested GNU Emacs 31.1"
    );
}
