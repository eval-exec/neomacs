use super::super::BoundedJoinOutcome;
use super::RenderLoopHost;
use std::sync::mpsc;
use std::thread::ThreadId;
use std::time::Duration;

const DEADLINE: Duration = Duration::from_secs(30);

/// AppKit accepts only the process's first thread, so the render loop has to
/// run on the thread that started the session while Lisp runs elsewhere.
#[test]
fn render_loops_run_on_the_thread_that_started_the_session() {
    let caller = std::thread::current().id();
    let (session, loops) = RenderLoopHost::run_session(|host| {
        let (sender, loops) = mpsc::channel::<ThreadId>();
        let handles = [(); 2].map(|()| {
            let sender = sender.clone();
            host.start(move || sender.send(std::thread::current().id()).unwrap())
                .unwrap()
        });
        for handle in handles {
            assert_eq!(handle.join_bounded(DEADLINE), BoundedJoinOutcome::Joined);
        }
        (
            std::thread::current().id(),
            loops.try_iter().collect::<Vec<_>>(),
        )
    });
    assert_ne!(session, caller);
    assert_eq!(loops, [caller, caller]);
}

#[test]
fn a_panicking_render_loop_leaves_the_session_running() {
    let result = RenderLoopHost::run_session(|host| {
        let failed = host.start(|| panic!("render loop failure")).unwrap();
        assert_eq!(failed.join_bounded(DEADLINE), BoundedJoinOutcome::Joined);
        let next = host.start(|| {}).unwrap();
        next.join_bounded(DEADLINE)
    });
    assert_eq!(result, BoundedJoinOutcome::Joined);
}

/// The evaluator owns the host and is leaked at exit, so the session's end
/// cannot depend on the host being dropped.
#[test]
fn a_session_that_leaks_its_host_still_ends() {
    assert_eq!(
        RenderLoopHost::run_session(|host| {
            std::mem::forget(host);
            7
        }),
        7
    );
}

/// A module can hold the main thread while Lisp asks for a frame. A request
/// that gives up must not leave a loop behind to run later: the event loop can
/// be created only once.
#[test]
fn a_canceled_render_loop_never_runs() {
    let (canceled, next, ran) = RenderLoopHost::run_session(|host| {
        let (release, held) = mpsc::channel::<()>();
        let (sender, ran) = mpsc::channel();
        let busy = host
            .start(move || {
                let _ = held.recv();
            })
            .unwrap();
        let waiting_sender = sender.clone();
        let waiting = host
            .start(move || waiting_sender.send("canceled").unwrap())
            .unwrap();
        let canceled = waiting.cancel_unstarted();
        drop(release);
        assert_eq!(busy.join_bounded(DEADLINE), BoundedJoinOutcome::Joined);
        let next = host.start(move || sender.send("next").unwrap()).unwrap();
        let first = ran.recv_timeout(DEADLINE).unwrap();
        let next_canceled = next.cancel_unstarted();
        (
            canceled,
            next_canceled,
            [first].into_iter().chain(ran).collect::<Vec<_>>(),
        )
    });
    assert!(canceled);
    assert!(!next, "a loop that has started cannot be canceled");
    assert_eq!(ran, ["next"]);
}
