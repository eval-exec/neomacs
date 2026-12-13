//! macOS native global `NSMenu` bar contract against GNU Emacs 31.1 (`macos-ns`).
//!
//! GNU Emacs 31.1 `src/nsfns.m:3604-3605` & `src/nsmenu.m:111-516`:
//! - Top-level macOS GUI frames use the global screen menu bar (`[NSApp setMainMenu:]`)
//!   with `(menu-bar-external . nil)`, `(menu-bar-size 0 . 0)`, `window-edges` top = 0,
//!   and frame/window heights invariant across `(menu-bar-mode -1)` / `(menu-bar-mode 1)`.
//! - `menuNeedsUpdate:` lazily binds `menu-updating-frame`, runs `menu-bar-update-hook`,
//!   and populates submenus; selecting an item delivers `[(menu-bar) <pane> ... <item>]`.
//! - Switching focus between frames with `menu-bar-lines` 0 vs 1 updates the global
//!   menu bar and rejects stale generations.
//! - Opening the menu during a synchronous `set-frame-size` (`x-wait-for-event-timeout`)
//!   is serviced without deadlock and returns a fresh menu.
#![cfg(target_os = "macos")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const GEOM_PROBE_EL: &str = r#";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t
      initial-scratch-message nil)
(defvar mac-mb-log nil)

(defun mac-mb-snap (tag &optional f)
  (let* ((f (or f (selected-frame)))
         (g (frame-geometry f))
         (mb-size (cdr (assq 'menu-bar-size g)))
         (we (window-edges (frame-selected-window f))))
    (push (format "MBSNAP %s %d %s %d %d %d %d %d %d %d %d"
                  tag
                  (or (frame-parameter f 'menu-bar-lines) 0)
                  (if (cdr (assq 'menu-bar-external g)) "t" "nil")
                  (car mb-size) (cdr mb-size)
                  (nth 1 we)
                  (frame-height f)
                  (frame-pixel-height f)
                  (frame-outer-height f)
                  (window-body-height (frame-selected-window f))
                  (window-body-height (frame-selected-window f) t))
          mac-mb-log)))

(defun mac-mb-run ()
  (condition-case err
      (progn
        (sit-for 0.2)
        (mac-mb-snap "default")
        (menu-bar-mode -1)
        (sit-for 0.2)
        (mac-mb-snap "mb-off")
        (menu-bar-mode 1)
        (sit-for 0.2)
        (mac-mb-snap "mb-on")
        (set-frame-parameter nil 'menu-bar-lines 0)
        (sit-for 0.2)
        (mac-mb-snap "param-0")
        (set-frame-parameter nil 'menu-bar-lines 1)
        (sit-for 0.2)
        (mac-mb-snap "param-1")
        (let ((cf (make-frame (list (cons 'parent-frame (selected-frame))
                                    '(width . 30) '(height . 10)
                                    '(menu-bar-lines . 1)))))
          (sit-for 0.2)
          (mac-mb-snap "child" cf)
          (delete-frame cf))
        (with-temp-file (getenv "NEOMACS_MAC_MB_RESULT")
          (dolist (line (nreverse mac-mb-log))
            (insert line "\n"))
          (insert "MAC-MB-PASS\n")))
    (error
     (with-temp-file (getenv "NEOMACS_MAC_MB_RESULT")
       (insert (format "ERR %S\n" err)))))
  (kill-emacs 0))

(run-at-time 0.4 nil #'mac-mb-run)
"#;

#[derive(Clone, Debug, PartialEq, Eq)]
struct MbSnap {
    tag: String,
    mb_lines: i64,
    mb_external: bool,
    mb_w: i64,
    mb_h: i64,
    win_top: i64,
    frame_h: i64,
    frame_px_h: i64,
    frame_outer_h: i64,
    body_h: i64,
    body_px_h: i64,
}

fn parse_mb(output: &str) -> Vec<MbSnap> {
    output
        .lines()
        .filter_map(|line| line.strip_prefix("MBSNAP "))
        .map(|record| {
            let f: Vec<&str> = record.split_whitespace().collect();
            assert_eq!(f.len(), 11, "malformed MBSNAP record: {record}");
            let n = |idx: usize| f[idx].parse::<i64>().expect("integer field");
            MbSnap {
                tag: f[0].to_owned(),
                mb_lines: n(1),
                mb_external: f[2] == "t",
                mb_w: n(3),
                mb_h: n(4),
                win_top: n(5),
                frame_h: n(6),
                frame_px_h: n(7),
                frame_outer_h: n(8),
                body_h: n(9),
                body_px_h: n(10),
            }
        })
        .collect()
}

fn neo_binary(root: &Path) -> PathBuf {
    std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"))
}

fn observe_mb(root: &Path, artifacts: &Path, binary: &Path) -> (Vec<MbSnap>, String) {
    let dir = neomacs_test_env::TestScratchDir::new(&scratch_label(artifacts))
        .expect("create owned GUI scratch");
    let script = dir.join("mb-probe.el");
    let result_path = dir.join("result.txt");
    fs::write(&script, GEOM_PROBE_EL).expect("write macOS menu-bar geometry probe");
    let plan = GuiTestPlan::new(
        GuiBackend::Macos,
        root,
        &dir,
        GuiScenario::new("macos-menu-bar-geometry", &script),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        script.display().to_string(),
    ])
    .with_env(
        "NEOMACS_MAC_MB_RESULT",
        result_path.to_string_lossy().into_owned(),
    );
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(20)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let raw = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{result:#?}\noutput:\n{raw}\nstderr:\n{stderr}");
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(raw.contains("MAC-MB-PASS"), "{context}");
    (parse_mb(&raw), raw)
}

#[test]
fn macos_menu_bar_geometry_and_mode_toggles_match_gnu() {
    let root = neomacs_infra::workspace_root();
    let base = root.join(format!(
        "target/neomacs-gui-tests/macos-menu-bar-geometry-{}",
        std::process::id()
    ));
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let neomacs_bin = neo_binary(&root);

    let (gnu, gnu_out) = observe_mb(&root, &base.join("gnu"), &oracle.executable_path());
    let (neo, neo_out) = observe_mb(&root, &base.join("neo"), &neomacs_bin);

    assert_eq!(gnu.len(), 6, "GNU output:\n{gnu_out}");
    assert_eq!(neo.len(), 6, "Neomacs output:\n{neo_out}");

    for (g, a) in gnu.iter().zip(neo.iter()) {
        assert_eq!(a.tag, g.tag);
        assert_eq!(
            a.mb_lines, g.mb_lines,
            "menu-bar-lines mismatch at {}:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}",
            a.tag
        );
        assert_eq!(
            a.mb_external, g.mb_external,
            "menu-bar-external mismatch at {}:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}",
            a.tag
        );
        assert_eq!(
            (a.mb_w, a.mb_h),
            (g.mb_w, g.mb_h),
            "menu-bar-size mismatch at {}:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}",
            a.tag
        );
        assert_eq!(
            a.win_top, g.win_top,
            "window-edges top mismatch at {}:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}",
            a.tag
        );
    }

    // Just like GNU macos-ns, toggling menu-bar-mode or menu-bar-lines must
    // leave frame/window heights invariant because the menu bar is global.
    let base_neo = &neo[0];
    for a in &neo[1..5] {
        assert_eq!(
            (
                a.frame_h,
                a.frame_px_h,
                a.frame_outer_h,
                a.body_h,
                a.body_px_h
            ),
            (
                base_neo.frame_h,
                base_neo.frame_px_h,
                base_neo.frame_outer_h,
                base_neo.body_h,
                base_neo.body_px_h
            ),
            "macOS global menu-bar toggle must not change frame/window heights at {}:\n{neo_out}",
            a.tag
        );
    }
}

#[cfg(feature = "gui-test-control")]
mod native_nsmenu_e2e {
    use super::*;
    use neomacs_gui_tests::{HangCap, MIN_NEGATIVE_SOAK, NegativeSoak};
    use std::process::{Child, Command, Stdio};
    use std::thread;

    const GNU_EVENT_SHAPE_PROBE_EL: &str = r#";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t initial-scratch-message nil)
(defvar gnu-mb-events nil)
(defun gnu-mb-item-cmd ()
  (interactive)
  (push (format "ITEM keys=%S vec=%S last-in=%S last-cmd=%S"
                (this-command-keys)
                (this-command-keys-vector)
                last-input-event
                last-command-event)
        gnu-mb-events))
(defun gnu-mb-leaf-cmd ()
  (interactive)
  (push (format "LEAF keys=%S vec=%S last-in=%S last-cmd=%S"
                (this-command-keys)
                (this-command-keys-vector)
                last-input-event
                last-command-event)
        gnu-mb-events))
(let ((sub (make-sparse-keymap "Sub"))
      (top (make-sparse-keymap "TestMenu")))
  (define-key sub [leaf] '("Leaf Item" . gnu-mb-leaf-cmd))
  (define-key top [sub] (cons "Submenu" sub))
  (define-key top [item] '("Dynamic Item v1" . gnu-mb-item-cmd))
  (define-key global-map [menu-bar test] (cons "TestMenu" top)))
(run-at-time 0.3 nil (lambda ()
  (setq unread-command-events
        (append (list (cons t '(menu-bar)) (cons t 'test) (cons t 'item))
                unread-command-events))))
(run-at-time 0.5 nil (lambda ()
  (setq unread-command-events
        (append (list (cons t '(menu-bar)) (cons t 'test) (cons t 'sub) (cons t 'leaf))
                unread-command-events))))
(run-at-time 0.8 nil (lambda ()
  (with-temp-file (getenv "NEOMACS_GNU_MB_EVENTS")
    (insert (mapconcat #'identity (nreverse gnu-mb-events) "\n") "\n"))
  (kill-emacs 0)))
"#;

    fn observe_gnu_event_shape(root: &Path, dir: &Path, gnu_bin: &Path) -> Vec<String> {
        let dir = neomacs_test_env::TestScratchDir::new(&scratch_label(dir))
            .expect("create owned GUI scratch");
        let script = dir.join("gnu-events.el");
        let out_path = dir.join("gnu-events.txt");
        fs::write(&script, GNU_EVENT_SHAPE_PROBE_EL).expect("write GNU event-shape probe");
        let plan = GuiTestPlan::new(
            GuiBackend::Macos,
            root,
            &dir,
            GuiScenario::new("macos-menu-bar-gnu-events", &script),
        )
        .without_paint_proof()
        .with_program(gnu_bin.to_path_buf())
        .with_args([
            "-Q".to_string(),
            "-l".to_string(),
            script.display().to_string(),
        ])
        .with_env(
            "NEOMACS_GNU_MB_EVENTS",
            out_path.to_string_lossy().into_owned(),
        );
        let result = plan
            .run_with(
                &mut ProcessGuiCommandRunner,
                GuiRunOptions::with_timeout(Duration::from_secs(30)),
            )
            .unwrap();
        assert!(!result.timed_out, "{result:#?}");
        assert_eq!(result.exit_code, Some(0), "{result:#?}");
        fs::read_to_string(&out_path)
            .expect("read GNU event shape output")
            .lines()
            .map(ToOwned::to_owned)
            .collect()
    }

    struct ChildGuard(Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn send_ctrl(ctrl_dir: &Path, command: &str) -> serde_json::Value {
        let reply_path = ctrl_dir.join("reply");
        let cmd_path = ctrl_dir.join("cmd");
        let _ = fs::remove_file(&reply_path);
        fs::write(&cmd_path, command).expect("write macOS menu test control cmd");
        let cap = HangCap::from_secs(10);
        loop {
            if let Ok(raw) = fs::read_to_string(&reply_path) {
                let _ = fs::remove_file(&reply_path);
                return serde_json::from_str(&raw)
                    .unwrap_or_else(|e| panic!("invalid JSON reply for {command:?}: {e}: {raw}"));
            }
            cap.assert_not_expired(format!(
                "waiting for reply to macOS menu test command: {command}"
            ));
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_for_file(path: &Path, label: &str) -> String {
        let cap = HangCap::from_secs(15);
        loop {
            if let Ok(raw) = fs::read_to_string(path) {
                return raw;
            }
            cap.assert_not_expired(format!("waiting for {label}"));
            thread::sleep(Duration::from_millis(20));
        }
    }

    const NSMENU_E2E_EL: &str = r#";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t
      initial-scratch-message nil)
(defvar mac-e2e-dir (getenv "NEOMACS_MAC_E2E_DIR"))
(defvar mac-e2e-hook-count 0)
(defvar mac-e2e-hook-frame-ok nil)
(defvar mac-e2e-dynamic-label "Dynamic Item v0")
(defvar mac-e2e-events nil)
(defvar mac-e2e-alt-count 0)
(defvar mac-e2e-in-geom nil)
(defvar mac-e2e-in-mode-line-eval nil)
(defvar mac-e2e-in-redisplay nil)
(defvar mac-e2e-reentrant-geom 0)
(defvar mac-e2e-reentrant-mode-line 0)
(defvar mac-e2e-reentrant-redisplay 0)
(defvar mac-e2e-frame-a nil)
(defvar mac-e2e-frame-b nil)
(defvar mac-e2e-switch-count 0)

(add-hook 'pre-command-hook
          (lambda ()
            (when (eq this-command 'handle-switch-frame)
              (setq mac-e2e-switch-count (1+ mac-e2e-switch-count)))))

(defun mac-e2e-write (name content)
  (let ((tmp (expand-file-name (concat name ".tmp") mac-e2e-dir))
        (dst (expand-file-name name mac-e2e-dir)))
    (with-temp-file tmp (insert content))
    (rename-file tmp dst t)))

(defun mac-e2e-item-cmd ()
  (interactive)
  (push (format "ITEM keys=%S vec=%S last-in=%S last-cmd=%S"
                (this-command-keys)
                (this-command-keys-vector)
                last-input-event
                last-command-event)
        mac-e2e-events)
  (mac-e2e-write "events.txt" (mapconcat #'identity (nreverse (copy-sequence mac-e2e-events)) "\n")))

(defun mac-e2e-leaf-cmd ()
  (interactive)
  (push (format "LEAF keys=%S vec=%S last-in=%S last-cmd=%S"
                (this-command-keys)
                (this-command-keys-vector)
                last-input-event
                last-command-event)
        mac-e2e-events)
  (mac-e2e-write "events.txt" (mapconcat #'identity (nreverse (copy-sequence mac-e2e-events)) "\n")))

(defun mac-e2e-alt-cmd ()
  (interactive)
  (setq mac-e2e-alt-count (1+ mac-e2e-alt-count))
  (push "ALT-WRONG-CMD" mac-e2e-events)
  (mac-e2e-write "events.txt" (mapconcat #'identity (nreverse (copy-sequence mac-e2e-events)) "\n")))

(let ((sub (make-sparse-keymap "Sub"))
      (top (make-sparse-keymap "TestMenu"))
      (alt (make-sparse-keymap "AltMenu")))
  (define-key sub [leaf] '("Leaf Item" . mac-e2e-leaf-cmd))
  (define-key top [sub] (cons "Submenu" sub))
  (define-key top [sep] '(menu-item "--"))
  (define-key top [disabled-item] '(menu-item "Disabled Item" ignore :enable nil))
  (define-key top [toggle-item] '(menu-item "Checked Item" ignore :button (:toggle . t)))
  (define-key top [item] '(menu-item mac-e2e-dynamic-label mac-e2e-item-cmd))
  (define-key global-map [menu-bar test] (cons "TestMenu" top))
  (define-key alt [alt-item] '("Alt Action" . mac-e2e-alt-cmd))
  (define-key global-map [menu-bar alt] (cons "AltMenu" alt)))

(add-hook 'menu-bar-update-hook
          (lambda ()
            (setq mac-e2e-hook-count (1+ mac-e2e-hook-count))
            (when mac-e2e-in-geom
              (setq mac-e2e-reentrant-geom (1+ mac-e2e-reentrant-geom)))
            (when mac-e2e-in-mode-line-eval
              (setq mac-e2e-reentrant-mode-line (1+ mac-e2e-reentrant-mode-line)))
            (when mac-e2e-in-redisplay
              (setq mac-e2e-reentrant-redisplay (1+ mac-e2e-reentrant-redisplay)))
            (when (eq menu-updating-frame (selected-frame))
              (setq mac-e2e-hook-frame-ok t))
            (setq mac-e2e-dynamic-label
                  (format "Dynamic Item v%d" mac-e2e-hook-count))))

(defun mac-e2e-poll ()
  (let ((cmd-file (expand-file-name "lisp-cmd" mac-e2e-dir)))
    (when (file-exists-p cmd-file)
      (let ((cmd (with-temp-buffer
                   (insert-file-contents cmd-file)
                   (string-trim (buffer-string)))))
        (delete-file cmd-file)
        (cond
         ((string= cmd "check-hook")
          (mac-e2e-write "lisp-reply"
                         (format "hook=%d frame-ok=%S events=%d alt=%d re-geom=%d re-redisp=%d sel-a=%S switch=%d"
                                 mac-e2e-hook-count
                                 mac-e2e-hook-frame-ok
                                 (length mac-e2e-events)
                                 mac-e2e-alt-count
                                 mac-e2e-reentrant-geom
                                 mac-e2e-reentrant-redisplay
                                 (and mac-e2e-frame-a (eq (selected-frame) mac-e2e-frame-a))
                                 mac-e2e-switch-count)))
         ((string= cmd "geom-loop")
          (let ((mac-e2e-in-geom t))
            (mac-e2e-write "geom-started" "go")
            (let ((deadline (+ (float-time) 0.12)))
              (while (< (float-time) deadline)
                (frame-pixel-height))))
          (mac-e2e-write "lisp-reply"
                         (format "re-geom=%d" mac-e2e-reentrant-geom)))
         ((string= cmd "redisplay-loop")
          (let ((mode-line-format
                 '((:eval (let ((mac-e2e-in-mode-line-eval t))
                            (unless (file-exists-p (expand-file-name "redisp-started" mac-e2e-dir))
                              (mac-e2e-write "redisp-started" "go"))
                            (let ((deadline (+ (float-time) 0.01)))
                              (while (< (float-time) deadline)))
                            "ML")))))
            (let ((mac-e2e-in-redisplay t))
              (dotimes (_ 12)
                (force-mode-line-update t)
                (redisplay t))))
          (mac-e2e-write "lisp-reply"
                         (format "re-ml=%d re-redisp=%d"
                                 mac-e2e-reentrant-mode-line
                                 mac-e2e-reentrant-redisplay)))
         ((string= cmd "switch-to-zero-mb-frame")
          (setq mac-e2e-frame-b (selected-frame))
          (setq mac-e2e-frame-a (make-frame '((menu-bar-lines . 0) (width . 40) (height . 15))))
          (select-frame-set-input-focus mac-e2e-frame-a)
          (redisplay t)
          (setq mac-e2e-switch-count 0)
          (mac-e2e-write "lisp-reply" "switched-a"))
         ((string= cmd "switch-back-to-b")
          (select-frame-set-input-focus mac-e2e-frame-b)
          (delete-frame mac-e2e-frame-a)
          (redisplay t)
          (mac-e2e-write "lisp-reply" "switched-b"))
         ((string= cmd "sync-resize")
          (setq x-wait-for-event-timeout 0.5)
          (mac-e2e-write "resize-started" "go")
          (set-frame-size nil 92 36)
          (mac-e2e-write "lisp-reply"
                         (format "resized=%dx%d hook=%d"
                                 (frame-width) (frame-height) mac-e2e-hook-count)))
         ((string= cmd "quit")
          (kill-emacs 0)))))))

(run-with-timer 0.05 0.03 #'mac-e2e-poll)
(run-at-time 0.4 nil (lambda ()
                       (redisplay t)
                       (mac-e2e-write "ready" "ok")))
"#;

    fn send_lisp(dir: &Path, cmd: &str) -> String {
        let reply = dir.join("lisp-reply");
        let _ = fs::remove_file(&reply);
        let tmp = dir.join("lisp-cmd.tmp");
        let dst = dir.join("lisp-cmd");
        fs::write(&tmp, cmd).expect("write lisp-cmd");
        fs::rename(&tmp, &dst).expect("rename lisp-cmd");
        let raw = wait_for_file(&reply, cmd);
        let _ = fs::remove_file(&reply);
        raw
    }

    #[test]
    fn macos_native_nsmenu_drives_selection_hooks_two_frames_and_sync_resize() {
        let root = neomacs_infra::workspace_root();
        let dir = neomacs_test_env::TestScratchDir::new("gui-macos-nsmenu-e2e")
            .expect("create owned GUI scratch");
        let script = dir.join("e2e.el");
        fs::write(&script, NSMENU_E2E_EL).expect("write macOS NSMenu e2e probe");

        let binary = neo_binary(&root);
        let mut editor = ChildGuard(
            Command::new(&binary)
                .args(["-Q", "-l"])
                .arg(&script)
                .env("NEOMACS_MAC_E2E_DIR", &dir)
                .env("NEOMACS_MACOS_MENU_TEST_CONTROL", &dir)
                .env("NEOMACS_LOG_FILE", dir.join("neomacs.log"))
                .stdout(fs::File::create(dir.join("stdout.log")).unwrap())
                .stderr(fs::File::create(dir.join("stderr.log")).unwrap())
                .stdin(Stdio::null())
                .spawn()
                .expect("spawn neomacs"),
        );

        let _ = wait_for_file(&dir.join("ready"), "editor ready");

        // 1. Trigger real `menuNeedsUpdate:` on TestMenu; verify hooks ran with
        //    `menu-updating-frame`, item states (enabled/disabled/checked/separator),
        //    and `menu-bar-final-items` ordering (Help at the end).
        let refreshed = send_ctrl(&dir, "refresh\tTestMenu");
        assert_eq!(refreshed["ok"], true, "refresh failed: {refreshed}");
        let panes = refreshed["panes"].as_array().expect("panes array");
        let pane_titles: Vec<&str> = panes.iter().filter_map(|p| p["title"].as_str()).collect();
        assert!(
            pane_titles.contains(&"TestMenu"),
            "TestMenu missing from [NSApp mainMenu]: {pane_titles:?} full={refreshed}"
        );
        assert_eq!(
            pane_titles.last().copied(),
            Some("Help"),
            "Help must stay last per menu-bar-final-items: {pane_titles:?}"
        );
        let test_pane = panes
            .iter()
            .find(|p| p["title"] == "TestMenu")
            .expect("TestMenu pane");
        let items = test_pane["items"].as_array().expect("TestMenu items");
        let dynamic_title = items
            .iter()
            .filter_map(|i| i["title"].as_str())
            .find(|t| t.starts_with("Dynamic Item v"))
            .unwrap_or_else(|| {
                panic!("dynamic hook-updated item missing; items={items:?} full={refreshed}")
            });
        fn base_title(item: &serde_json::Value) -> &str {
            item["title"]
                .as_str()
                .and_then(|t| t.split('\t').next())
                .unwrap_or("")
        }
        assert!(
            items
                .iter()
                .any(|i| base_title(i) == "Disabled Item" && i["enabled"] == false),
            "Disabled Item must be disabled in NSMenu: {items:?}"
        );
        assert!(
            items
                .iter()
                .any(|i| base_title(i) == "Checked Item" && i["checked"] == true),
            "Checked Item must have NSControlStateValueOn in NSMenu: {items:?}"
        );
        assert!(
            items.iter().any(|i| i["separator"] == true),
            "Separator missing from NSMenu: {items:?}"
        );
        let hook_status = send_lisp(&dir, "check-hook");
        assert!(
            hook_status.contains("frame-ok=t"),
            "menu-bar-update-hook did not see menu-updating-frame == selected-frame: {hook_status}"
        );

        // 2. Drive real `[NSMenu performActionForItemAtIndex:]` for top-level item
        //    and nested submenu item; compare directly against attested macos-ns
        //    GNU Emacs 31.1 oracle event shapes.
        let oracle = neomacs_test_oracle::gnu::gnu_oracle();
        assert!(
            oracle.is_attested(),
            "set NEOVM_FORCE_ORACLE_PATH to the pinned macos-ns GNU Emacs 31.1 oracle"
        );
        let gnu_events = observe_gnu_event_shape(
            &root,
            &dir.join("gnu-event-shape"),
            &oracle.executable_path(),
        );
        assert_eq!(
            gnu_events.len(),
            2,
            "unexpected GNU event shape lines: {gnu_events:?}"
        );

        let trig1 = send_ctrl(&dir, &format!("trigger\tTestMenu\t{dynamic_title}"));
        assert_eq!(trig1["ok"], true, "trigger item failed: {trig1}");
        let gen_b = trig1["generation"].as_u64().unwrap();
        let fid_b = trig1["frame_id"].as_u64().unwrap();
        let pane_b = trig1["pane_key"].as_str().unwrap().to_owned();
        let tag_b = trig1["tag"].as_u64().unwrap();
        let ev1 = wait_for_file(&dir.join("events.txt"), "top-level item command");
        assert_eq!(
            ev1.trim(),
            gnu_events[0].trim(),
            "top-level NSMenu selection event mismatch vs attested GNU macos-ns"
        );

        let _ = fs::remove_file(dir.join("events.txt"));
        let trig2 = send_ctrl(&dir, "trigger\tTestMenu\tSubmenu\tLeaf Item");
        assert_eq!(trig2["ok"], true, "trigger nested leaf failed: {trig2}");
        let ev2 = wait_for_file(&dir.join("events.txt"), "nested submenu leaf command");
        assert_eq!(
            ev2.lines().last().unwrap_or("").trim(),
            gnu_events[1].trim(),
            "nested NSMenu selection event mismatch vs attested GNU macos-ns"
        );

        // 3. Two-frame focus switch: Frame A (`menu-bar-lines 0`) hides Emacs panes
        //    on `[NSApp mainMenu]`, stale generation from Frame B is rejected, and
        //    switching back to Frame B restores Emacs panes.
        assert_eq!(send_lisp(&dir, "switch-to-zero-mb-frame"), "switched-a");
        let cap = HangCap::from_secs(5);
        loop {
            let insp = send_ctrl(&dir, "inspect");
            if insp["panes"].as_array().is_some_and(|p| p.is_empty()) {
                break;
            }
            cap.assert_not_expired(format!(
                "switching to frame with menu-bar-lines=0 did not clear [NSApp mainMenu] panes: {insp}"
            ));
            thread::sleep(Duration::from_millis(30));
        }
        let stale_res = send_ctrl(
            &dir,
            &format!("trigger_stale\t{gen_b}\t{fid_b}\t{pane_b}\t{tag_b}"),
        );
        assert_eq!(stale_res["ok"], true);
        let _soak = NegativeSoak::observe(MIN_NEGATIVE_SOAK, Duration::from_millis(50), || {
            let after_stale = send_lisp(&dir, "check-hook");
            assert!(
                after_stale.contains("events=2")
                    && after_stale.contains("sel-a=t")
                    && after_stale.contains("switch=0"),
                "stale generation from Frame B must be rejected without switch-frame or frame change: {after_stale}"
            );
            after_stale
        });

        assert_eq!(send_lisp(&dir, "switch-back-to-b"), "switched-b");
        let cap = HangCap::from_secs(5);
        loop {
            let insp = send_ctrl(&dir, "inspect");
            if insp["panes"]
                .as_array()
                .is_some_and(|p| p.iter().any(|pane| pane["title"] == "TestMenu"))
            {
                break;
            }
            cap.assert_not_expired(format!(
                "switching back to Frame B did not restore [NSApp mainMenu] panes: {insp}"
            ));
            thread::sleep(Duration::from_millis(30));
        }

        // 4. Open menu (`menuNeedsUpdate:`) concurrently while Lisp is blocked in a
        //    synchronous `(set-frame-size nil 92 36)` (`x-wait-for-event-timeout = 0.5`).
        let dir_bg = dir.clone();
        let resize_started = dir.join("resize-started");
        let _ = fs::remove_file(&resize_started);
        let bg = thread::spawn(move || {
            let _ = wait_for_file(&resize_started, "resize-started");
            send_ctrl(&dir_bg, "refresh\tTestMenu")
        });
        let resize_reply = send_lisp(&dir, "sync-resize");
        let during_resize_menu = bg.join().expect("background menu refresh thread");
        assert!(
            resize_reply.starts_with("resized="),
            "synchronous set-frame-size failed during menu refresh: {resize_reply}"
        );
        assert_eq!(
            during_resize_menu["ok"], true,
            "menuNeedsUpdate: failed during synchronous set-frame-size: {during_resize_menu}"
        );
        let refreshed_items = during_resize_menu["panes"]
            .as_array()
            .and_then(|panes| panes.iter().find(|p| p["title"] == "TestMenu"))
            .and_then(|p| p["items"].as_array())
            .expect("TestMenu items during sync resize");
        assert!(
            refreshed_items
                .iter()
                .filter_map(|i| i["title"].as_str())
                .any(|t| t.starts_with("Dynamic Item v")),
            "menu during sync set-frame-size missing fresh dynamic item: {refreshed_items:?}"
        );

        // Clean shutdown.
        let _ = fs::write(dir.join("lisp-cmd"), "quit");
        let cap = HangCap::from_secs(10);
        loop {
            if let Some(status) = editor.0.try_wait().unwrap() {
                assert!(status.success(), "editor exited with {status:?}");
                break;
            }
            cap.assert_not_expired("editor did not exit cleanly");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn macos_native_nsmenu_hooks_do_not_reenter_geometry_or_redisplay() {
        let root = neomacs_infra::workspace_root();
        let dir = neomacs_test_env::TestScratchDir::new("gui-macos-nsmenu-b1")
            .expect("create owned GUI scratch");
        let script = dir.join("e2e.el");
        fs::write(&script, NSMENU_E2E_EL).expect("write B1 probe");

        let binary = neo_binary(&root);
        let mut editor = ChildGuard(
            Command::new(&binary)
                .args(["-Q", "-l"])
                .arg(&script)
                .env("NEOMACS_MAC_E2E_DIR", &dir)
                .env("NEOMACS_MACOS_MENU_TEST_CONTROL", &dir)
                .stdout(fs::File::create(dir.join("stdout.log")).unwrap())
                .stderr(fs::File::create(dir.join("stderr.log")).unwrap())
                .stdin(Stdio::null())
                .spawn()
                .expect("spawn neomacs"),
        );

        let _ = wait_for_file(&dir.join("ready"), "editor ready");

        // B1a: trigger menuNeedsUpdate: while Lisp is tightly looping inside (frame-pixel-height).
        let dir_bg = dir.clone();
        let geom_started = dir.join("geom-started");
        let _ = fs::remove_file(&geom_started);
        let bg = thread::spawn(move || {
            let _ = wait_for_file(&geom_started, "geom-started");
            send_ctrl(&dir_bg, "refresh\tTestMenu")
        });
        let geom_reply = send_lisp(&dir, "geom-loop");
        let _ = bg.join().expect("geom refresh thread");
        assert_eq!(
            geom_reply, "re-geom=0",
            "menu-bar-update-hook must NOT run re-entrantly inside (frame-pixel-height): {geom_reply}"
        );

        // B1b: trigger menuNeedsUpdate: while Lisp is inside 12x (force-mode-line-update t)
        //      (redisplay t) with a mode-line (:eval ...).
        //      GNU `update_menu_bar` (`xdisp.c:14423-14467`, attested on macos-ns) runs
        //      `menu-bar-update-hook` once per (force-mode-line-update t) (redisplay t)
        //      boundary (12 times), while a background menuNeedsUpdate: must NEVER
        //      re-enter mode-line (:eval ...) evaluation (`re-ml=0`).
        let dir_bg = dir.clone();
        let redisp_started = dir.join("redisp-started");
        let _ = fs::remove_file(&redisp_started);
        let bg = thread::spawn(move || {
            let _ = wait_for_file(&redisp_started, "redisp-started");
            send_ctrl(&dir_bg, "refresh\tTestMenu")
        });
        let redisp_reply = send_lisp(&dir, "redisplay-loop");
        let _ = bg.join().expect("redisplay refresh thread");
        assert_eq!(
            redisp_reply, "re-ml=0 re-redisp=12",
            "menu-bar-update-hook must run once per recompute boundary like GNU and never re-enter mode-line eval: {redisp_reply}"
        );

        let _ = fs::write(dir.join("lisp-cmd"), "quit");
        let cap = HangCap::from_secs(5);
        while !cap.is_expired() && editor.0.try_wait().ok().flatten().is_none() {
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn macos_native_nsmenu_stale_pane_click_does_not_run_other_pane_command() {
        let root = neomacs_infra::workspace_root();
        let dir = neomacs_test_env::TestScratchDir::new("gui-macos-nsmenu-b2")
            .expect("create owned GUI scratch");
        let script = dir.join("e2e.el");
        fs::write(&script, NSMENU_E2E_EL).expect("write B2 probe");

        let binary = neo_binary(&root);
        let mut editor = ChildGuard(
            Command::new(&binary)
                .args(["-Q", "-l"])
                .arg(&script)
                .env("NEOMACS_MAC_E2E_DIR", &dir)
                .env("NEOMACS_MACOS_MENU_TEST_CONTROL", &dir)
                .stdout(fs::File::create(dir.join("stdout.log")).unwrap())
                .stderr(fs::File::create(dir.join("stderr.log")).unwrap())
                .stdin(Stdio::null())
                .spawn()
                .expect("spawn neomacs"),
        );

        let _ = wait_for_file(&dir.join("ready"), "editor ready");

        // 1. Open TestMenu (D1) — populates TestMenu's items (item #1 has tag 1).
        let r1 = send_ctrl(&dir, "refresh\tTestMenu");
        assert_eq!(r1["ok"], true, "refresh TestMenu failed: {r1}");
        let dyn_title = r1["panes"]
            .as_array()
            .and_then(|p| p.iter().find(|pane| pane["title"] == "TestMenu"))
            .and_then(|p| p["items"].as_array())
            .and_then(|items| {
                items
                    .iter()
                    .filter_map(|i| i["title"].as_str())
                    .find(|t| t.starts_with("Dynamic Item v"))
            })
            .expect("Dynamic Item in TestMenu")
            .to_owned();

        // 2. Open AltMenu (D2) — dispatch table now holds AltMenu only (tag 1 = Alt Action),
        //    while TestMenu's old NSMenuItems (with tag 1) remain in [NSApp mainMenu].
        let r2 = send_ctrl(&dir, "refresh\tAltMenu");
        assert_eq!(r2["ok"], true, "refresh AltMenu failed: {r2}");

        // 3. Click TestMenu's stale NSMenuItem WITHOUT refreshing TestMenu (simulating an
        //    unsent/timed-out refresh). Must NOT run AltMenu's tag-1 command!
        let trig = send_ctrl(&dir, &format!("trigger\tTestMenu\t{dyn_title}"));
        assert_eq!(
            trig["ok"], true,
            "trigger stale TestMenu item failed: {trig}"
        );
        let _soak = NegativeSoak::observe(MIN_NEGATIVE_SOAK, Duration::from_millis(50), || {
            let status = send_lisp(&dir, "check-hook");
            assert!(
                status.contains("alt=0"),
                "stale TestMenu click bypassed generation check and ran AltMenu command! status={status}"
            );
            status
        });

        let _ = fs::write(dir.join("lisp-cmd"), "quit");
        let cap = HangCap::from_secs(5);
        while !cap.is_expired() && editor.0.try_wait().ok().flatten().is_none() {
            thread::sleep(Duration::from_millis(20));
        }
    }

    const NSMENU_DEEP_FILL_983_EL: &str = r#";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t
      initial-scratch-message nil)
(defvar mac-983-dir (getenv "NEOMACS_MAC_983_DIR"))

(defun mac-983-write (name content)
  (let ((tmp (expand-file-name (concat name ".tmp") mac-983-dir))
        (dst (expand-file-name name mac-983-dir)))
    (with-temp-file tmp (insert content))
    (rename-file tmp dst t)))

(defun mac-983-noop () (interactive))

(defvar alpha-probe-mode-map
  (let ((map (make-sparse-keymap))
        (menu (make-sparse-keymap "AlphaProbe")))
    (define-key menu [alpha-item] '("Alpha Item" . mac-983-noop))
    (define-key map [menu-bar probe] (cons "AlphaProbe" menu))
    map))

(define-derived-mode alpha-probe-mode fundamental-mode "AlphaProbe"
  "Major mode with AlphaProbe menu at [menu-bar probe].")

(defvar beta-probe-mode-map
  (let ((map (make-sparse-keymap))
        (menu (make-sparse-keymap "BetaProbe")))
    (define-key menu [beta-item] '("Beta Item" . mac-983-noop))
    (define-key map [menu-bar probe] (cons "BetaProbe" menu))
    map))

(define-derived-mode beta-probe-mode fundamental-mode "BetaProbe"
  "Major mode with BetaProbe menu at [menu-bar probe].")

(defvar minor-probe-mode-map
  (let ((map (make-sparse-keymap))
        (menu (make-sparse-keymap "MinorProbe")))
    (define-key menu [minor-item] '("Minor Item" . mac-983-noop))
    (define-key map [menu-bar minor-probe] (cons "MinorProbe" menu))
    map))

(define-minor-mode minor-probe-mode
  "Minor mode adding MinorProbe menu."
  :lighter " MP"
  :keymap minor-probe-mode-map)

(defvar mac-983-alpha-buf (get-buffer-create "*alpha-probe*"))
(defvar mac-983-beta-buf (get-buffer-create "*beta-probe*"))
(with-current-buffer mac-983-alpha-buf (alpha-probe-mode))
(with-current-buffer mac-983-beta-buf (beta-probe-mode))
(switch-to-buffer mac-983-alpha-buf)

(defun mac-983-poll ()
  (let ((cmd-file (expand-file-name "lisp-cmd" mac-983-dir)))
    (when (file-exists-p cmd-file)
      (let ((cmd (with-temp-buffer
                   (insert-file-contents cmd-file)
                   (string-trim (buffer-string)))))
        (delete-file cmd-file)
        (cond
         ((string= cmd "to-beta")
          (switch-to-buffer mac-983-beta-buf)
          (redisplay t)
          (mac-983-write "lisp-reply" "beta-ok"))
         ((string= cmd "add-hidden-and-empty")
          (let ((hidden-map (make-sparse-keymap "HiddenPane"))
                (empty-map (make-sparse-keymap "EmptyPane")))
            (define-key hidden-map [h] '("Hidden Item" . mac-983-noop))
            (define-key global-map [menu-bar r983-hidden]
              `(menu-item "HiddenPane" ,hidden-map :visible nil))
            (define-key global-map [menu-bar r983-empty]
              (cons "EmptyPane" empty-map)))
          (force-mode-line-update t)
          (redisplay t)
          (mac-983-write "lisp-reply" "hidden-empty-ok"))
         ((string= cmd "to-alpha-with-minor")
          (switch-to-buffer mac-983-alpha-buf)
          (with-current-buffer (window-buffer)
            (minor-probe-mode 1))
          (redisplay t)
          (mac-983-write "lisp-reply" "alpha-minor-ok"))
         ((string= cmd "quit")
          (kill-emacs 0)))))))

(run-with-timer 0.05 0.03 #'mac-983-poll)
(run-at-time 0.4 nil (lambda ()
                       (redisplay t)
                       (mac-983-write "ready" "ok")))
"#;

    /// Issue #983: deep fill every stale NSMenu slot on recompute (GNU
    /// `src/nsmenu.m:374-404, 505-511, 595, 726`; `src/xdisp.c:14423-14467`;
    /// `src/keyboard.c:8638-9091`).
    ///
    /// Waits on visible heading titles (never on the internal `fill` field) so
    /// the test fails behaviourally on unfixed builds rather than on missing
    /// harness fields:
    /// 1. `switch-to-buffer` into `beta-probe-mode` -> first open of the
    ///    retitled slot `BetaProbe` shows `Beta Item` (not `Alpha Item`).
    /// 2. Adding a top-level `:visible nil` pane (`HiddenPane`) and an empty
    ///    keymap pane (`EmptyPane`) before `File` -> `HiddenPane` never appears
    ///    on the bar, `EmptyPane` stays as an empty heading without shifting
    ///    `File` onto `Edit`, and opening `File` populates `File` with File
    ///    items (`Quit`) rather than `Edit`'s items (`Copy`).
    /// 3. Opening `File` after a recompute fills EVERY other stale menu
    ///    (`Edit`, `Options`, `Buffers`, `Tools`, `Help`, `AlphaProbe`,
    ///    `MinorProbe`) in one pass without opening them.
    #[test]
    fn macos_native_nsmenu_deep_fill_on_major_minor_mode_and_recompute() {
        let root = neomacs_infra::workspace_root();
        let dir = neomacs_test_env::TestScratchDir::new("gui-macos-nsmenu-983")
            .expect("create owned GUI scratch");
        let script = dir.join("deep-fill-983.el");
        fs::write(&script, NSMENU_DEEP_FILL_983_EL).expect("write #983 probe");

        let binary = neo_binary(&root);
        let mut editor = ChildGuard(
            Command::new(&binary)
                .args(["-Q", "-l"])
                .arg(&script)
                .env("NEOMACS_MAC_983_DIR", &dir)
                .env("NEOMACS_MACOS_MENU_TEST_CONTROL", &dir)
                .env("NEOMACS_LOG_FILE", dir.join("neomacs.log"))
                .stdout(fs::File::create(dir.join("stdout.log")).unwrap())
                .stderr(fs::File::create(dir.join("stderr.log")).unwrap())
                .stdin(Stdio::null())
                .spawn()
                .expect("spawn neomacs"),
        );

        let _ = wait_for_file(&dir.join("ready"), "editor ready");

        let pane_titles = |insp: &serde_json::Value| -> Vec<String> {
            insp["panes"]
                .as_array()
                .map(|panes| {
                    panes
                        .iter()
                        .filter_map(|p| p["title"].as_str())
                        .map(ToOwned::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };

        let pane_item_titles = |insp: &serde_json::Value, title: &str| -> Vec<String> {
            insp["panes"]
                .as_array()
                .and_then(|panes| panes.iter().find(|p| p["title"] == title))
                .and_then(|p| p["items"].as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|i| i["title"].as_str())
                        .map(|t| t.split('\t').next().unwrap_or(t).to_owned())
                        .collect()
                })
                .unwrap_or_default()
        };

        let wait_for_heading = |title: &str| -> serde_json::Value {
            let cap = HangCap::from_secs(10);
            loop {
                let insp = send_ctrl(&dir, "inspect");
                let found = insp["panes"]
                    .as_array()
                    .is_some_and(|panes| panes.iter().any(|p| p["title"] == title));
                if found {
                    return insp;
                }
                cap.assert_not_expired(format!(
                    "waiting for heading {title:?} in [NSApp mainMenu]; last={insp}"
                ));
                thread::sleep(Duration::from_millis(25));
            }
        };

        // Baseline: open AlphaProbe once so all slots start filled.
        let _ = wait_for_heading("AlphaProbe");
        let r0 = send_ctrl(&dir, "refresh\tAlphaProbe");
        assert!(
            pane_item_titles(&r0, "AlphaProbe").contains(&"Alpha Item".to_owned()),
            "baseline AlphaProbe missing Alpha Item: {r0}"
        );

        // Row 1: switch-to-buffer into beta-probe-mode -> first open of
        // retitled slot BetaProbe shows Beta Item (and not Alpha Item).
        assert_eq!(send_lisp(&dir, "to-beta"), "beta-ok");
        let _ = wait_for_heading("BetaProbe");
        let r1 = send_ctrl(&dir, "refresh\tBetaProbe");
        let beta_items = pane_item_titles(&r1, "BetaProbe");
        assert!(
            beta_items.contains(&"Beta Item".to_owned())
                && !beta_items.contains(&"Alpha Item".to_owned()),
            "Row 1: first open of BetaProbe must show Beta Item and not Alpha Item; items={beta_items:?} full={r1}"
        );

        // Row 2 (F1): top-level `:visible nil` pane (`HiddenPane`) and empty
        // keymap pane (`EmptyPane`) before `File`. `HiddenPane` must not appear
        // at all, `EmptyPane` must remain with an empty submenu, and opening
        // `File` must populate `File` with File's items without shifting slots.
        assert_eq!(send_lisp(&dir, "add-hidden-and-empty"), "hidden-empty-ok");
        let before_open = wait_for_heading("EmptyPane");
        let titles_before = pane_titles(&before_open);
        assert!(
            !titles_before.contains(&"HiddenPane".to_owned()),
            "Row 2: top-level :visible nil pane HiddenPane must not appear on bar: {titles_before:?}"
        );
        let r2 = send_ctrl(&dir, "refresh\tFile");
        let titles_after = pane_titles(&r2);
        assert!(
            !titles_after.contains(&"HiddenPane".to_owned()),
            "Row 2: HiddenPane must remain absent after deep fill: {titles_after:?}"
        );
        assert!(
            titles_after.contains(&"EmptyPane".to_owned()),
            "Row 2: empty top-level pane EmptyPane must stay on bar after deep fill: {titles_after:?}"
        );
        assert!(
            pane_item_titles(&r2, "EmptyPane").is_empty(),
            "Row 2: EmptyPane submenu must be empty: {r2}"
        );
        let file_items = pane_item_titles(&r2, "File");
        assert!(
            file_items.contains(&"Quit".to_owned()) && !file_items.contains(&"Copy".to_owned()),
            "Row 2: File slot must keep File's own items (not shifted onto Edit); items={file_items:?} full={r2}"
        );
        let edit_items = pane_item_titles(&r2, "Edit");
        assert!(
            edit_items.contains(&"Copy".to_owned()),
            "Row 2: Edit slot must be filled with Edit's items after opening File; items={edit_items:?}"
        );

        // Row 3: recompute marks all slots Stale; opening File alone fills
        // EVERY other menu (AlphaProbe, MinorProbe, Edit, Options, Buffers,
        // Tools, Help) in one pass without opening them individually.
        assert_eq!(send_lisp(&dir, "to-alpha-with-minor"), "alpha-minor-ok");
        let _ = wait_for_heading("MinorProbe");
        let r3 = send_ctrl(&dir, "refresh\tFile");
        let alpha_items = pane_item_titles(&r3, "AlphaProbe");
        let minor_after_file = pane_item_titles(&r3, "MinorProbe");
        assert!(
            alpha_items.contains(&"Alpha Item".to_owned()),
            "Row 3: opening File after recompute must also fill AlphaProbe; items={alpha_items:?} full={r3}"
        );
        assert!(
            minor_after_file.contains(&"Minor Item".to_owned()),
            "Row 3: opening File after recompute must also fill MinorProbe; items={minor_after_file:?} full={r3}"
        );
        for std_pane in ["File", "Edit", "Options", "Buffers", "Tools", "Help"] {
            let items = pane_item_titles(&r3, std_pane);
            assert!(
                !items.is_empty(),
                "Row 3: standard pane {std_pane:?} must be filled by one deep pass after opening File; full={r3}"
            );
        }

        let _ = fs::write(dir.join("lisp-cmd"), "quit");
        let cap = HangCap::from_secs(5);
        while !cap.is_expired() && editor.0.try_wait().ok().flatten().is_none() {
            thread::sleep(Duration::from_millis(20));
        }
    }

    const HOOK_BOUNDARY_PROBE_EL: &str = r#";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t
      initial-scratch-message nil)
(defvar p983-hook-count 0)
(defvar p983-results nil)
(defvar p983-b1 (get-buffer-create "*p983-b1*"))
(defvar p983-b2 (get-buffer-create "*p983-b2*"))

(defun p983-step (name thunk)
  (let ((before p983-hook-count))
    (funcall thunk)
    (redisplay t)
    (push (format "%s=%d" name (- p983-hook-count before)) p983-results)))

(run-at-time 0.4 nil
  (lambda ()
    (switch-to-buffer p983-b1)
    (redisplay t)
    (add-hook 'menu-bar-update-hook
              (lambda () (setq p983-hook-count (1+ p983-hook-count))))
    (p983-step "idle-1" #'ignore)
    (p983-step "idle-2" #'ignore)
    (p983-step "switch-to-buffer" (lambda () (switch-to-buffer p983-b2)))
    (p983-step "keep-margins" (lambda () (set-window-buffer nil p983-b1 t)))
    (p983-step "define-key-top"
               (lambda ()
                 (define-key global-map [menu-bar p983x]
                   (cons "P983X" (make-sparse-keymap "P983X")))))
    (p983-step "define-key-file"
               (lambda ()
                 (define-key global-map [menu-bar file p983f]
                   '("P983F" . ignore))))
    (p983-step "force-mode-line" (lambda () (force-mode-line-update t)))
    (p983-step "minor-toggle"
               (lambda ()
                 (with-current-buffer (window-buffer)
                   (abbrev-mode 1))))
    (p983-step "major-change"
               (lambda ()
                 (with-current-buffer (window-buffer)
                   (text-mode))))
    (p983-step "first-mod"
               (lambda ()
                 (with-current-buffer (window-buffer)
                   (insert "a"))))
    (p983-step "second-mod"
               (lambda ()
                 (with-current-buffer (window-buffer)
                   (insert "b"))))
    (with-temp-file (getenv "NEOMACS_P983_HOOK_OUT")
      (insert (mapconcat #'identity (nreverse p983-results) "\n") "\n"))
    (kill-emacs 0)))
"#;

    fn observe_hook_boundary(root: &Path, label: &str, program: &Path) -> Vec<String> {
        let dir = neomacs_test_env::TestScratchDir::new(label).expect("create owned GUI scratch");
        let script = dir.join("hook-boundary.el");
        let out_path = dir.join("hook-boundary.txt");
        fs::write(&script, HOOK_BOUNDARY_PROBE_EL).expect("write hook-boundary probe");
        let plan = GuiTestPlan::new(
            GuiBackend::Macos,
            root,
            &dir,
            GuiScenario::new(label, &script),
        )
        .without_paint_proof()
        .with_program(program.to_path_buf())
        .with_args([
            "-Q".to_string(),
            "-l".to_string(),
            script.display().to_string(),
        ])
        .with_env(
            "NEOMACS_P983_HOOK_OUT",
            out_path.to_string_lossy().into_owned(),
        );
        let result = plan
            .run_with(
                &mut ProcessGuiCommandRunner,
                GuiRunOptions::with_timeout(Duration::from_secs(30)),
            )
            .unwrap();
        assert!(!result.timed_out, "{result:#?}");
        assert_eq!(result.exit_code, Some(0), "{result:#?}");
        fs::read_to_string(&out_path)
            .expect("read hook-boundary output")
            .lines()
            .map(ToOwned::to_owned)
            .collect()
    }

    /// Issue #983 F4: `menu-bar-update-hook` runs at GNU `update_menu_bar`'s
    /// redisplay recompute boundary (`src/xdisp.c:14398-14467`), attested
    /// directly against the pinned `macos-ns` GNU Emacs 31.1 oracle.
    #[test]
    fn macos_menu_bar_update_hook_boundary_matches_gnu() {
        let root = neomacs_infra::workspace_root();
        let oracle = neomacs_test_oracle::gnu::gnu_oracle();
        assert!(
            oracle.is_attested(),
            "set NEOVM_FORCE_ORACLE_PATH to the pinned macos-ns GNU Emacs 31.1 oracle"
        );
        let gnu = observe_hook_boundary(
            &root,
            "gui-macos-hook-boundary-gnu",
            &oracle.executable_path(),
        );
        let expected: Vec<String> = [
            "idle-1=0",
            "idle-2=0",
            "switch-to-buffer=1",
            "keep-margins=0",
            "define-key-top=0",
            "define-key-file=0",
            "force-mode-line=1",
            "minor-toggle=1",
            "major-change=1",
            "first-mod=1",
            "second-mod=0",
        ]
        .into_iter()
        .map(ToOwned::to_owned)
        .collect();
        assert_eq!(
            gnu, expected,
            "pinned GNU macos-ns hook boundary contract changed unexpectedly"
        );
        let neo = observe_hook_boundary(&root, "gui-macos-hook-boundary-neo", &neo_binary(&root));
        assert_eq!(
            neo, gnu,
            "menu-bar-update-hook recompute boundary mismatch vs attested GNU macos-ns"
        );
    }
}

/// Scratch label from the caller's artifact name. The owned scratch directory
/// replaces the shared `target/` artifact path, so concurrent runs never
/// share or delete each other's artifacts.
fn scratch_label(artifacts: &Path) -> String {
    let name = artifacts
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "artifacts".to_owned());
    format!("gui-{name}")
}
