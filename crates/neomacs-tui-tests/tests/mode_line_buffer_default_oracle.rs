#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
#![cfg(unix)]
//! GH #954: `format-mode-line` with omitted `BUFFER` defaults to `WINDOW`'s
//! buffer (where `WINDOW` defaults to the selected window), matching GNU
//! Emacs 31.1 `src/xdisp.c:29029-29078` (`Fformat_mode_line`).
//!
//! Batch GNU returns `""` for `format-mode-line` (`xdisp.c:29040`), so both
//! editors run interactively (`-nw -Q`) on a PTY and write their observed
//! results to a file for exact comparison.

use neomacs_tui_tests::{TuiLaunch, TuiProcessOutcome, TuiSession, TuiTerminalConfig};
use std::path::PathBuf;
use std::time::Duration;

const PROBE_EL: &str = r##";;; -*- lexical-binding: t -*-
(let ((out (getenv "NEOMACS_FML_BUFFER_DEFAULT_OUT")))
  (with-current-buffer "*scratch*"
    (erase-buffer)
    (insert "alpha\nbeta\ngamma\n")
    (goto-char 9))
  (let* ((buf (window-buffer (selected-window)))
         (repro
          (with-current-buffer (window-buffer (minibuffer-window))
            (list :current (buffer-name)
                  :selected (buffer-name buf)
                  :implicit-b (substring-no-properties (format-mode-line "%b"))
                  :implicit-lc (substring-no-properties (format-mode-line "%l:%c"))
                  :implicit-eval
                  (substring-no-properties
                   (format-mode-line
                    '(:eval (format "%s:%d" (buffer-name) (point)))))
                  :explicit-buf
                  (substring-no-properties
                   (format-mode-line
                    '("%b " (:eval (format "%s:%d" (buffer-name) (point))))
                    nil nil (current-buffer)))
                  :after (buffer-name))))
         (temp
          (with-temp-buffer
            (insert "line1\nline2\n")
            (goto-char 8)
            (list :implicit-b (substring-no-properties (format-mode-line "%b"))
                  :implicit-lc (substring-no-properties (format-mode-line "%l:%c"))
                  :implicit-eval
                  (substring-no-properties
                   (format-mode-line
                    '(:eval (format "%s:%d" (buffer-name) (point)))))
                  :explicit-b
                  (substring-no-properties
                   (format-mode-line "%b" nil nil (current-buffer)))
                  :explicit-lc
                  (substring-no-properties
                   (format-mode-line "%l:%c" nil nil (current-buffer)))
                  :explicit-eval
                  (substring-no-properties
                   (format-mode-line
                    '(:eval (format "%s:%d" (buffer-name) (point)))
                    nil nil (current-buffer))))))
         (b2 (get-buffer-create "*gh954-b2*"))
         (b3 (get-buffer-create "*gh954-b3*"))
         (w1 (selected-window))
         (w2 (split-window-below)))
    (with-current-buffer b2
      (erase-buffer)
      (insert "1111\n2222\n3333\n")
      (goto-char 1))
    (set-window-buffer w2 b2)
    (set-window-point w2 8)
    (with-current-buffer b2 (goto-char 1))
    (let ((non-selected
           (with-current-buffer b3
             (list :w2-b (substring-no-properties (format-mode-line "%b" nil w2))
                   :w2-lc (substring-no-properties (format-mode-line "%l:%c" nil w2))
                   :w2-eval
                   (substring-no-properties
                    (format-mode-line
                     '(:eval (format "%s:%d" (buffer-name) (point)))
                     nil w2))
                   :cur-after (buffer-name)
                   :sel-after (eq (selected-window) w1)
                   :w2-pt-after (window-point w2)))))
      (with-temp-file out
        (prin1 (list :repro repro :temp temp :non-selected non-selected)
               (current-buffer))
        (terpri (current-buffer))))))
(kill-emacs 0)
"##;

fn run_probe(name: &str, program: PathBuf, gnu: bool) -> String {
    let home = neomacs_tui_tests::TuiTempDirectory::new("neomacs-gh954-fml-");
    let script = home.path().join("gh954-probe.el");
    let out = home.path().join("gh954-out.sexp");
    std::fs::write(&script, PROBE_EL).expect("write gh954 format-mode-line probe");
    let mut launch = TuiLaunch::new(program.as_os_str()).arg("-nw").arg("-Q");
    if gnu {
        launch = launch
            .arg("-no-comp-spawn")
            .arg("--eval=(progn(set'native-comp-jit-compilation())(set'native-comp-async-report-warnings-errors'silent))");
    }
    launch = launch
        .arg("-l")
        .arg(&script)
        .env("HOME", home.path())
        .env("TMPDIR", home.path())
        .env("NEOMACS_FML_BUFFER_DEFAULT_OUT", &out);
    let mut session = TuiSession::spawn_launch_on_terminal(
        launch,
        name,
        TuiTerminalConfig::new("xterm-256color", 40, 120),
    );
    assert_eq!(
        session.run_to_completion(Duration::from_secs(30)),
        TuiProcessOutcome::Exited,
        "{name} format-mode-line probe did not exit cleanly"
    );
    std::fs::read_to_string(&out)
        .unwrap_or_else(|err| panic!("{name} did not write {}: {err}", out.display()))
        .trim()
        .to_owned()
}

#[test]
fn format_mode_line_omitted_buffer_defaults_to_window_buffer_like_gnu() {
    let gnu = run_probe("GNU", neomacs_tui_tests::oracle::gnu_oracle_program(), true);
    let program = neomacs_tui_tests::neomacs_binary();
    assert!(
        program.exists(),
        "Neomacs binary missing: {}",
        program.display()
    );
    let neo = run_probe("Neomacs", program, false);
    assert_eq!(
        neo, gnu,
        "format-mode-line omitted BUFFER must match live GNU 31.1"
    );
}
