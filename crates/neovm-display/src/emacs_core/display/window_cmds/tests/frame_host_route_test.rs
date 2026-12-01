//! S3b.1 class 2a: a Green worker's frame property changes reach the native
//! window. GNU runs these primitives on any thread (frame.c, xfns.c,
//! xterm.c: no thread test); in Neomacs only main holds the display host,
//! so a worker's host call crosses to main as a typed `FrameHostRequest`
//! over the C4b host-service hop. Before class 2a the worker changed only
//! the Lisp frame model and the host call was skipped.

use super::RecordingDisplayHost;
use crate::window::{DisplayFrameManagerExt, FrameFullscreen, FrameVisibility};
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::print::print_value;
use neovm_value::value::Value;

/// A hosted Green World: a GUI root frame, the Green runtime started, then
/// the recording host attached (cut-4b activation, as the hosted harness
/// does), so workers route host calls.
fn hosted() -> (
    Context,
    RecordingDisplayHost,
    neovm_value::display_vocab::FrameId,
) {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let root = ev.frame_manager_mut().create_frame("Root", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(root)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut ev)
        .expect("green runtime starts");
    let host = RecordingDisplayHost::new();
    ev.set_display_host(Box::new(host.clone()));
    (ev, host, root)
}

fn on_worker(ev: &mut Context, form: &str) -> String {
    let wrapped = format!(
        "(thread-join (make-thread (lambda () \
           (condition-case e (progn {form} 'ok) (error (list 'err (car (cdr e))))))))"
    );
    match ev.eval_str(&wrapped) {
        Ok(value) => print_value(&value),
        Err(error) => format!("ERR {error:?}"),
    }
}

#[test]
fn a_worker_moves_the_native_window() {
    let (mut ev, host, root) = hosted();
    assert_eq!(on_worker(&mut ev, "(set-frame-position nil 120 80)"), "ok");
    assert_eq!(*host.positions.borrow(), vec![(root, 120, 80)]);
}

#[test]
fn a_worker_changes_native_visibility_fullscreen_and_focus() {
    let (mut ev, host, root) = hosted();
    assert_eq!(
        on_worker(
            &mut ev,
            "(progn (make-frame-invisible nil t) (make-frame-visible) \
                    (modify-frame-parameters nil '((fullscreen . maximized))) \
                    (x-focus-frame nil t))"
        ),
        "ok"
    );
    assert_eq!(
        *host.visibility_changes.borrow(),
        vec![
            (root, FrameVisibility::Invisible),
            (root, FrameVisibility::Visible)
        ]
    );
    assert_eq!(
        *host.fullscreen_changes.borrow(),
        vec![(root, FrameFullscreen::Maximized)]
    );
    assert_eq!(*host.focus_requests.borrow(), vec![(root, true)]);
}

/// The `frame-alpha-lower-limit` store hook is not routed (it runs inside
/// the variable store, where an owner cannot park); each alpha request
/// carries the current limit, so the native alpha is clamped correctly.
#[test]
fn a_worker_sets_native_alpha() {
    let (mut ev, host, root) = hosted();
    assert_eq!(
        on_worker(&mut ev, "(modify-frame-parameters nil '((alpha . 0.5)))"),
        "ok"
    );
    assert_eq!(
        host.alpha_operations
            .borrow()
            .iter()
            .map(|(frame, _, _)| *frame)
            .collect::<Vec<_>>(),
        vec![root]
    );
}

/// A host refusal crosses back as the direct body's exact `(error MESSAGE)`.
#[test]
fn a_worker_sees_the_hosts_error_like_main() {
    let (mut ev, host, _root) = hosted();
    host.fail_focus_sync.set(true);
    let main = match ev.eval_str("(condition-case e (x-focus-frame nil) (error (car (cdr e))))") {
        Ok(value) => print_value(&value),
        Err(error) => format!("ERR {error:?}"),
    };
    let worker = on_worker(&mut ev, "(x-focus-frame nil)");
    assert_eq!(worker, format!("(err {main})"));
}

/// Identity: the same forms on main and on a worker reach the host with
/// the same arguments, in the same order (one World; records cleared
/// between the two runs).
#[test]
fn main_and_a_worker_make_the_same_host_calls() {
    let forms = "(progn (set-frame-position nil 10 20) \
                        (modify-frame-parameters nil '((fullscreen . fullboth))) \
                        (x-focus-frame nil))";
    let (mut ev, host, _) = hosted();
    ev.eval_str(forms).expect("main forms");
    let on_main = (
        host.positions.take(),
        host.fullscreen_changes.take(),
        host.focus_requests.take(),
    );
    assert_eq!(on_worker(&mut ev, forms), "ok");
    let on_worker_thread = (
        host.positions.take(),
        host.fullscreen_changes.take(),
        host.focus_requests.take(),
    );
    assert!(!on_main.0.is_empty() && !on_main.1.is_empty() && !on_main.2.is_empty());
    assert_eq!(on_worker_thread, on_main);
}

// S3b.1 class 2b: native resizes. The resize functions run under a split
// borrow of the frame model, so a worker's request is deferred and sent over
// the hop when the borrow ends (`with_frame_resize_host`).

fn resized_sizes(host: &RecordingDisplayHost) -> Vec<(u64, u32, u32)> {
    host.resized
        .borrow()
        .iter()
        .map(|request| (request.frame_id.0, request.width, request.height))
        .collect()
}

const RESIZE_FORMS: &str = "(progn (set-frame-size nil 60 20) \
                                   (set-frame-width nil 70) \
                                   (set-frame-height nil 25) \
                                   (modify-frame-parameters nil '((width . 50) (height . 15))))";

/// The native requests the same forms make from a fresh hosted World: main
/// and a worker each run them on their own World (one Context per test
/// thread), and both must produce exactly these.
fn expected_resizes(root: neovm_value::display_vocab::FrameId) -> Vec<(u64, u32, u32)> {
    vec![
        (root.0, 512, 320),
        (root.0, 592, 600),
        (root.0, 832, 400),
        (root.0, 432, 240),
    ]
}

#[test]
fn main_resizes_the_native_window() {
    let (mut ev, host, root) = hosted();
    ev.eval_str(RESIZE_FORMS).expect("main forms");
    assert_eq!(resized_sizes(&host), expected_resizes(root));
}

#[test]
fn a_worker_resizes_the_native_window_like_main() {
    let (mut ev, host, root) = hosted();
    assert_eq!(on_worker(&mut ev, RESIZE_FORMS), "ok");
    assert_eq!(resized_sizes(&host), expected_resizes(root));
}

/// A refused native resize signals the host's error on the worker exactly
/// as on main, and restores the frame's previous pending resize.
#[test]
fn a_refused_worker_resize_signals_and_restores_the_pending_resize() {
    let (mut ev, host, root) = hosted();
    host.fail_resize().set(true);
    let pending_before = ev
        .frame_manager()
        .get(root)
        .map(|frame| frame.pending_gui_resize);
    let main =
        match ev.eval_str("(condition-case e (set-frame-size nil 61 21) (error (car (cdr e))))") {
            Ok(value) => print_value(&value),
            Err(error) => format!("ERR {error:?}"),
        };
    let worker = on_worker(&mut ev, "(set-frame-size nil 62 22)");
    assert_eq!(worker, format!("(err {main})"));
    assert_eq!(
        ev.frame_manager()
            .get(root)
            .map(|frame| frame.pending_gui_resize),
        pending_before
    );
}

// `frame-alpha-lower-limit`: GNU reads the variable inside
// x_set_frame_alpha (xterm.c:6954) on every alpha set and focus
// (un)highlight. Recorded on the attested GNU 31.1 oracle
// (tmp/v10x/r5-gnu-oracle/forms/alpha-*.el, a real focus change between two
// frames, `_NET_WM_WINDOW_OPACITY` read back): a worker's `setq` of the
// variable to 50 clamps the next unhighlight to 0.5 in 6/6 runs; a worker
// that let-binds it to 50 and parks in `read-event` gives 0.2 (5/6) or 0.5
// (1/6), by which thread services the X event. Neomacs applies alpha on the
// render thread from the World cell every owner's store writes.

/// The limit cell as the display sees it, read by `r9-limit-now` on the
/// calling Lisp thread while that thread runs (main is parked in
/// `thread-join`, so no main-side resync can have published it). Each row
/// is its own nextest process, so the static is per row.
static OBSERVED_CELL: std::sync::OnceLock<std::sync::Arc<std::sync::atomic::AtomicU32>> =
    std::sync::OnceLock::new();

fn r9_limit_now(_ctx: &mut Context) -> neovm_value::error::EvalResult {
    let limit = OBSERVED_CELL
        .get()
        .map(|cell| f32::from_bits(cell.load(std::sync::atomic::Ordering::Acquire)))
        .unwrap_or(-1.0);
    Ok(Value::fixnum((limit * 100.0).round() as i64))
}

/// `hosted()` with `r9-limit-now` registered before the Green start.
fn hosted_with_limit_probe() -> (Context, RecordingDisplayHost) {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    ev.register_subr(neovm_eval::emacs_core::subr::SubrSpec::fixed0(
        "r9-limit-now",
        r9_limit_now,
    ));
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let root = ev.frame_manager_mut().create_frame("Root", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(root)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut ev)
        .expect("green runtime starts");
    let host = RecordingDisplayHost::new();
    ev.set_display_host(Box::new(host.clone()));
    let cell = host
        .alpha_limit_cell
        .borrow()
        .clone()
        .expect("the limit cell is attached with the host");
    OBSERVED_CELL.set(cell).expect("one row per process");
    (ev, host)
}

#[test]
fn a_worker_setq_of_the_alpha_lower_limit_reaches_the_display() {
    let (mut ev, host) = hosted_with_limit_probe();
    assert_eq!(host.alpha_limit(), Some(0.2));
    let value = ev
        .eval_str(
            "(thread-join (make-thread (lambda () \
               (setq frame-alpha-lower-limit 50) (r9-limit-now))))",
        )
        .map(|value| print_value(&value))
        .unwrap_or_else(|error| format!("ERR {error:?}"));
    // Seen by the display while the worker still runs, and afterwards.
    assert_eq!(value, "50");
    assert_eq!(host.alpha_limit(), Some(0.5));
}

/// A worker's let-binding is in effect for the display while the worker is
/// inside it (one of GNU's outcomes for a focus change serviced then), and
/// the global value is back after the unwind.
#[test]
fn a_workers_let_bound_alpha_lower_limit_is_restored_on_unwind() {
    let (mut ev, host) = hosted_with_limit_probe();
    let value = ev
        .eval_str(
            "(thread-join (make-thread (lambda () \
               (let ((frame-alpha-lower-limit 50)) (r9-limit-now)))))",
        )
        .map(|value| print_value(&value))
        .unwrap_or_else(|error| format!("ERR {error:?}"));
    assert_eq!(value, "50");
    assert_eq!(host.alpha_limit(), Some(0.2));
}
