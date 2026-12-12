//! Paired GNU 31.1 / Neomacs GUI oracle rows for Option A (`quit_char` single
//! representation, `src/keyboard.c:3787-3836, 2794-2838`):
//!
//! 1. Single-threaded busy main loop interrupted by a real X11 `C-g`:
//!    interrupts once (`(quit)`), never runs `keyboard-quit`, never prints
//!    `"Quit"` to `*Messages*`, does not record `C-g` in `recent-keys`, and
//!    self-inserts a follow-up `"y"` key.
//! 2. Busy worker (`cg-busy-worker.el` twin) interrupted by a real X11 `C-g`:
//!    worker catches `(quit)` and exits (`worker_live == false`), main never
//!    runs `keyboard-quit` or prints `"Quit"` to `*Messages*`, and main
//!    self-inserts a follow-up `"y"` key.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{DisplayHarness, DisplaySession, GuiBackend, HangCap, run_input_tool};
use serde_json::Value as JsonValue;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn neomacs_binary(root: &Path) -> PathBuf {
    std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"))
}

fn gnu_oracle_binary() -> PathBuf {
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GNU 31.1 GUI oracle"
    );
    oracle.executable_path().to_path_buf()
}

fn scenario_dir(_root: &Path, name: &str) -> neomacs_test_env::TestScratchDir {
    let dir = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-cg-single-representation-gui-oracle-{name}"
    ))
    .expect("create owned GUI scratch");
    fs::create_dir_all(&dir).expect("create cg option-a artifact directory");
    dir
}

fn wait_until<T>(
    cap: &HangCap,
    label: &str,
    artifacts: &Path,
    mut probe: impl FnMut() -> Option<T>,
) -> T {
    loop {
        if let Some(value) = probe() {
            return value;
        }
        cap.assert_not_expired(format!("{label}; artifacts: {}", artifacts.display()));
        thread::sleep(Duration::from_millis(25));
    }
}

fn wait_for_exit(cap: &HangCap, label: &str, artifacts: &Path, child: &mut ChildGuard) {
    let status = wait_until(cap, label, artifacts, || child.0.try_wait().unwrap());
    if !status.success() {
        let stderr = fs::read_to_string(artifacts.join("stderr.log")).unwrap_or_default();
        panic!(
            "{label} failed with {status}; artifacts: {}\n--- stderr ---\n{stderr}",
            artifacts.display()
        );
    }
}

fn x11_tool_output(session: &DisplaySession, tool: &str, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new(tool);
    cmd.args(args)
        .envs(session.env().iter().map(|(k, v)| (k, v)));
    let output = run_input_tool(cmd, Duration::from_secs(15));
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn wait_for_x11_window(
    cap: &HangCap,
    session: &DisplaySession,
    artifacts: &Path,
    child: &mut ChildGuard,
) -> String {
    wait_until(cap, "X11 editor window", artifacts, || {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "editor exited before its X11 window appeared; artifacts: {}",
            artifacts.display()
        );
        let out = x11_tool_output(
            session,
            "xdotool",
            &["search", "--onlyvisible", "--name", "."],
        )?;
        out.lines()
            .last()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
    })
}

fn send_x11_keys(session: &DisplaySession, window_id: &str, focus: bool, key: &str) {
    let mut cmd = Command::new("xdotool");
    cmd.envs(session.env().iter().map(|(k, v)| (k, v)));
    if focus {
        cmd.args(["windowfocus", "--sync", window_id]);
    }
    cmd.args(["key", "--clearmodifiers", "--window", window_id, key]);
    let output = run_input_tool(cmd, Duration::from_secs(15));
    assert!(
        output.status.success(),
        "xdotool key {key:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

const BUSY_MAIN_PROBE_EL: &str = r#";;; -*- lexical-binding: t; -*-
(require 'json)
(setq inhibit-startup-screen t)

(let* ((ready-file (getenv "CG_OPT_A_READY"))
       (caught-file (getenv "CG_OPT_A_CAUGHT"))
       (result-file (getenv "CG_OPT_A_RESULT"))
       (busy-status "unset")
       (busy-err "")
       (rk-has-cg nil)
       (kq-count 0)
       (pmax 0)
       (done-sent nil))
  (advice-add 'keyboard-quit :before
              (lambda () (setq kq-count (1+ kq-count))))
  (with-current-buffer "*Messages*"
    (let ((inhibit-read-only t))
      (erase-buffer)))
  (run-at-time
   0.25 nil
   (lambda ()
     (with-current-buffer "*scratch*"
       (goto-char (point-max))
       (setq pmax (point-max)))
     (let ((inhibit-quit nil)
           (wt0 (float-time))
           (n 0))
       (clear-this-command-keys t)
       (write-region "ready\n" nil ready-file nil 'silent)
       (condition-case err
           (progn
             (while (< (- (float-time) wt0) 5.0)
               (setq n (1+ n)))
             (setq busy-status "completed"))
         (quit
          (setq busy-status "quit"
                busy-err (format "%S" err)
                rk-has-cg (and (seq-position (recent-keys) 7) t))))
       (write-region "caught\n" nil caught-file nil 'silent))))
  (add-hook
   'post-command-hook
   (lambda ()
     (when (and (not done-sent)
                (string= busy-status "quit")
                (equal (with-current-buffer "*scratch*"
                         (buffer-substring-no-properties pmax (point-max)))
                       "y"))
       (setq done-sent t)
       (run-at-time
        0.05 nil
        (lambda ()
          (let* ((quit-msg
                  (with-current-buffer "*Messages*"
                    (save-excursion
                      (goto-char (point-min))
                      (and (search-forward "Quit" nil t) t))))
                 (payload
                  `((busy_status . ,busy-status)
                    (busy_err . ,busy-err)
                    (rk_has_cg . ,(if rk-has-cg t :json-false))
                    (kq_count . ,kq-count)
                    (quit_msg . ,(if quit-msg t :json-false))
                    (main_inserted . ,(with-current-buffer "*scratch*"
                                        (buffer-substring-no-properties pmax (point-max)))))))
            (write-region (json-encode payload) nil result-file nil 'silent)
            (kill-emacs 0)))))))
  (run-at-time
   10.0 nil
   (lambda ()
     (unless done-sent
       (let* ((quit-msg
               (with-current-buffer "*Messages*"
                 (save-excursion
                   (goto-char (point-min))
                   (and (search-forward "Quit" nil t) t))))
              (payload
               `((busy_status . ,busy-status)
                 (busy_err . ,busy-err)
                 (rk_has_cg . ,(if rk-has-cg t :json-false))
                 (kq_count . ,kq-count)
                 (quit_msg . ,(if quit-msg t :json-false))
                 (main_inserted . ,(with-current-buffer "*scratch*"
                                     (buffer-substring-no-properties pmax (point-max)))))))
         (write-region (json-encode payload) nil result-file nil 'silent)
         (kill-emacs 0))))))
"#;

const BUSY_WORKER_PROBE_EL: &str = r#";;; -*- lexical-binding: t; -*-
(require 'json)
(setq inhibit-startup-screen t)

(let* ((ready-file (getenv "CG_OPT_A_READY"))
       (caught-file (getenv "CG_OPT_A_CAUGHT"))
       (result-file (getenv "CG_OPT_A_RESULT"))
       (worker-status "unset")
       (worker-err "")
       (worker-thread nil)
       (kq-count 0)
       (pmax 0)
       (done-sent nil))
  (advice-add 'keyboard-quit :before
              (lambda () (setq kq-count (1+ kq-count))))
  (with-current-buffer "*Messages*"
    (let ((inhibit-read-only t))
      (erase-buffer)))
  (run-at-time
   0.25 nil
   (lambda ()
     (with-current-buffer "*scratch*"
       (goto-char (point-max))
       (setq pmax (point-max)))
     (setq worker-thread
           (make-thread
            (lambda ()
              (condition-case err
                  (let ((n 0))
                    (write-region "ready\n" nil ready-file nil 'silent)
                    (while t
                      (setq n (1+ n))))
                (quit
                 (setq worker-status "quit"
                       worker-err (format "%S" err))))
              (write-region "caught\n" nil caught-file nil 'silent))
            "cg-opt-a-worker"))))
  (add-hook
   'post-command-hook
   (lambda ()
     (when (and (not done-sent)
                (string= worker-status "quit")
                (equal (with-current-buffer "*scratch*"
                         (buffer-substring-no-properties pmax (point-max)))
                       "y"))
       (setq done-sent t)
       (run-at-time
        0.05 nil
        (lambda ()
          (let* ((quit-msg
                  (with-current-buffer "*Messages*"
                    (save-excursion
                      (goto-char (point-min))
                      (and (search-forward "Quit" nil t) t))))
                 (payload
                  `((worker_status . ,worker-status)
                    (worker_err . ,worker-err)
                    (worker_live . ,(if (and worker-thread (thread-live-p worker-thread))
                                        t
                                      :json-false))
                    (kq_count . ,kq-count)
                    (quit_msg . ,(if quit-msg t :json-false))
                    (main_inserted . ,(with-current-buffer "*scratch*"
                                        (buffer-substring-no-properties pmax (point-max)))))))
            (write-region (json-encode payload) nil result-file nil 'silent)
            (kill-emacs 0)))))))
  (run-at-time
   10.0 nil
   (lambda ()
     (unless done-sent
       (let* ((quit-msg
               (with-current-buffer "*Messages*"
                 (save-excursion
                   (goto-char (point-min))
                   (and (search-forward "Quit" nil t) t))))
              (payload
               `((worker_status . ,worker-status)
                 (worker_err . ,worker-err)
                 (worker_live . ,(if (and worker-thread (thread-live-p worker-thread))
                                     t
                                   :json-false))
                 (kq_count . ,kq-count)
                 (quit_msg . ,(if quit-msg t :json-false))
                 (main_inserted . ,(with-current-buffer "*scratch*"
                                     (buffer-substring-no-properties pmax (point-max)))))))
         (write-region (json-encode payload) nil result-file nil 'silent)
         (kill-emacs 0))))))
"#;

#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn run_gui_probe(
    binary: &Path,
    label: &str,
    elisp: &str,
    run_scratch: &mut Vec<neomacs_test_env::TestScratchDir>,
) -> JsonValue {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf();
    let artifacts = scenario_dir(&root, label);
    run_scratch.push(artifacts.clone());
    let script_path = artifacts.join("probe.el");
    let ready_path = artifacts.join("ready");
    let caught_path = artifacts.join("caught");
    let result_path = artifacts.join("result.json");
    fs::write(&script_path, elisp).expect("write probe.el");

    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .expect("start headless Xvfb");
    let cap = HangCap::from_secs(25);

    let mut cmd = Command::new(binary);
    cmd.args(["-Q", "-l"])
        .arg(&script_path)
        .envs(session.env().iter().map(|(k, v)| (k, v)))
        .env("GDK_BACKEND", "x11")
        .env("GSETTINGS_BACKEND", "memory")
        .env("NEOVM_THREADS", "green")
        .env("CG_OPT_A_READY", &ready_path)
        .env("CG_OPT_A_CAUGHT", &caught_path)
        .env("CG_OPT_A_RESULT", &result_path)
        .stdout(fs::File::create(artifacts.join("stdout.log")).unwrap())
        .stderr(fs::File::create(artifacts.join("stderr.log")).unwrap())
        .stdin(Stdio::null());
    let mut editor = ChildGuard(cmd.spawn().expect("spawn X11 editor"));

    let window_id = wait_for_x11_window(&cap, &session, &artifacts, &mut editor);
    wait_until(&cap, &format!("{label} ready"), &artifacts, || {
        ready_path.exists().then_some(())
    });

    send_x11_keys(&session, &window_id, true, "ctrl+g");

    wait_until(&cap, &format!("{label} caught quit"), &artifacts, || {
        caught_path.exists().then_some(())
    });

    send_x11_keys(&session, &window_id, false, "y");

    wait_for_exit(&cap, &format!("{label} exit"), &artifacts, &mut editor);

    let raw = fs::read_to_string(&result_path).expect("read result.json");
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("invalid JSON {raw:?}: {e}"))
}

#[test]
fn cg_busy_main_no_double_delivery_gui_oracle() {
    let mut run_scratch = Vec::new();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf();
    let gnu = run_gui_probe(
        &gnu_oracle_binary(),
        "busy-main-gnu",
        BUSY_MAIN_PROBE_EL,
        &mut run_scratch,
    );
    let neo = run_gui_probe(
        &neomacs_binary(&root),
        "busy-main-neo",
        BUSY_MAIN_PROBE_EL,
        &mut run_scratch,
    );

    assert_eq!(
        neo, gnu,
        "GUI busy-main C-g must match GNU 31.1 (no double-delivered keyboard-quit)"
    );
    assert_eq!(gnu["busy_status"], "quit", "{gnu}");
    assert_eq!(gnu["busy_err"], "(quit)", "{gnu}");
    assert_eq!(gnu["rk_has_cg"], JsonValue::Bool(false), "{gnu}");
    assert_eq!(gnu["kq_count"], 0, "{gnu}");
    assert_eq!(gnu["quit_msg"], JsonValue::Bool(false), "{gnu}");
    assert_eq!(gnu["main_inserted"], "y", "{gnu}");
}

#[test]
fn cg_busy_worker_no_double_delivery_gui_oracle() {
    let mut run_scratch = Vec::new();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf();
    let gnu = run_gui_probe(
        &gnu_oracle_binary(),
        "busy-worker-gnu",
        BUSY_WORKER_PROBE_EL,
        &mut run_scratch,
    );
    let neo = run_gui_probe(
        &neomacs_binary(&root),
        "busy-worker-neo",
        BUSY_WORKER_PROBE_EL,
        &mut run_scratch,
    );

    assert_eq!(
        neo, gnu,
        "GUI busy-worker C-g must match GNU 31.1 (no double-delivered keyboard-quit)"
    );
    assert_eq!(gnu["worker_status"], "quit", "{gnu}");
    assert_eq!(gnu["worker_err"], "(quit)", "{gnu}");
    assert_eq!(gnu["worker_live"], JsonValue::Bool(false), "{gnu}");
    assert_eq!(gnu["kq_count"], 0, "{gnu}");
    assert_eq!(gnu["quit_msg"], JsonValue::Bool(false), "{gnu}");
    assert_eq!(gnu["main_inserted"], "y", "{gnu}");
}
