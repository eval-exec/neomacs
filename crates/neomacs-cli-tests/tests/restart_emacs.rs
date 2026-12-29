#![cfg(feature = "release-pdump-tests")]

//! End-to-end tests for `(kill-emacs _ RESTART)` / `restart-emacs` (#1548).
//!
//! Verifies GNU Emacs 31.1 parity (`src/emacs.c:2954-3089`,
//! `src/w32.c:10938-11005`):
//! - Batch `(kill-emacs nil t)` runs `kill-emacs-hook`, re-executes the editor
//!   with its original arguments (in place with the same PID on Unix), and
//!   resolves `(car command-line-args)` to the executable path.
//! - A non-zero exit status argument to `(kill-emacs 7 t)` is ignored when the
//!   re-exec succeeds; the restarted process determines the final exit status.
//! - On Unix, if the executable path disappears before `(kill-emacs nil t)`,
//!   preflight signals GNU's `"Emacs executable \"%s\" can't be found"` error
//!   *before* `kill-emacs-hook` runs, so `condition-case` can catch it and
//!   keep Emacs alive.

use std::path::{Path, PathBuf};
use std::process::Command;

fn neomacs_binary(root: &Path) -> PathBuf {
    let path = neomacs_test_env::neomacs_binary_path(root);
    assert!(
        path.is_file(),
        "restart_emacs tests need a built neomacs at {}; build it with \
         `cargo xtask fresh-build --release` or set NEOMACS_BIN",
        path.display(),
    );
    path
}

fn run_batch_restart_probe(
    binary: &Path,
    root: &Path,
    kill_form: &str,
) -> (Option<i32>, String, String, String) {
    let scratch = tempfile::tempdir().expect("create tempdir");
    let marker = scratch.path().join("marker.txt");
    let eval_form = format!(
        r#"(let ((m {marker:?}))
             (if (file-exists-p m)
                 (progn
                   (with-temp-buffer
                     (insert-file-contents m)
                     (goto-char (point-max))
                     (insert (format "run2 pid=%d arg0=%s\n"
                                     (emacs-pid) (car command-line-args)))
                     (write-region (point-min) (point-max) m nil 'silent))
                   (princ (format "run-2:%d\n" (emacs-pid)))
                   (kill-emacs 0))
               (with-temp-file m
                 (insert (format "run1 pid=%d arg0=%s\n"
                                 (emacs-pid) (car command-line-args))))
               (add-hook 'kill-emacs-hook
                         (lambda ()
                           (with-temp-buffer
                             (insert-file-contents m)
                             (goto-char (point-max))
                             (insert "hook\n")
                             (write-region (point-min) (point-max) m nil 'silent))))
               (princ (format "run-1:%d\n" (emacs-pid)))
               {kill_form}))"#,
        marker = marker.to_string_lossy(),
    );

    let output = Command::new(binary)
        .current_dir(root)
        .env("RUST_LOG", "off")
        .args(["-Q", "--batch", "--eval", &eval_form])
        .output()
        .expect("spawn batch restart probe");

    #[cfg(windows)]
    {
        // On Windows `CreateProcessW` launches the restarted process and the
        // parent exits 0 immediately; wait briefly for run2 to append its line.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while std::time::Instant::now() < deadline {
            if let Ok(contents) = std::fs::read_to_string(&marker)
                && contents.contains("run2 ")
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    let marker_contents = std::fs::read_to_string(&marker).unwrap_or_default();
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        marker_contents,
    )
}

#[test]
fn batch_kill_emacs_restart_reexecs_runs_hook_and_preserves_pid() {
    let root = neomacs_infra::crate_root!().join("../..");
    let binary = neomacs_binary(&root);

    let (code, stdout, stderr, marker) =
        run_batch_restart_probe(&binary, &root, "(kill-emacs nil t)");
    assert_eq!(
        code,
        Some(0),
        "expected exit 0 after restart; stdout={stdout:?} stderr={stderr:?} marker={marker:?}"
    );

    let lines: Vec<&str> = marker.lines().collect();
    assert_eq!(
        lines.len(),
        3,
        "expected run1, hook, run2 in marker; got {marker:?} stdout={stdout:?} stderr={stderr:?}"
    );
    assert!(lines[0].starts_with("run1 pid="), "{lines:?}");
    assert_eq!(lines[1], "hook", "{lines:?}");
    assert!(lines[2].starts_with("run2 pid="), "{lines:?}");

    #[cfg(unix)]
    {
        let pid1 = lines[0]
            .split_whitespace()
            .find_map(|tok| tok.strip_prefix("pid="))
            .expect("run1 pid");
        let pid2 = lines[2]
            .split_whitespace()
            .find_map(|tok| tok.strip_prefix("pid="))
            .expect("run2 pid");
        assert_eq!(
            pid1, pid2,
            "Unix restart must execvp in place keeping PID; lines={lines:?}"
        );
        assert!(
            stdout.contains(&format!("run-1:{pid1}")) && stdout.contains(&format!("run-2:{pid2}")),
            "expected flushed stdout from both runs; stdout={stdout:?}"
        );
    }
}

#[test]
fn batch_kill_emacs_restart_ignores_exit_code_when_reexec_succeeds() {
    let root = neomacs_infra::crate_root!().join("../..");
    let binary = neomacs_binary(&root);

    let (code, stdout, stderr, marker) =
        run_batch_restart_probe(&binary, &root, "(kill-emacs 7 t)");
    assert_eq!(
        code,
        Some(0),
        "successful restart must exit with restarted process status 0, not 7; \
         stdout={stdout:?} stderr={stderr:?} marker={marker:?}"
    );
    let lines: Vec<&str> = marker.lines().collect();
    assert_eq!(
        lines.len(),
        3,
        "expected run1, hook, run2 in marker; got {marker:?}"
    );
    assert!(lines[0].starts_with("run1 pid="), "{lines:?}");
    assert_eq!(lines[1], "hook", "{lines:?}");
    assert!(lines[2].starts_with("run2 pid="), "{lines:?}");
}

#[cfg(unix)]
#[test]
fn batch_kill_emacs_restart_signals_gnu_error_before_hook_when_executable_missing() {
    let root = neomacs_infra::crate_root!().join("../..");
    let binary = neomacs_binary(&root);
    let scratch = tempfile::tempdir().expect("create tempdir");
    let copy_path = scratch.path().join("ephemeral-neomacs");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    let linked = std::fs::hard_link(&binary, &copy_path);
    if linked.is_err() {
        #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
        std::fs::copy(&binary, &copy_path).expect("copy neomacs binary into scratch");
    }

    let eval_form = format!(
        r#"(progn
             (defvar hook-ran nil)
             (add-hook 'kill-emacs-hook (lambda () (setq hook-ran t)))
             (delete-file {copy_path:?})
             (let ((caught (condition-case err
                               (kill-emacs nil t)
                             (error err))))
               (princ (format "caught=%S hook-ran=%S\n" caught hook-ran))))"#,
        copy_path = copy_path.to_string_lossy(),
    );

    let mut cmd = Command::new(&copy_path);
    cmd.current_dir(&root).env("RUST_LOG", "off");
    let sibling_pdump = binary.with_extension("pdump");
    if sibling_pdump.is_file() {
        cmd.arg("--dump-file").arg(&sibling_pdump);
    }
    let output = cmd
        .args(["-Q", "--batch", "--eval", &eval_form])
        .output()
        .expect("run ephemeral neomacs");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "catching restart preflight error must keep Emacs alive; stdout={stdout:?} stderr={stderr:?}"
    );
    let expected = format!(
        "caught=(error \"Emacs executable \\\"{}\\\" can\u{2019}t be found\") hook-ran=nil",
        copy_path.display()
    );
    assert_eq!(
        stdout.trim(),
        expected,
        "unexpected preflight error output; stderr={stderr:?}"
    );
}
