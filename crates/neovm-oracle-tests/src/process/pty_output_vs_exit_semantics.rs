//! Host-keyed pty-output-versus-child-exit probes.
//!
//! Darwin can discard unread PTY output during the last slave close's tty
//! drain (~600 ms observed on macmini macOS 27.0.1). Linux keeps queued bytes
//! until they are read. GNU closes the parent's slave at process.c:2313-2314
//! in the pinned 31.1 source; keeping an extra slave would change that contract.
//!
//! The child-status rows validate GNU and Neo against each editor's own
//! measured spawn-to-first-accept history. One invocation can legitimately
//! reach that accept after the drain while the other reaches it promptly.
//! Exact token output is always valid; the exact status-only output is allowed
//! only on Darwin after that invocation's measured late-stall gate. Early loss
//! and all other status/buffer results remain failures.
//!
//! Linux snapshots retain the token. The macOS CI family runs these rows in
//! verify mode against the attested NS oracle. These forms originate in the
//! peer's probes 6142 (`probe.el`, `probe2.el`) and stay embedded here.
//!
//! The busy wait is deliberate: `sleep-for`/`sit-for` run
//! `wait_reading_process_output` and would read the output (or observe the
//! exit), which defeats the probe.

use crate::common::OracleMode;
use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;
use crate::common::run_neovm_eval;
use crate::common::run_oracle_eval;
use expect_test::expect;

/// Darwin's pty drain-discard window: unread slave output is dropped about
/// this long after the last slave closes (measured ~600 ms on macmini, both
/// editors; [[darwin-pty-drain-discard]]).
///
/// A prompt read whose own spawn-to-first-read stall exceeds this window
/// cannot distinguish a product loss from the host dropping the bytes, so the
/// delay-0 row reports INCONCLUSIVE instead of claiming a pass.
const DARWIN_DRAIN_WINDOW_SECS: f64 = 0.6;

/// Split the probe's `stall=<seconds> ` prefix off its transcript.
fn parse_stall(transcript: &str) -> (Option<f64>, String) {
    let Some(position) = transcript.find("stall=") else {
        return (None, transcript.to_string());
    };
    let rest = &transcript[position + "stall=".len()..];
    let end = rest
        .find(|ch: char| ch == ' ' || ch == '"')
        .unwrap_or(rest.len());
    let Ok(stall) = rest[..end].parse::<f64>() else {
        return (None, transcript.to_string());
    };
    let mut stripped = String::with_capacity(transcript.len());
    stripped.push_str(&transcript[..position]);
    stripped.push_str(rest[end..].trim_start_matches(' '));
    (Some(stall), stripped)
}

/// The expect payload the other rows use: source-safe Debug of the
/// transcript.
fn expect_payload(transcript: &str) -> String {
    format!("{:?}", transcript.replace('\0', "\\0").replace('\r', "\\r"))
}

/// Whether this probe run outlived the Darwin drain window.
fn over_drain_window(transcript: &str, stall: Option<f64>, window: f64) -> bool {
    transcript.contains("INCONCLUSIVE") || stall.is_some_and(|stall| stall > window)
}

/// Report the measured spawn-to-first-read stall. Part 2 of the flake item:
/// Neomacs being materially slower than GNU here is a product latency
/// divergence, not a test problem, so say it loudly when the numbers differ.
fn report_prompt_latency(neo: Option<f64>, gnu: Option<f64>, window: f64) {
    match (neo, gnu) {
        (Some(neo), Some(gnu)) => {
            eprintln!("pty-prompt-latency: neo={neo:.3}s gnu={gnu:.3}s window={window:.3}s");
            if neo > gnu * 2.0 + 0.05 {
                eprintln!(
                    "pty-prompt-latency: NEO SLOWER than GNU (neo {neo:.3}s vs gnu {gnu:.3}s)"
                );
            }
        }
        (Some(neo), None) => {
            eprintln!("pty-prompt-latency: neo={neo:.3}s window={window:.3}s");
        }
        (None, Some(gnu)) => {
            eprintln!("pty-prompt-latency: gnu={gnu:.3}s window={window:.3}s");
        }
        (None, None) => {}
    }
}

/// Probe for the delay-0 row: measure spawn-to-first-read and refuse to
/// claim a result when that stall outlives the Darwin drain window.
fn prompt_read_probe_with_stall(window: f64) -> String {
    format!(
        r##"(let* ((buf (get-buffer-create " *neo-pty-probe*"))
              (spawn-start (float-time))
              (proc (make-process :name "neo-pty-probe"
                                  :buffer buf
                                  :connection-type 'pty
                                  :command (list "echo" "hello-token"))))
  (unwind-protect
      (progn
        (set-process-query-on-exit-flag proc nil)
        (let ((stall (- (float-time) spawn-start)))
          (if (> stall {window})
              (format "INCONCLUSIVE stall=%.3f" stall)
            (progn
              (accept-process-output proc 1)
              (accept-process-output nil 0.3)
              (format "stall=%.3f status=%S buffer=%S"
                      stall
                      (process-status proc)
                      (replace-regexp-in-string
                       "\r?\n" "<NL>"
                       (with-current-buffer buf (buffer-string))))))))
    (when (buffer-live-p buf) (kill-buffer buf))))"##
    )
}

/// `delay` seconds of busy wait (no waiting primitive), then the first read.
/// Delay 0 reads immediately; 1.5 covers the Darwin drain.
fn late_read_probe(delay: &str) -> String {
    format!(
        r##"(let* ((buf (get-buffer-create " *neo-pty-probe*"))
              (proc (make-process :name "neo-pty-probe"
                                  :buffer buf
                                  :connection-type 'pty
                                  :command (list "echo" "hello-token"))))
  (unwind-protect
      (progn
        (set-process-query-on-exit-flag proc nil)
        (let ((end (+ (float-time) {delay})))
          (while (< (float-time) end)))
        (accept-process-output proc 1)
        (accept-process-output nil 0.3)
        (format "status=%S buffer=%S"
                (process-status proc)
                (replace-regexp-in-string
                 "\r?\n" "<NL>"
                 (with-current-buffer buf (buffer-string)))))
    (when (buffer-live-p buf) (kill-buffer buf))))"##
    )
}

/// `probe.el` with DELAY=0: GNU keeps the token on both hosts, so an editor
/// that reads promptly must do the same. This is also the guard against a
/// Mac port that never reads before the child exits: such a port always
/// covers the Darwin drain and would be accepted by the delay-1.5 macOS row,
/// but it loses the token here.
#[test]
fn pty_output_read_immediately_is_host_keyed() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expected = expect![[
        r#""OK \"status=exit buffer=\\\"hello-token<NL><NL>Process neo-pty-probe finished<NL>\\\"\"""#
    ]];
    let form = prompt_read_probe_with_stall(DARWIN_DRAIN_WINDOW_SECS);
    let mode = OracleMode::from_env();
    match mode {
        OracleMode::Snapshot => {
            let first = run_neovm_eval(&form).expect("neomacs pty probe should run");
            let (first_stall, first_stripped) = parse_stall(&first);
            report_prompt_latency(first_stall, None, DARWIN_DRAIN_WINDOW_SECS);
            let stripped = if over_drain_window(&first, first_stall, DARWIN_DRAIN_WINDOW_SECS) {
                // No GNU baseline in snapshot mode: retry once, and only an
                // over-window retry is excused as host noise.
                let retry = run_neovm_eval(&form).expect("neomacs pty probe retry should run");
                let (retry_stall, retry_stripped) = parse_stall(&retry);
                eprintln!("pty-prompt-latency: neo-retry={retry_stall:?}s");
                if over_drain_window(&retry, retry_stall, DARWIN_DRAIN_WINDOW_SECS) {
                    eprintln!(
                        "INCONCLUSIVE pty_output_read_immediately_is_host_keyed: \
                         retry spawn-to-first-read stall {retry_stall:?} still \
                         exceeds the {DARWIN_DRAIN_WINDOW_SECS}s Darwin drain \
                         window (no GNU baseline in snapshot mode)"
                    );
                    return;
                }
                retry_stripped
            } else {
                first_stripped
            };
            expected.assert_eq(&expect_payload(&stripped));
        }
        OracleMode::Verify | OracleMode::Live => {
            let oracle = run_oracle_eval(&form).expect("oracle pty probe should run");
            let (gnu_stall, gnu_stripped) = parse_stall(&oracle);
            let first = run_neovm_eval(&form).expect("neomacs pty probe should run");
            let (first_stall, first_stripped) = parse_stall(&first);
            report_prompt_latency(first_stall, gnu_stall, DARWIN_DRAIN_WINDOW_SECS);
            if over_drain_window(&oracle, gnu_stall, DARWIN_DRAIN_WINDOW_SECS) {
                // GNU's own read missed the window: the host was slow for
                // both editors, so this run cannot judge the product.
                eprintln!(
                    "INCONCLUSIVE pty_output_read_immediately_is_host_keyed: \
                     GNU spawn-to-first-read stall {gnu_stall:?} exceeds the \
                     {DARWIN_DRAIN_WINDOW_SECS}s Darwin drain window; the host \
                     was slow for both editors"
                );
                return;
            }
            let (neo, neo_stripped) =
                if over_drain_window(&first, first_stall, DARWIN_DRAIN_WINDOW_SECS) {
                    // Only Neo's read was late while GNU's was prompt. That can
                    // be a one-off load spike; a retry inside the window is
                    // judged normally, and a persistent over-window Neo stall
                    // is a product latency divergence, not host noise.
                    let retry = run_neovm_eval(&form).expect("neomacs pty probe retry should run");
                    let (retry_stall, retry_stripped) = parse_stall(&retry);
                    eprintln!("pty-prompt-latency: neo-retry={retry_stall:?}s");
                    if over_drain_window(&retry, retry_stall, DARWIN_DRAIN_WINDOW_SECS) {
                        panic!(
                            "Neo spawn-to-first-read persistently exceeds the Darwin \
                             drain window (neo {retry_stall:?}s, gnu {gnu_stall:?}s)"
                        );
                    }
                    (retry, retry_stripped)
                } else {
                    (first, first_stripped)
                };
            if mode == OracleMode::Verify {
                expected.assert_eq(&expect_payload(&gnu_stripped));
            }
            assert_eq!(
                neo_stripped, gnu_stripped,
                "oracle parity mismatch for the prompt pty read\n  NEO: {neo}\n  GNU: {oracle}"
            );
        }
        OracleMode::Refresh => {
            let oracle = run_oracle_eval(&form).expect("oracle pty probe should run");
            let (stall, stripped) = parse_stall(&oracle);
            if over_drain_window(&oracle, stall, DARWIN_DRAIN_WINDOW_SECS) {
                eprintln!(
                    "INCONCLUSIVE pty_output_read_immediately_is_host_keyed: \
                     oracle spawn-to-first-read stall {stall:?} exceeds the \
                     {DARWIN_DRAIN_WINDOW_SECS}s Darwin drain window; no \
                     expectation can be derived from this run"
                );
                return;
            }
            expected.assert_eq(&expect_payload(&stripped));
        }
    }
}

/// `probe.el` with DELAY=1.5: Linux keeps the token; macOS discards it after
/// the Darwin drain. Both rows are GNU's, one per host.
#[test]
fn pty_output_read_after_darwin_drain_is_host_keyed() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = if cfg!(target_os = "macos") {
        expect![[r#""OK \"status=exit buffer=\\\"<NL>Process neo-pty-probe finished<NL>\\\"\"""#]]
    } else {
        expect![[
            r#""OK \"status=exit buffer=\\\"hello-token<NL><NL>Process neo-pty-probe finished<NL>\\\"\"""#
        ]]
    };
    assert_oracle_parity_expect(&late_read_probe("1.5"), expect);
}

/// The Darwin status-only allowance applies to an editor's own measured
/// spawn-to-first-accept interval. This is the conservative gate from the
/// attested Darwin probes, not a promise that every later child loses output.
const DARWIN_STATUS_ONLY_MIN_STALL_SECS: f64 = 0.55;

const CHILD_TOKEN_TRANSCRIPT: &str =
    r#"OK "late=exit buffer=\"hello-token<NL><NL>Process neo-pty-probe2 finished<NL>\"""#;
const CHILD_STATUS_ONLY_TRANSCRIPT: &str =
    r#"OK "late=exit buffer=\"<NL>Process neo-pty-probe2 finished<NL>\"""#;

#[derive(Debug)]
struct ChildPtyObservation {
    before_accept_seconds: f64,
    spawn_call_seconds: f64,
    accepts_seconds: f64,
    transcript: String,
}

fn child_timing_field<'a>(text: &'a str, prefix: &str) -> (f64, &'a str) {
    let rest = text
        .strip_prefix(prefix)
        .unwrap_or_else(|| panic!("missing {prefix:?} in timed PTY result: {text:?}"));
    let (number, rest) = rest
        .split_once(' ')
        .unwrap_or_else(|| panic!("unterminated {prefix:?} in timed PTY result: {text:?}"));
    let seconds: f64 = number
        .parse()
        .unwrap_or_else(|error| panic!("invalid PTY timing {number:?}: {error}"));
    assert!(
        seconds.is_finite() && seconds >= 0.0,
        "invalid PTY timing: {number:?}"
    );
    (seconds, rest)
}

impl ChildPtyObservation {
    fn parse(transcript: &str) -> Self {
        let fields = transcript
            .strip_prefix("OK \"")
            .unwrap_or_else(|| panic!("timed PTY probe did not return a string: {transcript:?}"));
        let (before_accept_seconds, fields) = child_timing_field(fields, "stall=");
        let (spawn_call_seconds, fields) = child_timing_field(fields, "spawn=");
        let (accepts_seconds, fields) = child_timing_field(fields, "accepts=");
        assert!(
            spawn_call_seconds <= before_accept_seconds,
            "PTY spawn exceeds pre-accept interval: {transcript:?}"
        );
        Self {
            before_accept_seconds,
            spawn_call_seconds,
            accepts_seconds,
            transcript: format!("OK \"{fields}"),
        }
    }

    fn assert_output(&self) {
        // GNU closes the parent's slave at process.c:2313-2314. Its NS oracle
        // can lose the token after an unread busy wait on Darwin. Accept only
        // that exact status-only payload, on Darwin, after THIS editor's own
        // measured stall. Prompt loss and every other payload remain errors.
        let expected = if cfg!(target_os = "macos")
            && self.before_accept_seconds >= DARWIN_STATUS_ONLY_MIN_STALL_SECS
            && self.transcript == CHILD_STATUS_ONLY_TRANSCRIPT
        {
            CHILD_STATUS_ONLY_TRANSCRIPT
        } else {
            CHILD_TOKEN_TRANSCRIPT
        };
        assert_eq!(
            self.transcript, expected,
            "invalid timed PTY result: {self:?}"
        );
    }
}

#[derive(Clone, Copy, Debug)]
enum ChildProbeEditor {
    Gnu,
    Neo,
}

fn observe_child_probe(form: &str, editor: ChildProbeEditor) -> ChildPtyObservation {
    let start = std::time::Instant::now();
    let transcript = match editor {
        ChildProbeEditor::Gnu => run_oracle_eval(form),
        ChildProbeEditor::Neo => run_neovm_eval(form),
    }
    .expect("timed child PTY probe should run");
    let evaluation_seconds = start.elapsed().as_secs_f64();
    let observation = ChildPtyObservation::parse(&transcript);
    eprintln!(
        "pty-unread {editor:?}: evaluation={evaluation_seconds:.6}s spawn={:.6}s after-spawn-to-accept={:.6}s accepts={:.6}s outside-measured-spans={:.6}s transcript={:?}",
        observation.spawn_call_seconds,
        observation.before_accept_seconds - observation.spawn_call_seconds,
        observation.accepts_seconds,
        evaluation_seconds - observation.before_accept_seconds - observation.accepts_seconds,
        observation.transcript,
    );
    observation
}

fn child_status_probe(extra_wait: &str) -> String {
    format!(
        r##"(let* ((buf (get-buffer-create " *neo-pty-probe2*"))
                  (spawn-start (float-time))
                  (proc (make-process :name "neo-pty-probe2"
                                      :buffer buf
                                      :connection-type 'pty
                                      :command (list "echo" "hello-token")))
                  (spawn-end (float-time)))
  (unwind-protect
      (progn
        (set-process-query-on-exit-flag proc nil)
        (let ((end (+ (float-time) 0.3)))
          (while (< (float-time) end)))
        (let ((end (+ (float-time) {extra_wait})))
          (while (< (float-time) end)))
        (let ((first-accept (float-time)))
          (accept-process-output proc 1)
          (accept-process-output nil 0.3)
          (let ((after-accepts (float-time)))
            (format "stall=%.9f spawn=%.9f accepts=%.9f late=%S buffer=%S"
                    (- first-accept spawn-start)
                    (- spawn-end spawn-start)
                    (- after-accepts first-accept)
                    (process-status proc)
                    (replace-regexp-in-string
                     "\r?\n" "<NL>"
                     (with-current-buffer buf (buffer-string)))))))
    (when (buffer-live-p buf) (kill-buffer buf))))"##
    )
}

fn assert_child_status_probe(extra_wait: &str) {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = child_status_probe(extra_wait);
    match OracleMode::from_env() {
        OracleMode::Snapshot => observe_child_probe(&form, ChildProbeEditor::Neo).assert_output(),
        OracleMode::Refresh => observe_child_probe(&form, ChildProbeEditor::Gnu).assert_output(),
        OracleMode::Verify | OracleMode::Live => {
            let gnu = observe_child_probe(&form, ChildProbeEditor::Gnu);
            let neo = observe_child_probe(&form, ChildProbeEditor::Neo);
            gnu.assert_output();
            neo.assert_output();
            if neo.before_accept_seconds > gnu.before_accept_seconds * 2.0 + 0.05 {
                eprintln!(
                    "pty-unread latency: Neo reached its first accept later than GNU: neo={neo:?}, gnu={gnu:?}"
                );
            }
        }
    }
}

/// Settle status and buffer after leaving PTY output unread. Compare each
/// editor with the contract for its own measured history: cross-editor
/// equality is invalid when only one side crossed Darwin's drain window.
/// The pre-read status remains outside this row: GNU can reap during a pure
/// spin while Neo's deferred child-status path still reports run until a wait.
#[test]
fn pty_child_status_while_output_unread_is_host_keyed() {
    assert_child_status_probe("0");
}

/// GNU/Darwin can discard the unread token after the controlled extra busy wait;
/// GNU/Linux retains it. The old shared token expectation fails on the NS
/// oracle here. This exercises the delayed arm without relying on host load.
#[test]
fn pty_child_status_while_output_unread_after_extra_delay_is_host_keyed() {
    assert_child_status_probe("0.8");
}
