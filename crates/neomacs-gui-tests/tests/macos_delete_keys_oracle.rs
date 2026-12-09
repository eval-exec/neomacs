#![cfg(target_os = "macos")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner, TestScratchDir,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const DRIVER: &str = include_str!("fixtures/macos-delete-keys/driver.m");
const KEY_PROBE: &str = include_str!("fixtures/macos-delete-keys/probe.el");
const POLICY_PROBE: &str = r#";;; -*- lexical-binding: t; -*-
(defun mac-delete-snapshot ()
  (erase-buffer)
  (insert "abcd")
  (goto-char 3)
  (execute-kbd-macro [kp-delete])
  (list (terminal-parameter nil 'normal-erase-is-backspace)
        (lookup-key local-function-key-map [kp-delete])
        (point) (buffer-string)))

(defun mac-delete-policy-probe ()
  (switch-to-buffer (get-buffer-create "mac-delete-policy"))
  (let ((initial (mac-delete-snapshot))
        (normal-erase-is-backspace nil))
    (set-terminal-parameter nil 'normal-erase-is-backspace nil)
    (normal-erase-is-backspace-setup-frame)
    (let ((result (list initial (mac-delete-snapshot))))
      (with-temp-file (getenv "ISSUE961_RESULT")
        (prin1 result (current-buffer)))))
  (kill-emacs 0))

(run-at-time 0.25 nil #'mac-delete-policy-probe)
"#;

fn editors(root: &Path) -> [(&'static str, PathBuf); 2] {
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned macos-ns GNU Emacs"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    [("gnu", oracle.executable_path()), ("neo", neo)]
}

fn run_probe(
    root: &Path,
    scratch: &TestScratchDir,
    binary: &Path,
    label: &str,
    probe: &str,
    environment: &[(&str, &str)],
) -> String {
    let output = scratch.join(format!("{label}.result"));
    let script = scratch.join(format!("{label}.el"));
    fs::write(&script, probe).expect("write macOS delete key probe");
    let mut plan = GuiTestPlan::new(
        GuiBackend::Macos,
        root,
        scratch,
        GuiScenario::new(label, &script),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_owned(),
        "-l".to_owned(),
        script.display().to_string(),
    ])
    .with_env("ISSUE961_RESULT", output.display().to_string());
    for (name, value) in environment {
        plan = plan.with_env(*name, (*value).to_owned());
    }
    let outcome = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(20)),
        )
        .expect("launch macOS delete key probe");
    let stderr = fs::read_to_string(&outcome.artifacts.stderr).unwrap_or_default();
    assert_eq!(outcome.exit_code, Some(0), "{label} {outcome:#?}\n{stderr}");
    fs::read_to_string(output)
        .unwrap_or_else(|error| panic!("{label} did not write its result: {error}\n{stderr}"))
        .trim()
        .to_owned()
}

#[test]
fn macos_appkit_forward_delete_uses_keypad_identity() {
    let root = neomacs_infra::workspace_root();
    let scratch = TestScratchDir::new("macos-delete-raw").expect("create owned scratch");
    let source = scratch.join("driver.m");
    let driver = scratch.join("driver.dylib");
    fs::write(&source, DRIVER).expect("write AppKit key driver");
    assert!(
        Command::new("xcrun")
            .args([
                "clang",
                "-fobjc-arc",
                "-fblocks",
                "-dynamiclib",
                "-framework",
                "AppKit"
            ])
            .arg(&source)
            .arg("-o")
            .arg(&driver)
            .status()
            .expect("compile AppKit key driver")
            .success()
    );
    assert!(
        Command::new("codesign")
            .args(["--force", "--sign", "-"])
            .arg(&driver)
            .status()
            .expect("sign AppKit key driver")
            .success()
    );

    // NSEventModifierFlags values used by the synthetic AppKit driver.
    const SHIFT: u32 = 1 << 17;
    const CONTROL: u32 = 1 << 18;
    const NUMERIC_PAD: u32 = 1 << 21;
    const FUNCTION: u32 = 1 << 23;

    enum Expected {
        BackwardDelete(&'static str),
        Event(&'static str),
    }
    use Expected::{BackwardDelete, Event};

    for (editor, binary) in editors(&root) {
        for (case, scan, character, unmodified, modifiers, expected) in [
            (
                "backspace",
                "0x33",
                "0x7f",
                None,
                0,
                BackwardDelete("backspace"),
            ),
            (
                "extended-delete",
                "0x75",
                "0xf728",
                None,
                FUNCTION,
                BackwardDelete("kp-delete"),
            ),
            (
                "fn-backspace",
                "0x33",
                "0xf728",
                None,
                FUNCTION,
                BackwardDelete("kp-delete"),
            ),
            (
                "numpad-one",
                "0x53",
                "0x31",
                None,
                NUMERIC_PAD,
                Event("kp-1"),
            ),
            (
                "numpad-one-empty",
                "0x53",
                "",
                None,
                NUMERIC_PAD,
                Event("kp-1"),
            ),
            (
                "numpad-enter",
                "0x4c",
                "0x03",
                None,
                NUMERIC_PAD,
                Event("kp-enter"),
            ),
            ("fn-left", "0x7b", "0xf729", None, FUNCTION, Event("home")),
            ("help", "0x72", "0xf746", None, FUNCTION, Event("help")),
            ("f1", "0x7a", "0xf704", None, FUNCTION, Event("f1")),
            (
                "shift-fn-backspace",
                "0x33",
                "0xf728",
                None,
                FUNCTION | SHIFT,
                Event("S-kp-delete"),
            ),
            (
                "control-fn-backspace",
                "0x33",
                "0xf728",
                None,
                FUNCTION | CONTROL,
                Event("C-kp-delete"),
            ),
            // AppKit's modified characters contain TAB for Control-I. The
            // unmodified string is "i", and this is a chord on a letter.
            (
                "control-i",
                "0x22",
                "0x09",
                Some("0x69"),
                CONTROL,
                Event("9"),
            ),
        ] {
            let label = format!("{editor}-{case}");
            let ready = scratch.join(format!("{label}.ready"));
            let modifiers = modifiers.to_string();
            let mut environment = vec![
                (
                    "DYLD_INSERT_LIBRARIES",
                    driver.to_str().expect("driver path"),
                ),
                ("ISSUE961_READY", ready.to_str().expect("ready path")),
                ("ISSUE961_KEYCODE", scan),
                ("ISSUE961_CHARACTER", character),
                ("ISSUE961_MODIFIERS", modifiers.as_str()),
            ];
            if let Some(unmodified) = unmodified {
                environment.push(("ISSUE961_UNMODIFIED_CHARACTER", unmodified));
            }
            let expected = match expected {
                // Test raw AppKit identity with forward erase explicitly disabled.
                BackwardDelete(raw) => {
                    format!(r#"(2 "acd" ((delete-backward-char [127] [{raw}] 127 2 "acd")))"#)
                }
                // Read the native event directly to avoid default bindings.
                Event(raw) => {
                    environment.push(("ISSUE961_READ_EVENT", "1"));
                    raw.to_owned()
                }
            };
            let output = run_probe(&root, &scratch, &binary, &label, KEY_PROBE, &environment);
            assert_eq!(output, expected, "{label}");
        }
    }
}

#[test]
fn macos_delete_defaults_forward_and_respects_explicit_backward_policy() {
    let root = neomacs_infra::workspace_root();
    let scratch = TestScratchDir::new("macos-delete-policy").expect("create owned scratch");
    for (editor, binary) in editors(&root) {
        let output = run_probe(&root, &scratch, &binary, editor, POLICY_PROBE, &[]);
        assert_eq!(
            output, r#"((1 [deletechar] 3 "abd") (0 [127] 2 "acd"))"#,
            "{editor}"
        );
    }
}
