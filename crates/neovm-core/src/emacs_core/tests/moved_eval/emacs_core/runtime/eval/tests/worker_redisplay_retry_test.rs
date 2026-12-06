//! C4b-redisplay R4 on top of the GNU retry loop (`redisplay_internal`
//! `retry:`, xdisp.c:17417-18177): a Busy or Aborted frontend pass ends the
//! call with no retry and no record; the legacy reader records the painted
//! state once per call; garbaged frames are consumed by the owner holding the
//! World redisplay marker.

use crate::emacs_core::eval::*;
use crate::emacs_core::print::print_value;
use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};
use crate::window::{DisplayFrameExt, DisplayFrameManagerExt};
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
    _args: Vec<Value>,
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
            NativeFn::ContextVec(garbage_selected_frame),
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

/// Single-owner equivalence with main for the R4 limitation "a recursive edit
/// inside a frontend pass cannot paint". Main (479a0d81fd) takes
/// `redisplay_fn` for the whole frontend call (command_loop.rs:1323), so a
/// nested same-owner redisplay there: legacy runs the hooks, reaches the
/// None arm (command_loop.rs:1346-1348), paints nothing and still writes the
/// signature once; GNU-hooks returns at `redisplay_fn.is_none()`
/// (redisplay_hooks.rs:1452), with no hook and no write. With the World
/// marker released as a recursive edit does (keyboard.c:739), R4 must give
/// exactly that.
#[test]
fn a_nested_redisplay_inside_a_frontend_pass_matches_main_in_a_single_owner_session() {
    let mut eval = fixture(|_| ());
    let paints = Rc::new(Cell::new(0usize));
    let nested = Rc::new(Cell::new(None::<(usize, u64, usize)>));
    let (painted, observed) = (paints.clone(), nested.clone());
    eval.install_frontend_redisplay(move |eval| {
        painted.set(painted.get() + 1);
        if observed.get().is_none() {
            // A recursive edit entered inside this pass releases the
            // marker and redisplays from the same owner.
            eval.release_world_redisplay_marker();
            let pre_before = eval
                .eval_str("(length r4-pre)")
                .ok()
                .and_then(|v| v.as_fixnum())
                .unwrap_or(0) as usize;
            let paints_before = painted.get();
            reset_redisplay_signature_writes_for_test();
            eval.eval_str("(redisplay t)").expect("nested redisplay");
            let pre_after = eval
                .eval_str("(length r4-pre)")
                .ok()
                .and_then(|v| v.as_fixnum())
                .unwrap_or(0) as usize;
            observed.set(Some((
                pre_after - pre_before,
                redisplay_signature_writes_for_test(),
                painted.get() - paints_before,
            )));
        }
        accept_selected_frame(eval);
        RedisplayOutcome::Painted
    });
    eval.eval_str("(redisplay t)").expect("outer redisplay");
    let (hooks, writes, nested_paints) = nested.get().expect("nested redisplay observed");
    assert_eq!(nested_paints, 0, "the nested redisplay paints nothing");
    assert_eq!((hooks, writes), (0, 0), "GNU hooks: early return");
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

/// Parallel-owner contract for `Fredisplay` -> `swallow_events (true)`:
/// only Main runs timers. A non-Main Green worker calling `(redisplay t)` with
/// a ripe timer on `timer-list` must leave the timer pending; Main's own
/// `(redisplay t)` then fires it via `swallow_events (true)` and runs both
/// `redisplay_preserve_echo_area (7)` and `redisplay_preserve_echo_area (2)`.
#[test]
fn worker_redisplay_does_not_run_timers_only_main_does() {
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

    // Non-Main worker calls `(redisplay t)`: must NOT fire the timer.
    eval.eval_str("(thread-join (make-thread (lambda () (redisplay t))))")
        .expect("worker redisplay");
    assert_eq!(
        print_value(&eval.eval_str("r4-timer-log").expect("timer log")),
        "nil",
        "non-Main worker calling (redisplay) must not run timers"
    );
    assert_eq!(eval.timers_run(), 0, "worker must not increment timers_run");
    assert_eq!(
        print_value(&eval.eval_str("(length timer-list)").expect("timer count")),
        "1",
        "ripe timer must remain queued for Main"
    );

    // Main calls `(redisplay t)`: `swallow_events (true)` fires the timer and
    // runs `redisplay_preserve_echo_area (7)` before `Fredisplay` runs `(2)`.
    eval.eval_str("(setq r4-pre nil)").expect("reset pre log");
    let ret = eval.eval_str("(redisplay t)").expect("main redisplay");
    assert_eq!(ret, Value::T);
    assert_eq!(
        print_value(&eval.eval_str("r4-timer-log").expect("timer log")),
        "(main)",
        "Main's (redisplay) must fire the ripe timer via swallow_events"
    );
    assert_eq!(eval.timers_run(), 1, "Main must increment timers_run once");
    assert_eq!(
        print_value(&eval.eval_str("(reverse r4-pre)").expect("pre log")),
        "(main main)",
        "Main's (redisplay) must run swallow_events(true) pass and Fredisplay pass"
    );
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
