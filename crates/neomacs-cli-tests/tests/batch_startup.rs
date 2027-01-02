#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
use std::{path::PathBuf, process::Command};

/// The release binary the release-pdump integration tests drive.  The feature
/// means "this job prepared the environment", so a missing binary is a loud
/// failure, not a skip.
fn release_binary(root: &std::path::Path) -> PathBuf {
    let path = neomacs_test_env::neomacs_binary_path(root);
    assert!(
        path.is_file(),
        "release-pdump-tests needs a release neomacs at {}; build it with \
         `cargo xtask fresh-build --release` or set NEOMACS_BIN",
        path.display(),
    );
    path
}

#[test]
#[cfg(feature = "release-pdump-tests")]
fn batch_error_exits_nonzero_and_reports_only_to_stderr() {
    let root = neomacs_infra::crate_root!().join("../..");
    let binary = release_binary(&root);
    let output = Command::new(binary)
        .current_dir(&root)
        .env("RUST_LOG", "off")
        .args([
            "-Q", "--batch", "--eval",
            "(add-hook 'kill-emacs-hook (lambda () (princ (if (and (get-buffer \"*Messages*\") (with-current-buffer \"*Messages*\" (string-match-p \"batch-startup-probe-error\" (buffer-string)))) \"error-was-logged\" \"error-not-logged\"))))",
            "--eval", "(error \"batch-startup-probe-error\")",
        ])
        .output()
        .expect("run batch startup");
    assert_eq!(output.status.code(), Some(255), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr
            .lines()
            .any(|line| line == "debug-early-backtrace...done"),
        "expected GNU debug-early completion line on stderr: {stderr}"
    );
    assert!(
        stderr
            .lines()
            .any(|line| line == "batch-startup-probe-error"),
        "{stderr}"
    );
    // GNU `top_level_2` (src/keyboard.c:1174-1177) runs `debug-early--handler`
    // in batch mode when `backtrace-on-error-noninteractive` is t (the default),
    // writing the backtrace to `standard-output` (stdout) before `kill-emacs-hook`
    // runs; the error itself still must not be logged to `*Messages*`.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Error: error (\"batch-startup-probe-error\")")
            && stdout.contains("normal-top-level()")
            && stdout.ends_with("error-not-logged"),
        "expected debug-early backtrace followed by error-not-logged on stdout: {stdout:?}"
    );
}

/// Regression test for GH #840 Wave 3 review Item 5 & Item 8:
/// `neomacs-cursor-blink-enabled` and `neomacs-cursor-blink-interval` document
/// that setting them directly overrides the `blink-cursor-mode` mirror until
/// `blink-cursor-mode` next changes. Non-forced `neomacs--sync-cursor-blink`
/// (reached on focus change / frame delete via `neomacs--blink-cursor-check`)
/// must preserve the override, while a `blink-cursor-mode` change or forced
/// `neomacs--setup-cursor-blink` must re-mirror.
#[test]
fn cursor_blink_defcustom_override_survives_nonforced_sync_until_mode_changes() {
    let root = neomacs_infra::crate_root!().join("../..");
    let binary = release_binary(&root);
    let eval_form = r#"(progn
      (require 'cl-lib)
      (load (expand-file-name "lisp/term/neo-win.el") nil t)
      (load (expand-file-name "lisp/neomacs-effects.el") nil t)
      (let ((calls nil))
        (cl-letf (((symbol-function 'neomacs--effect-set)
                   (lambda (kind &rest args)
                     (push (cons kind args) calls))))
          (setq blink-cursor-mode t
                blink-cursor-interval 0.5)
          ;; Forced initial setup publishes mirror state.
          (neomacs--sync-cursor-blink t)
          (let ((r0 (nreverse (copy-sequence calls))))
            ;; Non-forced sync with unchanged state is a no-op.
            (setq calls nil)
            (neomacs--sync-cursor-blink)
            (let ((r1 (nreverse (copy-sequence calls))))
              ;; Direct defcustom override of enabled publishes :enabled nil.
              (setq calls nil)
              (customize-set-variable 'neomacs-cursor-blink-enabled nil)
              (let ((r2 (nreverse (copy-sequence calls))))
                ;; Non-forced sync (e.g. focus change via neomacs--blink-cursor-check)
                ;; MUST preserve the override rather than clobbering it.
                (setq calls nil)
                (neomacs--sync-cursor-blink)
                (let ((r3 (nreverse (copy-sequence calls))))
                  ;; Direct defcustom override of interval also survives non-forced sync.
                  (setq calls nil)
                  (customize-set-variable 'neomacs-cursor-blink-interval 0.25)
                  (let ((r4 (nreverse (copy-sequence calls))))
                    (setq calls nil)
                    (neomacs--sync-cursor-blink)
                    (let ((r5 (nreverse (copy-sequence calls))))
                      ;; Mode change (forced) re-mirrors blink-cursor-mode.
                      (setq calls nil)
                      (setq blink-cursor-mode nil)
                      (neomacs--sync-cursor-blink-after-mode)
                      (let ((r6 (nreverse (copy-sequence calls))))
                        ;; Forced re-sync (e.g. neomacs--setup-cursor-blink after render thread recreate).
                        (setq calls nil)
                        (neomacs--sync-cursor-blink t)
                        (let ((r7 (nreverse (copy-sequence calls))))
                          (princ (format "%S" (list r0 r1 r2 r3 r4 r5 r6 r7))))))))))))))"#;
    let output = Command::new(binary)
        .current_dir(&root)
        .env("RUST_LOG", "off")
        .args(["-Q", "--batch", "--eval", eval_form])
        .output()
        .expect("run cursor-blink override test");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout,
        "(((cursor-blink :enabled t :interval 0.5)) nil ((cursor-blink :enabled nil)) nil ((cursor-blink :interval 0.25)) nil ((cursor-blink :enabled nil :interval 0.5)) ((cursor-blink :enabled nil :interval 0.5)))"
    );
}

/// Regression test for GH #840 Wave 3 delta review F1:
/// `(setopt neomacs-cursor-blink-enabled nil)` in a user `init.el` runs BEFORE
/// `window-setup-hook` invokes `neomacs--setup-cursor-blink`. Because setup
/// performs a non-forced sync (and `neomacs--last-cursor-blink-sync` starts nil),
/// normal startup still publishes initial state while an `init.el` override is
/// preserved across `neomacs--setup-cursor-blink`.
#[test]
fn init_file_setopt_cursor_blink_enabled_survives_window_setup() {
    let root = neomacs_infra::crate_root!().join("../..");
    let binary = release_binary(&root);
    let scratch = neomacs_test_env::TestScratchDir::new("batch_startup_cursor_blink_f1")
        .expect("create owned test scratch");
    let init_file = scratch.path().join("init-blink.el");
    std::fs::write(&init_file, "(setopt neomacs-cursor-blink-enabled nil)\n")
        .expect("write init-blink.el");
    let init_path_lisp = init_file.to_string_lossy().replace('\\', "\\\\");
    let eval_form = format!(
        r#"(progn
      (require 'cl-lib)
      (load (expand-file-name "lisp/term/neo-win.el") nil t)
      (load (expand-file-name "lisp/neomacs-effects.el") nil t)
      (let ((after-load-memo neomacs--last-cursor-blink-sync)
            (calls nil))
        (cl-letf (((symbol-function 'neomacs--effect-set)
                   (lambda (kind &rest args)
                     (push (cons kind args) calls))))
          ;; Case 0 (#22009): loading neo-win.el / neomacs-effects.el must NOT
          ;; populate `neomacs--last-cursor-blink-sync', so a pre-setup
          ;; `(blink-cursor-mode -1)' (blink-cursor-mode nil) is STILL synced
          ;; to the render thread when `neomacs--setup-cursor-blink' runs!
          (setq blink-cursor-mode nil
                blink-cursor-interval 0.5)
          (neomacs--setup-cursor-blink)
          (let ((pre-setup-disabled (nreverse (copy-sequence calls))))
            ;; Case 1: no init.el override -> neomacs--setup-cursor-blink still
            ;; publishes initial blink-cursor-mode state when memo starts nil.
            (setq calls nil
                  neomacs--last-cursor-blink-sync nil
                  blink-cursor-mode t
                  blink-cursor-interval 0.5)
            (neomacs--setup-cursor-blink)
            (let ((no-init (nreverse (copy-sequence calls))))
              ;; Case 2: init.el runs (setopt neomacs-cursor-blink-enabled nil)
              ;; before window-setup-hook runs neomacs--setup-cursor-blink.
              (setq calls nil
                    neomacs--last-cursor-blink-sync nil
                    blink-cursor-mode t
                    blink-cursor-interval 0.5)
              (load "{init_path_lisp}" nil t)
              (let ((from-init (nreverse (copy-sequence calls))))
                (setq calls nil)
                (neomacs--setup-cursor-blink)
                (let ((after-setup (nreverse (copy-sequence calls))))
                  (princ (format "%S" (list after-load-memo
                                            pre-setup-disabled
                                            no-init
                                            from-init
                                            after-setup))))))))))"#
    );
    let output = Command::new(binary)
        .current_dir(&root)
        .env("RUST_LOG", "off")
        .args(["-Q", "--batch", "--eval", &eval_form])
        .output()
        .expect("run init.el cursor-blink F1 test");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout,
        "(nil ((cursor-blink :enabled nil :interval 0.5)) ((cursor-blink :enabled t :interval 0.5)) ((cursor-blink :enabled nil)) nil)"
    );
}

/// Lisp master defaults. Window animations and buffer transitions ship off.
/// `neomacs-buffer-transition-effect` is still `page-curl` for when the user
/// turns buffer transitions on. Child-frame animations stay nil.
/// `neomacs-cursor-size-transition-duration` is 0.1 and that transition stays
/// disabled until the user enables it.
#[test]
fn batch_animation_masters_ship_off_and_dormant_defaults_match_lisp() {
    let root = neomacs_infra::crate_root!().join("../..");
    let binary = release_binary(&root);
    let eval_form = r#"(progn
      (require 'cl-lib)
      (load (expand-file-name "lisp/neomacs-effects.el") nil t)
      (let ((calls nil))
        (cl-letf (((symbol-function 'neomacs--effect-set)
                   (lambda (effect property value)
                     (push (list effect property value) calls))))
          (setopt neomacs-visual-effects-mode nil)
          (setopt neomacs-visual-effects-mode t)
          (princ (format "%S"
                         (list neomacs-window-animations-enabled
                               neomacs-child-frame-animations-enabled
                               neomacs-buffer-transition-enabled
                               neomacs-buffer-transition-effect
                               neomacs-cursor-size-transition-duration
                               neomacs-visual-effects-mode
                               (nreverse calls)))))))"#;
    let output = Command::new(binary)
        .current_dir(&root)
        .env("RUST_LOG", "off")
        .args(["-Q", "--batch", "--eval", eval_form])
        .output()
        .expect("run animation-default batch probe");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout,
        "(nil nil nil page-curl 0.1 t ((visual-effects :enabled nil) (visual-effects :enabled t)))"
    );
}

#[test]
fn neomacs_effects_sync_pushes_only_pre_setup_deltas() {
    let root = neomacs_infra::crate_root!().join("../..");
    let binary = release_binary(&root);
    let eval_form = r#"(progn
      (require 'cl-lib)
      (load (expand-file-name "lisp/neomacs-effects.el") nil t)
      (let ((stock-calls nil)
            (delta-calls nil))
        (cl-letf (((symbol-function 'neomacs--effect-set)
                   (lambda (effect &rest props)
                     (push (cons effect props) stock-calls))))
          ;; Stock Lisp defaults match the renderer's stock snapshot:
          ;; zero redundant IPC commands should be emitted.
          (neomacs-effects-sync))
        ;; Customize multiple options via pre-setup `setq' (no :set hook)
        ;; across master, behavioral, and gallery shader namespaces.
        (setq neomacs-visual-effects-mode nil
              neomacs-window-animations-slowdown 2.5
              neomacs-buffer-transition-effect 'slide
              neomacs-child-frame-animations-enabled t)
        (when (boundp 'neomacs-effect-vignette)
          (setq neomacs-effect-vignette
                (plist-put (copy-sequence neomacs-effect-vignette) :enabled t)))
        (cl-letf (((symbol-function 'neomacs--effect-set)
                   (lambda (effect &rest props)
                     (push (cons effect props) delta-calls))))
          (neomacs-effects-sync))
        (princ (format "%S"
                       (list stock-calls
                             (nreverse delta-calls))))))"#;
    let output = Command::new(binary)
        .current_dir(&root)
        .env("RUST_LOG", "off")
        .args(["-Q", "--batch", "--eval", eval_form])
        .output()
        .expect("run neomacs-effects-sync batch probe");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout,
        "(nil ((visual-effects :enabled nil) (window-animations :slowdown 2.5) (buffer-transition :effect slide) (child-frame-animations :enabled t) (vignette :enabled t)))"
    );
}

/// A macOS start without a terminal moves to the home directory, but a
/// relative log file belongs to the directory the user started it from.
#[test]
#[cfg(target_os = "macos")]
fn relative_log_file_stays_in_the_launch_directory() {
    for (variable, value) in [
        ("NEOMACS_LOG_FILE", "relative-log-file-probe.log"),
        ("NEOMACS_LOG_TO_FILE", "1"),
    ] {
        let launch = tempfile::tempdir().expect("create the launch directory");
        let output = Command::new(neomacs_cli_tests::neomacs_binary())
            .current_dir(launch.path())
            .stdin(std::process::Stdio::null())
            .env_remove("NEOMACS_LOG_FILE")
            .env_remove("NEOMACS_LOG_TO_FILE")
            .env(variable, value)
            .arg("-Q")
            .arg(format!("--fg-daemon={}", launch.path().join("s").display()))
            .args(["--eval", "(kill-emacs)"])
            .output()
            .expect("run a foreground daemon");
        assert!(output.status.success(), "{output:?}");
        let logs = std::fs::read_dir(launch.path())
            .expect("list the launch directory")
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "log"))
            .count();
        assert_eq!(logs, 1, "{variable}={value}");
    }
}

/// GNU provides the name of its window system before it dumps
/// (`Fprovide (Qpgtk, Qnil)', src/pgtkterm.c:7557), so a build says which window
/// system it has in batch too, where no session uses one.
#[test]
fn batch_provides_the_window_system_and_editor_features() {
    let root = neomacs_infra::crate_root!().join("../..");
    let output = Command::new(release_binary(&root))
        .current_dir(&root)
        .env("RUST_LOG", "off")
        .args([
            "-Q",
            "--batch",
            "--eval",
            "(prin1 (list (mapcar #'featurep '(neo neomacs x pgtk ns w32 neo-win)) \
             initial-window-system (framep (selected-frame))))",
        ])
        .output()
        .expect("read the features of a batch session");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "((t t nil nil nil nil nil) nil t)"
    );
}
