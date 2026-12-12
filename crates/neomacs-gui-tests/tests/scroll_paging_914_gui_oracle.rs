//! #914: 40+40, burst, and 8/8/8/8 GUI paging parity against attested
//! GNU Emacs 31.1 on X11 (default, `display-line-numbers-mode`, and
//! `scroll-preserve-screen-position`).
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const CASES: usize = 9;

fn observe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: PathBuf,
    session_env: &[(String, String)],
) -> Vec<String> {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/scroll-paging-914-oracle.el");
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        &artifacts,
        GuiScenario::new("scroll-paging-914-oracle", &fixture),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env(
        "NEOMACS_COMMIT_RESULT_FILE",
        result_path.to_string_lossy().into_owned(),
    )
    .with_env("RUST_LOG", "warn")
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("GDK_BACKEND", "x11");
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(90)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{result:#?}\noutput:\n{output}\nstderr:\n{stderr}");
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(output.contains("COMMIT-EDITING-PASS"), "{context}");
    let records: Vec<String> = output
        .lines()
        .filter(|line| line.starts_with("SCROLL-914 "))
        .map(str::to_owned)
        .collect();
    assert_eq!(records.len(), CASES, "{context}");
    records
}

#[test]
fn scroll_paging_914_40x40_burst_and_8x8x8x8_match_gnu_on_x11() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-scroll-paging-914-gui-oracle")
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
        .start_session(&artifacts.join("session"))
        .unwrap();
    let run_scratch_1 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-scroll_paging_914_gui_oracle-{}",
        "gnu"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_1.clone());
    let gnu = observe(
        &root,
        &run_scratch_1,
        oracle.executable_path(),
        &session.env(),
    );
    let run_scratch_2 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-scroll_paging_914_gui_oracle-{}",
        "neo"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_2.clone());
    let actual = observe(&root, &run_scratch_2, neo, &session.env());
    let diverging: Vec<String> = gnu
        .iter()
        .zip(&actual)
        .filter(|(gnu, neo)| gnu != neo)
        .map(|(gnu, neo)| format!("  gnu {gnu}\n  neo {neo}"))
        .collect();
    assert!(
        diverging.is_empty(),
        "{} of {CASES} #914 GUI scroll cases differ from GNU 31.1:\n{}",
        diverging.len(),
        diverging.join("\n")
    );
}

#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn observe_queued_burst(
    root: &Path,
    artifacts: &Path,
    binary: PathBuf,
    session_env: &[(String, String)],
) -> String {
    use neomacs_gui_tests::HangCap;
    use std::process::{Command, Stdio};

    let fixture = root.join("crates/neomacs-gui-tests/fixtures/scroll-burst-914-oracle.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let ready_path = artifacts.join("ready.txt");
    let arm_path = artifacts.join("arm.txt");
    let done_path = artifacts.join("done.txt");
    let result_path = artifacts.join("result.txt");
    let stderr_path = artifacts.join("stderr.txt");

    let mut cmd = Command::new(&binary);
    cmd.args(["-Q", "-l"])
        .arg(&fixture)
        .env("NEOMACS_914B_READY_FILE", &ready_path)
        .env("NEOMACS_914B_ARM_FILE", &arm_path)
        .env("NEOMACS_914B_DONE_FILE", &done_path)
        .env("NEOMACS_914B_RESULT_FILE", &result_path)
        .env("RUST_LOG", "warn")
        .env("NODEVICE_SELECT", "1")
        .env("GSETTINGS_BACKEND", "memory")
        .env("GDK_BACKEND", "x11")
        .env_remove("WAYLAND_DISPLAY")
        .stdout(Stdio::null())
        .stderr(fs::File::create(&stderr_path).unwrap());
    for (k, v) in session_env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    let pid = child.id().to_string();

    let wait_file = |path: &Path, cap: HangCap, label: &str, child: &mut std::process::Child| {
        while !cap.is_expired() {
            if path.exists() && fs::metadata(path).is_ok_and(|m| m.len() > 0) {
                return;
            }
            if let Ok(Some(status)) = child.try_wait() {
                let err = fs::read_to_string(&stderr_path).unwrap_or_default();
                panic!("child exited early ({status}) waiting for {label} ({path:?}):\n{err}");
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        cap.assert_not_expired(format!("waiting for {label} ({binary:?})"));
    };

    let xdotool = |args: &[&str]| {
        let mut x = Command::new("xdotool");
        x.args(args);
        for (k, v) in session_env {
            x.env(k, v);
        }
        x.output().expect("run xdotool")
    };

    let run = (|| -> String {
        wait_file(
            &ready_path,
            HangCap::from_secs(20),
            "ready file",
            &mut child,
        );
        let wid = {
            let cap = HangCap::from_secs(15);
            let mut found = None;
            while !cap.is_expired() {
                let out = xdotool(&["search", "--onlyvisible", "--pid", &pid]);
                let stdout = String::from_utf8_lossy(&out.stdout);
                if let Some(last) = stdout.lines().rev().find(|l| !l.trim().is_empty()) {
                    found = Some(last.trim().to_owned());
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            found.expect("visible X11 window for burst probe")
        };
        let _ = xdotool(&["windowsize", "--sync", &wid, "900", "700"]);
        let _ = xdotool(&["windowfocus", "--sync", &wid]);

        // Focus and trigger C-a alone so `input_was_pending` is false when C-a
        // executes; retry while X11 focus settles until the idempotent C-a
        // trigger signals `arm_path` inside its 250ms busy wait, then queue
        // 15 C-b events via X11 while C-a is busy.
        {
            let cap = HangCap::from_secs(15);
            let mut polls = 0u32;
            while !cap.is_expired() {
                if arm_path.exists() && fs::metadata(&arm_path).is_ok_and(|m| m.len() > 0) {
                    break;
                }
                if let Ok(Some(status)) = child.try_wait() {
                    let err = fs::read_to_string(&stderr_path).unwrap_or_default();
                    panic!("child exited early ({status}) waiting for arm file:\n{err}");
                }
                if polls % 15 == 0 {
                    let _ = xdotool(&["windowfocus", "--sync", &wid]);
                    assert!(xdotool(&["key", "ctrl+a"]).status.success());
                }
                polls += 1;
                std::thread::sleep(Duration::from_millis(15));
            }
            assert!(
                arm_path.exists() && fs::metadata(&arm_path).is_ok_and(|m| m.len() > 0),
                "timed out waiting for arm file ({binary:?})"
            );
        }
        assert!(
            xdotool(&["key", "--delay", "2", "--repeat", "15", "ctrl+b"])
                .status
                .success()
        );
        wait_file(
            &done_path,
            HangCap::from_secs(20),
            "burst completion",
            &mut child,
        );
        assert!(xdotool(&["key", "ctrl+q"]).status.success());

        wait_file(
            &result_path,
            HangCap::from_secs(20),
            "burst result",
            &mut child,
        );
        let status = child.wait().unwrap();
        assert!(status.success(), "child failed: {status}");
        let output = fs::read_to_string(&result_path).unwrap();
        assert!(
            output.contains("BURST-914-PASS"),
            "missing pass marker:\n{output}"
        );
        output
            .lines()
            .find(|line| line.starts_with("BURST-914 "))
            .expect("missing BURST-914 record")
            .to_owned()
    })();
    let _ = child.kill();
    let _ = child.wait();
    run
}

/// Issue #914 key-repeat backlog parity (GNU `src/keyboard.c:2694-2721`, `:3424`):
/// A queued burst of 15 `scroll-down` commands on X11 must match attested GNU
/// Emacs 31.1 on `cmds`, `pre0`, `pre_mid` (= 0), `win_scroll` (= 1),
/// `window-start`, and `point`.
#[test]
fn scroll_burst_914_redisplay_count_matches_gnu_on_x11() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-scroll-paging-914-gui-oracle")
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
        .start_session(&artifacts.join("session"))
        .unwrap();
    let gnu = observe_queued_burst(
        &root,
        &artifacts.join("gnu"),
        oracle.executable_path(),
        &session.env(),
    );
    let actual = observe_queued_burst(&root, &artifacts.join("neo"), neo, &session.env());
    assert_eq!(
        actual, gnu,
        "#914 GUI queued scroll burst diverged from GNU 31.1\n  gnu: {gnu}\n  neo: {actual}"
    );
}

fn observe_preserve_x(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: PathBuf,
    session_env: &[(String, String)],
) -> Vec<String> {
    const PRESERVE_CASES: usize = 5;
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/scroll-preserve-x-914-oracle.el");
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        artifacts,
        GuiScenario::new("scroll-preserve-x-914-oracle", &fixture),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env(
        "NEOMACS_COMMIT_RESULT_FILE",
        result_path.to_string_lossy().into_owned(),
    )
    .with_env("RUST_LOG", "warn")
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("GDK_BACKEND", "x11");
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(90)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{result:#?}\noutput:\n{output}\nstderr:\n{stderr}");
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(output.contains("COMMIT-EDITING-PASS"), "{context}");
    let records: Vec<String> = output
        .lines()
        .filter(|line| line.starts_with("PRESERVE-914 "))
        .map(str::to_owned)
        .collect();
    assert_eq!(records.len(), PRESERVE_CASES, "{context}");
    records
}

/// #914/#20934: `scroll-preserve-screen-position t` parity against attested GNU
/// Emacs 31.1 on X11 across long wrapped lines (>32 rows), continuation rows,
/// wide CJK characters, tabs, and mixed-height / before-string / invisible rows.
#[test]
fn scroll_preserve_x_914_wrapped_cjk_tabs_match_gnu_on_x11() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-scroll-preserve-x-914")
        .expect("create owned GUI scratch");
    let gnu_artifacts = neomacs_test_env::TestScratchDir::new_in(&artifacts, "gnu")
        .expect("create owned GNU scroll-preserve run directory");
    let neo_artifacts = neomacs_test_env::TestScratchDir::new_in(&artifacts, "neo")
        .expect("create owned Neomacs scroll-preserve run directory");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .unwrap();
    let gnu = observe_preserve_x(
        &root,
        &gnu_artifacts,
        oracle.executable_path(),
        &session.env(),
    );
    let actual = observe_preserve_x(&root, &neo_artifacts, neo, &session.env());
    let diverging: Vec<String> = gnu
        .iter()
        .zip(&actual)
        .filter(|(gnu, neo)| gnu != neo)
        .map(|(gnu, neo)| format!("  gnu {gnu}\n  neo {neo}"))
        .collect();
    assert!(
        diverging.is_empty(),
        "{} #914/#20934 GUI scroll-preserve-x cases differ from GNU 31.1:\n{}",
        diverging.len(),
        diverging.join("\n")
    );
}
