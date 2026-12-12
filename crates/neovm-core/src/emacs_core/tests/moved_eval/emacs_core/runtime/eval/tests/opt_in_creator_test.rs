#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! E6-P.1: the opt-in creator `neomacs-make-parallel-thread` and its hint
//! `neomacs-thread-parallel-p` (pentry DESIGN §6).
//!
//! Production admission is ON: in Green, an eligible opt-in request is admitted
//! and `neomacs-thread-parallel-p` reports t for it; in Sim, admission is
//! unavailable and the request falls back to an ordinary Baton thread with the
//! hint nil. Both arms are covered — the fallback through the crate's
//! force-off test seam, so flipping the switch either way keeps a meaningful
//! row. A thread a default `make-thread` creates inside an opt-in worker is
//! Baton too. Rows run under the Green default (S3) and under Sim forced
//! through the seam.

use crate::emacs_core::eval::Context;
use crate::emacs_core::print::print_value;
use neovm_value::value::Value;

fn eval(ev: &mut Context, src: &str) -> String {
    match ev.eval_str(src) {
        Ok(value) => print_value(&value),
        Err(neovm_value::error::EvalError::Signal { symbol, data, .. }) => format!(
            "ERR {} {}",
            neovm_value::intern::resolve_sym(symbol),
            print_value(&Value::list(data))
        ),
        Err(error) => format!("ERR {error:?}"),
    }
}

fn each_mode(form: &str, expected: &str) {
    each_mode_split(form, expected, expected);
}

/// Per-mode expectations: Sim cannot admit (no Green world), Green can. A row
/// that must agree in both modes uses `each_mode`.
fn each_mode_split(form: &str, sim_expected: &str, green_expected: &str) {
    crate::test_utils::init_test_tracing();
    // One context at a time. An array would construct both before the loop
    // body, and the second constructor refuses while the first is still active.
    for mode in ["sim", "green"] {
        let mut ev = if mode == "sim" {
            crate::test_utils::new_sim_context()
        } else {
            crate::test_utils::new_green_context()
        };
        let expected = if mode == "sim" {
            sim_expected
        } else {
            green_expected
        };
        assert_eq!(eval(&mut ev, form), expected, "{mode}");
    }
}

/// Run `body` in Green with production admission forced OFF: the fallback arm.
fn green_with_admission_off(body: impl FnOnce(&mut Context)) {
    crate::test_utils::init_test_tracing();
    neovm_eval::test_support::authority::with_parallel_admission_disabled_for_test(|| {
        let mut ev = crate::test_utils::new_green_context();
        body(&mut ev);
    });
}

#[test]
fn the_opt_in_creator_has_make_threads_arity_and_the_hint_takes_one_thread() {
    each_mode(
        "(list (fboundp 'neomacs-make-parallel-thread)
               (func-arity 'neomacs-make-parallel-thread)
               (func-arity 'make-thread)
               (func-arity 'neomacs-thread-parallel-p))",
        "(t (1 . 3) (1 . 3) (1 . 1))",
    );
}

const ORDINARY_THREAD_FORM: &str = "\
(let* ((name (copy-sequence \"e6p1\"))
       (th (neomacs-make-parallel-thread
            (lambda () (list 'result (eq (current-thread) main-thread)))
            name)))
  (list (threadp th) (eq name (thread-name th))
        (and (memq th (all-threads)) t)
        (neomacs-thread-parallel-p th)
        (thread-join th) (thread-join th)
        (thread-live-p th)
        (neomacs-thread-parallel-p main-thread)))";

#[test]
fn an_opt_in_thread_is_an_ordinary_thread_and_the_hint_reports_the_configuration() {
    // Sim cannot admit; Green admits. Everything except the hint must agree.
    each_mode_split(
        ORDINARY_THREAD_FORM,
        "(t t t nil (result nil) (result nil) nil nil)",
        "(t t t t (result nil) (result nil) nil nil)",
    );
}

#[test]
fn a_forced_off_request_falls_back_to_a_baton_thread_with_the_hint_nil() {
    // The fallback arm, kept covered now that production admission is on.
    green_with_admission_off(|ev| {
        assert_eq!(
            eval(ev, ORDINARY_THREAD_FORM),
            "(t t t nil (result nil) (result nil) nil nil)"
        );
    });
}

#[test]
fn the_opt_in_creator_validates_like_make_thread() {
    each_mode(
        "(list (condition-case err (neomacs-make-parallel-thread (lambda () 1) 42)
                 (error err))
               (condition-case err (make-thread (lambda () 1) 42)
                 (error err)))",
        "((wrong-type-argument stringp 42) (wrong-type-argument stringp 42))",
    );
}

#[test]
fn the_hint_refuses_a_non_thread() {
    each_mode(
        "(condition-case err (neomacs-thread-parallel-p 'not-a-thread) (error err))",
        "(wrong-type-argument threadp not-a-thread)",
    );
}

#[test]
fn a_default_thread_made_inside_an_opt_in_worker_is_baton() {
    each_mode(
        "(thread-join
          (neomacs-make-parallel-thread
           (lambda ()
             (let ((child (make-thread (lambda () 'child-result))))
               (list (thread-join child) (neomacs-thread-parallel-p child))))))",
        "(child-result nil)",
    );
}

/// A Green context with a parallel owner that spins until Main sets the car
/// of `yw-cell`: `yw-spin` is `(lambda (cell n k) (while (and (null (car
/// cell)) (> k 0)) (setq k (1- k))) n)`, and the thread function is
/// `(lambda () (yw-spin yw-cell 1000000 1000000000))`. The loop makes no
/// call, so the owner stays running between its back-edge polls: nothing but
/// the window's own deadline (the quantum, a timer, the key's wait) ends a
/// window while it runs. A call per iteration would leave the running state
/// at each call and end every window early, and a row would no longer see
/// the deadline. The budget K (about 14 s on an x86 host) bounds the owner,
/// so a mutation that keeps a window open until the owner stops fails on the
/// row's own assertion instead of hanging until the nextest timeout. The
/// flag is a cons field, read owner-locally; a special-variable flag would
/// make `yw-spin` an unadmitted callee that runs whole under one ticket and
/// never sees Main's store. `yw-loop` (the owner rows' `p4-loop-rem`) is
/// defined for the warm-up check. Returns with the owner admitted and
/// running; `yield_window_stop` joins it.
fn yield_window_owner() -> Context {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_green_context();
    assert_eq!(
        eval(
            &mut ev,
            "(progn (defvar yw-cell nil) (defvar yw-th nil)
               (fset 'yw-bc (lambda (arglist bytes consts depth)
                              (make-byte-code arglist (apply #'unibyte-string bytes) consts depth)))
               (fset 'yw-loop (yw-bc 257 '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135) [0 256] 6))
               (fset 'yw-spin (yw-bc 771 '(2 64 132 15 0 137 192 86 131 15 0 83 130 0 0 1 135) [0] 6))
               (yw-loop 10))"
        ),
        "45"
    );
    assert_eq!(
        eval(
            &mut ev,
            "(progn (setq yw-cell (list nil))
               (setq yw-th (neomacs-make-parallel-thread
                            (yw-bc 0 '(192 193 194 195 35 135) (vector 'yw-spin yw-cell 1000000 1000000000) 4) \"yw-owner\"))
               (neomacs-thread-parallel-p yw-th))"
        ),
        "t",
        "the owner was admitted"
    );
    ev
}

fn yield_window_stop(ev: &mut Context) {
    assert_eq!(
        eval(
            ev,
            "(progn (setq timer-list nil) (setcar yw-cell t) (thread-join yw-th))"
        ),
        "1000000"
    );
}

/// Run `(thread-yield)` until one yield opens a window; return how long
/// that yield took.
fn yield_until_a_window(ev: &mut Context) -> std::time::Duration {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let before = ev.yield_windows_opened_for_test();
        let began = std::time::Instant::now();
        assert_eq!(eval(ev, "(thread-yield)"), "nil");
        let took = began.elapsed();
        if ev.yield_windows_opened_for_test() > before {
            return took;
        }
        assert_owner_alive_before(ev, deadline);
    }
}

/// Fail a wait for a window when the owner has exited or DEADLINE passed: a
/// window opens only while the owner is parked at one of Main's stops, so
/// once its budget is spent no yield can open one, and yielding on beside an
/// exited, unjoined owner only grows memory.
fn assert_owner_alive_before(ev: &mut Context, deadline: std::time::Instant) {
    assert_eq!(
        eval(ev, "(thread-live-p yw-th)"),
        "t",
        "the owner exited before a yield opened a window"
    );
    assert!(
        std::time::Instant::now() < deadline,
        "no yield opened a window"
    );
}

/// Run `(thread-yield)` with a fresh ordinary timer due DUE seconds from
/// now (negative: already overdue), armed in the same evaluation as the
/// yield, until one yield opens a window; return how long that yield took.
/// Arming next to the yield keeps the stimulus fixed however late the first
/// window opens on a loaded host: a timer armed once and then waited on
/// could be overdue by the time a window opens (main CI, 78x).
fn yield_until_a_window_with_timer_in(ev: &mut Context, due: f64) -> std::time::Duration {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let form = format!(
        "(let ((tm (time-convert (time-add nil {due}) 'list)))
           (setq timer-list
                 (list (vector nil (nth 0 tm) (nth 1 tm) (nth 2 tm) nil 'ignore nil nil (nth 3 tm) nil)))
           (thread-yield))"
    );
    loop {
        let before = ev.yield_windows_opened_for_test();
        let began = std::time::Instant::now();
        assert_eq!(eval(ev, &form), "nil");
        let took = began.elapsed();
        if ev.yield_windows_opened_for_test() > before {
            return took;
        }
        assert_owner_alive_before(ev, deadline);
    }
}

/// Step (b), the future-timer clip (lead #21248, R6), on the production
/// timer service: a yield window ends no later than the next ordinary
/// timer, and an overdue timer does not shorten it (Main's yield loop runs
/// no timers, as GNU's `thread-yield` services none, so an overdue timer
/// would end every window at once). With a 30 s quantum and a timer due 1 s
/// after it is armed, the window ends at the timer; with an overdue timer
/// and a 1 s quantum, a window lasts the full second. Each timer is armed in
/// the evaluation that yields, so the row does not depend on when the first
/// window opens. The 5 s bound stays well below the owner's budget, which
/// ends an unclipped window after about 10 s on an x86 host.
#[test]
fn a_yield_window_ends_at_a_future_timer_but_not_at_an_overdue_one() {
    use std::time::Duration;
    let mut ev = yield_window_owner();
    ev.set_yield_window_quantum_for_test(Duration::from_secs(30));
    let clipped = yield_until_a_window_with_timer_in(&mut ev, 1.0);
    assert!(
        clipped < Duration::from_secs(5),
        "the window ended at the timer, not at its 30 s quantum: {clipped:?}"
    );
    ev.set_yield_window_quantum_for_test(Duration::from_secs(1));
    let overdue = yield_until_a_window_with_timer_in(&mut ev, -1.0);
    yield_window_stop(&mut ev);
    assert!(
        overdue >= Duration::from_millis(500) && overdue < Duration::from_secs(10),
        "an overdue timer did not shorten the 1 s window: {overdue:?}"
    );
}

/// Step (b), the input bound (lead #21248): a yield window watches no input,
/// so the production quantum (4 ms) bounds how late a Main yield loop sees
/// a key. A key pressed while Main yields beside a running owner is read by
/// the next `read-event` within the quantum plus scheduling slack. The key
/// is sent only after a yield has been seen opening a window, so the loop it
/// interrupts is a windowed one. Mutation (a window that ignores its
/// deadline): Main's yield returns only when the owner stops.
#[test]
fn a_key_pressed_during_a_yield_loop_is_read_within_the_quantum() {
    use crate::emacs_core::eval::host_input::HostInputReceiver;
    use crate::keyboard::{InputEvent, KeyEvent};
    use std::time::{Duration, Instant};
    let mut ev = yield_window_owner();
    let (tx, rx) = crossbeam_channel::unbounded();
    let _tx_keepalive = tx.clone();
    ev.attach_input_receiver(HostInputReceiver::from_receiver(rx));
    // Settle on observed state before the stimulus: a yield has opened a
    // window, so the owner is admitted, running and parking at Main's stops
    // (on a loaded CI runner no window had opened in the 300 ms before the
    // key, main CI 78x). Windows count from here, so the assertion below is
    // about the loop the key interrupts.
    yield_until_a_window(&mut ev);
    let windows_before = ev.yield_windows_opened_for_test();
    let injector = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        let sent = Instant::now();
        tx.send(InputEvent::KeyPress {
            key: KeyEvent::char('a'),
            emacs_frame_id: 0,
        })
        .expect("send the key");
        sent
    });
    let out = eval(
        &mut ev,
        "(let ((noninteractive nil))
           (while (null (input-pending-p)) (thread-yield))
           (read-event))",
    );
    let read_at = Instant::now();
    let sent = injector.join().expect("injector");
    let windows = ev.yield_windows_opened_for_test() - windows_before;
    yield_window_stop(&mut ev);
    let latency = read_at.saturating_duration_since(sent);
    assert_eq!(out, "97", "the key was read");
    assert!(windows >= 1, "Main's yields opened windows for the owner");
    assert!(
        latency < Duration::from_millis(4) + Duration::from_millis(500),
        "the key waited {latency:?}, more than the 4 ms quantum plus slack"
    );
}

/// The file body the r7 B9 twins load: it enters, notifies Main, and parks
/// in `condition-wait` until RELEASED names its thread (or `b9-go` is set).
const B9_PARK_BODY: &str = "(mutex-lock b9-m)
(unwind-protect
    (progn (setq b9-entered (cons (current-thread) b9-entered))
           (condition-notify b9-cv t)
           (while (null (or b9-go (memq (current-thread) b9-released)))
             (condition-wait b9-cv)))
  (mutex-unlock b9-m))";

/// Start a parallel owner that loads FILE; on an error it records the
/// message and returns `failed`.
fn b9_owner_form(file: &str) -> String {
    format!(
        "(neomacs-make-parallel-thread
           (lambda ()
             (condition-case e (progn (load {file:?} nil t) 'loaded)
               (error (mutex-lock b9-m)
                      ;; GNU's data: (error \"Recursive load\" FOUND . IN-PROGRESS),
                      ;; the found file and the four entries already on the list.
                      (setq b9-failed
                            ;; `equal', a primitive: this runtime has no `string=' alias.
                            (cons (list (car e) (car (cdr e)) (length (cdr (cdr e)))
                                        (null (delq nil (mapcar (lambda (f) (null (equal f {file:?})))
                                                                (cdr (cdr e))))))
                                  b9-failed))
                      (condition-notify b9-cv t)
                      (mutex-unlock b9-m)
                      'failed)))
           \"b9-owner\")"
    )
}

fn b9_fixture() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("temp dir");
    let file = dir.path().join("b9-park.el");
    std::fs::write(&file, B9_PARK_BODY).expect("write the parking file");
    let file = file.to_string_lossy().into_owned();
    (dir, file)
}

const B9_PRELUDE: &str = "(progn (setq b9-m (make-mutex) b9-cv (make-condition-variable b9-m)
                                  b9-entered nil b9-failed nil b9-released nil b9-go nil)
                            'ready)";

/// r7 B9 row (d), parallel-owner twin (GNU has no parallel owners; the
/// answer is GNU's for five threads, `oracle_green_threads` row d): five
/// owners load one parking file, and the fifth finds it four times on the
/// World's `Vloads_in_progress` and gets "Recursive load". RED on main
/// 3cf5386bac: each owner's Context counted only its own loads.
#[test]
fn b9_parallel_owners_share_the_recursive_load_count() {
    neovm_eval::test_support::authority::with_parallel_admission_enabled_for_test(|| {
        crate::test_utils::init_test_tracing();
        let (_dir, file) = b9_fixture();
        let mut ctx = crate::test_utils::new_green_context();
        assert_eq!(eval(&mut ctx, B9_PRELUDE), "ready");
        let owner = b9_owner_form(&file);
        let out = eval(
            &mut ctx,
            &format!(
                "(let ((ths (list {owner} {owner} {owner} {owner} {owner})))
                   (mutex-lock b9-m)
                   (while (< (+ (length b9-entered) (length b9-failed)) 5) (condition-wait b9-cv))
                   (setq b9-go t) (condition-notify b9-cv t)
                   (mutex-unlock b9-m)
                   (let ((results (mapcar (function thread-join) ths)))
                     (list (length b9-entered) b9-failed (length (delq 'failed results))
                           (mapcar (function neomacs-thread-parallel-p) ths))))"
            ),
        );
        assert_eq!(out, "(4 ((error \"Recursive load\" 5 t)) 4 (t t t t t))");
    });
}

/// r7 B9 row (g), parallel-owner twin: T1 enters, T2 enters, T1 exits, T2
/// exits. Each exit restores the list its load saw (GNU
/// `record_load_unwind`), so T2's exit brings back T1's finished entry, and
/// of six owners that then load the file only three fit (GNU, green row g:
/// `(3 3)`). A truncate-by-length unwind would fit four.
#[test]
fn b9_parallel_owners_see_the_entry_an_interleaved_unwind_leaves() {
    neovm_eval::test_support::authority::with_parallel_admission_enabled_for_test(|| {
        crate::test_utils::init_test_tracing();
        let (_dir, file) = b9_fixture();
        let mut ctx = crate::test_utils::new_green_context();
        assert_eq!(eval(&mut ctx, B9_PRELUDE), "ready");
        let owner = b9_owner_form(&file);
        let out = eval(
            &mut ctx,
            &format!(
                "(let* ((wait-for (lambda (pred)
                                    (mutex-lock b9-m)
                                    (while (null (funcall pred)) (condition-wait b9-cv))
                                    (mutex-unlock b9-m)))
                        (release (lambda (th)
                                   (mutex-lock b9-m)
                                   (setq b9-released (cons th b9-released))
                                   (condition-notify b9-cv t)
                                   (mutex-unlock b9-m)))
                        (t1 {owner}))
                   (funcall wait-for (lambda () (memq t1 b9-entered)))
                   (let ((t2 {owner}))
                     (funcall wait-for (lambda () (memq t2 b9-entered)))
                     (funcall release t1) (thread-join t1)
                     (funcall release t2) (thread-join t2))
                   (setq b9-entered nil)
                   (let ((ws (list {owner} {owner} {owner} {owner} {owner} {owner})))
                     (funcall wait-for (lambda () (= (+ (length b9-entered) (length b9-failed)) 6)))
                     (let ((n (length b9-entered)) (nf (length b9-failed)))
                       (mutex-lock b9-m) (setq b9-go t) (condition-notify b9-cv t) (mutex-unlock b9-m)
                       (mapcar (function thread-join) ws)
                       (list n nf))))"
            ),
        );
        assert_eq!(out, "(3 3)");
    });
}

/// B9 r2 (lead #22616 B1): a parallel owner's private root walk runs outside
/// the World turn (`ticket_begin` collects `OwnerRoots` before it requests
/// the turn), while the turn holder may be inside `load`, pushing the
/// World-wide `Vloads_in_progress` and, on the way out, restoring the saved
/// head, which drops the last `Arc` of the cell it replaced. The private walk
/// therefore must not read `loads_in_progress` (or any other World inline
/// slot). One owner loads a file in a loop while another loops a World-class
/// call (`current-message`), so each of its ticket begins walks its private
/// roots beside a load.
///
/// Today the window is not reachable: the keeper lends every serial ticket
/// inside its own stop (`driver_core.rs`), and a ticket begin walks while its
/// owner still runs, so no walk overlaps a turn. Under TSan
/// (`-Zsanitizer=thread`) the row is clean with the private walk reading
/// `loads_in_progress` and clean without it. It is a pin for the day turns
/// and owners overlap (Phase 4).
///
/// Both loops are bytecode, as GNU 31.1's `byte-compile` emits them, so the
/// owners are admitted and run their loops in parallel: an interpreted
/// callee would run whole under one ticket, serialized with the other owner.
/// - `b9r-walk` = `(lambda (n) (let (m) (while (> n 0) (setq m
///   (current-message)) (setq n (1- n))) n))`: constant nil, stack-ref 1,
///   constant 0, gtr, goto-if-nil 18, constant current-message, call 0,
///   stack-set 1, stack-ref 1, sub1, stack-set 2, goto 1; 18: stack-ref 1,
///   return.
/// - `b9r-load` = `(lambda (file n) (while (> n 0) (load file nil t) (setq n
///   (1- n))) n)`: dup, constant 0, gtr, goto-if-nil 16, constant load,
///   stack-ref 2, constant nil, constant t, call 3, discard, sub1, goto 0;
///   16: return.
///
/// Each returns its counter, 0 once the loop ran to the end; `b9r-loads`
/// counts the loads the file itself saw.
#[test]
fn b9_parallel_load_unwind_beside_another_owner_s_private_root_walk() {
    neovm_eval::test_support::authority::with_parallel_admission_enabled_for_test(|| {
        crate::test_utils::init_test_tracing();
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("b9-quick.el");
        std::fs::write(&file, "(setq b9r-loads (1+ b9r-loads))").expect("write the load file");
        let file = file.to_string_lossy().into_owned();
        let mut ctx = crate::test_utils::new_green_context();
        let out = eval(
            &mut ctx,
            &format!(
                "(progn
                   (setq b9r-loads 0)
                   (fset 'b9r-bc (lambda (arglist bytes consts depth)
                                   (make-byte-code arglist (apply #'unibyte-string bytes)
                                                   consts depth)))
                   (fset 'b9r-walk
                         (b9r-bc 257 '(192 1 193 86 131 18 0 194 32 178 1 1 83 178 2 130 1 0 1 135)
                                 [nil 0 current-message] 4))
                   (fset 'b9r-load
                         (b9r-bc 514 '(137 192 86 131 16 0 193 2 194 195 35 136 83 130 0 0 135)
                                 [0 load nil t] 6))
                   (let ((loader (neomacs-make-parallel-thread
                                  (b9r-bc 0 '(192 193 194 34 135) (vector 'b9r-load {file:?} 300) 3)
                                  \"b9r-loader\"))
                         (walker (neomacs-make-parallel-thread
                                  (b9r-bc 0 '(192 193 33 135) (vector 'b9r-walk 3000) 2)
                                  \"b9r-walker\")))
                     (list (neomacs-thread-parallel-p loader)
                           (neomacs-thread-parallel-p walker)
                           (thread-join loader) (thread-join walker) b9r-loads)))"
            ),
        );
        assert_eq!(out, "(t t 0 0 300)");
    });
}
