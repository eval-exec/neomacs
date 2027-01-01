//! Phase 2 P1 Step 3: parallel-owner host-service routing through Main's
//! `DisplayHost` (`PARALLEL-IN-HOSTED-r6` §2.4–§2.5).

use super::*;
use crate::emacs_core::eval::{Context, ThreadingMode};
use crate::emacs_core::print::print_value;
use crate::host_effect::contracts::{
    DisplayEventReply, DisplayEventRequest, OwnedNativeData, SelectionHostReply, SelectionRequest,
};
use neomacs_display_protocol::{ImageStateEvent, SelectionOwner};
use neovm_value::error::EvalResult;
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
    destroyed_frames: std::collections::HashSet<u64>,
    destroyed_surfaces: Vec<u32>,
    destroyed_videos: Vec<u32>,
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
    fn clipboard_text(
        &mut self,
    ) -> Result<Option<neomacs_display_protocol::SelectionValue>, String> {
        self.note("clipboard_text");
        Ok(self
            .0
            .borrow()
            .clipboard
            .clone()
            .map(neomacs_display_protocol::SelectionValue::Decoded))
    }
    fn set_primary_selection_text(&mut self, _text: Option<&str>) -> Result<(), String> {
        Ok(())
    }
    fn primary_selection_text(
        &mut self,
    ) -> Result<Option<neomacs_display_protocol::SelectionValue>, String> {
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
    fn is_gui_frame_destroyed(&self, frame_id: neovm_value::display_vocab::FrameId) -> bool {
        self.0.borrow().destroyed_frames.contains(&frame_id.0)
    }
    fn destroy_shader_surface(&self, surface_id: u32) -> Result<(), String> {
        self.note("destroy_shader_surface");
        self.0.borrow_mut().destroyed_surfaces.push(surface_id);
        Ok(())
    }
    fn destroy_video(&self, video_id: neomacs_display_protocol::VideoId) -> Result<(), String> {
        self.note("destroy_video");
        self.0.borrow_mut().destroyed_videos.push(video_id.get());
        Ok(())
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
        SelectionHostReply::Clipboard(Some(
            crate::host_effect::contracts::SelectionValueReply::Decoded(text),
        )) => Ok(Value::string(text)),
        other => panic!("unexpected clipboard reply: {other:?}"),
    }
}

fn p1_test_display_reset(ctx: &mut Context) -> EvalResult {
    let reply = ctx.green_host_display_event(DisplayEventRequest::DisplayReset)?;
    assert_eq!(reply, DisplayEventReply::Done);
    Ok(Value::T)
}

fn p1_test_timed_display_reset(ctx: &mut Context) -> EvalResult {
    let t0 = std::time::Instant::now();
    let reply = ctx.green_host_display_event(DisplayEventRequest::DisplayReset)?;
    let elapsed_ns = t0.elapsed().as_nanos().min(i64::MAX as u128) as i64;
    assert_eq!(reply, DisplayEventReply::Done);
    Ok(Value::fixnum(elapsed_ns))
}

fn p1_hop_weak_probe(ctx: &mut Context, weak_ht: Value, root_it_val: Value) -> EvalResult {
    let root_it = root_it_val.is_truthy();
    let probe_key = Value::symbol("p1-weak-probe");
    // Fresh heap object observed weakly by `weak_ht` so GC can prove both:
    // - when passed to `routed_host_hop(&fresh, ...)`, the wake-to-regrant GC
    //   window keeps `fresh` alive;
    // - when NOT passed (`routed_host_hop(&(), ...)`), the exact same GC
    //   sweeps the weak entry to `nil` (sound negative control, #20299 Q2).
    let fresh = Value::cons(
        Value::string("p1-regrant-window-sentinel"),
        Value::make_float(42.25),
    );
    ctx.apply(Value::symbol("puthash"), vec![probe_key, fresh, weak_ht])?;
    if root_it {
        ctx.routed_host_hop(&fresh, |ctx| {
            let reply = ctx.green_host_selection(SelectionRequest::ClipboardSet(Some(
                "regrant-probe".to_owned(),
            )))?;
            assert_eq!(reply, SelectionHostReply::Set);
            Ok(())
        })?;
        Ok(fresh)
    } else {
        // Drop the Rust local before the hop (no UB — never dereferenced after GC).
        let _ = fresh;
        ctx.routed_host_hop(&(), |ctx| {
            let reply = ctx.green_host_selection(SelectionRequest::ClipboardSet(Some(
                "regrant-probe-neg".to_owned(),
            )))?;
            assert_eq!(reply, SelectionHostReply::Set);
            Ok(())
        })?;
        Ok(Value::NIL)
    }
}

fn p1_stale_frame_hop(ctx: &mut Context) -> EvalResult {
    ctx.frame_host(crate::host_effect::contracts::FrameHostRequest::Position {
        frame: 999,
        placement: neomacs_display_protocol::WindowPlacement::at(10, 20),
    })?;
    Ok(Value::T)
}

fn p1_enqueue_and_try_off_main_drain(ctx: &mut Context) -> EvalResult {
    assert!(!matches!(
        ctx.host_route_tier(),
        crate::emacs_core::eval::HostRouteTier::LocalMain
    ));
    // Allocate dead handles and sweep them so `pending_{surface,video,treesit}_destroys`
    // get populated.
    let _dead_surface = Value::make_surface_handle(77);
    let _dead_video = Value::make_video_handle(neomacs_display_protocol::VideoId::new(88));
    let _dead_ts_parser = neovm_text::emacs_core::treesit::make_parser_value(
        neovm_text::emacs_core::treesit::TreesitParserId::new(99).expect("non-zero"),
        Value::symbol("json"),
        Value::NIL,
        Value::NIL,
    );
    ctx.gc_collect_exact();
    // Calling drain off-Main must NOT drop the IDs!
    ctx.drain_pending_surface_destroys();
    ctx.drain_pending_video_destroys();
    ctx.drain_pending_treesit_destroys();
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
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0(
            "p1-test-timed-display-reset",
            p1_test_timed_display_reset
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed2(
            "p1-hop-weak-probe",
            p1_hop_weak_probe,
            crate::emacs_core::subr::FixedMin2::Two,
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0("p1-stale-frame-hop", p1_stale_frame_hop)
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0(
            "p1-off-main-drain",
            p1_enqueue_and_try_off_main_drain
        )
    ));
    ctx.start_green_threads().expect("green runtime starts");
    let recorded = Rc::new(RefCell::new(Recorded::default()));
    ctx.set_display_host(Box::new(RecordingHost(Rc::clone(&recorded))));
    assert!(ctx.in_hosted_green_session());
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
            false,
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
            OwnedNativeData::SelectionReply(SelectionHostReply::Clipboard(Some(
                crate::host_effect::contracts::SelectionValueReply::Decoded("ok".to_owned()),
            ))),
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
            false,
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
            false,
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

/// P1 Row 2(c) + `#20299` Q2 weak-hash-table negative control:
/// Forces Main to run exact GCs + cons/float churn while a parallel owner has
/// woken from `ParkWait::Host` and NOT yet entered `request_turn_rootless`
/// (`set_before_park_regrant_hook_for_test`, `e.roots` empty).
/// - Positive arm (`routed_host_hop(&fresh, ...)`): `fresh` survives GC in
///   both the weak-value hash table and the returned value.
/// - Sound negative control (`routed_host_hop(&(), ...)`): the exact same GC
///   sweeps the weak-value hash table entry to `nil`, proving the wake-to-regrant
///   GC actually collects unrooted values from that frame.
#[test]
fn p1_wake_to_regrant_hold_window_keeps_fresh_value_rooted_across_gc() {
    let _watchdog = Watchdog::arm("p1_wake_to_regrant_hold_window");
    let (mut ctx, _recorded) = hosted_parallel();

    struct ResetHook;
    impl Drop for ResetHook {
        fn drop(&mut self) {
            crate::emacs_core::eval::parallel_entry::thread_control::set_before_park_regrant_hook_for_test(None);
        }
    }
    let _reset = ResetHook;

    let run_arm = |ctx: &mut Context, root_it: bool| -> (String, String) {
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let entered_hook = Arc::clone(&entered);
        let release_hook = Arc::clone(&release);
        crate::emacs_core::eval::parallel_entry::thread_control::set_before_park_regrant_hook_for_test(
            Some(Arc::new(move || {
                entered_hook.store(true, Ordering::Release);
                while !release_hook.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            })),
        );
        let flag = if root_it { "t" } else { "nil" };
        ctx.eval_str(&format!(
            "(progn
               (setq p1-regrant-ht (make-hash-table :test 'eq :weakness 'value))
               (setq p1-regrant-th
                     (neomacs-make-parallel-thread
                       (lambda () (p1-hop-weak-probe p1-regrant-ht {flag}))
                       \"p1-regrant\")))"
        ))
        .expect("spawn parallel owner");
        while !entered.load(Ordering::Acquire) {
            ctx.eval_str("(sleep-for 0.005)")
                .expect("serve host while waiting for hook");
        }
        // Owner is now paused strictly inside the wake-to-regrant window (`e.roots` empty).
        // Run exact GCs + heavy cons/float slot reuse churn on Main!
        ctx.eval_str(
            "(progn
               (garbage-collect)
               (garbage-collect)
               (let ((i 0) (junk nil))
                 (while (< i 4096)
                   (setq junk (cons (cons (format \"churn-%d\" i) (* 1.0 i)) junk))
                   (setq i (1+ i))))
               (garbage-collect))",
        )
        .expect("GC + churn during wake-to-regrant hold window");
        let weak_after_gc = print_value(
            &ctx.eval_str("(gethash 'p1-weak-probe p1-regrant-ht)")
                .expect("read weak probe after GC"),
        );
        release.store(true, Ordering::Release);
        let joined = print_value(
            &ctx.eval_str("(thread-join p1-regrant-th)")
                .expect("join parallel owner"),
        );
        (weak_after_gc, joined)
    };

    let (pos_weak, pos_joined) = run_arm(&mut ctx, true);
    assert_eq!(
        pos_weak, "(\"p1-regrant-window-sentinel\" . 42.25)",
        "routed_host_hop(&fresh, ...) must keep weak-observed fresh value alive across wake-to-regrant GC"
    );
    assert_eq!(
        pos_joined, "(\"p1-regrant-window-sentinel\" . 42.25)",
        "fresh cons+string+float held across wake-to-regrant GC window must survive intact"
    );

    let (neg_weak, neg_joined) = run_arm(&mut ctx, false);
    assert_eq!(
        neg_weak, "nil",
        "negative control: routed_host_hop(&(), ...) must let wake-to-regrant GC sweep unrooted weak entry"
    );
    assert_eq!(neg_joined, "nil");

    ctx.green_teardown();
}

/// P1 Row 4(a) / S1 (runs under standing TSan `run-tsan-parallel-rows.sh`):
/// Main serves queued `DisplayHost` requests (`HostRootRecords` 4-step lock order
/// §2.5.1) CONCURRENTLY while sibling parallel owners execute detached owner-local
/// arithmetic/cons loops with zero data races.
#[test]
fn p1_tsan_main_serves_display_host_concurrent_with_sibling_parallel_loops() {
    let _watchdog = Watchdog::arm("p1_tsan_main_serves_concurrent_with_siblings");
    let main_tid = std::thread::current().id();
    let (mut ctx, recorded) = hosted_parallel();

    ctx.eval_str(
        r#"(progn
             (fset 'p1-spin
                   (lambda (n)
                     (let ((i 0) (acc 0))
                       (while (< i n)
                         (setq acc (+ acc 1) i (+ i 1)))
                       acc)))
             t)"#,
    )
    .expect("define sibling loop");

    let out = ctx
        .eval_str(
            r#"(let* ((host-th (neomacs-make-parallel-thread
                                 (lambda ()
                                   (let ((i 0) (last nil))
                                     (while (< i 25)
                                       (setq last (p1-test-clipboard-roundtrip))
                                       (p1-test-display-reset)
                                       (setq i (+ i 1)))
                                     last))
                                 "p1-host-caller"))
                      (sib1 (neomacs-make-parallel-thread (lambda () (p1-spin 20000)) "p1-sib1"))
                      (sib2 (neomacs-make-parallel-thread (lambda () (p1-spin 20000)) "p1-sib2")))
                 (list (neomacs-thread-parallel-p host-th)
                       (neomacs-thread-parallel-p sib1)
                       (neomacs-thread-parallel-p sib2)
                       (thread-join host-th)
                       (thread-join sib1)
                       (thread-join sib2)))"#,
        )
        .expect("concurrent Main-serving + sibling parallel loops succeed");
    assert_eq!(
        print_value(&out),
        "(t t t \"from-parallel-owner\" 20000 20000)"
    );
    let rec = recorded.borrow();
    assert_eq!(
        rec.calls.len(),
        75,
        "25 * (set + get + reset) = 75 host calls"
    );
    assert!(
        rec.calls.iter().all(|(_, tid)| *tid == main_tid),
        "every DisplayHost call must execute on Main's OS thread"
    );
    ctx.green_teardown();
}

/// P1 Row 5 hazard: frame destroyed between mint and serve -> `HostFrameError::StaleFrame`
/// mapped cleanly to GNU `(error "stale GUI frame ...")` on a parallel owner.
#[test]
fn p1_stale_frame_between_mint_and_serve_signals_host_frame_error() {
    let _watchdog = Watchdog::arm("p1_stale_frame_between_mint_and_serve");
    let (mut ctx, recorded) = hosted_parallel();
    recorded.borrow_mut().destroyed_frames.insert(999);

    let out = ctx
        .eval_str(
            r#"(thread-join
                 (neomacs-make-parallel-thread
                   (lambda ()
                     (condition-case err
                         (p1-stale-frame-hop)
                       (error (list 'caught (car (cdr err))))))
                   "p1-stale"))"#,
        )
        .expect("stale frame error caught cleanly");
    assert_eq!(
        print_value(&out),
        format!(
            "(caught {:?})",
            crate::emacs_core::eval::HostFrameError::StaleFrame(999).to_string()
        ),
        "destroyed frame between mint and serve must produce HostFrameError::StaleFrame"
    );
    ctx.green_teardown();
}

/// P1 Row 5 hazard: `drain_pending_surface_destroys` & `drain_pending_video_destroys`
/// off-Main MUST check `LocalMain` BEFORE `take_pending_*` so GPU destroy IDs remain
/// queued for Main's next drain.
#[test]
fn p1_drain_pending_surface_and_video_destroys_off_main_preserves_ids_for_main() {
    let _watchdog = Watchdog::arm("p1_drain_pending_destroys_off_main");
    let (mut ctx, recorded) = hosted_parallel();

    let res = ctx
        .eval_str(
            r#"(thread-join
                 (neomacs-make-parallel-thread
                   (lambda () (p1-off-main-drain))
                   "p1-drain"))"#,
        )
        .expect("off-Main drain probe succeeds");
    assert_eq!(print_value(&res), "t");
    // Host has not yet seen destroys from the parallel owner; Main drains them now.
    let pending_ts = ctx.tagged_heap.take_pending_treesit_destroys();
    assert!(
        pending_ts.parsers.contains(
            &neovm_text::emacs_core::treesit::TreesitParserId::new(99).expect("non-zero")
        ),
        "Main must still observe swept treesit parser id 99 after off-Main drain call; got {:?}",
        pending_ts.parsers
    );
    ctx.drain_pending_surface_destroys();
    ctx.drain_pending_video_destroys();
    let rec = recorded.borrow();
    assert!(
        rec.destroyed_surfaces.contains(&77),
        "Main must still drain surface destroy 77 after off-Main drain call; got {:?}",
        rec.destroyed_surfaces
    );
    assert!(
        rec.destroyed_videos.contains(&88),
        "Main must still drain video destroy 88 after off-Main drain call; got {:?}",
        rec.destroyed_videos
    );
    ctx.green_teardown();
}

/// P1 Row 3(c): Mutex-synchronized counter == 200000 exactly across parallel owners.
#[test]
fn p1_mutex_synchronized_counter_equals_200000_across_parallel_owners() {
    let _watchdog = Watchdog::arm("p1_mutex_counter_200000");
    let (mut ctx, _recorded) = hosted_parallel();
    let out = ctx
        .eval_str(
            r#"(progn
                 (setq p1-ctr-m (make-mutex "p1-ctr")
                       p1-ctr-val 0)
                 (let* ((worker (lambda ()
                                  (let ((i 0))
                                    (while (< i 100000)
                                      (mutex-lock p1-ctr-m)
                                      (setq p1-ctr-val (+ p1-ctr-val 1))
                                      (mutex-unlock p1-ctr-m)
                                      (setq i (+ i 1))))))
                        (t1 (neomacs-make-parallel-thread worker "p1-c1"))
                        (t2 (neomacs-make-parallel-thread worker "p1-c2")))
                   (thread-join t1)
                   (thread-join t2)
                   p1-ctr-val))"#,
        )
        .expect("mutex counter succeeds");
    assert_eq!(print_value(&out), "200000");
    ctx.green_teardown();
}

/// P1 Row 3(d): Dynamic binding, current buffer, `kill-buffer`, and `defconst`
/// preserve exact GNU semantics across `ParkWait::Host` on a parallel owner.
#[test]
fn p1_dynamic_buffer_kill_buffer_defconst_across_park_wait_host() {
    let _watchdog = Watchdog::arm("p1_dynamic_buffer_defconst_across_host");
    let (mut ctx, _recorded) = hosted_parallel();
    let out = ctx
        .eval_str(
            r#"(progn
                 (defvar p1-dyn-var 'outer)
                 (setq p1-host-buf (get-buffer-create " *p1-host-buf*"))
                 (let ((th (neomacs-make-parallel-thread
                             (lambda ()
                               (let ((p1-dyn-var 'inner))
                                 (save-current-buffer
                                   (set-buffer p1-host-buf)
                                   (insert "before-")
                                   (let ((clip (p1-test-clipboard-roundtrip)))
                                     (insert "after")
                                     (defconst p1-host-const 'const-val)
                                     (let ((text (buffer-string)))
                                       (erase-buffer)
                                       (list p1-dyn-var clip text (buffer-size) p1-host-const))))))
                             "p1-dyn")))
                   (list (thread-join th) p1-dyn-var p1-host-const
                         (save-current-buffer (set-buffer p1-host-buf) (buffer-size)))))"#,
        )
        .expect("dynamic/buffer/defconst across ParkWait::Host succeeds");
    assert_eq!(
        print_value(&out),
        "((inner \"from-parallel-owner\" \"before-after\" 0 const-val) outer const-val 0)"
    );
    ctx.green_teardown();
}

/// P1 Row 3(d) (peer P4): Uncaught error in a parallel owner causes `thread-join`
/// to return `nil` and records the error in `(thread-last-error t)`, and
/// `thread-signal` to Main enqueues a `THREAD_EVENT` on Main's thread mailbox.
#[test]
fn p1_uncaught_parallel_thread_error_and_thread_signal_to_main() {
    let _watchdog = Watchdog::arm("p1_uncaught_error_and_signal_to_main");
    let (mut ctx, _recorded) = hosted_parallel();
    let out = ctx
        .eval_str(
            r#"(progn
                 (thread-last-error t)
                 (let* ((th (neomacs-make-parallel-thread
                              (lambda () (signal 'error '("p1-boom")))
                              "p1-err"))
                        (joined (thread-join th))
                        (last-err (thread-last-error t))
                        (after-clear (thread-last-error t)))
                   (list joined last-err after-clear)))"#,
        )
        .expect("uncaught thread error + join succeeds");
    assert_eq!(print_value(&out), "(nil (error \"p1-boom\") nil)");

    // `thread-signal` from a parallel owner targeting Main enqueues a
    // `THREAD_EVENT` (`(thread-event SENDER ERROR-SYMBOL DATA)`, GNU
    // `src/thread.c:1010-1021`, `src/keyboard.c:7269`) on Main's mailbox.
    let sender = ctx
        .eval_str(
            r#"(progn
                 (setq p1-sig-main (current-thread))
                 (let ((th (neomacs-make-parallel-thread
                             (lambda ()
                               (thread-signal p1-sig-main 'error '("from-parallel-to-main")))
                             "p1-sig-main")))
                   (thread-join th)
                   th))"#,
        )
        .expect("thread-signal to Main enqueues THREAD_EVENT");
    ctx.stage_pending_thread_events()
        .expect("stage queued THREAD_EVENT onto Main input queue");
    let staged = ctx
        .command_loop
        .keyboard
        .pending_input_events
        .pop_visible_front()
        .expect("expected 1 staged InputEvent::ThreadEvent on Main");
    match staged {
        crate::emacs_core::eval::keyboard::InputEvent::ThreadEvent {
            sender: ev_sender,
            error_symbol,
            data,
        } => {
            let s_val = ctx.thread_event_value(&ev_sender).expect("decode sender");
            let sym_val = ctx
                .thread_event_value(&error_symbol)
                .expect("decode error symbol");
            let data_val = ctx.thread_event_value(&data).expect("decode error data");
            assert_eq!(s_val, sender);
            assert_eq!(print_value(&sym_val), "error");
            assert_eq!(print_value(&data_val), "(\"from-parallel-to-main\")");
        }
        other => panic!("expected InputEvent::ThreadEvent, got {other:?}"),
    }
    ctx.green_teardown();
}

/// P1 measurement (§5 P1): compare per-hop p50/p95/p99 host-hop latency on a
/// recording `DisplayHost` inside one running parallel owner vs one running
/// Green Baton worker (200 hops each).
#[test]
fn p1_measure_parallel_vs_green_host_hop_latency() {
    let _watchdog = Watchdog::arm("p1_measure_host_hop_latency");
    let samples = 200usize;

    let measure = |use_parallel: bool| -> (u128, u128, u128) {
        let (mut ctx, _recorded) = hosted_parallel();
        let make = if use_parallel {
            "neomacs-make-parallel-thread"
        } else {
            "make-thread"
        };
        let form = format!(
            "(thread-join ({make} (lambda ()
               (let ((i 0) (times nil))
                 (while (< i 10) (p1-test-timed-display-reset) (setq i (+ i 1)))
                 (setq i 0)
                 (while (< i {samples})
                   (setq times (cons (p1-test-timed-display-reset) times))
                   (setq i (+ i 1)))
                 times)) \"p1-lat\"))"
        );
        let raw = ctx.eval_str(&form).expect("measured hops");
        let mut latencies_ns = Vec::with_capacity(samples);
        let mut cursor = raw;
        while cursor.is_cons() {
            let ns = cursor.cons_car().as_int().unwrap_or(1).max(1) as u128;
            latencies_ns.push(ns);
            cursor = cursor.cons_cdr();
        }
        ctx.green_teardown();
        assert_eq!(latencies_ns.len(), samples);
        latencies_ns.sort_unstable();
        let p50 = latencies_ns[samples * 50 / 100];
        let p95 = latencies_ns[samples * 95 / 100];
        let p99 = latencies_ns[samples * 99 / 100];
        (p50, p95, p99)
    };

    let (par_p50, par_p95, par_p99) = measure(true);
    let (grn_p50, grn_p95, grn_p99) = measure(false);
    eprintln!(
        "P1_HOST_HOP_LATENCY_US parallel(p50={:.1}, p95={:.1}, p99={:.1}) green(p50={:.1}, p95={:.1}, p99={:.1})",
        par_p50 as f64 / 1_000.0,
        par_p95 as f64 / 1_000.0,
        par_p99 as f64 / 1_000.0,
        grn_p50 as f64 / 1_000.0,
        grn_p95 as f64 / 1_000.0,
        grn_p99 as f64 / 1_000.0,
    );
    assert!(par_p50 > 0 && grn_p50 > 0);
}

/// `#20299` Q1 + `#20302` Item d: Main blocked in `(mutex-lock m)` while an
/// admitted parallel owner holds `m` and issues routed `DisplayHost` calls
/// mid-critical-section. Main MUST serve the queued host requests from inside
/// `green_wait(Wait::Mutex)` (`transfer_era` -> `pick_service` /
/// `wait_while_era_idle`) without deadlocking, allowing the owner to finish,
/// unlock `m`, and Main to acquire `m`.
#[test]
fn p1_main_mutex_lock_serves_mid_hop_owner_host_request_without_deadlock() {
    let _watchdog = Watchdog::arm("p1_main_mutex_lock_serves_mid_hop_owner");
    let main_tid = std::thread::current().id();
    let (mut ctx, recorded) = hosted_parallel();

    let result = ctx
        .eval_str(
            "(progn
               (setq p1-hop-mtx (make-mutex \"p1-hop-mtx\")
                     p1-hop-locked nil)
               (let* ((th (neomacs-make-parallel-thread
                            (lambda ()
                              (mutex-lock p1-hop-mtx)
                              (setq p1-hop-locked t)
                              (unwind-protect
                                  (list (p1-test-clipboard-roundtrip)
                                        (p1-test-display-reset))
                                (mutex-unlock p1-hop-mtx)))
                            \"p1-mtx-holder\"))
                      (is-par (neomacs-thread-parallel-p th)))
                 (while (null p1-hop-locked)
                   (thread-yield))
                 ;; Owner now holds `p1-hop-mtx` and is entering/parked in its
                 ;; DisplayHost hop; Main blocks in `(mutex-lock p1-hop-mtx)`
                 ;; and must serve the hop from `green_wait(Wait::Mutex)`.
                 (mutex-lock p1-hop-mtx)
                 (mutex-unlock p1-hop-mtx)
                 (list is-par (thread-join th))))",
        )
        .expect("Main mutex-lock must serve mid-hop parallel host calls without deadlock");
    assert_eq!(
        print_value(&result),
        "(t (\"from-parallel-owner\" t))",
        "owner holding mutex mid-hop must complete DisplayHost calls while Main waits in mutex-lock"
    );

    let rec = recorded.borrow();
    assert_eq!(rec.calls.len(), 3, "expected set + get + reset on Main");
    for (name, tid) in &rec.calls {
        assert_eq!(
            *tid, main_tid,
            "DisplayHost::{name} must run strictly on Main's OS thread during mutex-lock wait"
        );
    }
    ctx.green_teardown();
}

#[test]
fn host_route_escapes_are_attributed_in_parallel_stats() {
    use crate::emacs_core::eval::parallel_entry::driver_core::TicketEscapeClass;
    let _watchdog = Watchdog::arm("host_route_escapes_attributed");
    let (mut ctx, _recorded) = hosted_parallel();

    let result = ctx
        .eval_str(
            "(let* ((th (neomacs-make-parallel-thread
                          (lambda ()
                            (list (p1-test-clipboard-roundtrip)
                                  (p1-test-display-reset)))
                          \"host-route-attr\"))
                    (is-par (neomacs-thread-parallel-p th)))
               (list is-par (thread-join th)))",
        )
        .expect("routed host calls must complete");
    assert_eq!(print_value(&result), "(t (\"from-parallel-owner\" t))");

    let stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era has turn stats");
    let hr = TicketEscapeClass::HostRoute as usize;
    assert_eq!(
        stats.escape_class_count[hr], 3,
        "clipboard set + clipboard get + display reset = 3 HostRoute hops: {stats:?}"
    );
    assert!(
        stats.escape_class_wait_ns_total[hr] > 0,
        "HostRoute re-grant wait must be > 0: {stats:?}"
    );
    assert!(
        stats.escape_class_hold_ns_total[hr] > 0,
        "HostRoute active/settlement duration must be > 0: {stats:?}"
    );
    let class_ns_sum: u64 = stats.escape_class_ns_total.iter().sum();
    assert!(
        class_ns_sum <= stats.owner_run_ns_total,
        "sum of escape_class_ns_total ({class_ns_sum}) must not exceed owner_run_ns_total ({}): {stats:?}",
        stats.owner_run_ns_total
    );
    let plist_hr = ctx
        .eval_str(
            "(let* ((s (neomacs-parallel-stats))
                    (c (plist-get s :escape-class-counts))
                    (ns (plist-get s :escape-class-ns-total))
                    (w (plist-get s :escape-class-wait-ns-total))
                    (h (plist-get s :escape-class-hold-ns-total)))
               (list (plist-get c :host-route)
                     (> (plist-get w :host-route) 0)
                     (> (plist-get h :host-route) 0)
                     (= (plist-get ns :host-route)
                        (+ (plist-get w :host-route) (plist-get h :host-route)))))",
        )
        .expect("neomacs-parallel-stats plist check");
    assert_eq!(print_value(&plist_hr), "(3 t t t)");
    ctx.green_teardown();
}

#[test]
fn nested_host_route_and_mutex_park_are_not_double_counted_in_enclosing_escape() {
    use crate::emacs_core::eval::parallel_entry::driver_core::TicketEscapeClass;
    let _watchdog = Watchdog::arm("nested_host_route_and_mutex_park_accounting");
    let (mut ctx, _recorded) = hosted_parallel();

    // Parallel owner runs an unadmitted body (enclosing escape) that:
    // 1. Waits ~25 ms parked on a mutex held by Main (detached during wait),
    // 2. Performs 3 routed DisplayHost calls (clipboard set/get + display reset).
    let result = ctx
        .eval_str(
            "(progn
               (setq acc-mtx (make-mutex \"acc-mtx\")
                     acc-waiting nil)
               (mutex-lock acc-mtx)
               (let* ((th (neomacs-make-parallel-thread
                            (lambda ()
                              (setq acc-waiting t)
                              (mutex-lock acc-mtx)
                              (unwind-protect
                                  (list (p1-test-clipboard-roundtrip)
                                        (p1-test-display-reset))
                                (mutex-unlock acc-mtx)))
                            \"acc-nested\"))
                      (is-par (neomacs-thread-parallel-p th)))
                 (while (null acc-waiting)
                   (thread-yield))
                 (sleep-for 0.025)
                 (mutex-unlock acc-mtx)
                 (list is-par (thread-join th))))",
        )
        .expect("nested mutex park + routed host calls must complete");
    assert_eq!(print_value(&result), "(t (\"from-parallel-owner\" t))");

    let stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era has turn stats");
    let hr = TicketEscapeClass::HostRoute as usize;
    let ow = TicketEscapeClass::OtherWorld as usize;
    assert_eq!(stats.escape_class_count[hr], 3, "{stats:?}");
    let class_ns_sum: u64 = stats.escape_class_ns_total.iter().sum();
    assert!(
        class_ns_sum <= stats.owner_run_ns_total,
        "sum of escape_class_ns_total ({class_ns_sum}) must not exceed owner_run_ns_total ({}) when HostRoute is nested inside an escape: {stats:?}",
        stats.owner_run_ns_total
    );
    // The owner spent >= 25 ms detached in mutex-lock; the enclosing escape's
    // hold/total time must subtract detached park time rather than charging
    // the 25 ms sleep as ticket-held work.
    assert!(
        stats.escape_class_hold_ns_total[ow] + 15_000_000 <= stats.owner_run_ns_total,
        "enclosing OtherWorld hold ({}) must exclude the ~25 ms detached mutex-lock wait (owner_run_ns_total={}): {stats:?}",
        stats.escape_class_hold_ns_total[ow],
        stats.owner_run_ns_total
    );
    ctx.green_teardown();
}

/// Ruling 6 (`#21928`): pre-dispatch `HostRequest` cancellation on `C-g` must
/// NEVER consume the `C-g` press using only global quit flags; it raises
/// `POLL_QUIT_PENDING` and cancels the request without consuming the press so
/// the parallel owner decides with its own live `let`-bound `inhibit-quit`.
///
/// Under `(let ((inhibit-quit t)) <host-op>)` + `C-g`:
/// 1. `notify_parallel_owners_of_quit` cancels the pre-dispatch `Reserved`
///    request WITHOUT consuming `QuitRequest` (`pending` stays 1).
/// 2. The woken owner checks `maybe_quit()` with its own live `inhibit-quit = t`
///    binding -> NO quit, press stays preserved, and `<host-op>` completes.
/// 3. Once the owner exits `(let ((inhibit-quit t)) ...)` and polls
///    `(thread-yield)`, the preserved `C-g` press delivers `quit`.
#[test]
fn p2b_r6_let_inhibit_quit_host_op_plus_cg_no_quit_and_preserves_press() {
    use crate::emacs_core::eval::green::Wait;

    // Part 1: deterministic `Control` proof on a `Reserved` pre-dispatch
    // `SelectionRequest`: firing `C-g` while Main is idle (`!main_owns_keyboard_quit`)
    // cancels the pre-dispatch request and wakes the owner WITHOUT consuming the
    // `C-g` press, stashes the request payload zero-clone for resubmission, and
    // honors `defer_quit = true` on resubmission.
    {
        let mut ctx =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = TurnRight::from(ctx.start_green_runtime().unwrap());
        let control = ctx.with_green_runtime(|rt| Arc::clone(&rt.control));
        let worker = ThreadKey::Worker(NonZeroU64::new(91).unwrap());
        let (_wake, _hint) = control.register_parallel(worker);
        let authority = HostOwnerAuthority::from_baton(&baton);

        let (target, key) = control
            .submit_parallel_host_request(
                &authority,
                worker,
                OwnedNativeData::SelectionRequest(SelectionRequest::ClipboardGet),
                false,
            )
            .expect("submit cancellable pre-dispatch request");
        assert!(matches!(
            control.wait_of(worker),
            Some(Wait::HostRequest(_))
        ));

        let prev_idle = ctx.set_read_char_idle_state(true);
        assert!(!control.main_owns_keyboard_quit());
        ctx.quit_requested.request();

        assert_eq!(
            ctx.quit_requested.observe().pending,
            1,
            "Ruling 6: pre-dispatch HostRequest cancel MUST NOT consume the C-g press"
        );
        assert_eq!(
            control.wait_of(worker),
            Some(Wait::ParallelActive),
            "Ruling 6: pre-dispatch cancel must wake the owner to check its own live inhibit-quit"
        );
        let recovered = control
            .take_cancelled_parallel_host_request(key)
            .expect("cancelled request payload must be preserved zero-clone for resubmission");
        assert!(matches!(
            recovered,
            OwnedNativeData::SelectionRequest(SelectionRequest::ClipboardGet)
        ));
        let (settlement, _) = control
            .take_parallel_host_settlement(&authority, target, key)
            .expect("pre-dispatch cancel settled immediately");
        assert!(matches!(
            settlement,
            transport::NativeSettlement::Completed(transport::NativeOutcome::Interrupted(
                CancelReason::TargetQuit
            ))
        ));

        // Resubmitting with `defer_quit = true` (after owner checked `maybe_quit()`
        // and saw `inhibit-quit = t`) must NOT be cancelled again on C-g.
        let (_target2, key2) = control
            .submit_parallel_host_request(&authority, worker, recovered, true)
            .expect("resubmit with defer_quit=true");
        control.notify_parallel_owners_of_quit();
        assert_eq!(
            control.wait_of(worker),
            Some(Wait::HostRequest(key2)),
            "defer_quit=true resubmission must remain pending while inhibit-quit holds"
        );
        assert_eq!(ctx.quit_requested.observe().pending, 1);

        ctx.set_read_char_idle_state(prev_idle);
        ctx.quit_requested.clear();
        drop(baton);
        ctx.green_teardown();
    }

    // Part 2: live E2E hosted parallel owner running
    // `(let ((inhibit-quit t)) (p1-test-clipboard-roundtrip))` while `C-g`
    // fires with Main blocked in `Wait::Join` (`!main_owns_keyboard_quit`):
    // the host op MUST succeed without quitting AND preserve `C-g` so quitting
    // triggers as soon as `inhibit-quit` unwinds.
    let (mut ctx, _recorded) = hosted_parallel();
    let control = ctx.green_control();
    let quit = ctx.quit_requested.clone();

    let th_val = ctx
        .eval_str(
            "(progn
               (setq p2b-r6-reply nil
                     p2b-r6-mx (make-mutex \"p2b-r6-mx\")
                     p2b-r6-ready nil)
               (mutex-lock p2b-r6-mx)
               (setq p2b-r6-th
                     (neomacs-make-parallel-thread
                      (lambda ()
                        (condition-case nil
                            (progn
                              (let ((inhibit-quit t))
                                (setq p2b-r6-ready t)
                                (mutex-lock p2b-r6-mx)
                                (mutex-unlock p2b-r6-mx)
                                ;; Synchronize on C-g arriving while Main is parked in
                                ;; `Wait::Join` with an explicit iteration bound (N5) so
                                ;; a broken sender fails loudly instead of hanging.
                                (let ((i 0))
                                  (while (and (null quit-flag) (< i 200000))
                                    (setq i (1+ i))
                                    (thread-yield))
                                  (if (null quit-flag)
                                      (error \"p2b-r6 timed out waiting for C-g\")))
                                (setq p2b-r6-reply (p1-test-clipboard-roundtrip)))
                              (thread-yield)
                              'no-quit)
                          (quit 'caught-preserved-quit)))
                      \"p2b-r6\"))
               (while (null p2b-r6-ready)
                 (thread-yield))
               p2b-r6-th)",
        )
        .expect("spawn parallel owner");
    assert_eq!(
        print_value(
            &ctx.eval_str("(neomacs-thread-parallel-p p2b-r6-th)")
                .unwrap()
        ),
        "t"
    );
    let _ = th_val;

    // Unlock mutex and raise C-g from a helper thread as soon as Main enters
    // `Wait::Join` (`!main_owns_keyboard_quit`), so C-g lands while `p2b-r6-th`
    // is inside `(let ((inhibit-quit t)) (p1-test-clipboard-roundtrip))`.
    let control_bg = Arc::clone(&control);
    let sender = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while control_bg.main_owns_keyboard_quit() && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        quit.request();
    });
    let outcome = ctx
        .eval_str("(progn (mutex-unlock p2b-r6-mx) (list (thread-join p2b-r6-th) p2b-r6-reply))")
        .expect("join parallel owner");
    sender.join().expect("C-g sender joined");
    assert_eq!(
        print_value(&outcome),
        "(caught-preserved-quit \"from-parallel-owner\")",
        "host-op under (let ((inhibit-quit t)) ...) must succeed without quitting AND preserve C-g for after the let"
    );
    ctx.quit_requested.clear();
    ctx.green_teardown();
}

/// P4 `#22126` L1 regression: a REAL keyboard `C-g` (`quit_requested.request()`
/// -> `Control::notify_parallel_owners_of_quit`) arriving while a cancellable
/// parallel `NativeHost` request is in `ServicePhase::PendingNative` (and Main
/// does NOT own keyboard `C-g`) records deferred `CancelReason::TargetQuit`
/// (not `TargetSignal`), settles `CompletedAfterCancellation { Reply, TargetQuit }`
/// (`ReplyThenQuit`), and when promoted via `promote_deferred_target_quit`
/// delivers `quit` EXACTLY ONCE on the parallel owner with zero duplicate quit
/// on Main.
#[test]
fn p4_l1_real_cg_during_pending_native_parallel_host_delivers_reply_then_single_quit() {
    use crate::emacs_core::eval::green::switch::{
        TypedHostTerminal, decode_typed_host_settlement_raw,
    };

    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    let baton = TurnRight::from(ctx.start_green_runtime().unwrap());
    let control = ctx.with_green_runtime(|rt| Arc::clone(&rt.control));
    let worker = ThreadKey::Worker(NonZeroU64::new(9601).unwrap());
    let (_wake, _) = control.register_parallel(worker);
    let (target, key) = {
        let authority = HostOwnerAuthority::from_baton(&baton);
        control
            .submit_parallel_host_request(
                &authority,
                worker,
                OwnedNativeData::DisplayEventRequest(DisplayEventRequest::DisplayReset),
                false,
            )
            .expect("submit cancellable parallel NativeHost request")
    };
    control.mark_service_pending_native_for_test(key);

    // Mark Main idle in read_char (`!main_owns_keyboard_quit`) and fire a REAL
    // keyboard C-g through `QuitRequest` -> `Control::notify_parallel_owners_of_quit`.
    let prev_idle = ctx.set_read_char_idle_state(true);
    assert!(!control.main_owns_keyboard_quit());
    ctx.quit_requested.request();
    assert!(ctx.quit_requested.is_requested());

    // Complete the parallel NativeHost service on Main with a normal Reply.
    let (_tx, rx) = std::sync::mpsc::sync_channel(1);
    let ret = control.complete_parallel_host_service(
        key,
        transport::NativeOutcome::Reply(crate::host_effect::native_outcome::NativeReply::Returned(
            OwnedNativeData::DisplayEventReply(DisplayEventReply::Done),
        )),
        baton,
        &rx,
    );
    let baton = match ret {
        super::super::scheduler::ServiceReturn::ResumeMain(b) => b,
        other => panic!("unexpected ServiceReturn: {other:?}"),
    };

    // Verify settlement carries `CompletedAfterCancellation { Reply, TargetQuit }`
    // (decodes as `ReplyThenQuit`, NOT plain `Reply` / `TargetSignal`).
    let (settlement, leases) = {
        let authority = HostOwnerAuthority::from_baton(&baton);
        control
            .take_parallel_host_settlement(&authority, target, key)
            .expect("settlement present")
    };
    for lease in leases {
        let _ = super::super::root_registry::finish(lease);
    }
    assert!(
        matches!(
            &settlement,
            transport::NativeSettlement::CompletedAfterCancellation {
                cancellation: CancelReason::TargetQuit,
                ..
            }
        ),
        "L1: PendingNative C-g must settle CompletedAfterCancellation {{ TargetQuit }}, got {settlement:?}"
    );
    let decoded =
        decode_typed_host_settlement_raw(&settlement).expect("decode typed host settlement");
    assert!(
        matches!(decoded, TypedHostTerminal::ReplyThenQuit(_)),
        "L1: PendingNative TargetQuit settlement must decode to ReplyThenQuit"
    );

    // Exercise the real `promote_deferred_target_quit()` seam (`#22269` M-A / L1)
    // as a non-Main owner while Main is still idle (`!main_owns_keyboard_quit`):
    // - first call consumes the single pending press and sets raw `quit-flag = t`;
    // - second call (e.g. a second consumer after the press was already claimed)
    //   sees 0 remaining presses, returns `false`, and leaves `quit-flag` untouched.
    let saved_quit_req = ctx.quit_requested.clone();
    ctx.quit_requested = saved_quit_req.with_non_main_owner(true);
    assert!(
        ctx.promote_deferred_target_quit(),
        "L1/M-A: first promote_deferred_target_quit must consume the 1 pending press"
    );
    assert_eq!(ctx.quit_flag_value(), Value::T);
    ctx.overwrite_owned_quit_flag(Value::NIL);
    assert!(
        !ctx.promote_deferred_target_quit(),
        "M-A: second promote_deferred_target_quit with 0 presses remaining must be a no-op"
    );
    assert_eq!(
        ctx.quit_flag_value(),
        Value::NIL,
        "M-A: zero remaining presses must NOT set quit-flag = t"
    );
    ctx.quit_requested = saved_quit_req;
    ctx.set_read_char_idle_state(prev_idle);
    assert!(
        !ctx.quit_requested.is_requested(),
        "L1: Main sees zero duplicate pending C-g after worker promotes it"
    );

    drop(baton);
    control.unregister_parallel(worker);
    ctx.green_teardown();
}
