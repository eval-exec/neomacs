#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! #875: X11 XDND file and directory drops open regular files in buffers and
//! directories in `dired-mode`, matching attested GNU Emacs 31.1 on X11.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, HangCap,
    ProcessGuiCommandRunner,
};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Duration,
};

fn wait_for_file(path: &Path, reason: &str) {
    let cap = HangCap::from_secs(30);
    loop {
        if path.exists() {
            return;
        }
        cap.assert_not_expired(format_args!("{reason}: {}", path.display()));
        thread::sleep(Duration::from_millis(25));
    }
}

fn discover_x11_window_id(env: &[(String, String)], ready_json: &Value) -> String {
    if let Some(id) = ready_json["window_id"].as_str()
        && !id.is_empty()
    {
        return id.to_owned();
    }
    let cap = HangCap::from_secs(30);
    loop {
        let output = Command::new("xdotool")
            .args(["search", "--onlyvisible", "--name", "."])
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .output()
            .expect("xdotool on PATH");
        let stdout = String::from_utf8_lossy(&output.stdout);
        if let Some(id) = stdout.lines().last().filter(|line| !line.trim().is_empty()) {
            return id.trim().to_owned();
        }
        cap.assert_not_expired("no viewable X11 window found via xdotool");
        thread::sleep(Duration::from_millis(25));
    }
}

fn send_xdnd_drop(
    sender_script: &Path,
    label: &str,
    extra_windows: u32,
    env: &[(String, String)],
    window_id: &str,
    x: i32,
    y: i32,
    paths: &[&Path],
) {
    let mut cmd = Command::new("python3");
    cmd.arg(sender_script)
        .arg("--label")
        .arg(label)
        .arg("--extra-windows")
        .arg(extra_windows.to_string())
        .arg(window_id)
        .arg(x.to_string())
        .arg(y.to_string());
    for path in paths {
        cmd.arg(path);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    let output = cmd.output().expect("spawn xdnd_drop_sender.py");
    assert!(
        output.status.success(),
        "xdnd_drop_sender.py failed [{label}] (window_id={window_id}, status={:?}):\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

struct WriteDoneOnDrop(PathBuf);

impl Drop for WriteDoneOnDrop {
    fn drop(&mut self) {
        let _ = fs::write(&self.0, "done\n");
    }
}

fn observe(
    editor_label: &str,
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: PathBuf,
    drop_file: &Path,
    drop_dir: &Path,
) -> Value {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/file-drop-oracle.el");
    let sender = root.join("crates/neomacs-gui-tests/fixtures/xdnd_drop_sender.py");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();

    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .unwrap();
    let ready = artifacts.join("ready.json");
    let phase1 = artifacts.join("phase1.json");
    let out = artifacts.join("result.json");
    let done = artifacts.join("done.flag");

    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        &artifacts,
        GuiScenario::new("file-drop-oracle", &fixture),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env("NEOMACS_DROP_TEST_READY", ready.to_string_lossy())
    .with_env("NEOMACS_DROP_TEST_PHASE1", phase1.to_string_lossy())
    .with_env("NEOMACS_DROP_TEST_OUT", out.to_string_lossy())
    .with_env("NEOMACS_DROP_TEST_DONE", done.to_string_lossy())
    .with_env("NEOMACS_DROP_TEST_FILE", drop_file.to_string_lossy())
    .with_env("NEOMACS_DROP_TEST_DIR", drop_dir.to_string_lossy())
    .with_env("RUST_LOG", "warn")
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("GDK_BACKEND", "x11");
    for (key, value) in session.env() {
        plan = plan.with_env(key, value);
    }

    let driver = thread::spawn({
        let editor_label = editor_label.to_owned();
        let env = session.env().to_vec();
        let ready = ready.clone();
        let phase1 = phase1.clone();
        let out = out.clone();
        let done = done.clone();
        let drop_file = drop_file.to_path_buf();
        let drop_dir = drop_dir.to_path_buf();
        move || {
            let _done_guard = WriteDoneOnDrop(done);
            wait_for_file(&ready, "editor frame never became ready");
            let ready_json: Value =
                serde_json::from_slice(&fs::read(&ready).expect("read ready.json"))
                    .expect("parse ready.json");
            let window_id = discover_x11_window_id(&env, &ready_json);
            let phase1_label = format!("{editor_label}:phase1-file");
            send_xdnd_drop(
                &sender,
                &phase1_label,
                0,
                &env,
                &window_id,
                120,
                120,
                &[drop_file.as_path()],
            );
            wait_for_file(&phase1, "dropped regular file never opened");
            let phase2_label = format!("{editor_label}:phase2-dir");
            // Allocate one extra X11 window before creating the second drop's
            // source window so `source_win_2 != source_win_1` deterministically,
            // exercising two distinct desktop drag sources (e.g. file manager
            // then browser) instead of relying on Xvfb XID reuse.
            send_xdnd_drop(
                &sender,
                &phase2_label,
                1,
                &env,
                &window_id,
                120,
                120,
                &[drop_dir.as_path()],
            );
            wait_for_file(&out, "dropped directory never opened");
        }
    });

    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .unwrap();
    driver.join().expect("xdnd driver thread");

    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let stdout = fs::read_to_string(&result.artifacts.stdout).unwrap_or_default();
    let context = format!("{result:#?}\nstdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    let raw =
        fs::read_to_string(&out).unwrap_or_else(|e| panic!("missing result.json ({e}): {context}"));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("invalid result.json ({e}): {raw}"))
}

#[test]
fn x11_xdnd_file_and_directory_drop_matches_gnu() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-file-drop-gui-oracle")
        .expect("create owned GUI scratch");
    let payload_dir = artifacts.join("drop-payload");
    fs::create_dir_all(&payload_dir).unwrap();
    let drop_file = payload_dir.join("hello world %25#.txt");
    fs::write(&drop_file, "hello from xdnd file\n").unwrap();

    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));

    let run_scratch_1 =
        neomacs_test_env::TestScratchDir::new(&format!("gui-file_drop_gui_oracle-{}", "gnu"))
            .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_1.clone());
    let gnu = observe(
        "gnu",
        &root,
        &run_scratch_1,
        oracle.executable_path(),
        &drop_file,
        &payload_dir,
    );
    let run_scratch_2 =
        neomacs_test_env::TestScratchDir::new(&format!("gui-file_drop_gui_oracle-{}", "neo"))
            .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_2.clone());
    let actual = observe(
        "neomacs",
        &root,
        &run_scratch_2,
        neo,
        &drop_file,
        &payload_dir,
    );

    assert_eq!(actual["file_drop"]["file"], gnu["file_drop"]["file"]);
    assert_eq!(actual["file_drop"]["content"], gnu["file_drop"]["content"]);
    assert_eq!(actual["dir_drop"]["mode"], gnu["dir_drop"]["mode"]);
    assert_eq!(
        actual["dir_drop"]["directory"],
        gnu["dir_drop"]["directory"]
    );
    assert_eq!(
        actual["dir_drop"]["mode"],
        Value::String("dired-mode".into())
    );
}
