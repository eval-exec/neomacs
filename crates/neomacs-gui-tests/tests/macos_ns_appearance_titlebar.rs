//! macOS live GUI test for `ns-appearance` and `ns-transparent-titlebar`.
//!
//! Exercises live AppKit `NSWindow` appearance and titlebar transparency updates
//! via `modify-frame-parameters`, `set-frame-parameter`, `make-frame` explicit
//! parameters, and `default-frame-alist`, verifying both Lisp parameter state
//! and `frame-geometry` / `frame-edges` invariants (including non-zero native
//! `title-bar-size` when `ns-transparent-titlebar` is `nil`).
#![cfg(target_os = "macos")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const PROBE_EL: &str = r#";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t
      initial-scratch-message nil)
(defvar mac-app-log nil)

(defun mac-app-snap (tag f)
  (let* ((g (frame-geometry f))
         (outer (frame-edges f 'outer-edges))
         (native (frame-edges f 'native-edges))
         (title-h (cdr (cdr (assq 'title-bar-size g))))
         (app (frame-parameter f 'ns-appearance))
         (trans (frame-parameter f 'ns-transparent-titlebar)))
    (push (format "SNAP %s %s %s %d %d %d %d %d %d"
                  tag
                  (if (symbolp app) (symbol-name app) (format "%S" app))
                  (if trans "t" "nil")
                  title-h
                  (frame-outer-height f)
                  (frame-native-height f)
                  (nth 1 outer)
                  (nth 1 native)
                  (if (eq app 'dark) 1 0))
          mac-app-log)))

(defun mac-app-run ()
  (condition-case err
      (let ((f (selected-frame)))
        (set-frame-position f 160 120)
        (sit-for 0.3)
        (mac-app-snap "initial" f)

        (modify-frame-parameters f '((ns-appearance . dark)
                                     (ns-transparent-titlebar . t)))
        (sit-for 0.3)
        (mac-app-snap "dark-transparent" f)

        (modify-frame-parameters f '((ns-appearance . light)
                                     (ns-transparent-titlebar . nil)))
        (sit-for 0.3)
        (mac-app-snap "light-opaque" f)

        (set-frame-parameter f 'ns-appearance (make-symbol "dark"))
        (sit-for 0.2)
        (mac-app-snap "uninterned-dark" f)

        (modify-frame-parameters f '((ns-appearance . nil)
                                     (ns-transparent-titlebar . t)))
        (sit-for 0.3)
        (mac-app-snap "reset-system" f)

        (let ((explicit-f (make-frame '((ns-appearance . dark)
                                        (ns-transparent-titlebar . nil)
                                        (width . 50)
                                        (height . 18)))))
          (sit-for 0.3)
          (mac-app-snap "explicit-frame" explicit-f)
          (delete-frame explicit-f))

        (let* ((default-frame-alist (append '((ns-appearance . light)
                                              (ns-transparent-titlebar . nil))
                                            default-frame-alist))
               (default-f (make-frame '((width . 50) (height . 18)))))
          (sit-for 0.3)
          (mac-app-snap "default-alist-frame" default-f)
          (delete-frame default-f))

        (with-temp-file (getenv "NEOMACS_MAC_APP_RESULT")
          (dolist (line (nreverse mac-app-log))
            (insert line "\n"))
          (insert "MAC-APP-PASS\n")))
    (error
     (with-temp-file (getenv "NEOMACS_MAC_APP_RESULT")
       (insert (format "ERR %S\n" err)))))
  (kill-emacs 0))

(run-at-time 0.5 nil #'mac-app-run)
"#;

#[derive(Debug)]
struct AppSnap {
    tag: String,
    appearance: String,
    transparent: bool,
    title_h: i64,
    outer_h: i64,
    native_h: i64,
    outer_top: i64,
    native_top: i64,
    eq_dark: bool,
}

fn parse(output: &str) -> Vec<AppSnap> {
    output
        .lines()
        .filter_map(|line| line.strip_prefix("SNAP "))
        .map(|record| {
            let f: Vec<&str> = record.split_whitespace().collect();
            assert_eq!(f.len(), 9, "malformed SNAP record: {record}");
            let n = |idx: usize| f[idx].parse::<i64>().expect("integer field");
            AppSnap {
                tag: f[0].to_owned(),
                appearance: f[1].to_owned(),
                transparent: f[2] == "t",
                title_h: n(3),
                outer_h: n(4),
                native_h: n(5),
                outer_top: n(6),
                native_top: n(7),
                eq_dark: n(8) == 1,
            }
        })
        .collect()
}

fn neo_binary(root: &Path) -> PathBuf {
    let resolved = neomacs_test_env::resolve_neomacs_binary(root);
    if resolved.source() == neomacs_test_env::NeomacsBinarySource::EnvOverride {
        return resolved.into_path_buf();
    }
    if let Some(target_dir) = std::env::var_os("CARGO_TARGET_DIR") {
        let candidate = PathBuf::from(target_dir)
            .join("release")
            .join(neomacs_test_env::NEOMACS_EXE_NAME);
        if candidate.exists() {
            return candidate;
        }
    }
    resolved.into_path_buf()
}

#[test]
fn macos_ns_appearance_and_transparent_titlebar_live_gui() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_gui_tests::TestScratchDir::new("macos-ns-appearance-neo")
        .expect("create owned Neo scratch");
    let script = artifacts.join("ns-appearance-probe.el");
    let result_path = artifacts.join("result.txt");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    fs::write(&script, PROBE_EL).expect("write macOS ns-appearance probe");

    let binary = neo_binary(&root);
    let plan = GuiTestPlan::new(
        GuiBackend::Macos,
        &root,
        &artifacts,
        GuiScenario::new("macos-ns-appearance-titlebar", &script),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        script.display().to_string(),
    ])
    .with_env(
        "NEOMACS_MAC_APP_RESULT",
        result_path.to_string_lossy().into_owned(),
    );

    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(20)),
        )
        .expect("run macOS ns-appearance GUI scenario");
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let raw = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{result:#?}\noutput:\n{raw}\nstderr:\n{stderr}");
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(raw.contains("MAC-APP-PASS"), "{context}");

    let snaps = parse(&raw);
    assert_eq!(snaps.len(), 7, "{context}");

    // Dark + transparent titlebar
    let dark_trans = &snaps[1];
    assert_eq!(dark_trans.tag, "dark-transparent");
    assert_eq!(dark_trans.appearance, "dark");
    assert!(dark_trans.transparent);
    assert!(dark_trans.eq_dark);
    assert!(dark_trans.title_h > 0, "expected titlebar height:\n{raw}");
    assert!(dark_trans.outer_h > dark_trans.native_h, "{raw}");

    // Light + opaque titlebar: native title-bar-size must remain positive
    // even though GPU content insets are zero.
    let light_opaque = &snaps[2];
    assert_eq!(light_opaque.tag, "light-opaque");
    assert_eq!(light_opaque.appearance, "light");
    assert!(!light_opaque.transparent);
    assert!(
        light_opaque.title_h > 0,
        "opaque titlebar must still report positive title-bar-size:\n{raw}"
    );
    assert!(light_opaque.outer_h > light_opaque.native_h, "{raw}");
    assert!(light_opaque.native_top >= light_opaque.outer_top, "{raw}");

    // Uninterned (make-symbol "dark") is not `eq` to interned `dark`.
    let uninterned = &snaps[3];
    assert_eq!(uninterned.tag, "uninterned-dark");
    assert!(!uninterned.eq_dark);

    // Explicit make-frame parameters
    let explicit_f = &snaps[5];
    assert_eq!(explicit_f.tag, "explicit-frame");
    assert_eq!(explicit_f.appearance, "dark");
    assert!(!explicit_f.transparent);
    assert!(explicit_f.title_h > 0, "{raw}");

    // default-frame-alist parameters
    let default_f = &snaps[6];
    assert_eq!(default_f.tag, "default-alist-frame");
    assert_eq!(default_f.appearance, "light");
    assert!(!default_f.transparent);
    assert!(default_f.title_h > 0, "{raw}");
}
