//! GNU oracle for `redisplay_internal` retry semantics on X11.
//!
//! GNU `redisplay_internal` (`src/xdisp.c:17352-18177`) runs a `retry:` loop
//! around `clear_garbaged_frames`, `prepare_menu_bars`
//! (`pre-redisplay-function`), window-change hooks, and window display:
//!
//! - Mid-pass `FRAME_GARBAGED_P (f)` (`src/xdisp.c:17971-17973`, bounded by
//!   `MAX_GARBAGED_FRAME_RETRIES = 2`) retries from `retry:` before
//!   `update_frame` and before clearing `windows_or_buffers_changed`.  Once
//!   the cap is reached, GNU presents every remaining frame and clears
//!   `f->garbaged` (`src/xdisp.c:18003`).
//! - On a Linux GTK3 GUI frame, `update_frame_tool_bar` (`src/gtkutil.c:6155`
//!   -> `src/frame.c:994` -> `src/gtkutil.c:1252`), `xg_update_scrollbar_pos`
//!   (`src/xterm.c:16998-17050` -> `src/gtkutil.c:4871`), and
//!   `adjust_frame_size` (`src/frame.c:1117`) set `SET_FRAME_GARBAGED`.
//! - On the single-window fast path, a mid-pass `redraw-frame` raises
//!   `fset_redisplay (sf)` and retries via `src/xdisp.c:18054-18067`; on an
//!   all-windows pass it clears `f->garbaged` (`src/dispnew.c:3241`) and does
//!   not retry.
//! - End-of-pass checks (`src/xdisp.c:18158-18177`) retry when the visible
//!   frame count (`frame_redisplay_p`) changes (`windows_or_buffers_changed =
//!   52`), when a pending resize actually changes frame bounds, or when
//!   `selected_window` changes after `prepare_menu_bars` (`xdisp.c:17498`).
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

struct RetryOracleCase {
    name: &'static str,
    form: &'static str,
}

const CASES: &[RetryOracleCase] = &[
    RetryOracleCase {
        name: "default-first-display",
        form: r#"(progn
  (defvar retry-n 0)
  (setq retry-n 0)
  (setq pre-redisplay-function (lambda (_w) (setq retry-n (1+ retry-n))))
  (redisplay t)
  (let ((first retry-n))
    (setq retry-n 0)
    (redisplay t)
    (setq pre-redisplay-function nil)
    (list :first-redisplay first :second-redisplay retry-n)))"#,
    },
    RetryOracleCase {
        name: "toolbar-only-first-display",
        form: r#"(progn
  (scroll-bar-mode -1)
  (defvar retry-n 0)
  (setq retry-n 0)
  (setq pre-redisplay-function (lambda (_w) (setq retry-n (1+ retry-n))))
  (redisplay t)
  (let ((first retry-n))
    (setq retry-n 0)
    (redisplay t)
    (setq pre-redisplay-function nil)
    (list :first-redisplay first :second-redisplay retry-n)))"#,
    },
    RetryOracleCase {
        name: "scrollbar-only-first-display",
        form: r#"(progn
  (tool-bar-mode -1)
  (defvar retry-n 0)
  (setq retry-n 0)
  (setq pre-redisplay-function (lambda (_w) (setq retry-n (1+ retry-n))))
  (redisplay t)
  (let ((first retry-n))
    (setq retry-n 0)
    (redisplay t)
    (setq pre-redisplay-function nil)
    (list :first-redisplay first :second-redisplay retry-n)))"#,
    },
    RetryOracleCase {
        name: "no-bars-first-display",
        form: r#"(progn
  (tool-bar-mode -1)
  (scroll-bar-mode -1)
  (defvar retry-n 0)
  (setq retry-n 0)
  (setq pre-redisplay-function (lambda (_w) (setq retry-n (1+ retry-n))))
  (redisplay t)
  (let ((first retry-n))
    (setq retry-n 0)
    (redisplay t)
    (setq pre-redisplay-function nil)
    (list :first-redisplay first :second-redisplay retry-n)))"#,
    },
    RetryOracleCase {
        name: "cap-four-fresh-frames",
        form: r#"(progn
  (make-frame)
  (make-frame)
  (make-frame)
  (defvar retry-n 0)
  (setq retry-n 0)
  (setq pre-redisplay-function (lambda (_w) (setq retry-n (1+ retry-n))))
  (redisplay t)
  (let ((first retry-n))
    (setq retry-n 0)
    (redisplay t)
    (setq pre-redisplay-function nil)
    (list :first-redisplay first :second-redisplay retry-n :frames (length (frame-list)))))"#,
    },
    RetryOracleCase {
        name: "warm-selwin-in-scroll-hook",
        form: r#"(progn
  (tool-bar-mode -1)
  (scroll-bar-mode -1)
  (redisplay t)
  (redisplay t)
  (defvar retry-w2 (split-window))
  (defvar retry-n 0)
  (defvar retry-did nil)
  (erase-buffer)
  (dotimes (i 60) (insert (format "line %d\n" i)))
  (goto-char (point-min))
  (redisplay t)
  (setq retry-n 0 retry-did nil)
  (let ((hook (lambda (_w _s)
                (unless retry-did
                  (setq retry-did t)
                  (select-window retry-w2)))))
    (add-hook 'window-scroll-functions hook)
    (goto-char (point-max))
    (setq pre-redisplay-function (lambda (_w) (setq retry-n (1+ retry-n))))
    (redisplay t)
    (setq pre-redisplay-function nil)
    (remove-hook 'window-scroll-functions hook)
    (list :count retry-n :sel-w2 (eq (selected-window) retry-w2))))"#,
    },
    RetryOracleCase {
        name: "warm-new-visible-frame-in-scroll-hook",
        form: r#"(progn
  (tool-bar-mode -1)
  (scroll-bar-mode -1)
  (redisplay t)
  (redisplay t)
  (defvar retry-f2 (make-frame '((visibility . nil))))
  (defvar retry-n 0)
  (defvar retry-did nil)
  (erase-buffer)
  (dotimes (i 60) (insert (format "line %d\n" i)))
  (goto-char (point-min))
  (redisplay t)
  (setq retry-n 0 retry-did nil)
  (let ((hook (lambda (_w _s)
                (unless retry-did
                  (setq retry-did t)
                  (make-frame-visible retry-f2)))))
    (add-hook 'window-scroll-functions hook)
    (goto-char (point-max))
    (setq pre-redisplay-function (lambda (_w) (setq retry-n (1+ retry-n))))
    (redisplay t)
    (setq pre-redisplay-function nil)
    (remove-hook 'window-scroll-functions hook)
    (delete-frame retry-f2)
    (list :count retry-n)))"#,
    },
    RetryOracleCase {
        name: "warm-redraw-frame-in-scroll-hook",
        form: r#"(progn
  (tool-bar-mode -1)
  (scroll-bar-mode -1)
  (redisplay t)
  (redisplay t)
  (defvar retry-n 0)
  (defvar retry-did nil)
  (erase-buffer)
  (dotimes (i 60) (insert (format "line %d\n" i)))
  (goto-char (point-min))
  (redisplay t)
  (setq retry-n 0 retry-did nil)
  (let ((hook (lambda (_w _s)
                (unless retry-did
                  (setq retry-did t)
                  (redraw-frame)))))
    (add-hook 'window-scroll-functions hook)
    (goto-char (point-max))
    (setq pre-redisplay-function (lambda (_w) (setq retry-n (1+ retry-n))))
    (redisplay t)
    (setq pre-redisplay-function nil)
    (remove-hook 'window-scroll-functions hook)
    (list :count retry-n)))"#,
    },
    RetryOracleCase {
        name: "warm-redraw-frame-allwin",
        form: r#"(progn
  (tool-bar-mode -1)
  (scroll-bar-mode -1)
  (redisplay t)
  (redisplay t)
  (split-window)
  (defvar retry-n 0)
  (defvar retry-did nil)
  (erase-buffer)
  (dotimes (i 60) (insert (format "line %d\n" i)))
  (goto-char (point-min))
  (redisplay t)
  (setq retry-n 0 retry-did nil)
  (let ((hook (lambda (_w _s)
                (unless retry-did
                  (setq retry-did t)
                  (redraw-frame)))))
    (add-hook 'window-scroll-functions hook)
    (goto-char (point-max))
    (force-mode-line-update t)
    (setq pre-redisplay-function (lambda (_w) (setq retry-n (1+ retry-n))))
    (redisplay t)
    (setq pre-redisplay-function nil)
    (remove-hook 'window-scroll-functions hook)
    (list :count retry-n)))"#,
    },
    RetryOracleCase {
        name: "warm-set-frame-size-in-scroll-hook",
        form: r#"(progn
  (tool-bar-mode -1)
  (scroll-bar-mode -1)
  (redisplay t)
  (redisplay t)
  (defvar retry-n 0)
  (defvar retry-did nil)
  (erase-buffer)
  (dotimes (i 60) (insert (format "line %d\n" i)))
  (goto-char (point-min))
  (redisplay t)
  (setq retry-n 0 retry-did nil)
  (let ((hook (lambda (_w _s)
                (unless retry-did
                  (setq retry-did t)
                  (set-frame-size nil 85 38)))))
    (add-hook 'window-scroll-functions hook)
    (goto-char (point-max))
    (setq pre-redisplay-function (lambda (_w) (setq retry-n (1+ retry-n))))
    (redisplay t)
    (setq pre-redisplay-function nil)
    (remove-hook 'window-scroll-functions hook)
    (list :count retry-n)))"#,
    },
    RetryOracleCase {
        name: "warm-header-line-with-scroll-bar",
        form: r#"(progn
  (tool-bar-mode -1)
  (scroll-bar-mode 1)
  (redisplay t)
  (redisplay t)
  (defvar retry-n 0)
  (setq retry-n 0)
  (setq header-line-format "HEADER")
  (setq pre-redisplay-function (lambda (_w) (setq retry-n (1+ retry-n))))
  (redisplay t)
  (setq pre-redisplay-function nil)
  (list :count retry-n))"#,
    },
    RetryOracleCase {
        name: "warm-header-line-deletes-other-frame",
        form: r#"(progn
  (tool-bar-mode -1)
  (scroll-bar-mode -1)
  (defvar retry-n 0)
  (defvar retry-args nil)
  (defvar retry-doomed nil)
  (let* ((f1 (selected-frame))
         (f2 (make-frame)))
    (select-frame f1)
    (redisplay t)
    (redisplay t)
    (setq retry-n 0
          retry-args nil
          retry-doomed f2
          mode-line-format nil
          tab-line-format nil
          header-line-format
          '((:eval (progn
                     (when (frame-live-p retry-doomed)
                       (delete-frame retry-doomed t))
                     "BYE"))))
    (setq pre-redisplay-function
          (lambda (w)
            (setq retry-n (1+ retry-n))
            (push (if (eq w t) 'all 'scoped) retry-args)))
    (redisplay t)
    (setq pre-redisplay-function nil
          header-line-format nil)
    (list :count retry-n
          :saw-all-on-retry (and (> (length retry-args) 1)
                                 (eq (car retry-args) 'all))
          :f1-live (and (frame-live-p f1) t)
          :f2-live (and (frame-live-p f2) t))))"#,
    },
    RetryOracleCase {
        name: "warm-chrome-eval-once-per-redisplay",
        form: r#"(progn
  (tool-bar-mode -1)
  (scroll-bar-mode -1)
  (redisplay t)
  (redisplay t)
  (defvar c-ml 0)
  (defvar c-hl 0)
  (defvar c-tl 0)
  (let ((out nil))
    ;; 1. Default *scratch* mode-line -> plain :eval mode-line (once).
    (setq c-ml 0)
    (setq-default mode-line-format '((:eval (progn (setq c-ml (1+ c-ml)) "ML"))))
    (force-mode-line-update t)
    (redisplay t)
    (push (list 'default-to-ml c-ml (length (window-list nil 'never))) out)

    ;; 2. nil -> :eval for mode-line, header-line, tab-line (once each).
    (setq-default mode-line-format nil header-line-format nil tab-line-format nil)
    (redisplay t)
    (setq c-ml 0 c-hl 0 c-tl 0)
    (setq-default mode-line-format '((:eval (progn (setq c-ml (1+ c-ml)) "ML")))
                  header-line-format '((:eval (progn (setq c-hl (1+ c-hl)) "HL")))
                  tab-line-format '((:eval (progn (setq c-tl (1+ c-tl)) "TL"))))
    (force-mode-line-update t)
    (redisplay t)
    (push (list 'nil-to-all c-ml c-hl c-tl) out)

    ;; 3. Bold header/tab-line -> plain :eval (once each).
    (setq-default header-line-format (propertize "BOLD" 'face 'bold)
                  tab-line-format (propertize "BOLD" 'face 'bold))
    (redisplay t)
    (setq c-hl 0 c-tl 0)
    (setq-default header-line-format '((:eval (progn (setq c-hl (1+ c-hl)) "HL")))
                  tab-line-format '((:eval (progn (setq c-tl (1+ c-tl)) "TL"))))
    (force-mode-line-update t)
    (redisplay t)
    (push (list 'bold-to-plain c-hl c-tl) out)

    ;; 4. Idle redisplay (zero each).
    (setq c-ml 0 c-hl 0 c-tl 0)
    (redisplay t)
    (push (list 'idle c-ml c-hl c-tl) out)

    ;; 5. Buffer edit (once each).
    (setq c-ml 0 c-hl 0 c-tl 0)
    (insert "x")
    (redisplay t)
    (push (list 'edit c-ml c-hl c-tl) out)

    ;; 6. Split window (twice each).
    (split-window)
    (redisplay t)
    (setq c-ml 0 c-hl 0 c-tl 0)
    (force-mode-line-update t)
    (redisplay t)
    (push (list 'split c-ml c-hl c-tl (length (window-list nil 'never))) out)

    (nreverse out)))"#,
    },
    RetryOracleCase {
        name: "x-synchronize-x11-surface",
        form: r#"(list
  (fboundp 'x-synchronize)
  (x-synchronize t)
  (x-synchronize nil)
  (x-synchronize t nil)
  (x-synchronize t (selected-frame))
  (x-synchronize t (frame-terminal))
  (x-synchronize t (frame-parameter nil 'display))
  (condition-case e (x-synchronize t ":99999") (error e))
  (condition-case e (x-synchronize t 42) (error e))
  (condition-case e (x-synchronize) (error e))
  (condition-case e (x-synchronize t nil nil) (error e)))"#,
    },
    RetryOracleCase {
        name: "unwarmed-toolbar-mode-line-and-title-order",
        form: r#"(progn
  (defvar f2-ev nil)
  (setq f2-ev nil
        mode-line-format '((:eval (progn (push 'ml f2-ev) "ML")))
        frame-title-format '((:eval (progn (push 'ft f2-ev) "FT"))))
  (let ((orig pre-redisplay-function))
    (setq pre-redisplay-function
          (lambda (w)
            (push (list 'pre (if (consp w) 'list w)) f2-ev)
            (when (functionp orig) (funcall orig w))))
    (force-mode-line-update t)
    (redisplay t)
    (setq pre-redisplay-function orig))
  (list :wins (length (window-list nil 'never))
        :ev (nreverse f2-ev)))"#,
    },
    RetryOracleCase {
        name: "warm-frame-title-call-sites-and-order",
        form: r#"(progn
  (x-synchronize t)
  (tool-bar-mode -1)
  (scroll-bar-mode -1)
  (menu-bar-mode -1)
  (defvar f1-ev nil)
  (setq-default mode-line-format '((:eval (progn (push 'ml f1-ev) "ML"))))
  (setq mode-line-format (default-value 'mode-line-format)
        frame-title-format '((:eval (progn (push 'ft f1-ev) "FT"))))
  (goto-char (point-min))
  (insert "hello world\nline two\nline three\n")
  (goto-char 5)
  (set-buffer-modified-p nil)
  (redisplay t)
  ;; Deterministically drain the async X11 Expose(0, 584, 656, 28) emitted by
  ;; GTK3 when (menu-bar-mode -1) removes the 28px menu bar widget:
  ;; (x-synchronize t) forces XSync after each X11 request, (frame-geometry)
  ;; performs a synchronous XGetGeometry round-trip (X11 FIFO guarantees all
  ;; prior ConfigureNotify/Expose events are queued on the socket before the
  ;; reply returns), and (sit-for 0) pumps XTread_socket -> gtk_main_iteration
  ;; with zero wall-clock sleep. Without this drain, the Expose can land
  ;; mid-edit inside jit-lock -> maybe_quit -> expose_window (src/xdisp.c:37863
  ;; while w->must_be_updated_p is true), setting FRAME_GARBAGED and forcing a
  ;; spurious GNU retry (ml ft ft ml ft).
  (dotimes (_ 3)
    (frame-geometry)
    (sit-for 0))
  (x-synchronize nil)
  (redisplay t)
  (let ((out nil)
        (count-sym (lambda (sym lst)
                     (let ((n 0))
                       (dolist (x lst)
                         (when (eq x sym) (setq n (1+ n))))
                       n))))
    ;; 1. Idle: zero ft, zero ml.
    (setq f1-ev nil)
    (redisplay t)
    (push (list 'idle (nreverse f1-ev)) out)

    ;; 2. Point move within the same row: zero ft, zero ml.
    (setq f1-ev nil)
    (backward-char 1)
    (redisplay t)
    (push (list 'point-move (nreverse f1-ev)) out)

    ;; 3. First edit on unmodified 1-window buffer: ml then ft (Call site 2 only).
    (setq f1-ev nil)
    (insert "a")
    (redisplay t)
    (push (list 'edit (nreverse f1-ev)) out)

    ;; 4. (force-mode-line-update nil): ft, ml, ft.
    (setq f1-ev nil)
    (force-mode-line-update nil)
    (redisplay t)
    (push (list 'force-nil (nreverse f1-ev)) out)

    ;; 5. (force-mode-line-update t): ft, ml, ft.
    (setq f1-ev nil)
    (force-mode-line-update t)
    (redisplay t)
    (push (list 'force-t (nreverse f1-ev)) out)

    ;; 6. Split 2 windows with distinct buffers:
    ;;    force-t gives ft=2, ml=2; editing only the non-selected buffer gives ft=0, ml=1.
    (split-window-right)
    (let ((w2 (next-window)))
      (set-window-buffer w2 (get-buffer-create "*f1-b2*"))
      (with-current-buffer "*f1-b2*" (set-buffer-modified-p nil))
      (redisplay t)
      (setq f1-ev nil)
      (force-mode-line-update t)
      (redisplay t)
      (push (list 'split-force-t
                  (funcall count-sym 'ft f1-ev)
                  (funcall count-sym 'ml f1-ev))
            out)
      (setq f1-ev nil)
      (with-current-buffer "*f1-b2*" (insert "b"))
      (redisplay t)
      (push (list 'edit-other-buf (nreverse f1-ev)) out))

    ;; 7. Two visible GUI frames + (force-mode-line-update t): ft=4 (2 per frame).
    (delete-other-windows)
    (x-synchronize t)
    (let ((f2 (make-frame '((tool-bar-lines . 0)
                            (menu-bar-lines . 0)
                            (vertical-scroll-bars . nil)))))
      (redisplay t)
      (dotimes (_ 3)
        (frame-geometry f2)
        (sit-for 0))
      (x-synchronize nil)
      (redisplay t)
      (setq f1-ev nil)
      (force-mode-line-update t)
      (redisplay t)
      (push (list 'two-frames-force-t
                  (funcall count-sym 'ft f1-ev)
                  (funcall count-sym 'ml f1-ev))
            out)
      (delete-frame f2 t))

    (nreverse out)))"#,
    },
    RetryOracleCase {
        name: "x-synchronize-x11-surface",
        form: r#"(list
  (fboundp 'x-synchronize)
  (x-synchronize t)
  (x-synchronize nil)
  (x-synchronize t nil)
  (x-synchronize t (selected-frame))
  (x-synchronize t (frame-terminal))
  (x-synchronize t (frame-parameter nil 'display))
  (condition-case e (x-synchronize t ":99999") (error e))
  (condition-case e (x-synchronize t 42) (error e))
  (condition-case e (x-synchronize) (error e))
  (condition-case e (x-synchronize t nil nil) (error e)))"#,
    },
];

fn run_case(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: &Path,
    session_env: &[(String, String)],
    extra_env: &[(&str, &str)],
    case: &RetryOracleCase,
) -> String {
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let form_path = artifacts.join("form.el");
    let result_path = artifacts.join("result.txt");
    fs::write(&form_path, case.form).unwrap();

    // Run via `--eval` (not `-l`), because `-l` emits a "Loading ..." echo
    // message that triggers a preliminary redisplay before the form starts.
    // Record `wait-n` (visibility wait iterations) and assert it is 0 so
    // first-display measurements never silently depend on `sit-for` running a
    // preliminary redisplay.
    let driver = r#"(progn
  (condition-case err
      (let ((form (with-temp-buffer
                    (insert-file-contents (getenv "NEOMACS_RETRY_ORACLE_FORM"))
                    (read (current-buffer))))
            (wait-n 0))
        (while (and (not (eq (frame-visible-p (selected-frame)) t)) (< wait-n 100))
          (sit-for 0.05)
          (setq wait-n (1+ wait-n)))
        (let ((value (eval form t)))
          (with-temp-file (getenv "NEOMACS_RETRY_ORACLE_RESULT")
            (princ (format "OK wait=%d " wait-n) (current-buffer))
            (prin1 value (current-buffer)))))
    (error
     (with-temp-file (getenv "NEOMACS_RETRY_ORACLE_RESULT")
       (princ "ERR " (current-buffer))
       (prin1 err (current-buffer)))))
  (kill-emacs 0))"#;

    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        &artifacts,
        GuiScenario::new(case.name, &form_path),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args(["-Q".to_string(), "--eval".to_string(), driver.to_string()])
    .with_env(
        "NEOMACS_RETRY_ORACLE_FORM",
        form_path.to_string_lossy().into_owned(),
    )
    .with_env(
        "NEOMACS_RETRY_ORACLE_RESULT",
        result_path.to_string_lossy().into_owned(),
    )
    .with_env("RUST_LOG", "warn")
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("GDK_BACKEND", "x11")
    .with_env("NO_AT_BRIDGE", "1");
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    for (key, value) in extra_env {
        plan = plan.with_env(*key, *value);
    }

    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!(
        "case={} binary={}\n{result:#?}\noutput:\n{output}\nstderr:\n{stderr}",
        case.name,
        binary.display()
    );
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(
        output.starts_with("OK wait=0 "),
        "expected immediate visibility with zero sit-for waits: {context}"
    );
    output.trim().to_string()
}

#[test]
fn redisplay_retry_matches_gnu_on_x11() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-redisplay-retry-gui-oracle")
        .expect("create owned GUI scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let gnu_bin = oracle.executable_path();
    let neo_bin = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    assert!(
        neo_bin.exists(),
        "neomacs GUI binary not found at {}; set NEOMACS_GUI_TEST_BINARY or build release",
        neo_bin.display()
    );
    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .unwrap();

    let mut mismatches = Vec::new();
    for case in CASES {
        let gnu_scratch = neomacs_test_env::TestScratchDir::new(&format!(
            "gui-redisplay_retry_gui_oracle-gnu-{}",
            case.name
        ))
        .expect("create owned GUI run scratch");
        run_scratch.push(gnu_scratch.clone());
        let gnu = run_case(&root, &gnu_scratch, &gnu_bin, &session.env(), &[], case);
        let neo_scratch = neomacs_test_env::TestScratchDir::new(&format!(
            "gui-redisplay_retry_gui_oracle-neo-{}",
            case.name
        ))
        .expect("create owned GUI run scratch");
        run_scratch.push(neo_scratch.clone());
        let neo = run_case(&root, &neo_scratch, &neo_bin, &session.env(), &[], case);
        if gnu != neo {
            mismatches.push(format!("  {}:\n    gnu: {gnu}\n    neo: {neo}", case.name));
        }
    }
    assert!(
        mismatches.is_empty(),
        "{} redisplay retry checks differ from GNU 31.1:\n{}",
        mismatches.len(),
        mismatches.join("\n")
    );
}
