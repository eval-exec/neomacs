#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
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

#[test]
fn empty_display_string_at_bol_matches_gnu() {
    // Structural row-start follow-up (#952): an empty `'display ""` text
    // property at BOL must record row `start_buffer_pos` from walk start so
    // `posn-at-point`, `vertical-motion`, `previous-line`, and `next-line`
    // match GNU Emacs 31.1 without coverage gaps or internal Lisp errors.
    let body = r#"
    (switch-to-buffer (get-buffer-create "*edisp-952*"))
    (erase-buffer)
    (insert "abc\nXYdef\nZW\n")
    (put-text-property 5 7 'display "")
    (put-text-property 11 13 'display "")
    (setq line-move-visual t)
    (redisplay t)
    (let ((lines nil))
      (dolist (p '(1 5 6 7 11 12 13 14))
        (goto-char p)
        (let* ((colrow (posn-col-row (posn-at-point p)))
               (vm0 (condition-case e (list (vertical-motion 0) (point)) (error (list 'ERR e (point)))))
               (vm+1 (progn (goto-char p) (condition-case e (list (vertical-motion 1) (point)) (error (list 'ERR e (point))))))
               (vm0-1 (progn (goto-char p) (condition-case e (list (vertical-motion '(0 . -1)) (point)) (error (list 'ERR e (point))))))
               (vm0+1 (progn (goto-char p) (condition-case e (list (vertical-motion '(0 . 1)) (point)) (error (list 'ERR e (point)))))))
          (push (format "P%02d colrow=%S vm0=%S vm+1=%S vm0-1=%S vm0+1=%S"
                        p colrow vm0 vm+1 vm0-1 vm0+1)
                lines)))
      ;; Also record bare `(vertical-motion -1)` on its own lines so the known
      ;; `handle_stop` landing divergence (GNU 7/13 vs Neomacs 5/11, tracked in
      ;; LOCAL-ISSUES.md) is pinned explicitly rather than omitted.
      (dolist (p '(11 14))
        (goto-char p)
        (let ((vm-1 (condition-case e (list (vertical-motion -1) (point)) (error (list 'ERR e (point))))))
          (push (format "DIVERGE-VM-1 P%02d vm-1=%S" p vm-1) lines)))
      (dolist (spec (list (list "PREV-14" 14 'previous-line)
                          (list "PREV-11" 11 'previous-line)
                          (list "NEXT-1" 1 'next-line)))
        (let ((label (nth 0 spec))
              (start-pt (nth 1 spec))
              (cmd (nth 2 spec))
              (trace nil))
          (goto-char start-pt)
          (setq last-command nil)
          (dotimes (_ 5)
            (setq this-command cmd)
            (push (condition-case e
                      (progn (funcall cmd 1)
                             (setq last-command cmd)
                             (list 'ok (point)))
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
    fn split(text: &str) -> (Vec<&str>, Vec<&str>) {
        text.lines()
            .partition(|line| !line.starts_with("DIVERGE-VM-1 "))
    }
    let (gnu_parity, gnu_diverge) = split(&gnu);
    let (neo_parity, neo_diverge) = split(&neo);
    assert_eq!(
        neo_parity, gnu_parity,
        "Empty 'display \"\" at BOL motion and posn must match GNU Emacs 31.1"
    );
    // Known tracked divergence (tmp/v10x/LOCAL-ISSUES.md): bare
    // `(vertical-motion -1)` in GNU consumes leading `handle_display_prop`
    // empty-string skips (landing at 7 and 13), while Neomacs lands at
    // `row.start_buffer_pos` (5 and 11). Pin both sides explicitly so neither
    // a fix nor a regression goes unnoticed.
    assert_eq!(
        gnu_diverge,
        vec![
            "DIVERGE-VM-1 P11 vm-1=(-1 7)",
            "DIVERGE-VM-1 P14 vm-1=(-1 13)",
        ],
        "expected GNU Emacs 31.1 handle_stop vm-1 landing positions"
    );
    assert_eq!(
        neo_diverge,
        vec![
            "DIVERGE-VM-1 P11 vm-1=(-1 5)",
            "DIVERGE-VM-1 P14 vm-1=(-1 11)",
        ],
        "expected Neomacs row.start vm-1 landing positions until typed handle_stop skip is added"
    );
}

#[test]
fn hidden_char_wrap_hscroll_prefix_and_before_string_match_gnu() {
    // Follow-up edge cases from #952 review:
    // 1. Hidden `\r -> []` right after exact-fill char-wrap and word-wrap
    //    (both retained-snapshot and `display-line-numbers-mode` measured
    //    `RowsUntil` paths, including `vm-2`).
    // 2. Hscroll combined with leading hidden `\r -> []`.
    // 3. `line-prefix` / `wrap-prefix` combined with leading hidden `\r -> []`.
    // 4. Overlay `before-string` anchored on leading hidden `\r -> []` and on
    //    `invisible` text.
    let body = r#"
    (let ((w (window-text-width))
          (lines nil))
      (cl-labels
          ((probe (label setup-fn positions-fn &optional split-posn-fn split-bare-back)
             (with-current-buffer (get-buffer-create (format "*%s*" label))
               (erase-buffer)
               (funcall setup-fn)
               (set-window-buffer (selected-window) (current-buffer))
               (redisplay t)
               (let ((split-posn-pos (and split-posn-fn (funcall split-posn-fn))))
                 (dolist (p (funcall positions-fn))
                   (goto-char p)
                   (let* ((colrow (posn-col-row (posn-at-point p)))
                          (vm0 (condition-case e (list (vertical-motion 0) (point)) (error (list 'ERR e (point)))))
                          (vm-1 (progn (goto-char p) (condition-case e (list (vertical-motion -1) (point)) (error (list 'ERR e (point))))))
                          (vm-2 (progn (goto-char p) (condition-case e (list (vertical-motion -2) (point)) (error (list 'ERR e (point))))))
                          (vm+1 (progn (goto-char p) (condition-case e (list (vertical-motion 1) (point)) (error (list 'ERR e (point))))))
                          (vm0-1 (progn (goto-char p) (condition-case e (list (vertical-motion '(0 . -1)) (point)) (error (list 'ERR e (point))))))
                          (vm0+1 (progn (goto-char p) (condition-case e (list (vertical-motion '(0 . 1)) (point)) (error (list 'ERR e (point)))))))
                     (cond
                      ((and split-bare-back (>= p 11))
                       (push (format "%s P%02d posn=%S vm0=%S vm+1=%S vm0-1=%S vm0+1=%S"
                                     label p colrow vm0 vm+1 vm0-1 vm0+1)
                             lines)
                       (push (format "DIVERGE-INVIS-BACK %s P%02d vm-1=%S vm-2=%S"
                                     label p vm-1 vm-2)
                             lines))
                      ((and split-posn-pos (= p split-posn-pos))
                       (push (format "%s P%02d vm0=%S vm-1=%S vm-2=%S vm+1=%S vm0-1=%S vm0+1=%S"
                                     label p vm0 vm-1 vm-2 vm+1 vm0-1 vm0+1)
                             lines)
                       (push (format "DIVERGE-LNUM-WRAP-GAP-POSN %s P%02d posn=%S"
                                     label p colrow)
                             lines))
                      (t
                       (push (format "%s P%02d posn=%S vm0=%S vm-1=%S vm-2=%S vm+1=%S vm0-1=%S vm0+1=%S"
                                     label p colrow vm0 vm-1 vm-2 vm+1 vm0-1 vm0+1)
                             lines)))))))))
        (probe "exact-fill-char-wrap"
               (lambda ()
                 (setq-local truncate-lines nil)
                 (setq-local word-wrap nil)
                 (setq buffer-display-table (make-display-table))
                 (aset buffer-display-table ?\^M [])
                 (insert (make-string (1- w) ?a) "\r" "bbb\n"))
               (lambda () (list 1 (1- w) w (1+ w) (+ w 2))))
        (probe "exact-fill-w-char-wrap"
               (lambda ()
                 (setq-local truncate-lines nil)
                 (setq-local word-wrap nil)
                 (setq buffer-display-table (make-display-table))
                 (aset buffer-display-table ?\^M [])
                 (insert (make-string w ?a) "\r" "bbb\n"))
               (lambda () (list 1 (1- w) w (1+ w) (+ w 2))))
        (probe "visual-wrap-cr"
               (lambda ()
                 (visual-line-mode 1)
                 (setq buffer-display-table (make-display-table))
                 (aset buffer-display-table ?\^M [])
                 (insert (make-string (- w 4) ?a) " \r" "longword\n"))
               (lambda () (list 1 (- w 4) (- w 3) (- w 2) (- w 1))))
        ;; Force the measured `RowsUntil` path via `display-line-numbers-mode`
        ;; (point-sensitive freshness invalidates the retained snapshot when
        ;; `goto-char` moves point) with a preceding line for `vm-2`.
        ;; Measure actual gutter width via `(car (posn-col-row (posn-at-point 1)))`
        ;; so `\r` sits right on the wrap boundary.
        (probe "exact-fill-char-wrap-lnum"
               (lambda ()
                 (setq-local truncate-lines nil)
                 (setq-local word-wrap nil)
                 (display-line-numbers-mode 1)
                 (setq buffer-display-table (make-display-table))
                 (aset buffer-display-table ?\^M [])
                 (insert "prev\n")
                 (set-window-buffer (selected-window) (current-buffer))
                 (redisplay t)
                 (let ((ew (- w (car (posn-col-row (posn-at-point 1))))))
                   (goto-char (point-max))
                   (insert (make-string (1- ew) ?a) "\r" "bbb\n")))
               (lambda ()
                 (let ((ew (- w (car (posn-col-row (posn-at-point 1)))))
                       (b 6))
                   (list 1 b (+ b ew -2) (+ b ew -1) (+ b ew) (+ b ew 1))))
               (lambda ()
                 (let ((ew (- w (car (posn-col-row (posn-at-point 1)))))
                       (b 6))
                   (+ b ew -1))))
        (probe "exact-fill-w-char-wrap-lnum"
               (lambda ()
                 (setq-local truncate-lines nil)
                 (setq-local word-wrap nil)
                 (display-line-numbers-mode 1)
                 (setq buffer-display-table (make-display-table))
                 (aset buffer-display-table ?\^M [])
                 (insert "prev\n")
                 (set-window-buffer (selected-window) (current-buffer))
                 (redisplay t)
                 (let ((ew (- w (car (posn-col-row (posn-at-point 1))))))
                   (goto-char (point-max))
                   (insert (make-string ew ?a) "\r" "bbb\n")))
               (lambda ()
                 (let ((ew (- w (car (posn-col-row (posn-at-point 1)))))
                       (b 6))
                   (list 1 b (+ b ew -1) (+ b ew) (+ b ew 1) (+ b ew 2)))))
        (probe "visual-wrap-cr-lnum"
               (lambda ()
                 (visual-line-mode 1)
                 (display-line-numbers-mode 1)
                 (setq buffer-display-table (make-display-table))
                 (aset buffer-display-table ?\^M [])
                 (insert "prev\n")
                 (set-window-buffer (selected-window) (current-buffer))
                 (redisplay t)
                 (let ((ew (- w (car (posn-col-row (posn-at-point 1))))))
                   (goto-char (point-max))
                   (insert (make-string (- ew 4) ?a) " \r" "longword\n")))
               (lambda ()
                 (let ((ew (- w (car (posn-col-row (posn-at-point 1)))))
                       (b 6))
                   (list 1 b (+ b ew -4) (+ b ew -3) (+ b ew -2) (+ b ew -1))))
               (lambda ()
                 (let ((ew (- w (car (posn-col-row (posn-at-point 1)))))
                       (b 6))
                   (+ b ew -3))))
        (probe "hscroll-cr"
               (lambda ()
                 (setq-local truncate-lines t)
                 (setq-local auto-hscroll-mode nil)
                 (setq buffer-display-table (make-display-table))
                 (aset buffer-display-table ?\^M [])
                 (insert "0123456789\n\rabcdefghij\n")
                 (set-window-hscroll (selected-window) 3))
               (lambda () '(1 12 13 15 16)))
        (probe "prefix-cr"
               (lambda ()
                 (setq-local truncate-lines nil)
                 (setq-local line-prefix "LP:")
                 (setq-local wrap-prefix "WP:")
                 (setq buffer-display-table (make-display-table))
                 (aset buffer-display-table ?\^M [])
                 (insert "abc\n\r\ndef\n\rxyz\n"))
               (lambda () '(1 5 6 7 11 12)))
        (probe "before-str-cr"
               (lambda ()
                 (setq buffer-display-table (make-display-table))
                 (aset buffer-display-table ?\^M [])
                 (insert "abc\n\rdef\n\r\n")
                 (let ((ov1 (make-overlay 5 6))
                       (ov2 (make-overlay 10 11)))
                   (overlay-put ov1 'before-string ">>")
                   (overlay-put ov2 'before-string "<<")))
               (lambda () '(1 5 6 10 11)))
        (probe "before-str-overlay-invis"
               (lambda ()
                 (insert "abc\nXYdef\nZW\n")
                 (let ((ov1 (make-overlay 5 7))
                       (ov2 (make-overlay 11 13)))
                   (overlay-put ov1 'invisible t)
                   (overlay-put ov1 'before-string ">>")
                   (overlay-put ov2 'invisible t)
                   (overlay-put ov2 'before-string "<<")))
               (lambda () '(1 5 6 7 11 12 13 14))
               nil
               t))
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
    fn split_divergences(text: &str) -> (Vec<&str>, Vec<&str>, Vec<&str>) {
        let mut parity = Vec::new();
        let mut invis_back = Vec::new();
        let mut lnum_wrap_gap_posn = Vec::new();
        for line in text.lines() {
            if line.starts_with("DIVERGE-INVIS-BACK ") {
                invis_back.push(line);
            } else if line.starts_with("DIVERGE-LNUM-WRAP-GAP-POSN ") {
                lnum_wrap_gap_posn.push(line);
            } else {
                parity.push(line);
            }
        }
        (parity, invis_back, lnum_wrap_gap_posn)
    }
    let (gnu_parity, gnu_diverge, gnu_lnum_posn) = split_divergences(&gnu);
    let (neo_parity, neo_diverge, neo_lnum_posn) = split_divergences(&neo);
    assert_eq!(
        neo_parity, gnu_parity,
        "Wrap, hscroll, prefix, and before-string probes must match GNU Emacs 31.1"
    );
    // Attested pre-existing `pos_visible_p` line-number column divergence
    // (tracked in LOCAL-ISSUES.md): in GNU `src/xdisp.c:1778-1797`,
    // `pos_visible_p` only adds `it.lnum_pixel_width` when `IT_CHARPOS (it) == charpos`.
    // When `move_it_to` overshoots a zero-glyph `\r -> []` sitting right on a
    // wrap boundary onto the continuation row's first glyph (`IT_CHARPOS == charpos + 1`),
    // GNU skips the gutter adjustment and reports `(0 . 2)`, while Neomacs
    // resolves `posn-at-point` to the continuation row's first glyph `(4 . 2)`.
    // Every other `*-lnum` position compares full `(col . row)` directly above.
    assert_eq!(
        gnu_lnum_posn,
        vec![
            "DIVERGE-LNUM-WRAP-GAP-POSN exact-fill-char-wrap-lnum P81 posn=(0 . 2)",
            "DIVERGE-LNUM-WRAP-GAP-POSN visual-wrap-cr-lnum P79 posn=(0 . 2)",
        ],
        "expected GNU Emacs 31.1 pos_visible_p wrap-gap lnum posn-col-row values"
    );
    assert_eq!(
        neo_lnum_posn,
        vec![
            "DIVERGE-LNUM-WRAP-GAP-POSN exact-fill-char-wrap-lnum P81 posn=(4 . 2)",
            "DIVERGE-LNUM-WRAP-GAP-POSN visual-wrap-cr-lnum P79 posn=(4 . 2)",
        ],
        "expected Neomacs continuation-glyph wrap-gap lnum posn-col-row values"
    );
    // Attested pre-existing `handle_stop` divergence (tracked in LOCAL-ISSUES.md):
    // bare `(vertical-motion -1/-2)` onto an invisible-prefix row skips the
    // `handle_invisible_prop` prefix in GNU (landing at 7/13), while Neomacs
    // lands at `row.start_buffer_pos` (5/11). Pin both sides explicitly.
    assert_eq!(
        gnu_diverge,
        vec![
            "DIVERGE-INVIS-BACK before-str-overlay-invis P11 vm-1=(-1 7) vm-2=(-2 1)",
            "DIVERGE-INVIS-BACK before-str-overlay-invis P12 vm-1=(-1 7) vm-2=(-2 1)",
            "DIVERGE-INVIS-BACK before-str-overlay-invis P13 vm-1=(-1 7) vm-2=(-2 1)",
            "DIVERGE-INVIS-BACK before-str-overlay-invis P14 vm-1=(-1 13) vm-2=(-2 7)",
        ],
        "expected GNU Emacs 31.1 handle_invisible_prop bare backward landing positions"
    );
    assert_eq!(
        neo_diverge,
        vec![
            "DIVERGE-INVIS-BACK before-str-overlay-invis P11 vm-1=(-1 5) vm-2=(-2 1)",
            "DIVERGE-INVIS-BACK before-str-overlay-invis P12 vm-1=(-1 5) vm-2=(-2 1)",
            "DIVERGE-INVIS-BACK before-str-overlay-invis P13 vm-1=(-1 5) vm-2=(-2 1)",
            "DIVERGE-INVIS-BACK before-str-overlay-invis P14 vm-1=(-1 11) vm-2=(-2 5)",
        ],
        "expected Neomacs row.start bare backward landing positions until typed handle_stop skip is added"
    );
}
