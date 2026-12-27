#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
//! #398: real compositor/X11 key events must dispatch GNU-compatible bindings.
//! Requires Xvfb, xdotool and xkbcomp; Wayland also needs Sway and wtype.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    CommandSpec, DisplayHarness, GuiArtifactSet, GuiBackend, GuiCommandRunner, GuiRunOptions,
    GuiRunStatus, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    path::{Path, PathBuf},
    process::{Child, Command},
    thread,
    time::Duration,
};

struct OwnedChild(Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn extended_native_key_bindings_match_initialized_gnu_on_wayland() {
    compare(GuiBackend::LinuxWayland, KeyScenario::Extended);
}

#[test]
fn extended_native_key_bindings_match_initialized_gnu_on_x11() {
    compare(GuiBackend::LinuxX11, KeyScenario::Extended);
}

#[test]
fn linux_delete_and_backspace_match_gnu_on_wayland() {
    compare(GuiBackend::LinuxWayland, KeyScenario::DeleteAndBackspace);
}

#[test]
fn linux_delete_and_backspace_match_gnu_on_x11() {
    compare(GuiBackend::LinuxX11, KeyScenario::DeleteAndBackspace);
}

#[test]
fn x11_vendor_system_key_alist_matches_gnu_on_x11() {
    compare(GuiBackend::LinuxX11, KeyScenario::X11VendorSystemKeyAlist);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KeyScenario {
    Extended,
    DeleteAndBackspace,
    X11VendorSystemKeyAlist,
}

impl KeyScenario {
    fn name(self) -> &'static str {
        match self {
            Self::Extended => "extended-keysyms",
            Self::DeleteAndBackspace => "delete-and-backspace",
            Self::X11VendorSystemKeyAlist => "x11-vendor-system-key-alist",
        }
    }

    fn keys(self) -> Vec<String> {
        match self {
            Self::Extended => native_keysyms(),
            Self::DeleteAndBackspace => [
                "Delete",
                "BackSpace",
                "Delete",
                "BackSpace",
                "Delete",
                "BackSpace",
            ]
            .map(str::to_owned)
            .into(),
            Self::X11VendorSystemKeyAlist => ["DRemove", "hpReset", "SunProps", "XF86Assistant"]
                .map(str::to_owned)
                .into(),
        }
    }

    fn x11_keymap_keys(self) -> Option<Vec<String>> {
        match self {
            Self::Extended => Some(native_keysyms()),
            Self::DeleteAndBackspace => None,
            Self::X11VendorSystemKeyAlist => Some(
                ["DRemove", "hpReset", "SunProps", "XF86Assistant", "F20"]
                    .map(str::to_owned)
                    .into(),
            ),
        }
    }
}

// Send both keys with the startup policy, then with each explicit setting.
const DELETE_PROBE: &str = r#"
(require 'json)
(setq inhibit-startup-screen t initial-scratch-message nil)
(defvar linux-delete-observations nil)
(defvar linux-delete-ready-timer nil)

(defun linux-delete-prepare ()
  (erase-buffer)
  (insert "abcd")
  (goto-char 3))

(defun linux-delete-record ()
  (let ((raw (this-single-command-raw-keys)))
    (when (and (= (length raw) 1)
               (memq (aref raw 0) '(delete backspace)))
      (push (vector (prin1-to-string raw)
                    (prin1-to-string (this-command-keys-vector))
                    (buffer-string)
                    (point)
                    (terminal-parameter nil 'normal-erase-is-backspace))
            linux-delete-observations)
      (let ((count (length linux-delete-observations)))
        (pcase count
          (2 (normal-erase-is-backspace-mode 1))
          (4 (normal-erase-is-backspace-mode -1)))
        (unless (= count 6)
          (linux-delete-prepare))))))

(defun linux-delete-finish ()
  (interactive)
  (with-temp-file (getenv "NEOMACS_GUI_STATE_JSON")
    (insert (json-encode
             `((observations . ,(vconcat (reverse linux-delete-observations)))))))
  (when (and (getenv "NEOMACS_GUI_FRAME_SNAPSHOT_JSON")
             (fboundp 'neomacs--write-frame-snapshot))
    (neomacs--write-frame-snapshot
     (getenv "NEOMACS_GUI_FRAME_SNAPSHOT_JSON") t 'json))
  (run-at-time 0.3 nil (lambda () (kill-emacs 0))))

(defun linux-delete-publish-ready ()
  (when (or (not (getenv "NEOMACS_EXTENDED_KEYS_WAIT_FOCUS"))
            (eq (frame-focus-state) t))
    (cancel-timer linux-delete-ready-timer)
    (redisplay t)
    (let* ((ready (getenv "NEOMACS_EXTENDED_KEYS_READY"))
           (temporary (concat ready ".tmp")))
      (with-temp-file temporary
        (insert (number-to-string (emacs-pid))))
      (rename-file temporary ready t))))

(switch-to-buffer (get-buffer-create "*delete-and-backspace*"))
(modify-frame-parameters nil '((name . "extended-keysyms") (title . "extended-keysyms")))
(linux-delete-prepare)
(add-hook 'post-command-hook #'linux-delete-record)
(global-set-key [C-S-f20] #'linux-delete-finish)
(setq linux-delete-ready-timer (run-with-timer 0.05 0.05 #'linux-delete-publish-ready))
"#;

// Verify X11 `vendor-specific-keysyms` populates `system-key-alist` and routes
// DEC `DRemove` (0x1000ff00) through `system-key-alist` (`remove`) while other
// vendor keysyms fall back to their libX11 names (`hpReset`, `SunProps`,
// `XF86Assistant`).
const X11_VENDOR_PROBE: &str = r#"
(require 'json)
(setq inhibit-startup-screen t initial-scratch-message nil)
(defvar x11-vendor-observations nil)
(defvar x11-vendor-ready-timer nil)

(defun x11-vendor-record ()
  (interactive)
  (push (vector (symbol-name last-command-event)
                (key-description (this-command-keys-vector)))
        x11-vendor-observations)
  (insert (format "%s\n" last-command-event)))

(defun x11-vendor-finish ()
  (interactive)
  (with-temp-file (getenv "NEOMACS_GUI_STATE_JSON")
    (insert (json-encode
             `((system_key_alist . ,(prin1-to-string system-key-alist))
               (observations . ,(vconcat (nreverse x11-vendor-observations)))))))
  (when (and (getenv "NEOMACS_GUI_FRAME_SNAPSHOT_JSON")
             (fboundp 'neomacs--write-frame-snapshot))
    (neomacs--write-frame-snapshot
     (getenv "NEOMACS_GUI_FRAME_SNAPSHOT_JSON") t 'json))
  (run-at-time 0.3 nil (lambda () (kill-emacs 0))))

(defun x11-vendor-publish-ready ()
  (cancel-timer x11-vendor-ready-timer)
  (redisplay t)
  (let* ((ready (getenv "NEOMACS_EXTENDED_KEYS_READY"))
         (temporary (concat ready ".tmp")))
    (with-temp-file temporary
      (insert (number-to-string (emacs-pid))))
    (rename-file temporary ready t)))

(switch-to-buffer (get-buffer-create "*x11-vendor-keysyms*"))
(modify-frame-parameters nil '((name . "extended-keysyms") (title . "extended-keysyms")))
(dolist (event '(remove DRemove hpReset SunProps XF86Assistant))
  (global-set-key (vector event) #'x11-vendor-record))
(global-set-key [C-S-f20] #'x11-vendor-finish)
(setq x11-vendor-ready-timer (run-with-timer 0.05 0.05 #'x11-vendor-publish-ready))
"#;

fn compare(backend: GuiBackend, scenario: KeyScenario) {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-extended-keysyms")
        .expect("create owned GUI scratch");
    std::fs::create_dir_all(&artifacts).unwrap();
    let fixture = match scenario {
        KeyScenario::Extended => root.join("crates/neomacs-gui-tests/fixtures/extended-keysyms.el"),
        KeyScenario::DeleteAndBackspace => {
            let probe = artifacts.join("delete-and-backspace.el");
            std::fs::write(&probe, DELETE_PROBE).expect("write Linux delete probe");
            probe
        }
        KeyScenario::X11VendorSystemKeyAlist => {
            let probe = artifacts.join("x11-vendor-system-key-alist.el");
            std::fs::write(&probe, X11_VENDOR_PROBE).expect("write X11 vendor probe");
            probe
        }
    };
    let oracle_root = neomacs_test_env::TestScratchDir::new("gui-extended-keysyms-gnu")
        .expect("create owned GNU key-event scratch");
    let oracle_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&oracle_root)
        .unwrap();
    if let Some(keymap_keys) = scenario.x11_keymap_keys() {
        install_x11_keymap(oracle_session.env(), &oracle_root, &keymap_keys).unwrap();
    }
    let oracle_state = oracle_root.join("state.json");
    let oracle_ready = oracle_root.join("ready");
    let input = inject_after_ready(
        GuiBackend::LinuxX11,
        oracle_session.env().to_vec(),
        oracle_ready.clone(),
        oracle_root.clone(),
        scenario.keys(),
    );
    let mut command = CommandSpec {
        program: neomacs_test_oracle::gnu::gnu_oracle().executable_path(),
        args: vec!["-Q".into(), "--load".into(), fixture.display().to_string()],
        env: vec![
            ("GDK_BACKEND".into(), "x11".into()),
            ("GSETTINGS_BACKEND".into(), "memory".into()),
            (
                "NEOMACS_GUI_STATE_JSON".into(),
                oracle_state.display().to_string(),
            ),
            (
                "NEOMACS_EXTENDED_KEYS_READY".into(),
                oracle_ready.display().to_string(),
            ),
        ],
    };
    command.env.extend(oracle_session.env().iter().cloned());
    let output = ProcessGuiCommandRunner.run(
        &command,
        &GuiArtifactSet::new(&oracle_root, GuiBackend::LinuxX11, scenario.name()),
        &GuiRunOptions::with_timeout(Duration::from_secs(45)),
    );
    input.join().unwrap().unwrap();
    let output = output.unwrap();
    assert!(!output.timed_out, "GNU: {output:#?}");
    assert_eq!(output.exit_code, Some(0), "GNU: {output:#?}");
    let expected: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&oracle_state).unwrap()).unwrap();
    match scenario {
        KeyScenario::Extended => assert_event_names(&expected),
        KeyScenario::DeleteAndBackspace => assert_eq!(
            expected["observations"],
            serde_json::json!([
                ["[delete]", "[deletechar]", "abd", 3, 1],
                ["[backspace]", "[127]", "acd", 2, 1],
                ["[delete]", "[deletechar]", "abd", 3, 1],
                ["[backspace]", "[127]", "acd", 2, 1],
                ["[delete]", "[127]", "acd", 2, 0],
                ["[backspace]", "[127]", "acd", 2, 0],
            ]),
            "GNU native keys must exercise startup and both explicit erase-mode settings"
        ),
        KeyScenario::X11VendorSystemKeyAlist => assert_eq!(
            expected,
            serde_json::json!({
                "system_key_alist": "((65280 . remove))",
                "observations": [
                    ["remove", "<remove>"],
                    ["hpReset", "<hpReset>"],
                    ["SunProps", "<SunProps>"],
                    ["XF86Assistant", "<XF86Assistant>"],
                ],
            }),
            "GNU X11 oracle must initialize system-key-alist and map DRemove to remove"
        ),
    }

    let session = match backend {
        GuiBackend::LinuxWayland => neomacs_infra::display::start_sway(
            &artifacts,
            "output * resolution 1000x800\nxwayland disable\nseat seat0 fallback true\n",
        ),
        _ => DisplayHarness::for_backend(backend).start_session(&artifacts),
    }
    .unwrap();
    // Sway starts with WLR_LIBINPUT_NO_DEVICES=1, so seat0 has no
    // WL_SEAT_CAPABILITY_KEYBOARD until a virtual keyboard attaches. Holding
    // one idle wtype device alive keeps the seat's keyboard capability present
    // before Neomacs connects so winit binds wl_keyboard once and receives
    // wl_keyboard.enter (`frame-focus-state` = t) before key injection begins.
    let _keyboard_holder = (backend == GuiBackend::LinuxWayland).then(|| {
        let program = std::env::var_os("NEOMACS_GUI_WTYPE").unwrap_or_else(|| "wtype".into());
        let mut cmd = Command::new(program);
        for (key, value) in session.env() {
            cmd.env(key, value);
        }
        OwnedChild(
            cmd.args(["-s", "120000"])
                .spawn()
                .expect("wtype is required to hold a Wayland virtual keyboard"),
        )
    });
    if backend == GuiBackend::LinuxX11
        && let Some(keymap_keys) = scenario.x11_keymap_keys()
    {
        install_x11_keymap(session.env(), &artifacts, &keymap_keys).unwrap();
    }
    let ready = artifacts.join("ready");
    let input = inject_after_ready(
        backend,
        session.env().to_vec(),
        ready.clone(),
        artifacts.clone(),
        scenario.keys(),
    );
    let binary = neomacs_test_env::neomacs_binary_path(&root);
    let mut plan = GuiTestPlan::new(
        backend,
        &root,
        &artifacts,
        GuiScenario::new(scenario.name(), fixture),
    )
    .with_program(binary)
    .with_env("NEOMACS_DEBUG_SURFACE_READBACK", "10000")
    .with_env("NEOMACS_EXTENDED_KEYS_READY", ready.to_string_lossy());
    if backend == GuiBackend::LinuxWayland {
        plan = plan.with_env("NEOMACS_EXTENDED_KEYS_WAIT_FOCUS", "1");
    }
    for (key, value) in session.env() {
        plan = plan.with_env(key.clone(), value.clone());
    }
    let result = plan.run_with(
        &mut ProcessGuiCommandRunner,
        GuiRunOptions::with_timeout(Duration::from_secs(45)),
    );
    input.join().unwrap().unwrap();
    let result = result.unwrap();
    assert!(!result.timed_out, "{result:#?}");
    assert_eq!(result.exit_code, Some(0), "{result:#?}");
    assert_eq!(result.status, GuiRunStatus::Passed, "{result:#?}");
    assert_eq!(result.gui_state, Some(expected));
    assert!(result.png_bytes.unwrap_or_default() > 0);
    assert!(result.frame_snapshot_json_bytes.unwrap_or_default() > 0);
}

fn assert_event_names(state: &serde_json::Value) {
    let names: Vec<_> = state["observations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event[0].as_str().unwrap())
        .collect();
    let mut expected: Vec<String> = (13..=35).map(|n| format!("f{n}")).collect();
    expected.extend(
        [
            "undo",
            "redo",
            "menu",
            "XF86Back",
            "XF86Forward",
            "XF86Copy",
            "XF86Cut",
            "XF86Paste",
            "XF86Assistant",
            "C-S-f20",
        ]
        .map(str::to_owned),
    );
    assert_eq!(
        names, expected,
        "native key events must execute every binding"
    );
}

fn inject_after_ready(
    backend: GuiBackend,
    env: Vec<(String, String)>,
    ready: PathBuf,
    artifacts: neomacs_test_env::TestScratchDir,
    keys: Vec<String>,
) -> thread::JoinHandle<Result<(), String>> {
    thread::spawn(move || {
        let deadline = neomacs_gui_tests::HangCap::new(Duration::from_secs(30));
        let pid = loop {
            if let Ok(pid) = std::fs::read_to_string(&ready)
                && let Ok(pid) = pid.trim().parse::<u32>()
            {
                break pid.to_string();
            }
            if deadline.is_expired() {
                return Err(format!("fixture did not become ready: {}", ready.display()));
            }
            thread::sleep(Duration::from_millis(20));
        };
        match backend {
            GuiBackend::LinuxX11 => {
                let window = loop {
                    if let Ok(output) = command(
                        &env,
                        &artifacts,
                        "xdotool",
                        &["search", "--onlyvisible", "--pid", &pid],
                    ) && let Some(window) = output.lines().next()
                    {
                        break window.to_owned();
                    }
                    if deadline.is_expired() {
                        return Err(format!(
                            "native X11 window for PID {pid} was not published; visible windows: {}",
                            visible_x11_windows(&env, &artifacts)
                        ));
                    }
                    thread::sleep(Duration::from_millis(20));
                };
                command(
                    &env,
                    &artifacts,
                    "xdotool",
                    &["windowfocus", "--sync", &window],
                )?;
                let mut args: Vec<&str> =
                    vec!["key", "--clearmodifiers", "--delay", "80", "Shift_L"];
                args.extend(keys.iter().map(String::as_str));
                args.push("ctrl+shift+F20");
                command(&env, &artifacts, "xdotool", &args)?;
            }
            GuiBackend::LinuxWayland => {
                // Both Lisp (`frame-focus-state` = t before `ready` was written)
                // and Sway's IPC tree must agree the editor owns keyboard focus
                // before `wtype` injects the first key.
                let runtime = env
                    .iter()
                    .find(|(key, _)| key == "XDG_RUNTIME_DIR")
                    .map(|(_, value)| value.as_str())
                    .ok_or_else(|| "private Wayland XDG_RUNTIME_DIR missing".to_owned())?;
                let _focused = crate::wayland_readiness::wait_for_focused_child(
                    Path::new(runtime),
                    &artifacts,
                );
                // Activate the virtual keyboard's modifier state before the
                // measured sequence. F13 is the first nonmodifier key, and
                // every measured key must dispatch exactly once.
                let mut args: Vec<&str> = vec!["-k", "Shift_L", "-s", "100"];
                for key in &keys {
                    args.extend(["-k", key.as_str(), "-s", "80"]);
                }
                args.extend([
                    "-M", "ctrl", "-M", "shift", "-k", "F20", "-m", "shift", "-m", "ctrl",
                ]);
                let program =
                    std::env::var_os("NEOMACS_GUI_WTYPE").unwrap_or_else(|| "wtype".into());
                command(&env, &artifacts, Path::new(&program), &args)?;
            }
            _ => unreachable!("Linux-only test backend"),
        }
        Ok(())
    })
}

fn native_keysyms() -> Vec<String> {
    let mut keys: Vec<String> = (13..=35).map(|n| format!("F{n}")).collect();
    keys.extend(
        [
            "Undo",
            "Redo",
            "Menu",
            "XF86Back",
            "XF86Forward",
            "XF86Copy",
            "XF86Cut",
            "XF86Paste",
            // 0x10081247, in the evdev block of `XF86keysym.h`.
            "XF86Assistant",
        ]
        .map(str::to_owned),
    );
    keys
}

fn install_x11_keymap(
    env: &[(String, String)],
    artifacts: &Path,
    keys: &[String],
) -> Result<(), String> {
    // Xvfb's default map puts F24 on a control-modified level. xdotool then
    // sends C-f24 to GNU, so give every tested keysym its own unmodified key.
    // Only the owned private X server is affected; retain real XKB/XTest input.
    let mut codes = String::new();
    let mut symbols = String::new();
    for (index, key) in keys.iter().enumerate() {
        codes.push_str(&format!("<K{index:03}> = {};\n", 100 + index));
        symbols.push_str(&format!(
            "key <K{index:03}> {{ type=\"ONE_LEVEL\", [ {key} ] }};\n"
        ));
    }
    let keymap = format!(
        "xkb_keymap {{
          xkb_keycodes \"extended\" {{ minimum=8; maximum=255; <CTRL>=37; <SHFT>=50; {codes} }};
          xkb_types \"extended\" {{ include \"complete\" }};
          xkb_compatibility \"extended\" {{ include \"complete\" }};
          xkb_symbols \"extended\" {{
            key <CTRL> {{ [ Control_L ] }}; modifier_map Control {{ <CTRL> }};
            key <SHFT> {{ [ Shift_L ] }}; modifier_map Shift {{ <SHFT> }};
            {symbols}
          }};
        }};"
    );
    let path = artifacts.join("extended-keysyms.xkb");
    std::fs::write(&path, keymap).map_err(|error| error.to_string())?;
    let display = env
        .iter()
        .find(|(key, _)| key == "DISPLAY")
        .ok_or("private DISPLAY missing")?;
    let program = std::env::var_os("NEOMACS_GUI_XKBCOMP").unwrap_or_else(|| "xkbcomp".into());
    command(
        env,
        artifacts,
        Path::new(&program),
        &["-w", "0", &path.to_string_lossy(), &display.1],
    )?;
    Ok(())
}

fn command(
    env: &[(String, String)],
    artifacts_dir: &Path,
    program: impl AsRef<Path>,
    args: &[&str],
) -> Result<String, String> {
    let spec = CommandSpec {
        program: program.as_ref().to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        env: env.to_vec(),
    };
    let artifacts = GuiArtifactSet::new(
        artifacts_dir.join("input-tools"),
        GuiBackend::LinuxX11,
        "input",
    );
    let output = ProcessGuiCommandRunner
        .run(
            &spec,
            &artifacts,
            &GuiRunOptions::with_timeout(Duration::from_secs(25)),
        )
        .map_err(|error| format!("{} {args:?}: {error}", program.as_ref().display()))?;
    if output.timed_out || output.exit_code != Some(0) {
        return Err(format!(
            "{} {args:?}: timed_out={}, exit={:?}, stderr={}",
            program.as_ref().display(),
            output.timed_out,
            output.exit_code,
            output.stderr
        ));
    }
    Ok(output.stdout)
}

fn visible_x11_windows(env: &[(String, String)], artifacts: &Path) -> String {
    command(
        env,
        artifacts,
        "xdotool",
        &[
            "search",
            "--onlyvisible",
            "--name",
            ".*",
            "getwindowname",
            "%@",
        ],
    )
    .unwrap_or_else(|error| error)
}
