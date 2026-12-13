#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use neovm_eval::emacs_core::eval::Context;
use std::time::{Duration, Instant};

fn assert_full_timeout(context: &mut Context, form: &str) {
    context
        .eval_str("(setq noninteractive t timer-list nil timer-idle-list nil)")
        .expect("batch mode with no timers");
    let expression = context
        .eval_str(&format!("'{form}"))
        .expect("read wait form");
    let start = Instant::now();
    context.eval_form(expression).expect("timed wait");
    let elapsed = start.elapsed();
    assert!(
        elapsed >= Duration::from_millis(50),
        "{form} returned early after {elapsed:?}"
    );
}

#[test]
fn accept_process_output_never_returns_before_50ms() {
    assert_full_timeout(
        &mut crate::emacs_core::eval_hook_installers::new_context(),
        "(accept-process-output nil 0.05)",
    );
}

#[test]
fn sleep_for_never_returns_before_50ms() {
    assert_full_timeout(
        &mut crate::emacs_core::eval_hook_installers::new_context(),
        "(sleep-for 0.05)",
    );
}

#[test]
fn sit_for_in_batch_never_returns_before_50ms() {
    // Exercise GNU's actual batch sit-for definition (which calls sleep-for).
    let mut context = super::gnu_subr_sit_for_eval();
    assert_full_timeout(&mut context, "(sit-for 0.05)");
}

#[test]
fn sleep_for_fine_elapsed_matches_gnu() {
    let test_spawn =
        crate::test_utils::CanonicalTestSpawn::new("sleep_for_fine_elapsed_matches_gnu");
    const FORM: &str = "(let ((t0 (float-time))) (sleep-for 0.05) (>= (- (float-time) t0) 0.05))";
    let fixture = crate::test_utils::workspace_root().join(
        "crates/neovm-core/src/emacs_core/tests/moved_system/emacs_core/system/timer/tests/fixtures/sleep_fine_elapsed.txt",
    );
    if std::env::var("UPDATE_EXPECT").as_deref() == Ok("1") {
        let output = test_spawn
            .gnu_probe_command()
            .args(["--quick", "--batch", "--eval", &format!("(prin1 {FORM})")])
            .output()
            .expect("run GNU reference inside the campaign sandbox");
        assert!(output.status.success(), "{output:?}");
        std::fs::write(&fixture, &output.stdout).expect("save GNU expectation");
    }
    let expected = std::fs::read_to_string(fixture).expect("refresh from GNU with UPDATE_EXPECT=1");
    let mut context = crate::emacs_core::eval_hook_installers::new_context();
    let result = context.eval_str(FORM).expect("measure sleep-for");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&result),
        expected
    );
}

fn green_timed_wait_context(sit_for: bool) -> Context {
    #[cfg(feature = "jit")]
    neovm_eval::emacs_core::jit::force_jit_off_for_test(true);
    let mut context = crate::emacs_core::eval_hook_installers::new_context();
    context.set_green_threading_mode_at_construction_for_test();
    if sit_for {
        let source =
            std::fs::read_to_string(crate::test_utils::workspace_root().join("lisp/subr.el"))
                .expect("read GNU subr.el");
        super::install_bare_elisp_shims(&mut context);
        context.set_lexical_binding(true);
        super::eval_first_form_after_marker(
            &mut context,
            &source,
            "(defun sit-for (seconds &optional nodisp)",
        );
    }
    context
}

fn assert_green_full_timeout(form: &str, sit_for: bool) {
    let mut context = green_timed_wait_context(sit_for);
    context
        .eval_str(
            "(progn
           (setq noninteractive t timer-list nil timer-idle-list nil g3f-clock-stop nil)
           (setq g3f-clock-peer
             (make-thread (lambda ()
               (while (null g3f-clock-stop) (thread-yield)))))
           (thread-yield))",
        )
        .expect("start a peer that remains runnable for the timed wait");
    let expression = context
        .eval_str(&format!("'{form}"))
        .expect("read timed wait");
    let start = Instant::now();
    context
        .eval_form(expression)
        .expect("wait while the peer runs");
    let elapsed = start.elapsed();
    context
        .eval_str("(progn (setq g3f-clock-stop t) (thread-join g3f-clock-peer))")
        .expect("join the yielding peer");
    assert!(
        elapsed >= Duration::from_millis(50),
        "Green {form} returned early after {elapsed:?}"
    );
}

#[test]
fn green_accept_process_output_never_returns_before_50ms_with_a_runnable_peer() {
    assert_green_full_timeout("(accept-process-output nil 0.05)", false);
}

#[test]
fn green_sleep_for_never_returns_before_50ms_with_a_runnable_peer() {
    assert_green_full_timeout("(sleep-for 0.05)", false);
}

#[test]
fn green_sit_for_in_batch_never_returns_before_50ms_with_a_runnable_peer() {
    assert_green_full_timeout("(sit-for 0.05)", true);
}

struct Row8NoopDisplayHost;

impl neovm_eval::emacs_core::eval::DisplayHost for Row8NoopDisplayHost {
    fn realize_gui_frame(
        &mut self,
        _request: neovm_eval::emacs_core::eval::GuiFrameHostRequest,
    ) -> Result<(), String> {
        Ok(())
    }
    fn resize_gui_frame(
        &mut self,
        _request: neovm_eval::emacs_core::eval::GuiFrameHostRequest,
    ) -> Result<(), String> {
        Ok(())
    }
}

fn subr_row8_main_job_record_order(
    ctx: &mut Context,
    arg: neovm_value::value::Value,
) -> neovm_value::error::EvalResult {
    let tag = arg.as_utf8_str().expect("string tag").to_owned();
    neovm_eval::emacs_core::eval::main_job::run_test_record_order_job(ctx, tag)?;
    Ok(neovm_value::value::Value::T)
}

struct Row8Watchdog(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Row8Watchdog {
    fn arm(row: &'static str) -> Self {
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&done);
        std::thread::spawn(move || {
            for _ in 0..300 {
                std::thread::sleep(Duration::from_millis(100));
                if flag.load(std::sync::atomic::Ordering::Acquire) {
                    return;
                }
            }
            eprintln!("{row}: no progress in 30 s (deadlock)");
            std::process::exit(3);
        });
        Self(done)
    }
}

impl Drop for Row8Watchdog {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }
}

/// S3b.3 §4 Row 8 (F10 — state-ordered, zero wall-clock timer race): a worker
/// submits a `MainJob` while main is inside `sleep-for` (`MainNative` wait),
/// and ONLY AFTER the `MainJob` returns does the worker arm an already-due
/// timer in `timer-list`, so both the `MainJob` and the due timer run in
/// deterministic order during the same `sleep-for` without any wall-clock
/// deadline race.
#[test]
fn s3b3_row8_main_job_and_due_main_timer_both_run_in_order() {
    let _watchdog = Row8Watchdog::arm("S3b.3 Row 8 timer + MainJob ordering");
    let mut context = green_timed_wait_context(false);
    context.register_subr(neovm_eval::emacs_core::subr::world_subr!(
        neovm_eval::emacs_core::subr::SubrSpec::fixed1(
            "row8-main-job-record-order",
            subr_row8_main_job_record_order,
            neovm_eval::emacs_core::subr::FixedMin1::One,
        )
    ));
    context.set_display_host(Box::new(Row8NoopDisplayHost));

    let result = context
        .eval_str(
            "(progn
               (defvar neovm--main-job-order nil)
               (setq neovm--main-job-order nil
                     timer-list nil
                     timer-idle-list nil)
               (fset 'timer-event-handler
                     (lambda (tm)
                       (setq timer-list (delq tm timer-list))
                       (funcall (aref tm 5))))
               (fset 'row8-timer-cb
                     (lambda ()
                       (setq neovm--main-job-order
                             (cons \"timer\" neovm--main-job-order))))
               (let ((w (make-thread
                         (lambda ()
                           (row8-main-job-record-order \"job\")
                           ;; Arm an already-due timer (epoch 0) strictly AFTER
                           ;; the MainJob completes so ordering is state-driven,
                           ;; never dependent on wall-clock timing (F10).
                           (setq timer-list
                                 (list (vector nil 0 0 0 nil 'row8-timer-cb nil nil 0 nil)))
                           t))))
                 (sleep-for 0.05)
                 (let ((during-sleep (nreverse (copy-sequence neovm--main-job-order))))
                   (list (thread-join w) during-sleep))))",
        )
        .expect("Row 8 ordering evaluation");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&result),
        "(t (\"job\" \"timer\"))"
    );
}

/// D6 / Row 8 companion: pins `MainNative` wait (`NativeRelease::Transferred`
/// -> `reacquire_main_wait` -> `MainNativeHandoff::reacquire` capturing
/// `Wake::MainJob`): main enters an actual `sleep-for` native wait while a
/// runnable worker receives the Baton and submits a `MainJob` while main is
/// `NativeReleased`, proving the captured `MainJob` runs DURING `sleep-for`
/// (verified BEFORE `thread-join`) without deadlock.
#[test]
fn s3b3_n5_main_job_captured_during_main_native_wait_runs_after_reacquire() {
    let _watchdog = Row8Watchdog::arm("S3b.3 N5 MainNative wait capture");
    let mut context = green_timed_wait_context(false);
    context.register_subr(neovm_eval::emacs_core::subr::world_subr!(
        neovm_eval::emacs_core::subr::SubrSpec::fixed1(
            "row8-main-job-record-order",
            subr_row8_main_job_record_order,
            neovm_eval::emacs_core::subr::FixedMin1::One,
        )
    ));
    context.set_display_host(Box::new(Row8NoopDisplayHost));

    context
        .eval_str(
            "(progn
               (defvar neovm--main-job-order nil)
               (defvar neovm--s3b3-n5-worker nil)
               (setq neovm--main-job-order nil
                     neovm--s3b3-n5-worker
                     (make-thread
                      (lambda ()
                        ;; Main enters `sleep-for` first and transfers the
                        ;; Baton to this worker while main is NativeReleased.
                        (row8-main-job-record-order \"captured-during-main-native\")))))",
        )
        .expect("spawn Row N5 worker");

    // Under heavy host contention (e.g. a 3-vCPU CI runner), a single 50ms
    // `sleep-for` can elapse before `BlockingNativeWait::execute` reaches
    // `handoff.release()` (exiting at the pre-release deadline checks with
    // zero `MainNative` events). Retry `sleep-for` ONLY while no `MainNative`
    // wait has actually executed; break on the very first `Reacquired` event
    // and immediately inspect `neovm--main-job-order` BEFORE `thread-join` so
    // any lost or deferred `MainJob` still fails deterministically.
    let mut events = Vec::new();
    for _ in 0..40 {
        context
            .eval_str("(sleep-for 0.05)")
            .expect("MainNative wait sleep-for");
        events = neovm_eval::test_support::authority::main_native_wait_events_for_test(&context);
        if events.contains(&neovm_eval::test_support::authority::ObservedMainNativeWait::Reacquired)
        {
            break;
        }
    }
    assert!(
        events.contains(&neovm_eval::test_support::authority::ObservedMainNativeWait::Reacquired),
        "Row N5 must actually exercise MainNative wait + reacquire_main_wait, saw: {events:?}"
    );

    let result = context
        .eval_str(
            "(let ((before-join (copy-sequence neovm--main-job-order)))
               ;; Read order BEFORE `thread-join` so this discriminates
               ;; capture-during-sleep-for from run-at-join (D6).
               (list (thread-join neovm--s3b3-n5-worker) before-join))",
        )
        .expect("MainNative wait MainJob capture");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&result),
        "(t (\"captured-during-main-native\"))",
        "MainJob captured during MainNative wait did not run before thread-join (events={events:?})"
    );
}
