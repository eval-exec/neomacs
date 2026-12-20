//! C4b-redisplay R4 on top of the GNU retry loop (`redisplay_internal`
//! `retry:`, xdisp.c:17417-18177): a Busy or Aborted frontend pass ends the
//! call with no retry and no record; the legacy reader records the painted
//! state once per call; garbaged frames are consumed by the owner holding the
//! World redisplay marker.

use crate::emacs_core::eval::*;
use crate::emacs_core::print::print_value;
use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};
use crate::window::DisplayFrameManagerExt;
use neovm_value::value::Value;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

/// A Green World with one GUI-like frame and a `pre-redisplay-function` that
/// records `(thread-tag . windows-arg)`; REGISTER runs before Green starts.
fn fixture(register: impl FnOnce(&mut Context)) -> Context {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_green_context();
    let buffer = eval
        .buffer_manager()
        .current_buffer_id()
        .expect("current buffer");
    eval.frame_manager_mut()
        .create_frame("r4-retry", 80 * 8, 24 * 16, buffer);
    register(&mut eval);
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut eval)
        .expect("start the Green runtime");
    eval.eval_str(
        "(progn (defvar r4-pre nil) (setq r4-pre nil) \
                (setq pre-redisplay-function \
                      (lambda (_w) \
                        (setq r4-pre (cons (if (eq (current-thread) main-thread) 'main 'worker) \
                                           r4-pre)))))",
    )
    .expect("recording hook");
    eval
}

fn accept_selected_frame(eval: &mut Context) {
    if let Some((frame_id, windows)) = eval.frame_manager().selected_frame().map(|f| {
        let mut ws = f.window_list();
        if let Some(m) = f.minibuffer_window {
            ws.push(m);
        }
        (f.id, ws)
    }) {
        for &w in &windows {
            eval.note_chrome_generated(w);
        }
        eval.note_gnu_frame_display_accepted(frame_id, windows);
    }
}

fn selected_frame_id(eval: &Context) -> crate::window::FrameId {
    eval.frame_manager().selected_frame().expect("frame").id
}

/// Row 1: a retry pass that hits Busy ends the call: no further retry, no
/// signature, so the next NON-forced redisplay still paints.
#[test]
fn a_retry_pass_that_hits_busy_ends_the_call_unrecorded() {
    let mut eval = fixture(|_| ());
    let frame = selected_frame_id(&eval);
    let passes = Rc::new(Cell::new(0usize));
    let counted = passes.clone();
    eval.install_frontend_redisplay(move |eval| {
        let n = counted.get() + 1;
        counted.set(n);
        match n {
            // Pass 1 garbages its frame: GNU retries (xdisp.c:17971).
            1 => {
                eval.set_frame_garbaged(frame);
                RedisplayOutcome::Painted
            }
            // The retry finds the display held elsewhere, and the frame
            // is garbaged again: without the Busy stop the loop would
            // spin into another pass against a busy display.
            2 => {
                eval.set_frame_garbaged(frame);
                RedisplayOutcome::Busy
            }
            _ => {
                accept_selected_frame(eval);
                RedisplayOutcome::Painted
            }
        }
    });
    eval.eval_str("(redisplay t)").expect("redisplay");
    assert_eq!(passes.get(), 2, "Busy ends the loop, no third pass");
    eval.eval_str("(redisplay)").expect("non-forced redisplay");
    assert_eq!(
        passes.get(),
        3,
        "nothing was recorded, so the frame is still owed"
    );
}

/// Row 2: the painted state is recorded once per call, by the pass
/// that ends the loop. Pass 1 paints and an end-of-pass retry follows (the
/// selected window changed after `prepare_menu_bars`, xdisp.c:18174-18177);
/// the retry is Busy. Recording per pass would have stored pass 1's state and
/// the next non-forced redisplay would skip a frame that was never finished.
#[test]
fn a_painted_pass_followed_by_a_busy_retry_records_nothing() {
    let mut eval = fixture(|_| ());
    let other = eval
        .eval_str(
            "(let* ((old (selected-window)) (size (/ (window-pixel-height old) 2))) \
               (set-window-new-pixel old (- (window-pixel-height old) size)) \
               (split-window-internal old size nil nil))",
        )
        .expect("split");
    let other =
        neovm_edit::emacs_core::display_metrics::WindowId(other.as_window_id().expect("window id"));
    let passes = Rc::new(Cell::new(0usize));
    let counted = passes.clone();
    eval.install_frontend_redisplay(move |eval| {
        let n = counted.get() + 1;
        counted.set(n);
        match n {
            1 => {
                accept_selected_frame(eval);
                if let Some(frame) = eval.frame_manager_mut().selected_frame_mut() {
                    let _ = frame.select_window(other);
                }
                RedisplayOutcome::Painted
            }
            2 => RedisplayOutcome::Busy,
            _ => {
                accept_selected_frame(eval);
                RedisplayOutcome::Painted
            }
        }
    });
    eval.eval_str("(redisplay t)").expect("redisplay");
    assert_eq!(
        passes.get(),
        2,
        "pass 1 painted, the end-of-pass retry was Busy"
    );
    eval.eval_str("(redisplay)").expect("non-forced redisplay");
    assert_eq!(
        passes.get(),
        3,
        "no per-pass record: the frame is still owed"
    );
}

static GARBAGE_FRAME: AtomicU64 = AtomicU64::new(0);

fn garbage_selected_frame(
    eval: &mut Context,
    _args: &[Value],
) -> crate::emacs_core::error::EvalResult {
    eval.set_frame_garbaged(crate::window::FrameId(GARBAGE_FRAME.load(Ordering::SeqCst)));
    Ok(Value::T)
}

/// Row 3: a worker garbages the frame while main's redisplay is parked in its
/// `pre-redisplay-function`. The worker's own `(redisplay t)` returns at the
/// World marker (no hook), and main's call, which holds the marker, consumes
/// the garbaged flag with a retry pass and repaints.
#[test]
fn a_frame_garbaged_by_a_worker_mid_call_is_consumed_by_the_marker_holder() {
    let mut eval = fixture(|eval| {
        eval.register_subr(SubrSpec::new(
            "r4-garbage-frame",
            NativeFn::ContextSlice(garbage_selected_frame),
            SubrArity::new(0, Some(0)),
        ));
    });
    GARBAGE_FRAME.store(selected_frame_id(&eval).0, Ordering::SeqCst);
    let passes = Rc::new(Cell::new(0usize));
    let counted = passes.clone();
    eval.install_frontend_redisplay(move |eval| {
        counted.set(counted.get() + 1);
        accept_selected_frame(eval);
        RedisplayOutcome::Painted
    });
    eval.eval_str(
        "(progn (defvar r4-done nil) (setq r4-done nil) \
                (setq pre-redisplay-function \
                      (lambda (_w) \
                        (setq r4-pre (cons (if (eq (current-thread) main-thread) 'main 'worker) r4-pre)) \
                        (if (and (eq (current-thread) main-thread) (null r4-done)) \
                            (progn (setq r4-done t) \
                                   (thread-join (make-thread (lambda () \
                                                               (r4-garbage-frame) \
                                                               (redisplay t)))))))))",
    )
    .expect("hook");
    eval.eval_str("(redisplay t)").expect("redisplay");
    let pre = eval.eval_str("(reverse r4-pre)").expect("pre log");
    assert_eq!(
        print_value(&pre),
        "(main main)",
        "the worker's redisplay ran no hook; main's call retried once"
    );
    assert_eq!(
        passes.get(),
        2,
        "main painted, saw the garbaged frame, retried"
    );
    let frame = selected_frame_id(&eval);
    assert!(
        !eval.frame_manager().get(frame).expect("frame").garbaged,
        "the marker holder consumed the garbaged flag"
    );
}

/// Row 5 (legacy, the converse of row 2): a call with one end-of-pass retry
/// where BOTH passes paint writes the displayed-state signature exactly once.
/// The counter is the neovm-eval test-support write count (no stub: this row
/// fails to compile if the feature is off).
#[test]
fn a_painted_pass_and_a_painted_retry_record_the_signature_exactly_once() {
    let mut eval = fixture(|_| ());
    // Wiring check: a plain painted redisplay counts one write.
    eval.install_frontend_redisplay(|eval| {
        accept_selected_frame(eval);
        RedisplayOutcome::Painted
    });
    reset_redisplay_signature_writes_for_test();
    eval.eval_str("(redisplay t)").expect("plain redisplay");
    assert_eq!(
        redisplay_signature_writes_for_test(),
        1,
        "the counter is wired"
    );

    let other = eval
        .eval_str(
            "(let* ((old (selected-window)) (size (/ (window-pixel-height old) 2))) \
               (set-window-new-pixel old (- (window-pixel-height old) size)) \
               (split-window-internal old size nil nil))",
        )
        .expect("split");
    let other =
        neovm_edit::emacs_core::display_metrics::WindowId(other.as_window_id().expect("window id"));
    let passes = Rc::new(Cell::new(0usize));
    let counted = passes.clone();
    eval.install_frontend_redisplay(move |eval| {
        let n = counted.get() + 1;
        counted.set(n);
        accept_selected_frame(eval);
        if n == 1
            && let Some(frame) = eval.frame_manager_mut().selected_frame_mut()
        {
            // The selected window changes after prepare_menu_bars: GNU's
            // end-of-pass retry (xdisp.c:18174-18177).
            let _ = frame.select_window(other);
        }
        RedisplayOutcome::Painted
    });
    reset_redisplay_signature_writes_for_test();
    eval.eval_str("(redisplay t)")
        .expect("redisplay with one retry");
    assert_eq!(passes.get(), 2, "one end-of-pass retry");
    assert_eq!(
        redisplay_signature_writes_for_test(),
        1,
        "two painted passes, one signature write per call"
    );
}

/// Issue #1057 (GNU `recursive_edit_1` keyboard.c:739, `dsafe__call`
/// xdisp.c:3085-3142):
/// 1. An un-released nested `(redisplay t)` inside a frontend pass returns
///    early with zero hooks, zero paints, and zero signature writes.
/// 2. Once `recursive_edit_1` or `call_debugger` releases the World redisplay
///    marker (`release_world_redisplay_marker`), a same-owner nested
///    `(redisplay t)` runs its hooks, paints through the re-entrant frontend
///    callback, and records its signature, matching GNU Emacs 31.1.
#[test]
fn a_nested_redisplay_inside_a_frontend_pass_matches_main_in_a_single_owner_session() {
    let mut eval = fixture(|_| ());
    let paints = Rc::new(Cell::new(0usize));
    let unreleased_nested = Rc::new(Cell::new(None::<(usize, u64, usize)>));
    let released_nested = Rc::new(Cell::new(None::<(usize, u64, usize)>));
    let (painted, obs_unreleased, obs_released) = (
        paints.clone(),
        unreleased_nested.clone(),
        released_nested.clone(),
    );
    eval.install_frontend_redisplay(move |eval| {
        painted.set(painted.get() + 1);
        if obs_unreleased.get().is_none() {
            // 1. Without releasing the marker, nested redisplay is a no-op.
            let pre_before = eval
                .eval_str("(length r4-pre)")
                .ok()
                .and_then(|v| v.as_fixnum())
                .unwrap_or(0) as usize;
            let paints_before = painted.get();
            reset_redisplay_signature_writes_for_test();
            eval.eval_str("(redisplay t)").expect("unreleased nested");
            let pre_after = eval
                .eval_str("(length r4-pre)")
                .ok()
                .and_then(|v| v.as_fixnum())
                .unwrap_or(0) as usize;
            obs_unreleased.set(Some((
                pre_after - pre_before,
                redisplay_signature_writes_for_test(),
                painted.get() - paints_before,
            )));

            // 2. After recursive_edit_1 / call_debugger releases the marker,
            //    a same-owner nested redisplay paints cleanly.
            eval.release_world_redisplay_marker();
            let pre_before = eval
                .eval_str("(length r4-pre)")
                .ok()
                .and_then(|v| v.as_fixnum())
                .unwrap_or(0) as usize;
            let paints_before = painted.get();
            reset_redisplay_signature_writes_for_test();
            eval.eval_str("(redisplay t)").expect("released nested");
            let pre_after = eval
                .eval_str("(length r4-pre)")
                .ok()
                .and_then(|v| v.as_fixnum())
                .unwrap_or(0) as usize;
            obs_released.set(Some((
                pre_after - pre_before,
                redisplay_signature_writes_for_test(),
                painted.get() - paints_before,
            )));
        }
        accept_selected_frame(eval);
        RedisplayOutcome::Painted
    });
    eval.eval_str("(redisplay t)").expect("outer redisplay");
    let (u_hooks, u_writes, u_paints) = unreleased_nested.get().expect("unreleased observed");
    assert_eq!(
        (u_hooks, u_writes, u_paints),
        (0, 0, 0),
        "un-released nested redisplay inside a frontend pass stays a no-op"
    );
    let (r_hooks, r_writes, r_paints) = released_nested.get().expect("released observed");
    assert_eq!(
        r_paints, 1,
        "released nested redisplay paints through the re-entrant frontend seam"
    );
    assert_eq!(
        (r_hooks, r_writes),
        (1, 1),
        "released nested redisplay runs pre-redisplay hooks and records its signature"
    );
}

/// R4 review N3: a call whose pass is Busy painted nothing, so the garbaged
/// frames its pass cleared stay garbaged for the next redisplay.
#[test]
fn a_busy_pass_leaves_garbaged_frames_garbaged() {
    let mut eval = fixture(|_| ());
    let frame = selected_frame_id(&eval);
    eval.install_frontend_redisplay(|_| RedisplayOutcome::Busy);
    eval.set_frame_garbaged(frame);
    eval.eval_str("(redisplay t)").expect("busy redisplay");
    assert!(
        eval.frame_manager().get(frame).expect("frame").garbaged,
        "the busy pass painted nothing; the frame is still garbaged"
    );
}

/// B3 regression: a multi-frame pass where one frame recorded a no-safe-handled
/// outcome (e.g. `engine.rs:2390`) and another frame returned `Busy` must NOT
/// leave `last_redisplay_signature` populated by `settle_no_safe_handled_frame`,
/// or the next non-forced `(redisplay)` will skip the refused frame.
#[test]
fn a_busy_pass_with_a_no_safe_frame_still_records_nothing() {
    let mut eval = fixture(|_| ());
    let frame = selected_frame_id(&eval);
    let passes = Rc::new(Cell::new(0usize));
    let counted = passes.clone();
    eval.install_frontend_redisplay(move |eval| {
        let n = counted.get() + 1;
        counted.set(n);
        if n == 1 {
            eval.note_no_safe_handled_frame(frame);
            RedisplayOutcome::Busy
        } else {
            accept_selected_frame(eval);
            RedisplayOutcome::Painted
        }
    });
    eval.eval_str("(redisplay t)").expect("busy+no-safe pass");
    assert_eq!(passes.get(), 1);
    eval.eval_str("(redisplay)")
        .expect("next non-forced redisplay must still paint");
    assert_eq!(
        passes.get(),
        2,
        "settle_no_safe_handled_frame must not leave a signature after a Busy outcome"
    );
}

/// N1 regression: when pass 1 accepts a frame and triggers an end-of-pass retry,
/// and the retry returns `Painted` without accepting another frame, the call
/// still accepted a frame and must record `last_redisplay_signature` once.
#[test]
fn a_painted_pass_followed_by_a_non_accepting_retry_records_the_signature_once() {
    let mut eval = fixture(|_| ());
    let other = eval
        .eval_str(
            "(let* ((old (selected-window)) (size (/ (window-pixel-height old) 2))) \
               (set-window-new-pixel old (- (window-pixel-height old) size)) \
               (split-window-internal old size nil nil))",
        )
        .expect("split");
    let other =
        neovm_edit::emacs_core::display_metrics::WindowId(other.as_window_id().expect("window id"));
    let passes = Rc::new(Cell::new(0usize));
    let counted = passes.clone();
    eval.install_frontend_redisplay(move |eval| {
        let n = counted.get() + 1;
        counted.set(n);
        if n == 1 {
            accept_selected_frame(eval);
            if let Some(frame) = eval.frame_manager_mut().selected_frame_mut() {
                let _ = frame.select_window(other);
            }
        }
        RedisplayOutcome::Painted
    });
    reset_redisplay_signature_writes_for_test();
    eval.eval_str("(redisplay t)").expect("redisplay");
    assert_eq!(passes.get(), 2, "pass 1 accepted, pass 2 retried");
    assert_eq!(
        redisplay_signature_writes_for_test(),
        1,
        "acceptance in pass 1 must still record the signature once at call exit"
    );
}

/// Review N5 regression: when pass 1 accepts a frame and triggers an
/// end-of-pass retry, and the retry settles a no-safe frame without accepting,
/// `last_redisplay_signature` must still be recorded only once per call (not
/// once inside `settle_no_safe_handled_frame` and again at call exit).
#[test]
fn a_painted_pass_followed_by_a_no_safe_retry_records_the_signature_once() {
    let mut eval = fixture(|_| ());
    let frame = selected_frame_id(&eval);
    let other = eval
        .eval_str(
            "(let* ((old (selected-window)) (size (/ (window-pixel-height old) 2))) \
               (set-window-new-pixel old (- (window-pixel-height old) size)) \
               (split-window-internal old size nil nil))",
        )
        .expect("split");
    let other =
        neovm_edit::emacs_core::display_metrics::WindowId(other.as_window_id().expect("window id"));
    let passes = Rc::new(Cell::new(0usize));
    let counted = passes.clone();
    eval.install_frontend_redisplay(move |eval| {
        let n = counted.get() + 1;
        counted.set(n);
        if n == 1 {
            accept_selected_frame(eval);
            if let Some(frame) = eval.frame_manager_mut().selected_frame_mut() {
                let _ = frame.select_window(other);
            }
        } else {
            eval.note_no_safe_handled_frame(frame);
        }
        RedisplayOutcome::Painted
    });
    reset_redisplay_signature_writes_for_test();
    eval.eval_str("(redisplay t)").expect("redisplay");
    assert_eq!(passes.get(), 2, "pass 1 accepted, pass 2 retried no-safe");
    assert_eq!(
        redisplay_signature_writes_for_test(),
        1,
        "pass 1 acceptance + pass 2 no-safe settle must record the signature once per call"
    );
}

/// GNU parity + uniform wait-path contract for `Fredisplay` -> `swallow_events (true)`:
/// a Green `make-thread` worker calling `(redisplay t)` with a ripe timer on
/// `timer-list` runs the timer on the worker thread and runs both
/// `redisplay_preserve_echo_area (7)` and `redisplay_preserve_echo_area (2)`,
/// matching GNU Emacs 31.1 and Neomacs's `sit-for`/`sleep-for`/`accept-process-output`.
#[test]
fn green_worker_redisplay_runs_ripe_timers_like_gnu() {
    let mut eval = fixture(|_| ());
    let passes = Rc::new(Cell::new(0usize));
    let counted = passes.clone();
    eval.install_frontend_redisplay(move |eval| {
        counted.set(counted.get() + 1);
        accept_selected_frame(eval);
        RedisplayOutcome::Painted
    });
    eval.eval_str(
        "(progn
           (defvar r4-timer-log nil)
           (setq r4-timer-log nil r4-pre nil timer-idle-list nil)
           (fset 'timer-event-handler
                 (lambda (timer)
                   (setq timer-list (delq timer timer-list))
                   (funcall (aref timer 5))))
           (setq timer-list
                 (list (vector nil 0 0 0 nil
                               (lambda ()
                                 (setq r4-timer-log
                                       (cons (if (eq (current-thread) main-thread) 'main 'worker)
                                             r4-timer-log))
                                 (force-mode-line-update t))
                               nil nil 0 nil))))",
    )
    .expect("install ripe timer");

    // Green worker calls `(redisplay t)`: runs ripe timer and both passes.
    let ret = eval
        .eval_str("(thread-join (make-thread (lambda () (redisplay t))))")
        .expect("worker redisplay");
    assert_eq!(ret, Value::T);
    assert_eq!(
        print_value(&eval.eval_str("r4-timer-log").expect("timer log")),
        "(worker)",
        "Green worker calling (redisplay) must run ripe timers like GNU"
    );
    assert_eq!(
        eval.timers_run(),
        1,
        "worker must increment shared timers_run"
    );
    assert_eq!(
        print_value(&eval.eval_str("(length timer-list)").expect("timer count")),
        "0",
        "ripe timer must be consumed by worker's swallow_events"
    );
    assert_eq!(
        print_value(&eval.eval_str("(reverse r4-pre)").expect("pre log")),
        "(worker worker)",
        "Green worker's (redisplay) must run swallow_events(true) pass and Fredisplay pass"
    );
}

/// Uniform wait-path contract for `ParallelActive` (`neomacs-make-parallel-thread`)
/// owners: `redisplay` is `ParallelClass::World` and acquires serial `WorldTurn`
/// just like `sit-for`/`sleep-for`/`accept-process-output`, so `swallow_events (true)`
/// runs ripe timers and both redisplay passes uniformly with no Main-only gate.
#[test]
fn parallel_active_owner_redisplay_runs_ripe_timers_uniformly() {
    let mut eval = fixture(|_| ());
    let passes = Rc::new(Cell::new(0usize));
    let counted = passes.clone();
    eval.install_frontend_redisplay(move |eval| {
        counted.set(counted.get() + 1);
        accept_selected_frame(eval);
        RedisplayOutcome::Painted
    });
    eval.eval_str(
        "(progn
           (defvar r4-par-timer-log nil)
           (setq r4-par-timer-log nil r4-pre nil timer-idle-list nil)
           (fset 'timer-event-handler
                 (lambda (timer)
                   (setq timer-list (delq timer timer-list))
                   (funcall (aref timer 5))))
           (setq timer-list
                 (list (vector nil 0 0 0 nil
                               (lambda ()
                                 (setq r4-par-timer-log
                                       (cons (if (eq (current-thread) main-thread) 'main 'worker)
                                             r4-par-timer-log))
                                 (force-mode-line-update t))
                               nil nil 0 nil))))",
    )
    .expect("install ripe timer");

    let out = eval
        .eval_str(
            "(let ((th (neomacs-make-parallel-thread
                         (lambda () (redisplay t))
                         \"swallow-events-par\")))
               (list (neomacs-thread-parallel-p th)
                     (thread-join th)
                     (thread-last-error th)))",
        )
        .expect("parallel owner redisplay");
    assert_eq!(print_value(&out), "(t t nil)");
    assert_eq!(
        print_value(&eval.eval_str("r4-par-timer-log").expect("timer log")),
        "(worker)",
        "ParallelActive owner calling (redisplay) must run ripe timers uniformly"
    );
    assert_eq!(eval.timers_run(), 1);
    assert_eq!(
        print_value(&eval.eval_str("(reverse r4-pre)").expect("pre log")),
        "(worker worker)",
        "ParallelActive owner's (redisplay) must run both swallow_events(true) and Fredisplay passes"
    );
}

/// Nested `(redisplay t)` from inside a mode-line `:eval` / frontend redisplay
/// callback (while `display_host` is temporarily taken and the redisplay
/// transaction is active) must STILL run ripe timers (GNU-faithful), while
/// deferring internal frontend events such as `ImageStateChanged` so they are
/// neither mutated mid-transaction nor consumed with `HostRouteTier::NoHost`
/// without their host half. Once the outer redisplay finishes and `display_host`
/// is restored, the next `swallow_events` drains the event and runs its host half.
#[test]
fn nested_redisplay_from_mode_line_eval_defers_image_state_change_host_half() {
    use neomacs_display_protocol::{ImageId, ImageStateEvent};
    use std::sync::{Arc, Mutex};

    struct RecordingImageStateHost {
        reconciled: Arc<Mutex<Vec<ImageStateEvent>>>,
    }

    impl DisplayHost for RecordingImageStateHost {
        fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn reconcile_image_catalog_for_media_rebuild(&self, event: ImageStateEvent) {
            self.reconciled.lock().expect("lock").push(event);
        }
    }

    let mut eval = fixture(|_| ());
    let reconciled = Arc::new(Mutex::new(Vec::new()));
    eval.set_display_host(Box::new(RecordingImageStateHost {
        reconciled: Arc::clone(&reconciled),
    }));

    let ev = ImageStateEvent::Evicted(ImageId::new(42));
    let nested_ran = Rc::new(Cell::new(false));
    let nested_flag = Rc::clone(&nested_ran);
    let pending_after_nested = Rc::new(Cell::new(0usize));
    let pending_cell = Rc::clone(&pending_after_nested);
    let host_calls_after_nested = Rc::new(Cell::new(0usize));
    let host_calls_cell = Rc::clone(&host_calls_after_nested);
    let reconciled_in_cb = Arc::clone(&reconciled);

    eval.eval_str(
        "(progn
           (defvar se-nested-timer-ran nil)
           (setq se-nested-timer-ran nil timer-idle-list nil timer-list nil)
           (fset 'timer-event-handler
                 (lambda (timer)
                   (setq timer-list (delq timer timer-list))
                   (funcall (aref timer 5)))))",
    )
    .expect("setup timer handler");

    eval.install_frontend_redisplay(move |eval| {
        if !nested_flag.replace(true) {
            // Simulate a GUI redisplay pass where `display_host` is temporarily
            // taken on Main's Rust call stack while a mode-line `:eval` runs
            // `(redisplay t)` and an `ImageStateChanged` event arrives.
            let _ = eval.with_local_display_host(|eval, _host| {
                eval.command_loop_mut()
                    .keyboard
                    .pending_input_events
                    .push_back(
                        neovm_eval::emacs_core::eval::keyboard::InputEvent::ImageStateChanged {
                            event: ev,
                        },
                    );
                eval.eval_str(
                    "(progn
                       (setq timer-list
                             (list (vector nil 0 0 0 nil
                                           (lambda () (setq se-nested-timer-ran t))
                                           nil nil 0 nil)))
                       (redisplay t))",
                )
                .expect("nested redisplay from mode-line :eval");
                pending_cell.set(eval.command_loop().keyboard.pending_input_events.len());
                host_calls_cell.set(reconciled_in_cb.lock().expect("lock").len());
            });
        }
        accept_selected_frame(eval);
        RedisplayOutcome::Painted
    });

    eval.eval_str("(redisplay t)").expect("outer redisplay");
    assert!(nested_ran.get(), "frontend callback ran nested redisplay");
    assert_eq!(
        eval.eval_str("se-nested-timer-ran").expect("timer flag"),
        Value::T,
        "nested (redisplay) inside redisplay transaction must still run ripe timers like GNU"
    );
    assert_eq!(eval.timers_run(), 1);
    assert_eq!(
        pending_after_nested.get(),
        1,
        "ImageStateChanged must remain queued during active redisplay transaction"
    );
    assert_eq!(
        host_calls_after_nested.get(),
        0,
        "ImageStateChanged host half must not run or be dropped while display_host is taken"
    );

    // After the outer redisplay transaction completes and `display_host` is
    // restored, a top-level `(redisplay t)` still leaves `ImageStateChanged`
    // queued (without bumping `media_generation` ahead of its own layout pass);
    // command-loop / input-wait servicing (`pull_ready_host_events_into_pending_queue`)
    // then drains `ImageStateChanged` and runs its host half cleanly.
    let media_before = eval.media_generation();
    eval.eval_str("(redisplay t)")
        .expect("post-transaction redisplay");
    assert_eq!(
        eval.media_generation(),
        media_before,
        "swallow_events in (redisplay) must not bump media_generation from queued ImageStateChanged"
    );
    assert_eq!(
        eval.command_loop().keyboard.pending_input_events.len(),
        1,
        "ImageStateChanged must remain queued across (redisplay) for command-loop servicing"
    );
    eval.pull_ready_host_events_into_pending_queue()
        .expect("command-loop drain");
    assert_eq!(
        eval.command_loop().keyboard.pending_input_events.len(),
        0,
        "queued ImageStateChanged must drain on command-loop / input-wait servicing"
    );
    assert_eq!(
        *reconciled.lock().expect("lock"),
        vec![ev],
        "ImageStateChanged host half must run once command-loop services the event"
    );
    assert!(
        eval.media_generation() > media_before,
        "command-loop servicing of ImageStateChanged must bump media_generation"
    );
}

/// GNU `Fredisplay` (`src/dispnew.c:7021-7034`) ignores `FORCE`: a buffer change
/// made after the previous layout acknowledged the buffer must be laid out by
/// unforced `(redisplay)` just as by `(redisplay t)`.
#[test]
fn unforced_redisplay_lays_out_unacknowledged_post_layout_change_like_forced() {
    let mut eval = fixture(|_| ());
    let passes = Rc::new(Cell::new(0usize));
    let counted = Rc::clone(&passes);
    let mutated = Rc::new(Cell::new(false));
    let mutated_cb = Rc::clone(&mutated);
    eval.eval_str("(insert \"abcdef\")").expect("seed buffer");
    eval.install_frontend_redisplay(move |eval| {
        counted.set(counted.get() + 1);
        if let Some(buf) = eval.buffer_manager().current_buffer() {
            buf.reset_unchanged_region();
        }
        accept_selected_frame(eval);
        if !mutated_cb.replace(true) {
            eval.eval_str("(put-text-property 1 4 'face 'bold)")
                .expect("post-layout change");
        }
        RedisplayOutcome::Painted
    });

    eval.eval_str("(redisplay)")
        .expect("first unforced redisplay");
    assert_eq!(passes.get(), 1);
    eval.eval_str("(redisplay)")
        .expect("second unforced redisplay");
    assert_eq!(
        passes.get(),
        2,
        "unforced (redisplay) must lay out an unacknowledged post-layout buffer change like GNU"
    );
    eval.eval_str("(redisplay)")
        .expect("third unforced redisplay");
    assert_eq!(passes.get(), 2, "once acknowledged, idle redisplay skips");
}

/// GNU `--batch` parity: `Fredisplay` calls `swallow_events (true)` before
/// `redisplay_internal` skips the initial batch frame, so a ripe timer still
/// fires inside `(redisplay t)`.
#[test]
fn batch_redisplay_runs_ripe_timer_via_swallow_events() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    eval.eval_str(
        "(progn
           (defvar se-batch-ran nil)
           (setq se-batch-ran nil timer-idle-list nil)
           (fset 'timer-event-handler
                 (lambda (timer)
                   (setq timer-list (delq timer timer-list))
                   (funcall (aref timer 5))))
           (setq timer-list
                 (list (vector nil 0 0 0 nil (lambda () (setq se-batch-ran t)) nil nil 0 nil))))",
    )
    .expect("setup batch timer");
    let ret = eval.eval_str("(redisplay t)").expect("batch redisplay");
    assert_eq!(ret, Value::T);
    assert_eq!(
        eval.eval_str("se-batch-ran").expect("se-batch-ran"),
        Value::T
    );
    assert_eq!(eval.timers_run(), 1);
}

/// Direct unit coverage of GNU `swallow_events (true)` gating branches:
/// - low-level queued kboard input runs the timer (`readable_events`) but
///   suppresses the extra `redisplay_preserve_echo_area (7)` pass;
/// - `quit-flag` short-circuits `get_input_pending` before `readable_events`,
///   leaving the timer unrun and skipping the extra pass;
/// - `executing-kbd-macro` still runs `swallow_events (true)` (timer + pass 1)
///   before returning `nil` without pass 2.
#[test]
fn redisplay_swallow_events_input_pending_quit_flag_and_kbd_macro_contracts() {
    let mut eval = fixture(|_| ());
    eval.install_frontend_redisplay(|eval| {
        accept_selected_frame(eval);
        RedisplayOutcome::Painted
    });
    eval.eval_str(
        "(progn
           (defvar se-trace nil)
           (setq timer-idle-list nil)
           (fset 'timer-event-handler
                 (lambda (timer)
                   (setq timer-list (delq timer timer-list))
                   (funcall (aref timer 5))))
           (setq pre-redisplay-function
                 (lambda (w) (setq se-trace (cons (list 'pre w) se-trace)))))",
    )
    .expect("setup hooks");

    // 1. Low-level kboard unread event: timer runs, 1 redisplay pass only.
    eval.eval_str(
        "(progn
           (setq se-trace nil)
           (setq timer-list
                 (list (vector nil 0 0 0 nil
                               (lambda ()
                                 (setq se-trace (cons 'timer se-trace))
                                 (force-mode-line-update t))
                               nil nil 0 nil))))",
    )
    .expect("arm timer 1");
    eval.command_loop_mut().unread_event(Value::char('x'));
    let ret = eval
        .eval_str("(redisplay t)")
        .expect("redisplay with kboard input");
    assert_eq!(ret, Value::T);
    assert_eq!(
        print_value(&eval.eval_str("(reverse se-trace)").expect("trace 1")),
        "(timer (pre t))",
        "low-level input pending must run timer but skip swallow_events extra pass"
    );
    let _ = eval.command_loop_mut().read_key_event();

    // 2. `quit-flag` non-nil: short-circuits before `readable_events` / timer_check.
    eval.eval_str(
        "(progn
           (setq se-trace nil)
           (setq timer-list
                 (list (vector nil 0 0 0 nil
                               (lambda ()
                                 (setq se-trace (cons 'timer se-trace))
                                 (force-mode-line-update t))
                               nil nil 0 nil)))
           (let ((inhibit-quit t))
             (setq quit-flag t)
             (redisplay t)
             (setq quit-flag nil)))",
    )
    .expect("redisplay with quit-flag");
    assert_eq!(
        print_value(&eval.eval_str("(reverse se-trace)").expect("trace 2")),
        "((pre nil))",
        "quit-flag must short-circuit timers and swallow_events redisplay"
    );
    assert_eq!(
        print_value(
            &eval
                .eval_str("(length timer-list)")
                .expect("remaining timer")
        ),
        "1",
        "timer must remain unrun when quit-flag short-circuits"
    );

    // 3. `executing-kbd-macro` non-nil: swallow_events(true) runs timer + pass 1,
    //    then `Fredisplay` returns nil without pass 2.
    let ret = eval
        .eval_str(
            "(progn
               (setq se-trace nil)
               (let ((executing-kbd-macro [?a]))
                 (redisplay t)))",
        )
        .expect("redisplay in kbd macro");
    assert_eq!(ret, Value::NIL);
    assert_eq!(
        print_value(&eval.eval_str("(reverse se-trace)").expect("trace 3")),
        "(timer (pre t))",
        "executing-kbd-macro must still run swallow_events(true) before returning nil"
    );
}

#[test]
fn swallow_events_idle_fast_path_guards_all_observable_inputs() {
    let mut eval = fixture(|_| ());
    eval.eval_str("(setq timer-list nil timer-idle-list nil quit-flag nil)")
        .expect("clear state");
    assert!(
        eval.swallow_events_is_idle_noop(),
        "clean idle batch context must take the swallow_events fast path"
    );

    // Ordinary timer in `timer-list` disables the fast path unless `quit-flag` short-circuits.
    eval.eval_str("(setq timer-list (list (vector nil 999999 0 0 nil #'ignore nil nil 0 nil)))")
        .expect("arm future timer");
    assert!(
        !eval.swallow_events_is_idle_noop(),
        "non-nil timer-list must leave the idle fast path"
    );
    eval.eval_str("(setq inhibit-quit t quit-flag t)")
        .expect("set quit-flag");
    assert!(
        eval.swallow_events_is_idle_noop(),
        "non-nil quit-flag short-circuits timer_check when no host/frontend/thread events exist"
    );
    eval.eval_str("(setq quit-flag nil inhibit-quit nil timer-list nil)")
        .expect("clear quit-flag and timer-list");
    assert!(eval.swallow_events_is_idle_noop());

    // Idle timers disable the fast path only while Emacs is idle.
    eval.eval_str("(setq timer-idle-list (list (vector nil 0 1 0 nil #'ignore nil t 0 nil)))")
        .expect("arm idle timer");
    assert!(
        eval.swallow_events_is_idle_noop(),
        "non-idle context with only timer-idle-list stays on the fast path"
    );

    // Queued host transport event disables the fast path immediately.
    let (tx, rx) = crossbeam_channel::unbounded();
    eval.attach_input_receiver(
        neovm_eval::emacs_core::eval::host_input::HostInputReceiver::from_receiver(rx),
    );
    assert!(
        eval.swallow_events_is_idle_noop(),
        "attached but empty host input channel stays on the fast path"
    );
    tx.send(neovm_eval::emacs_core::eval::keyboard::InputEvent::LayoutInvalidated)
        .expect("send host event");
    assert!(
        !eval.swallow_events_is_idle_noop(),
        "queued host transport event must bypass the idle fast path"
    );
    let media_before = eval.media_generation();
    let _ = eval.pull_ready_host_events_for_swallow_events();
    assert_eq!(
        eval.media_generation(),
        media_before,
        "swallow_events staging must not service LayoutInvalidated or bump media_generation"
    );
    assert!(
        !eval.swallow_events_is_idle_noop(),
        "staged internal event stays in pending_input_events until command-loop servicing"
    );
    let _ = eval.pull_ready_host_events_into_pending_queue();
    assert!(
        eval.swallow_events_is_idle_noop(),
        "draining the internal event on command-loop servicing restores the idle fast path"
    );

    // Already-staged pending frontend event disables the fast path.
    eval.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(neovm_eval::emacs_core::eval::keyboard::InputEvent::LayoutInvalidated);
    assert!(
        !eval.swallow_events_is_idle_noop(),
        "staged pending_input_events must bypass the idle fast path"
    );
}

#[test]
fn swallow_events_fast_path_runs_pending_safe_funcall_on_redisplay() {
    let mut eval = fixture(|_| ());
    eval.install_frontend_redisplay(|eval| {
        accept_selected_frame(eval);
        RedisplayOutcome::Painted
    });
    eval.eval_str(
        "(progn
           (defvar se-safe-ran nil)
           (fset 'se-safe-cb (lambda (arg) (setq se-safe-ran arg)))
           (setq timer-list nil timer-idle-list nil quit-flag nil))",
    )
    .expect("setup safe funcall");
    assert!(
        eval.swallow_events_is_idle_noop(),
        "idle state before pending_safe_funcall must qualify for fast path"
    );

    eval.queue_pending_safe_funcall(Value::symbol("se-safe-cb"), vec![Value::symbol("ok")]);
    assert!(
        !eval.swallow_events_is_idle_noop(),
        "pending_safe_funcall must disable swallow_events fast path"
    );

    let hits_before = eval.swallow_events_fast_path_hits();
    let ret = eval
        .eval_str("(redisplay)")
        .expect("redisplay drains pending_safe_funcall");
    assert_eq!(ret, Value::T);
    assert_eq!(
        eval.swallow_events_fast_path_hits(),
        hits_before,
        "redisplay with pending_safe_funcall must take the slow path"
    );
    assert_eq!(
        print_value(&eval.eval_str("se-safe-ran").expect("read se-safe-ran")),
        "ok",
        "redisplay must execute queued pending_safe_funcall via timer_check"
    );
    assert!(
        eval.swallow_events_is_idle_noop(),
        "draining pending_safe_funcall restores the swallow_events fast path"
    );
}

#[test]
fn swallow_events_fast_path_yields_to_main_thread_mailbox_event() {
    let mut eval = fixture(|_| ());
    eval.install_frontend_redisplay(|eval| {
        accept_selected_frame(eval);
        RedisplayOutcome::Painted
    });
    eval.eval_str("(setq timer-list nil timer-idle-list nil quit-flag nil)")
        .expect("clear state");
    assert!(eval.swallow_events_is_idle_noop());

    eval.eval_str(
        "(progn
           (defvar se-main-thread (current-thread))
           (thread-join (make-thread (lambda () (thread-signal se-main-thread 'error '(\"ping\"))))))",
    )
    .expect("queue main thread event from worker thread");
    assert!(
        eval.command_loop_mut()
            .keyboard
            .pending_input_events
            .is_empty(),
        "thread-signal starts in the main thread mailbox before staging"
    );
    assert!(
        !eval.swallow_events_is_idle_noop(),
        "pending main-thread mailbox event must disable the swallow_events fast path"
    );

    let hits_before = eval.swallow_events_fast_path_hits();
    let ret = eval
        .eval_str("(redisplay)")
        .expect("redisplay stages pending thread event");
    assert_eq!(ret, Value::T);
    assert_eq!(
        eval.swallow_events_fast_path_hits(),
        hits_before,
        "redisplay with pending main-thread mailbox event must take the slow path"
    );
    assert!(
        !eval
            .command_loop_mut()
            .keyboard
            .pending_input_events
            .is_empty(),
        "swallow_events slow path must stage the thread event into pending_input_events"
    );
}

#[test]
fn swallow_events_fast_path_yields_to_idle_timers_only_when_idle() {
    let mut eval = fixture(|_| ());
    eval.install_frontend_redisplay(|eval| {
        accept_selected_frame(eval);
        RedisplayOutcome::Painted
    });
    eval.eval_str("(setq timer-list nil timer-idle-list nil quit-flag nil)")
        .expect("clear state");

    eval.timer_start_idle();
    assert!(
        eval.swallow_events_is_idle_noop(),
        "idle Emacs with empty timer-idle-list stays on the swallow_events fast path"
    );

    eval.eval_str("(setq timer-idle-list (list (vector nil 999999 0 0 nil #'ignore nil t 0 nil)))")
        .expect("arm idle timer");
    assert!(
        !eval.swallow_events_is_idle_noop(),
        "idle Emacs with non-nil timer-idle-list must bypass the swallow_events fast path"
    );

    let hits_before = eval.swallow_events_fast_path_hits();
    let ret = eval.eval_str("(redisplay)").expect("redisplay while idle");
    assert_eq!(ret, Value::T);
    assert_eq!(
        eval.swallow_events_fast_path_hits(),
        hits_before,
        "redisplay while idle with timer-idle-list must take the slow path"
    );

    eval.timer_stop_idle();
    assert!(
        eval.swallow_events_is_idle_noop(),
        "stopping idle restores the swallow_events fast path even with timer-idle-list set"
    );
}

#[test]
fn swallow_events_timer_list_triggered_head_still_fires_following_ripe_timer() {
    let mut eval = fixture(|_| ());
    eval.install_frontend_redisplay(|eval| {
        accept_selected_frame(eval);
        RedisplayOutcome::Painted
    });
    eval.eval_str(
        "(progn
           (defvar se-trace nil)
           (setq timer-idle-list nil quit-flag nil)
           (fset 'timer-event-handler
                 (lambda (timer)
                   (setq timer-list (delq timer timer-list))
                   (funcall (aref timer 5)))))",
    )
    .expect("setup timer handler");

    // Triggered head (slot 0 = t, far-future timestamp) followed by ripe pending
    // timer (slot 0 = nil, timestamp 0): `list_has_due_timer` must skip the
    // triggered head and fire the ripe follower on `(redisplay)`.
    eval.eval_str(
        "(setq timer-list
               (list (vector t 999999 0 0 nil
                             (lambda () (setq se-trace (cons 'head se-trace)))
                             nil nil 0 nil)
                     (vector nil 0 0 0 nil
                             (lambda () (setq se-trace (cons 'ripe se-trace)))
                             nil nil 0 nil)))",
    )
    .expect("arm triggered head + ripe follower");
    let ret = eval
        .eval_str("(redisplay)")
        .expect("redisplay fires ripe follower behind triggered head");
    assert_eq!(ret, Value::T);
    assert_eq!(
        print_value(&eval.eval_str("(reverse se-trace)").expect("read se-trace")),
        "(ripe)",
        "ripe timer behind a triggered head must still fire on redisplay"
    );
    assert_eq!(
        print_value(
            &eval
                .eval_str("(length timer-list)")
                .expect("remaining timer-list length")
        ),
        "1",
        "only the ripe pending timer should be consumed by timer-event-handler"
    );

    // Triggered head followed by only a far-future pending timer: neither fires.
    eval.eval_str(
        "(progn
           (setq se-trace nil)
           (setq timer-list
                 (list (vector t 0 0 0 nil
                               (lambda () (setq se-trace (cons 'head se-trace)))
                               nil nil 0 nil)
                       (vector nil 999999 0 0 nil
                               (lambda () (setq se-trace (cons 'future se-trace)))
                               nil nil 0 nil))))",
    )
    .expect("arm triggered head + future follower");
    eval.eval_str("(redisplay)")
        .expect("redisplay with only future follower");
    assert_eq!(
        print_value(&eval.eval_str("se-trace").expect("read se-trace 2")),
        "nil",
        "triggered head + far-future follower must not fire any timer"
    );
}

#[test]
fn redisplay_takes_swallow_events_fast_path_when_idle_and_slow_path_otherwise() {
    let mut eval = fixture(|_| ());
    eval.install_frontend_redisplay(|eval| {
        accept_selected_frame(eval);
        RedisplayOutcome::Painted
    });
    eval.eval_str("(setq timer-list nil timer-idle-list nil quit-flag nil)")
        .expect("clear state");

    let hits0 = eval.swallow_events_fast_path_hits();
    eval.eval_str("(redisplay)").expect("idle redisplay 1");
    assert_eq!(
        eval.swallow_events_fast_path_hits(),
        hits0 + 1,
        "first idle (redisplay) must hit the swallow_events fast path"
    );

    eval.eval_str("(redisplay)").expect("idle redisplay 2");
    assert_eq!(
        eval.swallow_events_fast_path_hits(),
        hits0 + 2,
        "second idle (redisplay) must hit the swallow_events fast path"
    );

    // Non-nil timer-list forces the slow path.
    eval.eval_str("(setq timer-list (list (vector nil 999999 0 0 nil #'ignore nil nil 0 nil)))")
        .expect("arm future timer");
    eval.eval_str("(redisplay)").expect("slow-path redisplay");
    assert_eq!(
        eval.swallow_events_fast_path_hits(),
        hits0 + 2,
        "(redisplay) with non-nil timer-list must not increment fast-path counter"
    );

    // Clearing timer-list resumes the fast path.
    eval.eval_str("(setq timer-list nil)").expect("clear timer");
    eval.eval_str("(redisplay)").expect("idle redisplay 3");
    assert_eq!(
        eval.swallow_events_fast_path_hits(),
        hits0 + 3,
        "clearing timer-list must resume the swallow_events fast path"
    );
}

/// Regression for Wayland `commit_editing::short_newline_cursor_replay_uses_full_row_bounds`:
/// async tool-bar icon `ImageStateChanged` events queued in the host transport
/// channel must NOT be drained (or bump `media_generation`) by `swallow_events`
/// inside top-level `(redisplay t)`, which would invalidate retained window
/// matrices and force full rebuilds instead of cursor-only replay. Command-loop
/// / input-wait servicing (`pull_ready_host_events_into_pending_queue`) drains
/// them and bumps `media_generation` normally.
#[test]
fn top_level_redisplay_swallow_events_does_not_bump_media_generation_from_queued_image_state_changed()
 {
    use neomacs_display_protocol::{ImageId, ImageLoadAttempt, ImageLoadToken, ImageStateEvent};

    let mut eval = fixture(|_| ());
    eval.install_frontend_redisplay(|eval| {
        accept_selected_frame(eval);
        RedisplayOutcome::Painted
    });
    let (tx, rx) = crossbeam_channel::unbounded();
    eval.attach_input_receiver(
        neovm_eval::emacs_core::eval::host_input::HostInputReceiver::from_receiver(rx),
    );

    let ev = ImageStateEvent::DecodeCompleted(ImageLoadToken::new(
        ImageId::new(0x4000_0000),
        ImageLoadAttempt::new(1).expect("non-zero attempt"),
    ));
    tx.send(neovm_eval::emacs_core::eval::keyboard::InputEvent::ImageStateChanged { event: ev })
        .expect("send transport ImageStateChanged");

    let media_before = eval.media_generation();
    eval.eval_str("(redisplay t)")
        .expect("top-level redisplay with queued ImageStateChanged");
    assert_eq!(
        eval.media_generation(),
        media_before,
        "top-level (redisplay t) must not bump media_generation from queued ImageStateChanged"
    );
    assert_eq!(
        eval.command_loop().keyboard.pending_input_events.len(),
        1,
        "ImageStateChanged must be staged in pending_input_events for command-loop servicing"
    );

    eval.pull_ready_host_events_into_pending_queue()
        .expect("command-loop drain");
    assert_eq!(
        eval.command_loop().keyboard.pending_input_events.len(),
        0,
        "command-loop servicing must drain queued ImageStateChanged"
    );
    assert!(
        eval.media_generation() > media_before,
        "command-loop servicing of ImageStateChanged must bump media_generation"
    );
}
