#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! #390: native close requests must leave the display alive for Lisp's decision.
//! Uses an isolated headless Sway session: IPC sends xdg_toplevel.close, wtype
//! supplies real keyboard input, and grim captures the rendered confirmation.
//! Prerequisites: fresh-built release runtime, sway, swaymsg, wtype, and grim.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::DisplaySession;
use std::{
    fs,
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

struct Editor(Child);
impl Drop for Editor {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct VirtualKeyboard(Child);
impl Drop for VirtualKeyboard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct CloseFixture {
    // Drop the editor and virtual keyboard before their compositor, including
    // on assertion failure.
    editor: Editor,
    _keyboard: VirtualKeyboard,
    display: DisplaySession,
    artifacts: neomacs_test_env::TestScratchDir,
    ipc: PathBuf,
}

impl CloseFixture {
    fn new(mode: &str) -> Self {
        let root = neomacs_infra::workspace_root();
        let artifacts = neomacs_test_env::TestScratchDir::new("gui-close-confirmation")
            .expect("create owned GUI scratch");
        fs::create_dir_all(&artifacts).unwrap();
        let display = neomacs_infra::display::start_sway(&artifacts, "output * resolution 1000x700\nxwayland disable\nseat seat0 fallback true\ndefault_border none\n").expect("install sway");
        let runtime = display
            .env()
            .iter()
            .find(|(key, _)| key == "XDG_RUNTIME_DIR")
            .unwrap()
            .1
            .clone();
        let ipc = wait("Sway IPC socket", &artifacts, || {
            fs::read_dir(&artifacts)
                .ok()?
                .filter_map(Result::ok)
                .find(|e| e.file_name().to_string_lossy().starts_with("sway-ipc."))
                .map(|e| PathBuf::from(&runtime).join(e.file_name()))
        });
        // Hold one idle virtual keyboard for the whole session so Sway's
        // headless `seat0` (`WLR_LIBINPUT_NO_DEVICES=1`) advertises
        // `WL_SEAT_CAPABILITY_KEYBOARD` before Neomacs binds the seat and keeps
        // a stable `wl_keyboard` across all `wtype` key injections.
        let keyboard = VirtualKeyboard(
            Command::new(std::env::var_os("NEOMACS_GUI_WTYPE").unwrap_or_else(|| "wtype".into()))
                .args(["-s", "120000"])
                .envs(display.env().iter().map(|(k, v)| (k, v)))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("install wtype"),
        );
        let binary = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
        let mut editor = Editor(
            Command::new(binary)
                .args(["-Q", "-l"])
                .arg(root.join("crates/neomacs-gui-tests/fixtures/close-confirmation.el"))
                .envs(display.env().iter().map(|(k, v)| (k, v)))
                .env_remove("DISPLAY")
                .env("WINIT_UNIX_BACKEND", "wayland")
                // The runner image cannot do GL (no EGL screen); the rest of
                // the suite presents through software Vulkan (llvmpipe).
                .env("WGPU_BACKEND", "vulkan")
                .env("WAYLAND_DEBUG", "1")
                .env("NEOMACS_GUI_CLOSE_CONTROL", &artifacts)
                .env("NEOMACS_GUI_CLOSE_MODE", mode)
                .env("RUST_LOG", "warn,neomacs_display_runtime=info")
                .env("NEOMACS_LOG_FILE", artifacts.join("neomacs.log"))
                .stdout(fs::File::create(artifacts.join("stdout.log")).unwrap())
                .stderr(fs::File::create(artifacts.join("wayland.log")).unwrap())
                .stdin(Stdio::null())
                .spawn()
                .expect("run cargo xtask fresh-build --profile release-fast first"),
        );
        let expected_title = if mode == "protected-secondary" {
            "CLOSE-TEST-SECONDARY"
        } else {
            "CLOSE-TEST-PRIMARY"
        };
        let pid = editor.0.id();
        wait(
            "fixture readiness and Sway titled window",
            &artifacts,
            || {
                assert!(
                    editor.0.try_wait().unwrap().is_none(),
                    "editor exited before readiness; {}",
                    artifacts.display()
                );
                (artifacts.join("ready").exists()
                    && sway_has_focused_titled_window(&ipc, pid, expected_title))
                .then_some(())
            },
        );
        Self {
            editor,
            _keyboard: keyboard,
            display,
            artifacts,
            ipc,
        }
    }

    fn frame_command(&self, title: &str, command: &str) {
        let pid = self.editor.0.id();
        wait("Sway titled window", &self.artifacts, || {
            sway_has_titled_window(&self.ipc, pid, title).then_some(())
        });
        let output = Command::new("swaymsg")
            .arg("-s")
            .arg(&self.ipc)
            .arg(format!(
                "[pid={} title=\"^{title}$\"] {command}",
                self.editor.0.id()
            ))
            .output()
            .expect("install swaymsg");
        let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(
            output.status.success()
                && reply
                    .as_array()
                    .is_some_and(|items| !items.is_empty()
                        && items.iter().all(|item| item["success"] == true)),
            "Sway {command}: {}; artifacts: {}",
            String::from_utf8_lossy(&output.stdout),
            self.artifacts.display()
        );
    }

    fn keys(&self, keys: &[&str]) {
        let mut command =
            Command::new(std::env::var_os("NEOMACS_GUI_WTYPE").unwrap_or_else(|| "wtype".into()));
        // Activate the newly created virtual keyboard before meaningful keys;
        // its first press can arrive as wl_keyboard.enter's held-key state.
        command
            .args(["-k", "Shift_L", "-s", "50"])
            .args(keys)
            .envs(self.display.env().iter().map(|(k, v)| (k, v)));
        let output = neomacs_gui_tests::run_input_tool(command, Duration::from_secs(20));
        assert!(
            output.status.success(),
            "wtype: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn popup_count(&self) -> usize {
        // libwayland 1.26 colorizes the dump and puts a reset between the
        // method name and its argument list, so a raw ".configure(" probe
        // misses every configure on such a host; the runner's 1.22 prints
        // plain text.  Strip the CSI sequences first.
        fs::read_to_string(self.artifacts.join("wayland.log"))
            .unwrap_or_default()
            .lines()
            .map(|line| neomacs_gui_tests::interaction::strip_ansi(line).into_owned())
            .filter(|line| line.contains("xdg_popup") && line.contains(".configure("))
            .count()
    }

    fn wait_popup(&mut self, previous: usize) {
        let artifacts = self.artifacts.clone();
        wait("configured native confirmation popup", &artifacts, || {
            assert!(
                self.editor.0.try_wait().unwrap().is_none(),
                "editor exited before confirmation"
            );
            (self.popup_count() > previous).then_some(())
        });
    }

    fn observe_input(&self) -> serde_json::Value {
        let _ = fs::remove_file(self.artifacts.join("responsive"));
        self.keys(&["-M", "ctrl", "-k", "c", "-m", "ctrl", "-k", "t"]);
        wait("editor input after cancellation", &self.artifacts, || {
            serde_json::from_slice(&fs::read(self.artifacts.join("responsive")).ok()?).ok()
        })
    }

    fn capture(&self, name: &str) {
        let output =
            Command::new(std::env::var_os("NEOMACS_GUI_GRIM").unwrap_or_else(|| "grim".into()))
                .arg(self.artifacts.join(name))
                .envs(self.display.env().iter().map(|(k, v)| (k, v)))
                .output()
                .expect("install grim");
        assert!(
            output.status.success(),
            "grim: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn assert_exit(&mut self) {
        let status = wait("editor exit", &self.artifacts, || {
            self.editor.0.try_wait().unwrap()
        });
        assert!(status.success(), "{status}; {}", self.artifacts.display());
    }
}

fn sway_tree_has_window(
    node: &serde_json::Value,
    pid: u32,
    title: &str,
    require_focused: bool,
) -> bool {
    let matches_self = node["pid"].as_u64() == Some(u64::from(pid))
        && node["name"].as_str() == Some(title)
        && (!require_focused || node["focused"].as_bool() == Some(true));
    if matches_self {
        return true;
    }
    for key in ["nodes", "floating_nodes"] {
        if let Some(children) = node[key].as_array()
            && children
                .iter()
                .any(|child| sway_tree_has_window(child, pid, title, require_focused))
        {
            return true;
        }
    }
    false
}

fn sway_has_titled_window(ipc: &std::path::Path, pid: u32, title: &str) -> bool {
    let Ok(output) = Command::new("swaymsg")
        .arg("-s")
        .arg(ipc)
        .args(["-t", "get_tree"])
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let Ok(tree) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return false;
    };
    sway_tree_has_window(&tree, pid, title, false)
}

fn sway_has_focused_titled_window(ipc: &std::path::Path, pid: u32, title: &str) -> bool {
    let Ok(output) = Command::new("swaymsg")
        .arg("-s")
        .arg(ipc)
        .args(["-t", "get_tree"])
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let Ok(tree) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return false;
    };
    sway_tree_has_window(&tree, pid, title, true)
}

fn wait<T>(label: &str, artifacts: &std::path::Path, mut observe: impl FnMut() -> Option<T>) -> T {
    let deadline = neomacs_gui_tests::HangCap::new(Duration::from_secs(20));
    loop {
        let log = fs::read_to_string(artifacts.join("neomacs.log")).unwrap_or_default();
        assert!(
            !log.contains("failed to show popup menu: sending on a disconnected channel"),
            "#390: GUI disconnected before close confirmation; artifacts: {}",
            artifacts.display()
        );
        assert!(
            !log.contains("native menu presentation failed"),
            "native menu failed; artifacts: {}",
            artifacts.display()
        );
        if let Some(value) = observe() {
            return value;
        }
        assert!(
            !deadline.is_expired(),
            "timed out waiting for {label}; artifacts: {}",
            artifacts.display()
        );
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn clean_window_close_exits_successfully() {
    let mut fixture = CloseFixture::new("clean");
    fixture.frame_command("CLOSE-TEST-PRIMARY", "kill");
    fixture.assert_exit();
}

#[test]
fn modified_window_close_keeps_confirmation_and_input_alive() {
    let mut fixture = CloseFixture::new("modified");
    fixture.frame_command("CLOSE-TEST-PRIMARY", "kill");
    fixture.wait_popup(0);
    fixture.capture("save-confirmation.png");
    // GNU's Unsaved Buffers dialog ends with Cancel.
    fixture.keys(&["-k", "End", "-k", "Return"]);
    let state = fixture.observe_input();
    assert_eq!(state["modified"], true);
    assert_eq!(state["text"], "unsaved change");
    fixture.capture("after-cancel.png");
    let previous = fixture.popup_count();
    fixture.frame_command("CLOSE-TEST-PRIMARY", "kill");
    fixture.wait_popup(previous);
    let previous = fixture.popup_count();
    // Close Without Saving, then confirm exit despite modified buffers.
    fixture.keys(&["-k", "Home", "-k", "Return"]);
    fixture.wait_popup(previous);
    fixture.keys(&["-k", "Home", "-k", "Return"]);
    fixture.assert_exit();
    assert!(
        !fixture.artifacts.join("unsaved.txt").exists(),
        "discard must not save the file"
    );
}

#[test]
fn secondary_close_waits_for_lisp_decision() {
    let mut fixture = CloseFixture::new("protected-secondary");
    fixture.frame_command("CLOSE-TEST-SECONDARY", "kill");
    wait("Lisp close handler", &fixture.artifacts, || {
        fixture
            .artifacts
            .join("close-handled")
            .exists()
            .then_some(())
    });
    fixture.frame_command("CLOSE-TEST-SECONDARY", "focus");
    let state = fixture.observe_input();
    assert_eq!(state["protected-live"], true);
    assert!(fixture.editor.0.try_wait().unwrap().is_none());
}
