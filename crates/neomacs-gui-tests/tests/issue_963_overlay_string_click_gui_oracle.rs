//! GH #963: Clicking overlay `before-string` / `after-string` (e.g. `lsp-mode`
//! inlay hints) must report per-glyph `(STRING . CHARPOS)` in `posn-string`
//! with `eq` string identity and invoke the string's `[mouse-1]` keymap binding
//! on both X11 and Wayland (including real injected X11 clicks), matching
//! attested GNU Emacs 31.1.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, HangCap,
    ProcessGuiCommandRunner, run_input_tool,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

const EXPECTED_RECORDS: usize = 38;

/// Hang cap for one `xdotool` invocation against the live Xvfb session.
const XDOTOOL_DEADLINE: Duration = Duration::from_secs(10);

/// Run `xdotool ARGS` in `env` under [`run_input_tool`]'s floored deadline.
fn xdotool(env: &[(String, String)], args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new("xdotool");
    cmd.args(args)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    run_input_tool(cmd, XDOTOOL_DEADLINE)
}

/// Owns the spawned editor so every exit path (including a failed assertion)
/// kills and reaps it.
struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

fn observe(
    backend: GuiBackend,
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: PathBuf,
    session_env: &[(String, String)],
) -> Vec<String> {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/issue-963-inlay-click-oracle.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        artifacts,
        GuiScenario::new("issue-963-inlay-click-oracle", &fixture),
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
    .with_env("GSETTINGS_BACKEND", "memory");
    if matches!(backend, GuiBackend::LinuxX11) {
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
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(output.contains("ISSUE963-PASS"), "{context}");
    let records: Vec<String> = output
        .lines()
        .filter(|line| line.starts_with("ISSUE963 "))
        .map(str::to_owned)
        .collect();
    assert_eq!(records.len(), EXPECTED_RECORDS, "{context}");
    records
}

fn assert_matches_gnu(neo_backend: GuiBackend) {
    let root = neomacs_infra::workspace_root();
    let artifacts =
        neomacs_test_env::TestScratchDir::new(&format!("gui-issue-963-{}", neo_backend.slug()))
            .expect("create owned GUI scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));

    // GNU Emacs 31.1 oracle (`linux-gtk3`) runs under X11.
    let x11_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(artifacts.join("x11-session"))
        .unwrap();
    let gnu_scratch =
        neomacs_test_env::TestScratchDir::new(&format!("gui-issue-963-{}-gnu", neo_backend.slug()))
            .expect("create owned GNU run scratch");
    let gnu = observe(
        GuiBackend::LinuxX11,
        &root,
        &gnu_scratch,
        oracle.executable_path(),
        x11_session.env(),
    );

    let neo_scratch =
        neomacs_test_env::TestScratchDir::new(&format!("gui-issue-963-{}-neo", neo_backend.slug()))
            .expect("create owned Neomacs run scratch");
    let actual = match neo_backend {
        GuiBackend::LinuxX11 => observe(
            GuiBackend::LinuxX11,
            &root,
            &neo_scratch,
            neo,
            x11_session.env(),
        ),
        GuiBackend::LinuxWayland => {
            let wayland_session = DisplayHarness::for_backend(GuiBackend::LinuxWayland)
                .start_session(artifacts.join("wayland-session"))
                .unwrap();
            observe(
                GuiBackend::LinuxWayland,
                &root,
                &neo_scratch,
                neo,
                wayland_session.env(),
            )
        }
        other => panic!("unexpected backend {other:?}"),
    };

    let normalize_for_backend = |line: &str| -> String {
        // On LinuxX11 both GNU and Neomacs share the same Xvfb DPI/font metrics,
        // so even exact numeric `wh=(w . h)` on scaled `:height 0.8` glyphs must
        // match pixel-for-pixel. On LinuxWayland GNU runs under Xvfb while Neomacs
        // runs under headless Weston (which can pick a slightly different base
        // font DPI), so compare the DPI-independent invariants (`matches-scaled-w=t`,
        // `smaller-than-cell=t`, `dx`, `ps`, `eq`) by normalizing only `wh=(...)`.
        if neo_backend == GuiBackend::LinuxWayland
            && line.starts_with("ISSUE963 SCALED-0.8-")
            && let Some(start) = line.find(" wh=(")
            && let Some(end_rel) = line[start..].find(')')
        {
            let mut out = String::with_capacity(line.len());
            out.push_str(&line[..start]);
            out.push_str(" wh=<wayland-dpi>");
            out.push_str(&line[start + end_rel + 1..]);
            return out;
        }
        line.to_string()
    };

    let diverging: Vec<String> = gnu
        .iter()
        .zip(&actual)
        .filter(|(g, n)| normalize_for_backend(g) != normalize_for_backend(n))
        .map(|(g, n)| format!("  gnu {g}\n  neo {n}"))
        .collect();
    assert!(
        diverging.is_empty(),
        "{} of {EXPECTED_RECORDS} cases differ from GNU 31.1 on {}:\n{}",
        diverging.len(),
        neo_backend.slug(),
        diverging.join("\n")
    );
}

fn find_largest_x11_window(env: &[(String, String)]) -> Option<String> {
    let search = xdotool(env, &["search", "--onlyvisible", "--name", ".*"]);
    if !search.status.success() {
        return None;
    }
    let mut best: Option<(u64, String)> = None;
    for id in String::from_utf8_lossy(&search.stdout).lines() {
        let id = id.trim();
        if id.is_empty() {
            continue;
        }
        let geo = xdotool(env, &["getwindowgeometry", "--shell", id]);
        if !geo.status.success() {
            continue;
        }
        let mut width = 0u64;
        let mut height = 0u64;
        for line in String::from_utf8_lossy(&geo.stdout).lines() {
            if let Some(v) = line.strip_prefix("WIDTH=") {
                width = v.trim().parse().unwrap_or(0);
            } else if let Some(v) = line.strip_prefix("HEIGHT=") {
                height = v.trim().parse().unwrap_or(0);
            }
        }
        if width < 100 || height < 100 {
            continue;
        }
        let area = width * height;
        if best.as_ref().is_none_or(|(best_area, _)| area > *best_area) {
            best = Some((area, id.to_string()));
        }
    }
    best.map(|(_, id)| id)
}

fn observe_real_x11_click(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: PathBuf,
    label: &str,
) -> String {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/issue-963-real-x11-click-oracle.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(artifacts.join("x11-session"))
        .unwrap();
    let ready_path = artifacts.join("click-ready.txt");
    let result_path = artifacts.join("click-result.txt");

    let mut cmd = Command::new(&binary);
    cmd.arg("-Q")
        .arg("-l")
        .arg(&fixture)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env("GDK_BACKEND", "x11")
        .env("GSETTINGS_BACKEND", "memory")
        .env("RUST_LOG", "warn")
        .env("NEOMACS_CLICK_READY_FILE", &ready_path)
        .env("NEOMACS_COMMIT_RESULT_FILE", &result_path)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    for (k, v) in session.env() {
        cmd.env(k, v);
    }
    let mut child = KillOnDrop(cmd.spawn().expect("spawn X11 editor for real click"));

    let cap = HangCap::new(Duration::from_secs(30));
    while !ready_path.exists() {
        assert!(!cap.is_expired(), "{label} did not write click-ready file");
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "{label} exited before ready"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let coords = fs::read_to_string(&ready_path).expect("read click coordinates");
    let mut parts = coords.split_whitespace();
    let click_x = parts.next().expect("click x").to_string();
    let click_y = parts.next().expect("click y").to_string();

    let window_id = loop {
        if let Some(id) = find_largest_x11_window(session.env()) {
            break id;
        }
        assert!(
            !cap.is_expired(),
            "{label} did not map a visible X11 window"
        );
        std::thread::sleep(Duration::from_millis(50));
    };

    while !result_path.exists() {
        assert!(
            !cap.is_expired(),
            "{label} did not receive real X11 click at ({click_x}, {click_y}) on window {window_id}"
        );
        let env = session.env();
        let _ = xdotool(env, &["windowfocus", &window_id]);
        let _ = xdotool(
            env,
            &[
                "mousemove",
                "--sync",
                "--window",
                &window_id,
                &click_x,
                &click_y,
            ],
        );
        let _ = xdotool(env, &["click", "1"]);
        std::thread::sleep(Duration::from_millis(150));
    }

    while child.0.try_wait().unwrap().is_none() {
        assert!(
            !cap.is_expired(),
            "{label} did not exit after recording the click result"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(child);
    fs::read_to_string(&result_path)
        .expect("read real X11 click result")
        .trim()
        .to_string()
}

#[test]
fn issue_963_overlay_string_click_matches_gnu_on_x11() {
    assert_matches_gnu(GuiBackend::LinuxX11);
}

#[test]
fn issue_963_overlay_string_click_matches_gnu_on_wayland() {
    assert_matches_gnu(GuiBackend::LinuxWayland);
}

#[test]
fn issue_963_real_x11_mouse_click_on_overlay_inlay_matches_gnu() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let gnu_scratch = neomacs_test_env::TestScratchDir::new("gui-issue-963-x11-click-gnu")
        .expect("create GNU real click scratch");
    let neo_scratch = neomacs_test_env::TestScratchDir::new("gui-issue-963-x11-click-neo")
        .expect("create Neomacs real click scratch");
    let gnu = observe_real_x11_click(&root, &gnu_scratch, oracle.executable_path(), "GNU 31.1");
    let actual = observe_real_x11_click(&root, &neo_scratch, neo, "Neomacs");
    assert_eq!(actual, gnu);
    assert!(
        actual.contains("handler=t")
            && actual.contains("posn-string=(\": MyStruct\" . 2)")
            && actual.contains("eq-hint=t")
            && actual.contains("loc=struct-definition")
            && actual.contains("wh-is-cell=t"),
        "unexpected real X11 click observation: {actual}"
    );
}
