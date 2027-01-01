//! Typing below a newline that comes from an overlay or `display' string,
//! against GNU Emacs 31.1 (`macos-ns`).
//!
//! Each edit is a separate redisplay, so it takes the incremental path (GNU
//! `try_window_id`, `src/xdisp.c`). The string must be drawn once, and the text
//! after it must stay on its row.
#![cfg(target_os = "macos")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner, TestScratchDir,
};
use std::{fs, path::Path, time::Duration};

/// One line for each case: its name and the row of the end of the text, before
/// the first edit and after each of five insertions.
const PROBE_EL: &str = r#";;; -*- lexical-binding: t -*-
(setq inhibit-startup-screen t
      initial-scratch-message nil)
(blink-cursor-mode -1)

(defvar probe-cases
  ;; Text, string position, property, string.
  '((after-string "Draft" 1 after-string "\n")
    (before-string "Draft" 1 before-string "\n")
    (two-newlines "Draft" 1 after-string "\n\n")
    (text-and-newline "Draft" 1 after-string "abc\n")
    (later-line "one\nDraft" 5 after-string "\n")
    (inside-line "Draft" 3 after-string "\n")
    (display-string "one\n.Draft" 5 display "a\nb")))

(defun probe-end-row ()
  (redisplay t)
  (/ (cdr (posn-x-y (posn-at-point (point-max)))) (frame-char-height)))

(defun probe-case (text position property string)
  (switch-to-buffer (generate-new-buffer "probe"))
  (insert text)
  (if (eq property 'display)
      (put-text-property position (1+ position) property string)
    (overlay-put (make-overlay position position) property string))
  (goto-char (point-max))
  (let ((rows (list (probe-end-row))))
    (dotimes (_ 5)
      (insert "x")
      (push (probe-end-row) rows))
    (nreverse rows)))

(run-at-time
 0.5 nil
 (lambda ()
   (let (results)
     (dolist (case probe-cases)
       (push (format "%s %S\n" (car case)
                     (condition-case err (apply #'probe-case (cdr case))
                       (error (list 'signal err))))
             results))
     (with-temp-file (getenv "NEOMACS_STRING_NEWLINE_RESULT")
       (apply #'insert (nreverse results))
       (insert "END\n")))
   (kill-emacs 0)))
"#;

fn observe(root: &Path, binary: &Path, name: &str) -> String {
    let dir = TestScratchDir::new(name).expect("create owned scratch");
    let script = dir.join("probe.el");
    let result_path = dir.join("result.txt");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    fs::write(&script, PROBE_EL).expect("write the probe");
    let result = GuiTestPlan::new(
        GuiBackend::Macos,
        root,
        &dir,
        GuiScenario::new("macos-string-newline-edit", &script),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        script.display().to_string(),
    ])
    .with_env(
        "NEOMACS_STRING_NEWLINE_RESULT",
        result_path.to_string_lossy().into_owned(),
    )
    .run_with(
        &mut ProcessGuiCommandRunner,
        GuiRunOptions::with_timeout(Duration::from_secs(30)),
    )
    .unwrap();
    assert!(
        !result.timed_out && result.exit_code == Some(0),
        "editor did not exit cleanly: {result:#?}"
    );
    let raw = fs::read_to_string(&result_path).unwrap_or_default();
    assert!(raw.ends_with("END\n"), "{result:#?}\noutput:\n{raw}");
    raw
}

#[test]
fn macos_text_below_a_string_newline_keeps_its_row_while_typing_like_gnu() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let gnu = observe(
        &root,
        &oracle.executable_path(),
        "macos-string-newline-edit-gnu",
    );
    let neo = observe(
        &root,
        &neomacs_test_env::neomacs_binary_path(&root),
        "macos-string-newline-edit-neo",
    );
    assert!(
        !gnu.contains("(signal ") && !neo.contains("(signal "),
        "probe cases must not signal:\nGNU:\n{gnu}\nNeomacs:\n{neo}"
    );
    let expected = concat!(
        "after-string (1 1 1 1 1 1)\n",
        "before-string (1 1 1 1 1 1)\n",
        "two-newlines (2 2 2 2 2 2)\n",
        "text-and-newline (1 1 1 1 1 1)\n",
        "later-line (2 2 2 2 2 2)\n",
        "inside-line (1 1 1 1 1 1)\n",
        "display-string (2 2 2 2 2 2)\n",
        "END\n",
    );
    assert_eq!(gnu, expected, "GNU oracle output mismatch");
    assert_eq!(neo, gnu);
}
