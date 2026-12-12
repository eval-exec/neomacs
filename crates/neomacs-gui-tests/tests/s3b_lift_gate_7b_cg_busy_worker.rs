//! S3b hosted-Green lift-gate GUI row 7(b): `C-g` while a worker is BUSY
//! (CUT4C-PLAN §1 item 7(b), twinned from `tmp/v10x/r5-gnu-oracle/forms/cg-busy-worker.el`).
//!
//! Runs the real Neomacs GUI binary under `NEOVM_THREADS=green` on a private
//! headless Xvfb session, verifies that `make-thread` actually starts the
//! hosted Green runtime (carrier OS thread spawned: `inside_tasks > before_tasks`,
//! not Sim fallback), injects a single real X11 `C-g` while the worker is
//! spinning in a busy loop (unbounded, bounded, and periodically yielding
//! variants), and asserts the full GNU 31.1 7(b) single-representation contract:
//!   - the busy worker is interrupted promptly and catches `(quit)` (`worker_live == false`);
//!   - main does NOT receive a duplicate `keyboard-quit` (`kq_count == 0`,
//!     `"Quit"` absent from `*Messages*`);
//!   - main stays alive and self-inserts a follow-up `"y"` keypress.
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

fn scenario_dir(_root: &Path, name: &str) -> neomacs_test_env::TestScratchDir {
    let dir = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-s3b-lift-gate-7b-cg-busy-worker-{name}"
    ))
    .expect("create owned GUI scratch");
    fs::create_dir_all(&dir).expect("create s3b 7(b) artifact directory");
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
    wait_until(cap, "X11 Neomacs window", artifacts, || {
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

const BUSY_WORKER_PROBE_EL: &str = r#";;; -*- lexical-binding: t; -*-
(require 'json)
(setq inhibit-startup-screen t)

;; Keep Main idle in `read_char' for the whole press window.  A timer that
;; fires on Main makes Main the running Lisp thread, and by GNU's rule the
;; thread running Lisp owns a quit that lands then (src/process.c:5396-5402,
;; src/keyboard.c:4872-4874).  This row is about the other case: Main idle,
;; worker running.  The probe's own timers are created after this point.
(when (fboundp 'blink-cursor-mode) (blink-cursor-mode -1))
(when (fboundp 'global-eldoc-mode) (global-eldoc-mode -1))
(setq timer-list nil timer-idle-list nil)

(defun s3b-7b-task-count ()
  (length (directory-files "/proc/self/task" nil "\\`[0-9]+\\'")))

(let* ((variant (or (getenv "S3B_7B_VARIANT") "unbounded"))
       (loaded-file (getenv "S3B_7B_LOADED"))
       (ready-file (getenv "S3B_7B_READY"))
       (caught-file (getenv "S3B_7B_CAUGHT"))
       (result-file (getenv "S3B_7B_RESULT"))
       (before-tasks 0)
       (inside-tasks 0)
       (worker-status "unset")
       (worker-err "")
       (worker-elapsed-ms -1)
       (worker-thread nil)
       (kq-count 0)
       (pmax (with-current-buffer "*scratch*" (point-max)))
       (done-sent nil))
  (advice-add 'keyboard-quit :before
              (lambda (&rest _) (setq kq-count (1+ kq-count))))
  (let ((emit-result
         (lambda ()
           (let* ((messages (if (get-buffer "*Messages*")
                                (with-current-buffer "*Messages*"
                                  (buffer-substring-no-properties (point-min) (point-max)))
                              ""))
                  (quit-msg (let ((case-fold-search nil))
                              (if (string-match-p "Quit" messages) t :json-false)))
                  (payload
                   `((variant . ,variant)
                     (before_tasks . ,before-tasks)
                     (inside_tasks . ,inside-tasks)
                     (worker_status . ,worker-status)
                     (worker_err . ,worker-err)
                     (worker_elapsed_ms . ,worker-elapsed-ms)
                     (worker_live . ,(if (and worker-thread (thread-live-p worker-thread))
                                         t
                                       :json-false))
                     (kq_count . ,kq-count)
                     (quit_msg . ,quit-msg)
                     (messages . ,messages)
                     (main_inserted . ,(with-current-buffer "*scratch*"
                                         (buffer-substring-no-properties pmax (point-max)))))))
             (write-region (json-encode payload) nil result-file nil 'silent)
             (kill-emacs 0)))))
    (global-set-key
     "s"
     (lambda ()
       (interactive)
       (unless worker-thread
         (when (get-buffer "*Messages*")
           (with-current-buffer "*Messages*"
             (let ((inhibit-read-only t))
               (erase-buffer))))
         (with-current-buffer "*scratch*"
           (goto-char (point-max))
           (setq pmax (point-max)))
         (setq before-tasks (s3b-7b-task-count))
         (setq worker-thread
               (make-thread
                (lambda ()
                  (setq inside-tasks (s3b-7b-task-count))
                  (let ((wt0 (float-time)))
                    (condition-case err
                        (let ((n 0))
                          (write-region "ready\n" nil ready-file nil 'silent)
                          (cond
                           ((string= variant "bounded")
                            (while (< (- (float-time) wt0) 5.0)
                              (setq n (1+ n))))
                           ((string= variant "yielding")
                            (while (< (- (float-time) wt0) 5.0)
                              (setq n (1+ n))
                              (when (= (logand n 4095) 0)
                                (thread-yield))))
                           (t
                            (while t
                              (setq n (1+ n)))))
                          (setq worker-status "completed"
                                worker-elapsed-ms (round (* 1000 (- (float-time) wt0)))))
                      (quit
                       (setq worker-status "quit"
                             worker-err (format "%S" err)
                             worker-elapsed-ms (round (* 1000 (- (float-time) wt0)))))))
                  (write-region "caught\n" nil caught-file nil 'silent))
                "s3b-7b-busy")))))
    (add-hook
     'post-command-hook
     (lambda ()
       (when (and (not done-sent)
                  (string= worker-status "quit")
                  (equal (with-current-buffer "*scratch*"
                           (buffer-substring-no-properties pmax (point-max)))
                         "y"))
         (setq done-sent t)
         (run-at-time 0.05 nil emit-result))))
    (run-at-time
     10.0 nil
     (lambda ()
       (unless done-sent
         (setq done-sent t)
         (funcall emit-result))))
    (run-at-time
     0.1 nil
     (lambda ()
       (write-region "loaded\n" nil loaded-file nil 'silent)))))
"#;

#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn run_busy_worker_variant(variant: &str) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf();
    let artifacts = scenario_dir(&root, variant);
    let script_path = artifacts.join("probe.el");
    let loaded_path = artifacts.join("loaded");
    let ready_path = artifacts.join("ready");
    let caught_path = artifacts.join("caught");
    let result_path = artifacts.join("result.json");
    fs::write(&script_path, BUSY_WORKER_PROBE_EL).expect("write probe.el");

    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .expect("start headless Xvfb");
    let session = &session;
    let cap = HangCap::from_secs(25);

    let mut cmd = Command::new(neomacs_binary(&root));
    cmd.args(["-Q", "-l"])
        .arg(&script_path)
        .envs(session.env().iter().map(|(k, v)| (k, v)))
        .env("GDK_BACKEND", "x11")
        .env("GSETTINGS_BACKEND", "memory")
        .env("NEOVM_THREADS", "green")
        .env("S3B_7B_VARIANT", variant)
        .env("S3B_7B_LOADED", &loaded_path)
        .env("S3B_7B_READY", &ready_path)
        .env("S3B_7B_CAUGHT", &caught_path)
        .env("S3B_7B_RESULT", &result_path)
        .stdout(fs::File::create(artifacts.join("stdout.log")).unwrap())
        .stderr(fs::File::create(artifacts.join("stderr.log")).unwrap())
        .stdin(Stdio::null());
    let mut editor = ChildGuard(cmd.spawn().expect("spawn X11 Neomacs"));

    let window_id = wait_for_x11_window(&cap, session, &artifacts, &mut editor);
    wait_until(&cap, "probe loaded", &artifacts, || {
        loaded_path.exists().then_some(())
    });
    // Focus the X11 window and trigger `"s"` so focus settlement happens
    // before the worker starts, and `"s"` confirms the window is live and
    // receiving X11 input before spawning the busy Green worker. Retry `"s"`
    // only while the idempotent trigger has not yet spawned the worker.
    let mut ready_polls = 0u32;
    wait_until(&cap, "busy worker ready", &artifacts, || {
        if ready_path.exists() {
            return Some(());
        }
        if ready_polls % 20 == 0 {
            send_x11_keys(session, &window_id, true, "s");
        }
        ready_polls += 1;
        None
    });

    // Inject a single real X11 C-g while the Green worker is busy.
    send_x11_keys(session, &window_id, false, "ctrl+g");

    wait_until(&cap, "busy worker caught quit", &artifacts, || {
        caught_path.exists().then_some(())
    });

    // Follow-up real key to verify main stays alive and responsive.
    send_x11_keys(session, &window_id, false, "y");

    wait_for_exit(&cap, "7(b) editor exit", &artifacts, &mut editor);

    let raw = fs::read_to_string(&result_path).expect("read result.json");
    let data: JsonValue =
        serde_json::from_str(&raw).unwrap_or_else(|e| panic!("invalid JSON {raw:?}: {e}"));

    assert!(
        data["inside_tasks"].as_u64().unwrap() > data["before_tasks"].as_u64().unwrap(),
        "hosted Green lift must spawn a carrier OS thread (got {data})"
    );
    assert_eq!(data["worker_status"], "quit", "{data}");
    assert_eq!(data["worker_err"], "(quit)", "{data}");
    assert_eq!(data["worker_live"], JsonValue::Bool(false), "{data}");
    assert_eq!(
        data["kq_count"], 0,
        "single C-g consumed by busy worker must not also run keyboard-quit on main (got {data})"
    );
    assert_eq!(
        data["quit_msg"],
        JsonValue::Bool(false),
        "single C-g consumed by busy worker must not log \"Quit\" in *Messages* (got {data})"
    );
    assert_eq!(data["main_inserted"], "y", "{data}");
}

#[test]
fn s3b_7b_cg_interrupts_busy_green_worker_unbounded_and_main_stays_responsive() {
    run_busy_worker_variant("unbounded");
}

#[test]
fn s3b_7b_cg_interrupts_busy_green_worker_bounded_and_main_stays_responsive() {
    run_busy_worker_variant("bounded");
}

#[test]
fn s3b_7b_cg_interrupts_busy_green_worker_yielding_and_main_stays_responsive() {
    run_busy_worker_variant("yielding");
}

const INHIBIT_QUIT_PEER_PROBE_EL: &str = r#";;; -*- lexical-binding: t; -*-
(require 'json)
(setq inhibit-startup-screen t)
(when (fboundp 'blink-cursor-mode) (blink-cursor-mode -1))
(when (fboundp 'global-eldoc-mode) (global-eldoc-mode -1))
(setq timer-list nil timer-idle-list nil)

(let* ((loaded-file (getenv "S3B_IQ_LOADED"))
       (ready-file (getenv "S3B_IQ_READY"))
       (caught-file (getenv "S3B_IQ_CAUGHT"))
       (result-file (getenv "S3B_IQ_RESULT"))
       (a-done nil)
       (a-saw-qf nil)
       (b-status "unset")
       (b-err "")
       (b-elapsed-ms -1)
       (stop nil)
       (started nil)
       (kq-count 0)
       (pmax (with-current-buffer "*scratch*" (point-max)))
       (done-sent nil))
  (advice-add 'keyboard-quit :before
              (lambda (&rest _) (setq kq-count (1+ kq-count))))
  (let ((emit-result
         (lambda ()
           (setq stop t)
           (let* ((messages (if (get-buffer "*Messages*")
                                (with-current-buffer "*Messages*"
                                  (buffer-substring-no-properties (point-min) (point-max)))
                              ""))
                  (quit-msg (let ((case-fold-search nil))
                              (if (string-match-p "Quit" messages) t :json-false)))
                  (payload
                   `((a_saw_qf . ,(if a-saw-qf t :json-false))
                     (b_status . ,b-status)
                     (b_err . ,b-err)
                     (b_elapsed_ms . ,b-elapsed-ms)
                     (kq_count . ,kq-count)
                     (quit_msg . ,quit-msg)
                     (messages . ,messages)
                     (main_inserted . ,(with-current-buffer "*scratch*"
                                         (buffer-substring-no-properties pmax (point-max)))))))
             (write-region (json-encode payload) nil result-file nil 'silent)
             (kill-emacs 0)))))
    (global-set-key
     "s"
     (lambda ()
       (interactive)
       (unless started
         (setq started t)
         (when (get-buffer "*Messages*")
           (with-current-buffer "*Messages*"
             (let ((inhibit-read-only t))
               (erase-buffer))))
         (with-current-buffer "*scratch*"
           (goto-char (point-max))
           (setq pmax (point-max)))
         ;; Thread B: runnable peer without `inhibit-quit' waiting for Thread A
         ;; to finish its `inhibit-quit' poll and yield.
         (make-thread
          (lambda ()
            (let ((bt0 (float-time)))
              (condition-case err
                  (progn
                    (while (and (not a-done) (not stop))
                      (thread-yield))
                    (while (and (not stop) (< (- (float-time) bt0) 2.5))
                      (thread-yield))
                    (setq b-status "completed"
                          b-elapsed-ms (round (* 1000 (- (float-time) bt0)))))
                (quit
                 (setq b-status "quit"
                       b-err (format "%S" err)
                       b-elapsed-ms (round (* 1000 (- (float-time) bt0)))))))
            (write-region "caught\n" nil caught-file nil 'silent))
          "s3b-iq-peer-b")
         ;; Thread A: polls `quit-flag' under `(let ((inhibit-quit t)) ...)' while
         ;; X11 C-g arrives, must observe `t' without stealing the request out of
         ;; the shared World, then yields so Thread B catches `(quit)'.
         (make-thread
          (lambda ()
            (let ((inhibit-quit t))
              (write-region "ready\n" nil ready-file nil 'silent)
              (let ((at0 (float-time)))
                (while (and (not quit-flag) (< (- (float-time) at0) 2.0))
                  nil))
              (setq a-saw-qf (and quit-flag t))
              (setq a-done t)
              (while (not stop)
                (thread-yield))))
          "s3b-iq-peer-a"))))
    (add-hook
     'post-command-hook
     (lambda ()
       (when (and (not done-sent)
                  (string= b-status "quit")
                  (equal (with-current-buffer "*scratch*"
                           (buffer-substring-no-properties pmax (point-max)))
                         "y"))
         (setq done-sent t)
         (run-at-time 0.05 nil emit-result))))
    (run-at-time
     8.0 nil
     (lambda ()
       (unless done-sent
         (setq done-sent t)
         (funcall emit-result))))
    (run-at-time
     0.1 nil
     (lambda ()
       (write-region "loaded\n" nil loaded-file nil 'silent)))))
"#;

/// #18052 forced-stimulus GUI regression row (Probe 2, attested on GNU 31.1 GUI):
/// Thread A polls `quit-flag` under `(let ((inhibit-quit t)) ...)` when a real
/// X11 `C-g` arrives, sees `t`, and yields. Thread B (without `inhibit-quit`)
/// must catch `(quit)` promptly while idle Main never runs `keyboard-quit`.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn s3b_7b_cg_under_inhibit_quit_does_not_steal_from_runnable_peer() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf();
    let artifacts = scenario_dir(&root, "inhibit-quit-peer");
    let script_path = artifacts.join("probe.el");
    let loaded_path = artifacts.join("loaded");
    let ready_path = artifacts.join("ready");
    let caught_path = artifacts.join("caught");
    let result_path = artifacts.join("result.json");
    fs::write(&script_path, INHIBIT_QUIT_PEER_PROBE_EL).expect("write probe.el");

    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .expect("start headless Xvfb");
    let session = &session;
    let cap = HangCap::from_secs(25);

    let mut cmd = Command::new(neomacs_binary(&root));
    cmd.args(["-Q", "-l"])
        .arg(&script_path)
        .envs(session.env().iter().map(|(k, v)| (k, v)))
        .env("GDK_BACKEND", "x11")
        .env("GSETTINGS_BACKEND", "memory")
        .env("NEOVM_THREADS", "green")
        .env("S3B_IQ_LOADED", &loaded_path)
        .env("S3B_IQ_READY", &ready_path)
        .env("S3B_IQ_CAUGHT", &caught_path)
        .env("S3B_IQ_RESULT", &result_path)
        .stdout(fs::File::create(artifacts.join("stdout.log")).unwrap())
        .stderr(fs::File::create(artifacts.join("stderr.log")).unwrap())
        .stdin(Stdio::null());
    let mut editor = ChildGuard(cmd.spawn().expect("spawn X11 Neomacs"));

    let window_id = wait_for_x11_window(&cap, session, &artifacts, &mut editor);
    wait_until(&cap, "probe loaded", &artifacts, || {
        loaded_path.exists().then_some(())
    });

    let mut ready_polls = 0u32;
    wait_until(
        &cap,
        "Thread A inside inhibit-quit loop",
        &artifacts,
        || {
            if ready_path.exists() {
                return Some(());
            }
            if ready_polls % 20 == 0 {
                send_x11_keys(session, &window_id, true, "s");
            }
            ready_polls += 1;
            None
        },
    );

    // Inject a single real X11 C-g while Thread A is inside `inhibit-quit = t`.
    send_x11_keys(session, &window_id, false, "ctrl+g");

    wait_until(&cap, "Thread B finished", &artifacts, || {
        caught_path.exists().then_some(())
    });

    // Follow-up real key to verify Main stays alive and responsive.
    // Re-send with focus if the first X11 keystroke races Thread A's exit.
    let mut y_polls = 0u32;
    wait_until(
        &cap,
        "inhibit-quit peer editor exit after follow-up y",
        &artifacts,
        || {
            if let Ok(Some(status)) = editor.0.try_wait() {
                assert!(
                    status.success(),
                    "inhibit-quit peer editor exited with {status}"
                );
                return Some(());
            }
            if !result_path.exists() && y_polls % 20 == 0 {
                send_x11_keys(session, &window_id, true, "y");
            }
            y_polls += 1;
            None
        },
    );

    let raw = fs::read_to_string(&result_path).expect("read result.json");
    let data: JsonValue =
        serde_json::from_str(&raw).unwrap_or_else(|e| panic!("invalid JSON {raw:?}: {e}"));

    assert_eq!(
        data["a_saw_qf"],
        JsonValue::Bool(true),
        "Thread A under inhibit-quit must observe quit-flag = t (got {data})"
    );
    assert_eq!(
        data["b_status"], "quit",
        "Thread B must catch (quit) rather than Main stealing C-g (got {data})"
    );
    assert_eq!(data["b_err"], "(quit)", "{data}");
    assert_eq!(
        data["kq_count"], 0,
        "idle Main must not run keyboard-quit when Thread B owns the quit (got {data})"
    );
    assert_eq!(
        data["quit_msg"],
        JsonValue::Bool(false),
        "idle Main must not log \"Quit\" in *Messages* (got {data})"
    );
    assert_eq!(data["main_inserted"], "y", "{data}");
}

const TIMER_POST_REDISPLAY_PROBE_EL: &str = r#";;; -*- lexical-binding: nil; -*-
(require 'json)
(setq inhibit-startup-screen t)
(when (fboundp 'blink-cursor-mode) (blink-cursor-mode -1))
(when (fboundp 'global-eldoc-mode) (global-eldoc-mode -1))
(setq timer-list nil timer-idle-list nil)

(defvar s3b-p4-loaded (getenv "S3B_P4_LOADED"))
(defvar s3b-p4-in-rd (getenv "S3B_P4_IN_RD"))
(defvar s3b-p4-result (getenv "S3B_P4_RESULT"))
(defvar s3b-p4-armed nil)
(defvar s3b-p4-ran-rd nil)
(defvar s3b-p4-rd-inhibit nil)
(defvar s3b-p4-rd-saw-qf nil)
(defvar s3b-p4-worker-status "unset")
(defvar s3b-p4-kq 0)
(defvar s3b-p4-stop nil)
(defvar s3b-p4-started nil)

(advice-add 'keyboard-quit :before (lambda (&rest _) (setq s3b-p4-kq (1+ s3b-p4-kq))))
(setq-default mode-line-format
              (list
               '(:eval
                 (progn
                   (when (and s3b-p4-armed (not s3b-p4-ran-rd))
                     (setq s3b-p4-ran-rd t
                           s3b-p4-rd-inhibit (and inhibit-quit t))
                     (write-region "in\n" nil s3b-p4-in-rd nil 'silent)
                     (let ((t0 (float-time)))
                       (while (and (not quit-flag) (< (- (float-time) t0) 1.5))
                         nil))
                     (setq s3b-p4-rd-saw-qf (and quit-flag t)))
                   "P4"))))
(with-current-buffer "*scratch*" (kill-local-variable 'mode-line-format))

(global-set-key
 "s"
 (lambda ()
   (interactive)
   (unless s3b-p4-started
     (setq s3b-p4-started t)
     (make-thread
      (lambda ()
        (let ((t0 (float-time)))
          (condition-case err
              (progn
                (while (and (not s3b-p4-stop) (< (- (float-time) t0) 1.2))
                  (thread-yield))
                (setq s3b-p4-worker-status "completed"))
            (quit
             (setq s3b-p4-worker-status (format "quit:%S" err))))))
      "s3b-p4-worker")
     (run-at-time 0.1 nil (lambda () (setq s3b-p4-armed t) (force-mode-line-update t)))
     (run-at-time 1.6 nil
                  (lambda ()
                    (setq s3b-p4-stop t)
                    (let ((payload
                           `((ran_rd . ,(if s3b-p4-ran-rd t :json-false))
                             (rd_inhibit . ,(if s3b-p4-rd-inhibit t :json-false))
                             (rd_saw_qf . ,(if s3b-p4-rd-saw-qf t :json-false))
                             (worker_status . ,s3b-p4-worker-status)
                             (kq_count . ,s3b-p4-kq))))
                      (write-region (json-encode payload) nil s3b-p4-result nil 'silent)
                      (kill-emacs 0)))))))
(run-at-time 0.1 nil (lambda () (write-region "loaded\n" nil s3b-p4-loaded nil 'silent)))
"#;

/// #18052 / #18096 forced-stimulus GUI row (Probe 4, attested on GNU 31.1 GUI
/// and `-nw`): a timer fires on Main inside `read_char` and triggers post-timer
/// `redisplay` (`mode-line-format` `:eval` under `inhibit-quit = t`) while a
/// yielding worker is runnable. A `C-g` landing during that post-timer
/// `redisplay` is observed by `:eval` (`rd_saw_qf = true`) and owned by Main
/// (`kq_count = 1`), while the worker runs to completion (`worker_status = "completed"`).
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn s3b_7b_cg_during_main_timer_post_redisplay_owned_by_main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf();
    let artifacts = scenario_dir(&root, "timer-post-redisplay");
    let script_path = artifacts.join("probe.el");
    let loaded_path = artifacts.join("loaded");
    let in_rd_path = artifacts.join("in-redisplay");
    let result_path = artifacts.join("result.json");
    fs::write(&script_path, TIMER_POST_REDISPLAY_PROBE_EL).expect("write probe.el");

    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .expect("start headless Xvfb");
    let session = &session;
    let cap = HangCap::from_secs(25);

    let mut cmd = Command::new(neomacs_binary(&root));
    cmd.args(["-Q", "-l"])
        .arg(&script_path)
        .envs(session.env().iter().map(|(k, v)| (k, v)))
        .env("GDK_BACKEND", "x11")
        .env("GSETTINGS_BACKEND", "memory")
        .env("NEOVM_THREADS", "green")
        .env("S3B_P4_LOADED", &loaded_path)
        .env("S3B_P4_IN_RD", &in_rd_path)
        .env("S3B_P4_RESULT", &result_path)
        .stdout(fs::File::create(artifacts.join("stdout.log")).unwrap())
        .stderr(fs::File::create(artifacts.join("stderr.log")).unwrap())
        .stdin(Stdio::null());
    let mut editor = ChildGuard(cmd.spawn().expect("spawn X11 Neomacs"));

    let window_id = wait_for_x11_window(&cap, session, &artifacts, &mut editor);
    wait_until(&cap, "probe loaded", &artifacts, || {
        loaded_path.exists().then_some(())
    });

    let mut polls = 0u32;
    wait_until(&cap, "Main inside post-timer redisplay", &artifacts, || {
        if in_rd_path.exists() {
            return Some(());
        }
        if polls % 20 == 0 {
            send_x11_keys(session, &window_id, true, "s");
        }
        polls += 1;
        None
    });

    send_x11_keys(session, &window_id, false, "ctrl+g");
    wait_for_exit(
        &cap,
        "timer post-redisplay editor exit",
        &artifacts,
        &mut editor,
    );

    let raw = fs::read_to_string(&result_path).expect("read result.json");
    let data: JsonValue =
        serde_json::from_str(&raw).unwrap_or_else(|e| panic!("invalid JSON {raw:?}: {e}"));

    assert_eq!(data["ran_rd"], JsonValue::Bool(true), "{data}");
    assert_eq!(data["rd_inhibit"], JsonValue::Bool(true), "{data}");
    assert_eq!(data["rd_saw_qf"], JsonValue::Bool(true), "{data}");
    assert_eq!(data["worker_status"], "completed", "{data}");
    assert_eq!(data["kq_count"], 1, "{data}");
}

const BLOCKED_MAIN_PROBE_EL: &str = r#";;; -*- lexical-binding: t; -*-
(require 'json)
(setq inhibit-startup-screen t)
(when (fboundp 'blink-cursor-mode) (blink-cursor-mode -1))
(when (fboundp 'global-eldoc-mode) (global-eldoc-mode -1))
(setq timer-list nil timer-idle-list nil)

(let* ((mode (or (getenv "S3B_BM_MODE") "thread-join"))
       (loaded-file (getenv "S3B_BM_LOADED"))
       (ready-file (getenv "S3B_BM_READY"))
       (result-file (getenv "S3B_BM_RESULT"))
       (worker-status "unset")
       (worker-err "")
       (main-status "unset")
       (started nil)
       (stop nil))
  (global-set-key
   "s"
   (lambda ()
     (interactive)
     (unless started
       (setq started t)
       (let ((mtx (make-mutex "s3b-bm-mtx")))
         (when (string= mode "mutex-lock")
           (mutex-lock mtx))
         (let* ((w-has-lock nil)
                (w (make-thread
                    (lambda ()
                      (let ((wt0 (float-time)))
                        (condition-case err
                            (progn
                              (when (string= mode "mutex-lock")
                                (mutex-lock mtx)
                                (setq w-has-lock t))
                              (write-region "ready\n" nil ready-file nil 'silent)
                              (let ((n 0))
                                (while (and (not stop) (< (- (float-time) wt0) 2.5))
                                  (setq n (1+ n))))
                              (setq worker-status "completed"))
                          (quit
                           (setq worker-status "quit"
                                 worker-err (format "%S" err))))
                        (when (and (string= mode "mutex-lock") w-has-lock)
                          (ignore-errors (mutex-unlock mtx)))))
                    "s3b-bm-worker")))
           (when (string= mode "mutex-lock")
             (mutex-unlock mtx)
             (while (not w-has-lock) (thread-yield)))
           (condition-case err
               (progn
                 (cond
                  ((string= mode "thread-join")
                   (thread-join w))
                  ((string= mode "mutex-lock")
                   (mutex-lock mtx)
                   (mutex-unlock mtx))
                  ((string= mode "accept-process-output")
                   (let ((p (start-process "s3b-bm-sleep" nil "sleep" "2")))
                     (unwind-protect
                         (accept-process-output p 1.0)
                       (ignore-errors (delete-process p))))))
                 (setq main-status "returned"))
             (quit
              (setq main-status (format "quit:%S" err))))
           (setq stop t)
           (ignore-errors (thread-join w))
           (let ((payload
                  `((mode . ,mode)
                    (main_status . ,main-status)
                    (worker_status . ,worker-status)
                    (worker_err . ,worker-err))))
             (write-region (json-encode payload) nil result-file nil 'silent)
             ;; Keep the X11 window alive past xdotool's 12ms KeyRelease after
             ;; `ctrl+g` KeyPress so xdotool never races with window teardown.
             (run-at-time 0.1 nil (lambda () (kill-emacs 0)))))))))
  (run-at-time 0.1 nil (lambda () (write-region "loaded\n" nil loaded-file nil 'silent))))
"#;

#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn run_blocked_main_variant(mode: &str) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf();
    let artifacts = scenario_dir(&root, &format!("blocked-main-{mode}"));
    let script_path = artifacts.join("probe.el");
    let loaded_path = artifacts.join("loaded");
    let ready_path = artifacts.join("ready");
    let result_path = artifacts.join("result.json");
    fs::write(&script_path, BLOCKED_MAIN_PROBE_EL).expect("write probe.el");

    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .expect("start headless Xvfb");
    let session = &session;
    let cap = HangCap::from_secs(25);

    let mut cmd = Command::new(neomacs_binary(&root));
    cmd.args(["-Q", "-l"])
        .arg(&script_path)
        .envs(session.env().iter().map(|(k, v)| (k, v)))
        .env("GDK_BACKEND", "x11")
        .env("GSETTINGS_BACKEND", "memory")
        .env("NEOVM_THREADS", "green")
        .env("S3B_BM_MODE", mode)
        .env("S3B_BM_LOADED", &loaded_path)
        .env("S3B_BM_READY", &ready_path)
        .env("S3B_BM_RESULT", &result_path)
        .stdout(fs::File::create(artifacts.join("stdout.log")).unwrap())
        .stderr(fs::File::create(artifacts.join("stderr.log")).unwrap())
        .stdin(Stdio::null());
    let mut editor = ChildGuard(cmd.spawn().expect("spawn X11 Neomacs"));

    let window_id = wait_for_x11_window(&cap, session, &artifacts, &mut editor);
    wait_until(&cap, "probe loaded", &artifacts, || {
        loaded_path.exists().then_some(())
    });

    let mut polls = 0u32;
    wait_until(
        &cap,
        "worker running while Main blocked",
        &artifacts,
        || {
            if ready_path.exists() {
                return Some(());
            }
            if polls % 20 == 0 {
                send_x11_keys(session, &window_id, true, "s");
            }
            polls += 1;
            None
        },
    );

    send_x11_keys(session, &window_id, false, "ctrl+g");
    wait_for_exit(&cap, "blocked-main editor exit", &artifacts, &mut editor);

    let raw = fs::read_to_string(&result_path).expect("read result.json");
    let data: JsonValue =
        serde_json::from_str(&raw).unwrap_or_else(|e| panic!("invalid JSON {raw:?}: {e}"));

    assert_eq!(data["worker_status"], "quit", "{data}");
    assert_eq!(data["worker_err"], "(quit)", "{data}");
    assert_eq!(data["main_status"], "returned", "{data}");
}

/// #18096 blocked-Main refinement (attested on GNU 31.1 GUI and `-nw`):
/// Main blocked in `thread-join` on a busy worker yields `C-g` to the worker.
#[test]
fn s3b_7b_cg_while_main_blocked_in_thread_join_interrupts_worker() {
    run_blocked_main_variant("thread-join");
}

/// #18096 blocked-Main refinement (attested on GNU 31.1 GUI and `-nw`):
/// Main blocked in `mutex-lock` held by a busy worker yields `C-g` to the worker.
#[test]
fn s3b_7b_cg_while_main_blocked_in_mutex_lock_interrupts_worker() {
    run_blocked_main_variant("mutex-lock");
}

/// #18096 blocked-Main refinement (attested on GNU 31.1 GUI and `-nw`):
/// Main blocked in `accept-process-output` while a busy worker runs yields `C-g`
/// to the worker.
#[test]
fn s3b_7b_cg_while_main_blocked_in_accept_process_output_interrupts_worker() {
    run_blocked_main_variant("accept-process-output");
}

const PROCESS_FILTER_NO_TIMER_PROBE_EL: &str = r#";;; -*- lexical-binding: nil; -*-
(require 'json)
(setq inhibit-startup-screen t)
(when (fboundp 'blink-cursor-mode) (blink-cursor-mode -1))
(when (fboundp 'global-eldoc-mode) (global-eldoc-mode -1))
(setq timer-list nil timer-idle-list nil)

(defvar s3b-pf-loaded (getenv "S3B_PF_LOADED"))
(defvar s3b-pf-in-filter (getenv "S3B_PF_IN_FILTER"))
(defvar s3b-pf-result (getenv "S3B_PF_RESULT"))
(defvar s3b-pf-ran nil)
(defvar s3b-pf-saw-qf nil)
(defvar s3b-pf-worker-status "unset")
(defvar s3b-pf-kq 0)
(defvar s3b-pf-stop nil)
(defvar s3b-pf-started nil)
(defvar s3b-pf-proc nil)

(advice-add 'keyboard-quit :before (lambda (&rest _) (setq s3b-pf-kq (1+ s3b-pf-kq))))

(global-set-key
 "s"
 (lambda ()
   (interactive)
   (unless s3b-pf-started
     (setq s3b-pf-started t)
     (make-thread
      (lambda ()
        (let ((t0 (float-time)))
          (condition-case err
              (progn
                (while (and (not s3b-pf-stop) (< (- (float-time) t0) 1.4))
                  (thread-yield))
                (setq s3b-pf-worker-status "completed"))
            (quit
             (setq s3b-pf-worker-status (format "quit:%S" err))))))
      "s3b-pf-worker")
     ;; Process filter runs on Main inside idle `read_char` with NO timer driving it.
     (setq s3b-pf-proc (start-process "s3b-pf" nil "sh" "-c" "sleep 0.2; echo READY"))
     (set-process-filter
      s3b-pf-proc
      (lambda (_p _out)
        (unless s3b-pf-ran
          (setq s3b-pf-ran t)
          (let ((inhibit-quit t))
            (write-region "in\n" nil s3b-pf-in-filter nil 'silent)
            (let ((t0 (float-time)))
              (while (and (not quit-flag) (< (- (float-time) t0) 1.5))
                nil))
            (setq s3b-pf-saw-qf (and quit-flag t))))))
     (run-at-time
      1.9 nil
      (lambda ()
        (setq s3b-pf-stop t)
        (when (process-live-p s3b-pf-proc)
          (ignore-errors (delete-process s3b-pf-proc)))
        (let ((payload
               `((filter_ran . ,(if s3b-pf-ran t :json-false))
                 (filter_saw_qf . ,(if s3b-pf-saw-qf t :json-false))
                 (worker_status . ,s3b-pf-worker-status)
                 (kq_count . ,s3b-pf-kq))))
          (write-region (json-encode payload) nil s3b-pf-result nil 'silent)
          (kill-emacs 0)))))))
(run-at-time 0.1 nil (lambda () (write-region "loaded\n" nil s3b-pf-loaded nil 'silent)))
"#;

/// #18052 F6(a) forced-stimulus GUI row (attested on GNU 31.1): a process
/// filter runs on Main inside idle `read_char` under `inhibit-quit = t` with
/// NO timer firing, while a yielding worker is runnable. A `C-g` landing
/// during the filter is observed by the filter (`filter_saw_qf = true`) and
/// owned by Main (`kq_count = 1`), while the worker completes.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn s3b_7b_cg_during_process_filter_without_timer_owned_by_main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf();
    let artifacts = scenario_dir(&root, "process-filter-no-timer");
    let script_path = artifacts.join("probe.el");
    let loaded_path = artifacts.join("loaded");
    let in_filter_path = artifacts.join("in-filter");
    let result_path = artifacts.join("result.json");
    fs::write(&script_path, PROCESS_FILTER_NO_TIMER_PROBE_EL).expect("write probe.el");

    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .expect("start headless Xvfb");
    let session = &session;
    let cap = HangCap::from_secs(25);

    let mut cmd = Command::new(neomacs_binary(&root));
    cmd.args(["-Q", "-l"])
        .arg(&script_path)
        .envs(session.env().iter().map(|(k, v)| (k, v)))
        .env("GDK_BACKEND", "x11")
        .env("GSETTINGS_BACKEND", "memory")
        .env("NEOVM_THREADS", "green")
        .env("S3B_PF_LOADED", &loaded_path)
        .env("S3B_PF_IN_FILTER", &in_filter_path)
        .env("S3B_PF_RESULT", &result_path)
        .stdout(fs::File::create(artifacts.join("stdout.log")).unwrap())
        .stderr(fs::File::create(artifacts.join("stderr.log")).unwrap())
        .stdin(Stdio::null());
    let mut editor = ChildGuard(cmd.spawn().expect("spawn X11 Neomacs"));

    let window_id = wait_for_x11_window(&cap, session, &artifacts, &mut editor);
    wait_until(&cap, "probe loaded", &artifacts, || {
        loaded_path.exists().then_some(())
    });

    let mut polls = 0u32;
    wait_until(&cap, "Main inside process filter", &artifacts, || {
        if in_filter_path.exists() {
            return Some(());
        }
        if polls % 20 == 0 {
            send_x11_keys(session, &window_id, true, "s");
        }
        polls += 1;
        None
    });

    send_x11_keys(session, &window_id, false, "ctrl+g");
    wait_for_exit(
        &cap,
        "process-filter no-timer editor exit",
        &artifacts,
        &mut editor,
    );

    let raw = fs::read_to_string(&result_path).expect("read result.json");
    let data: JsonValue =
        serde_json::from_str(&raw).unwrap_or_else(|e| panic!("invalid JSON {raw:?}: {e}"));

    assert_eq!(data["filter_ran"], JsonValue::Bool(true), "{data}");
    assert_eq!(data["filter_saw_qf"], JsonValue::Bool(true), "{data}");
    assert_eq!(data["worker_status"], "completed", "{data}");
    assert_eq!(data["kq_count"], 1, "{data}");
}

const COMMAND_LOOP_REDISPLAY_PROBE1_EL: &str = r#";;; -*- lexical-binding: nil; -*-
(require 'json)
(setq inhibit-startup-screen t)
(when (fboundp 'blink-cursor-mode) (blink-cursor-mode -1))
(when (fboundp 'global-eldoc-mode) (global-eldoc-mode -1))
(setq timer-list nil timer-idle-list nil)

(defvar s3b-p1-loaded (getenv "S3B_P1_LOADED"))
(defvar s3b-p1-in-rd (getenv "S3B_P1_IN_RD"))
(defvar s3b-p1-result (getenv "S3B_P1_RESULT"))
(defvar s3b-p1-armed nil)
(defvar s3b-p1-ran-rd nil)
(defvar s3b-p1-rd-inhibit nil)
(defvar s3b-p1-rd-saw-qf nil)
(defvar s3b-p1-worker-status "unset")
(defvar s3b-p1-kq 0)
(defvar s3b-p1-stop nil)
(defvar s3b-p1-started nil)

(advice-add 'keyboard-quit :before (lambda (&rest _) (setq s3b-p1-kq (1+ s3b-p1-kq))))
(setq-default mode-line-format
              (list
               '(:eval
                 (progn
                   (when (and s3b-p1-armed (not s3b-p1-ran-rd))
                     (setq s3b-p1-ran-rd t
                           s3b-p1-rd-inhibit (and inhibit-quit t))
                     (write-region "in\n" nil s3b-p1-in-rd nil 'silent)
                     (let ((t0 (float-time)))
                       (while (and (not quit-flag) (< (- (float-time) t0) 1.5))
                         nil))
                     (setq s3b-p1-rd-saw-qf (and quit-flag t)))
                   "P1"))))
(with-current-buffer "*scratch*" (kill-local-variable 'mode-line-format))

(global-set-key
 "s"
 (lambda ()
   (interactive)
   (unless s3b-p1-started
     (setq s3b-p1-started t)
     (when (get-buffer "*Messages*")
       (with-current-buffer "*Messages*"
         (let ((inhibit-read-only t))
           (erase-buffer))))
     (make-thread
      (lambda ()
        (let ((t0 (float-time)))
          (condition-case err
              (progn
                (while (and (not s3b-p1-stop) (< (- (float-time) t0) 1.2))
                  (thread-yield))
                (setq s3b-p1-worker-status "completed"))
            (quit
             (setq s3b-p1-worker-status (format "quit:%S" err))))))
      "s3b-p1-worker")
     ;; Arm mode-line `:eval` and return directly to `command_loop_1` -> `redisplay()`
     ;; with NO timer driving redisplay (Probe 1).
     (setq s3b-p1-armed t)
     (force-mode-line-update t)
     ;; The 1.6s timer used to sample `worker_status` on a fixed clock. Under
     ;; CPU saturation the worker starts late, its 1.2s yield loop is still
     ;; running, and the sample stays "unset" (rd_saw_qf was already true).
     ;; Stay until the worker publishes a terminal status, then record it.
     (run-at-time
      1.6 nil
      (lambda ()
        (let ((deadline (+ (float-time) 8)))
          (while (and (string= s3b-p1-worker-status "unset")
                      (< (float-time) deadline))
            (thread-yield)
            (let ((inhibit-quit t))
              (sleep-for 0.05))))
        (setq s3b-p1-stop t)
        (let* ((msgs (if (get-buffer "*Messages*")
                         (with-current-buffer "*Messages*"
                           (buffer-substring-no-properties (point-min) (point-max)))
                       ""))
               (quit-msg (let ((case-fold-search nil))
                           (if (string-match-p "Quit" msgs) t :json-false)))
               (payload
                `((ran_rd . ,(if s3b-p1-ran-rd t :json-false))
                  (rd_inhibit . ,(if s3b-p1-rd-inhibit t :json-false))
                  (rd_saw_qf . ,(if s3b-p1-rd-saw-qf t :json-false))
                  (worker_status . ,s3b-p1-worker-status)
                  (kq_count . ,s3b-p1-kq)
                  (quit_msg . ,quit-msg))))
          (write-region (json-encode payload) nil s3b-p1-result nil 'silent)
          (kill-emacs 0)))))))
(run-at-time 0.1 nil (lambda () (write-region "loaded\n" nil s3b-p1-loaded nil 'silent)))
"#;

/// #18052 Probe 1 forced-stimulus GUI row (attested on GNU 31.1 GUI and `-nw`):
/// a command returns directly to `command_loop_1` -> `redisplay()`
/// (`mode-line-format` `:eval` under `inhibit-quit = t`, NO timer), while a
/// yielding worker is runnable. `C-g` landing during `redisplay()` is observed
/// by `:eval` (`rd_saw_qf = true`) and owned by Main (`quit_msg = true`),
/// while the worker runs to completion (`worker_status = "completed"`).
///
/// Note: GNU 31.1 hits `QUIT` directly after `redisplay()` (`kq_count = 0`,
/// `quit_msg = true`) whereas Neomacs's pre-existing `command_loop_1`
/// `inhibit-quit = t` read wrapper (`command_loop.rs:662-670`) routes Main's
/// owned quit through `keyboard-quit` (`kq_count = 1`, `quit_msg = true`).
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn s3b_7b_cg_during_command_loop_redisplay_without_timer_owned_by_main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf();
    let artifacts = scenario_dir(&root, "command-loop-redisplay-probe1");
    let script_path = artifacts.join("probe.el");
    let loaded_path = artifacts.join("loaded");
    let in_rd_path = artifacts.join("in-redisplay");
    let result_path = artifacts.join("result.json");
    fs::write(&script_path, COMMAND_LOOP_REDISPLAY_PROBE1_EL).expect("write probe.el");

    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .expect("start headless Xvfb");
    let session = &session;
    // The result timer may wait up to 8s for the worker to publish status.
    let cap = HangCap::from_secs(40);

    let mut cmd = Command::new(neomacs_binary(&root));
    cmd.args(["-Q", "-l"])
        .arg(&script_path)
        .envs(session.env().iter().map(|(k, v)| (k, v)))
        .env("GDK_BACKEND", "x11")
        .env("GSETTINGS_BACKEND", "memory")
        .env("NEOVM_THREADS", "green")
        .env("S3B_P1_LOADED", &loaded_path)
        .env("S3B_P1_IN_RD", &in_rd_path)
        .env("S3B_P1_RESULT", &result_path)
        .stdout(fs::File::create(artifacts.join("stdout.log")).unwrap())
        .stderr(fs::File::create(artifacts.join("stderr.log")).unwrap())
        .stdin(Stdio::null());
    let mut editor = ChildGuard(cmd.spawn().expect("spawn X11 Neomacs"));

    let window_id = wait_for_x11_window(&cap, session, &artifacts, &mut editor);
    wait_until(&cap, "probe loaded", &artifacts, || {
        loaded_path.exists().then_some(())
    });

    let mut polls = 0u32;
    wait_until(
        &cap,
        "Main inside command_loop_1 redisplay",
        &artifacts,
        || {
            if in_rd_path.exists() {
                return Some(());
            }
            if polls % 20 == 0 {
                send_x11_keys(session, &window_id, true, "s");
            }
            polls += 1;
            None
        },
    );

    send_x11_keys(session, &window_id, false, "ctrl+g");
    wait_for_exit(
        &cap,
        "command_loop_1 redisplay Probe 1 editor exit",
        &artifacts,
        &mut editor,
    );

    let raw = fs::read_to_string(&result_path).expect("read result.json");
    let data: JsonValue =
        serde_json::from_str(&raw).unwrap_or_else(|e| panic!("invalid JSON {raw:?}: {e}"));

    assert_eq!(data["ran_rd"], JsonValue::Bool(true), "{data}");
    assert_eq!(data["rd_inhibit"], JsonValue::Bool(true), "{data}");
    assert_eq!(data["rd_saw_qf"], JsonValue::Bool(true), "{data}");
    assert_eq!(data["worker_status"], "completed", "{data}");
    assert_eq!(data["quit_msg"], JsonValue::Bool(true), "{data}");
    assert_eq!(data["kq_count"], 1, "{data}");
}

const OWNER_INHIBIT_QUIT_OVER_25MS_PROBE_EL: &str = r#"
;; -*- lexical-binding: t; -*-
;; #18352 item 4 (H3 ii): an active worker holding `inhibit-quit = t` for >25 ms
;; while Main is idle in `read_char` MUST keep its pending `C-g` and catch
;; `(quit)` once `inhibit-quit` unwinds; Main must NOT steal `C-g` or quit.
(require 'json)
(defvar s3b-iq60-loaded (getenv "S3B_IQ60_LOADED"))
(defvar s3b-iq60-ready (getenv "S3B_IQ60_READY"))
(defvar s3b-iq60-result (getenv "S3B_IQ60_RESULT"))
(defvar s3b-iq60-started nil)
(defvar s3b-iq60-kq 0)
(defvar s3b-iq60-worker-saw-qf nil)
(defvar s3b-iq60-worker-finished-inhibit nil)
(defvar s3b-iq60-worker-outcome nil)
(defvar s3b-iq60-inhibit-ms 0)

(advice-add 'keyboard-quit :before (lambda (&rest _) (setq s3b-iq60-kq (1+ s3b-iq60-kq))))

(global-set-key
 "s"
 (lambda ()
   (interactive)
   (unless s3b-iq60-started
     (setq s3b-iq60-started t)
     (when (get-buffer "*Messages*")
       (with-current-buffer "*Messages*"
         (let ((inhibit-read-only t))
           (erase-buffer))))
     (make-thread
      (lambda ()
        (condition-case _err
            (progn
              (let ((inhibit-quit t)
                    (t0 (float-time)))
                (write-region "ready\n" nil s3b-iq60-ready nil 'silent)
                ;; Wait until C-g arrives, then STAY under `inhibit-quit = t`
                ;; for >80 ms (>25 ms) without yielding so C-g stays ours.
                (while (and (not quit-flag) (< (- (float-time) t0) 2.0))
                  nil)
                (when quit-flag
                  (setq s3b-iq60-worker-saw-qf t)
                  (let ((hold-start (float-time)))
                    (while (< (- (float-time) hold-start) 0.08)
                      nil)
                    (setq s3b-iq60-inhibit-ms
                          (round (* 1000.0 (- (float-time) hold-start))))))
                (setq s3b-iq60-worker-finished-inhibit t))
              ;; Now `inhibit-quit` is nil: the next QUIT check must deliver our C-g.
              (let ((t1 (float-time)))
                (while (< (- (float-time) t1) 0.2)
                  nil))
              (setq s3b-iq60-worker-outcome "completed"))
          (quit
           (setq s3b-iq60-worker-outcome "quit"))))
      "s3b-iq60-worker")
     (run-at-time
      0.6 nil
      (lambda ()
        (let* ((msgs (if (get-buffer "*Messages*")
                         (with-current-buffer "*Messages*"
                           (buffer-substring-no-properties (point-min) (point-max)))
                       ""))
               (quit-msg (let ((case-fold-search nil))
                           (if (string-match-p "Quit" msgs) t :json-false)))
               (payload
                `((kq_count . ,s3b-iq60-kq)
                  (quit_msg . ,quit-msg)
                  (worker_saw_qf . ,(if s3b-iq60-worker-saw-qf t :json-false))
                  (worker_finished_inhibit . ,(if s3b-iq60-worker-finished-inhibit t :json-false))
                  (worker_outcome . ,(or s3b-iq60-worker-outcome "nil"))
                  (inhibit_ms . ,s3b-iq60-inhibit-ms))))
          (write-region (json-encode payload) nil s3b-iq60-result nil 'silent)
          (kill-emacs 0)))))))

(run-at-time 0.1 nil (lambda () (write-region "loaded\n" nil s3b-iq60-loaded nil 'silent)))
"#;

/// #18352 item 4 (H3 ii): an active worker holding `inhibit-quit = t` for >25 ms
/// (80 ms after observing `quit-flag = t`) keeps its `C-g` and catches `(quit)`
/// itself after `inhibit-quit` unwinds, while idle Main in `read_char` never
/// steals `C-g` or quits (`kq_count == 0`, `quit_msg == false`).
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn s3b_7b_owner_under_inhibit_quit_over_25ms_keeps_cg_and_main_does_not_quit() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf();
    let artifacts = scenario_dir(&root, "inhibit-quit-over-25ms-keeps-cg");
    let script_path = artifacts.join("probe.el");
    let loaded_path = artifacts.join("loaded");
    let ready_path = artifacts.join("ready");
    let result_path = artifacts.join("result.json");
    fs::write(&script_path, OWNER_INHIBIT_QUIT_OVER_25MS_PROBE_EL).expect("write probe.el");

    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .expect("start headless Xvfb");
    let session = &session;
    let cap = HangCap::from_secs(25);

    let mut cmd = Command::new(neomacs_binary(&root));
    cmd.args(["-Q", "-l"])
        .arg(&script_path)
        .envs(session.env().iter().map(|(k, v)| (k, v)))
        .env("GDK_BACKEND", "x11")
        .env("GSETTINGS_BACKEND", "memory")
        .env("NEOVM_THREADS", "green")
        .env("S3B_IQ60_LOADED", &loaded_path)
        .env("S3B_IQ60_READY", &ready_path)
        .env("S3B_IQ60_RESULT", &result_path)
        .stdout(fs::File::create(artifacts.join("stdout.log")).unwrap())
        .stderr(fs::File::create(artifacts.join("stderr.log")).unwrap())
        .stdin(Stdio::null());
    let mut editor = ChildGuard(cmd.spawn().expect("spawn X11 Neomacs"));

    let window_id = wait_for_x11_window(&cap, session, &artifacts, &mut editor);
    wait_until(&cap, "inhibit-quit >25ms probe loaded", &artifacts, || {
        loaded_path.exists().then_some(())
    });

    let mut polls = 0u32;
    wait_until(&cap, "inhibit-quit worker ready", &artifacts, || {
        if ready_path.exists() {
            return Some(());
        }
        if polls % 20 == 0 {
            send_x11_keys(session, &window_id, true, "s");
        }
        polls += 1;
        None
    });

    send_x11_keys(session, &window_id, false, "ctrl+g");
    wait_for_exit(
        &cap,
        "inhibit-quit >25ms editor exit",
        &artifacts,
        &mut editor,
    );

    let raw = fs::read_to_string(&result_path).expect("read result.json");
    let data: JsonValue =
        serde_json::from_str(&raw).unwrap_or_else(|e| panic!("invalid JSON {raw:?}: {e}"));

    assert_eq!(data["worker_saw_qf"], JsonValue::Bool(true), "{data}");
    assert_eq!(
        data["worker_finished_inhibit"],
        JsonValue::Bool(true),
        "{data}"
    );
    assert!(
        data["inhibit_ms"].as_i64().unwrap_or(0) >= 60,
        "worker must hold inhibit-quit for >25ms after seeing C-g: {data}"
    );
    assert_eq!(data["worker_outcome"], "quit", "{data}");
    assert_eq!(data["kq_count"], 0, "{data}");
    assert_eq!(data["quit_msg"], JsonValue::Bool(false), "{data}");
}

const R8_N1_RAW_PLUS_CG_UNWIND_PROBE_EL: &str = r#";;; -*- lexical-binding: t; -*-
(require 'json)
(setq inhibit-startup-screen t)
(when (fboundp 'blink-cursor-mode) (blink-cursor-mode -1))
(when (fboundp 'global-eldoc-mode) (global-eldoc-mode -1))
(setq timer-list nil timer-idle-list nil)

;; Byte-compile the N1/R1 body so ZERO interpreted `Backtrace`/file-handler
;; `unbind_to` runs between real X11 `C-g` delivery and the nested `let` /
;; `unwind-protect` suspension boundaries.
(defalias 'r8-n1-body
  (byte-compile
   (lambda (ready-file)
     (let ((let-seen "unset")
           (let-sum -1)
           (uw-seen "unset")
           (uw-sum -1)
           (after-qf :json-false))
       (let ((outcome
              (condition-case err
                  (let ((inhibit-quit t)
                        (file-name-handler-alist nil))
                    ;; Outer `let` binds raw `quit-flag = t`, then a real X11
                    ;; `C-g` arrives so BOTH raw `quit-flag = t` AND an owned
                    ;; pending `C-g` press are live simultaneously.
                    (let ((quit-flag t))
                      (write-region "ready\n" nil ready-file nil 'silent)
                      ;; Pure float-time spin (ZERO specpdl/unbind_to) while the
                      ;; harness immediately injects a real X11 C-g (`focus = false`).
                      (let ((t0 (float-time)))
                        (while (< (- (float-time) t0) 0.4)
                          nil))
                      ;; 1. Nested `(let ((quit-flag nil)) ...)` MUST suspend
                      ;;    BOTH raw `quit-flag` and the owned pending `C-g`.
                      (let ((quit-flag nil))
                        (setq let-seen (if quit-flag "t" "nil"))
                        (setq let-sum (let ((inhibit-quit nil))
                                        (eval '(+ 1 1)))))
                      ;; 2. `unwind-protect` cleanup MUST likewise suspend BOTH
                      ;;    raw `quit-flag` and the owned pending `C-g`, then
                      ;;    restore `quit-flag = t` on normal cleanup exit.
                      (unwind-protect
                          nil
                        (setq uw-seen (if quit-flag "t" "nil"))
                        (setq uw-sum (let ((inhibit-quit nil))
                                       (eval '(+ 1 1)))))
                      (setq after-qf (if quit-flag t :json-false))
                      (setq quit-flag nil))
                    "ok")
                (quit (format "quit:%S" err))
                (error (format "error:%S" err)))))
         `((outcome . ,outcome)
           (let_seen . ,let-seen)
           (let_sum . ,let-sum)
           (uw_seen . ,uw-seen)
           (uw_sum . ,uw-sum)
           (after_qf . ,after-qf)))))))

(let* ((loaded-file (getenv "R8_N1_LOADED"))
       (ready-file (getenv "R8_N1_READY"))
       (result-file (getenv "R8_N1_RESULT"))
       (started nil))
  (global-set-key
   "s"
   (lambda ()
     (interactive)
     (unless started
       (setq started t)
       (let ((payload (r8-n1-body ready-file)))
         (write-region (json-encode payload) nil result-file nil 'silent)
         ;; Keep the X11 window alive briefly so xdotool's KeyRelease for ctrl+g
         ;; does not race against window destruction (BadWindow).
         (run-at-time 0.15 nil (lambda () (kill-emacs 0)))))))
  (run-at-time 0.1 nil (lambda () (write-region "loaded\n" nil loaded-file nil 'silent))))
"#;

/// #18052 r8 MAJOR N1 + R1 (attested GNU 31.1 GUI X11 oracle):
/// Under `inhibit-quit = t` on a GUI frame, when an outer `(let ((quit-flag t)) ...)`
/// has raw `quit-flag = t` AND a real X11 `C-g` keypress arrives, BOTH a nested
/// `(let ((quit-flag nil)) ...)` AND an `unwind-protect` cleanup MUST observe
/// `quit-flag == nil` and evaluate `(let ((inhibit-quit nil)) (eval '(+ 1 1)))` => `2`
/// WITHOUT signaling `quit`, then restore `quit-flag == t` on normal exit — matching
/// attested GNU Emacs 31.1 identically.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn s3b_7b_r8_n1_raw_quit_flag_plus_cg_does_not_quit_inside_unwind_protect_cleanup_like_gnu() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf();
    let gnu = neomacs_test_oracle::gnu::gnu_oracle().executable_path();
    let neo = neomacs_binary(&root);

    let run_one = |program: &Path, label: &str| -> JsonValue {
        let artifacts = scenario_dir(&root, &format!("r8-n1-{label}"));
        let script_path = artifacts.join("probe.el");
        let loaded_path = artifacts.join("loaded");
        let ready_path = artifacts.join("ready");
        let result_path = artifacts.join("result.json");
        fs::write(&script_path, R8_N1_RAW_PLUS_CG_UNWIND_PROBE_EL).expect("write probe.el");

        let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
            .start_session(&artifacts.join("session"))
            .expect("start headless Xvfb");
        let session = &session;
        let cap = HangCap::from_secs(25);

        let mut cmd = Command::new(program);
        cmd.args(["-Q", "-l"])
            .arg(&script_path)
            .envs(session.env().iter().map(|(k, v)| (k, v)))
            .env("GDK_BACKEND", "x11")
            .env("GSETTINGS_BACKEND", "memory")
            .env("R8_N1_LOADED", &loaded_path)
            .env("R8_N1_READY", &ready_path)
            .env("R8_N1_RESULT", &result_path)
            .stdout(fs::File::create(artifacts.join("stdout.log")).unwrap())
            .stderr(fs::File::create(artifacts.join("stderr.log")).unwrap())
            .stdin(Stdio::null());
        let mut editor = ChildGuard(cmd.spawn().expect("spawn X11 editor"));

        let window_id = wait_for_x11_window(&cap, session, &artifacts, &mut editor);
        wait_until(&cap, &format!("{label} loaded"), &artifacts, || {
            loaded_path.exists().then_some(())
        });

        let mut polls = 0u32;
        wait_until(&cap, &format!("{label} ready"), &artifacts, || {
            if ready_path.exists() {
                return Some(());
            }
            if polls % 20 == 0 {
                send_x11_keys(session, &window_id, true, "s");
            }
            polls += 1;
            None
        });

        // Send a real X11 C-g without re-running `windowfocus --sync` (matches all other
        // tests in this file: the window is already focused from `"s"`, and the Lisp
        // thread is spinning in `float-time` so `windowfocus --sync` would stall).
        send_x11_keys(session, &window_id, false, "ctrl+g");

        wait_for_exit(&cap, &format!("{label} exit"), &artifacts, &mut editor);
        let raw = fs::read_to_string(&result_path).expect("read result.json");
        serde_json::from_str(&raw).unwrap_or_else(|e| panic!("invalid JSON {raw:?}: {e}"))
    };

    let gnu_data = run_one(&gnu, "gnu");
    let neo_data = run_one(&neo, "neo");
    eprintln!("GNU N1 GUI: {gnu_data}\nNeo N1 GUI: {neo_data}");

    assert_eq!(gnu_data["outcome"], "ok", "GNU N1/R1 contract: {gnu_data}");
    assert_eq!(
        gnu_data["let_seen"], "nil",
        "GNU N1/R1 contract: {gnu_data}"
    );
    assert_eq!(gnu_data["let_sum"], 2, "GNU N1/R1 contract: {gnu_data}");
    assert_eq!(gnu_data["uw_seen"], "nil", "GNU N1/R1 contract: {gnu_data}");
    assert_eq!(gnu_data["uw_sum"], 2, "GNU N1/R1 contract: {gnu_data}");
    assert_eq!(
        gnu_data["after_qf"],
        JsonValue::Bool(true),
        "GNU N1/R1 contract: {gnu_data}"
    );
    assert_eq!(
        neo_data, gnu_data,
        "Neomacs N1/R1 GUI behavior diverged from attested GNU 31.1"
    );
}
