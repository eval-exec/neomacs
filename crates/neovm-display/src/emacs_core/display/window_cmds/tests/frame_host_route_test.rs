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
    assert_eq!(
        *host.positions.borrow(),
        vec![(root, neomacs_display_protocol::WindowPlacement::at(120, 80))]
    );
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
    assert_eq!(
        *host.focus_requests.borrow(),
        vec![(
            neovm_eval::emacs_core::eval::GuiFrameFocusTarget::TopLevel(root),
            neovm_eval::emacs_core::eval::GuiFrameFocusActivation::ActivateNoRaise,
        )]
    );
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

// S3b.1 class 3a: frame deletion and display connections. GNU delete_frame
// (frame.c) destroys the native window and x-open-connection (xfns.c)
// opens the display on the calling thread; no thread test.

/// A hosted World whose host hosts the `wayland-0` connection.
fn hosted_with_connection() -> (Context, RecordingDisplayHost) {
    let mut host = RecordingDisplayHost::new();
    host.connection = Some(
        neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::Wayland,
            "wayland-0",
        )
        .expect("valid display name"),
    );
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
    ev.set_display_host(Box::new(host.clone()));
    (ev, host)
}

fn on_main(ev: &mut Context, form: &str) -> String {
    match ev.eval_str(form) {
        Ok(value) => print_value(&value),
        Err(error) => format!("ERR {error:?}"),
    }
}

fn frame_id_of(ev: &mut Context, symbol: &str) -> neovm_value::display_vocab::FrameId {
    let value = ev.eval_str(symbol).expect("frame variable");
    neovm_value::display_vocab::FrameId(value.as_frame_id().expect("a frame"))
}

/// A worker's `delete-frame` releases the native window as main's does:
/// the opacity state, then the top-level window.
#[test]
fn a_worker_deletes_a_native_frame_like_main() {
    let (mut ev, host) = hosted_with_connection();
    on_main(
        &mut ev,
        "(setq f2 (x-create-frame '((name . \"two\"))) \
               f3 (x-create-frame '((name . \"three\"))))",
    );
    let (f2, f3) = (frame_id_of(&mut ev, "f2"), frame_id_of(&mut ev, "f3"));
    assert_eq!(
        on_main(&mut ev, "(progn (delete-frame f2) (frame-live-p f2))"),
        "nil"
    );
    assert_eq!(
        on_worker(&mut ev, "(progn (delete-frame f3) (frame-live-p f3))"),
        "ok"
    );
    assert_eq!(on_main(&mut ev, "(frame-live-p f3)"), "nil");
    assert_eq!(*host.destroyed_gui_frames.borrow(), vec![f2, f3]);
    assert_eq!(*host.retired_alpha.borrow(), vec![f2, f3]);
}

/// GNU delete_frame runs no QUIT in its native part: a quit that reaches a
/// worker's delete-frame hop (here the first one, the focus-redirect sync)
/// suppresses nothing. Every native call runs exactly once, the frame is
/// deleted, and the quit is delivered at the next QUIT check (or is still
/// pending in `quit-flag`).
#[test]
fn a_quit_during_a_workers_frame_release_keeps_the_release() {
    use neovm_eval::test_support::authority::{
        HostInterruptionForTest, interrupt_next_host_call_for_test,
    };
    let (mut ev, host) = hosted_with_connection();
    on_main(&mut ev, "(setq f2 (x-create-frame '((name . \"two\"))))");
    let f2 = frame_id_of(&mut ev, "f2");
    interrupt_next_host_call_for_test(&ev, HostInterruptionForTest::Quit);
    let delivered = on_main(
        &mut ev,
        "(thread-join (make-thread (lambda () \
           (condition-case nil (progn (delete-frame f2) (list 'returned quit-flag)) \
             (quit 'quit-delivered)))))",
    );
    assert!(
        delivered == "quit-delivered" || delivered == "(returned t)",
        "the quit stays pending: {delivered}"
    );
    assert_eq!(on_main(&mut ev, "(frame-live-p f2)"), "nil");
    assert_eq!(*host.retired_alpha.borrow(), vec![f2]);
    assert_eq!(*host.destroyed_gui_frames.borrow(), vec![f2]);
}

/// `x-open-connection` on a worker asks main's host whether it has the
/// display, and hands it the resource string, as on main.
#[test]
fn a_workers_x_open_connection_matches_main() {
    let form = "(let ((x-resource-name \"neo-test\")) \
                  (list (x-open-connection \"wayland-0\" \"Emacs.font: Neo\") \
                        (condition-case e (x-open-connection \"other\") (error (car (cdr e))))))";
    let (mut ev, host) = hosted_with_connection();
    let main = on_main(&mut ev, form);
    assert_eq!(main, "(nil \"Display other can’t be opened\")");
    let worker = on_main(
        &mut ev,
        &format!("(thread-join (make-thread (lambda () {form})))"),
    );
    assert_eq!(worker, main);
    assert_eq!(
        *host.resource_databases.borrow(),
        vec!["Emacs.font: Neo".to_owned(), "Emacs.font: Neo".to_owned()]
    );
    // The Wayland connection hands the toolkit `x-resource-name` as is
    // (pgtkterm.c pgtk_term_init), from main and from the worker alike.
    let identities = host.window_identities.borrow();
    assert_eq!(identities.len(), 2, "{identities:?}");
    assert_eq!(identities[0], identities[1]);
    assert_eq!(identities[0].0, "neo-test");
}

/// S3b.3 class 3a: a hosted Green worker can open a daemon's first graphical
/// connection over C4b `FrameHostRequest::GraphicalConnectionIdentity` +
/// `SharedHandle<GraphicalDisplayIdentityPayload>`, transitioning
/// `TERMINAL_ID` to `WindowSystem`, publishing the worker's own dynamic
/// `x-resource-name`/`x-resource-class` without clobbering main's `let`,
/// preserving exact `Arc<GraphicalConnection>` shared state, and matching
/// GNU 31.1 `text-quoting-style` on foreign-display refusals.
#[test]
fn a_daemon_workers_first_graphical_connection_opens_and_shares_identity() {
    use crate::emacs_core::terminal::pure::{
        TERMINAL_ID, TerminalOutputMethod, live_terminal_output_method_for_id,
        reset_terminal_thread_locals,
    };
    let host_identity = neomacs_display_protocol::GraphicalDisplayIdentity::named(
        neomacs_display_protocol::GraphicalBackend::Wayland,
        "wayland-0",
    )
    .expect("valid display name");
    let mut host = RecordingDisplayHost::new();
    host.connection = Some(host_identity.clone());
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    reset_terminal_thread_locals();
    ev.configure_daemon(None, None);
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut ev)
        .expect("green runtime starts");
    ev.set_display_host(Box::new(host.clone()));

    // Foreign display refusal matches GNU 31.1 across text-quoting-style
    // settings and leaves TERMINAL_ID as Initial.
    let foreign_curve = "(thread-join (make-thread (lambda () \
                           (let ((text-quoting-style 'curve)) \
                             (condition-case e (x-open-connection \":9999\") (error (car (cdr e))))))))";
    let foreign_straight = "(thread-join (make-thread (lambda () \
                              (let ((text-quoting-style 'straight)) \
                                (condition-case e (x-open-connection \":9999\") (error (car (cdr e))))))))";
    assert_eq!(
        on_main(&mut ev, foreign_curve),
        "\"Display :9999 can’t be opened\""
    );
    assert_eq!(
        on_main(&mut ev, foreign_straight),
        "\"Display :9999 can't be opened\""
    );
    assert_eq!(
        live_terminal_output_method_for_id(TERMINAL_ID),
        Some(TerminalOutputMethod::Initial),
        "foreign display refusal left the initial terminal alone"
    );

    // Worker opens the daemon's FIRST graphical connection with its own
    // dynamic x-resource-name/x-resource-class while main holds a distinct
    // `let` binding (F9: caller bindings stay on caller, main's `let` intact).
    let open_first = "(let ((x-resource-name \"main-app\")) \
                        (list (thread-join (make-thread (lambda () \
                                (let ((x-resource-name \"worker-app\") \
                                      (x-resource-class \"WorkerClass\")) \
                                  (x-open-connection \"wayland-0\"))))) \
                              x-resource-name \
                              baud-rate))";
    assert_eq!(on_main(&mut ev, open_first), "(nil \"main-app\" 19200)");
    assert_eq!(
        live_terminal_output_method_for_id(TERMINAL_ID),
        Some(TerminalOutputMethod::WindowSystem)
    );
    assert_eq!(
        host.window_identities.borrow().as_slice(),
        &[("worker-app".to_owned(), "WorkerClass".to_owned())]
    );
    assert_eq!(
        on_main(&mut ev, "(list (terminal-name) (terminal-live-p nil))"),
        "(\"wayland-0\" neo)"
    );

    // Subsequent open from main or another worker succeeds as a no-op.
    assert_eq!(on_main(&mut ev, "(x-open-connection \"wayland-0\")"), "nil");
    assert_eq!(
        on_main(
            &mut ev,
            "(thread-join (make-thread (lambda () (x-open-connection \"wayland-0\"))))"
        ),
        "nil"
    );
}

/// S3b.3 class 3a race guard: when two concurrent openers race on a daemon's
/// first graphical connection (worker 1 parked right inside
/// `publish_gui_window_identity`'s `SetWindowIdentity` hop while worker 2
/// finishes initializing `TERMINAL_ID` and populates `input-decode-map`),
/// worker 1's post-hop re-check must NOT call `initialize_graphical_terminal`
/// a second time or wipe the live graphical keyboard's `input-decode-map`.
#[test]
fn concurrent_daemon_graphical_connection_opens_initialize_terminal_once() {
    use crate::emacs_core::terminal::pure::{
        TERMINAL_ID, TerminalOutputMethod, live_terminal_output_method_for_id,
        reset_terminal_thread_locals,
    };
    use neovm_eval::test_support::authority::park_worker_at_next_host_call_return_for_test;
    let mut host = RecordingDisplayHost::new();
    host.connection = Some(
        neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::Wayland,
            "wayland-race",
        )
        .expect("valid display name"),
    );
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    reset_terminal_thread_locals();
    ev.configure_daemon(None, None);
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut ev)
        .expect("green runtime starts");
    ev.set_display_host(Box::new(host.clone()));
    on_main(&mut ev, "(setq x-resource-name \"race-app\")");

    // Hop 1: GraphicalConnectionIdentity. Worker 1 parks right after admission
    // BEFORE flipping TERMINAL_ID to WindowSystem or sending SetWindowIdentity.
    park_worker_at_next_host_call_return_for_test(
        &mut ev,
        "race-worker-1",
        "(let ((x-resource-name \"loser-app\") (x-resource-class \"LoserClass\")) \
           (x-open-connection \"wayland-race\"))",
    );
    assert_eq!(
        live_terminal_output_method_for_id(TERMINAL_ID),
        Some(TerminalOutputMethod::Initial),
        "worker 1 is parked right after GraphicalConnectionIdentity before terminal init"
    );
    assert!(
        host.window_identities.borrow().is_empty(),
        "worker 1 has not published SetWindowIdentity yet"
    );

    // Main opens the connection first while worker 1 is still parked, publishes
    // its own dynamic identity, and installs a sentinel binding on the new
    // graphical terminal's `input-decode-map`.
    assert_eq!(
        on_main(
            &mut ev,
            "(progn \
               (let ((x-resource-name \"winner-app\") (x-resource-class \"WinnerClass\")) \
                 (x-open-connection \"wayland-race\")) \
               (define-key input-decode-map [f19] 's3b3-race-sentinel) \
               (lookup-key input-decode-map [f19]))"
        ),
        "s3b3-race-sentinel"
    );
    assert_eq!(
        live_terminal_output_method_for_id(TERMINAL_ID),
        Some(TerminalOutputMethod::WindowSystem)
    );
    assert_eq!(
        host.window_identities.borrow().as_slice(),
        &[("winner-app".to_owned(), "WinnerClass".to_owned())]
    );

    // Now let worker 1 resume: it observes WindowSystem immediately and must
    // skip BOTH `initialize_graphical_terminal` AND `SetWindowIdentity`, so
    // both `input-decode-map` and the host's window identity stay on the winner.
    assert_eq!(on_main(&mut ev, "(thread-join race-worker-1)"), "nil");
    assert_eq!(
        on_main(&mut ev, "(lookup-key input-decode-map [f19])"),
        "s3b3-race-sentinel",
        "concurrent loser must not re-run initialize_graphical_terminal or wipe input-decode-map"
    );
    assert_eq!(
        host.window_identities.borrow().as_slice(),
        &[("winner-app".to_owned(), "WinnerClass".to_owned())],
        "concurrent loser must not overwrite host window_identities with its own dynamic x-resource-name"
    );
}

/// S3b.1 hop-roots: `delete-frame` deletes a frame's child frames first and
/// hands each deleted frame to `after-delete-frame-functions` after its
/// native release hops. A child reached that way is held by no argument,
/// and once deleted the weak frame-handle registry no longer keeps it, so
/// the worker roots it across the hops; a collection while the worker is
/// parked at the child's release does not free the frame the hook sees.
#[test]
fn a_workers_delete_frame_keeps_a_child_frame_rooted_across_its_release_hops() {
    use neovm_eval::test_support::authority::{
        advance_parked_worker_to_next_host_call_return_for_test,
        park_worker_at_next_host_call_return_for_test,
    };
    let (mut ev, host) = hosted_with_connection();
    let setup = "(setq after-delete-frame-functions \
                       (list (lambda (frame) \
                               (setq seen-frames \
                                     (cons (list (framep frame) (frame-live-p frame)) seen-frames)))) \
                       seen-frames nil \
                       parent (x-create-frame '((name . \"parent\"))))
                 (x-create-frame (list (cons 'parent-frame parent) '(name . \"child\")))";
    // What the hooks see when main deletes such a pair.
    on_main(&mut ev, setup);
    on_main(&mut ev, "(delete-frame parent)");
    let on_main_seen = on_main(&mut ev, "seen-frames");
    assert_eq!(
        on_main_seen, "((neo nil) (neo nil))",
        "both deleted frames reached the hook"
    );
    // The worker deletes a fresh pair; only the parent is an argument.
    on_main(&mut ev, setup);
    host.removed_child_frames.borrow_mut().clear();
    park_worker_at_next_host_call_return_for_test(
        &mut ev,
        "delete-worker",
        "(delete-frame parent)",
    );
    while host.removed_child_frames.borrow().is_empty() {
        advance_parked_worker_to_next_host_call_return_for_test(&mut ev, "delete-worker");
    }
    ev.gc_collect_exact();
    on_main(
        &mut ev,
        "(let ((i 0) (acc nil)) \
           (while (< i 4096) (setq acc (cons (cons 999 999) acc) i (1+ i))) nil)",
    );
    ev.gc_collect_exact();
    on_main(&mut ev, "(thread-join delete-worker)");
    assert_eq!(on_main(&mut ev, "seen-frames"), on_main_seen);
}

// S3b.1 class 3b: frame creation. GNU x-create-frame (xfns.c) builds and
// realizes the frame on the calling thread. A worker builds the World frame
// model as main does; its host queries run before the build and its native
// calls (size hints, resizes, realization) go over the frame hop after it.

/// A hosted World over HOST.
fn hosted_on(host: RecordingDisplayHost) -> Context {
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
    ev.set_display_host(Box::new(host));
    ev
}

/// The realization a request asks for, without its frame id.
fn realized_shape(request: &neovm_eval::emacs_core::eval::GuiFrameHostRequest) -> String {
    format!(
        "{}x{} {:?} {:?} {} {:?}",
        request.width,
        request.height,
        request.title,
        request.visibility,
        request.decorated,
        request.geometry_hints
    )
}

const NEW_FRAME_SHAPE: &str = "(list (frame-parameter new-frame 'name) (frame-width new-frame) \
                               (frame-height new-frame) (frame-live-p new-frame) \
                               (frame-parameter new-frame 'menu-bar-lines))";

#[test]
fn a_workers_x_create_frame_matches_mains() {
    let host = RecordingDisplayHost::new();
    let mut ev = hosted_on(host.clone());
    // Main adopts the opening frame first.
    on_main(&mut ev, "(x-create-frame '((name . \"opening\")))");
    let params = "'((name . \"two\") (width . 40) (height . 20))";
    on_main(
        &mut ev,
        &format!("(setq new-frame (x-create-frame {params}))"),
    );
    let main_shape = on_main(&mut ev, NEW_FRAME_SHAPE);
    let main_realized = realized_shape(host.realized.borrow().last().expect("main realized"));
    let realized_before = host.realized.borrow().len();
    assert_eq!(
        on_worker(
            &mut ev,
            &format!("(setq new-frame (x-create-frame {params}))")
        ),
        "ok"
    );
    assert_eq!(
        host.realized.borrow().len(),
        realized_before + 1,
        "the worker realized"
    );
    assert_eq!(
        realized_shape(host.realized.borrow().last().unwrap()),
        main_realized
    );
    assert_eq!(on_main(&mut ev, NEW_FRAME_SHAPE), main_shape);
}

#[test]
fn a_workers_unsized_frame_font_uses_constructor_fontsize_like_main() {
    use crate::emacs_core::display_host::{FrameFontSize, PositiveFontScalar};
    let host = RecordingDisplayHost::new();
    let mut ev = hosted_on(host.clone());
    on_main(&mut ev, "(x-create-frame '((name . \"opening\")))");
    let create = "(x-create-frame '((font . \"Neo Mono\") (fontsize . 17)))";
    on_main(&mut ev, create);
    let main_req = host.font_requests.borrow().last().unwrap().1.clone();
    assert_eq!(main_req.size(), FrameFontSize::Default);
    assert_eq!(main_req.frame_fontsize(), PositiveFontScalar::new(17.0));
    assert_eq!(on_worker(&mut ev, create), "ok");
    let worker_query = host.frame_font_queries.borrow().last().unwrap().clone();
    assert_eq!(worker_query.size, FrameFontSize::Default);
    assert_eq!(worker_query.frame_fontsize, PositiveFontScalar::new(17.0));
}

/// faces.el removes the delayed font before calling x-create-frame.
#[cfg(target_os = "macos")]
#[test]
fn a_workers_unsized_frame_font_uses_the_host_family_before_delayed_font() {
    use crate::emacs_core::display_host::{FrameFontSize, PositiveFontScalar};
    let mut host = RecordingDisplayHost::new();
    let mut defaults = sample_initial_gui_defaults("ns-default").1;
    // Include digits in the family name to ensure the synthetic host-default
    // selector is built as a literal `:family` font-spec rather than parsed as
    // a font-name size selector.
    defaults.font.font.resolved.family = "Initial Mono 12".to_owned();
    host.initial_gui_defaults = Some(defaults);
    let mut ev = hosted_on(host.clone());
    let create = "(setq child (x-create-frame (list (cons 'parent-frame (selected-frame)) \
                  '(fontsize . 17) '(visibility . nil))))";
    assert_eq!(on_worker(&mut ev, create), "ok");
    let queries = host.frame_font_queries.borrow();
    let query = queries.last().expect("host default family opened");
    assert_eq!(query.family.as_deref(), Some("Initial Mono 12"));
    assert_eq!(query.size, FrameFontSize::Default);
    assert_eq!(query.frame_fontsize, PositiveFontScalar::new(17.0));
    assert_eq!(
        on_main(&mut ev, "(frame-parameter child 'font-parameter)"),
        "nil"
    );
    assert!(host.opening_adopted.borrow().is_empty());
}

#[test]
fn default_frame_alist_fontsize_propagates_to_x_create_frame() {
    use crate::emacs_core::display_host::PositiveFontScalar;
    let host = RecordingDisplayHost::new();
    let mut ev = hosted_on(host.clone());
    on_main(&mut ev, "(x-create-frame '((name . \"opening\")))");
    on_main(
        &mut ev,
        "(let ((default-frame-alist '((fontsize . 19)))) \
           (x-create-frame '((font . \"Neo Mono\"))))",
    );
    let req = host.font_requests.borrow().last().unwrap().1.clone();
    assert_eq!(req.frame_fontsize(), PositiveFontScalar::new(19.0));
}

#[test]
fn a_workers_x_create_frame_with_a_font_matches_mains() {
    let host = RecordingDisplayHost::with_resolved_frame_font(
        crate::test_utils::window_cmds_host::resolved_frame_font(
            "Neo Mono",
            "NeoMono",
            130,
            neovm_eval::emacs_core::eval::FontPxProbeResult {
                pixel_size: 17,
                height: 21,
                ascent: 16,
                descent: 5,
                max_width: 10,
                space_width: 9,
                average_width: 9,
            },
        ),
    );
    let mut ev = hosted_on(host.clone());
    on_main(&mut ev, "(x-create-frame '((name . \"opening\")))");
    let params = "'((name . \"two\") (font . \"Neo Mono-13\"))";
    let shape = "(list (frame-parameter new-frame 'font) (frame-char-height new-frame) \
                       (frame-pixel-height new-frame))";
    host.geometry_hints.borrow_mut().clear();
    on_main(
        &mut ev,
        &format!("(setq new-frame (x-create-frame {params}))"),
    );
    let main_shape = on_main(&mut ev, shape);
    let main_realized = realized_shape(host.realized.borrow().last().unwrap());
    let main_hints = host.geometry_hints.take();
    assert!(
        !main_hints.is_empty(),
        "main sent size hints for the new font"
    );
    assert_eq!(
        on_worker(
            &mut ev,
            &format!("(setq new-frame (x-create-frame {params}))")
        ),
        "ok"
    );
    assert!(
        !host.frame_font_queries.borrow().is_empty(),
        "the worker's font crossed the hop"
    );
    assert_eq!(on_main(&mut ev, shape), main_shape);
    assert_eq!(
        realized_shape(host.realized.borrow().last().unwrap()),
        main_realized
    );
    let worker_hints = host.geometry_hints.take();
    assert_eq!(
        worker_hints
            .iter()
            .map(|(_, hints)| *hints)
            .collect::<Vec<_>>(),
        main_hints
            .iter()
            .map(|(_, hints)| *hints)
            .collect::<Vec<_>>()
    );
}

fn sample_initial_gui_defaults(
    display_name: &str,
) -> (
    neomacs_display_protocol::GraphicalDisplayIdentity,
    crate::emacs_core::display_host::InitialGuiFrameDefaults,
) {
    let display = neomacs_display_protocol::GraphicalDisplayIdentity::named(
        neomacs_display_protocol::GraphicalBackend::Wayland,
        display_name,
    )
    .expect("valid display name");
    let font = crate::test_utils::window_cmds_host::resolved_frame_font(
        "Initial Mono",
        "InitialMono",
        140,
        neovm_eval::emacs_core::eval::FontPxProbeResult {
            pixel_size: 18,
            height: 22,
            ascent: 17,
            descent: 5,
            max_width: 11,
            space_width: 10,
            average_width: 10,
        },
    );
    let defaults = crate::emacs_core::display_host::InitialGuiFrameDefaults {
        display: display.clone(),
        font,
        size: neovm_eval::emacs_core::eval::GuiFrameHostSize {
            width: 912,
            height: 540,
        },
    };
    (display, defaults)
}

/// S3b.3 class 3b: a hosted Green worker can create the opening first
/// graphical frame, adopting `InitialGuiFrameDefaults` (display `Arc`,
/// startup font, default size) over C4b `FrameHostRequest::PrepareInitialGuiFrame`,
/// validating invalid `alpha` before querying the host, and matching main.
#[test]
fn a_workers_first_graphical_frame_adopts_host_defaults_and_matches_main() {
    let (host_display, defaults) = sample_initial_gui_defaults("wayland-open");
    let mut host = RecordingDisplayHost::new();
    host.initial_gui_defaults = Some(defaults);
    let mut ev = hosted_on(host.clone());
    let frames_before = on_main(&mut ev, "(length (frame-list))");

    // GNU error order: invalid `alpha` fails with `(wrong-type-argument numberp "bad")`
    // BEFORE querying `prepare_initial_gui_frame` or allocating a frame.
    let bad_alpha = "(thread-join (make-thread (lambda () \
                       (condition-case e (x-create-frame '((alpha . \"bad\") (visibility . t))) \
                         (error e)))))";
    assert_eq!(
        on_main(&mut ev, bad_alpha),
        "(wrong-type-argument numberp \"bad\")"
    );
    assert_eq!(host.prepare_initial_calls.get(), 0);
    assert_eq!(on_main(&mut ev, "(length (frame-list))"), frames_before);
    assert!(host.realized.borrow().is_empty());

    // Worker creates the opening first graphical frame.
    assert_eq!(
        on_worker(
            &mut ev,
            "(setq new-frame (x-create-frame '((name . \"opening\") (visibility . t))))"
        ),
        "ok"
    );
    assert_eq!(host.prepare_initial_calls.get(), 1);
    assert_eq!(host.realized.borrow().len(), 1);
    assert_eq!(host.finished.borrow().len(), 1);
    assert_eq!(
        on_main(
            &mut ev,
            "(list (framep new-frame) (frame-live-p new-frame) \
                   (frame-char-height new-frame) \
                   (frame-parameter new-frame 'font-parameter))"
        ),
        "(neo neo 22 nil)"
    );
    // Exact Arc<GraphicalConnection> identity and pixel width preserved on the new frame.
    let new_fid = crate::window::FrameId(
        ev.eval_symbol("new-frame")
            .expect("new-frame")
            .as_frame_id()
            .expect("frame id"),
    );
    let new_frame = ev.frame_manager().get(new_fid).expect("new frame exists");
    assert_eq!((new_frame.width, new_frame.height), (912, 540));
    assert!(
        new_frame
            .frame_font
            .is_some_and(|font| font.is_font_object()),
        "the host default font is FRAME_FONT, not a user font request"
    );
    let crate::window::FrameDisplayIdentity::Graphical(frame_identity) =
        new_frame.display_identity().clone()
    else {
        panic!("frame must hold graphical display identity");
    };
    assert!(frame_identity.observe_opened_font_metrics(12, 4));
    assert_eq!(host_display.smallest_opened_font_height(), 16);
}

/// S3b.3 class 3b (daemon reopen from TTY): when `opening_pending` is false
/// (the primary GUI frame was already adopted and closed, leaving the initial
/// TTY frame selected), a worker creating a top-level GUI frame adopts
/// `InitialGuiFrameDefaults` over the C4b hop.
#[test]
fn a_workers_daemon_reopen_from_tty_frame_adopts_initial_gui_defaults() {
    let (host_display, defaults) = sample_initial_gui_defaults("wayland-reopen");
    let mut host = RecordingDisplayHost::new();
    host.initial_gui_defaults = Some(defaults);
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    // Selected frame is a TTY frame (`window_system == None`).
    let _tty_root = ev.frame_manager_mut().create_frame("F1", 80, 24, buf);
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut ev)
        .expect("green runtime starts");
    ev.set_display_host(Box::new(host.clone()));
    // Mark primary already adopted (`opening_gui_frame_pending() == false`
    // because `host.realized` is non-empty, simulating reopen after close).
    on_main(
        &mut ev,
        "(let ((f (x-create-frame '((name . \"first\") (visibility . t))))) \
           (delete-frame f))",
    );
    let prepare_before = host.prepare_initial_calls.get();
    let realized_before = host.realized.borrow().len();

    assert_eq!(
        on_worker(
            &mut ev,
            "(setq reopened (x-create-frame '((name . \"reopened\") (visibility . t))))"
        ),
        "ok"
    );
    assert_eq!(host.prepare_initial_calls.get(), prepare_before + 1);
    assert_eq!(host.realized.borrow().len(), realized_before + 1);
    assert_eq!(
        on_main(
            &mut ev,
            "(list (framep reopened) (frame-char-height reopened))"
        ),
        "(neo 22)"
    );
    let fid = crate::window::FrameId(
        ev.eval_symbol("reopened")
            .expect("reopened")
            .as_frame_id()
            .expect("frame id"),
    );
    let reopened_frame = ev.frame_manager().get(fid).expect("reopened frame exists");
    assert_eq!((reopened_frame.width, reopened_frame.height), (912, 540));
    let crate::window::FrameDisplayIdentity::Graphical(frame_identity) =
        reopened_frame.display_identity().clone()
    else {
        panic!("reopened frame must hold graphical display identity");
    };
    assert!(frame_identity.observe_opened_font_metrics(9, 4));
    assert_eq!(host_display.smallest_opened_font_height(), 13);
}

/// S3b.3 classes 3a + 3b combined on a fresh display-connected daemon: a single
/// worker `(x-create-frame ...)` opens the daemon's first graphical connection
/// AND creates/realizes/finishes the opening GUI frame across forced exact GC.
#[test]
fn a_workers_daemon_first_x_create_frame_opens_connection_and_frame_across_gc() {
    use crate::emacs_core::terminal::pure::{
        TERMINAL_ID, TerminalOutputMethod, live_terminal_output_method_for_id,
        reset_terminal_thread_locals,
    };
    use neovm_eval::test_support::authority::park_worker_at_next_host_call_return_for_test;
    let (host_display, defaults) = sample_initial_gui_defaults("wayland-daemon-combo");
    let mut host = RecordingDisplayHost::new();
    host.connection = Some(host_display.clone());
    host.initial_gui_defaults = Some(defaults);
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    reset_terminal_thread_locals();
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let _tty_root = ev.frame_manager_mut().create_frame("F1", 80, 24, buf);
    ev.configure_daemon(None, None);
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut ev)
        .expect("green runtime starts");
    ev.set_display_host(Box::new(host.clone()));

    park_worker_at_next_host_call_return_for_test(
        &mut ev,
        "combo-worker",
        "(setq combo-frame (x-create-frame (list (cons 'name (copy-sequence \"daemon-first\")) \
                                                 '(visibility . t))))",
    );
    ev.gc_collect_exact();
    on_main(
        &mut ev,
        "(let ((i 0) (acc nil)) \
           (while (< i 4096) (setq acc (cons (cons 777 777) acc) i (1+ i))) nil)",
    );
    ev.gc_collect_exact();
    on_main(&mut ev, "(thread-join combo-worker)");

    assert_eq!(
        live_terminal_output_method_for_id(TERMINAL_ID),
        Some(TerminalOutputMethod::WindowSystem)
    );
    assert_eq!(host.prepare_initial_calls.get(), 1);
    assert_eq!(host.realized.borrow().len(), 1);
    assert_eq!(host.finished.borrow().len(), 1);
    assert_eq!(
        on_main(
            &mut ev,
            "(list (framep combo-frame) (frame-parameter combo-frame 'name) \
                   (frame-char-height combo-frame) baud-rate)"
        ),
        "(neo \"daemon-first\" 22 19200)"
    );
    let fid = crate::window::FrameId(
        ev.eval_symbol("combo-frame")
            .expect("combo-frame")
            .as_frame_id()
            .expect("frame id"),
    );
    let combo_frame = ev.frame_manager().get(fid).expect("combo frame exists");
    assert_eq!((combo_frame.width, combo_frame.height), (912, 540));
    let crate::window::FrameDisplayIdentity::Graphical(frame_identity) =
        combo_frame.display_identity().clone()
    else {
        panic!("combo frame must hold graphical display identity");
    };
    assert!(frame_identity.observe_opened_font_metrics(8, 3));
    assert_eq!(host_display.smallest_opened_font_height(), 11);
}

/// S3b.3 3b race guard: Main `x-create-frame` and a parked worker
/// `x-create-frame` racing for the host's single opening-frame slot must
/// adopt and finish exactly ONE opening frame, leave `selected-frame` on that
/// opening frame, realize the loser as an ordinary new frame, and publish
/// `window_identities` once in terminal-opener order.
#[test]
fn main_and_parked_worker_racing_for_opening_frame_adopt_exactly_once() {
    use crate::emacs_core::terminal::pure::reset_terminal_thread_locals;
    use neovm_eval::test_support::authority::{
        advance_parked_worker_to_next_host_call_return_for_test,
        park_worker_at_next_host_call_return_for_test,
    };
    // Case A: worker claims the opening frame and parks before realizing; Main
    // concurrently runs `x-create-frame` and must take the ordinary new-frame path.
    {
        let (host_display, defaults) = sample_initial_gui_defaults("wayland-opening-race");
        let mut host = RecordingDisplayHost::new();
        host.connection = Some(host_display);
        host.initial_gui_defaults = Some(defaults);
        let mut ev = Context::new(crate::test_utils::unit_runtime());
        reset_terminal_thread_locals();
        let buf = ev.edit.buffers.create_buffer("*scratch*");
        ev.edit.buffers.set_current(buf);
        let _tty_root = ev.frame_manager_mut().create_frame("F1", 80, 24, buf);
        ev.configure_daemon(None, None);
        neovm_eval::test_support::authority::start_green_threads_for_test(&mut ev)
            .expect("green runtime starts");
        ev.set_display_host(Box::new(host.clone()));

        // Start the worker and advance it past `ensure_daemon_graphical_connection`
        // and `x-get-resource` up to the opening-frame claim hop, parking it
        // before it builds or realizes its frame.
        park_worker_at_next_host_call_return_for_test(
            &mut ev,
            "opening-racer",
            "(let ((x-resource-name \"worker-app\") (x-resource-class \"WorkerClass\")) \
               (setq worker-frame (x-create-frame '((name . \"worker-frame\") (visibility . t)))))",
        );
        for _ in 0..3 {
            if host.prepare_initial_calls.get() > 0 {
                break;
            }
            advance_parked_worker_to_next_host_call_return_for_test(&mut ev, "opening-racer");
        }
        assert!(
            host.realized.borrow().is_empty(),
            "worker must still be parked before realizing its frame"
        );

        // While the worker is parked, Main runs `x-create-frame` directly.
        on_main(
            &mut ev,
            "(let ((x-resource-name \"main-app\") (x-resource-class \"MainClass\")) \
               (setq main-frame (x-create-frame '((name . \"main-frame\") (visibility . t)))))",
        );
        // Resume the parked worker to completion.
        on_main(&mut ev, "(thread-join opening-racer)");

        let realized = host.realized.borrow();
        let finished = host.finished.borrow();
        let adopted = host.opening_adopted.borrow();
        assert_eq!(realized.len(), 2, "both frames must be realized");
        assert_eq!(
            adopted.len(),
            1,
            "exactly ONE creator may adopt the opening primary window; got {:?}",
            *adopted
        );
        assert_eq!(
            finished.len(),
            1,
            "exactly ONE creator may win and finish the opening frame; got {:?}",
            finished.iter().map(|r| r.frame_id).collect::<Vec<_>>()
        );
        let opening_fid = finished[0].frame_id;
        assert_eq!(adopted[0], opening_fid);
        let selected_fid = ev
            .frame_manager()
            .selected_frame()
            .expect("selected frame")
            .id;
        assert_eq!(
            selected_fid, opening_fid,
            "selected-frame must remain on the single opening-frame winner"
        );
        assert_eq!(
            host.window_identities.borrow().as_slice(),
            &[("worker-app".to_owned(), "WorkerClass".to_owned())],
            "window_identities must be published once in terminal-opener order"
        );
    }

    // Case B: park worker BEFORE it claims the opening frame (right after
    // GraphicalConnectionIdentity). Main then wins BOTH terminal init and the
    // single opening-frame claim; the resumed worker takes the ordinary
    // new-frame path without overwriting selected-frame or window_identities.
    let (host_display_b, defaults_b) = sample_initial_gui_defaults("wayland-opening-race-b");
    let mut host_b = RecordingDisplayHost::new();
    host_b.connection = Some(host_display_b);
    host_b.initial_gui_defaults = Some(defaults_b);
    let mut ev_b = Context::new(crate::test_utils::unit_runtime());
    reset_terminal_thread_locals();
    let buf_b = ev_b.edit.buffers.create_buffer("*scratch*");
    ev_b.edit.buffers.set_current(buf_b);
    let _tty_root_b = ev_b.frame_manager_mut().create_frame("F1", 80, 24, buf_b);
    ev_b.configure_daemon(None, None);
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut ev_b)
        .expect("green runtime starts");
    ev_b.set_display_host(Box::new(host_b.clone()));

    park_worker_at_next_host_call_return_for_test(
        &mut ev_b,
        "opening-racer-b",
        "(let ((x-resource-name \"worker-b\") (x-resource-class \"WorkerB\")) \
           (setq worker-frame-b (x-create-frame '((name . \"worker-frame-b\") (visibility . t)))))",
    );
    on_main(
        &mut ev_b,
        "(let ((x-resource-name \"main-b\") (x-resource-class \"MainB\")) \
           (setq main-frame-b (x-create-frame '((name . \"main-frame-b\") (visibility . t)))))",
    );
    on_main(&mut ev_b, "(thread-join opening-racer-b)");

    let main_fid_b = crate::window::FrameId(
        ev_b.eval_symbol("main-frame-b")
            .expect("main-frame-b")
            .as_frame_id()
            .expect("frame id"),
    );
    assert_eq!(host_b.realized.borrow().len(), 2);
    assert_eq!(host_b.opening_adopted.borrow().as_slice(), &[main_fid_b]);
    assert_eq!(host_b.finished.borrow().len(), 1);
    assert_eq!(host_b.finished.borrow()[0].frame_id, main_fid_b);
    assert_eq!(
        ev_b.frame_manager()
            .selected_frame()
            .expect("selected frame")
            .id,
        main_fid_b,
        "Main won the opening frame; losing worker must not overwrite selected-frame"
    );
    assert_eq!(
        host_b.window_identities.borrow().as_slice(),
        &[("main-b".to_owned(), "MainB".to_owned())],
        "Main initialized the terminal; losing worker must not overwrite window_identities"
    );
}

/// x-create-frame conses default parameters onto its argument; the worker
/// keeps that list across its host queries (S3b.1 hop-roots).
#[test]
fn a_workers_x_create_frame_keeps_its_parameters_rooted_across_a_hop_gc() {
    use neovm_eval::test_support::authority::park_worker_at_next_host_call_return_for_test;
    let host = RecordingDisplayHost::new();
    let mut ev = hosted_on(host.clone());
    on_main(&mut ev, "(x-create-frame '((name . \"opening\")))");
    let params = "(list (cons 'name (copy-sequence \"two\")) (cons 'width 40))";
    on_main(
        &mut ev,
        &format!("(setq new-frame (x-create-frame {params}))"),
    );
    let main_shape = on_main(&mut ev, NEW_FRAME_SHAPE);
    park_worker_at_next_host_call_return_for_test(
        &mut ev,
        "create-worker",
        &format!("(setq new-frame (x-create-frame {params}))"),
    );
    ev.gc_collect_exact();
    on_main(
        &mut ev,
        "(let ((i 0) (acc nil)) \
           (while (< i 4096) (setq acc (cons (cons 999 999) acc) i (1+ i))) nil)",
    );
    ev.gc_collect_exact();
    on_main(&mut ev, "(thread-join create-worker)");
    assert_eq!(on_main(&mut ev, NEW_FRAME_SHAPE), main_shape);
}

// S3b.1 class 3c: make-terminal-frame. GNU Fmake_terminal_frame (frame.c)
// runs on the calling thread. Without a tty device it makes a frame on the
// selected terminal: a hosted worker has that terminal as main does.

#[test]
fn a_workers_make_terminal_frame_on_the_selected_terminal_matches_mains() {
    let host = RecordingDisplayHost::new();
    let mut ev = hosted_on(host);
    let shape = "(list (framep new-frame) (frame-live-p new-frame) \
                       (eq (frame-terminal new-frame) (frame-terminal (selected-frame))))";
    on_main(&mut ev, "(setq new-frame (make-terminal-frame nil))");
    let main_shape = on_main(&mut ev, shape);
    assert_eq!(
        on_worker(&mut ev, "(setq new-frame (make-terminal-frame nil))"),
        "ok"
    );
    assert_eq!(on_main(&mut ev, shape), main_shape);
}

/// When main has no `tty_frame_host_factory`, a worker's `OpenTty` MainJob
/// receives the same unavailable error as main and rolls back its draft frame.
#[test]
fn a_workers_new_tty_open_without_factory_fails_and_rolls_back() {
    let host = RecordingDisplayHost::new();
    let mut ev = hosted_on(host);
    let frames = on_main(&mut ev, "(length (frame-list))");
    assert_eq!(
        on_worker(
            &mut ev,
            "(make-terminal-frame '((tty . \"/dev/pts/neo-test\") (tty-type . \"xterm\")))"
        ),
        "(err \"TTY frame host unavailable\")"
    );
    assert_eq!(on_main(&mut ev, "(length (frame-list))"), frames);
}

/// S3b.3 case 3c: when main owns a `tty_frame_host_factory`, a hosted Green
/// worker's `(make-terminal-frame '((tty . ...) (tty-type . ...)))` routes
/// `MainJobRequest::OpenTty` to main's restored Context, opens and installs
/// the native TTY host on main's OS thread, runs any deferred batch redisplay
/// installer on main, publishes `tty-erase-char` on the worker without
/// clobbering main's active `let` binding (F9), and reuses the existing
/// terminal on a subsequent worker call for the same device.
#[test]
fn worker_make_terminal_frame_opens_new_tty_via_main_job() {
    use neovm_eval::emacs_core::eval::Context;
    use neovm_eval::emacs_core::eval::protocol::tty_host::{
        OpenedTtyFrameHost, TerminalHost, TtyFrameHostFactory, TtyFrameOpenRequest, TtyFrameSize,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockTerminalHost;
    impl TerminalHost for MockTerminalHost {
        fn suspend_tty(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn resume_tty(&mut self, _set_strings: &[u8]) -> Result<(), String> {
            Ok(())
        }
    }

    struct MockFactory {
        open_count: std::sync::Arc<AtomicUsize>,
        deferred_runs: std::sync::Arc<AtomicUsize>,
        opened_on_main: std::sync::Arc<AtomicUsize>,
        main_thread_id: std::thread::ThreadId,
        deferred_armed: bool,
    }

    impl TtyFrameHostFactory for MockFactory {
        fn open_tty(
            &mut self,
            _request: TtyFrameOpenRequest,
        ) -> Result<OpenedTtyFrameHost, String> {
            self.open_count.fetch_add(1, Ordering::Relaxed);
            if std::thread::current().id() == self.main_thread_id {
                self.opened_on_main.fetch_add(1, Ordering::Relaxed);
            }
            Ok(OpenedTtyFrameHost::new(
                TtyFrameSize::new(96, 30).expect("valid size"),
                neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::default(),
                0x08,
                Box::new(MockTerminalHost),
            ))
        }

        fn take_deferred_redisplay(&mut self) -> Option<Box<dyn FnOnce(&mut Context)>> {
            if !self.deferred_armed {
                return None;
            }
            self.deferred_armed = false;
            let runs = std::sync::Arc::clone(&self.deferred_runs);
            let main_id = self.main_thread_id;
            Some(Box::new(move |ctx| {
                assert_eq!(std::thread::current().id(), main_id);
                assert!(!ctx.is_hosted_green_worker());
                runs.fetch_add(1, Ordering::Relaxed);
            }))
        }
    }

    let open_count = std::sync::Arc::new(AtomicUsize::new(0));
    let deferred_runs = std::sync::Arc::new(AtomicUsize::new(0));
    let opened_on_main = std::sync::Arc::new(AtomicUsize::new(0));
    let host = RecordingDisplayHost::new();
    let mut ev = hosted_on(host);
    // GNU `init_sys_modes` (`src/sysdep.c:1112-1115`) sets `tty-erase-char` to
    // nil when `noninteractive` is truthy; mark this hosted GUI session
    // interactive so the worker's `OpenTty` publishes the terminal's `0x08`
    // VERASE byte.
    ev.set_variable("noninteractive", Value::NIL);
    ev.set_tty_frame_host_factory(Box::new(MockFactory {
        open_count: std::sync::Arc::clone(&open_count),
        deferred_runs: std::sync::Arc::clone(&deferred_runs),
        opened_on_main: std::sync::Arc::clone(&opened_on_main),
        main_thread_id: std::thread::current().id(),
        deferred_armed: true,
    }));

    // F9 dynamic-extent safety: even while main holds an active `let` binding
    // of `tty-erase-char = 99` across `(thread-join w)`, the worker's OpenTty
    // must leave main's dynamic binding at 99 while updating the global
    // `tty-erase-char` to 8 (matching GNU `Vtty_erase_char` + thread switch).
    let dynamic_check = on_main(
        &mut ev,
        "(let ((inside (let ((tty-erase-char 99))
                         (let ((w (make-thread
                                   (lambda ()
                                     (setq s3b3-f1
                                           (make-terminal-frame
                                            '((tty . \"/dev/pts/neo-worker\")
                                              (tty-type . \"xterm-256color\"))))
                                     tty-erase-char))))
                           (list (thread-join w) tty-erase-char)))))
           (list inside tty-erase-char))",
    );
    assert_eq!(dynamic_check, "((8 99) 8)");
    assert_eq!(open_count.load(Ordering::Relaxed), 1);
    assert_eq!(opened_on_main.load(Ordering::Relaxed), 1);
    assert_eq!(deferred_runs.load(Ordering::Relaxed), 1);
    assert_eq!(
        on_main(
            &mut ev,
            "(list (framep s3b3-f1) (frame-live-p s3b3-f1) \
                   (terminal-name (frame-terminal s3b3-f1)) \
                   (tty-type (frame-terminal s3b3-f1)) \
                   tty-erase-char \
                   (frame-text-cols s3b3-f1))"
        ),
        "(t t \"/dev/pts/neo-worker\" \"xterm-256color\" 8 96)"
    );
    // Opening a second frame on the same tty device from a worker reuses the
    // already-open terminal (GNU get_named_terminal) without re-opening.
    assert_eq!(
        on_worker(
            &mut ev,
            "(setq s3b3-f2 (make-terminal-frame '((tty . \"/dev/pts/neo-worker\") (tty-type . \"xterm-256color\"))))"
        ),
        "ok"
    );
    assert_eq!(open_count.load(Ordering::Relaxed), 1);
    assert_eq!(
        on_main(
            &mut ev,
            "(eq (frame-terminal s3b3-f1) (frame-terminal s3b3-f2))"
        ),
        "t"
    );
}

/// S3b.3 S1 / N-a / N-c: if a worker's `make-terminal-frame` fails AFTER main
/// already ran `OpenTty` and installed the terminal (here: `green_park_impl`
/// parked-root retirement failure for that exact worker thread key discarding
/// the decoded `Opened` outcome), the error rollback must close and mark the
/// newly opened terminal deleted (`delete_terminal` called once, terminal
/// absent from active registry) as well as deleting the draft frame, AND keep
/// GNU's strictly monotonic terminal numbering (next open gets a strictly
/// greater terminal ID, never reusing the rolled-back ID).
#[test]
fn s1_worker_make_terminal_frame_rolls_back_opened_tty_on_post_open_error() {
    use neovm_eval::emacs_core::eval::protocol::tty_host::{
        OpenedTtyFrameHost, TerminalHost, TtyFrameHostFactory, TtyFrameOpenRequest, TtyFrameSize,
    };
    use neovm_eval::test_support::authority::{
        fail_next_parked_root_retirement_for_thread_for_test, thread_id_of_for_test,
    };
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    struct CountingTerminalHost {
        delete_count: Arc<AtomicUsize>,
    }
    impl TerminalHost for CountingTerminalHost {
        fn suspend_tty(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn resume_tty(&mut self, _set_strings: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn delete_terminal(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
            self.delete_count.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }

    struct FailingAfterOpenFactory {
        opened_ids: Arc<Mutex<Vec<u64>>>,
        delete_count: Arc<AtomicUsize>,
        target_worker_id: Arc<AtomicU64>,
    }
    impl TtyFrameHostFactory for FailingAfterOpenFactory {
        fn open_tty(&mut self, request: TtyFrameOpenRequest) -> Result<OpenedTtyFrameHost, String> {
            self.opened_ids.lock().unwrap().push(request.terminal_id());
            // N-c: key-scoped hook targeting ONLY `s1-worker`'s own
            // `retire_parked_roots` right after `finish_owner_reply` decodes
            // `Ok(Opened)` (never affecting main or sibling threads).
            let target = self.target_worker_id.swap(u64::MAX, Ordering::SeqCst);
            if target != u64::MAX {
                fail_next_parked_root_retirement_for_thread_for_test(Some(target));
            }
            Ok(OpenedTtyFrameHost::new(
                TtyFrameSize::new(80, 24).expect("valid size"),
                neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::default(),
                0x7f,
                Box::new(CountingTerminalHost {
                    delete_count: Arc::clone(&self.delete_count),
                }),
            ))
        }
    }

    let opened_ids = Arc::new(Mutex::new(Vec::new()));
    let delete_count = Arc::new(AtomicUsize::new(0));
    let target_worker_id = Arc::new(AtomicU64::new(u64::MAX));
    let host = RecordingDisplayHost::new();
    let mut ev = hosted_on(host);
    ev.set_tty_frame_host_factory(Box::new(FailingAfterOpenFactory {
        opened_ids: Arc::clone(&opened_ids),
        delete_count: Arc::clone(&delete_count),
        target_worker_id: Arc::clone(&target_worker_id),
    }));

    let frames_before = ev.frame_manager().frame_list().len();
    on_main(
        &mut ev,
        "(setq s1-worker
               (make-thread
                (lambda ()
                  (condition-case err
                      (make-terminal-frame '((tty . \"/dev/pts/s1-orphan\")
                                             (tty-type . \"xterm-256color\")))
                    (error (list 'caught (car err)))))))",
    );
    let worker_id = thread_id_of_for_test(&ev, "s1-worker");
    target_worker_id.store(worker_id, Ordering::SeqCst);
    let result = on_main(&mut ev, "(thread-join s1-worker)");
    fail_next_parked_root_retirement_for_thread_for_test(None);

    assert_eq!(result, "(caught error)");
    assert_eq!(opened_ids.lock().unwrap().len(), 1);
    assert_eq!(
        delete_count.load(Ordering::Relaxed),
        1,
        "S1: opened terminal must be closed via delete_terminal when post-open error occurs"
    );
    assert_eq!(
        ev.frame_manager().frame_list().len(),
        frames_before,
        "S1: draft frame must be rolled back"
    );
    assert!(
        crate::emacs_core::terminal::pure::active_tty_terminal_id_by_name("/dev/pts/s1-orphan")
            .is_none(),
        "S1: rolled-back terminal must not remain active in terminal registry"
    );

    // N-a: a subsequent TTY open must allocate a strictly greater terminal ID
    // (GNU monotonic numbering; rollback kept the tombstone instead of retain).
    assert_eq!(
        on_worker(
            &mut ev,
            "(setq s1-f2 (make-terminal-frame '((tty . \"/dev/pts/s1-after\") (tty-type . \"xterm-256color\"))))"
        ),
        "ok"
    );
    let ids = opened_ids.lock().unwrap().clone();
    assert_eq!(ids.len(), 2);
    assert!(
        ids[1] > ids[0],
        "N-a: terminal IDs must remain strictly monotonic after rollback, got {ids:?}"
    );
}

/// S3b.3 R1: two Green workers concurrently opening distinct new TTYs must
/// allocate distinct, strictly monotonic terminal IDs on main inside the
/// `OpenTty` MainJob (never pre-allocating colliding IDs on the workers before
/// parking). Both terminals stay live without overwriting each other's host,
/// and deleting the first terminal leaves the second intact.
#[test]
fn r1_two_workers_opening_distinct_new_ttys_concurrently_get_distinct_monotonic_ids() {
    use neovm_eval::emacs_core::eval::protocol::tty_host::{
        OpenedTtyFrameHost, TerminalHost, TtyFrameHostFactory, TtyFrameOpenRequest, TtyFrameSize,
    };
    use std::sync::{Arc, Mutex};

    struct TaggedTerminalHost {
        device: String,
        deleted: Arc<Mutex<Vec<String>>>,
    }
    impl TerminalHost for TaggedTerminalHost {
        fn suspend_tty(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn resume_tty(&mut self, _set_strings: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn delete_terminal(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
            self.deleted.lock().unwrap().push(self.device.clone());
            Ok(())
        }
    }

    struct RecordingFactory {
        opened: Arc<Mutex<Vec<(u64, String)>>>,
        deleted: Arc<Mutex<Vec<String>>>,
        frames_at_first_open: Arc<std::sync::atomic::AtomicUsize>,
        deferred_armed: bool,
    }
    impl TtyFrameHostFactory for RecordingFactory {
        fn open_tty(&mut self, request: TtyFrameOpenRequest) -> Result<OpenedTtyFrameHost, String> {
            self.opened
                .lock()
                .unwrap()
                .push((request.terminal_id(), request.device().to_owned()));
            Ok(OpenedTtyFrameHost::new(
                TtyFrameSize::new(80, 24).expect("valid size"),
                neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::default(),
                0x7f,
                Box::new(TaggedTerminalHost {
                    device: request.device().to_owned(),
                    deleted: Arc::clone(&self.deleted),
                }),
            ))
        }

        fn take_deferred_redisplay(&mut self) -> Option<Box<dyn FnOnce(&mut Context)>> {
            if !self.deferred_armed {
                return None;
            }
            self.deferred_armed = false;
            let frames_at_first_open = Arc::clone(&self.frames_at_first_open);
            Some(Box::new(move |ctx| {
                // Runs on main right after the 1st `open_tty`: proves w2 already
                // created its draft frame inside `builtin_make_terminal_frame`
                // before main served w1's first `OpenTty` (the exact R1 window).
                frames_at_first_open.store(
                    ctx.frame_manager().frame_list().len(),
                    std::sync::atomic::Ordering::SeqCst,
                );
            }))
        }
    }

    let opened = Arc::new(Mutex::new(Vec::new()));
    let deleted = Arc::new(Mutex::new(Vec::new()));
    let frames_at_first_open = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let host = RecordingDisplayHost::new();
    let mut ev = hosted_on(host);
    let frames_before = ev.frame_manager().frame_list().len();
    ev.set_tty_frame_host_factory(Box::new(RecordingFactory {
        opened: Arc::clone(&opened),
        deleted: Arc::clone(&deleted),
        frames_at_first_open: Arc::clone(&frames_at_first_open),
        deferred_armed: true,
    }));

    // Defer `MainJob` dispatch until BOTH workers have queued `OpenTty`,
    // proving deterministically that both workers created their draft frames
    // and parked inside `builtin_make_terminal_frame` before main opens either
    // TTY (the exact pre-R1 collision window).
    neovm_eval::test_support::authority::defer_main_job_until_queued_for_test(&ev, 2);
    on_main(
        &mut ev,
        "(let* ((w1 (make-thread
                     (lambda ()
                       (setq r1-f1 (make-terminal-frame
                                    '((tty . \"/dev/pts/r1-a\")
                                      (tty-type . \"xterm-256color\")))))))
                (w2 (make-thread
                     (lambda ()
                       (setq r1-f2 (make-terminal-frame
                                    '((tty . \"/dev/pts/r1-b\")
                                      (tty-type . \"xterm-256color\"))))))))
           (thread-join w1)
           (thread-join w2))",
    );
    neovm_eval::test_support::authority::defer_main_job_until_queued_for_test(&ev, 0);

    assert_eq!(
        frames_at_first_open.load(std::sync::atomic::Ordering::SeqCst),
        frames_before + 2,
        "R1: both workers must have created draft frames before main finished the 1st OpenTty"
    );

    let opened_records = opened.lock().unwrap().clone();
    assert_eq!(
        opened_records.len(),
        2,
        "R1: both distinct devices must be opened on main"
    );
    assert!(
        opened_records[0].0 < opened_records[1].0,
        "R1: terminal IDs must be strictly monotonic and distinct, got {opened_records:?}"
    );
    assert!(
        deleted.lock().unwrap().is_empty(),
        "R1: neither terminal host may be deleted/overwritten during concurrent open"
    );
    assert_eq!(
        on_main(
            &mut ev,
            "(list (frame-live-p r1-f1) (frame-live-p r1-f2) \
                   (eq (frame-terminal r1-f1) (frame-terminal r1-f2)) \
                   (terminal-name (frame-terminal r1-f1)) \
                   (terminal-name (frame-terminal r1-f2)))"
        ),
        "(t t nil \"/dev/pts/r1-a\" \"/dev/pts/r1-b\")"
    );
    assert!(
        crate::emacs_core::terminal::pure::active_tty_terminal_id_by_name("/dev/pts/r1-a")
            .is_some()
            && crate::emacs_core::terminal::pure::active_tty_terminal_id_by_name("/dev/pts/r1-b")
                .is_some(),
        "R1: both terminals must remain active in the terminal registry"
    );

    // Deleting the first terminal closes only /dev/pts/r1-a and leaves r1-f2 live.
    on_main(&mut ev, "(delete-terminal (frame-terminal r1-f1))");
    assert_eq!(*deleted.lock().unwrap(), vec!["/dev/pts/r1-a".to_string()]);
    assert_eq!(
        on_main(
            &mut ev,
            "(list (frame-live-p r1-f1) (frame-live-p r1-f2) \
                   (terminal-name (frame-terminal r1-f2)))"
        ),
        "(nil t \"/dev/pts/r1-b\")"
    );
}

/// S3b.3 R1 defense-in-depth: `install_opened_tty` refuses any `terminal_id`
/// already present in `TerminalManager`, closes the rejected host cleanly via
/// `delete_terminal`, and leaves the existing terminal untouched.
#[test]
fn r1_install_opened_tty_refuses_already_present_terminal_id() {
    use neovm_eval::emacs_core::eval::protocol::tty_host::{
        OpenedTtyFrameHost, TerminalHost, TtyFrameOpenRequest, TtyFrameSize,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingHost(Arc<AtomicUsize>);
    impl TerminalHost for CountingHost {
        fn suspend_tty(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn resume_tty(&mut self, _set_strings: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn delete_terminal(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }

    let _ev = hosted_on(RecordingDisplayHost::new());
    let first_deletes = Arc::new(AtomicUsize::new(0));
    let dup_deletes = Arc::new(AtomicUsize::new(0));
    let id = crate::emacs_core::terminal::pure::allocate_terminal_id();

    let first_req = TtyFrameOpenRequest::new(
        id,
        neovm_value::display_vocab::FrameId(101),
        "/dev/pts/r1-dup-first".to_string(),
        "xterm-256color".to_string(),
    )
    .expect("valid request");
    let first_host = OpenedTtyFrameHost::new(
        TtyFrameSize::new(80, 24).expect("valid size"),
        neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::default(),
        0x7f,
        Box::new(CountingHost(Arc::clone(&first_deletes))),
    );
    assert!(crate::emacs_core::terminal::pure::install_opened_tty(&first_req, first_host).is_ok());

    let dup_req = TtyFrameOpenRequest::new(
        id,
        neovm_value::display_vocab::FrameId(102),
        "/dev/pts/r1-dup-second".to_string(),
        "xterm-256color".to_string(),
    )
    .expect("valid request");
    let dup_host = OpenedTtyFrameHost::new(
        TtyFrameSize::new(80, 24).expect("valid size"),
        neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::default(),
        0x7f,
        Box::new(CountingHost(Arc::clone(&dup_deletes))),
    );
    let err = crate::emacs_core::terminal::pure::install_opened_tty(&dup_req, dup_host)
        .expect_err("R1: duplicate terminal_id must be refused");
    assert!(
        err.contains("already registered"),
        "unexpected error: {err}"
    );
    assert_eq!(
        dup_deletes.load(Ordering::Relaxed),
        1,
        "R1: rejected duplicate host must be closed via delete_terminal"
    );
    assert_eq!(
        first_deletes.load(Ordering::Relaxed),
        0,
        "R1: existing terminal host must not be disturbed"
    );
    assert_eq!(
        crate::emacs_core::terminal::pure::active_tty_terminal_id_by_name("/dev/pts/r1-dup-first"),
        Some(id)
    );
    assert_eq!(
        crate::emacs_core::terminal::pure::active_tty_terminal_id_by_name("/dev/pts/r1-dup-second"),
        None
    );
}

/// S3b.3 S2 / N-b: Main with a `display_host` installed and no
/// `tty_frame_host_factory` must NOT route `make-terminal-frame` to itself as
/// a `MainJob` (which failed as `MainIsRequester` / `"Main-Context job refused:
/// host is closed"`). Both routing and GC hop-rooting use
/// `is_hosted_green_worker()`, so main runs directly and signals
/// `"TTY frame host unavailable"`.
#[test]
fn s2_main_with_display_host_and_no_tty_factory_reports_tty_unavailable() {
    let host = RecordingDisplayHost::new();
    let mut ev = hosted_on(host);
    assert!(ev.has_frame_host_route());
    assert!(!ev.is_hosted_green_worker());
    let result = on_main(
        &mut ev,
        "(condition-case err
           (make-terminal-frame '((tty . \"/dev/pts/s2-main\") (tty-type . \"xterm-256color\")))
         (error (car (cdr err))))",
    );
    assert_eq!(result, "\"TTY frame host unavailable\"");
}

/// S3b.3 B1 end-to-end: real `(delete-frame f2)` from a worker hit by real
/// `(thread-signal ...)` while parked across its native release hops must NOT
/// suppress `RetireAlpha` or `Destroy`: both run on main exactly once, the
/// frame is deleted cleanly, and the signal is raised at the worker's next
/// yield point afterward.
#[test]
fn b1_thread_signal_during_workers_frame_release_keeps_the_release() {
    use neovm_eval::test_support::authority::park_worker_at_next_host_call_return_for_test;
    let (mut ev, host) = hosted_with_connection();
    on_main(&mut ev, "(setq f2 (x-create-frame '((name . \"two\"))))");
    let f2 = frame_id_of(&mut ev, "f2");
    park_worker_at_next_host_call_return_for_test(
        &mut ev,
        "b1-delete-worker",
        "(condition-case err
           (progn
             (delete-frame f2)
             (list 'released
                   (condition-case sig
                       (progn (thread-yield) 'no-signal)
                     (error (list 'after-yield sig)))))
         (error (list 'aborted err)))",
    );
    on_main(
        &mut ev,
        "(thread-signal b1-delete-worker 'error '(\"b1-delete-frame\"))",
    );
    let join_result = on_main(
        &mut ev,
        "(condition-case err
           (thread-join b1-delete-worker)
         (error (list 'join-err err)))",
    );
    assert_eq!(join_result, "(join-err (error \"b1-delete-frame\"))");
    assert_eq!(on_main(&mut ev, "(frame-live-p f2)"), "nil");
    assert_eq!(*host.retired_alpha.borrow(), vec![f2]);
    assert_eq!(*host.destroyed_gui_frames.borrow(), vec![f2]);
}

/// GNU `src/xfns.c:2309-2390` (`x_set_name` / `x_set_title`):
/// - setting an explicit `title` or `name` reaches `DisplayHost::set_gui_frame_title`
///   from `modify-frame-parameters` itself (on both main and a Green worker);
/// - clearing `title` or `name` to `nil` with `!explicit-name` marks
///   `update_mode_lines` so `frame-title-format` re-evaluates on the next redisplay.
#[test]
fn main_and_worker_modify_frame_title_and_name_reach_display_host() {
    let run_seq = |worker: bool| {
        let (mut ev, host, root) = hosted();
        // Ensure root starts with implicit name (matching x-create-frame without name)
        // and settle the initial GNU redisplay scope so we observe the exact
        // false -> true transition.
        ev.frame_manager_mut().get_mut(root).unwrap().explicit_name = false;
        let sel_win = ev.frame_manager().get(root).unwrap().selected_window;
        ev.note_chrome_generated(sel_win);
        ev.settle_gnu_redisplay_marks_for_test();
        let eval_step = |ev: &mut Context, form: &str| {
            if worker {
                assert_eq!(on_worker(ev, form), "ok", "{form}");
            } else {
                on_main(ev, form);
            }
        };

        assert!(
            !ev.prepare_menu_bars_wants_frame_title(root),
            "worker={worker}: fresh frame starts with no pending title recomputation"
        );

        // 1. Set title -> host immediately receives "my-title"; does not mark
        //    update_mode_lines.
        eval_step(
            &mut ev,
            "(modify-frame-parameters nil '((title . \"my-title\")))",
        );
        assert_eq!(
            host.title_changes.take(),
            vec![(root, "my-title".to_string())],
            "worker={worker}: setting title must call set_gui_frame_title"
        );
        assert!(
            !ev.prepare_menu_bars_wants_frame_title(root),
            "worker={worker}: setting explicit title does not need frame-title-format recomputation"
        );

        // 2. Clear title to nil while !explicit-name -> restores fallback name
        //    and marks update_mode_lines so frame-title-format re-evaluates.
        eval_step(&mut ev, "(modify-frame-parameters nil '((title . nil)))");
        assert_eq!(
            host.title_changes.take(),
            vec![(root, "Root".to_string())],
            "worker={worker}: clearing title must push fallback name"
        );
        assert!(
            ev.prepare_menu_bars_wants_frame_title(root),
            "worker={worker}: clearing title with !explicit-name must mark update_mode_lines"
        );

        // 3. Set explicit name -> host immediately receives "my-name".
        eval_step(
            &mut ev,
            "(modify-frame-parameters nil '((name . \"my-name\")))",
        );
        assert_eq!(
            host.title_changes.take(),
            vec![(root, "my-name".to_string())],
            "worker={worker}: setting explicit name must call set_gui_frame_title"
        );

        // 4. Set title over explicit name -> title overrides name.
        eval_step(&mut ev, "(modify-frame-parameters nil '((title . \"t2\")))");
        assert_eq!(
            host.title_changes.take(),
            vec![(root, "t2".to_string())],
            "worker={worker}: title must override explicit name"
        );

        // 5. Clear title while explicit-name is t -> restores explicit "my-name".
        eval_step(&mut ev, "(modify-frame-parameters nil '((title . nil)))");
        assert_eq!(
            host.title_changes.take(),
            vec![(root, "my-name".to_string())],
            "worker={worker}: clearing title with explicit-name must restore explicit name"
        );
    };

    run_seq(false);
    run_seq(true);

    // 6. Fresh World: switching explicit name -> implicit (`name . nil`) marks
    //    update_mode_lines on both main and a worker (GNU xfns.c:2317-2318).
    for worker in [false, true] {
        let (mut ev, host, root) = hosted();
        ev.frame_manager_mut().get_mut(root).unwrap().explicit_name = false;
        let sel_win = ev.frame_manager().get(root).unwrap().selected_window;
        ev.note_chrome_generated(sel_win);
        ev.settle_gnu_redisplay_marks_for_test();
        let eval_step = |ev: &mut Context, form: &str| {
            if worker {
                assert_eq!(on_worker(ev, form), "ok", "{form}");
            } else {
                on_main(ev, form);
            }
        };
        eval_step(
            &mut ev,
            "(modify-frame-parameters nil '((name . \"explicit-n\")))",
        );
        assert_eq!(
            host.title_changes.take(),
            vec![(root, "explicit-n".to_string())]
        );
        assert!(!ev.prepare_menu_bars_wants_frame_title(root));
        eval_step(&mut ev, "(modify-frame-parameters nil '((name . nil)))");
        assert!(
            ev.prepare_menu_bars_wants_frame_title(root),
            "worker={worker}: clearing explicit name to nil must mark update_mode_lines"
        );
    }
}

/// `modify-frame-parameters` with a freshly consed alist containing both
/// `name` and `title` keeps the alist rooted across the `SetTitle` hop GC.
#[test]
fn a_workers_modify_frame_title_keeps_alist_rooted_across_a_hop_gc() {
    use neovm_eval::test_support::authority::park_worker_at_next_host_call_return_for_test;
    let (mut ev, host, root) = hosted();
    let form = "(modify-frame-parameters nil \
                  (list (cons 'title (copy-sequence \"gc-title\")) \
                        (cons 'name (copy-sequence \"gc-name\"))))";
    park_worker_at_next_host_call_return_for_test(&mut ev, "title-gc-worker", form);
    ev.gc_collect_exact();
    on_main(
        &mut ev,
        "(let ((i 0) (acc nil)) \
           (while (< i 4096) (setq acc (cons (cons 999 999) acc) i (1+ i))) nil)",
    );
    ev.gc_collect_exact();
    on_main(&mut ev, "(thread-join title-gc-worker)");
    assert_eq!(
        on_main(&mut ev, "(frame-parameter nil 'name)"),
        "\"gc-name\""
    );
    assert_eq!(
        on_main(&mut ev, "(frame-parameter nil 'title)"),
        "\"gc-title\""
    );
    assert!(
        host.title_changes
            .borrow()
            .contains(&(root, "gc-title".to_string())),
        "expected gc-title host call, got {:?}",
        host.title_changes.borrow()
    );
}

/// Step 11 P4 parallel twin of S3b.3 case 3c: a real hosted parallel owner
/// (`neomacs-make-parallel-thread`) calling `(make-terminal-frame '((tty . ...)
/// (tty-type . ...)))` routes `MainJobRequest::OpenTty` (sealed `NativeMainJob`)
/// to Main's restored Context, opens and installs the TTY host on Main's OS
/// thread, runs any deferred batch redisplay installer on Main, preserves
/// Main's active `let` binding of `tty-erase-char` (F9), and reuses the open
/// terminal on a subsequent parallel owner call for the same device.
#[test]
fn p4_s3b3_3c_parallel_owner_make_terminal_frame_opens_new_tty_via_main_job() {
    use neovm_eval::emacs_core::eval::Context;
    use neovm_eval::emacs_core::eval::protocol::tty_host::{
        OpenedTtyFrameHost, TerminalHost, TtyFrameHostFactory, TtyFrameOpenRequest, TtyFrameSize,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockTerminalHost;
    impl TerminalHost for MockTerminalHost {
        fn suspend_tty(&mut self, _reset_strings: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn resume_tty(&mut self, _set_strings: &[u8]) -> Result<(), String> {
            Ok(())
        }
    }

    struct MockFactory {
        open_count: std::sync::Arc<AtomicUsize>,
        deferred_runs: std::sync::Arc<AtomicUsize>,
        opened_on_main: std::sync::Arc<AtomicUsize>,
        main_thread_id: std::thread::ThreadId,
        deferred_armed: bool,
    }

    impl TtyFrameHostFactory for MockFactory {
        fn open_tty(
            &mut self,
            _request: TtyFrameOpenRequest,
        ) -> Result<OpenedTtyFrameHost, String> {
            self.open_count.fetch_add(1, Ordering::Relaxed);
            if std::thread::current().id() == self.main_thread_id {
                self.opened_on_main.fetch_add(1, Ordering::Relaxed);
            }
            Ok(OpenedTtyFrameHost::new(
                TtyFrameSize::new(96, 30).expect("valid size"),
                neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::default(),
                0x08,
                Box::new(MockTerminalHost),
            ))
        }

        fn take_deferred_redisplay(&mut self) -> Option<Box<dyn FnOnce(&mut Context)>> {
            if !self.deferred_armed {
                return None;
            }
            self.deferred_armed = false;
            let runs = std::sync::Arc::clone(&self.deferred_runs);
            let main_id = self.main_thread_id;
            Some(Box::new(move |ctx| {
                assert_eq!(std::thread::current().id(), main_id);
                assert!(!ctx.is_hosted_green_worker());
                runs.fetch_add(1, Ordering::Relaxed);
            }))
        }
    }

    let open_count = std::sync::Arc::new(AtomicUsize::new(0));
    let deferred_runs = std::sync::Arc::new(AtomicUsize::new(0));
    let opened_on_main = std::sync::Arc::new(AtomicUsize::new(0));
    let host = RecordingDisplayHost::new();
    let mut ev = hosted_on(host);
    ev.set_variable("noninteractive", Value::NIL);
    ev.set_tty_frame_host_factory(Box::new(MockFactory {
        open_count: std::sync::Arc::clone(&open_count),
        deferred_runs: std::sync::Arc::clone(&deferred_runs),
        opened_on_main: std::sync::Arc::clone(&opened_on_main),
        main_thread_id: std::thread::current().id(),
        deferred_armed: true,
    }));

    let dynamic_check = on_main(
        &mut ev,
        "(let ((inside (let ((tty-erase-char 99))
                         (let ((w (neomacs-make-parallel-thread
                                   (lambda ()
                                     (setq p4-3c-f1
                                           (make-terminal-frame
                                            '((tty . \"/dev/pts/neo-parallel\")
                                              (tty-type . \"xterm-256color\"))))
                                     tty-erase-char)
                                   \"p4-3c-par\")))
                           (list (neomacs-thread-parallel-p w)
                                 (thread-join w)
                                 tty-erase-char)))))
           (list inside tty-erase-char))",
    );
    assert_eq!(dynamic_check, "((t 8 99) 8)");
    assert_eq!(open_count.load(Ordering::Relaxed), 1);
    assert_eq!(opened_on_main.load(Ordering::Relaxed), 1);
    assert_eq!(deferred_runs.load(Ordering::Relaxed), 1);
    assert_eq!(
        on_main(
            &mut ev,
            "(list (framep p4-3c-f1) (frame-live-p p4-3c-f1) \
                   (terminal-name (frame-terminal p4-3c-f1)) \
                   (tty-type (frame-terminal p4-3c-f1)) \
                   tty-erase-char \
                   (frame-text-cols p4-3c-f1))"
        ),
        "(t t \"/dev/pts/neo-parallel\" \"xterm-256color\" 8 96)"
    );
    // A second parallel owner opening a frame on the same tty device reuses
    // the already-open terminal without re-opening via factory.
    assert_eq!(
        on_main(
            &mut ev,
            "(let ((w2 (neomacs-make-parallel-thread
                        (lambda ()
                          (setq p4-3c-f2
                                (make-terminal-frame
                                 '((tty . \"/dev/pts/neo-parallel\")
                                   (tty-type . \"xterm-256color\"))))
                          (eq (frame-terminal p4-3c-f1) (frame-terminal p4-3c-f2)))
                        \"p4-3c-reuse\")))
               (thread-join w2))"
        ),
        "t"
    );
    assert_eq!(open_count.load(Ordering::Relaxed), 1);
}
