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

fn scenario_dir(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(format!(
        "target/neomacs-gui-tests/s3b-lift-7b-{name}-{}-{}",
        std::process::id(),
        neomacs_gui_tests::unique_nonce()
    ));
    let _ = fs::remove_dir_all(&dir);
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
