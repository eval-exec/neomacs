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
