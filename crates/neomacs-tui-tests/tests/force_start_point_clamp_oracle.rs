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
