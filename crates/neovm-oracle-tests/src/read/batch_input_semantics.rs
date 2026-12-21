//! Batch `read-char`, `read-event`, and `read-key` against a closed input.
//!
//! Source contract (GNU Emacs 31.1, mirror `a360712c9d27`):
//! - `Fread_char` (`src/keyboard.c:10740`) calls `read_filtered_event`, which
//!   calls `read_char` with no end time when `SECONDS` is omitted
//!   (`keyboard.c:10627-10629`).
//! - `Fread_event` uses the same wait.
//! - `read-key` (`lisp/subr.el:3681-3684`) calls `read-key-sequence-vector`.
//!
//! Attested oracle run: with stdin `/dev/null`, unbounded `(read-char)`,
//! `(read-event)`, and `(read-key)` neither return nor signal `end-of-file`.
//! They block.  The oracle harness waits on `Command::output()` with no
//! deadline (`spawn_batch_editor`), so a parity form that calls these readers
//! unbounded would hang GNU and the harness.  This test therefore spawns each
//! editor with stdin null and a 2-second process deadline, then kills and
//! reaps a blocked child.  Elisp `with-timeout` is not the probe: both
//! editors honor that timer and return `timed-out`, which hides the bug.
//!
//! Neomacs returns immediately.  `read-char` / `read-event` yield nil when
//! `read_char_with_timeout` has no event
//! (`crates/neovm-core/src/emacs_core/commands/keyboard/input_entries.rs:478-480`
//! and `crates/neovm-eval/src/emacs_core/runtime/eval/keyboard.rs:8455-8464`).
//! Batch `read-key` signals `(args-out-of-range [] 0)` because
//! `read-key-sequence-vector` returns the empty vector and `lisp/subr.el`
//! indexes it.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[cfg(test)]
fn probe_batch_readers(engine: &str, binary: &std::path::Path) -> BatchReaderProbe {
    use crate::common::oracle_sandbox::{project_root, OracleSandbox};
    use neomacs_melpa_test_support::{output_with_timeout_pinned, CommandError};
    use std::process::Stdio;
    use std::time::Duration;

    // One form covers all three readers.  `condition-case` turns the Neomacs
    // `read-key` signal into printed data so a returning editor is visible.
    let form = "(prin1 (list (condition-case err (read-char) (error err)) (condition-case err (read-event) (error err)) (condition-case err (read-key) (error err))))";
    let load_root = project_root().join("lisp");
    let sandbox = OracleSandbox::new(form, &[], &load_root)
        .unwrap_or_else(|error| panic!("{engine}: oracle sandbox: {error}"));
    let mut command = sandbox.pinned_command(binary);
    sandbox.configure(&mut command);
    command
        .args(["--batch", "-Q", "--eval", form])
        .stdin(Stdio::null())
        .env("EMACSNATIVELOADPATH", "/dev/null");

    match output_with_timeout_pinned(&mut command, Duration::from_secs(2)) {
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
    /// The editor exited.  GNU Emacs 31.1 does not do this for the form above.
    Returned {
        status: Option<i32>,
        stdout: String,
        stderr: String,
    },
}

#[test]
fn oracle_batch_read_char_event_key_wait_for_input() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Live modes prove the attested GNU binary still blocks.  Snapshot mode
    // does not start GNU; the assertion below is still GNU's contract, so a
    // Neomacs that returns immediately fails either way.
    if crate::common::oracle_mode_runs_live_gnu() {
        let gnu = probe_batch_readers("GNU", &crate::common::oracle_emacs_path());
        assert!(
            matches!(gnu, BatchReaderProbe::Blocked),
            "attested GNU Emacs 31.1 must block in batch read-char/read-event/read-key with stdin closed; got {gnu:?}"
        );
    }

    let neomacs = probe_batch_readers(
        "Neomacs",
        std::path::Path::new(&crate::common::neomacs_binary_path()),
    );
    assert!(
        matches!(neomacs, BatchReaderProbe::Blocked),
        "batch read-char/read-event/read-key must block for input the way GNU Emacs 31.1 does; Neomacs returned {neomacs:?}. \
         Observed Neomacs result on this form: (nil nil (args-out-of-range [] 0))"
    );
}
