//! Batch `read-char`, `read-event`, and `read-key` against a closed input.
//!
//! Source contract (GNU Emacs 31.1, mirror `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! - `Fread_char` (`src/keyboard.c:10740`) calls `read_filtered_event`, which
//!   calls `read_char` with no end time when `SECONDS` is omitted
//!   (`keyboard.c:10627-10629`, `keyboard.c:4149`).
//! - `Fread_event` uses the same wait.
//! - `read-key` (`lisp/subr.el:3681-3684`) calls `read-key-sequence-vector`.
//!
//! With stdin `/dev/null`, unbounded `(read-char)`, `(read-event)`, and
//! `(read-key)` block rather than returning synthetic EOF.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[cfg(test)]
fn probe_batch_reader(engine: &str, binary: &std::path::Path, form: &str) -> BatchReaderProbe {
    use crate::common::oracle_sandbox::{OracleSandbox, project_root};
    use neomacs_melpa_test_support::{CommandError, output_with_timeout_pinned};
    use std::process::Stdio;
    use std::time::Duration;

    let load_root = project_root().join("lisp");
    let sandbox = OracleSandbox::new(form, &[], &load_root)
        .unwrap_or_else(|error| panic!("{engine}: oracle sandbox: {error}"));
    let mut command = sandbox.pinned_command(binary);
    sandbox.configure(&mut command);
    command
        .args(["--batch", "-Q", "--eval", form])
        .stdin(Stdio::null())
        .env("EMACSNATIVELOADPATH", "/dev/null");

    match output_with_timeout_pinned(&mut command, Duration::from_secs(1)) {
        Err(CommandError::TimedOut(_)) => BatchReaderProbe::Blocked,
        Err(error) => panic!("{engine}: batch reader probe failed to run: {error:?}"),
        Ok(output) => BatchReaderProbe::Returned {
            status: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).trim().to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        },
    }
}

#[cfg(test)]
#[derive(Debug)]
enum BatchReaderProbe {
    /// The editor was still inside the reader when the deadline fired.
    Blocked,
    /// The editor exited prematurely instead of waiting for input.
    Returned {
        status: Option<i32>,
        stdout: String,
        stderr: String,
    },
}

#[test]
fn oracle_batch_read_char_event_key_wait_for_input() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Probe each reader independently so all three are actually exercised
    // (putting all three in one form would stop at the first blocking call).
    let cases = [
        (
            "read-char",
            "(prin1 (condition-case err (read-char) (error err)))",
        ),
        (
            "read-event",
            "(prin1 (condition-case err (read-event) (error err)))",
        ),
        (
            "read-key",
            "(prin1 (condition-case err (read-key) (error err)))",
        ),
    ];

    for (name, form) in cases {
        if crate::common::oracle_mode_runs_live_gnu() {
            let gnu = probe_batch_reader("GNU", &crate::common::oracle_emacs_path(), form);
            assert!(
                matches!(gnu, BatchReaderProbe::Blocked),
                "attested GNU Emacs 31.1 must block in batch {name} with stdin closed; got {gnu:?}"
            );
        }

        let neomacs = probe_batch_reader(
            "Neomacs",
            std::path::Path::new(&crate::common::neomacs_binary_path()),
            form,
        );
        assert!(
            matches!(neomacs, BatchReaderProbe::Blocked),
            "batch {name} must block for input like GNU Emacs 31.1; Neomacs returned {neomacs:?}"
        );
    }
}
