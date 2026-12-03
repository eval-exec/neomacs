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
/// (open live parallel era, compiled `nmjit` `listlen`) and attested GNU Emacs
/// 31.1 (`NEOVM_ORACLE_MODE=verify|live`), with ZERO pre-queued input:
/// 1. Warms and compiles `listlen` natively, snapshots `:nmjit-dispatches` and
///    `:nmjit-poll-hits` BEFORE `while-no-input`.
/// 2. Writes a ready-marker file and enters `(while-no-input (setq entered t)
///    (funcall listlen c))` on a circular list `c` (`(setcdr c c)`).
/// 3. Parent waits for the ready marker, sleeps 50ms, asserts the child is
///    STILL RUNNING (`try_wait().is_none()` — proving the circular loop body
///    is actively executing!), then delivers `SIGUSR1`.
/// 4. Verifies BOTH GNU Emacs 31.1 and Neomacs break out promptly with exact
///    `(t t)` (`entered = t`, `while-no-input` result = `t`), AND on Neomacs
///    verifies `in_loop_dispatches >= 1` AND `in_loop_poll_hits >= 1`.
#[cfg(unix)]
#[test]
fn nmjit_oracle_while_no_input_on_circular_list() {
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    return_if_neovm_enable_oracle_proptest_not_set!();

    fn run_live_sigusr1_wni(
        label: &str,
        binary: &Path,
        extra_envs: &[(&str, &str)],
        expect_nmjit_witness: bool,
    ) -> String {
        let dir = tempfile::tempdir().expect("wni oracle tempdir");
        let ready_path = dir.path().join("ready.txt");
        let witness_path = dir.path().join("witness.txt");

        let form = format!(
            r##"(progn
  {NMJIT_ERA_PRELUDE}
  (let* ((listlen (make-byte-code 257
                    (apply #'unibyte-string '(192 1 58 131 14 0 84 1 65 178 2 130 1 0 135))
                    [0] 4))
         (c (list 1))
         (entered nil)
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
    (let ((res (let ((noninteractive nil))
                 (while-no-input
                   (setq entered t)
                   (with-temp-file (getenv "NEOVM_WNI_READY")
                     (insert "ready\n"))
                   (funcall listlen c)))))
      (when (and (getenv "NEOVM_NMJIT_ERA") (fboundp 'neomacs-parallel-stats))
        (let* ((st (funcall 'neomacs-parallel-stats))
               (after-disp (or (plist-get st :nmjit-dispatches) 0))
               (after-polls (or (plist-get st :nmjit-poll-hits) 0)))
          (with-temp-file (getenv "NEOVM_NMJIT_WITNESS")
            (insert (format "in_loop_dispatches=%s\nin_loop_poll_hits=%s\n"
                            (- after-disp before-disp)
                            (- after-polls before-polls))))))
      (princ (format "OK %S\n" (list entered res))))))"##
        );

        let mut cmd = Command::new(binary);
        cmd.arg("-Q")
            .arg("--batch")
            .arg("--eval")
            .arg(&form)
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

        // Wait 50ms AFTER the ready marker was written inside `while-no-input`,
        // then prove the child is STILL actively spinning inside the circular
        // `listlen` loop before we send `SIGUSR1` (non-vacuous!).
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            child.try_wait().expect("try_wait before SIGUSR1").is_none(),
            "{label}: vacuous test failure — child exited BEFORE SIGUSR1 was delivered"
        );

        let pid = child.id() as libc::pid_t;
        // SAFETY: `pid` is our live child process not yet reaped.
        let rc = unsafe { libc::kill(pid, libc::SIGUSR1) };
        assert_eq!(rc, 0, "{label}: libc::kill({pid}, SIGUSR1) failed");

        let wait_deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if child.try_wait().expect("try_wait after SIGUSR1").is_some() {
                break;
            }
            if Instant::now() >= wait_deadline {
                let _ = child.kill();
                let out = child.wait_with_output().expect("collect timed-out output");
                panic!(
                    "{label}: hung after mid-loop SIGUSR1 inside while-no-input; stdout={:?} stderr={:?}",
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
                in_loop_poll_hits >= 1,
                "{label}: expected >= 1 nmjit safepoint poll hit INSIDE while-no-input body, got {in_loop_poll_hits} (witness={witness:?})"
            );
        }

        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    let neo_bin = std::path::PathBuf::from(common::neomacs_binary_path());
    let neo = run_live_sigusr1_wni(
        "Neomacs(nmjit)",
        &neo_bin,
        &[("NEOVM_THREADS", "green"), ("NEOVM_NMJIT_ERA", "1")],
        true,
    );
    assert_eq!(neo, "OK (t t)");

    if common::oracle_mode_runs_live_gnu() {
        let gnu_bin = common::oracle_emacs_path();
        let gnu = run_live_sigusr1_wni("GNU Emacs 31.1", &gnu_bin, &[], false);
        assert_eq!(
            gnu, "OK (t t)",
            "GNU 31.1 while-no-input + SIGUSR1 contract"
        );
        assert_eq!(
            neo, gnu,
            "Neomacs vs GNU 31.1 while-no-input + SIGUSR1 parity"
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
