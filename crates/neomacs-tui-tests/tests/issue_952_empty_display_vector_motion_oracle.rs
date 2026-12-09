#![cfg(unix)]
//! Issue #952: Motion and position lookup across lines beginning with a
//! character mapped to an empty display-table vector `[]` (such as `\r` under
//! `dk-remove-dos-eol`) or a `zero-width` glyphless entry.
//!
//! GNU Emacs 31.1 (`a360712c9d272d950d8d8255ef74570f7e90b7d9`) source contracts:
//! - `src/xdisp.c:25875` (`display_line`): sets `row->start = it->start` at row
//!   start before `get_next_display_element` skips zero-glyph characters.
//! - `src/xdisp.c:8488-8522` (`get_next_display_element`): skips empty display
//!   vectors (`v->header.size == 0`) and `zero-width` glyphless entries via
//!   `set_iterator_to_next (it, false); goto get_next;`.
//! - `src/indent.c:2378-2561` (`Fvertical_motion`): without a goal column lands
//!   on the target row's `row->start` (the leading `\r`), and with a goal
//!   column runs `move_it_in_display_line(..., MOVE_TO_X)` which skips the
//!   empty display vector to the first visible glyph / newline on that row.

use neomacs_tui_tests::{TuiLaunch, TuiSession, TuiTempDirectory, TuiTerminalConfig};
use std::{path::PathBuf, time::Duration};

/// Exact 86-byte fixture from GitHub issue #952 (`test.txt`).
const ISSUE_952_FIXTURE: &[u8] = concat!(
    "#include <stdlib.h>\r\n",
    "#include <stdio.h>\n",
    "other contents...\r\n",
    "123jkkk\n",
    "8\r12\r\n",
    "\r\n",
    "kkjk\n",
    "34\n",
    "\r ?",
)
.as_bytes();

fn run_motion_probe(binary: PathBuf, elisp_body: &str, cols: u16, rows: u16) -> String {
    let directory = TuiTempDirectory::new("issue-952-motion-");
    let fixture = directory.path().join("test.txt");
    let init = directory.path().join("init.el");
    let out = directory.path().join("out.txt");
    std::fs::write(&fixture, ISSUE_952_FIXTURE).expect("write fixture");

    let elisp = format!(
        r#";; -*- lexical-binding: t; -*-
(require 'cl-lib)
(defun issue-952-run ()
  (menu-bar-mode -1)
  (let ((fixture-path "{fixture_path}")
        (out-path "{out_path}"))
    (ignore fixture-path)
    {elisp_body})
  (message "ISSUE952-READY"))
(add-hook 'window-setup-hook #'issue-952-run)
"#,
        fixture_path = fixture.display(),
        out_path = out.display(),
    );
    std::fs::write(&init, elisp).expect("write init.el");

    let launch = TuiLaunch::new(binary.as_os_str())
        .arg("-nw")
        .arg("-Q")
        .arg("--load")
        .arg(&init)
        .env("HOME", directory.path());
    let mut session = TuiSession::spawn_launch_on_terminal(
        launch,
        "ISSUE952-READY",
        TuiTerminalConfig::new("xterm-256color", rows, cols),
    );
    session.read_until_screen(Duration::from_secs(15), |_lines, screen| {
        screen.contents().contains("ISSUE952-READY")
    });
    session.send_key("C-x");
    session.send_key("C-c");
    let _ = session.run_to_completion(Duration::from_secs(5));
    std::fs::read_to_string(&out).expect("read out.txt")
}

#[test]
fn empty_display_vector_dos_eol_motion_and_previous_line_match_gnu() {
    assert_eq!(ISSUE_952_FIXTURE.len(), 86);
    let body = r#"
    (find-file fixture-path)
    (setq buffer-display-table (make-display-table))
    (aset buffer-display-table ?\^M [])
    (visual-line-mode 1)
    (display-line-numbers-mode 1)
    (setq line-move-visual t)
    (redisplay t)
    (let ((lines nil))
      ;; 1. Every position 1..=87: vertical-motion 0, -1, +1, (0 . -1), (0 . +1), (5 . -1).
      (cl-loop for p from 1 to (point-max) do
        (goto-char p)
        (let* ((vm0 (condition-case e (list (vertical-motion 0) (point)) (error (list 'ERR e (point)))))
               (vm-1 (progn (goto-char p) (condition-case e (list (vertical-motion -1) (point)) (error (list 'ERR e (point))))))
               (vm+1 (progn (goto-char p) (condition-case e (list (vertical-motion 1) (point)) (error (list 'ERR e (point))))))
               (vm0-1 (progn (goto-char p) (condition-case e (list (vertical-motion '(0 . -1)) (point)) (error (list 'ERR e (point))))))
               (vm0+1 (progn (goto-char p) (condition-case e (list (vertical-motion '(0 . 1)) (point)) (error (list 'ERR e (point))))))
               (vm5-1 (progn (goto-char p) (condition-case e (list (vertical-motion '(5 . -1)) (point)) (error (list 'ERR e (point))))))
               (pvis-row (cdr-safe (posn-col-row (posn-at-point p)))))
          (push (format "P%02d row=%S vm0=%S vm-1=%S vm+1=%S vm0-1=%S vm0+1=%S vm5-1=%S"
                        p pvis-row vm0 vm-1 vm+1 vm0-1 vm0+1 vm5-1)
                lines)))
      ;; 2. Consecutive previous-line from line 9 BOL (84, like evil `G`) and from EOB (87),
      ;;    plus consecutive next-line from line 1 (1).
      (dolist (case-spec (list (list "PREV-84" 84 'previous-line)
                               (list "PREV-87" (point-max) 'previous-line)
                               (list "NEXT-1" 1 'next-line)))
        (let ((label (nth 0 case-spec))
              (start-pt (nth 1 case-spec))
              (cmd (nth 2 case-spec))
              (trace nil))
          (goto-char start-pt)
          (setq last-command nil)
          (dotimes (i 10)
            (setq this-command cmd)
            (push (condition-case e
                      (progn (funcall cmd 1)
                             (setq last-command cmd)
                             (list 'ok (point) (line-number-at-pos)))
                    (error (list 'ERR e (point))))
                  trace))
          (push (format "%s: %S" label (nreverse trace)) lines)))
      (with-temp-file out-path
        (dolist (l (nreverse lines))
          (insert l "\n"))))
"#;
    let gnu = run_motion_probe(
        neomacs_tui_tests::oracle::gnu_oracle_program(),
        body,
        80,
        24,
    );
    let neo = run_motion_probe(neomacs_tui_tests::neomacs_binary(), body, 80, 24);
    assert_eq!(
        neo, gnu,
        "Issue #952: empty display-table vector motion/posn row must match GNU Emacs 31.1"
    );
}

#[test]
fn zero_width_glyphless_leading_char_motion_matches_gnu() {
    let body = r#"
    (switch-to-buffer (get-buffer-create "*zw-952*"))
    (erase-buffer)
    (insert "abc\n\u200b\ndef\n\u200b ?")
    (setq-local glyphless-char-display (make-char-table 'glyphless-char-display))
    (set-char-table-range glyphless-char-display #x200b 'zero-width)
    (display-line-numbers-mode 1)
    (redisplay t)
    (let ((lines nil))
      (cl-loop for p from 1 to (point-max) do
        (goto-char p)
        (let* ((vm0 (condition-case e (list (vertical-motion 0) (point)) (error (list 'ERR e (point)))))
               (vm-1 (progn (goto-char p) (condition-case e (list (vertical-motion -1) (point)) (error (list 'ERR e (point))))))
               (vm+1 (progn (goto-char p) (condition-case e (list (vertical-motion 1) (point)) (error (list 'ERR e (point))))))
               (vm0-1 (progn (goto-char p) (condition-case e (list (vertical-motion '(0 . -1)) (point)) (error (list 'ERR e (point))))))
               (vm0+1 (progn (goto-char p) (condition-case e (list (vertical-motion '(0 . 1)) (point)) (error (list 'ERR e (point))))))
               (pvis-row (cdr-safe (posn-col-row (posn-at-point p)))))
          (push (format "P%02d row=%S vm0=%S vm-1=%S vm+1=%S vm0-1=%S vm0+1=%S"
                        p pvis-row vm0 vm-1 vm+1 vm0-1 vm0+1)
                lines)))
      (with-temp-file out-path
        (dolist (l (nreverse lines))
          (insert l "\n"))))
"#;
    let gnu = run_motion_probe(
        neomacs_tui_tests::oracle::gnu_oracle_program(),
        body,
        80,
        24,
    );
    let neo = run_motion_probe(neomacs_tui_tests::neomacs_binary(), body, 80, 24);
    assert_eq!(
        neo, gnu,
        "Leading zero-width glyphless motion/posn row must match GNU Emacs 31.1"
    );
}
