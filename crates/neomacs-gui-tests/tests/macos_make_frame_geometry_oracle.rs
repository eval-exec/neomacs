//! The size and the position that `make-frame` gives a window, against GNU
//! Emacs 31.1 (`macos-ns`, `src/frame.c:6708`).
#![cfg(target_os = "macos")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner, TestScratchDir,
};
use std::{fs, path::Path, time::Duration};

const PROBE_EL: &str = r##";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t initial-scratch-message nil)
(defvar mac-out nil)
(defun mac-say (tag &rest values) (push (format "%s %S" tag values) mac-out))
(defun mac-finish (code)
  (with-temp-file (getenv "NEOMACS_MAC_RESULT")
    (dolist (l (nreverse mac-out)) (insert l "\n"))
    (when (zerop code) (insert "MAC-PASS\n")))
  (kill-emacs code))
;; Run each step in its own command-loop turn; abort immediately on any error.
(defun mac-steps (steps)
  (condition-case err
      (progn
        (funcall (car steps))
        (if (cdr steps)
            (run-at-time 0.4 nil #'mac-steps (cdr steps))
          (mac-finish 0)))
    (error
     (mac-say "error" err)
     (mac-finish 1))))
(defvar frames nil)
(defun mac-show (tag)
  (dolist (f (reverse frames))
    (mac-say (format "%s %s" tag (frame-parameter f 'name))
             (and (frame-parameter f 'mac-placed) (frame-position f))
             (list (frame-text-width f) (frame-text-height f))
             (list (frame-parameter f 'width) (frame-parameter f 'height)))))
(defun mac-frame (name &rest parameters)
  (push (make-frame `((name . ,name) ,@parameters)) frames))
(tool-bar-mode -1)
(run-at-time 0.8 nil #'mac-steps
 (list
  (lambda ()
    (mac-frame "placed" '(mac-placed . t) '(left . 300) '(top . 200) '(width . 40) '(height . 10))
    (mac-frame "size" '(width . 50) '(height . 12))
    (mac-frame "pixels" '(width . (text-pixels . 300)) '(height . (text-pixels . 200)))
    (mac-frame "fringes" '(width . 40) '(height . 10) '(left-fringe . 0) '(right-fringe . 0)
               '(vertical-scroll-bars . nil))
    (mac-frame "border" '(width . 40) '(height . 10) '(internal-border-width . 7)))
  (lambda () (mac-show "settled") (set-frame-size (car frames) 30 8))
  (lambda () (mac-show "resized"))))
"##;

fn observe(root: &Path, name: &str, binary: &Path) -> String {
    let artifacts = TestScratchDir::new(name).expect("create owned scratch");
    let script = artifacts.join("probe.el");
    let result_path = artifacts.join("result.txt");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    fs::write(&script, PROBE_EL).expect("write probe");
    let plan = GuiTestPlan::new(
        GuiBackend::Macos,
        root,
        &artifacts,
        GuiScenario::new("macos-make-frame-geometry", &script),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        script.display().to_string(),
    ])
    .with_env(
        "NEOMACS_MAC_RESULT",
        result_path.to_string_lossy().into_owned(),
    );
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(45)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{} output:\n{output}\nstderr:\n{stderr}", binary.display());
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(
        !output.lines().any(|line| line.starts_with("error ")),
        "{context}"
    );
    assert!(output.contains("MAC-PASS"), "{context}");
    for phase in ["settled", "resized"] {
        for frame in ["placed", "size", "pixels", "fringes", "border"] {
            let tag = format!("{phase} {frame} ");
            assert!(output.contains(&tag), "missing {tag} in {context}");
        }
    }
    output
}

#[test]
fn macos_make_frame_geometry_matches_gnu() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let gnu = observe(
        &root,
        "macos-make-frame-geometry-gnu",
        &oracle.executable_path(),
    );
    let neo = observe(
        &root,
        "macos-make-frame-geometry-neo",
        &neomacs_test_env::neomacs_binary_path(&root),
    );
    assert_eq!(neo, gnu);
}
