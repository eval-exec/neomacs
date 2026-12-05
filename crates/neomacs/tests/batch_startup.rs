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
