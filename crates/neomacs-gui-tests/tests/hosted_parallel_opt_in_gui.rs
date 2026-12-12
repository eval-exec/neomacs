//! Step 11 P3 hosted-GUI opt-in parallel-era E2E rows.
//!
//! Launches the real Neomacs GUI binary on a private headless Xvfb display
//! with zero parallel opt-in environment variables (`NEOVM_THREADS` unset, no
//! `NEOVM_PARALLEL_HOSTED`).
//!
//! Covered rows:
//! - `hosted_gui_opt_in_parallel_thread_admits_after_redisplay_and_runs_display_and_process`:
//!   forces a real GUI `(redisplay t)` first (populating live `CollectionReads`
//!   observation certificates in `RedisplayRuntime` / `LayoutEngine` and
//!   per-buffer `CachedWordWrapPolicy`), then invokes `neomacs-make-parallel-thread`
//!   across an interactive `BetweenCommands` boundary and verifies that a
//!   parallel owner runs arithmetic, GUI `frame-pixel-width` + `(redisplay t)`
//!   + `posn-at-point`, and `make-process` + `accept-process-output` cleanly.
//! - `hosted_gui_make_thread_only_keeps_parallel_era_inactive`:
//!   verifies that a hosted GUI session that only uses ordinary `make-thread`
//!   stays cleanly operational with no parallel-era activation.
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

fn scenario_dir(name: &str) -> neomacs_test_env::TestScratchDir {
    let dir = neomacs_test_env::TestScratchDir::new(&format!("gui-hosted-parallel-opt-in-{name}"))
        .expect("create owned GUI scratch");
    fs::create_dir_all(&dir).expect("create hosted parallel GUI artifact directory");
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
        let log = fs::read_to_string(artifacts.join("neomacs.log")).unwrap_or_default();
        panic!(
            "{label} failed with {status}; artifacts: {}\n--- stderr ---\n{stderr}\n--- neomacs.log (tail) ---\n{}",
            artifacts.display(),
            log.lines()
                .rev()
                .take(40)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn spawn_x11_editor(
    binary: &Path,
    script: &Path,
    session: &DisplaySession,
    artifacts: &Path,
) -> ChildGuard {
    let mut cmd = Command::new(binary);
    cmd.args(["-Q", "-l"])
        .arg(script)
        .envs(session.env().iter().map(|(k, v)| (k, v)))
        .env("GDK_BACKEND", "x11")
        .env("GSETTINGS_BACKEND", "memory")
        .env_remove("NEOVM_THREADS")
        .stdout(fs::File::create(artifacts.join("stdout.log")).unwrap())
        .stderr(fs::File::create(artifacts.join("stderr.log")).unwrap())
        .stdin(Stdio::null());
    ChildGuard(cmd.spawn().expect("spawn X11 editor"))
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

fn wait_for_x11_focus(
    cap: &HangCap,
    session: &DisplaySession,
    artifacts: &Path,
    child: &mut ChildGuard,
) -> String {
    wait_until(cap, "X11 visible focused window", artifacts, || {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "editor exited before its X11 window focused; artifacts: {}",
            artifacts.display()
        );
        let out = x11_tool_output(
            session,
            "xdotool",
            &["search", "--onlyvisible", "--class", "Emacs"],
        )?;
        let wid = out
            .lines()
            .map(str::trim)
            .find(|id| !id.is_empty())?
            .to_owned();
        let _ = x11_tool_output(session, "xdotool", &["windowfocus", "--sync", &wid]);
        let focused = x11_tool_output(session, "xdotool", &["getwindowfocus"])?;
        (focused == wid).then_some(wid)
    })
}

fn read_json_file(path: &Path) -> JsonValue {
    let text = fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("invalid json in {}: {e}\n{text}", path.display()))
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn hosted_gui_make_thread_only_keeps_parallel_era_inactive() {
    let root = neomacs_infra::workspace_root();
    let artifacts = scenario_dir("plain-make-thread");
    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .expect("start Xvfb");
    let result_path = artifacts.join("result.json");
    let script_path = artifacts.join("probe.el");
    fs::write(
        &script_path,
        format!(
            r#";; -*- lexical-binding: t; -*-
(require 'json)
(setq inhibit-startup-screen t)
(run-with-idle-timer
 0.1 nil
 (lambda ()
   (condition-case err
       (progn
         (switch-to-buffer (get-buffer-create "*p3-gui-plain*"))
         (insert "plain hosted GUI redisplay\n")
         (redisplay t)
         (let* ((graphic (and (display-graphic-p) t))
                (res (thread-join (make-thread (lambda () 'plain-gui-ok))))
                (doc (documentation 'neomacs-make-parallel-thread))
                (has-keeper
                 (let ((found nil))
                   (dolist (tid (directory-files "/proc/self/task" nil "^[0-9]+$"))
                     (let ((comm-file (format "/proc/self/task/%s/comm" tid)))
                       (when (file-readable-p comm-file)
                         (with-temp-buffer
                           (insert-file-contents comm-file)
                           (when (string-match-p "neomacs-keeper" (buffer-string))
                             (setq found t))))))
                   found)))
           (with-temp-file {:?}
             (insert
              (json-encode
               `((graphic . ,(if graphic t :json-false))
                 (result . ,(symbol-name res))
                 (has_keeper . ,(if has-keeper t :json-false))
                 (has_jit_caveat . ,(if (and (stringp doc)
                                             (string-match-p "legacy serial JIT" doc))
                                        t :json-false))))))
           (kill-emacs 0)))
     (error
      (princ (format "PROBE-ERROR: %S\n" err) #'external-debugging-output)
      (kill-emacs 1)))))
"#,
            result_path.display().to_string(),
        ),
    )
    .expect("write probe script");

    let binary = neomacs_binary(&root);
    let mut child = spawn_x11_editor(&binary, &script_path, &session, &artifacts);
    let cap = HangCap::from_secs(60);
    wait_for_exit(
        &cap,
        "hosted_gui_make_thread_only_keeps_parallel_era_inactive",
        &artifacts,
        &mut child,
    );

    let json = read_json_file(&result_path);
    assert_eq!(json["graphic"], JsonValue::Bool(true), "result={json}");
    assert_eq!(
        json["result"],
        JsonValue::String("plain-gui-ok".into()),
        "result={json}"
    );
    assert_eq!(
        json["has_keeper"],
        JsonValue::Bool(false),
        "plain make-thread in hosted GUI must NOT open a parallel era (0 keeper threads): {json}"
    );
    assert_eq!(
        json["has_jit_caveat"],
        JsonValue::Bool(true),
        "neomacs-make-parallel-thread docstring must document legacy serial JIT withdrawal: {json}"
    );
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn hosted_gui_opt_in_parallel_thread_admits_after_redisplay_and_runs_display_and_process() {
    let root = neomacs_infra::workspace_root();
    let artifacts = scenario_dir("parallel-opt-in");
    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .expect("start Xvfb");
    let ready_path = artifacts.join("ready");
    let armed_path = artifacts.join("armed");
    let result_path = artifacts.join("result.json");
    let script_path = artifacts.join("probe.el");
    fs::write(
        &script_path,
        format!(
            r#";; -*- lexical-binding: t; -*-
(require 'json)
(setq inhibit-startup-screen t)
(defvar p3-gui-first-res nil)

(defun p3-gui-arm-parallel-era ()
  (interactive)
  (condition-case err
      (progn
        ;; Populate real GUI RedisplayRuntime + LayoutEngine + CachedWordWrapPolicy
        ;; CollectionReads certificates right before arming the hosted parallel era.
        (switch-to-buffer (get-buffer-create "*p3-gui-opt-in*"))
        (erase-buffer)
        (setq word-wrap t)
        (insert "P3-GUI-LINE-1\nP3-GUI-LINE-2-PARALLEL\n")
        (goto-char 18)
        (redisplay t)
        (setq p3-gui-first-res
              (thread-join
               (neomacs-make-parallel-thread (lambda () (+ 20 22)) "p3-gui-arm")))
        (with-temp-file {:?}
          (insert "armed\n")))
    (error
     (princ (format "ARM-ERROR: %S\n" err) #'external-debugging-output)
     (kill-emacs 1))))

(defun p3-gui-run-parallel-probe ()
  (interactive)
  (condition-case err
      (let* ((graphic (and (display-graphic-p) t))
             (main-width (frame-pixel-width))
             ;; Post-BetweenCommands: hosted parallel era is active; run an opt-in
             ;; parallel owner that exercises arithmetic, GUI display queries +
             ;; redisplay, and subprocess wait, and observes both the live
             ;; `neomacs-keeper` thread and its own `neomacs-par-*` OS thread name.
             (has-keeper
              (let ((found nil))
                (dolist (tid (directory-files "/proc/self/task" nil "^[0-9]+$"))
                  (let ((comm-file (format "/proc/self/task/%s/comm" tid)))
                    (when (file-readable-p comm-file)
                      (with-temp-buffer
                        (insert-file-contents comm-file)
                        (when (string-match-p "neomacs-keeper" (buffer-string))
                          (setq found t))))))
                found))
             (second-res
              (thread-join
               (neomacs-make-parallel-thread
                (lambda ()
                  (let* ((comm (with-temp-buffer
                                 (insert-file-contents "/proc/thread-self/comm")
                                 (replace-regexp-in-string "[ \t\n\r]+\\'" "" (buffer-string))))
                         (w (frame-pixel-width))
                         (sum (let ((acc 0))
                                (dotimes (i 200) (setq acc (+ acc i)))
                                acc))
                         (out ""))
                    (let ((p (make-process
                              :name "p3-gui-echo"
                              :command '("/bin/sh" "-c" "printf p3-gui-proc-ok")
                              :filter (lambda (_proc chunk)
                                        (setq out (concat out chunk))))))
                      (while (process-live-p p)
                        (accept-process-output p 0.5))
                      (accept-process-output p 0.05))
                    (with-current-buffer "*p3-gui-opt-in*"
                      (redisplay t)
                      (let ((pt (posn-point (posn-at-point (point) (selected-window)))))
                        (list w sum out pt comm)))))
                "p3-gui-work"))))
        (with-temp-file {:?}
          (insert
           (json-encode
            `((graphic . ,(if graphic t :json-false))
              (has_keeper . ,(if has-keeper t :json-false))
              (main_width . ,main-width)
              (first_res . ,p3-gui-first-res)
              (worker_width . ,(nth 0 second-res))
              (worker_sum . ,(nth 1 second-res))
              (worker_proc . ,(nth 2 second-res))
              (worker_posn_point . ,(nth 3 second-res))
              (worker_comm . ,(nth 4 second-res))))))
        (kill-emacs 0))
    (error
     (princ (format "PROBE-ERROR: %S\n" err) #'external-debugging-output)
     (kill-emacs 1))))

(global-set-key (kbd "a") #'p3-gui-arm-parallel-era)
(global-set-key (kbd "b") #'p3-gui-run-parallel-probe)

(run-with-idle-timer
 0.1 nil
 (lambda ()
   (switch-to-buffer (get-buffer-create "*p3-gui-opt-in*"))
   (setq word-wrap t)
   (insert "pre-command GUI redisplay\n")
   (redisplay t)
   (with-temp-file {:?}
     (insert "ready\n"))))
"#,
            armed_path.display().to_string(),
            result_path.display().to_string(),
            ready_path.display().to_string(),
        ),
    )
    .expect("write probe script");

    let binary = neomacs_binary(&root);
    let mut child = spawn_x11_editor(&binary, &script_path, &session, &artifacts);
    let cap = HangCap::from_secs(60);
    let wid = wait_for_x11_focus(&cap, &session, &artifacts, &mut child);
    wait_until(&cap, "GUI probe ready marker", &artifacts, || {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "editor exited before ready marker; artifacts: {}",
            artifacts.display()
        );
        ready_path.exists().then_some(())
    });

    // Command 1 (`a`): mid-command opt-in arms BetweenCommands upgrade.
    // Omit `--window` so xdotool delivers a real XTest key event.
    let _ = x11_tool_output(&session, "xdotool", &["windowfocus", "--sync", &wid]);
    let sent_a = x11_tool_output(&session, "xdotool", &["key", "a"]);
    assert!(sent_a.is_some(), "failed to send 'a' key via xdotool");
    wait_until(&cap, "GUI probe armed marker", &artifacts, || {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "editor exited before armed marker; artifacts: {}",
            artifacts.display()
        );
        armed_path.exists().then_some(())
    });

    // Command 2 (`b`): runs after BetweenCommands has released live
    // CollectionReads certificates and opened the hosted parallel era.
    let _ = x11_tool_output(&session, "xdotool", &["windowfocus", "--sync", &wid]);
    let sent_b = x11_tool_output(&session, "xdotool", &["key", "b"]);
    assert!(sent_b.is_some(), "failed to send 'b' key via xdotool");

    wait_for_exit(
        &cap,
        "hosted_gui_opt_in_parallel_thread_admits_after_redisplay_and_runs_display_and_process",
        &artifacts,
        &mut child,
    );

    let json = read_json_file(&result_path);
    assert_eq!(json["graphic"], JsonValue::Bool(true), "result={json}");
    assert_eq!(
        json["has_keeper"],
        JsonValue::Bool(true),
        "hosted GUI parallel opt-in must open a live neomacs-keeper era after BetweenCommands: {json}"
    );
    assert_eq!(json["first_res"], JsonValue::from(42), "result={json}");
    assert_eq!(
        json["worker_width"], json["main_width"],
        "parallel owner frame-pixel-width must match main: {json}"
    );
    assert_eq!(json["worker_sum"], JsonValue::from(19900), "result={json}");
    assert_eq!(
        json["worker_proc"],
        JsonValue::String("p3-gui-proc-ok".into()),
        "result={json}"
    );
    assert_eq!(
        json["worker_posn_point"],
        JsonValue::from(18),
        "result={json}"
    );
    let worker_comm = json["worker_comm"].as_str().unwrap_or_default();
    assert!(
        worker_comm.starts_with("neomacs-par-"),
        "expected worker to run on a real parallel owner OS thread (neomacs-par-*), got {worker_comm:?}; result={json}"
    );
}
