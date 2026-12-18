#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
#![cfg(unix)]
//! Live GNU Emacs 31.1 oracle for `compute_window_start_on_continuation_line`
//! (`src/xdisp.c:19718-19811`) at both GNU call sites:
//! - Call site 1 (`src/xdisp.c:20575-20580`): `windows_or_buffers_changed != 0`
//!   (runs before `force_start`).
//! - Call site 2 (`src/xdisp.c:20993-21022`): `!w->start_at_line_beg &&
//!   NILP (track_mouse)` with an edit before continuation `window-start`.

use std::path::PathBuf;
use std::time::Duration;

use neomacs_tui_tests::{TuiLaunch, TuiProcessOutcome, TuiSession, TuiTerminalConfig};

const PROBE_EL: &str = r##";;; -*- lexical-binding: t -*-
(setq inhibit-startup-screen t initial-scratch-message nil
      native-comp-jit-compilation nil native-comp-async-report-warnings-errors 'silent
      redisplay-dont-pause t resize-mini-windows nil)
(when (fboundp 'menu-bar-mode) (menu-bar-mode -1))
(when (fboundp 'tool-bar-mode) (tool-bar-mode -1))
(when (fboundp 'show-paren-mode) (show-paren-mode -1))
(when (fboundp 'global-eldoc-mode) (global-eldoc-mode -1))
(when (fboundp 'blink-cursor-mode) (blink-cursor-mode -1))

(defun cws-run ()
  (let ((out (getenv "CWS_OUT"))
        (log nil))
    (condition-case err
        (progn
          (dolist (tm (copy-sequence timer-idle-list)) (cancel-timer tm))
          (dolist (tm (copy-sequence timer-list)) (cancel-timer tm))
          (delete-other-windows)

          ;; 1. Trigger 1 (xdisp.c:20575): f1 static composition + force-window-update
          (switch-to-buffer (get-buffer-create "*cws-f1*"))
          (erase-buffer)
          (setq-local truncate-lines nil)
          (insert (make-string 75 ?a) "\\mathbb{E} tail\n")
          (compose-region 76 86 "@")
          (goto-char 87)
          (set-window-start (selected-window) 79)
          (force-window-update)
          (redisplay t)
          (push (list 'trigger1-f1-fwu (window-start) (point)) log)

          ;; 2. Negative control: same buffer, windows_or_buffers_changed == 0
          (set-window-start (selected-window) 79)
          (redisplay t)
          (push (list 'neg-set-start-no-wobc (window-start) (point)) log)

          ;; 3. Negative control: echo-area message does not raise windows_or_buffers_changed
          (set-window-start (selected-window) 79)
          (message "cws-ping")
          (redisplay t)
          (push (list 'neg-echo-message (window-start) (point)) log)
          (message nil)

          ;; 4. Trigger 1: split-window-right (truncate-partial-width-windows default)
          (switch-to-buffer (get-buffer-create "*cws-split-trunc*"))
          (erase-buffer)
          (setq-local truncate-lines nil)
          (insert (make-string 200 ?a) "\n")
          (goto-char 170)
          (set-window-start (selected-window) 80)
          (redisplay t)
          (split-window-right)
          (redisplay t)
          (push (list 'trigger1-split-trunc (window-start) (point)) log)
          (delete-other-windows)

          ;; 5. Trigger 1: split-window-right with wrapping preserved (word-wrap nil)
          (switch-to-buffer (get-buffer-create "*cws-split-wrap*"))
          (erase-buffer)
          (setq-local truncate-lines nil)
          (setq-local truncate-partial-width-windows nil)
          (insert (make-string 200 ?a) "\n")
          (goto-char 170)
          (set-window-start (selected-window) 80)
          (redisplay t)
          (split-window-right)
          (redisplay t)
          (push (list 'trigger1-split-wrap (window-start) (point)) log)
          (delete-other-windows)

          ;; 6. Trigger 1: split-window-right with word-wrap t
          (switch-to-buffer (get-buffer-create "*cws-split-word-wrap*"))
          (erase-buffer)
          (setq-local truncate-lines nil)
          (setq-local truncate-partial-width-windows nil)
          (setq-local word-wrap t)
          (dotimes (_ 30) (insert "word1234 "))
          (insert "\n")
          (goto-char 220)
          (set-window-start (selected-window) 100)
          (redisplay t)
          (split-window-right)
          (redisplay t)
          (push (list 'trigger1-split-word-wrap (window-start) (point)) log)
          (delete-other-windows)
          (redisplay t)

          ;; 7. Trigger 2 (xdisp.c:20993): edits whose modified span straddles
          ;;    continuation window-start (BEG + beg_unchanged < start <= Z - end_unchanged)
          (switch-to-buffer (get-buffer-create "*cws-edit*"))
          (erase-buffer)
          (setq-local truncate-lines nil)
          (insert (make-string 200 ?a) "\n")
          (goto-char 170)
          (set-window-start (selected-window) 120)
          (redisplay t)
          (push (list 'trigger2-before-edit (window-start) (point)) log)
          (save-excursion
            (goto-char 1) (insert "ZZ")
            (goto-char 150) (insert "Y"))
          (redisplay t)
          (push (list 'trigger2-after-span-edit (window-start) (point)) log)

          ;; 8. Trigger 2 via text-property change straddling continuation window-start
          (switch-to-buffer (get-buffer-create "*cws-prop*"))
          (erase-buffer)
          (setq-local truncate-lines nil)
          (insert (make-string 200 ?a) "\n")
          (goto-char 170)
          (set-window-start (selected-window) 120)
          (redisplay t)
          (put-text-property 1 150 'face 'bold)
          (redisplay t)
          (push (list 'trigger2-after-prop-edit (window-start) (point)) log)

          ;; 9. Negative Trigger 2: edit strictly before window-start when
          ;;    end_unchanged keeps Z - end_unchanged < start (must NOT snap)
          (switch-to-buffer (get-buffer-create "*cws-non-straddle*"))
          (erase-buffer)
          (setq-local truncate-lines nil)
          (insert (make-string 200 ?a) "\n")
          (save-excursion (goto-char 1) (insert "AA"))
          (goto-char 170)
          (set-window-start (selected-window) 120)
          (redisplay t)
          (save-excursion (goto-char 1) (insert "BB"))
          (redisplay t)
          (push (list 'trigger2-non-straddling-edit (window-start) (point)) log)

          ;; 10. Trigger 2 suppression under track-mouse non-nil
          (switch-to-buffer (get-buffer-create "*cws-track-mouse*"))
          (erase-buffer)
          (setq-local truncate-lines nil)
          (insert (make-string 200 ?a) "\n")
          (goto-char 170)
          (set-window-start (selected-window) 120)
          (redisplay t)
          (let ((track-mouse t))
            (save-excursion
              (goto-char 1) (insert "ZZ")
              (goto-char 150) (insert "Y"))
            (redisplay t)
            (push (list 'trigger2-track-mouse (window-start) (point)) log))

          ;; 11. window-scroll-functions timing across Call site 1, Call site 2,
          ;;     and no-op snap (xdisp.c:20575-20580, 20737-20748, 20993-21056)
          (let* ((wsf-log nil)
                 (window-scroll-functions
                  (list (lambda (w s)
                          (when (eq w (selected-window))
                            (push s wsf-log))))))
            ;; 11a. Call site 1 WITHOUT force_start (split-window-right):
            ;;      GNU snaps silently and skips window-scroll-functions.
            (switch-to-buffer (get-buffer-create "*cws-wsf-t1*"))
            (erase-buffer)
            (setq-local truncate-lines nil)
            (setq-local truncate-partial-width-windows nil)
            (insert (make-string 200 ?a) "\n")
            (goto-char 170)
            (set-window-start (selected-window) 80)
            (redisplay t)
            (setq wsf-log nil)
            (split-window-right)
            (redisplay t)
            (push (list 'wsf-t1-no-force (window-start) (nreverse wsf-log)) log)
            (delete-other-windows)
            (redisplay t)

            ;; 11b. Call site 1 WITH force_start (set-window-start + force-window-update):
            ;;      GNU snaps before force_start and runs window-scroll-functions.
            (setq wsf-log nil)
            (set-window-start (selected-window) 120)
            (force-window-update)
            (redisplay t)
            (push (list 'wsf-t1-with-force (window-start) (nreverse wsf-log)) log)

            ;; 11c. Call site 2 no-op snap (window-start already at row-1 start 80,
            ;;      straddling put-text-property): GNU sets w->force_start = true
            ;;      and runs window-scroll-functions with 80.
            (set-window-start (selected-window) 80)
            (redisplay t)
            (setq wsf-log nil)
            (put-text-property 1 150 'face 'bold)
            (redisplay t)
            (push (list 'wsf-t2-noop-snap (window-start) (nreverse wsf-log)) log)

            ;; 11d. Call site 1 + Call site 2 in the SAME redisplay
            ;;      (settled mid-line start 80, !force_start, straddling edit + fwu):
            ;;      GNU runs Call site 1 and then Call site 2, firing the hook.
            (set-window-start (selected-window) 80)
            (redisplay t)
            (setq wsf-log nil)
            (put-text-property 1 150 'face 'italic)
            (force-window-update)
            (redisplay t)
            (push (list 'wsf-t1-then-t2 (window-start) (nreverse wsf-log)) log))

          ;; 12. Invisible newline (folded outline heading, xdisp.c:7808-7832):
          ;;     reseat_at_previous_visible_line_start must cross the hidden '\n'.
          (switch-to-buffer (get-buffer-create "*cws-invis-nl*"))
          (erase-buffer)
          (setq-local truncate-lines nil)
          (setq-local buffer-invisibility-spec '((cws-fold . t)))
          (insert "* Heading " (make-string 69 ?h) "\n"
                  "body " (make-string 75 ?b) "\n")
          ;; Hide the newline at pos 80 (along with tail of heading) so heading+body
          ;; share one visible logical line starting at pos 1.
          (put-text-property 70 81 'invisible 'cws-fold)
          (goto-char 120)
          (set-window-start (selected-window) 95)
          (force-window-update)
          (redisplay t)
          (push (list 'invis-nl-snap (window-start) (point)) log)

          ;; 13. WINDOW_TOTAL_LINES * WINDOW_TOTAL_COLS cut-off (xdisp.c:19757):
          ;;     On 80x24 TTY, main window has 23 total lines * 80 cols = 1840
          ;;     (body height is 22 -> 1760). 1800 must snap; 1850 must not.
          (switch-to-buffer (get-buffer-create "*cws-cutoff*"))
          (erase-buffer)
          (setq-local truncate-lines nil)
          (insert (make-string 2000 ?a) "\n")
          (goto-char 1820)
          (set-window-start (selected-window) 1801)
          (force-window-update)
          (redisplay t)
          (push (list 'cutoff-1800 (window-start) (point)) log)
          (goto-char 1870)
          (set-window-start (selected-window) 1851)
          (force-window-update)
          (redisplay t)
          (push (list 'cutoff-1850 (window-start) (point)) log)

          ;; 14. Selective-display hidden indented line (xdisp.c:7819-7822):
          ;;     reseat_at_previous_visible_line_start skips lines indented
          ;;     beyond selective-display.
          (switch-to-buffer (get-buffer-create "*cws-selective*"))
          (erase-buffer)
          (setq-local truncate-lines nil)
          (setq-local selective-display 2)
          (insert "top " (make-string 70 ?t) "\n"
                  "    hidden " (make-string 40 ?h) "\n")
          (goto-char 115)
          (set-window-start (selected-window) 90)
          (force-window-update)
          (redisplay t)
          (push (list 'selective-display-snap (window-start) (point)) log)

          ;; 15. Newline replaced by text-property `display` string
          ;;     (xdisp.c:7852-7878 `replaced:` path): snaps back through '\n'.
          (switch-to-buffer (get-buffer-create "*cws-disp-nl*"))
          (erase-buffer)
          (setq-local truncate-lines nil)
          (insert "aaa\n" (make-string 200 ?b))
          (put-text-property 4 5 'display " ")
          (goto-char 105)
          (set-window-start (selected-window) 100)
          (force-window-update)
          (redisplay t)
          (push (list 'disp-nl-row1 (window-start) (point)) log)
          (goto-char 15)
          (set-window-start (selected-window) 10)
          (force-window-update)
          (redisplay t)
          (push (list 'disp-nl-row0 (window-start) (point)) log)

          ;; 16. Newline replaced by overlay `display` string (xdisp.c:7859-7862).
          (switch-to-buffer (get-buffer-create "*cws-ov-disp-nl*"))
          (erase-buffer)
          (setq-local truncate-lines nil)
          (insert "aaa\n" (make-string 200 ?b))
          (overlay-put (make-overlay 4 5) 'display " ")
          (goto-char 15)
          (set-window-start (selected-window) 10)
          (force-window-update)
          (redisplay t)
          (push (list 'ov-disp-nl (window-start) (point)) log)

          ;; 17. Non-replacing `display` modifier on newline (`(raise 0.5)`):
          ;;     handle_display_prop returns HANDLED_NORMALLY, so '\n' still stops.
          (switch-to-buffer (get-buffer-create "*cws-disp-raise-nl*"))
          (erase-buffer)
          (setq-local truncate-lines nil)
          (insert "aaa\n" (make-string 200 ?b))
          (put-text-property 4 5 'display '(raise 0.5))
          (goto-char 15)
          (set-window-start (selected-window) 10)
          (force-window-update)
          (redisplay t)
          (push (list 'disp-raise-nl (window-start) (point)) log)

          ;; 18. Composition spanning newline into the following line
          ;;     (xdisp.c:7846-7848): snaps back through the composed '\n'.
          (switch-to-buffer (get-buffer-create "*cws-comp-nl*"))
          (erase-buffer)
          (setq-local truncate-lines nil)
          (insert "aaa\n" (make-string 200 ?b))
          (compose-region 3 6 "X")
          (goto-char 15)
          (set-window-start (selected-window) 10)
          (force-window-update)
          (redisplay t)
          (push (list 'comp-across-nl (window-start) (point)) log)

          ;; 19. Composition ending right before line start (3..5 covers "a\n",
          ;;     not pos 5): GNU find_composition(5, -1) does not match.
          (switch-to-buffer (get-buffer-create "*cws-comp-end-nl*"))
          (erase-buffer)
          (setq-local truncate-lines nil)
          (insert "aaa\n" (make-string 200 ?b))
          (compose-region 3 5 "X")
          (goto-char 15)
          (set-window-start (selected-window) 10)
          (force-window-update)
          (redisplay t)
          (push (list 'comp-ends-at-nl (window-start) (point)) log)

          ;; 20. Selective-display boundary: indent == selective-display (indent.c:1105 >=)
          ;;     plus blank lines inheriting preceding line's indentation (indent.c:1099-1104).
          (switch-to-buffer (get-buffer-create "*cws-sel-eq*"))
          (erase-buffer)
          (setq-local truncate-lines nil)
          (setq-local selective-display 2)
          (insert "hdr\n  " (make-string 200 ?b))
          (goto-char 15)
          (set-window-start (selected-window) 10)
          (force-window-update)
          (redisplay t)
          (push (list 'selective-eq-snap (window-start) (point)) log)

          (switch-to-buffer (get-buffer-create "*cws-sel-blank*"))
          (erase-buffer)
          (setq-local truncate-lines nil)
          (setq-local selective-display 2)
          (insert "hdr\n  ind\n\n  " (make-string 200 ?b))
          (goto-char 20)
          (set-window-start (selected-window) 16)
          (force-window-update)
          (redisplay t)
          (push (list 'selective-blank-snap (window-start) (point)) log)

          ;; 21. Main walker selective-display boundary (indent == selective-display
          ;;     and blank line following hidden line vs blank line following visible line).
          ;;     Compare screen (col . row) of line 4 (" one") via posn-at-point:
          ;;     - "hdr\n  eq\n\n one\n": lines 2+3 hidden -> pos 12 ("o") on row 1.
          ;;     - "hdr\n\n  eq\n one\n": line 2 visible, line 3 hidden -> pos 12 on row 2.
          (switch-to-buffer (get-buffer-create "*cws-sel-walker*"))
          (erase-buffer)
          (setq-local truncate-lines nil)
          (setq-local selective-display 2)
          (insert "hdr\n  eq\n\n one\n")
          (goto-char 1)
          (set-window-start (selected-window) 1)
          (force-window-update)
          (redisplay t)
          (push (list 'selective-walker-eq-blank
                      (posn-col-row (posn-at-point 12)))
                log)
          (erase-buffer)
          (insert "hdr\n\n  eq\n one\n")
          (goto-char 1)
          (set-window-start (selected-window) 1)
          (force-window-update)
          (redisplay t)
          (push (list 'selective-walker-vis-blank
                      (posn-col-row (posn-at-point 12)))
                log)

          (with-temp-file out
            (let ((print-length nil) (print-level nil))
              (prin1 (nreverse log) (current-buffer))
              (insert "\n"))))
      (error
       (with-temp-file out
         (insert "ERROR: " (prin1-to-string err) "\n"))))
    (kill-emacs 0)))

(run-with-timer 0.1 nil #'cws-run)
"##;

fn run_probe(name: &str, program: PathBuf, gnu: bool) -> String {
    let home = neomacs_tui_tests::TuiTempDirectory::new("neomacs-cws-oracle-");
    let script = home.path().join("cws.el");
    let out = home.path().join("cws.out");
    std::fs::write(&script, PROBE_EL).expect("write continuation-window-start oracle");
    let mut launch = TuiLaunch::new(program.as_os_str()).arg("-nw").arg("-Q");
    if gnu {
        launch = launch.arg("-no-comp-spawn").arg(
            "--eval=(progn(set'native-comp-jit-compilation())(set'native-comp-async-report-warnings-errors'silent))",
        );
    }
    launch = launch
        .arg("--load")
        .arg(&script)
        .env("HOME", home.path())
        .env("TMPDIR", home.path())
        .env("CWS_OUT", &out);
    let mut session = TuiSession::spawn_launch_on_terminal(
        launch,
        name,
        TuiTerminalConfig::new("xterm-256color", 24, 80),
    );
    assert_eq!(
        session.run_to_completion(Duration::from_secs(60)),
        TuiProcessOutcome::Exited,
        "{name} continuation-window-start probe did not finish; grid:\n{}",
        session.text_grid().join("\n")
    );
    let result = std::fs::read_to_string(&out)
        .unwrap_or_else(|error| panic!("{name} wrote no trace: {error}"));
    assert!(
        !result.starts_with("ERROR:"),
        "{name} produced error trace: {result}"
    );
    result
}

#[test]
fn compute_window_start_on_continuation_line_matches_gnu() {
    let gnu = run_probe("GNU", neomacs_tui_tests::oracle::gnu_oracle_program(), true);
    let neo = run_probe("Neomacs", neomacs_tui_tests::neomacs_binary(), false);
    assert_eq!(
        neo, gnu,
        "continuation window-start snap differs\nGNU:\n{gnu}\nNeomacs:\n{neo}"
    );
}
