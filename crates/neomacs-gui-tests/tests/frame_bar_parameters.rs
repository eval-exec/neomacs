//! Issue #519: frame-local requests survive real GUI redisplay.
//!
//! Two tiers, as the harness models them (`GuiTestPlan::paint_proof`):
//! - a semantic tier: the Lisp state and the rendered chrome geometry, read
//!   from the fixture's state JSON and frame snapshots. It runs on every
//!   backend, including a locked macOS console where nothing can be painted;
//! - a paint tier: the same scenario must also paint pixels. It needs
//!   `Capability::SurfacePresent`, so a locked macOS console reports
//!   `Unsupported` instead of a product failure.
//!
//! The Lisp state is GNU's, measured: on a backend with an attested oracle
//! (X11 with linux-gtk3, macOS with macos-ns) the same fixture runs on GNU in
//! verify or live mode and Neomacs must match it per step. Checked-in tables
//! capture GNU linux-gtk3 (issue #519) and GNU macos-ns (`ns-win.el:857`) for
//! snapshot mode and the backends without an oracle (Wayland, Windows). Only
//! what Neomacs renders itself is hard-coded: where the menu bar lives.
//!
//! On macOS the default differs from the table because GNU's NS port turns
//! Menu Bar mode on during window-system initialization, after early-init
//! (`lisp/term/ns-win.el:857`), and `menu-bar-mode` rewrites a
//! `menu-bar-lines` entry of `default-frame-alist` (`lisp/menu-bar.el:2635-2644`).
use neomacs_gui_tests::{
    Capability, DisplayHarness, GuiBackend, GuiRunOptions, GuiRunStatus, GuiScenario, GuiTestPlan,
    ProcessGuiCommandRunner,
};
use neomacs_infra::display::DisplaySession;
use neomacs_test_env::TestScratchDir;
use neomacs_test_oracle::gnu::OracleMode;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Where a GUI backend hosts the frame's menu bar: inside the frame's top
/// chrome band (X11/Wayland/Windows) or in the OS global screen menu bar
/// (`[NSApp mainMenu]` on macOS, matching GNU `src/nsfns.m:3604-3605`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuBarPresentation {
    InWindowBand,
    NativeGlobalBar,
}

impl MenuBarPresentation {
    const fn for_backend(backend: GuiBackend) -> Self {
        match backend {
            GuiBackend::Macos => Self::NativeGlobalBar,
            GuiBackend::LinuxX11 | GuiBackend::LinuxWayland | GuiBackend::Windows => {
                Self::InWindowBand
            }
        }
    }
}

/// The fixture's steps, in order.
const TAGS: [&str; 7] = [
    "setup",
    "idle",
    "shown",
    "hidden",
    "local-enable",
    "global-enable",
    "global-disable",
];

/// One Lisp-visible frame-bar state, as the fixture records it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameBarState {
    tag: &'static str,
    /// `menu-bar-lines` of the selected frame.
    menu: i64,
    /// `tool-bar-lines` of the selected frame.
    tool: i64,
    /// The `menu-bar-mode` variable.
    mode: bool,
    /// `window-pixel-top` of the root window.
    top: i64,
}

/// Where the expected Lisp state comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LispStateSource {
    /// The same fixture ran on the attested GNU oracle for this backend.
    Oracle,
    /// The checked-in GNU table for this backend (`CHECKED_IN_GNU_GTK` or
    /// `CHECKED_IN_GNU_MACOS_NS`).
    CheckedIn,
}

/// GNU linux-gtk3, issue #519: `early-init.el` asks for no menu bar and no
/// tool bar, and the steps toggle the frame and the global mode.
const CHECKED_IN_GNU_GTK: [FrameBarState; 7] = [
    FrameBarState {
        tag: "setup",
        menu: 0,
        tool: 0,
        mode: true,
        top: 0,
    },
    FrameBarState {
        tag: "idle",
        menu: 0,
        tool: 0,
        mode: true,
        top: 0,
    },
    FrameBarState {
        tag: "shown",
        menu: 1,
        tool: 0,
        mode: true,
        top: 0,
    },
    FrameBarState {
        tag: "hidden",
        menu: 0,
        tool: 0,
        mode: true,
        top: 0,
    },
    FrameBarState {
        tag: "local-enable",
        menu: 1,
        tool: 0,
        mode: false,
        top: 0,
    },
    FrameBarState {
        tag: "global-enable",
        menu: 1,
        tool: 0,
        mode: true,
        top: 0,
    },
    FrameBarState {
        tag: "global-disable",
        menu: 0,
        tool: 0,
        mode: false,
        top: 0,
    },
];

/// GNU macos-ns (`lisp/term/ns-win.el:857`): NS turns Menu Bar mode on during
/// window-system initialization (after `early-init.el`), rewriting
/// `menu-bar-lines` in `default-frame-alist` to `1` at `setup` and `idle`.
const CHECKED_IN_GNU_MACOS_NS: [FrameBarState; 7] = [
    FrameBarState {
        tag: "setup",
        menu: 1,
        tool: 0,
        mode: true,
        top: 0,
    },
    FrameBarState {
        tag: "idle",
        menu: 1,
        tool: 0,
        mode: true,
        top: 0,
    },
    FrameBarState {
        tag: "shown",
        menu: 1,
        tool: 0,
        mode: true,
        top: 0,
    },
    FrameBarState {
        tag: "hidden",
        menu: 0,
        tool: 0,
        mode: true,
        top: 0,
    },
    FrameBarState {
        tag: "local-enable",
        menu: 1,
        tool: 0,
        mode: false,
        top: 0,
    },
    FrameBarState {
        tag: "global-enable",
        menu: 1,
        tool: 0,
        mode: true,
        top: 0,
    },
    FrameBarState {
        tag: "global-disable",
        menu: 0,
        tool: 0,
        mode: false,
        top: 0,
    },
];

fn checked_in_gnu_states(backend: GuiBackend) -> &'static [FrameBarState] {
    match backend {
        GuiBackend::Macos => &CHECKED_IN_GNU_MACOS_NS,
        GuiBackend::LinuxX11 | GuiBackend::LinuxWayland | GuiBackend::Windows => {
            &CHECKED_IN_GNU_GTK
        }
    }
}

/// What one run of the fixture produced.
struct FixtureRun {
    states: Vec<FrameBarState>,
    /// Base path of the per-step frame snapshots (`<base>.<tag>`), which
    /// only Neomacs writes.
    snapshot_base: PathBuf,
}

fn backend_from_env() -> GuiBackend {
    neomacs_gui_tests::active_backend()
}

fn workspace_root() -> PathBuf {
    neomacs_infra::crate_root!().join("../..")
}

fn fixture_dir() -> PathBuf {
    workspace_root().join("crates/neomacs-gui-tests/fixtures/frame-bar-parameters")
}

fn neomacs_binary() -> PathBuf {
    neomacs_test_env::neomacs_binary_path(workspace_root())
}

fn parse_states(states: &serde_json::Value) -> Vec<FrameBarState> {
    let rows = states
        .as_array()
        .expect("the fixture writes an array of states");
    assert_eq!(rows.len(), TAGS.len(), "one state per step: {states}");
    rows.iter()
        .enumerate()
        .map(|(index, row)| {
            let tag = TAGS[index];
            assert_eq!(row["tag"].as_str(), Some(tag), "step order: {row}");
            FrameBarState {
                tag,
                menu: row["menu"]
                    .as_i64()
                    .unwrap_or_else(|| panic!("menu: {row}")),
                tool: row["tool"]
                    .as_i64()
                    .unwrap_or_else(|| panic!("tool: {row}")),
                mode: row["mode"]
                    .as_bool()
                    .unwrap_or_else(|| panic!("mode: {row}")),
                top: row["top"].as_i64().unwrap_or_else(|| panic!("top: {row}")),
            }
        })
        .collect()
}

/// Run the fixture once on `program` without a paint proof and decode what
/// it recorded.
fn run_fixture(
    backend: GuiBackend,
    artifacts: &TestScratchDir,
    session: &DisplaySession,
    program: &Path,
    paint_proof: PaintProof,
) -> neomacs_gui_tests::GuiRunResult {
    let mut plan = GuiTestPlan::new(
        backend,
        workspace_root(),
        artifacts,
        GuiScenario::new("frame-bar-parameters", fixture_dir().join("init.el")),
    )
    .with_program(program.to_path_buf())
    .with_args([format!("--init-directory={}", fixture_dir().display())]);
    if paint_proof == PaintProof::Required {
        plan = plan.require(Capability::SurfacePresent);
    } else {
        plan = plan.without_paint_proof();
    }
    for (key, value) in session.env() {
        plan = plan.with_env(key.clone(), value.clone());
    }
    plan.run_with(
        &mut ProcessGuiCommandRunner,
        GuiRunOptions::with_timeout(Duration::from_secs(25)),
    )
    .unwrap()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaintProof {
    Required,
    NotRequired,
}

fn fixture_run(
    backend: GuiBackend,
    artifacts: &TestScratchDir,
    session: &DisplaySession,
    program: &Path,
) -> FixtureRun {
    let result = run_fixture(
        backend,
        artifacts,
        session,
        program,
        PaintProof::NotRequired,
    );
    assert_eq!(result.status, GuiRunStatus::Passed, "{result:#?}");
    let states = result
        .gui_state
        .as_ref()
        .expect("the fixture writes its state JSON");
    FixtureRun {
        states: parse_states(states),
        snapshot_base: result.artifacts.frame_snapshot_json.clone(),
    }
}

/// GNU's Lisp state for this backend and run: the attested oracle's answer
/// when the mode runs GNU, otherwise the checked-in GNU table for this backend.
fn gnu_states(backend: GuiBackend) -> (LispStateSource, Vec<FrameBarState>) {
    let mode = OracleMode::from_env().unwrap_or_else(|error| panic!("GUI oracle mode: {error}"));
    let oracle = neomacs_test_oracle::gnu::try_gnu_oracle_for_mode(mode)
        .unwrap_or_else(|error| panic!("GUI oracle capability: {error}"));
    let attested = match (backend, oracle) {
        (GuiBackend::LinuxX11 | GuiBackend::Macos, Some(oracle)) => oracle.is_attested(),
        _ => false,
    };
    if attested && !matches!(mode, OracleMode::Snapshot) {
        let scratch =
            TestScratchDir::new("gui-frame-bar-parameters-gnu").expect("create owned GNU scratch");
        let session = DisplayHarness::for_backend(backend)
            .start_session(&scratch)
            .unwrap();
        let oracle = neomacs_test_oracle::gnu::gnu_oracle();
        let run = fixture_run(backend, &scratch, &session, &oracle.executable_path());
        (LispStateSource::Oracle, run.states)
    } else {
        (
            LispStateSource::CheckedIn,
            checked_in_gnu_states(backend).to_vec(),
        )
    }
}

fn assert_frame_bar_snapshots(backend: GuiBackend, gnu: &[FrameBarState], neomacs: &FixtureRun) {
    let menu_bar_presentation = MenuBarPresentation::for_backend(backend);
    // Canonical NS frames reserve a 2 px internal border on every edge
    // (GNU `src/nsfns.m:1348`, `GUI_DEFAULT_INTERNAL_BORDER_WIDTH`);
    // GTK3/Windows default to 0.
    let expected_border = if backend == GuiBackend::Macos {
        2.0
    } else {
        0.0
    };
    assert_eq!(
        neomacs.states, gnu,
        "the Lisp frame-bar state must be GNU's"
    );
    for state in &neomacs.states {
        let snapshot: serde_json::Value = serde_json::from_slice(
            &std::fs::read(format!("{}.{}", neomacs.snapshot_base.display(), state.tag)).unwrap(),
        )
        .unwrap();
        assert!(
            snapshot["frames"]
                .as_array()
                .is_some_and(|frames| !frames.is_empty()),
            "{snapshot}"
        );
        let frame = &snapshot["frames"][0];
        let bands = frame["frame_chrome"]["bands"].as_array().unwrap();
        assert!(!bands.iter().any(|band| band["kind"] == "ToolBar"));
        let root_top = frame["window_infos"][0]["bounds"]["y"].as_f64().unwrap();
        match menu_bar_presentation {
            MenuBarPresentation::InWindowBand => {
                assert_eq!(
                    bands.iter().any(|band| band["kind"] == "MenuBar"),
                    state.menu > 0,
                    "rendered menu visibility at {}",
                    state.tag
                );
                if state.menu == 0 {
                    assert_eq!(
                        root_top, expected_border,
                        "rendered root geometry at {}",
                        state.tag
                    );
                } else {
                    let menu_height = bands
                        .iter()
                        .find(|band| band["kind"] == "MenuBar")
                        .and_then(|band| band["bounds"]["height"].as_f64())
                        .unwrap();
                    assert_eq!(
                        root_top,
                        menu_height + expected_border,
                        "rendered root geometry at {}",
                        state.tag
                    );
                }
            }
            MenuBarPresentation::NativeGlobalBar => {
                // macOS presents the menu bar in the global AppKit NSMenu bar
                // with zero in-window MenuBar chrome band, matching GNU NS.
                assert!(
                    !bands.iter().any(|band| band["kind"] == "MenuBar"),
                    "macOS must not draw an in-window MenuBar band at {}",
                    state.tag
                );
                assert_eq!(
                    root_top, expected_border,
                    "macOS root top must stay invariant across menu-bar toggles at {}",
                    state.tag
                );
            }
        }
    }
}

/// Semantic tier: Lisp state equals GNU's and the chrome geometry follows it.
#[test]
fn frame_bar_parameters_survive_startup_and_gui_redisplay() {
    let backend = backend_from_env();
    let (source, gnu) = gnu_states(backend);
    eprintln!("frame-bar Lisp state source: {source:?}; gnu={gnu:?}");
    let artifacts =
        TestScratchDir::new("gui-frame-bar-parameters").expect("create owned GUI scratch");
    let session = DisplayHarness::for_backend(backend)
        .start_session(&artifacts)
        .unwrap();
    let neomacs = fixture_run(backend, &artifacts, &session, &neomacs_binary());
    assert_frame_bar_snapshots(backend, &gnu, &neomacs);
}

/// Paint tier: the same scenario also paints pixels where the host can
/// present a surface.
#[test]
fn frame_bar_parameters_paint_during_startup_and_redisplay() {
    let backend = backend_from_env();
    let artifacts =
        TestScratchDir::new("gui-frame-bar-parameters-paint").expect("create owned GUI scratch");
    let session = DisplayHarness::for_backend(backend)
        .start_session(&artifacts)
        .unwrap();
    let result = run_fixture(
        backend,
        &artifacts,
        &session,
        &neomacs_binary(),
        PaintProof::Required,
    );
    if result.status == GuiRunStatus::Unsupported {
        eprintln!(
            "paint tier did not run on this host: {}",
            result.failure_reason.unwrap_or_default()
        );
        return;
    }
    assert_eq!(result.status, GuiRunStatus::Passed, "{result:#?}");
    assert!(
        result.png_bytes.unwrap_or_default() > 0,
        "GUI painted pixels"
    );
}

/// Steps the fixture under `gui-test-control` and waits, per step, until
/// `[NSApp mainMenu]` shows the state the fixture reached. `panes` lists
/// Emacs top-level panes only: the application menu, which GNU's
/// `free_frame_menubar` keeps (`src/nsmenu.m:74-95`), is not counted.
#[cfg(all(target_os = "macos", feature = "gui-test-control"))]
#[test]
fn macos_frame_bar_parameters_drive_native_nsmenu_bar() {
    use neomacs_gui_tests::HangCap;
    use std::process::{Command, Stdio};

    let backend = GuiBackend::Macos;
    let (source, gnu) = gnu_states(backend);
    eprintln!("frame-bar Lisp state source: {source:?}; gnu={gnu:?}");
    let artifacts = TestScratchDir::new("gui-frame-bar-nsmenu").expect("create owned GUI scratch");
    let ctrl_dir = artifacts.join("menu-ctrl");
    let step_dir = artifacts.join("steps");
    std::fs::create_dir_all(&ctrl_dir).unwrap();
    std::fs::create_dir_all(&step_dir).unwrap();
    let gui_state = artifacts.join("gui-state.json");
    let snapshot_base = artifacts.join("frame-snapshot.json");

    struct ChildGuard(std::process::Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let mut child = ChildGuard(
        Command::new(neomacs_binary())
            .args([format!("--init-directory={}", fixture_dir().display())])
            .env("NEOMACS_MACOS_MENU_TEST_CONTROL", &ctrl_dir)
            .env("NEOMACS_FRAME_BAR_STEP_DIR", &step_dir)
            .env("NEOMACS_GUI_STATE_JSON", &gui_state)
            .env("NEOMACS_GUI_FRAME_SNAPSHOT_JSON", &snapshot_base)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn macOS neomacs with gui-test-control"),
    );

    let inspect_nsmenu = |ctrl_dir: &Path| -> serde_json::Value {
        let reply_path = ctrl_dir.join("reply");
        let cmd_path = ctrl_dir.join("cmd");
        let _ = std::fs::remove_file(&reply_path);
        std::fs::write(&cmd_path, "inspect").expect("write inspect command");
        let cap = HangCap::from_secs(10);
        loop {
            if let Ok(raw) = std::fs::read_to_string(&reply_path) {
                let _ = std::fs::remove_file(&reply_path);
                return serde_json::from_str(&raw)
                    .unwrap_or_else(|e| panic!("invalid inspect JSON: {e}: {raw}"));
            }
            cap.assert_not_expired("waiting for NativeMenuBarInspect reply");
            std::thread::sleep(Duration::from_millis(10));
        }
    };

    for state in &gnu {
        let ready = step_dir.join(
            ::neomacs_test_env::RelativeTestPath::new(format!("ready.{}", state.tag))
                .expect("relative ready path"),
        );
        let cap = HangCap::from_secs(20);
        while !ready.exists() {
            if let Some(status) = child.0.try_wait().unwrap() {
                panic!(
                    "neomacs exited early ({status}) waiting for step {}",
                    state.tag
                );
            }
            cap.assert_not_expired(format!("waiting for frame-bar step {}", state.tag));
            std::thread::sleep(Duration::from_millis(20));
        }
        // The UpdateNativeMenuBar command from redisplay reaches the render
        // thread asynchronously: observe the bar before letting the fixture go on.
        let expect_shown = state.menu > 0;
        let sync_cap = HangCap::from_secs(5);
        loop {
            let info = inspect_nsmenu(&ctrl_dir);
            let enabled = info["enabled"].as_bool().unwrap_or(false);
            let pane_count = info["panes"].as_array().map_or(0, Vec::len);
            if enabled == expect_shown && (pane_count > 0) == expect_shown {
                break;
            }
            sync_cap.assert_not_expired(format!(
                "NSMenu bar did not match menu={} at {}; last inspect={info}",
                state.menu, state.tag
            ));
            std::thread::sleep(Duration::from_millis(25));
        }
        let ack = step_dir.join(
            ::neomacs_test_env::RelativeTestPath::new(format!("ack.{}", state.tag))
                .expect("relative ack path"),
        );
        std::fs::write(ack, "ok").unwrap();
    }

    let exit_cap = HangCap::from_secs(15);
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        exit_cap.assert_not_expired("waiting for neomacs to exit after global-disable");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "neomacs exited {status}");
    let states: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&gui_state).unwrap()).unwrap();
    assert_frame_bar_snapshots(
        backend,
        &gnu,
        &FixtureRun {
            states: parse_states(&states),
            snapshot_base,
        },
    );
}
