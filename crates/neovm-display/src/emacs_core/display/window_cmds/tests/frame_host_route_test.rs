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
