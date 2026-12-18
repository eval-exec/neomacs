#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! Accepted TCP processes isolate their property list spines.

use neomacs_tui_tests::{TuiLaunch, TuiSession};
use std::{fs, time::Duration};

#[test]
fn accepted_tcp_process_plists_match_gnu_shallow_isolation() {
    let root = neomacs_infra::workspace_root();
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/process-plist-isolation.el");
    let neo = std::env::var_os("NEOMACS_TUI_NEOMACS_BIN")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    for (name, program) in [
        ("GNU", neomacs_tui_tests::oracle::gnu_oracle_program()),
        ("NEO", neo),
    ] {
        let artifacts = neomacs_test_env::TestScratchDir::bounded("process-plist-tui")
            .expect("create bounded TUI artifacts");
        let control = artifacts.path().to_path_buf();
        fs::create_dir_all(control.join("home/.emacs.d")).unwrap();
        fs::create_dir_all(control.join("tmp")).unwrap();
        let mut launch = TuiLaunch::new(program.into_os_string())
            .args(["-nw", "-Q"])
            .env("HOME", control.join("home").into_os_string())
            .env("TMPDIR", control.join("tmp").into_os_string())
            .env("RUST_LOG", "warn")
            .env(
                "NEOMACS_LOG_FILE",
                control.join("neomacs.log").into_os_string(),
            )
            .env(
                "NEOMACS_PROCESS_PLIST_CONTROL",
                control.clone().into_os_string(),
            );
        if name == "GNU" {
            launch = launch.arg("-no-comp-spawn");
        }
        launch = launch.arg("-l").arg(fixture.clone().into_os_string());
        let mut session = TuiSession::spawn_launch(launch, name);
        let finished = |grid: &[String]| {
            grid.iter().any(|line| {
                line.contains("PROCESS-PLIST-PASSED") || line.contains("PROCESS-PLIST-FAILED")
            })
        };
        session.read_until(Duration::from_secs(20), finished);
        fs::write(control.join("terminal.log"), session.recent_output()).unwrap();
        assert!(
            finished(&session.text_grid()),
            "{name}: fixture failed to finish; artifacts {control:?}\n{}",
            String::from_utf8_lossy(session.recent_output())
        );
        let state: serde_json::Value =
            serde_json::from_slice(&fs::read(control.join("result.json")).unwrap()).unwrap();
        assert_eq!(
            state["passed"], true,
            "{name}: TCP property checks: {state}"
        );
        assert_eq!(
            state["checks"],
            serde_json::json!([
                true, true, true, true, true, true, true, true, true, true, 3
            ]),
            "{name}: accepted processes must isolate plist spines and share nested values"
        );
        assert!(
            session
                .text_grid()
                .iter()
                .any(|line| line.contains("PROCESS-PLIST-PASSED")),
            "{name}: successful property checks must appear in the terminal"
        );
    }
}
