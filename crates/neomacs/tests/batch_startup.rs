use std::{path::PathBuf, process::Command};

/// The release binary the release-pdump integration tests drive.  The feature
/// means "this job prepared the environment", so a missing binary is a loud
/// failure, not a skip.
fn release_binary(root: &std::path::Path) -> PathBuf {
    let path = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    assert!(
        path.is_file(),
        "release-pdump-tests needs a release neomacs at {}; build it with \
         `cargo xtask fresh-build --profile release-fast` or set NEOMACS_GUI_TEST_BINARY",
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
      (provide 'neomacs)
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
