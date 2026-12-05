//! Phase 2 P1 Step 3: parallel-owner host-service routing through Main's
//! `DisplayHost` (`PARALLEL-IN-HOSTED-r6` §2.4–§2.5).

use super::*;
use crate::emacs_core::eval::{Context, ThreadingMode};
use crate::emacs_core::print::print_value;
use crate::host_effect::contracts::{
    DisplayEventReply, DisplayEventRequest, OwnedNativeData, SelectionHostReply, SelectionRequest,
};
use neomacs_display_protocol::{ImageStateEvent, SelectionOwner};
use neovm_value::error::{EvalResult, Flow};
use neovm_value::value::Value;
use std::cell::RefCell;
use std::num::NonZeroU64;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::ThreadId;
use std::time::Duration;

#[derive(Default)]
struct Recorded {
    clipboard: Option<String>,
    calls: Vec<(&'static str, ThreadId)>,
}

struct RecordingHost(Rc<RefCell<Recorded>>);

impl RecordingHost {
    fn note(&self, call: &'static str) {
        self.0
            .borrow_mut()
            .calls
            .push((call, std::thread::current().id()));
    }
}

impl crate::emacs_core::eval::protocol::DisplayHost for RecordingHost {
    fn realize_gui_frame(
        &mut self,
        _request: crate::emacs_core::eval::GuiFrameHostRequest,
    ) -> Result<(), String> {
        Ok(())
    }
    fn resize_gui_frame(
        &mut self,
        _request: crate::emacs_core::eval::GuiFrameHostRequest,
    ) -> Result<(), String> {
        Ok(())
    }
    fn set_clipboard_text(&mut self, text: Option<&str>) -> Result<(), String> {
        self.note("set_clipboard_text");
        self.0.borrow_mut().clipboard = text.map(str::to_owned);
        Ok(())
    }
    fn clipboard_text(&mut self) -> Result<Option<String>, String> {
        self.note("clipboard_text");
        Ok(self.0.borrow().clipboard.clone())
    }
    fn set_primary_selection_text(&mut self, _text: Option<&str>) -> Result<(), String> {
        Ok(())
    }
    fn primary_selection_text(&mut self) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn primary_selection_owner(&mut self) -> Result<SelectionOwner, String> {
        Ok(SelectionOwner::None)
    }
    fn display_reset(&self) {
        self.note("display_reset");
    }
    fn reconcile_image_catalog_for_media_rebuild(&self, _event: ImageStateEvent) {
        self.note("reconcile_image_catalog");
    }
}

struct Watchdog(Arc<AtomicBool>);

impl Watchdog {
    fn arm(row: &'static str) -> Self {
        let done = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&done);
        std::thread::spawn(move || {
            for _ in 0..300 {
                std::thread::sleep(Duration::from_millis(100));
                if flag.load(Ordering::Acquire) {
                    return;
                }
            }
            eprintln!("{row}: no progress in 30 s (deadlock)");
            std::process::exit(3);
        });
        Self(done)
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn p1_test_clipboard_roundtrip(ctx: &mut Context) -> EvalResult {
    let reply = ctx.green_host_selection(SelectionRequest::ClipboardSet(Some(
        "from-parallel-owner".to_owned(),
    )))?;
    assert_eq!(reply, SelectionHostReply::Set);
    let read = ctx.green_host_selection(SelectionRequest::ClipboardGet)?;
    match read {
        SelectionHostReply::Clipboard(Some(text)) => Ok(Value::string(text)),
        other => panic!("unexpected clipboard reply: {other:?}"),
    }
}

fn p1_test_display_reset(ctx: &mut Context) -> EvalResult {
    let reply = ctx.green_host_display_event(DisplayEventRequest::DisplayReset)?;
    assert_eq!(reply, DisplayEventReply::Done);
    Ok(Value::T)
}

fn hosted_parallel() -> (Context, Rc<RefCell<Recorded>>) {
    crate::test_utils::init_test_tracing();
    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0(
            "p1-test-clipboard-roundtrip",
            p1_test_clipboard_roundtrip
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0("p1-test-display-reset", p1_test_display_reset)
    ));
    ctx.start_green_threads().expect("green runtime starts");
    let recorded = Rc::new(RefCell::new(Recorded::default()));
    ctx.set_display_host(Box::new(RecordingHost(Rc::clone(&recorded))));
    assert!(ctx.in_hosted_green_session());
    ctx.set_allow_hosted_parallel_era(true);
    (ctx, recorded)
}

#[test]
fn parallel_requester_completion_target_and_stale_turn_rejection() {
    crate::test_utils::init_test_tracing();
    let worker = ThreadKey::Worker(NonZeroU64::new(42).unwrap());
    let turn1 = SerialTurnId::new(NonZeroU64::new(1).unwrap());
    let turn2 = SerialTurnId::new(NonZeroU64::new(2).unwrap());
    let target1 = ParallelTarget {
        owner: worker,
        turn: turn1,
    };
    let target2 = ParallelTarget {
        owner: worker,
        turn: turn2,
    };
    assert_eq!(
        HostRequester::parallel(target1).completion_target(),
        CompletionTarget::Parallel(target1)
    );
    assert!(!CompletionTarget::Parallel(target1).is_local());

    // Submit and settle against `Control`, then verify mismatched `SerialTurnId`
    // is rejected while matching `target1` succeeds.
    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    let baton = TurnRight::from(ctx.start_green_runtime().unwrap());
    let control = ctx.with_green_runtime(|rt| Arc::clone(&rt.control));
    let main_rx = control.register_main();
    let (_wake, _hint) = control.register_parallel(worker);
    let authority = HostOwnerAuthority::from_baton(&baton);
    let (submitted_target, key) = control
        .submit_parallel_host_request(
            &authority,
            worker,
            OwnedNativeData::SelectionRequest(SelectionRequest::ClipboardGet),
        )
        .expect("submit parallel host request");
    assert_eq!(submitted_target.owner, worker);
    assert_ne!(
        submitted_target.turn,
        SerialTurnId::new(NonZeroU64::new(999_999).unwrap())
    );

    let _taken = control
        .take_parallel_host_request(key)
        .expect("request queued for Main");
    let ret = control.complete_parallel_host_service(
        key,
        transport::NativeOutcome::Reply(transport::NativeReply::Returned(
            OwnedNativeData::SelectionReply(SelectionHostReply::Clipboard(Some("ok".to_owned()))),
        )),
        baton,
        &main_rx,
    );
    let baton = match ret {
        super::super::scheduler::ServiceReturn::ResumeMain(baton) => baton,
        other => panic!("expected ResumeMain, got {other:?}"),
    };
    let authority = HostOwnerAuthority::from_baton(&baton);

    let wrong_target = ParallelTarget {
        owner: worker,
        turn: SerialTurnId::new(
            NonZeroU64::new(submitted_target.turn.get().get().wrapping_add(1)).unwrap(),
        ),
    };
    assert!(
        matches!(
            control.take_parallel_host_settlement(&authority, wrong_target, key),
            Err(HostRootError::ForeignOwner)
        ),
        "stale SerialTurnId must not claim settlement"
    );
    let (settlement, leases) = control
        .take_parallel_host_settlement(&authority, submitted_target, key)
        .expect("matching SerialTurnId claims settlement");
    assert!(leases.is_empty());
    assert!(matches!(
        settlement,
        transport::NativeSettlement::Completed(transport::NativeOutcome::Reply(_))
    ));
    let _ = target2;
    control.unregister_parallel(worker);
}

#[test]
fn parallel_owner_routes_selection_and_typed_host_requests_while_main_in_thread_join() {
    let _watchdog = Watchdog::arm("parallel_owner_routes_selection_and_typed_host_requests");
    let main_tid = std::thread::current().id();
    let (mut ctx, recorded) = hosted_parallel();

    let result = ctx
        .eval_str(
            "(let* ((th (neomacs-make-parallel-thread
                         (lambda ()
                           (list (p1-test-clipboard-roundtrip)
                                 (p1-test-display-reset)))))
                    (is-par (neomacs-thread-parallel-p th))
                    (joined (thread-join th)))
               (list is-par joined))",
        )
        .expect("hosted parallel host calls succeed");
    assert_eq!(
        print_value(&result),
        "(t (\"from-parallel-owner\" t))",
        "parallel owner must run in real parallel era and receive DisplayHost replies"
    );

    let rec = recorded.borrow();
    assert_eq!(rec.clipboard.as_deref(), Some("from-parallel-owner"));
    assert_eq!(
        rec.calls.len(),
        3,
        "expected set_clipboard_text, clipboard_text, display_reset; got {:?}",
        rec.calls
    );
    assert_eq!(rec.calls[0].0, "set_clipboard_text");
    assert_eq!(rec.calls[1].0, "clipboard_text");
    assert_eq!(rec.calls[2].0, "display_reset");
    for (name, tid) in &rec.calls {
        assert_eq!(
            *tid, main_tid,
            "DisplayHost::{name} must run strictly on Main's OS thread"
        );
    }
}

#[test]
fn parallel_owner_routes_selection_request_while_main_in_main_native_sleep() {
    let _watchdog = Watchdog::arm("parallel_owner_routes_selection_while_main_in_main_native");
    let main_tid = std::thread::current().id();
    let (mut ctx, recorded) = hosted_parallel();

    // Main enters `sleep-for` (MainNative / NativeRelease::EraIdle) while the
    // parallel owner submits DisplayHost requests; Main must wake via
    // `HostServiceReady`, serve on Main's OS thread, and resume cleanly.
    let result = ctx
        .eval_str(
            "(let* ((th (neomacs-make-parallel-thread
                         (lambda ()
                           (p1-test-clipboard-roundtrip))))
                    (is-par (neomacs-thread-parallel-p th)))
               (sleep-for 0.15)
               (list is-par (thread-join th)))",
        )
        .expect("MainNative serves parallel host requests cleanly");
    assert_eq!(print_value(&result), "(t \"from-parallel-owner\")");

    let rec = recorded.borrow();
    assert!(
        rec.calls
            .iter()
            .any(|(name, _)| *name == "set_clipboard_text")
            && rec.calls.iter().any(|(name, _)| *name == "clipboard_text"),
        "expected clipboard calls recorded; got {:?}",
        rec.calls
    );
    for (name, tid) in &rec.calls {
        assert_eq!(
            *tid, main_tid,
            "DisplayHost::{name} must run strictly on Main's OS thread during MainNative"
        );
    }
}

#[test]
fn parallel_host_close_wakes_and_f8_signal_suppression() {
    crate::test_utils::init_test_tracing();
    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    let baton = TurnRight::from(ctx.start_green_runtime().unwrap());
    let control = ctx.with_green_runtime(|rt| Arc::clone(&rt.control));
    let worker = ThreadKey::Worker(NonZeroU64::new(77).unwrap());
    let (wake, _hint) = control.register_parallel(worker);
    let authority = HostOwnerAuthority::from_baton(&baton);

    // 1. F8 pre-dispatch suppression on cancellable request (`SelectionRequest`).
    let (target_cancellable, key_cancellable) = control
        .submit_parallel_host_request(
            &authority,
            worker,
            OwnedNativeData::SelectionRequest(SelectionRequest::ClipboardGet),
        )
        .expect("submit cancellable request");
    assert!(
        control.cancel_parallel_host_request_for_signal(worker, key_cancellable),
        "cancellable Reserved parallel host request must be suppressed by thread-signal (F8)"
    );
    let (settlement, _) = control
        .take_parallel_host_settlement(&authority, target_cancellable, key_cancellable)
        .expect("suppressed request settled immediately");
    assert!(matches!(
        settlement,
        transport::NativeSettlement::Completed(transport::NativeOutcome::Interrupted(
            CancelReason::TargetSignal
        ))
    ));

    // 2. F8 preservation on `defers_cancellation()` request (`FrameHostRequest::Destroy`):
    //    `cancel_parallel_host_request_for_signal` recognizes the parallel key
    //    (`true`) but does NOT suppress or settle it pre-dispatch.
    let (target_deferred, key_deferred) = control
        .submit_parallel_host_request(
            &authority,
            worker,
            OwnedNativeData::FrameHostRequest(
                crate::host_effect::contracts::FrameHostRequest::Destroy { frame: 1 },
            ),
        )
        .expect("submit defers_cancellation request");
    assert!(
        control.cancel_parallel_host_request_for_signal(worker, key_deferred),
        "cancel_parallel_host_request_for_signal handles parallel key"
    );
    assert!(
        control
            .take_parallel_host_settlement(&authority, target_deferred, key_deferred)
            .is_err(),
        "defers_cancellation() request must NOT be settled/suppressed pre-dispatch (F8)"
    );

    // 3. `Control::close()` settles pending parallel host request with
    //    `HostClosed` and wakes `OwnerWake`.
    let control_wait = Arc::clone(&control);
    let wake_wait = wake.clone();
    let waiter = std::thread::spawn(move || {
        control_wait.wait_parallel_host_settlement(worker, key_deferred, &wake_wait)
    });
    std::thread::sleep(Duration::from_millis(10));
    control.close();
    let outcome = waiter.join().expect("waiter exits on Control::close()");
    assert!(matches!(outcome, super::super::ParallelWaitOutcome::Woken));
    let (closed_settlement, _) = control
        .take_parallel_host_settlement(&authority, target_deferred, key_deferred)
        .expect("closed request has HostClosed settlement");
    assert!(matches!(
        closed_settlement,
        transport::NativeSettlement::Completed(transport::NativeOutcome::HostClosed)
    ));
    control.unregister_parallel(worker);
}
