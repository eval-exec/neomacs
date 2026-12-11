//! Attested GNU Emacs 31.1 batch oracle parity rows for Slice 3.1 `nmjit`
//! (`JIT-MODERN-r1` / `#18275` Item 5).
//!
//! Each row runs the EXACT same pure Elisp form on GNU Emacs 31.1 and on
//! Neomacs with an open live parallel era (`NEOVM_THREADS=green`, default Q6
//! heat threshold), and checks an out-of-band witness file proving Neomacs
//! actually executed the compiled `nmjit` kernel (`:nmjit-dispatches >= min`).
//!
//! Covers:
//! 1. Counted `RemConst` loop (`s31-hot-loop`) + live `aset` constant mutation;
//! 2. Uncounted cons-chase `listlen` (`s31-listlen`);
//! 3. Two `make-closure` instances sharing one compiled template (`s31-mk`);
//! 4. Non-number closure capture (`(s31-mk "oops")` -> `wrong-type-argument`);
//! 5. `while-no-input` over a circular list (`t`).

use crate::common;
use common::return_if_neovm_enable_oracle_proptest_not_set;

const NMJIT_ERA_PRELUDE: &str = r#"(when (and (getenv "NEOVM_NMJIT_ERA")
                                           (fboundp 'neomacs-make-parallel-thread))
  (thread-join (neomacs-make-parallel-thread (lambda () 'era-open) "nmjit-oracle-era")))"#;

const NMJIT_WITNESS_EPILOGUE: &str = r#"(when (and (getenv "NEOVM_NMJIT_ERA")
                                                (fboundp 'neomacs-parallel-stats))
  (let ((path (getenv "NEOVM_NMJIT_WITNESS"))
        (stats (funcall 'neomacs-parallel-stats)))
    (when path
      (with-temp-file path
        (insert (format "nmjit_dispatches=%s\n"
                        (or (plist-get stats :nmjit-dispatches) 0)))))))"#;

fn assert_nmjit_oracle_row(form: &str, min_dispatches: u64, expected: expect_test::Expect) {
    let dir = tempfile::tempdir().expect("nmjit oracle witness tempdir");
    let witness_path = dir
        .path()
        .join("witness.txt")
        .to_string_lossy()
        .into_owned();
    let arm: &[(&str, &str)] = &[
        ("NEOVM_THREADS", "green"),
        ("NEOVM_NMJIT_ERA", "1"),
        ("NEOVM_NMJIT_BG", "off"),
        ("NEOVM_NMJIT_WITNESS", witness_path.as_str()),
    ];
    let wrapped = format!("(progn {NMJIT_ERA_PRELUDE} (prog1 {form} {NMJIT_WITNESS_EPILOGUE}))");

    common::assert_oracle_parity_under_envs_expect(&wrapped, &[arm], expected);

    if std::env::var("NEOVM_ORACLE_MODE").as_deref() == Ok("refresh") {
        return;
    }

    let witness = std::fs::read_to_string(&witness_path)
        .unwrap_or_else(|err| panic!("nmjit oracle arm left no witness at {witness_path} ({err})"));
    let dispatches: u64 = witness
        .lines()
        .find_map(|line| line.strip_prefix("nmjit_dispatches="))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or_else(|| panic!("malformed nmjit witness: {witness:?}"));
    assert!(
        dispatches >= min_dispatches,
        "expected Neomacs open-era arm to execute >= {min_dispatches} nmjit dispatches, got {dispatches} (witness={witness:?})"
    );
}

#[test]
fn nmjit_oracle_counted_rem_loop_and_non_fixnum_deopt() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_nmjit_oracle_row(
        r##"
(let ((f (make-byte-code 257
           (apply #'unibyte-string '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135))
           [0 256] 6)))
  ;; Warm past Q6 hot_threshold (1000) via loop work, then run compiled kernel.
  (funcall f 40000)
  (list (funcall f 1000) (funcall f 3.5) (funcall f 0) (funcall f -5)))
"##,
        3,
        expect_test::expect![[r#""OK (124716 6 0 0)""#]],
    );
}

#[test]
fn nmjit_oracle_uncounted_cons_listlen() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_nmjit_oracle_row(
        r##"
(let ((listlen (make-byte-code 257
                 (apply #'unibyte-string '(192 1 58 131 14 0 84 1 65 178 2 130 1 0 135))
                 [0] 4)))
  (funcall listlen (make-list 40000 'w))
  (list (funcall listlen nil)
        (funcall listlen (make-list 100 'x))
        (funcall listlen (cons 'a 'b))))
"##,
        3,
        expect_test::expect![[r#""OK (0 100 1)""#]],
    );
}

#[test]
fn nmjit_oracle_two_closures_shared_template() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_nmjit_oracle_row(
        r##"
(let* ((proto (make-byte-code 257
                (apply #'unibyte-string '(192 193 137 3 87 131 17 0 1 1 92 178 2 84 130 2 0 1 135))
                [nil 0] 6))
       (c3 (make-closure proto 3))
       (c7 (make-closure proto 7)))
  ;; Warm shared prototype past Q6 hot_threshold, then run both distinct closures natively.
  (funcall c3 40000)
  (list (funcall c3 4) (funcall c7 5) (funcall c7 6)))
"##,
        3,
        expect_test::expect![[r#""OK (9 17 22)""#]],
    );
}

#[test]
fn nmjit_oracle_closure_non_number_capture_signals_wrong_type() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_nmjit_oracle_row(
        r##"
(let* ((proto (make-byte-code 257
                (apply #'unibyte-string '(192 193 137 3 87 131 17 0 1 1 92 178 2 84 130 2 0 1 135))
                [nil 0] 6))
       (c3 (make-closure proto 3))
       (cbad (make-closure proto "oops")))
  (funcall c3 40000)
  (list (funcall c3 4)
        (condition-case err (funcall cbad 4) (wrong-type-argument err))))
"##,
        1,
        expect_test::expect![[r#""OK (9 (wrong-type-argument number-or-marker-p \"oops\"))""#]],
    );
}

/// F3 non-vacuous oracle parity row:
/// Runs the EXACT same circular-list `while-no-input` form on both Neomacs
/// Read user CPU ticks (`utime`, field 14 of `/proc/<pid>/stat`) on Linux so
/// parent processes can wait for genuine child CPU execution inside a circular
/// loop instead of relying on a wall-clock sleep (`N-c`).
#[cfg(target_os = "linux")]
fn child_utime_ticks(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat.rsplit_once(')')?.1;
    // Field 3 (`state`) is index 0 in `after_comm.split_whitespace()`, so
    // field 14 (`utime`) is index 11.
    after_comm.split_whitespace().nth(11)?.parse::<u64>().ok()
}

/// Wait until a live child process has made observable CPU progress after
/// writing its ready marker (so it has genuinely entered `(funcall listlen c)`
/// and is actively spinning in the compiled loop), proving it did not exit
/// before signal delivery (`N-c`).
#[cfg(unix)]
fn wait_for_in_loop_progress(label: &str, child: &mut std::process::Child) {
    use std::time::{Duration, Instant};

    #[cfg(target_os = "linux")]
    {
        let pid = child.id();
        let baseline = child_utime_ticks(pid);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            assert!(
                child.try_wait().expect("try_wait before signal").is_none(),
                "{label}: vacuous test failure — child exited BEFORE signal was delivered"
            );
            if let (Some(base), Some(now)) = (baseline, child_utime_ticks(pid))
                && now.saturating_sub(base) >= 2
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        child.try_wait().expect("try_wait before signal").is_none(),
        "{label}: vacuous test failure — child exited BEFORE signal was delivered"
    );
}

/// Shared harness for live mid-loop OS signal delivery inside `while-no-input`
/// over a circular list in pure `--batch` mode (NO `noninteractive` override —
/// matches GNU Emacs 31.1 `src/emacs.c:3535`; `S1`, `S2`, `N-c`).
#[cfg(unix)]
fn run_live_signal_wni(
    label: &str,
    binary: &std::path::Path,
    extra_envs: &[(&str, &str)],
    sig: libc::c_int,
    expect_nmjit_witness: bool,
    form: &str,
) -> String {
    use neomacs_test_env::{CanonicalEnvironment, CanonicalProfile};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().expect("wni oracle tempdir");
    let home = dir.path().join("home");
    let tmpdir = dir.path().join("tmp");
    std::fs::create_dir_all(&home).expect("create wni canonical home");
    std::fs::create_dir_all(&tmpdir).expect("create wni canonical tmpdir");
    let ready_path = dir.path().join("ready.txt");
    let witness_path = dir.path().join("witness.txt");

    let environment = CanonicalEnvironment::new(
        CanonicalProfile::Oracle,
        home,
        tmpdir,
        common::oracle_sandbox::project_root(),
    )
    .expect("canonical environment for live-signal while-no-input oracle child");
    let mut cmd = environment.command(binary);
    cmd.arg("-Q")
        .arg("--batch")
        .arg("--eval")
        .arg(form)
        .env("NEOVM_WNI_READY", &ready_path)
        .env("NEOVM_NMJIT_WITNESS", &witness_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in extra_envs {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .unwrap_or_else(|err| panic!("{label}: failed to spawn {}: {err}", binary.display()));

    let deadline = Instant::now() + Duration::from_secs(15);
    while !ready_path.exists() {
        if let Some(status) = child.try_wait().expect("try_wait while waiting ready") {
            let out = child.wait_with_output().expect("collect early-exit output");
            panic!(
                "{label}: exited early ({status}) before entering while-no-input loop; stdout={:?} stderr={:?}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
        }
        assert!(
            Instant::now() < deadline,
            "{label}: timed out waiting for while-no-input ready marker"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // Wait for measurable child CPU progress after the ready marker (never a
    // bare wall-clock sleep) and prove the child is still spinning in the loop.
    wait_for_in_loop_progress(label, &mut child);

    let pid = child.id() as libc::pid_t;
    // SAFETY: `pid` is our live child process not yet reaped.
    let rc = unsafe { libc::kill(pid, sig) };
    assert_eq!(rc, 0, "{label}: libc::kill({pid}, {sig}) failed");

    let wait_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if child.try_wait().expect("try_wait after signal").is_some() {
            break;
        }
        if Instant::now() >= wait_deadline {
            let _ = child.kill();
            let out = child.wait_with_output().expect("collect timed-out output");
            panic!(
                "{label}: hung after mid-loop signal {sig} inside while-no-input; stdout={:?} stderr={:?}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    let output = child.wait_with_output().expect("collect child output");
    assert!(
        output.status.success(),
        "{label}: exited with {:?}; stdout={:?} stderr={:?}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );

    if expect_nmjit_witness {
        let witness = std::fs::read_to_string(&witness_path).unwrap_or_else(|err| {
            panic!(
                "{label}: missing witness at {}: {err}",
                witness_path.display()
            )
        });
        let in_loop_dispatches: u64 = witness
            .lines()
            .find_map(|l| l.strip_prefix("in_loop_dispatches="))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or_else(|| panic!("{label}: malformed witness: {witness:?}"));
        let in_loop_poll_hits: u64 = witness
            .lines()
            .find_map(|l| l.strip_prefix("in_loop_poll_hits="))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or_else(|| panic!("{label}: malformed witness: {witness:?}"));
        assert!(
            in_loop_dispatches >= 1,
            "{label}: expected >= 1 nmjit dispatch INSIDE while-no-input body, got {in_loop_dispatches} (witness={witness:?})"
        );
        assert!(
            in_loop_poll_hits >= 10,
            "{label}: expected >= 10 nmjit safepoint poll hits INSIDE while-no-input body, got {in_loop_poll_hits} (witness={witness:?})"
        );
    }

    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// F3 + S2 oracle parity row: live mid-loop `SIGUSR1` (`QueueEvent`-class
/// signal, default `debug-on-event = 'sigusr2`) breaks out of `while-no-input`
/// over a circular list in pure `--batch` mode (NO `noninteractive` override)
/// on BOTH Neomacs (open live parallel era, compiled `nmjit` `listlen`) and
/// attested GNU Emacs 31.1 (`NEOVM_ORACLE_MODE=verify|live`), returning
/// `OK (t t nil nil)` (`entered = t`, `res = t`, `dbg-called = nil`,
/// `debug-on-quit = nil`) with `in_loop_dispatches >= 1` and
/// `in_loop_poll_hits >= 10`.
#[cfg(unix)]
#[test]
fn nmjit_oracle_while_no_input_on_circular_list() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = format!(
        r##"(progn
  {NMJIT_ERA_PRELUDE}
  (let* ((listlen (make-byte-code 257
                    (apply #'unibyte-string '(192 1 58 131 14 0 84 1 65 178 2 130 1 0 135))
                    [0] 4))
         (c (list 1))
         (entered nil)
         (dbg-called nil)
         (before-disp 0)
         (before-polls 0))
    (setcdr c c)
    ;; Warm and compile `listlen` natively BEFORE entering `while-no-input`.
    (funcall listlen (make-list 40000 'w))
    (funcall listlen (make-list 50 'x))
    (when (and (getenv "NEOVM_NMJIT_ERA") (fboundp 'neomacs-parallel-stats))
      (let ((st (funcall 'neomacs-parallel-stats)))
        (setq before-disp (or (plist-get st :nmjit-dispatches) 0)
              before-polls (or (plist-get st :nmjit-poll-hits) 0))))
    (let* ((debugger (lambda (&rest _args) (setq dbg-called t)))
           (res (condition-case nil
                    (while-no-input
                      (setq entered t)
                      (write-region "1" nil (getenv "NEOVM_WNI_READY") nil 'silent)
                      (funcall listlen c))
                  (quit 'caught-quit))))
      (when (and (getenv "NEOVM_NMJIT_ERA") (fboundp 'neomacs-parallel-stats))
        (let* ((st (funcall 'neomacs-parallel-stats))
               (after-disp (or (plist-get st :nmjit-dispatches) 0))
               (after-polls (or (plist-get st :nmjit-poll-hits) 0)))
          (with-temp-file (getenv "NEOVM_NMJIT_WITNESS")
            (insert (format "in_loop_dispatches=%s\nin_loop_poll_hits=%s\n"
                            (- after-disp before-disp)
                            (- after-polls before-polls))))))
      (princ (format "OK %S\n" (list entered res dbg-called debug-on-quit))))))"##
    );

    let neo_bin = std::path::PathBuf::from(common::neomacs_binary_path());
    let neo = run_live_signal_wni(
        "Neomacs(nmjit,SIGUSR1)",
        &neo_bin,
        &[
            ("NEOVM_THREADS", "green"),
            ("NEOVM_NMJIT_ERA", "1"),
            ("NEOVM_NMJIT_BG", "off"),
        ],
        libc::SIGUSR1,
        true,
        &form,
    );
    assert_eq!(neo, "OK (t t nil nil)");

    if common::oracle_mode_runs_live_gnu() {
        let gnu_bin = common::oracle_emacs_path();
        let gnu = run_live_signal_wni(
            "GNU Emacs 31.1(SIGUSR1)",
            &gnu_bin,
            &[],
            libc::SIGUSR1,
            false,
            &form,
        );
        assert_eq!(
            gnu, "OK (t t nil nil)",
            "GNU 31.1 while-no-input + SIGUSR1 contract"
        );
        assert_eq!(
            neo, gnu,
            "Neomacs vs GNU 31.1 while-no-input + SIGUSR1 parity"
        );
    }
}

/// S1 oracle parity row: live mid-loop `SIGUSR2` (`EnterDebugger`-class signal
/// under default `debug-on-event = 'sigusr2`, GNU `src/keyboard.c:8495-8510`)
/// MUST arm the debugger and signal `quit` (eating the event — NEVER tripping
/// `throw-on-input` to return `t`!), matching attested GNU Emacs 31.1 with
/// exact `OK (t caught-quit t t)` on pure `--batch` (NO `noninteractive`
/// override) and `in_loop_dispatches >= 1 && in_loop_poll_hits >= 10`.
#[cfg(unix)]
#[test]
fn nmjit_oracle_while_no_input_sigusr2_arms_debugger_matching_gnu() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = format!(
        r##"(progn
  {NMJIT_ERA_PRELUDE}
  (let* ((listlen (make-byte-code 257
                    (apply #'unibyte-string '(192 1 58 131 14 0 84 1 65 178 2 130 1 0 135))
                    [0] 4))
         (c (list 1))
         (entered nil)
         (dbg-called nil)
         (before-disp 0)
         (before-polls 0))
    (setcdr c c)
    (funcall listlen (make-list 40000 'w))
    (funcall listlen (make-list 50 'x))
    (when (and (getenv "NEOVM_NMJIT_ERA") (fboundp 'neomacs-parallel-stats))
      (let ((st (funcall 'neomacs-parallel-stats)))
        (setq before-disp (or (plist-get st :nmjit-dispatches) 0)
              before-polls (or (plist-get st :nmjit-poll-hits) 0))))
    (let* ((debugger (lambda (&rest _args) (setq dbg-called t)))
           (res (condition-case nil
                    (while-no-input
                      (setq entered t)
                      (write-region "1" nil (getenv "NEOVM_WNI_READY") nil 'silent)
                      (funcall listlen c))
                  (quit 'caught-quit))))
      (when (and (getenv "NEOVM_NMJIT_ERA") (fboundp 'neomacs-parallel-stats))
        (let* ((st (funcall 'neomacs-parallel-stats))
               (after-disp (or (plist-get st :nmjit-dispatches) 0))
               (after-polls (or (plist-get st :nmjit-poll-hits) 0)))
          (with-temp-file (getenv "NEOVM_NMJIT_WITNESS")
            (insert (format "in_loop_dispatches=%s\nin_loop_poll_hits=%s\n"
                            (- after-disp before-disp)
                            (- after-polls before-polls))))))
      (princ (format "OK %S\n" (list entered res dbg-called debug-on-quit))))))"##
    );

    let neo_bin = std::path::PathBuf::from(common::neomacs_binary_path());
    let neo = run_live_signal_wni(
        "Neomacs(nmjit,SIGUSR2)",
        &neo_bin,
        &[
            ("NEOVM_THREADS", "green"),
            ("NEOVM_NMJIT_ERA", "1"),
            ("NEOVM_NMJIT_BG", "off"),
        ],
        libc::SIGUSR2,
        true,
        &form,
    );
    assert_eq!(neo, "OK (t caught-quit t t)");

    if common::oracle_mode_runs_live_gnu() {
        let gnu_bin = common::oracle_emacs_path();
        let gnu = run_live_signal_wni(
            "GNU Emacs 31.1(SIGUSR2)",
            &gnu_bin,
            &[],
            libc::SIGUSR2,
            false,
            &form,
        );
        assert_eq!(
            gnu, "OK (t caught-quit t t)",
            "GNU 31.1 while-no-input + SIGUSR2 debug-on-event contract"
        );
        assert_eq!(
            neo, gnu,
            "Neomacs vs GNU 31.1 while-no-input + SIGUSR2 parity"
        );
    }
}

#[test]
fn nmjit_oracle_byte_compiled_rem_closure_factory_matches_gnu() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_nmjit_oracle_row(
        r##"
(let ((lexical-binding t))
  (let* ((mk (byte-compile
              '(lambda (m)
                 (lambda (n)
                   (let ((acc 0) (i 0))
                     (while (< i n)
                       (setq acc (+ acc (% i m)))
                       (setq i (1+ i)))
                     acc)))))
         (c3 (funcall mk 3))
         (c7 (funcall mk 7))
         (cbad (funcall mk "oops")))
    ;; Warm shared closure prototype past Q6 hot_threshold (1000).
    (funcall c3 40000)
    (list (funcall c3 10)
          (funcall c7 10)
          (condition-case err (funcall cbad 10) (wrong-type-argument err)))))
"##,
        2,
        expect_test::expect![[r#""OK (9 24 (wrong-type-argument integer-or-marker-p \"oops\"))""#]],
    );
}

/// How many uncounted calls the background row may spend waiting for a
/// published leaf. The loop stops when `:nmjit-bg-completed` moves. This
/// cap is only the path where publication never happens.
const NMJIT_BG_PUBLISH_ATTEMPTS: u32 = 10_000;

/// Slice 3.2c background-default (`NEOVM_NMJIT_BG` unset -> `Background`)
/// oracle parity row. Neomacs waits, bounded, until `:nmjit-bg-completed`
/// increases (the background worker published a leaf), then runs the
/// measured 500 calls. The row still requires exact GNU 31.1 parity and
/// `:nmjit-dispatches >= 1`. Calls made while waiting are not added to
/// `total`. GNU has no `neomacs-parallel-stats`, so the wait does not run
/// there.
#[test]
fn nmjit_oracle_background_default_compiles_and_matches_gnu() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let dir = tempfile::tempdir().expect("nmjit bg oracle witness tempdir");
    let witness_path = dir
        .path()
        .join("witness.txt")
        .to_string_lossy()
        .into_owned();
    let arm: &[(&str, &str)] = &[
        ("NEOVM_THREADS", "green"),
        ("NEOVM_NMJIT_ERA", "1"),
        ("NEOVM_NMJIT_WITNESS", witness_path.as_str()),
    ];
    let form = format!(
        r##"
(let ((f (make-byte-code 257
           (apply #'unibyte-string '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135))
           [0 256] 6))
      (total 0)
      (k 0)
      (published 0))
  ;; Record publications before the warm call. A leaf that finishes during
  ;; that call counts. Further calls wait for the counter to move and are
  ;; not added to `total`, so the measured loop stays GNU's 500 calls.
  (when (and (getenv "NEOVM_NMJIT_ERA")
             (fboundp 'neomacs-parallel-stats))
    (setq published (or (plist-get (funcall 'neomacs-parallel-stats) :nmjit-bg-completed) 0)))
  (funcall f 40000)
  (when (and (getenv "NEOVM_NMJIT_ERA")
             (fboundp 'neomacs-parallel-stats))
    (let ((n 0))
      (while (and (< n {NMJIT_BG_PUBLISH_ATTEMPTS})
                  (<= (or (plist-get (funcall 'neomacs-parallel-stats) :nmjit-bg-completed) 0)
                      published))
        (funcall f 2000)
        (setq n (1+ n)))
      (when (<= (or (plist-get (funcall 'neomacs-parallel-stats) :nmjit-bg-completed) 0)
                published)
        (error "nmjit background compile was not published"))))
  (while (< k 500)
    (setq total (+ total (funcall f 2000)))
    (setq k (1+ k)))
  (list total (funcall f 1000) (funcall f 3.5)))
"##
    );
    let wrapped = format!("(progn {NMJIT_ERA_PRELUDE} (prog1 {form} {NMJIT_WITNESS_EPILOGUE}))");
    common::assert_oracle_parity_under_envs_expect(
        &wrapped,
        &[arm],
        expect_test::expect![[r#""OK (125004000 124716 6)""#]],
    );
    if std::env::var("NEOVM_ORACLE_MODE").as_deref() == Ok("refresh") {
        return;
    }
    let witness = std::fs::read_to_string(&witness_path).unwrap_or_else(|err| {
        panic!("nmjit bg oracle arm left no witness at {witness_path} ({err})")
    });
    let dispatches: u64 = witness
        .lines()
        .find_map(|line| line.strip_prefix("nmjit_dispatches="))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or_else(|| panic!("malformed nmjit bg witness: {witness:?}"));
    assert!(
        dispatches >= 1,
        "expected default NEOVM_NMJIT_BG=on open-era arm to publish and execute >= 1 nmjit dispatch, got {dispatches} (witness={witness:?})"
    );
}

fn assert_nmjit_osr_oracle_row(form: &str, min_osr_transfers: u64, expected: expect_test::Expect) {
    let dir = tempfile::tempdir().expect("nmjit osr oracle witness tempdir");
    let witness_path = dir
        .path()
        .join("osr-witness.txt")
        .to_string_lossy()
        .into_owned();
    let arm: &[(&str, &str)] = &[
        ("NEOVM_THREADS", "green"),
        ("NEOVM_NMJIT_ERA", "1"),
        ("NEOVM_NMJIT_BG", "off"),
        ("NEOVM_NMJIT_WITNESS", witness_path.as_str()),
    ];
    let wrapped = format!(
        r#"(progn
             {NMJIT_ERA_PRELUDE}
             (let ((s33-osr-before
                     (if (and (getenv "NEOVM_NMJIT_ERA")
                              (fboundp 'neomacs-parallel-stats))
                         (or (plist-get (funcall 'neomacs-parallel-stats) :nmjit-osr-transfers) 0)
                       0)))
               (prog1
                   {form}
                 (when (and (getenv "NEOVM_NMJIT_ERA")
                            (fboundp 'neomacs-parallel-stats))
                   (let* ((path (getenv "NEOVM_NMJIT_WITNESS"))
                          (after (or (plist-get (funcall 'neomacs-parallel-stats) :nmjit-osr-transfers) 0))
                          (delta (- after s33-osr-before)))
                     (when path
                       (with-temp-file path
                         (insert (format "nmjit_osr_delta=%s\n" delta)))))))))"#
    );

    common::assert_oracle_parity_under_envs_expect(&wrapped, &[arm], expected);

    if std::env::var("NEOVM_ORACLE_MODE").as_deref() == Ok("refresh") {
        return;
    }

    let witness = std::fs::read_to_string(&witness_path).unwrap_or_else(|err| {
        panic!("nmjit osr oracle arm left no witness at {witness_path} ({err})")
    });
    let delta: u64 = witness
        .lines()
        .find_map(|line| line.strip_prefix("nmjit_osr_delta="))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or_else(|| panic!("malformed nmjit osr witness: {witness:?}"));
    assert!(
        delta >= min_osr_transfers,
        "expected Neomacs open-era arm to execute >= {min_osr_transfers} nmjit OSR transfers around form, got {delta} (witness={witness:?})"
    );
}

/// Slice 3.3b oracle parity row: single-call top-level compiled `while` loop
/// (`r1-hot-loop` body) transfers mid-loop into `nmjit` OSR on Main and matches
/// GNU Emacs 31.1 exactly.
#[test]
fn nmjit_oracle_osr_single_call_hot_loop() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_nmjit_osr_oracle_row(
        r##"
(let ((f (make-byte-code 257
           (apply #'unibyte-string '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135))
           [0 256] 6)))
  ;; Single invocation: never reaches call-entry heat threshold, MUST tier up via Main OSR.
  (funcall f 50000))
"##,
        1,
        expect_test::expect![[r#""OK 6367960""#]],
    );
}

/// Slice 3.3b oracle parity row: OSR-entered loop with per-iteration `aset`
/// side effects deopts mid-loop on a float element at i=40000 (past 32k OSR
/// threshold) and resumes via frame-ful `DeoptAt` with exact-once side-effect
/// count matching GNU 31.1.
#[test]
fn nmjit_oracle_osr_mid_loop_side_effect_deopt() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_nmjit_osr_oracle_row(
        r##"
(let ((v (make-vector 50000 1))
      (counter (make-vector 1 0))
      (f (make-byte-code 771
           (apply #'unibyte-string '(192 137 1 3 87 131 30 0 3 192 5 192 72 84 73 136 137 5 3 72 92 178 1 1 84 178 2 130 2 0 135))
           [0] 9)))
  (aset v 40000 1.5)
  (let ((acc (funcall f v counter 50000)))
    (list (aref counter 0) acc)))
"##,
        1,
        expect_test::expect![[r#""OK (50000 50000.5)""#]],
    );
}

/// Slice 3.3b oracle parity row: mid-OSR `(signal 'arith-error nil)` at i=40000
/// propagates directly to an enclosing caller `condition-case` with exact prior
/// `aset` side-effect count matching GNU 31.1.
#[test]
fn nmjit_oracle_osr_mid_loop_error_signal_caught() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_nmjit_osr_oracle_row(
        r##"
(let ((counter (make-vector 1 0))
      (f (make-byte-code 514
           (apply #'unibyte-string '(192 137 1 4 87 131 41 0 2 192 4 192 72 84 73 136 1 193 85 131 27 0 194 195 196 34 136 137 2 197 166 92 178 1 1 84 178 2 130 2 0 135))
           [0 40000 signal arith-error nil 7] 8)))
  (condition-case err
      (funcall f 50000 counter)
    (arith-error (list 'caught (car err) (aref counter 0)))))
"##,
        1,
        expect_test::expect![[r#""OK (caught arith-error 40001)""#]],
    );
}

/// INTERPRETER step (3) S3b, lead #19515 condition 6: a parallel owner's
/// compiled-loop call at the `max-lisp-eval-depth` ceiling signals exactly as
/// GNU does. Each owner warms `s3d-loop` past the hot threshold (1100 calls),
/// then recurses K frames and calls `s3d-loop` at the bottom. GNU's
/// transition is between K = 116 (161) and K = 117, where the `s3d-loop` call
/// itself is the frame that crosses the limit (`s3d-rec 0` sits at the depth
/// K = 116's `s3d-loop` reached), so a native call that skipped the depth
/// check would return 162 there. On Neomacs the owners run on the serial
/// VM's owner mode (the one owner engine) with the era's nmjit, and the
/// witness proves the warm calls ran natively. A thread's own error is
/// `thread-last-error`, not re-signalled by `thread-join` (GNU thread.c).
#[test]
fn nmjit_oracle_serial_owner_call_at_the_depth_ceiling_signals_like_gnu() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_nmjit_oracle_row(
        r##"
(progn
  (require 'bytecomp)
  (defun s3d-loop (n) (let ((acc 0) (i 0)) (while (< i n) (setq acc (+ acc (% i 256)) i (1+ i))) acc))
  (defun s3d-warm (m) (let ((i 0)) (while (< i m) (s3d-loop 10) (setq i (1+ i))) m))
  (defun s3d-rec (k) (if (= k 0) (s3d-loop 10) (1+ (s3d-rec (1- k)))))
  (defun s3d-probe (k) (s3d-warm 1100) (s3d-rec k))
  (byte-compile 's3d-loop) (byte-compile 's3d-warm) (byte-compile 's3d-rec) (byte-compile 's3d-probe)
  (let ((saved max-lisp-eval-depth) out)
    (setq max-lisp-eval-depth 120)
    (setq out
          (mapcar (lambda (k)
                    (let ((th (funcall (if (fboundp 'neomacs-make-parallel-thread)
                                           #'neomacs-make-parallel-thread #'make-thread)
                                       (byte-compile `(lambda () (s3d-probe ,k)))
                                       "s3d")))
                      (list k (thread-join th) (thread-last-error t))))
                  '(115 116 117 118)))
    (setq max-lisp-eval-depth saved)
    out))
"##,
        1,
        expect_test::expect![[
            r#""OK ((115 160 nil) (116 161 nil) (117 nil (error \"Lisp nesting exceeds ‘max-lisp-eval-depth’\")) (118 nil (error \"Lisp nesting exceeds ‘max-lisp-eval-depth’\")))""#
        ]],
    );
}
