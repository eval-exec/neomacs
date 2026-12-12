//! C4b-redisplay R4: a Green worker's `redisplay` runs on the worker, with
//! the worker's dynamic context, and returns at once while another owner's
//! display is in progress.
//!
//! GNU contract (xdisp.c at the pinned commit): `redisplay_internal` has no
//! thread check and returns early on the global `redisplaying_p` (:17369,
//! set at :17405, cleared by `unwind_redisplay` at :18264);
//! `prepare_menu_bars` calls `pre-redisplay-function` on the current thread
//! (:14242-14258). The frontend here is a recording seam, not the real
//! renderer.
use crate::emacs_core::eval::Context;
use crate::emacs_core::eval::RedisplayMiniGeometryRequest;
use crate::emacs_core::eval::redisplay_hooks::RedisplayMiniGeometrySource;
use crate::emacs_core::print::print_value;
use neovm_edit::emacs_core::display_metrics::WindowId;
use neovm_value::display_vocab::FrameId;
use neovm_value::value::Value;
use std::sync::Mutex;
use std::thread::ThreadId;

// Each nextest row runs in its own process, so the static is per row.
static FRONTEND_THREADS: Mutex<Vec<ThreadId>> = Mutex::new(Vec::new());

fn frontend_runs() -> Vec<ThreadId> {
    FRONTEND_THREADS.lock().unwrap().clone()
}

fn record_frontend_pass() {
    FRONTEND_THREADS
        .lock()
        .unwrap()
        .push(std::thread::current().id());
}

/// A started Green World whose `pre-redisplay-function` records the binding
/// of `r4-v` and whether it runs on the main thread.
fn green_with_recording_hook() -> Context {
    started_green(|_| ())
}

/// A started Green World with the recording hook. REGISTER runs on the
/// Context before the runtime starts (subrs must exist before Green captures
/// the subr tables); a fixture policy guard held by the caller reaches the
/// workers through the Green bootstrap.
fn started_green(register: impl FnOnce(&mut Context)) -> Context {
    crate::test_utils::init_test_tracing();
    // The full bootstrap: the GNU forms use subr.el (`push`, `when`, `not`).
    let mut main = crate::test_utils::runtime_startup_context();
    // These tests model a live non-initial frame with a frontend redisplay
    // callback (like `worker_redisplay_retry_test::fixture`), not GNU's
    // skipped batch initial frame (`xdisp.c:17375-17378`).
    if let Some(frame_id) = main.frame_manager().selected_frame().map(|f| f.id)
        && let Some(frame) = main.frame_manager_mut().get_mut(frame_id)
    {
        frame.initial = false;
    }
    register(&mut main);
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut main)
        .expect("start the Green runtime");
    main.eval_str(
        "(progn (defvar r4-v 'main) (defvar r4-seen nil) \
                (setq pre-redisplay-function \
                      (lambda (_windows) \
                        (setq r4-seen (cons (list r4-v (eq (current-thread) main-thread)) \
                                            r4-seen)))))",
    )
    .unwrap();
    main
}

const WORKER_REDISPLAY: &str =
    "(thread-join (make-thread (lambda () (let ((r4-v 'worker)) (redisplay t)))))";

#[test]
fn a_worker_redisplay_runs_its_hooks_and_the_frontend_on_the_worker() {
    let mut main = green_with_recording_hook();
    main.install_frontend_redisplay_painting(|_| record_frontend_pass());
    let value = main.eval_str(WORKER_REDISPLAY).unwrap();
    assert_eq!(
        print_value(&value).into_lisp_text(),
        "t",
        "a worker's (redisplay t) returns t"
    );
    // The hook saw the worker's let-binding and current thread (GNU: the
    // worker's dynamic context), not main's.
    let seen = main.eval_str("r4-seen").unwrap();
    assert_eq!(print_value(&seen).into_lisp_text(), "((worker nil))");
    // The frontend pass ran once, on the worker's OS thread.
    let runs = frontend_runs();
    assert_eq!(runs.len(), 1, "one frontend pass");
    assert_ne!(runs[0], std::thread::current().id(), "not on main's thread");
}

#[test]
fn a_worker_redisplay_returns_before_its_hooks_while_main_redisplays() {
    let mut main = green_with_recording_hook();
    // Main's frontend pass yields to a worker that asks for a redisplay:
    // GNU's `redisplaying_p` early return, before `pre-redisplay-function`.
    main.install_frontend_redisplay_painting(|eval| {
        record_frontend_pass();
        let value = eval.eval_str(WORKER_REDISPLAY).unwrap();
        assert_eq!(print_value(&value).into_lisp_text(), "t");
    });
    main.eval_str("(redisplay t)").unwrap();
    let seen = main.eval_str("r4-seen").unwrap();
    assert_eq!(
        print_value(&seen).into_lisp_text(),
        "((main t))",
        "only main's own redisplay ran the hook"
    );
    assert_eq!(frontend_runs().len(), 1, "the worker drew nothing");
    // The marker was released: a later worker redisplay runs its hooks.
    // (Its paint may be skipped: the World's last redisplay signature is
    // main's, and nothing visible changed since.)
    main.install_frontend_redisplay_painting(|_| record_frontend_pass());
    main.eval_str(WORKER_REDISPLAY).unwrap();
    let seen = main.eval_str("(car r4-seen)").unwrap();
    assert_eq!(print_value(&seen).into_lisp_text(), "(worker nil)");
}

#[test]
fn a_worker_redisplay_returns_before_its_hooks_while_main_prepares() {
    let mut main = green_with_recording_hook();
    main.install_frontend_redisplay_painting(|_| record_frontend_pass());
    // Main's mini/echo preparation (outside any redisplay) parks in Lisp
    // while a worker redisplays: display is busy, so the worker returns
    // before any hook or signature work.
    main.install_frontend_redisplay_prepare(|eval, _| {
        eval.eval_str(WORKER_REDISPLAY).unwrap();
        Ok(Value::NIL)
    });
    let buffer = main.edit.buffers.current_buffer_id().expect("a buffer");
    let request = RedisplayMiniGeometryRequest {
        frame: FrameId(1),
        window: WindowId(1),
        buffer,
        source: RedisplayMiniGeometrySource::EchoArea,
        exact: false,
    };
    let mut prepare = main.redisplay_prepare_fn.take().expect("the prepare seam");
    prepare(&mut main, request).unwrap();
    main.redisplay_prepare_fn = Some(prepare);
    let seen = main.eval_str("r4-seen").unwrap();
    assert_eq!(
        print_value(&seen).into_lisp_text(),
        "nil",
        "the worker ran no hook"
    );
    assert!(frontend_runs().is_empty(), "the worker drew nothing");
}

// ---------------------------------------------------------------------------
// R4 r2 rows (review #17388).

use crate::emacs_core::eval::RedisplayOutcome;
use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

static ENGINE_HELD: AtomicBool = AtomicBool::new(false);
static PAINTS: AtomicUsize = AtomicUsize::new(0);

/// B1 under the DEFAULT legacy policy: main's redisplay passes the entry
/// checks, its `pre-redisplay-function` yields, a worker takes the display
/// (here: the engine held by its parked query, `ENGINE_HELD`) and parks; main
/// resumes and its frontend reports Busy. Main must not record that frame as
/// displayed: a later NON-forced redisplay still paints.
#[test]
fn a_busy_pass_is_not_recorded_and_the_next_redisplay_paints() {
    let mut main = started_green(|main| {
        main.register_subr(SubrSpec::new(
            "r4-hold-engine",
            NativeFn::ContextVec(hold_engine),
            SubrArity::new(1, Some(1)),
        ));
    });
    main.install_frontend_redisplay(|_| {
        if ENGINE_HELD.load(Ordering::SeqCst) {
            RedisplayOutcome::Busy
        } else {
            PAINTS.fetch_add(1, Ordering::SeqCst);
            RedisplayOutcome::Painted
        }
    });
    main.eval_str(
        "(progn (defvar r4-held nil) (defvar r4-release nil) \
                (setq pre-redisplay-function \
                      (lambda (_w) \
                        (when (eq (current-thread) main-thread) \
                          (setq pre-redisplay-function nil) \
                          (setq r4-worker \
                                (make-thread (lambda () \
                                               (r4-hold-engine t) (setq r4-held t) \
                                               (while (null r4-release) (thread-yield)) \
                                               (r4-hold-engine nil)))) \
                          (while (null r4-held) (thread-yield))))) \
                (defvar r4-worker nil))",
    )
    .unwrap();
    main.eval_str("(redisplay t)").unwrap();
    assert_eq!(
        PAINTS.load(Ordering::SeqCst),
        0,
        "the busy pass painted nothing"
    );
    main.eval_str("(progn (setq r4-release t) (thread-join r4-worker))")
        .unwrap();
    // Nothing changed in Lisp since; GNU would still owe the frame.
    main.eval_str("(redisplay)").unwrap();
    assert_eq!(
        PAINTS.load(Ordering::SeqCst),
        1,
        "the non-forced redisplay still paints the frame the busy pass owed"
    );
}

fn hold_engine(_context: &mut Context, args: Vec<Value>) -> crate::emacs_core::error::EvalResult {
    ENGINE_HELD.store(!args[0].is_nil(), Ordering::SeqCst);
    Ok(Value::T)
}

/// The GNU row-3 form (`tmp/v10x/r5-gnu-oracle/forms/row3-yield-warm.el`),
/// verbatim: the WORKER parks in its `pre-redisplay-function` (no seam is lent
/// yet) and main's `(redisplay t)` must return at once without its hook.
/// GNU 31.1 recorded `(worker-pre (worker-parked t) (main-redisplay t)
/// (worker-redisplay t))`. Fails without `WorldRedisplayScope`.
#[test]
fn main_returns_early_while_a_worker_is_parked_in_its_pre_redisplay_hook() {
    let mut main = started_green(|_| ());
    main.install_frontend_redisplay_painting(|_| record_frontend_pass());
    // The GNU recording, verbatim.
    let form = r#"(progn
  (redisplay t) (redisplay t)
  (defvar r5-log nil)
  (defvar r5-in nil)
  (defvar r5-go nil)
  (setq r5-log nil r5-in nil r5-go nil)
  (setq pre-redisplay-function
        (lambda (_w)
          (if (eq (current-thread) main-thread)
              (push 'main-pre r5-log)
            (push 'worker-pre r5-log)
            (setq r5-in t)
            (while (not r5-go) (thread-yield)))))
  (let ((w (make-thread (lambda ()
                          (force-mode-line-update t)
                          (push (list 'worker-redisplay (redisplay t)) r5-log)))))
    (let ((n 0))
      (while (and (not r5-in) (< n 10000)) (thread-yield) (setq n (1+ n))))
    (push (list 'worker-parked r5-in) r5-log)
    (force-mode-line-update t)
    (push (list 'main-redisplay (redisplay t)) r5-log)
    (setq r5-go t)
    (thread-join w)
    (setq pre-redisplay-function nil)
    (reverse r5-log)))"#;
    let value = main.eval_str(form).unwrap();
    assert_eq!(
        print_value(&value).into_lisp_text(),
        "(worker-pre (worker-parked t) (main-redisplay t) (worker-redisplay t))"
    );
}

/// A redisplay that leaves by a non-local exit clears the World marker: the
/// next owner's redisplay runs its hooks. GNU-hooks policy, where a `throw`
/// out of `pre-redisplay-function` leaves redisplay (GNU `dsafe_calln`
/// catches errors, not throws).
#[test]
fn a_redisplay_left_by_a_throw_releases_the_marker() {
    let mut main = started_green(|_| ());
    main.install_frontend_redisplay_painting(|_| record_frontend_pass());
    let thrown = main
        .eval_str(
            "(catch 'r4-out \
               (let ((pre-redisplay-function (lambda (_w) (throw 'r4-out 'thrown)))) \
                 (redisplay t)))",
        )
        .unwrap();
    assert_eq!(print_value(&thrown).into_lisp_text(), "thrown");
    main.eval_str(WORKER_REDISPLAY).unwrap();
    let seen = main.eval_str("(car r4-seen)").unwrap();
    assert_eq!(
        print_value(&seen).into_lisp_text(),
        "(worker nil)",
        "the marker was released"
    );
}

/// A worker redisplay runs its hooks under the GNU transaction path.
#[test]
fn a_worker_redisplay_runs_its_hooks_under_the_gnu_policy() {
    let mut main = started_green(|_| ());
    main.install_frontend_redisplay_painting(|_| record_frontend_pass());
    main.eval_str(
        "(progn (defvar r4-args nil) \
                (setq pre-redisplay-function \
                      (lambda (_windows) \
                        (setq r4-args (cons (list r4-v (eq (current-thread) main-thread)) \
                                            r4-args)))))",
    )
    .unwrap();
    let value = main.eval_str(WORKER_REDISPLAY).unwrap();
    assert_eq!(print_value(&value).into_lisp_text(), "t");
    let seen = main.eval_str("r4-args").unwrap();
    assert_eq!(print_value(&seen).into_lisp_text(), "((worker nil))");
}

/// GNU `call_debugger` clears `redisplaying_p` (eval.c:301-305): a debugger
/// entered from main's `pre-redisplay-function` (before any display seam is
/// lent) lets another owner redisplay with its hooks. Fails without the
/// release (the World marker would still name main).
#[test]
fn the_debugger_releases_the_redisplay_marker() {
    let mut main = started_green(|main| {
        main.register_subr(SubrSpec::new(
            "r4-enter-debugger",
            NativeFn::ContextVec(enter_debugger),
            SubrArity::new(0, Some(0)),
        ));
    });
    main.install_frontend_redisplay_painting(|_| record_frontend_pass());
    main.eval_str(
        "(progn (defvar r4-debugged nil) \
                (defvar r4-may-continue 'unset) \
                (setq debugger \
                      (lambda (&rest _) \
                        (setq r4-may-continue debugger-may-continue) \
                        (setq r4-debugged \
                              (thread-join (make-thread (lambda () (let ((r4-v 'worker)) (redisplay t)))))) \
                        nil)) \
                (setq pre-redisplay-function \
                      (lambda (_w) \
                        (setq r4-seen (cons (list r4-v (eq (current-thread) main-thread)) r4-seen)) \
                        (when (and (eq (current-thread) main-thread) (null r4-debugged)) \
                          (r4-enter-debugger)))))",
    )
    .unwrap();
    // GNU eval.c:326-330: continuing from a debugger entered during redisplay
    // after a nested redisplay incremented `redisplay_counter` throws to
    // `top-level` so the interrupted outer pass cannot resume with stale state.
    let outcome = main
        .eval_str("(catch 'top-level (redisplay t) 'finished)")
        .unwrap();
    assert_eq!(
        print_value(&outcome).into_lisp_text(),
        "nil",
        "continuing after a nested redisplay must abort the outer pass to top-level"
    );
    assert_eq!(
        print_value(&main.eval_str("r4-may-continue").unwrap()).into_lisp_text(),
        "nil",
        "debugger-may-continue is nil when entered during redisplay"
    );
    let seen = main.eval_str("(reverse r4-seen)").unwrap();
    assert_eq!(
        print_value(&seen).into_lisp_text(),
        "((main t) (worker nil))",
        "the worker's redisplay ran its hook inside main's debugger"
    );
    assert_eq!(
        print_value(&main.eval_str("r4-debugged").unwrap()).into_lisp_text(),
        "t"
    );
}

fn enter_debugger(
    context: &mut Context,
    _args: Vec<Value>,
) -> crate::emacs_core::error::EvalResult {
    context.call_debugger(vec![Value::symbol("debug")])
}

fn redisplay_transaction_active_p(
    context: &mut Context,
    _args: Vec<Value>,
) -> crate::emacs_core::error::EvalResult {
    Ok(Value::bool_val(context.gnu_redisplay_transaction_active()))
}

/// B2 concurrency regression: when main enters `call_debugger` during its
/// redisplay, a worker starts a redisplay and parks mid-pass, and main
/// continues from the debugger (aborting main's outer `RedisplayTransaction`
/// via `top-level`), main's `RedisplayTransaction::drop` MUST NOT clear the
/// worker's active transaction marker. When the worker resumes, it still sees
/// `gnu_redisplay_transaction_active() == true`, and a nested `(redisplay t)`
/// from its own `pre-redisplay-function` returns immediately without recursing.
#[test]
fn main_debugger_abort_does_not_clear_parked_workers_active_transaction() {
    let mut main = started_green(|main| {
        main.register_subr(SubrSpec::new(
            "r4-enter-debugger",
            NativeFn::ContextVec(enter_debugger),
            SubrArity::new(0, Some(0)),
        ));
        main.register_subr(SubrSpec::new(
            "r4-tx-active-p",
            NativeFn::ContextVec(redisplay_transaction_active_p),
            SubrArity::new(0, Some(0)),
        ));
    });
    main.install_frontend_redisplay_painting(|_| record_frontend_pass());
    let form = r#"(progn
      (defvar b2-worker nil)
      (defvar b2-w-parked nil)
      (defvar b2-w-go nil)
      (defvar b2-w-pre-calls 0)
      (defvar b2-w-active-after-main-drop 'unset)
      (defvar b2-entered nil)
      (setq debugger
            (lambda (&rest _)
              (setq b2-worker
                    (make-thread
                     (lambda ()
                       (let ((r4-v 'worker))
                         (redisplay t)))))
              (while (not b2-w-parked)
                (thread-yield))
              'dbg-continue))
      (setq pre-redisplay-function
            (lambda (_w)
              (if (eq (current-thread) main-thread)
                  (unless b2-entered
                    (setq b2-entered t)
                    (r4-enter-debugger))
                (setq b2-w-pre-calls (1+ b2-w-pre-calls))
                (when (= b2-w-pre-calls 1)
                  (setq b2-w-parked t)
                  (while (not b2-w-go)
                    (thread-yield))
                  (setq b2-w-active-after-main-drop (r4-tx-active-p))
                  ;; Must NOT recurse if active remained owned by worker.
                  (let ((inhibit-redisplay nil))
                    (redisplay t))))))
      (let ((outer (catch 'top-level (redisplay t) 'finished)))
        (setq b2-w-go t)
        (thread-join b2-worker)
        (list :outer outer
              :w-pre-calls b2-w-pre-calls
              :w-active-after-drop b2-w-active-after-main-drop
              :active-after-join (r4-tx-active-p))))"#;
    let value = main.eval_str(form).unwrap();
    assert_eq!(
        print_value(&value).into_lisp_text(),
        "(:outer nil :w-pre-calls 1 :w-active-after-drop t :active-after-join nil)",
        "main's unwound transaction must not clear the parked worker's active owner"
    );
}

/// R4 review SF2: the recursive-edit / minibuffer entry
/// (`run_exit_wrapped_command_loop`, GNU `recursive_edit_1` keyboard.c:739)
/// releases the World redisplay marker. Main's `pre-redisplay-function`
/// enters `recursive-edit`; the first command inside it has a worker
/// redisplay (its hook must run: the marker no longer names main), the
/// second exits the recursive edit, and `dsafe__call` aborts the interrupted
/// outer pass to `top-level` because `redisplay_counter` changed.
#[test]
fn a_recursive_edit_inside_main_redisplay_releases_the_marker() {
    let mut main = started_green(|_| ());
    main.install_frontend_redisplay_painting(|_| record_frontend_pass());
    main.eval_str(
        "(progn
           (defvar r4-entered nil)
           (global-set-key [f12]
             (lambda () (interactive)
               (thread-join (make-thread (lambda () (let ((r4-v 'worker)) (redisplay t)))))))
           (setq pre-redisplay-function
                 (lambda (_w)
                   (setq r4-seen (cons (list r4-v (eq (current-thread) main-thread)) r4-seen))
                   (when (and (eq (current-thread) main-thread) (null r4-entered))
                     (setq r4-entered t)
                     (setq unread-command-events
                           (list 'f12 (aref (kbd \"C-M-c\") 0)))
                     (recursive-edit)))))",
    )
    .unwrap();
    main.command_loop_mut().recursive_depth = 1;
    let outcome = main
        .eval_str("(catch 'top-level (redisplay t) 'finished)")
        .unwrap();
    assert_eq!(
        print_value(&outcome).into_lisp_text(),
        "nil",
        "dsafe__call must abort the interrupted outer pass to top-level after nested redisplay"
    );
    let seen = main.eval_str("(reverse r4-seen)").unwrap();
    assert_eq!(
        print_value(&seen).into_lisp_text(),
        "((main t) (worker nil))",
        "inside main's recursive edit the worker's redisplay ran its hook"
    );
}
