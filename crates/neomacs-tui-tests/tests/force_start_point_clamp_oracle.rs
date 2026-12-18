#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! GH #914 RC1 GNU 31.1 oracle tests for `force_start` point-clamp
//! (`src/xdisp.c:20862-20904`):
//!
//! 1. `pre-redisplay-function` dirtying the buffer after `force_start` moves
//!    point triggers a 2nd layout pass and renders the edit.
//! 2. `display-line-numbers = 'relative` triggers a 2nd layout pass so relative
//!    line numbers reflect the clamped point row.
//! 3. `header-line-format` with `:eval` depending on `(point)` displays the
//!    clamped point on the single-pass completion path.
//! 4. `pre-redisplay-function` calling `(posn-at-point)` during `force_start`
//!    point-clamp matches GNU 31.1's observed `posn-at-point` results and screen.

use neomacs_tui_tests::{
    RawTerminalSnapshot, TuiLaunch, TuiSession, TuiTempDirectory, TuiTerminalConfig,
    assert_raw_terminal_snapshots_eq,
};
use std::{path::PathBuf, time::Duration};

#[derive(Debug)]
struct ForceStartOracleCapture {
    snap: RawTerminalSnapshot,
    rows: Vec<String>,
    cursor: (u16, u16),
    report: String,
}

fn run_force_start_case(
    binary: PathBuf,
    is_gnu: bool,
    body_elisp: &str,
) -> ForceStartOracleCapture {
    let directory = TuiTempDirectory::new("force-start-clamp-oracle-");
    let init = directory.path().join("init.el");
    let report_path = directory.path().join("report.txt");
    let elisp = format!(
        r#"(progn
  (menu-bar-mode -1)
  (switch-to-buffer (get-buffer-create "*force-start-rc1*"))
  (delete-other-windows)
  (erase-buffer)
  (dotimes (i 120)
    (insert (format "line-%03d-abcdefghijklmnopqrstuvwxyz\n" i)))
  (goto-char (point-min))
  (redisplay t)
  (let ((report (progn {body_elisp})))
    (with-temp-file {report_path:?}
      (insert (format "%S\n" report))))
  (message "RC1-ORACLE-READY"))
"#
    );
    std::fs::write(&init, elisp).expect("write init.el");

    let mut launch = TuiLaunch::new(binary.as_os_str()).arg("-nw").arg("-Q");
    if is_gnu {
        launch = launch
            .arg("-no-comp-spawn")
            .arg("--eval=(progn(set'native-comp-jit-compilation())(set'native-comp-async-report-warnings-errors'silent))");
    }
    launch = launch
        .arg("--load")
        .arg(&init)
        .env("HOME", directory.path())
        .env("TMPDIR", directory.path());

    let mut session = TuiSession::spawn_launch_on_terminal(
        launch,
        "RC1-ORACLE-READY",
        TuiTerminalConfig::new("xterm-256color", 24, 80),
    );
    session.read_until_screen(Duration::from_secs(30), |_lines, screen| {
        screen.contents().contains("RC1-ORACLE-READY")
    });
    // Capture rows 0..22 (header + body; exclude mode-line row 22 and echo row 23)
    // as a full cell snapshot plus cursor position.
    let snap = RawTerminalSnapshot::capture_rows(session.screen(), 0..22);
    let rows: Vec<String> = (0..22).map(|r| session.row_text(r)).collect();
    let cursor = session.screen().cursor_position();
    session.send_key("C-x");
    session.send_key("C-c");
    let _ = session.run_to_completion(Duration::from_secs(5));
    let report = std::fs::read_to_string(&report_path)
        .unwrap_or_else(|err| panic!("missing report file: {err}"));
    ForceStartOracleCapture {
        snap,
        rows,
        cursor,
        report,
    }
}

#[test]
fn force_start_clamp_pre_redisplay_dirty_matches_gnu() {
    let body = r#"
      (let* ((start60 (save-excursion (goto-char (point-min)) (forward-line 60) (point)))
             (off95 (save-excursion (goto-char (point-min)) (forward-line 95) (point)))
             (did nil)
             (hook-points nil))
        (setq pre-redisplay-function
              (lambda (_wins)
                (push (point) hook-points)
                (when (and (not did) (< (point) off95) (>= (point) start60))
                  (setq did t)
                  (save-excursion (insert "MARK:")))))
        (set-window-start nil start60)
        (goto-char off95)
        (redisplay t)
        (setq pre-redisplay-function nil)
        (list :start (window-start)
              :point (point)
              :did did
              :hook-saw-clamped (and (memq (point) hook-points) t)))
    "#;
    let gnu = run_force_start_case(neomacs_tui_tests::oracle::gnu_oracle_program(), true, body);
    let neo = run_force_start_case(neomacs_tui_tests::neomacs_binary(), false, body);

    assert!(
        gnu.rows.iter().any(|r| r.contains("MARK:")),
        "GNU 31.1 must render MARK: inserted by pre-redisplay-function; got:\n{}",
        gnu.rows.join("\n")
    );
    assert_eq!(neo.report, gnu.report, "Elisp state diverged from GNU 31.1");
    assert_raw_terminal_snapshots_eq("force-start-pre-redisplay-dirty", &gnu.snap, &neo.snap);
    assert_eq!(
        neo.cursor, gnu.cursor,
        "Terminal cursor diverged from GNU 31.1"
    );
}

#[test]
fn force_start_clamp_relative_line_numbers_matches_gnu() {
    let body = r#"
      (let* ((start60 (save-excursion (goto-char (point-min)) (forward-line 60) (point)))
             (off95 (save-excursion (goto-char (point-min)) (forward-line 95) (point))))
        (setq-local display-line-numbers 'relative)
        (redisplay t)
        (set-window-start nil start60)
        (goto-char off95)
        (redisplay t)
        (list :start (window-start) :point (point)))
    "#;
    let gnu = run_force_start_case(neomacs_tui_tests::oracle::gnu_oracle_program(), true, body);
    let neo = run_force_start_case(neomacs_tui_tests::neomacs_binary(), false, body);

    assert_eq!(neo.report, gnu.report, "Elisp state diverged from GNU 31.1");
    assert_raw_terminal_snapshots_eq("force-start-relative-line-numbers", &gnu.snap, &neo.snap);
    assert_eq!(
        neo.cursor, gnu.cursor,
        "Terminal cursor diverged from GNU 31.1"
    );
}

#[test]
fn force_start_clamp_header_line_eval_point_matches_gnu() {
    let body = r#"
      (let* ((start60 (save-excursion (goto-char (point-min)) (forward-line 60) (point)))
             (off95 (save-excursion (goto-char (point-min)) (forward-line 95) (point))))
        (setq-local header-line-format '(:eval (format "PT=%d" (point))))
        (redisplay t)
        (set-window-start nil start60)
        (goto-char off95)
        (redisplay t)
        (list :start (window-start) :point (point)))
    "#;
    let gnu = run_force_start_case(neomacs_tui_tests::oracle::gnu_oracle_program(), true, body);
    let neo = run_force_start_case(neomacs_tui_tests::neomacs_binary(), false, body);

    assert!(
        gnu.rows[0].contains("PT="),
        "GNU 31.1 row 0 must render header-line PT=, got: {:?}",
        gnu.rows[0]
    );
    assert_eq!(neo.report, gnu.report, "Elisp state diverged from GNU 31.1");
    assert_raw_terminal_snapshots_eq("force-start-header-line-eval-point", &gnu.snap, &neo.snap);
    assert_eq!(
        neo.cursor, gnu.cursor,
        "Terminal cursor diverged from GNU 31.1"
    );
}

#[test]
fn force_start_clamp_pre_redisplay_posn_at_point_matches_gnu() {
    let body = r#"
      (let* ((start20 (save-excursion (goto-char (point-min)) (forward-line 20) (point)))
             (off70 (save-excursion (goto-char (point-min)) (forward-line 70) (point)))
             (seen nil))
        (setq pre-redisplay-function
              (lambda (_wins)
                (push (list :pt (point)
                            :ws (window-start)
                            :posn (condition-case err
                                      (let ((p (posn-at-point)))
                                        (if p
                                            (list :ok (posn-point p) (posn-x-y p))
                                          :nil-posn))
                                    (error (list :err err))))
                      seen)))
        (set-window-start nil start20)
        (goto-char off70)
        (redisplay t)
        (setq pre-redisplay-function nil)
        (list :start (window-start)
              :point (point)
              :seen (nreverse seen)))
    "#;
    let gnu = run_force_start_case(neomacs_tui_tests::oracle::gnu_oracle_program(), true, body);
    let neo = run_force_start_case(neomacs_tui_tests::neomacs_binary(), false, body);

    assert!(
        gnu.report.contains(":ok"),
        "GNU 31.1 pre-redisplay-function should observe a non-nil posn-at-point after clamp; got: {}",
        gnu.report
    );
    assert_eq!(neo.report, gnu.report, "Elisp state diverged from GNU 31.1");
    assert_raw_terminal_snapshots_eq(
        "force-start-pre-redisplay-posn-at-point",
        &gnu.snap,
        &neo.snap,
    );
    assert_eq!(
        neo.cursor, gnu.cursor,
        "Terminal cursor diverged from GNU 31.1"
    );
}

#[test]
fn force_start_invisible_text_skip_matches_gnu() {
    // GNU `redisplay_window` `force_start` invisible-text skip
    // (`src/xdisp.c:20774-20804, 20866-20872`): when point did not appear on a
    // forced start and sits in invisible text, GNU targets the fully visible
    // row containing `next-single-char-property-change (PT, 'invisible)` (or
    // falls back to the middle of the window when that position is not on a
    // fully visible row).
    let body = r#"
      (let ((cases nil))
        (dolist (kind '(text-prop overlay ellipsis before-string adjacent-diff))
          (with-current-buffer (get-buffer-create (format "*fs-invis-%s*" kind))
            (erase-buffer)
            (setq-local buffer-invisibility-spec
                        (cond ((eq kind 'ellipsis) '((fold . t)))
                              ((eq kind 'adjacent-diff) '(a b))
                              (t t)))
            (dotimes (i 60)
              (insert (format "line-%02d-abcdefghij\n" i)))
            (switch-to-buffer (current-buffer))
            (delete-other-windows)
            (goto-char (point-min))
            (redisplay t)
            (let ((p2 (save-excursion (goto-char (point-min)) (forward-line 2) (point)))
                  (p3 (save-excursion (goto-char (point-min)) (forward-line 3) (+ (point) 5)))
                  (p5 (save-excursion (goto-char (point-min)) (forward-line 5) (point)))
                  (p6 (save-excursion (goto-char (point-min)) (forward-line 6) (point)))
                  (p10 (save-excursion (goto-char (point-min)) (forward-line 10) (point))))
              (cond
               ((eq kind 'text-prop)
                (put-text-property p2 p10 'invisible t))
               ((eq kind 'overlay)
                (overlay-put (make-overlay p2 p10) 'invisible t))
               ((eq kind 'ellipsis)
                (put-text-property p2 p10 'invisible 'fold))
               ((eq kind 'before-string)
                (put-text-property p2 p10 'invisible t)
                (overlay-put (make-overlay p6 p6) 'before-string "HDR0\nHDR1\nHDR2\n"))
               ((eq kind 'adjacent-diff)
                (put-text-property p2 p5 'invisible 'a)
                (put-text-property p5 p10 'invisible 'b)))
              (set-window-start nil p6)
              (goto-char p3)
              (redisplay t)
              (push (list kind :ws (window-start) :pt (point)) cases))))
        ;; Leave the multiline before-string case displayed on screen for the
        ;; final cell+cursor snapshot comparison.
        (switch-to-buffer "*fs-invis-before-string*")
        (redisplay t)
        (nreverse cases))
    "#;
    let gnu = run_force_start_case(neomacs_tui_tests::oracle::gnu_oracle_program(), true, body);
    let neo = run_force_start_case(neomacs_tui_tests::neomacs_binary(), false, body);

    assert_eq!(neo.report, gnu.report, "Elisp state diverged from GNU 31.1");
    assert_raw_terminal_snapshots_eq("force-start-invisible-text-skip", &gnu.snap, &neo.snap);
    assert_eq!(
        neo.cursor, gnu.cursor,
        "Terminal cursor diverged from GNU 31.1"
    );
}

#[test]
fn force_start_non_selected_window_pre_redisplay_matches_gnu() {
    // GNU `redisplay_window` (`src/xdisp.c:20555, 20871-20903, 21607-21633`):
    // 1. Non-selected window with another buffer runs that buffer's local
    //    `pre-redisplay-function` in `w2`'s buffer with temp PT = clamped point,
    //    then restores `buf2`'s own point.
    // 2. Non-selected window sharing the SAME buffer runs `pre-redisplay-function`
    //    with temp PT = clamped point, renders edits made by the hook, and
    //    restores the selected window's point.
    // 3. Selected window redisplayed inside `(with-current-buffer other ...)`
    //    runs `buf1`'s hook in `buf1` with temp PT = clamped point and restores
    //    `buf1`'s own point afterward.
    let body = r#"
      (let* ((w1 (selected-window))
             (buf1 (current-buffer))
             (w2 (split-window-below))
             (buf2 (get-buffer-create "*fs-non-sel-buf2*"))
             (other (get-buffer-create "*fs-other-buf*"))
             (log1 nil)
             (did2 nil)
             (log2 nil)
             (log3 nil))
        (with-current-buffer buf2
          (erase-buffer)
          (dotimes (i 60)
            (insert (format "b2-line-%02d-abcdefghij\n" i)))
          (goto-char (point-min)))
        (with-current-buffer other
          (erase-buffer)
          (insert "other-buffer\n"))

        ;; Case 1: non-selected window displaying buf2 with buffer-local hook.
        (set-window-buffer w2 buf2)
        (select-window w1)
        (redisplay t)
        (let ((b2-p20 (with-current-buffer buf2
                        (save-excursion (goto-char (point-min)) (forward-line 20) (point))))
              (b2-p50 (with-current-buffer buf2
                        (save-excursion (goto-char (point-min)) (forward-line 50) (point)))))
          (with-current-buffer buf2
            (setq-local pre-redisplay-function
                        (lambda (wins)
                          (push (list (eq (current-buffer) buf2)
                                      (eq (car wins) w2)
                                      (point)
                                      (window-point w2))
                                log1))))
          (set-window-start w2 b2-p20)
          (set-window-point w2 b2-p50)
          (redisplay t)
          (with-current-buffer buf2 (setq-local pre-redisplay-function nil)))

        ;; Case 3: selected window redisplayed from another current buffer.
        (let ((p20 (save-excursion (goto-char (point-min)) (forward-line 20) (point)))
              (p50 (save-excursion (goto-char (point-min)) (forward-line 50) (point))))
          (setq-local pre-redisplay-function
                      (lambda (wins)
                        (when (eq (car wins) w1)
                          (push (list (eq (current-buffer) buf1) (point)) log3))))
          (set-window-start w1 p20)
          (goto-char p50)
          (with-current-buffer other (redisplay t))
          (setq-local pre-redisplay-function nil))
        (let ((case3-buf1-pt (with-current-buffer buf1 (point))))
          ;; Case 2: non-selected window sharing buf1 with editing hook (kept on
          ;; screen for final snapshot comparison).
          (set-window-buffer w2 buf1)
          (select-window w1)
          (goto-char (point-min))
          (set-window-start w1 (point-min))
          (redisplay t)
          (let ((p20 (save-excursion (goto-char (point-min)) (forward-line 20) (point)))
                (p50 (save-excursion (goto-char (point-min)) (forward-line 50) (point))))
            (setq-local pre-redisplay-function
                        (lambda (wins)
                          (when (eq (car wins) w2)
                            (push (list (point) (window-point w2)) log2)
                            (when (and (not did2) (>= (point) p20) (< (point) p50))
                              (setq did2 t)
                              (save-excursion (insert "W2MARK:"))))))
            (set-window-start w2 p20)
            (set-window-point w2 p50)
            (redisplay t)
            (setq-local pre-redisplay-function nil))
          (list :case1-buf2-pt (with-current-buffer buf2 (point))
                :case1-log (nreverse log1)
                :case2-w1-pt (point)
                :case2-w2-pt (window-point w2)
                :case2-did did2
                :case2-log (nreverse log2)
                :case3-buf1-pt case3-buf1-pt
                :case3-log (nreverse log3))))
    "#;
    let gnu = run_force_start_case(neomacs_tui_tests::oracle::gnu_oracle_program(), true, body);
    let neo = run_force_start_case(neomacs_tui_tests::neomacs_binary(), false, body);

    assert!(
        gnu.rows.iter().any(|r| r.contains("W2MARK:")),
        "GNU 31.1 must render W2MARK: inserted in non-selected window; got:\n{}",
        gnu.rows.join("\n")
    );
    assert_eq!(neo.report, gnu.report, "Elisp state diverged from GNU 31.1");
    assert_raw_terminal_snapshots_eq(
        "force-start-non-selected-pre-redisplay",
        &gnu.snap,
        &neo.snap,
    );
    assert_eq!(
        neo.cursor, gnu.cursor,
        "Terminal cursor diverged from GNU 31.1"
    );
}

/// GH #914 oracle test:
/// Selected window `w1` displaying `buf1` is redisplayed while `other` is the
/// current buffer, and `buf1`'s buffer-local `pre-redisplay-function` dirties
/// `buf1` when `force_start` clamps point into the viewport.
///
/// GNU `redisplay_window` (`src/xdisp.c:20555, 20866-20903, 21607-21633`):
/// 1. Retries `try_window(startp)` with temporary `PT` at the clamped row,
///    so `(window-start w1)` stays at `p20` (NOT recentered to `opoint`).
/// 2. Keeps temporary `PT` at the clamped row through the rest of `w1`'s
///    redisplay (so mode-line `:eval (point)` and `%l` see the clamped point).
/// 3. Restores `buf1`'s `opoint` (`p60`) at the end of `redisplay_window`.
#[test]
fn force_start_selected_window_other_buffer_dirty_hook_keeps_window_start_like_gnu() {
    let body = r#"
      (let* ((buf1 (current-buffer))
             (w1 (selected-window))
             (other (get-buffer-create "*fs-case3-other*"))
             (did nil)
             (log nil)
             (ml-log nil))
        (erase-buffer)
        (dotimes (i 80)
          (insert (format "c3-line-%02d-abcdefghij\n" i)))
        (goto-char (point-min))
        (setq-local mode-line-format
                    '(" " (:eval (progn (push (point) ml-log)
                                        (format "MLPT=%d" (point)))) " L=%l "))
        (with-current-buffer other
          (erase-buffer)
          (insert "other-buffer\n"))
        (redisplay t)
        (setq ml-log nil)
        (let ((p20 (save-excursion (goto-char (point-min)) (forward-line 20) (point)))
              (p60 (save-excursion (goto-char (point-min)) (forward-line 60) (point))))
          (setq-local pre-redisplay-function
                      (lambda (wins)
                        (when (eq (car wins) w1)
                          (push (list (eq (current-buffer) buf1) (point)) log)
                          (when (and (not did) (>= (point) p20) (< (point) p60))
                            (setq did t)
                            (save-excursion (insert "C3MARK:"))))))
          (set-window-start w1 p20)
          (goto-char p60)
          (with-current-buffer other (redisplay t))
          (setq-local pre-redisplay-function nil)
          (let ((w1-start (window-start w1))
                (buf1-pt (with-current-buffer buf1 (point)))
                (ml-seen (nreverse ml-log)))
            ;; Keep the clamped viewport visible across the harness's final
            ;; `(message "RC1-ORACLE-READY")` redisplay so the terminal snapshot
            ;; also compares the rendered `C3MARK:` line.
            (goto-char w1-start)
            (redisplay t)
            (list :w1-start w1-start
                  :expected-p20 p20
                  :buf1-pt buf1-pt
                  :did did
                  :log (nreverse log)
                  :ml-seen ml-seen))))
    "#;
    let gnu = run_force_start_case(neomacs_tui_tests::oracle::gnu_oracle_program(), true, body);
    let neo = run_force_start_case(neomacs_tui_tests::neomacs_binary(), false, body);

    assert!(
        gnu.rows.iter().any(|r| r.contains("C3MARK:")),
        "GNU 31.1 must render C3MARK: inserted by dirtying pre-redisplay-function; got:\n{}",
        gnu.rows.join("\n")
    );
    assert_eq!(neo.report, gnu.report, "Elisp state diverged from GNU 31.1");
    assert_raw_terminal_snapshots_eq(
        "force-start-selected-other-buffer-dirty-hook",
        &gnu.snap,
        &neo.snap,
    );
    assert_eq!(
        neo.cursor, gnu.cursor,
        "Terminal cursor diverged from GNU 31.1"
    );
}
