//! F6 central blocking-wait QSBR tests (`PVM-ARCHITECTURE.md` r7 §5.5 F6):
//! verifies that while Main is blocked in `read-event` (host input wait) or
//! `accept-process-output` (process poller wait), Main's QSBR participant is
//! `EPOCH_INACTIVE (0)` so an owner thread entering
//! `backpressure_wait_outside_locks` drains promptly instead of deadlocking.

use neovm_core::emacs_core::eval::keyboard::{InputEvent, KeyEvent};
use neovm_core::emacs_core::eval::protocol::DisplayHost;
use neovm_core::host_input::HostInputPublisher;
use neovm_value::tagged::gc::{
    BackingTraceKind, EPOCH_INACTIVE, ParticipantRole, QsbrSafepointScope, ReclaimRegistry,
    RetiredBlockHeader, TraceLease,
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Condition-poll `reg` until Main's QSBR participant observes `EPOCH_INACTIVE`,
/// failing the test immediately if `timeout` elapses (never falls through
/// silently, and uses no fixed upfront sleep).
fn wait_until_main_inactive(reg: &ReclaimRegistry, timeout: Duration, label: &str) {
    let deadline = Instant::now() + timeout;
    loop {
        if reg
            .participant_epochs_snapshot()
            .iter()
            .any(|&(role, epoch)| role == ParticipantRole::Main && epoch == EPOCH_INACTIVE)
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "HangCap exceeded ({timeout:?}) waiting for Main to enter EPOCH_INACTIVE in {label}; snapshot={:?}",
            reg.participant_epochs_snapshot()
        );
        thread::yield_now();
    }
}

struct WaitTestBacking {
    header: RetiredBlockHeader,
    freed: Arc<AtomicUsize>,
    _payload: [u64; 8],
}

impl WaitTestBacking {
    fn alloc(freed: Arc<AtomicUsize>) -> *mut Self {
        Box::into_raw(Box::new(Self {
            header: RetiredBlockHeader::new(),
            freed,
            _payload: [0x55AA_55AA; 8],
        }))
    }

    unsafe fn drop_erased(ptr: *mut u8) {
        let boxed = unsafe { Box::from_raw(ptr.cast::<Self>()) };
        boxed.freed.fetch_add(1, Ordering::Release);
    }
}

#[test]
fn f6_backpressure_drains_while_main_sits_in_read_event() {
    let mut ctx = neovm_core::emacs_core::eval_hook_installers::new_context();
    let publisher = HostInputPublisher::install(&mut ctx);
    let reg = Arc::clone(ctx.tagged_heap().reclaim_registry());
    // Low high-water so 4 retired blocks immediately enter backpressure.
    reg.set_high_water_bytes_for_test(128);

    let drained_flag = Arc::new(AtomicBool::new(false));
    let freed = Arc::new(AtomicUsize::new(0));
    let drained_bg = Arc::clone(&drained_flag);
    let freed_bg = Arc::clone(&freed);
    let reg_bg = Arc::clone(&reg);

    struct ReleaseReadEventOnDrop(HostInputPublisher);
    impl Drop for ReleaseReadEventOnDrop {
        fn drop(&mut self) {
            let _ = self.0.send(InputEvent::key_press(KeyEvent::char('q')));
        }
    }

    let owner = thread::spawn(move || {
        let _release = ReleaseReadEventOnDrop(publisher);
        wait_until_main_inactive(&reg_bg, Duration::from_secs(3), "read-event");
        let mut participant = reg_bg.register_with_sink(ParticipantRole::Owner, None);
        let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
        participant.enter_pin();
        for _ in 0..4 {
            let b = WaitTestBacking::alloc(Arc::clone(&freed_bg));
            let mut res = participant.try_reserve_retire(1).unwrap();
            unsafe {
                let _ = res.finish_publish_retire(
                    Some(&(*b).header),
                    b.cast::<u8>(),
                    WaitTestBacking::drop_erased,
                    64,
                    BackingTraceKind::ByteOnly,
                    TraceLease::None,
                    false,
                );
            }
        }
        // Main sits in `(read-event)` with no wall-clock timeout; F6 requires
        // Main to be EPOCH_INACTIVE so backpressure drains before `_release`
        // delivers the key press on drop.
        let ok = participant.backpressure_wait_outside_locks(
            &mut sp,
            Some(Duration::from_secs(3)),
            || false,
        );
        drained_bg.store(ok, Ordering::Release);
        drop(participant);
    });

    let ev = ctx
        .eval_str("(read-event)")
        .expect("read-event must succeed");
    owner.join().unwrap();

    assert_eq!(ev, neovm_core::emacs_core::Value::fixnum('q' as i64));
    assert!(
        drained_flag.load(Ordering::Acquire),
        "F6 violation: backpressure stalled while Main sat in read-event (Main stayed pinned)"
    );
    assert_eq!(freed.load(Ordering::Acquire), 4);
}

#[test]
fn f6_backpressure_drains_while_main_sits_in_accept_process_output() {
    use std::io::Write;
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    let port = listener.local_addr().expect("listener local_addr").port();

    let mut ctx = neovm_core::emacs_core::eval_hook_installers::new_context();
    let reg = Arc::clone(ctx.tagged_heap().reclaim_registry());
    reg.set_high_water_bytes_for_test(128);

    ctx.eval_str(&format!(
        "(setq f6-proc (make-network-process :name \"f6-wait\" :host \"127.0.0.1\" :service {port} :noquery t))"
    ))
    .expect("make-network-process");
    let status = ctx
        .eval_str("(process-status f6-proc)")
        .expect("process-status");
    assert_eq!(
        status,
        neovm_core::emacs_core::Value::symbol("open"),
        "network process must be open before accept-process-output"
    );
    let (peer, _) = listener.accept().expect("accept loopback client");

    struct ReleaseSocketOnDrop(Option<std::net::TcpStream>);
    impl Drop for ReleaseSocketOnDrop {
        fn drop(&mut self) {
            if let Some(mut stream) = self.0.take() {
                let _ = stream.write_all(b"f6-wake\n");
                let _ = stream.flush();
            }
        }
    }

    let drained_flag = Arc::new(AtomicBool::new(false));
    let freed = Arc::new(AtomicUsize::new(0));
    let drained_bg = Arc::clone(&drained_flag);
    let freed_bg = Arc::clone(&freed);
    let reg_bg = Arc::clone(&reg);

    let owner = thread::spawn(move || {
        let _release = ReleaseSocketOnDrop(Some(peer));
        wait_until_main_inactive(&reg_bg, Duration::from_secs(3), "accept-process-output");
        let mut participant = reg_bg.register_with_sink(ParticipantRole::Owner, None);
        let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
        participant.enter_pin();
        for _ in 0..4 {
            let b = WaitTestBacking::alloc(Arc::clone(&freed_bg));
            let mut res = participant.try_reserve_retire(1).unwrap();
            unsafe {
                let _ = res.finish_publish_retire(
                    Some(&(*b).header),
                    b.cast::<u8>(),
                    WaitTestBacking::drop_erased,
                    64,
                    BackingTraceKind::ByteOnly,
                    TraceLease::None,
                    false,
                );
            }
        }
        // Main sits in `(accept-process-output f6-proc)` with no wall-clock
        // timeout; backpressure MUST drain before `_release` writes to the
        // loopback socket and wakes Main.
        let ok = participant.backpressure_wait_outside_locks(
            &mut sp,
            Some(Duration::from_secs(3)),
            || false,
        );
        drained_bg.store(ok, Ordering::Release);
        drop(participant);
    });

    let got_output = ctx
        .eval_str("(accept-process-output f6-proc)")
        .expect("accept-process-output");
    let _ = ctx.eval_str("(delete-process f6-proc)");
    owner.join().unwrap();

    assert_eq!(
        got_output,
        neovm_core::emacs_core::Value::T,
        "accept-process-output must wake when owner writes to peer socket"
    );
    assert!(
        drained_flag.load(Ordering::Acquire),
        "F6 violation: backpressure stalled while Main sat in accept-process-output (Main stayed pinned)"
    );
    assert_eq!(freed.load(Ordering::Acquire), 4);
}

/// N1 regression: `read-event` waiting on the host input channel must re-pin
/// Main's QSBR participant BEFORE every 10 ms `has_pending_quit_char_for_read_char`
/// check (failing closed in release builds if any heap read occurs unpinned),
/// while still unpinning across each OS `recv_timeout` slice so owner
/// backpressure drains.
#[test]
fn n1_read_event_quit_check_runs_pinned() {
    let mut ctx = neovm_core::emacs_core::eval_hook_installers::new_context();
    let (_tx, rx) = crossbeam_channel::unbounded();
    ctx.attach_input_receiver(
        neovm_core::emacs_core::eval::host_input::HostInputReceiver::from_receiver(rx),
    );

    let before = neovm_core::emacs_core::eval::reclaim_pinned_heap_access_checks_for_test();
    // 1. Exercise `wait_for_next_host_input_event` (the `WaitBlock::HostInputChannel`
    //    fallback under `read-event` / `read-char`, `keyboard.rs:3789-3858`):
    //    runs `has_pending_quit_char_for_read_char()` every 10 ms slice.
    let got_event = ctx
        .wait_for_next_host_input_event(Duration::from_millis(35), true)
        .expect("host input wait must succeed with pinned quit checks");
    assert!(!got_event);
    let after_channel = neovm_core::emacs_core::eval::reclaim_pinned_heap_access_checks_for_test();
    assert!(
        after_channel > before,
        "N1 test must actually execute pinned has_pending_quit_char_for_read_char checks (before={before}, after={after_channel})"
    );

    // 2. Also exercise top-level Lisp `(read-event nil nil 0.04)`.
    let res = ctx
        .eval_str("(read-event nil nil 0.04)")
        .expect("read-event timeout must succeed with pinned quit checks");
    assert_eq!(res, neovm_core::emacs_core::Value::NIL);
}

/// N1 regression: `call-process` waiting on a synchronous child must re-pin
/// Main's QSBR participant BEFORE every `maybe_quit` / `maybe_quit_slow`
/// check (e.g. with `inhibit-quit = t` and `quit-flag = t`, forcing
/// `maybe_quit_slow` to read Lisp variables on every 50 ms poll slice), while
/// still unpinning across the OS poll wait so owner backpressure drains.
#[test]
fn n1_call_process_maybe_quit_runs_pinned() {
    let mut ctx = neovm_core::emacs_core::eval_hook_installers::new_context();
    let reg = Arc::clone(ctx.tagged_heap().reclaim_registry());
    reg.set_high_water_bytes_for_test(128);

    let drained_flag = Arc::new(AtomicBool::new(false));
    let freed = Arc::new(AtomicUsize::new(0));
    let drained_bg = Arc::clone(&drained_flag);
    let freed_bg = Arc::clone(&freed);
    let reg_bg = Arc::clone(&reg);

    let owner = thread::spawn(move || {
        wait_until_main_inactive(&reg_bg, Duration::from_secs(3), "call-process");
        let mut participant = reg_bg.register_with_sink(ParticipantRole::Owner, None);
        let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
        participant.enter_pin();
        for _ in 0..4 {
            let b = WaitTestBacking::alloc(Arc::clone(&freed_bg));
            let mut res = participant.try_reserve_retire(1).unwrap();
            unsafe {
                let _ = res.finish_publish_retire(
                    Some(&(*b).header),
                    b.cast::<u8>(),
                    WaitTestBacking::drop_erased,
                    64,
                    BackingTraceKind::ByteOnly,
                    TraceLease::None,
                    false,
                );
            }
        }
        let ok = participant.backpressure_wait_outside_locks(
            &mut sp,
            Some(Duration::from_secs(2)),
            || false,
        );
        drained_bg.store(ok, Ordering::Release);
        drop(participant);
    });

    // `inhibit-quit = t` + `quit-flag = t` forces `maybe_quit_slow()` (which
    // reads Lisp variables) on EVERY 50 ms poll slice inside `call-process`.
    let before = neovm_core::emacs_core::eval::reclaim_pinned_heap_access_checks_for_test();
    let rc = ctx
        .eval_str(
            "(let ((inhibit-quit t) (quit-flag t)) (call-process \"sleep\" nil nil nil \"0.8\"))",
        )
        .expect("call-process must succeed with pinned maybe_quit_slow");
    owner.join().unwrap();
    let after = neovm_core::emacs_core::eval::reclaim_pinned_heap_access_checks_for_test();
    assert!(
        after > before,
        "N1 test must actually execute pinned maybe_quit_slow checks during call-process (before={before}, after={after})"
    );

    assert_eq!(rc, neovm_core::emacs_core::Value::fixnum(0));
    assert!(
        drained_flag.load(Ordering::Acquire),
        "F6 violation: backpressure stalled while Main sat in call-process"
    );
    assert_eq!(freed.load(Ordering::Acquire), 4);
}

/// F6 regression (Round 5 item 1): batch `read-string` reading from a blocking
/// stdin pipe must suspend Main's QSBR pin across `stdin().read_line(...)` so
/// a concurrent owner thread's `RetireBag` backpressure drains before a line
/// arrives on stdin.
#[cfg(unix)]
#[test]
fn f6_backpressure_drains_while_main_sits_in_batch_read_string() {
    use std::io::Write;
    use std::os::unix::io::FromRawFd;

    let mut fds = [0i32; 2];
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0, "pipe() failed");
    let (read_fd, write_fd) = (fds[0], fds[1]);
    let saved_stdin = unsafe { libc::dup(libc::STDIN_FILENO) };
    assert!(saved_stdin >= 0, "dup(stdin) failed");
    assert_eq!(
        unsafe { libc::dup2(read_fd, libc::STDIN_FILENO) },
        libc::STDIN_FILENO,
        "dup2(pipe_read, stdin) failed"
    );
    unsafe {
        libc::close(read_fd);
    }

    struct RestoreStdin(i32);
    impl Drop for RestoreStdin {
        fn drop(&mut self) {
            unsafe {
                let _ = libc::dup2(self.0, libc::STDIN_FILENO);
                let _ = libc::close(self.0);
            }
        }
    }
    let _restore_stdin = RestoreStdin(saved_stdin);
    let mut writer = unsafe { std::fs::File::from_raw_fd(write_fd) };

    let mut ctx = neovm_core::emacs_core::eval_hook_installers::new_context();
    let reg = Arc::clone(ctx.tagged_heap().reclaim_registry());
    reg.set_high_water_bytes_for_test(128);

    let drained_flag = Arc::new(AtomicBool::new(false));
    let freed = Arc::new(AtomicUsize::new(0));
    let drained_bg = Arc::clone(&drained_flag);
    let freed_bg = Arc::clone(&freed);
    let reg_bg = Arc::clone(&reg);

    let owner = thread::spawn(move || {
        wait_until_main_inactive(&reg_bg, Duration::from_secs(3), "batch read-string");
        let mut participant = reg_bg.register_with_sink(ParticipantRole::Owner, None);
        let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
        participant.enter_pin();
        for _ in 0..4 {
            let b = WaitTestBacking::alloc(Arc::clone(&freed_bg));
            let mut res = participant.try_reserve_retire(1).unwrap();
            unsafe {
                let _ = res.finish_publish_retire(
                    Some(&(*b).header),
                    b.cast::<u8>(),
                    WaitTestBacking::drop_erased,
                    64,
                    BackingTraceKind::ByteOnly,
                    TraceLease::None,
                    false,
                );
            }
        }
        let ok = participant.backpressure_wait_outside_locks(
            &mut sp,
            Some(Duration::from_secs(2)),
            || false,
        );
        drained_bg.store(ok, Ordering::Release);
        drop(participant);
        // Only now deliver the stdin line so Main's `read-string` completes.
        writer
            .write_all(b"hello-f6\n")
            .expect("write line to stdin pipe");
        writer.flush().expect("flush stdin pipe");
    });

    let val = ctx
        .eval_str("(let ((noninteractive t)) (read-string \"f6> \"))")
        .expect("batch read-string must succeed");
    owner.join().unwrap();

    assert_eq!(val, neovm_core::emacs_core::Value::string("hello-f6"));
    assert!(
        drained_flag.load(Ordering::Acquire),
        "F6 violation: backpressure stalled while Main sat in batch read-string"
    );
    assert_eq!(freed.load(Ordering::Acquire), 4);
}

/// F6 regression (Round 5 item 2): `wait_for_initial_window_ready_where_hosted`
/// on `HostRouteTier::LocalMain` must suspend Main's QSBR pin across
/// `DisplayHost::wait_for_initial_window_ready()` so owner backpressure drains
/// while Main awaits initial GUI renderer readiness.
#[test]
fn f6_backpressure_drains_while_main_sits_in_wait_for_initial_window_ready() {
    struct BlockingInitialWindowHost {
        release: Arc<(Mutex<bool>, Condvar)>,
    }

    impl DisplayHost for BlockingInitialWindowHost {
        fn realize_gui_frame(
            &mut self,
            _request: neovm_core::emacs_core::GuiFrameHostRequest,
        ) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(
            &mut self,
            _request: neovm_core::emacs_core::GuiFrameHostRequest,
        ) -> Result<(), String> {
            Ok(())
        }

        fn wait_for_initial_window_ready(
            &self,
            _map_timeout: Duration,
        ) -> neovm_eval::emacs_core::eval::InitialWindowReadyOutcome {
            let (lock, cv) = &*self.release;
            let mut ready = lock.lock().unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while !*ready {
                let remaining = deadline.saturating_duration_since(Instant::now());
                assert!(
                    !remaining.is_zero(),
                    "HangCap exceeded waiting for test host release"
                );
                let (guard, _) = cv.wait_timeout(ready, remaining).unwrap();
                ready = guard;
            }
            neovm_eval::emacs_core::eval::InitialWindowReadyOutcome::Ready
        }
    }

    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let mut ctx = neovm_core::emacs_core::eval_hook_installers::new_context();
    ctx.set_display_host(Box::new(BlockingInitialWindowHost {
        release: Arc::clone(&release),
    }));
    let reg = Arc::clone(ctx.tagged_heap().reclaim_registry());
    reg.set_high_water_bytes_for_test(128);

    let drained_flag = Arc::new(AtomicBool::new(false));
    let freed = Arc::new(AtomicUsize::new(0));
    let drained_bg = Arc::clone(&drained_flag);
    let freed_bg = Arc::clone(&freed);
    let reg_bg = Arc::clone(&reg);
    let release_bg = Arc::clone(&release);

    let owner = thread::spawn(move || {
        wait_until_main_inactive(
            &reg_bg,
            Duration::from_secs(3),
            "wait_for_initial_window_ready",
        );
        let mut participant = reg_bg.register_with_sink(ParticipantRole::Owner, None);
        let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
        participant.enter_pin();
        for _ in 0..4 {
            let b = WaitTestBacking::alloc(Arc::clone(&freed_bg));
            let mut res = participant.try_reserve_retire(1).unwrap();
            unsafe {
                let _ = res.finish_publish_retire(
                    Some(&(*b).header),
                    b.cast::<u8>(),
                    WaitTestBacking::drop_erased,
                    64,
                    BackingTraceKind::ByteOnly,
                    TraceLease::None,
                    false,
                );
            }
        }
        let ok = participant.backpressure_wait_outside_locks(
            &mut sp,
            Some(Duration::from_secs(2)),
            || false,
        );
        drained_bg.store(ok, Ordering::Release);
        drop(participant);
        let (lock, cv) = &*release_bg;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    });

    ctx.wait_for_initial_window_ready_where_hosted(Duration::from_millis(100))
        .expect("wait_for_initial_window_ready_where_hosted must succeed");
    owner.join().unwrap();

    assert!(
        drained_flag.load(Ordering::Acquire),
        "F6 violation: backpressure stalled while Main sat in wait_for_initial_window_ready"
    );
    assert_eq!(freed.load(Ordering::Acquire), 4);
}
