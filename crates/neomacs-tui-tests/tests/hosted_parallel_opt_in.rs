//! Step 11 P3 hosted TUI end-to-end tests (zero `NEOVM_PARALLEL_HOSTED` env):
//! 1. Condition 2 (zero-opt-in identity): a real hosted `-nw -Q` TUI session
//!    that runs `make-thread` (and never calls `neomacs-make-parallel-thread`)
//!    keeps `(neomacs-parallel-stats) == nil` (zero keeper threads).
//! 2. Condition 1/3/5 (hosted opt-in admission): a real hosted `-nw -Q` TUI
//!    session calling `neomacs-make-parallel-thread` upgrades at the next
//!    quiescent `BetweenCommands` boundary without any env var, admits a real
//!    parallel owner (`neomacs-thread-parallel-p` == `t`), runs
//!    `accept-process-output` on a parallel owner (P2b), and exposes the
//!    Step 2/12 legacy JIT caveat in `(documentation 'neomacs-make-parallel-thread)`.

use neomacs_tui_tests::{TuiLaunch, TuiSession};
use std::{fs, path::PathBuf, time::Duration};

fn neomacs_bin() -> PathBuf {
    let root = neomacs_infra::workspace_root();
    std::env::var_os("NEOMACS_TUI_NEOMACS_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"))
}

#[test]
fn hosted_tui_make_thread_only_keeps_parallel_era_inactive() {
    let artifacts = neomacs_test_env::TestScratchDir::bounded("p3-tui-zero-optin")
        .expect("create bounded TUI artifacts");
    let control = artifacts.path().to_path_buf();
    fs::create_dir_all(control.join("home/.emacs.d")).unwrap();
    fs::create_dir_all(control.join("tmp")).unwrap();
    let result_path = control.join("result.txt");
    let init_el = control.join("init.el");
    fs::write(
        &init_el,
        format!(
            r#";; -*- lexical-binding: t -*-
(progn
  (setq inhibit-startup-screen t)
  (switch-to-buffer "*scratch*")
  (erase-buffer)
  (global-set-key (kbd "a")
    (lambda ()
      (interactive)
      (let* ((th (make-thread (lambda () (+ 40 2)) "tui-zero-optin"))
             (joined (thread-join th))
             (res (list joined
                        (neomacs-thread-parallel-p th)
                        (neomacs-parallel-stats))))
        (with-temp-file {result_path:?}
          (insert (prin1-to-string res)))
        (with-current-buffer "*scratch*"
          (erase-buffer)
          (insert "P3-TUI-ZERO-OPTIN-DONE")))))
  (insert "P3-TUI-READY"))
"#
        ),
    )
    .unwrap();

    let launch = TuiLaunch::new(neomacs_bin().into_os_string())
        .args(["-nw", "-Q"])
        .env("HOME", control.join("home").into_os_string())
        .env("TMPDIR", control.join("tmp").into_os_string())
        .env("RUST_LOG", "warn")
        .env(
            "NEOMACS_LOG_FILE",
            control.join("neomacs.log").into_os_string(),
        )
        .arg("-l")
        .arg(init_el.into_os_string());
    let mut session = TuiSession::spawn_launch(launch, "NEO-P3-ZERO-OPTIN");
    session
        .read_until(Duration::from_secs(20), |grid| {
            grid.iter().any(|line| line.contains("P3-TUI-READY"))
        })
        .require();
    assert!(
        session
            .text_grid()
            .iter()
            .any(|line| line.contains("P3-TUI-READY")),
        "TUI failed to become ready\n{}",
        String::from_utf8_lossy(session.recent_output())
    );

    session.send_key("a");
    session
        .read_until(Duration::from_secs(20), |grid| {
            grid.iter()
                .any(|line| line.contains("P3-TUI-ZERO-OPTIN-DONE"))
        })
        .require();
    assert!(
        session
            .text_grid()
            .iter()
            .any(|line| line.contains("P3-TUI-ZERO-OPTIN-DONE")),
        "TUI zero-opt-in command failed to complete\n{}",
        String::from_utf8_lossy(session.recent_output())
    );
    let result = fs::read_to_string(&result_path).expect("result.txt written");
    assert_eq!(
        result.trim(),
        "(42 nil nil)",
        "make-thread-only hosted TUI must keep parallel era Inactive (0 keeper threads)"
    );
}

#[test]
fn hosted_tui_opt_in_parallel_thread_admits_without_env_and_runs_process_wait() {
    let artifacts = neomacs_test_env::TestScratchDir::bounded("p3-tui-optin")
        .expect("create bounded TUI artifacts");
    let control = artifacts.path().to_path_buf();
    fs::create_dir_all(control.join("home/.emacs.d")).unwrap();
    fs::create_dir_all(control.join("tmp")).unwrap();
    let result_path = control.join("result.txt");
    let gap_result_path = control.join("gap-result.txt");
    let wait_key_path = control.join("wait-key.flag");
    let wait_mini_path = control.join("wait-mini.flag");
    let init_el = control.join("init.el");
    fs::write(
        &init_el,
        format!(
            r#";; -*- lexical-binding: t -*-
(progn
  (setq inhibit-startup-screen t)
  (switch-to-buffer "*scratch*")
  (erase-buffer)
  (global-set-key (kbd "a")
    (lambda ()
      (interactive)
      ;; First mid-command opt-in arms PendingUpgrade for the next BetweenCommands.
      (let ((warm (neomacs-make-parallel-thread (lambda () (+ 40 2)) "tui-p3-warm")))
        (setq p3-warm-res (list (thread-join warm) (neomacs-thread-parallel-p warm))))
      (with-current-buffer "*scratch*"
        (erase-buffer)
        (insert "P3-TUI-ARMED"))))
  (global-set-key (kbd "b")
    (lambda ()
      (interactive)
      ;; Quiescent BetweenCommands before this command opened the hosted parallel era.
      (let* ((th (neomacs-make-parallel-thread (lambda () (+ 40 2)) "tui-p3-par"))
             (joined (thread-join th))
             (par-p (neomacs-thread-parallel-p th))
             (proc-res
              (let ((got ""))
                (let* ((p (make-process
                           :name "p3-tui-proc"
                           :command '("sh" "-c" "printf 'p3-ok\\n'")
                           :connection-type 'pipe
                           :noquery t
                           :filter (lambda (_p chunk) (setq got (concat got chunk)))))
                       (pw (neomacs-make-parallel-thread
                            (lambda ()
                              (set-process-thread p (current-thread))
                              (let ((n 0))
                                (while (and (< n 40) (not (string= got "p3-ok\n")))
                                  (accept-process-output p 0.1)
                                  (setq n (1+ n))))
                              got)
                            "tui-p3-proc-par")))
                  (list (neomacs-thread-parallel-p pw) (thread-join pw)))))
             (doc (documentation 'neomacs-make-parallel-thread t))
             (doc-ok (and (stringp doc)
                          (string-match-p "legacy serial JIT" doc)
                          t))
             (res (list p3-warm-res
                        (list joined par-p)
                        proc-res
                        (and (neomacs-parallel-stats) t)
                        doc-ok)))
        (with-temp-file {result_path:?}
          (insert (prin1-to-string res)))
        (with-current-buffer "*scratch*"
          (erase-buffer)
          (insert "P3-TUI-OPTIN-DONE")))))
  (global-set-key (kbd "c")
    (lambda ()
      (interactive)
      ;; Review gaps: TERMINAL_MANAGER subrs, hosted timer in sit-for, and
      ;; real-key read-event + read-from-minibuffer on a parallel owner.
      (let* ((term-th
              (neomacs-make-parallel-thread
               (lambda ()
                 (set-terminal-parameter nil 'p3-par-key 'p3-par-val)
                 (send-string-to-terminal "")
                 (list (terminal-parameter nil 'p3-par-key)
                       (terminal-live-p (frame-terminal))))
               "tui-p3-term"))
             (term-res (list (neomacs-thread-parallel-p term-th) (thread-join term-th)))
             (timer-fired nil)
             (sit-for-active nil)
             (timer-th
              (neomacs-make-parallel-thread
               (lambda ()
                 (let ((owner (current-thread)))
                   (run-with-timer
                    0.04 nil
                    (lambda ()
                      (setq timer-fired
                            (list 'fired
                                  sit-for-active
                                  (neomacs-thread-parallel-p (current-thread))
                                  (eq (current-thread) owner)))))
                   (let ((n 0))
                     (while (and (< n 20) (null timer-fired))
                       (setq sit-for-active t)
                       (unwind-protect
                           (sit-for 0.05)
                         (setq sit-for-active nil))
                       (setq n (1+ n))))
                   timer-fired))
               "tui-p3-timer"))
             (timer-res (list (neomacs-thread-parallel-p timer-th) (thread-join timer-th)))
             (kbd-th
              (neomacs-make-parallel-thread
               (lambda ()
                 (with-temp-file {wait_key_path:?} (insert "ready\n"))
                 (let* ((ev (read-event nil nil 5.0))
                        (mb (progn
                              (with-temp-file {wait_mini_path:?} (insert "ready\n"))
                              (read-from-minibuffer "P3> "))))
                   (list ev mb)))
               "tui-p3-kbd"))
             (kbd-res (list (neomacs-thread-parallel-p kbd-th) (thread-join kbd-th)))
             (gap-res (list term-res timer-res kbd-res)))
        (with-temp-file {gap_result_path:?}
          (insert (prin1-to-string gap-res)))
        (with-current-buffer "*scratch*"
          (erase-buffer)
          (insert "P3-TUI-GAPS-DONE")))))
  (insert "P3-TUI-READY"))
"#
        ),
    )
    .unwrap();

    let launch = TuiLaunch::new(neomacs_bin().into_os_string())
        .args(["-nw", "-Q"])
        .env("HOME", control.join("home").into_os_string())
        .env("TMPDIR", control.join("tmp").into_os_string())
        .env("RUST_LOG", "warn")
        .env(
            "NEOMACS_LOG_FILE",
            control.join("neomacs.log").into_os_string(),
        )
        .arg("-l")
        .arg(init_el.into_os_string());
    let mut session = TuiSession::spawn_launch(launch, "NEO-P3-OPTIN");
    session
        .read_until(Duration::from_secs(20), |grid| {
            grid.iter().any(|line| line.contains("P3-TUI-READY"))
        })
        .require();
    assert!(
        session
            .text_grid()
            .iter()
            .any(|line| line.contains("P3-TUI-READY")),
        "TUI failed to become ready\n{}",
        String::from_utf8_lossy(session.recent_output())
    );

    session.send_key("a");
    session
        .read_until(Duration::from_secs(20), |grid| {
            grid.iter().any(|line| line.contains("P3-TUI-ARMED"))
        })
        .require();
    assert!(
        session
            .text_grid()
            .iter()
            .any(|line| line.contains("P3-TUI-ARMED")),
        "TUI opt-in arm command failed\n{}",
        String::from_utf8_lossy(session.recent_output())
    );

    session.send_key("b");
    session
        .read_until(Duration::from_secs(20), |grid| {
            grid.iter().any(|line| line.contains("P3-TUI-OPTIN-DONE"))
        })
        .require();
    assert!(
        session
            .text_grid()
            .iter()
            .any(|line| line.contains("P3-TUI-OPTIN-DONE")),
        "TUI hosted parallel command failed\n{}",
        String::from_utf8_lossy(session.recent_output())
    );
    let result = fs::read_to_string(&result_path).expect("result.txt written");
    assert_eq!(
        result.trim(),
        "((42 nil) (42 t) (t \"p3-ok\n\") t t)",
        "hosted TUI must admit opt-in parallel threads after BetweenCommands with zero env var"
    );

    // Exercise the 3 review-gap paths on real admitted parallel owners:
    // 1) TERMINAL_MANAGER subrs (set-terminal-parameter, terminal-parameter, send-string-to-terminal)
    // 2) Hosted timer firing inside sit-for on a parallel owner
    // 3) Real-key read-event and read-from-minibuffer (recursive-edit) on a parallel owner
    session.send_key("c");
    session
        .read_until(Duration::from_secs(20), |_| wait_key_path.exists())
        .require();
    assert!(
        wait_key_path.exists(),
        "parallel owner failed to reach read-event\n{}",
        String::from_utf8_lossy(session.recent_output())
    );
    session.send_key("z");
    session
        .read_until(Duration::from_secs(20), |grid| {
            wait_mini_path.exists() && grid.iter().any(|line| line.contains("P3>"))
        })
        .require();
    assert!(
        wait_mini_path.exists(),
        "parallel owner failed to reach read-from-minibuffer\n{}",
        String::from_utf8_lossy(session.recent_output())
    );
    session.send_key("h");
    session.send_key("i");
    session.send_key("Enter");
    session
        .read_until(Duration::from_secs(20), |grid| {
            grid.iter().any(|line| line.contains("P3-TUI-GAPS-DONE"))
        })
        .require();
    assert!(
        session
            .text_grid()
            .iter()
            .any(|line| line.contains("P3-TUI-GAPS-DONE")),
        "parallel owner gap probes failed to complete\n{}",
        String::from_utf8_lossy(session.recent_output())
    );
    let gap_result = fs::read_to_string(&gap_result_path).expect("gap-result.txt written");
    assert_eq!(
        gap_result.trim(),
        "((t (p3-par-val t)) (t (fired t t t)) (t (122 \"hi\")))",
        "hosted TUI parallel owner must support TERMINAL_MANAGER subrs, timers firing inside sit-for on the owner, read-event, and read-from-minibuffer"
    );
}
