//! S3b.3 Step 1: main-Context jobs mechanism tests (Rows 4-7 + B1-B3 & N1-N7).
//!
//! Row 8 (real GNU timers + `sleep-for` `MainNative` wait ordering) lives in
//! `neovm-core` where `run-with-timer` and `sleep-for` are installed.
//!
//! Every live-runtime row runs under a 30 s watchdog so a deadlock fails fast.

use super::owner_steps::StepKey;
use super::pump::FixtureSemanticEvent;
use super::transport::{CancelReason, NativeOutcome};
use super::*;
use crate::emacs_core::eval::green::scheduler::ThreadKey;
use crate::emacs_core::eval::green::switch::HostOwnerTurn;
use crate::emacs_core::eval::main_job::{
    MainJobReply, MainJobRequest, MainJobTestProbe, MainJobTestReply,
};
use crate::emacs_core::eval::{Context, ThreadingMode};
use crate::emacs_core::print::print_value;
use crate::host_effect::contracts::{
    CallbackStepArguments, CallbackStepResult, OwnedNativeData, OwnerExecutionFrameRecord,
    OwnerRestoreFrameRecord, SelectionHostReply, SelectionRequest,
};
use crate::host_effect::native_outcome::NativeReply;
use crate::host_effect::native_pending::NativeAdapterStep;
use crate::host_effect::owner_step::{OwnerInvocationId, OwnerStepResult, PendingOwnerStep};
use neovm_value::error::{EvalResult, LispCondition, signal};
use neovm_value::value::Value;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

struct CountingDisplayHost {
    focus_count: Arc<std::sync::atomic::AtomicUsize>,
    retire_count: Arc<std::sync::atomic::AtomicUsize>,
    destroy_count: Arc<std::sync::atomic::AtomicUsize>,
}

impl crate::emacs_core::eval::protocol::DisplayHost for CountingDisplayHost {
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
    fn focus_gui_frame(
        &mut self,
        _target: crate::emacs_core::eval::GuiFrameFocusTarget,
        _activation: crate::emacs_core::eval::GuiFrameFocusActivation,
    ) -> Result<(), String> {
        self.focus_count.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn retire_gui_frame_alpha(
        &mut self,
        _frame_id: neovm_value::display_vocab::FrameId,
    ) -> Result<(), String> {
        self.retire_count.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn destroy_gui_frame(
        &mut self,
        _frame_id: neovm_value::display_vocab::FrameId,
    ) -> Result<(), String> {
        self.destroy_count.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

struct NoopDisplayHost;

impl crate::emacs_core::eval::protocol::DisplayHost for NoopDisplayHost {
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

fn with_hosts<R>(
    context: &mut Context,
    operation: impl FnOnce(&mut HostRegistry, &TurnRight, &TaggedHeap, ThreadKey) -> R,
) -> R {
    let owner = context.green_key().unwrap();
    let baton = context
        .green_seat()
        .unwrap()
        .take_owner_step_baton()
        .unwrap();
    let result = context.with_green_runtime(|runtime| {
        operation(
            runtime.parked.borrow_mut().hosts(),
            &baton,
            &context.tagged_heap,
            owner,
        )
    });
    context
        .green_seat()
        .unwrap()
        .restore_owner_step_baton(baton);
    result
}

fn prepare_continuing_step(context: &mut Context, parent: HostRequestKey) -> StepKey {
    with_hosts(context, |registry, baton, heap, owner| {
        // SAFETY: the original owner keeps these immediate values under its
        // held Baton, with no GC, callback, or handoff during registration.
        let (arguments, frame, restore) = unsafe {
            (
                registry.register::<CallbackStepArguments>(baton, heap, owner, parent, &[Value::T]),
                registry.register::<OwnerExecutionFrameRecord>(
                    baton,
                    heap,
                    owner,
                    parent,
                    &[Value::T],
                ),
                registry.register::<OwnerRestoreFrameRecord>(
                    baton,
                    heap,
                    owner,
                    parent,
                    &[Value::T],
                ),
            )
        };
        let key = registry
            .issue_owner_step(
                baton,
                heap,
                parent,
                owner,
                OwnerInvocationId::from_owner_id(NonZeroU64::MIN),
            )
            .unwrap();
        let pending =
            PendingOwnerStep::callback(key, arguments.unwrap(), frame.unwrap(), restore.unwrap())
                .unwrap();
        registry.prepare_owner_step(baton, heap, pending).unwrap();
        key
    })
}

/// Worker subr that enters a `NativeHost` owner step (`ServicePhase::Continuing`),
/// waits deterministically until `expected_pending` `MainJob`s are simultaneously
/// `Reserved` in `Control::pending_services`, verifies none of them ran while
/// `NativeHost` was `Continuing`, optionally cancels the first queued `MainJob`
/// with `CancelReason::TargetQuit` (or closes `Control`), and then finishes the
/// `NativeHost` service so the deferred `MainJob`s drain.
///
/// `mode`:
/// - `0`: verify FIFO deferral (observe `expected_pending` simultaneously pending)
/// - `1`: cancel `pending[0]` with `CancelReason::TargetQuit` while `Reserved`
/// - `2`: call `Control::close()` while `pending[0]` is `Reserved`
fn subr_continuing_hold_until_pending(
    ctx: &mut Context,
    expected_arg: Value,
    mode_arg: Value,
) -> EvalResult {
    let expected = expected_arg.as_fixnum().expect("expected count") as usize;
    let mode = mode_arg.as_fixnum().expect("mode") as u8;
    // SAFETY: immediate slice, original owner holds the Baton.
    let call = unsafe { ctx.green_prepare_host_call(&[]) }
        .map_err(|e| signal(LispCondition::Error, vec![Value::string(e.to_string())]))?;
    let parent = call.key();
    let first = prepare_continuing_step(ctx, parent);
    ctx.with_green_runtime(|runtime| {
        runtime
            .parked
            .borrow_mut()
            .services
            .install_semantic_fixture_driver(Box::new(move |event, _| match event {
                FixtureSemanticEvent::Start { .. } => NativeAdapterStep::RequiresOwner(first),
                FixtureSemanticEvent::Owner { .. } => NativeAdapterStep::Complete(
                    NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::None)),
                ),
                FixtureSemanticEvent::Native { .. } => unreachable!(),
            }));
    });
    let consume = |_owner: &RestoredHostOwner<'_>, _settlement: &NativeSettlement| Ok(Value::T);
    let mut turn = ctx.green_host_call_turn(call, OwnedNativeData::None, consume)?;
    loop {
        match turn {
            HostOwnerTurn::Final(value) => return Ok(value),
            HostOwnerTurn::NeedOwner(step) => {
                ctx.with_owner_execution_frame(step, |frame, claim, access| {
                    frame.execute(|owner| {
                        let _ = expected;
                        if mode == 3 {
                            let msg = owner
                                .eval_str(
                                    "(condition-case err
                                         (main-job-set-flag 11)
                                       (error (car (cdr err))))",
                                )
                                .expect("nested MainJob must signal Lisp error, not abort");
                            owner.assign("neovm--d1-result", msg);
                            owner.assign("neovm--d1-done", Value::T);
                        } else if mode == 4 {
                            // F2: holder in Continuing owner step joins a peer
                            // worker that submits a MainJob; with F2 fixed, the
                            // peer's MainJob runs immediately without deadlock.
                            let joined = owner
                                .eval_str("(thread-join neovm--f2-requester)")
                                .expect("F2 holder joining MainJob requester must succeed");
                            owner.assign("neovm--f2-joined", joined);
                        }
                        with_hosts(owner, |registry, baton, heap, _owner| {
                            // SAFETY: immediate value under held Baton.
                            let result = unsafe {
                                registry.register_continuation::<CallbackStepResult>(
                                    baton,
                                    heap,
                                    &access,
                                    &[Value::T],
                                )
                            }
                            .unwrap();
                            let completion =
                                claim.complete(OwnerStepResult::Callback(result)).unwrap();
                            registry
                                .complete_owner_step(baton, heap, completion)
                                .unwrap();
                        });
                    });
                })
                .map_err(|e| signal(LispCondition::Error, vec![Value::string(e.to_string())]))?;
                turn = ctx.green_continue_host_turn(parent, consume)?;
            }
        }
    }
}

fn subr_main_job_set_flag(ctx: &mut Context, arg: Value) -> EvalResult {
    let tag = arg.as_fixnum().expect("integer tag") as u64;
    ctx.green_main_job_with(
        MainJobRequest::TestProbe(MainJobTestProbe::SetFlag { tag }),
        |_reader, reply| match reply {
            MainJobReply::TestProbe(MainJobTestReply::FlagSet {
                tag,
                on_main_thread,
            }) => Ok(Value::cons(
                Value::fixnum(*tag as i64),
                Value::bool_val(*on_main_thread),
            )),
            _ => unreachable!("SetFlag must reply FlagSet"),
        },
    )
}

fn subr_main_job_record_order(ctx: &mut Context, arg: Value) -> EvalResult {
    let tag = arg.as_utf8_str().expect("string tag").to_owned();
    ctx.green_main_job_with(
        MainJobRequest::TestProbe(MainJobTestProbe::RecordOrder { tag }),
        |_reader, reply| match reply {
            MainJobReply::TestProbe(MainJobTestReply::OrderRecorded) => Ok(Value::T),
            _ => unreachable!("RecordOrder must reply OrderRecorded"),
        },
    )
}

fn subr_main_job_alloc_rooted(ctx: &mut Context, arg: Value) -> EvalResult {
    let payload = arg.as_utf8_str().expect("string payload").to_owned();
    ctx.green_main_job_with(
        MainJobRequest::TestProbe(MainJobTestProbe::AllocateRootedValue { payload }),
        |reader, reply| match reply {
            MainJobReply::TestProbe(MainJobTestReply::RootedValue { result }) => {
                let values = reader.read(result)?;
                assert_eq!(values.len(), 1, "expected one rooted Value result");
                Ok(values[0])
            }
            _ => unreachable!("AllocateRootedValue must reply RootedValue"),
        },
    )
}

fn subr_main_job_decode_err(ctx: &mut Context, arg: Value) -> EvalResult {
    let tag = arg.as_fixnum().expect("integer tag") as u64;
    ctx.green_main_job_with(
        MainJobRequest::TestProbe(MainJobTestProbe::SetFlag { tag }),
        |_reader, _reply| {
            Err(signal(
                LispCondition::Error,
                vec![Value::string("decode-boom")],
            ))
        },
    )
}

fn subr_main_job_probe_inhibit_quit(ctx: &mut Context) -> EvalResult {
    ctx.green_main_job_with(
        MainJobRequest::TestProbe(MainJobTestProbe::ProbeInhibitQuit),
        |_reader, reply| match reply {
            MainJobReply::TestProbe(MainJobTestReply::InhibitQuitProbed {
                inhibit_quit_t,
                maybe_quit_ok,
                quit_flag_still_t,
            }) => Ok(Value::list(vec![
                Value::bool_val(*inhibit_quit_t),
                Value::bool_val(*maybe_quit_ok),
                Value::bool_val(*quit_flag_still_t),
            ])),
            _ => unreachable!(),
        },
    )
}

fn subr_main_job_probe_park_refusal(ctx: &mut Context) -> EvalResult {
    ctx.green_main_job_with(
        MainJobRequest::TestProbe(MainJobTestProbe::ProbeParkRefusal),
        |_reader, reply| match reply {
            MainJobReply::TestProbe(MainJobTestReply::ParkRefusalProbed {
                green_park_refused,
                world_seat_park_refused,
            }) => Ok(Value::cons(
                Value::bool_val(*green_park_refused),
                Value::bool_val(*world_seat_park_refused),
            )),
            _ => unreachable!(),
        },
    )
}

fn subr_main_job_probe_era_gc(ctx: &mut Context) -> EvalResult {
    ctx.green_main_job_with(
        MainJobRequest::TestProbe(MainJobTestProbe::ProbeEraGc),
        |_reader, reply| match reply {
            MainJobReply::TestProbe(MainJobTestReply::EraGcProbed {
                exact_gc_ok,
                alloc_loop_ok,
                gcs_done_before,
                gcs_done_after,
            }) => Ok(Value::list(vec![
                Value::bool_val(*exact_gc_ok),
                Value::bool_val(*alloc_loop_ok),
                Value::bool_val(*gcs_done_after > *gcs_done_before),
            ])),
            _ => unreachable!(),
        },
    )
}

fn subr_main_job_probe_world_seat_refusals(ctx: &mut Context) -> EvalResult {
    ctx.green_main_job_with(
        MainJobRequest::TestProbe(MainJobTestProbe::ProbeWorldSeatRefusals),
        |_reader, reply| match reply {
            MainJobReply::TestProbe(MainJobTestReply::WorldSeatRefusalsProbed {
                try_switch_out_refused,
                try_exit_refused,
                park_seated_refused,
                park_roots_refused,
                green_park_refused,
            }) => Ok(Value::list(vec![
                Value::bool_val(*try_switch_out_refused),
                Value::bool_val(*try_exit_refused),
                Value::bool_val(*park_seated_refused),
                Value::bool_val(*park_roots_refused),
                Value::bool_val(*green_park_refused),
            ])),
            _ => unreachable!(),
        },
    )
}

fn subr_native_host_probe(ctx: &mut Context) -> EvalResult {
    let _ = ctx.green_host_selection(SelectionRequest::ClipboardGet)?;
    Ok(Value::T)
}

fn subr_main_job_pending_count(ctx: &mut Context) -> EvalResult {
    let count = ctx.with_green_runtime(|runtime| {
        runtime.control.pending_main_job_keys_for_test().len() as i64
    });
    Ok(Value::fixnum(count))
}

fn subr_main_job_fail_repark(ctx: &mut Context) -> EvalResult {
    ctx.green_main_job_with(
        MainJobRequest::TestProbe(MainJobTestProbe::FailRepark),
        |_reader, reply| match reply {
            MainJobReply::TestProbe(MainJobTestReply::ReparkPinned) => Ok(Value::T),
            _ => unreachable!(),
        },
    )
}

fn subr_main_job_set_pin_retire_preflight(_ctx: &mut Context, arg: Value) -> EvalResult {
    Context::set_pin_retire_preflight_for_test(arg.is_truthy());
    Ok(Value::T)
}

fn subr_main_job_try_register_pending_foreign(ctx: &mut Context) -> EvalResult {
    let foreign_key = ctx.with_green_runtime(|runtime| {
        runtime
            .control
            .pending_main_job_keys_for_test()
            .into_iter()
            .next()
            .expect("must have a live foreign Published MainJob key")
    });
    let refused = ctx
        .register_main_job_result(foreign_key, &[Value::T])
        .is_err();
    Ok(Value::bool_val(refused))
}

static F7_FOREIGN_KEY: std::sync::Mutex<Option<HostRequestKey>> = std::sync::Mutex::new(None);
static F7_PROBE_DONE: AtomicBool = AtomicBool::new(false);

fn subr_main_job_probe_foreign_key(ctx: &mut Context) -> EvalResult {
    let foreign_key = F7_FOREIGN_KEY
        .lock()
        .unwrap()
        .expect("F7_FOREIGN_KEY must be set before calling main-job-probe-foreign-key");
    let result = ctx.green_main_job_with(
        MainJobRequest::TestProbe(MainJobTestProbe::ProbeForeignKeyRegistration {
            foreign_key: crate::host_effect::contracts::ProbeForeignKey::new(foreign_key),
        }),
        |_reader, reply| match reply {
            MainJobReply::TestProbe(MainJobTestReply::ForeignKeyRegistrationProbed {
                foreign_refused,
            }) => Ok(Value::bool_val(*foreign_refused)),
            _ => unreachable!(),
        },
    )?;
    F7_PROBE_DONE.store(true, Ordering::Release);
    Ok(result)
}

static F8_PENDING_STARTED: AtomicBool = AtomicBool::new(false);

fn subr_f8_pending_started_p(_ctx: &mut Context) -> EvalResult {
    Ok(Value::bool_val(F8_PENDING_STARTED.load(Ordering::Acquire)))
}

fn subr_main_job_signal_during_serving(ctx: &mut Context, arg: Value) -> EvalResult {
    let tag = arg.as_fixnum().expect("tag fixnum") as u64;
    ctx.green_main_job_with(
        MainJobRequest::TestProbe(MainJobTestProbe::SignalTargetDuringServing { tag }),
        |_reader, reply| match reply {
            MainJobReply::TestProbe(MainJobTestReply::FlagSet {
                tag,
                on_main_thread,
            }) => Ok(Value::cons(
                Value::fixnum(*tag as i64),
                Value::bool_val(*on_main_thread),
            )),
            _ => unreachable!(),
        },
    )
}

fn subr_b1_retire_alpha_and_destroy(ctx: &mut Context, arg: Value) -> EvalResult {
    use crate::host_effect::contracts::FrameHostRequest;
    let frame = arg.as_fixnum().expect("frame fixnum") as u64;
    let _ = ctx.green_host_frame(FrameHostRequest::RetireAlpha { frame })?;
    let _ = ctx.green_host_frame(FrameHostRequest::Destroy { frame })?;
    Ok(Value::T)
}

fn subr_f8_focus_cancellable(ctx: &mut Context, arg: Value) -> EvalResult {
    use crate::host_effect::contracts::{FrameFocusActivation, FrameFocusTarget, FrameHostRequest};
    let frame = arg.as_fixnum().expect("frame fixnum") as u64;
    let _ = ctx.green_host_frame(FrameHostRequest::Focus {
        target: FrameFocusTarget::TopLevel { frame },
        activation: FrameFocusActivation::Activate,
    })?;
    Ok(Value::T)
}

fn hosted() -> Context {
    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed1(
            "main-job-set-flag",
            subr_main_job_set_flag,
            crate::emacs_core::subr::FixedMin1::One,
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0(
            "main-job-probe-era-gc",
            subr_main_job_probe_era_gc,
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0(
            "p4-probe-foreign-parallel-key",
            subr_p4_probe_foreign_parallel_key,
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed1(
            "main-job-record-order",
            subr_main_job_record_order,
            crate::emacs_core::subr::FixedMin1::One,
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed1(
            "main-job-alloc-rooted",
            subr_main_job_alloc_rooted,
            crate::emacs_core::subr::FixedMin1::One,
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed1(
            "main-job-decode-err",
            subr_main_job_decode_err,
            crate::emacs_core::subr::FixedMin1::One,
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0(
            "main-job-probe-inhibit-quit",
            subr_main_job_probe_inhibit_quit,
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0(
            "main-job-probe-park-refusal",
            subr_main_job_probe_park_refusal,
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0("main-job-native-probe", subr_native_host_probe)
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0(
            "main-job-pending-count",
            subr_main_job_pending_count,
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0(
            "main-job-probe-foreign-key",
            subr_main_job_probe_foreign_key,
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0(
            "main-job-try-register-pending-foreign",
            subr_main_job_try_register_pending_foreign,
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0(
            "main-job-fail-repark",
            subr_main_job_fail_repark
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed1(
            "main-job-set-pin-retire-preflight",
            subr_main_job_set_pin_retire_preflight,
            crate::emacs_core::subr::FixedMin1::One,
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0(
            "main-job-pin-main-and-submit",
            subr_b3_pin_main_and_submit,
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0(
            "main-job-trigger-exit-and-submit",
            subr_b3b_trigger_exit_and_submit,
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0(
            "main-job-d7-signal-self-and-submit",
            subr_d7_signal_self_and_submit,
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0(
            "f8-pending-started-p",
            subr_f8_pending_started_p
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed1(
            "main-job-signal-during-serving",
            subr_main_job_signal_during_serving,
            crate::emacs_core::subr::FixedMin1::One,
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed1(
            "b1-retire-alpha-and-destroy",
            subr_b1_retire_alpha_and_destroy,
            crate::emacs_core::subr::FixedMin1::One,
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed1(
            "f8-focus-cancellable",
            subr_f8_focus_cancellable,
            crate::emacs_core::subr::FixedMin1::One,
        )
    ));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed2(
            "main-job-continuing-hold",
            subr_continuing_hold_until_pending,
            crate::emacs_core::subr::FixedMin2::Two,
        )
    ));
    ctx.start_green_threads().expect("green runtime starts");
    ctx.set_display_host(Box::new(NoopDisplayHost));
    assert!(ctx.in_hosted_green_session());
    ctx.eval_str(
        "(progn
           (defvar neovm--main-job-last-tag nil)
           (defvar neovm--main-job-run-count 0)
           (defvar neovm--main-job-order nil))",
    )
    .unwrap();
    ctx
}

fn eval(ctx: &mut Context, form: &str) -> String {
    match ctx.eval_str(form) {
        Ok(value) => print_value(&value),
        Err(error) => format!("ERR {error:?}"),
    }
}

/// S3b.3 §4 Row 4: Drain while main is in `thread-join` on the requester:
/// no deadlock, main runs the job on its restored Context, and join completes.
#[test]
fn row4_main_job_drains_while_main_joins_requester_without_deadlock() {
    let _watchdog = Watchdog::arm("S3b.3 row 4 thread-join drain");
    let mut ctx = hosted();
    assert_eq!(
        eval(
            &mut ctx,
            "(let ((w (make-thread (lambda () (main-job-set-flag 42)))))
               (list (thread-join w) neovm--main-job-last-tag neovm--main-job-run-count))"
        ),
        "((42 . t) 42 1)"
    );
}

/// S3b.3 §4 Row 4 (two MainJobs FIFO): two workers enqueue `MainJob`s in order
/// while main joins them and both drain strictly FIFO on main's restored Context.
#[test]
fn row4b_two_main_jobs_drain_fifo() {
    let _watchdog = Watchdog::arm("S3b.3 row 4b two MainJobs FIFO");
    let mut ctx = hosted();
    assert_eq!(
        eval(
            &mut ctx,
            "(let* ((w1 (make-thread (lambda ()
                                       (main-job-record-order \"first\"))))
                    (w2 (make-thread (lambda ()
                                       (thread-yield)
                                       (main-job-record-order \"second\")))))
               (list (thread-join w1)
                     (thread-join w2)
                     (nreverse neovm--main-job-order)))"
        ),
        "(t t (\"first\" \"second\"))"
    );
}

/// S3b.3 §4 Row 5: Drain deferred while main serves an in-flight native host
/// call / modal `RealWait`: deterministic handshake waits until Worker B's
/// `MainJob` is observed `Reserved` in `Control::pending_services`, then
/// releases the host call and verifies `MainJob` runs strictly AFTER it.
#[test]
fn row5_main_job_defers_behind_in_flight_host_call_and_never_nests() {
    let _watchdog = Watchdog::arm("S3b.3 row 5 defer behind host call");
    let mut ctx = hosted();

    let events: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let events_in_host = Arc::clone(&events);
    crate::emacs_core::eval::main_job::install_test_order_sink(Some(Arc::clone(&events)));
    let (host_entered_tx, host_entered_rx) = mpsc::sync_channel::<()>(1);
    let (release_host_tx, release_host_rx) = mpsc::sync_channel::<()>(1);
    let control = ctx.with_green_runtime(|runtime| Arc::clone(&runtime.control));

    ctx.with_green_runtime(|runtime| {
        runtime
            .parked
            .borrow_mut()
            .services
            .install_fixture_driver(move |scope| {
                let _ = scope.take_arguments().expect("native selection args");
                events_in_host.lock().unwrap().push("host-begin".to_owned());
                let _ = host_entered_tx.send(());
                let _ = scope.receive_native(release_host_rx);
                events_in_host.lock().unwrap().push("host-end".to_owned());
                NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::SelectionReply(
                    SelectionHostReply::Clipboard(None),
                )))
            });
    });

    // Deterministic handshake: wait until Worker A's native host call has
    // entered its RealWait AND Worker B's MainJob is observed Reserved in
    // Control::pending_services, then release the host call.
    let releaser = std::thread::spawn(move || {
        host_entered_rx.recv().expect("host call entered");
        while control.pending_main_job_keys_for_test().is_empty() {
            std::thread::yield_now();
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = release_host_tx.send(());
    });

    let result = eval(
        &mut ctx,
        "(let* ((wa (make-thread (lambda () (main-job-native-probe))))
                (wb (make-thread (lambda ()
                                   (thread-yield)
                                   (main-job-record-order \"main-job\")))))
           (list (thread-join wa) (thread-join wb) neovm--main-job-order))",
    );
    releaser.join().expect("releaser joined");
    crate::emacs_core::eval::main_job::install_test_order_sink(None);

    assert_eq!(result, "(t t (\"main-job\"))");
    let recorded = events.lock().unwrap().clone();
    assert_eq!(
        recorded,
        vec!["host-begin", "host-end", "main-job"],
        "MainJob must run strictly AFTER the in-flight host call finishes, never nested inside it"
    );
}

/// S3b.3 §4 Row 6 (N4): Transport-level `TargetQuit` cancellation delivered
/// while the `MainJob` is queued (before dispatch) does NOT suppress the job
/// (`defers_cancellation`): main runs the job exactly once, settles
/// `CompletedAfterCancellation`, and the worker receives the reply with
/// `quit-flag` armed so quit fires immediately after.
#[test]
fn row6_quit_while_main_job_pending_runs_job_once_and_delivers_quit_after() {
    let _watchdog = Watchdog::arm("S3b.3 row 6 quit deferral while pending");
    let mut ctx = hosted();
    ctx.with_green_runtime(|runtime| {
        runtime
            .parked
            .borrow_mut()
            .services
            .interrupt_next_host_call(NativeOutcome::Interrupted(CancelReason::TargetQuit));
    });

    assert_eq!(
        eval(
            &mut ctx,
            "(let ((w (make-thread
                       (lambda ()
                         (let ((reply nil)
                               (quit-delivered nil))
                           (condition-case nil
                               (progn
                                 (setq reply (main-job-set-flag 77))
                                 (let ((i 0)) (while (< i 2) (setq i (1+ i)))))
                             (quit (setq quit-delivered t)))
                           (list reply quit-delivered))))))
               (list (thread-join w)
                     neovm--main-job-last-tag
                     neovm--main-job-run-count))"
        ),
        "(((77 . t) t) 77 1)"
    );
}

/// S3b.3 §4 Row 7: A heap Value allocated by main for a MainJob result is
/// rooted in the World host-call root slot keyed by the job, so it survives
/// `gc_collect_exact` plus heavy allocation churn between main's settle and
/// the worker's read, and the root slot is retired after worker read + join.
#[test]
fn row7_gc_collect_exact_and_churn_between_settle_and_worker_read_preserves_rooted_value() {
    let _watchdog = Watchdog::arm("S3b.3 row 7 GC root slot survival");
    let mut ctx = hosted();

    let before = ctx.served_host_calls_for_test();
    ctx.hold_next_served_requester_for_test();
    ctx.eval_str(
        "(setq neovm--row7-worker
               (make-thread (lambda () (main-job-alloc-rooted \"s3b3-gc-root-payload\"))))",
    )
    .expect("spawn row 7 worker");
    for _ in 0..64 {
        if ctx.served_host_calls_for_test() > before {
            break;
        }
        ctx.eval_str("(thread-yield)").expect("yield to worker");
    }
    assert!(
        ctx.served_host_calls_for_test() > before,
        "worker must have submitted and settled its MainJob"
    );
    assert_eq!(
        eval(&mut ctx, "(thread-live-p neovm--row7-worker)"),
        "t",
        "worker must still be parked between settle and read"
    );

    ctx.gc_collect_exact();
    ctx.eval_str(
        "(let ((i 0) (acc nil))
           (while (< i 4000)
             (setq acc (cons (format \"gc-churn-%d\" i) acc)
                   i (1+ i)))
           (setq acc nil))",
    )
    .expect("heap churn");
    ctx.gc_collect_exact();

    assert_eq!(
        eval(&mut ctx, "(thread-join neovm--row7-worker)"),
        "(\"s3b3-gc-root-payload\" . 20)"
    );
    ctx.with_green_runtime(|runtime| {
        assert_eq!(
            runtime.parked.borrow().host_record_count_for_test(),
            0,
            "World host-call root slot must be retired after worker read + join"
        );
    });
}

/// N1: `Control::close()` with a queued `Reserved` `MainJob` (held behind a
/// modal `RealWait` host call) settles the job without running
/// `perform_main_job`, clears its scheduler reservation, and lets the
/// requester exit cleanly without deadlock.
#[test]
fn n1_control_close_with_queued_main_job_settles_without_running_body() {
    let _watchdog = Watchdog::arm("S3b.3 N1 Control::close with queued MainJob");
    let mut ctx = hosted();

    let (host_entered_tx, host_entered_rx) = mpsc::sync_channel::<()>(1);
    let (release_host_tx, release_host_rx) = mpsc::sync_channel::<()>(1);
    let control = ctx.with_green_runtime(|runtime| Arc::clone(&runtime.control));

    ctx.with_green_runtime(|runtime| {
        runtime
            .parked
            .borrow_mut()
            .services
            .install_fixture_driver(move |scope| {
                let _ = scope.take_arguments().expect("native selection args");
                let _ = host_entered_tx.send(());
                let _ = scope.receive_native(release_host_rx);
                NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::SelectionReply(
                    SelectionHostReply::Clipboard(None),
                )))
            });
    });

    let closer = std::thread::spawn(move || {
        host_entered_rx.recv().expect("host entered RealWait");
        while control.pending_main_job_keys_for_test().is_empty() {
            std::thread::yield_now();
            std::thread::sleep(Duration::from_millis(1));
        }
        control.close();
        let _ = release_host_tx.send(());
    });

    let result = eval(
        &mut ctx,
        "(let* ((holder (make-thread (lambda () (main-job-native-probe))))
                (w (make-thread
                    (lambda ()
                      (thread-yield)
                      (condition-case err
                          (main-job-set-flag 55)
                        (error (car err)))))))
           (list (thread-join holder)
                 (thread-join w)
                 neovm--main-job-run-count))",
    );
    closer.join().expect("closer joined");
    assert_eq!(result, "(nil nil 0)");
    ctx.with_green_runtime(|runtime| {
        assert_eq!(
            runtime.control.active_service_count_for_test(),
            0,
            "queued MainJob must not remain stranded in Control::services after close()"
        );
    });
}

/// N2: `run_within_main_job_guard` binds `inhibit-quit = t` across the job
/// body so main's pending `quit-flag` is never consumed inside a `MainJob` and
/// fires at main's own next `QUIT` check after the job completes.
#[test]
fn n2_main_job_binds_inhibit_quit_and_preserves_main_pending_quit() {
    let _watchdog = Watchdog::arm("S3b.3 N2 inhibit-quit inside MainJob");
    let mut ctx = hosted();

    // Main sets `quit-flag = t` under a local `inhibit-quit = t` scope ONLY
    // long enough to spawn the worker and enter `thread-join`? No: even better,
    // keep `inhibit-quit` nil on main, let main enter `thread-join` with
    // `quit-flag = nil`, have the test set `quit-flag = t` right before the
    // probe runs (via a first MainJob or direct main Context mutation? Setting
    // `quit-flag` in a Lisp variable before `thread-join` with `inhibit-quit = t`
    // would have `inhibit-quit = t` already; instead set `quit-flag` on main's
    // restored Context right inside `ProbeInhibitQuit`? Even better: test BOTH:
    // 1. Main has `inhibit-quit = nil`; `ProbeInhibitQuit` sees `inhibit-quit = t`
    //    AND when `quit-flag` is armed, `maybe_quit()` succeeds without clearing it!
    // 2. Main sets `quit-flag = t` directly via Rust (`set_quit_flag_value(T)`)
    //    BEFORE entering `eval_str` with `(let ((inhibit-quit nil)) ...)`:
    //    no, `eval_str` checks QUIT on sub-forms; instead arm `quit-flag = t`
    //    from Rust right before `ctx.eval_str("(condition-case ...)")` is tested
    //    via `set_quit_flag_value` after the first job runs, OR simpler:
    //    let `ProbeInhibitQuit` check `inhibit-quit == t` when main had `inhibit-quit == nil`,
    //    set `quit-flag = t` on main's Context, call `maybe_quit()`, verify it did NOT
    //    fire/clear `quit-flag`, and verify main hits `(quit)` right after `thread-join`!
    //
    // Wait: setting `quit-flag = t` on main while `inhibit-quit = nil` on main
    // proves BOTH halves:
    // - Inside `MainJob`, `inhibit-quit` is bound to `t` (not inherited `nil`),
    //   so `maybe_quit()` does NOT consume `quit-flag`!
    // - After `MainJob` returns, `unbind_to` restores main's `inhibit-quit = nil`,
    //   so main's very next `QUIT` check observes `quit-flag = t` and signals `quit`!
    assert_eq!(
        eval(
            &mut ctx,
            "(let ((inhibit-quit nil)
                   (probe-result nil)
                   (main-caught-quit nil))
               (condition-case nil
                   (let ((w (make-thread (lambda () (main-job-probe-inhibit-quit)))))
                     (setq probe-result (thread-join w))
                     (let ((i 0)) (while (< i 2) (setq i (1+ i)))))
                 (quit (setq main-caught-quit t)))
               (list probe-result inhibit-quit main-caught-quit))"
        ),
        "((t t t) nil t)"
    );
}

/// N3: A deferred `TargetQuit` cancellation (`CompletedAfterCancellation`)
/// MUST still arm `quit-flag = t` on the worker even when the `decode` closure
/// returns `Err(Flow)`.
#[test]
fn n3_decode_error_preserves_deferred_quit_on_worker() {
    let _watchdog = Watchdog::arm("S3b.3 N3 decode error preserves deferred quit");
    let mut ctx = hosted();
    ctx.with_green_runtime(|runtime| {
        runtime
            .parked
            .borrow_mut()
            .services
            .interrupt_next_host_call(NativeOutcome::Interrupted(CancelReason::TargetQuit));
    });

    assert_eq!(
        eval(
            &mut ctx,
            "(let ((w (make-thread
                       (lambda ()
                         (let ((caught-err nil)
                               (quit-flag-after nil)
                               (quit-fired nil))
                           (condition-case nil
                               (progn
                                 (let ((inhibit-quit t))
                                   (condition-case err
                                       (main-job-decode-err 88)
                                     (error
                                      (setq caught-err (car (cdr err))
                                            quit-flag-after quit-flag))))
                                 (let ((i 0)) (while (< i 2) (setq i (1+ i)))))
                             (quit (setq quit-fired t)))
                           (list caught-err quit-flag-after quit-fired))))))
               (list (thread-join w)
                     neovm--main-job-last-tag
                     neovm--main-job-run-count))"
        ),
        "((\"decode-boom\" t t) 88 1)"
    );
}

/// N6: A `MainJob` body attempting to park via `green_park_impl` (`green_yield`)
/// OR via `park_world_seat_with_roots` MUST be refused on both paths.
#[test]
fn n6_main_job_body_refused_from_parking_via_green_park_and_world_seat() {
    let _watchdog = Watchdog::arm("S3b.3 N6 MainJob body park refusal");
    let mut ctx = hosted();

    assert_eq!(
        eval(
            &mut ctx,
            "(let ((w (make-thread (lambda () (main-job-probe-park-refusal)))))
               (thread-join w))"
        ),
        "(t . t)"
    );
}

static B3_HELD_READER: std::sync::Mutex<
    Option<neovm_value::tagged::transport::HeldRootBatchReaderForTest>,
> = std::sync::Mutex::new(None);

fn subr_b3_pin_main_and_submit(ctx: &mut Context) -> EvalResult {
    let reader = ctx.with_green_runtime(|runtime| {
        let parked = runtime.parked.borrow();
        let lease = parked
            .owner_lease_for_test(&crate::emacs_core::eval::green::scheduler::ThreadKey::Main)
            .expect("main must be parked with a RootBatchLease");
        lease
            .admit_detached_reader_for_test(&ctx.tagged_heap)
            .expect("detached reader admitted")
    });
    *B3_HELD_READER.lock().unwrap() = Some(reader);
    ctx.green_main_job_with(
        MainJobRequest::TestProbe(MainJobTestProbe::SetFlag { tag: 99 }),
        |_reader, reply| match reply {
            MainJobReply::TestProbe(MainJobTestReply::FlagSet { tag, .. }) => {
                Ok(Value::fixnum(*tag as i64))
            }
            _ => unreachable!(),
        },
    )
}

/// B3 RED-first regression: if main's parked-root retirement fails after
/// claiming `OwnerRestore::MainJob(job_key)` in `green_park_impl`, the claimed
/// `MainJob` must be settled and removed from `Control`, main's physical
/// location restored to `Running`, and the requester woken instead of stranded.
#[test]
fn b3_main_job_aborts_cleanly_when_main_retirement_fails() {
    let _watchdog = Watchdog::arm("S3b.3 B3 retirement failure aborts claimed MainJob");
    let mut ctx = hosted();

    // Main joins the worker; main wakes for OwnerRestore::MainJob, hits the
    // pinned lease during retire_parked_roots, and catches the retirement error.
    let caught = eval(
        &mut ctx,
        "(progn
           (setq neovm--b3-worker
                 (make-thread (lambda ()
                                (condition-case err
                                    (main-job-pin-main-and-submit)
                                  (error (list 'worker-err (car err)))))))
           (condition-case err
               (thread-join neovm--b3-worker)
             (error (list 'main-err (car err)))))",
    );
    assert_eq!(caught, "(main-err error)");

    // Finish the detached reader cleanly now that main has unwound from green_park_impl.
    if let Some(reader) = B3_HELD_READER.lock().unwrap().take() {
        reader.finish().expect("finish detached test reader");
    }

    // On unfixed b476aaa16b, `job_key` is STILL stranded in `Control::services`
    // in `ServicePhase::Serving`, main's physical location is still
    // `OwnerLocation::Serving(job_key)`, and the worker is stuck in
    // `Wait::HostRequest(job_key)`.
    ctx.with_green_runtime(|runtime| {
        assert_eq!(
            runtime.control.active_service_count_for_test(),
            0,
            "claimed MainJob must not be stranded in Control::services after retirement error"
        );
        assert!(
            runtime.control.main_is_running_for_test(),
            "Main must be restored to OwnerLocation::Running after aborting claimed MainJob"
        );
    });

    // Main can now cleanly join the worker, which observed HostClosed (never stranded).
    assert_eq!(
        eval(&mut ctx, "(thread-join neovm--b3-worker)"),
        "(worker-err error)"
    );
    assert_eq!(
        eval(&mut ctx, "neovm--main-job-run-count"),
        "0",
        "aborted MainJob body must never have run"
    );
}

fn subr_b3b_trigger_exit_and_submit(ctx: &mut Context) -> EvalResult {
    // Arm a real ShutdownRequest on main's GreenRuntime right before
    // submitting the MainJob so main observes `exit = Some(ShutdownRequest)`
    // immediately after claiming `OwnerRestore::MainJob(job_key)`.
    ctx.with_green_runtime(|runtime| {
        runtime
            .exit
            .set(Some(crate::emacs_core::eval::ShutdownRequest {
                exit_code: 0,
                restart: false,
            }));
    });
    ctx.green_main_job_with(
        MainJobRequest::TestProbe(MainJobTestProbe::SetFlag { tag: 98 }),
        |_reader, reply| match reply {
            MainJobReply::TestProbe(MainJobTestReply::FlagSet { tag, .. }) => {
                Ok(Value::fixnum(*tag as i64))
            }
            _ => unreachable!(),
        },
    )
}

/// D4 / B3 exit-arm regression: if `runtime.exit_for(Main)` produces
/// `Some(ShutdownRequest)` right after main claims `OwnerRestore::MainJob`,
/// main aborts the claimed `MainJob` with `SessionClosing`, clears
/// `Control::services`, restores main to `Running`, and wakes the requester
/// before returning `Flow::shutdown`.
#[test]
fn b3b_main_job_aborts_cleanly_when_main_exits_with_shutdown() {
    let _watchdog = Watchdog::arm("S3b.3 B3b exit arm aborts claimed MainJob");
    let mut ctx = hosted();

    let result = ctx.eval_str(
        "(progn
           (setq neovm--b3b-worker
                 (make-thread (lambda ()
                                (condition-case err
                                    (main-job-trigger-exit-and-submit)
                                  (error (list 'worker-err (car err) (car (cdr err))))))))
           (thread-join neovm--b3b-worker))",
    );
    assert!(
        matches!(result, Err(neovm_value::error::EvalError::Shutdown(_))),
        "main must return EvalError::Shutdown, got: {result:?}"
    );
    ctx.with_green_runtime(|runtime| {
        assert_eq!(
            runtime.control.active_service_count_for_test(),
            0,
            "claimed MainJob must not be stranded in Control::services after exit abort"
        );
        assert!(
            runtime.control.main_is_running_for_test(),
            "Main must be restored to OwnerLocation::Running after exit abort"
        );
    });
    // Main can still join the worker (which received SessionClosing, not stranded).
    assert_eq!(
        eval(&mut ctx, "(thread-join neovm--b3b-worker)"),
        "(worker-err error \"Main-Context job interrupted: session closing\")"
    );
    assert_eq!(
        eval(&mut ctx, "neovm--main-job-run-count"),
        "0",
        "aborted MainJob body must never have run"
    );
}

/// F1 RED-first regression: a `MainJob` body running under an open parallel
/// era (unhosted / daemon-before-first-open) MUST be able to run both explicit
/// `gc_collect_exact_flow()` and allocation-triggered GC past threshold,
/// returning `Ok` and advancing `gcs-done`.
#[test]
fn f1_main_job_body_runs_gc_under_open_parallel_era() {
    let _watchdog = Watchdog::arm("S3b.3 F1 MainJob GC under open parallel era");
    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0(
            "main-job-probe-era-gc",
            subr_main_job_probe_era_gc,
        )
    ));
    ctx.start_green_threads().expect("green runtime starts");
    ctx.ensure_live_parallel_era()
        .expect("open live parallel era in unhosted session");
    assert!(
        ctx.green_seat()
            .and_then(|seat| seat.baton_ref())
            .is_some_and(TurnRight::is_era),
        "main must hold an active TurnRight::Era Baton"
    );

    assert_eq!(
        eval(
            &mut ctx,
            "(let ((main-live (concat \"main-era-gc-\" (number-to-string 12345))))
               (let ((w (make-thread
                         (lambda ()
                           (let ((worker-live (concat \"worker-era-gc-\" (number-to-string 67890))))
                             (list (main-job-probe-era-gc) worker-live))))))
                 (let ((res (thread-join w)))
                   (list (car res)
                         (equal (car (cdr res)) \"worker-era-gc-67890\")
                         (equal main-live \"main-era-gc-12345\")))))"
        ),
        "((t t t) t t)"
    );
}

/// F2 RED-first regression: cross-thread wait-for cycle — worker W1 in a
/// `Continuing` owner step calls `(thread-join W2)` while W2 requests a
/// `MainJob`. Because `Continuing` does not pin main's stack, W2's `MainJob`
/// dispatches immediately, W2 finishes, W1's join completes, and W1 finishes
/// its `NativeHost` call with zero deadlock.
#[test]
fn f2_continuing_holder_joins_main_job_requester_without_deadlock() {
    let _watchdog = Watchdog::arm("S3b.3 F2 Continuing holder joins MainJob requester");
    let mut ctx = hosted();

    assert_eq!(
        eval(
            &mut ctx,
            "(progn
               (defvar neovm--f2-joined nil)
               (setq neovm--f2-requester
                     (make-thread (lambda ()
                                    (thread-yield)
                                    (main-job-set-flag 42))))
               (let ((holder (make-thread (lambda () (main-job-continuing-hold 0 4)))))
                 (list (thread-join holder)
                       neovm--f2-joined
                       neovm--main-job-last-tag
                       neovm--main-job-run-count)))"
        ),
        "(t (42 . t) 42 1)"
    );
}

/// F3 RED-first regression: while a pump `PendingNative` op A is in flight (not
/// yet completed), a queued `MainJob` MUST dispatch and complete BEFORE op A
/// completes (zero starvation behind pending ops).
#[test]
fn f3_main_job_runs_before_pending_native_op_completes() {
    use crate::host_effect::contracts::ReadDeadline;
    use crate::host_effect::native_pending::{self, NativePublication};

    let _watchdog = Watchdog::arm("S3b.3 F3 MainJob runs before PendingNative completes");
    let mut ctx = hosted();

    let events: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let events_for_driver = Arc::clone(&events);
    let events_for_completer = Arc::clone(&events);
    crate::emacs_core::eval::main_job::install_test_order_sink(Some(Arc::clone(&events)));

    let (pub_tx, pub_rx) = mpsc::sync_channel(1);
    ctx.with_green_runtime(|runtime| {
        runtime
            .parked
            .borrow_mut()
            .services
            .install_semantic_fixture_driver(Box::new(move |event, route| match event {
                FixtureSemanticEvent::Start { key, .. } => {
                    events_for_driver
                        .lock()
                        .unwrap()
                        .push("pending-started".to_owned());
                    let (operation, producer) =
                        native_pending::pair(key, ReadDeadline::Unbounded, route);
                    pub_tx.send(producer).expect("send pending producer");
                    NativeAdapterStep::Pending(operation)
                }
                FixtureSemanticEvent::Native { outcome, .. } => {
                    events_for_driver
                        .lock()
                        .unwrap()
                        .push("pending-finished".to_owned());
                    NativeAdapterStep::Complete(outcome)
                }
                FixtureSemanticEvent::Owner { .. } => unreachable!(),
            }));
    });

    // Only release the PendingNative op AFTER the MainJob has ACTUALLY RUN on
    // main (proving zero starvation and zero dependency on Pending completion).
    let completer = std::thread::spawn(move || {
        let producer = pub_rx.recv().expect("received pending producer");
        while !events_for_completer
            .lock()
            .unwrap()
            .iter()
            .any(|e| e == "main-job-during-pending")
        {
            std::thread::yield_now();
            std::thread::sleep(Duration::from_millis(1));
        }
        events_for_completer
            .lock()
            .unwrap()
            .push("pending-completing".to_owned());
        assert!(matches!(
            producer.complete(NativeOutcome::Reply(NativeReply::Returned(
                OwnedNativeData::SelectionReply(SelectionHostReply::Clipboard(None)),
            ))),
            NativePublication::Committed(_)
        ));
    });

    let result = eval(
        &mut ctx,
        "(let* ((wa (make-thread (lambda () (main-job-native-probe))))
                (wb (make-thread (lambda ()
                                   (thread-yield)
                                   (main-job-record-order \"main-job-during-pending\")))))
           (list (thread-join wa) (thread-join wb) neovm--main-job-order))",
    );
    completer.join().expect("completer joined");
    crate::emacs_core::eval::main_job::install_test_order_sink(None);

    assert_eq!(result, "(t t (\"main-job-during-pending\"))");
    assert_eq!(
        *events.lock().unwrap(),
        vec![
            "pending-started",
            "main-job-during-pending",
            "pending-completing",
            "pending-finished",
        ]
    );
}

/// F5 discriminating regression (N3): main enters a modal local `NativeHost`
/// wait (`ModalRealWait`) while worker `w` parks with its `MainJob` `Reserved`
/// in `pending_services`. Main's modal call completes via
/// `return_from_local_service` leaving `w`'s `MainJob` queued (`pending == 1`,
/// `run_count == 0`). Main then invokes a refused main-local call
/// (`main-job-set-flag 62` -> `Wake::Resume` with `host_resume = Some(Refused)`).
/// `receive_owner_turn` -> `intercept_ready(Main)` MUST intercept `w`'s queued
/// `MainJob` inside that refused call without panicking (`debug_assert` in
/// debug builds), run `w`'s job BEFORE `thread-join` (`run_count == 1`,
/// `pending == 0`), return the refused error to main, and leave zero host records.
#[test]
fn f5_refused_main_local_call_with_queued_main_job_does_not_panic() {
    let _watchdog = Watchdog::arm("S3b.3 F5 refused main-local host call with queued MainJob");
    let mut ctx = hosted();

    let (host_entered_tx, host_entered_rx) = mpsc::sync_channel::<()>(1);
    let (release_host_tx, release_host_rx) = mpsc::sync_channel::<()>(1);
    let control = ctx.with_green_runtime(|runtime| Arc::clone(&runtime.control));

    ctx.with_green_runtime(|runtime| {
        runtime
            .parked
            .borrow_mut()
            .services
            .install_fixture_driver(move |scope| {
                let _ = scope.take_arguments().expect("native selection args");
                let _ = host_entered_tx.send(());
                let _ = scope.receive_native(release_host_rx);
                NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::SelectionReply(
                    SelectionHostReply::Clipboard(None),
                )))
            });
    });

    // Release main's modal wait strictly AFTER `w` has parked with its MainJob
    // Reserved in `Control::pending_services`.
    let releaser = std::thread::spawn(move || {
        host_entered_rx
            .recv()
            .expect("main local host call entered");
        while control.pending_main_job_keys_for_test().is_empty() {
            std::thread::yield_now();
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = release_host_tx.send(());
    });

    let result = eval(
        &mut ctx,
        "(let ((w (make-thread (lambda () (main-job-set-flag 61)))))
           (main-job-native-probe)
           (let* ((pending-before (main-job-pending-count))
                  (count-before neovm--main-job-run-count)
                  (main-err (condition-case err
                                (main-job-set-flag 62)
                              (error (car (cdr err))))))
             (let ((count-after-refused neovm--main-job-run-count)
                   (tag-after-refused neovm--main-job-last-tag)
                   (pending-after-refused (main-job-pending-count)))
               (list pending-before
                     count-before
                     main-err
                     count-after-refused
                     tag-after-refused
                     pending-after-refused
                     (thread-join w)))))",
    );
    releaser.join().expect("releaser joined");

    assert_eq!(
        result,
        "(1 0 \"Main-Context job refused: host is closed\" 1 61 0 (61 . t))"
    );
    ctx.with_green_runtime(|runtime| {
        assert_eq!(
            runtime.parked.borrow().host_record_count_for_test(),
            0,
            "intercepted refused main-local call must leave zero host records"
        );
    });
}

/// F7 discriminating regression: `Context::register_main_job_result` must
/// refuse attempts to append roots to a LIVE FOREIGN `Published` host record
/// BOTH when no `MainJob` is active on main (Part A) AND when a different
/// `MainJob` is active on main (Part B) — both halves would return `Ok(...)`
/// if the F7 guard were reverted.
#[test]
fn f7_register_main_job_result_refuses_foreign_published_key() {
    use crate::host_effect::contracts::ReadDeadline;
    use crate::host_effect::native_pending::{self, NativePublication};

    let _watchdog = Watchdog::arm("S3b.3 F7 register_main_job_result foreign Published key");

    // Part A (without an active MainJob on main): main enters a modal local
    // wait so worker `w` parks with a live foreign `Published` MainJob record
    // in `pending_services`. Right after main's modal wait returns to main's
    // Lisp (no MainJob active), `register_main_job_result(w_key, &[T])` must
    // refuse (`Err`), leaving `w`'s record intact to complete cleanly.
    {
        let mut ctx = hosted();
        let (host_entered_tx, host_entered_rx) = mpsc::sync_channel::<()>(1);
        let (release_host_tx, release_host_rx) = mpsc::sync_channel::<()>(1);
        let control = ctx.with_green_runtime(|runtime| Arc::clone(&runtime.control));
        ctx.with_green_runtime(|runtime| {
            runtime
                .parked
                .borrow_mut()
                .services
                .install_fixture_driver(move |scope| {
                    let _ = scope.take_arguments().expect("native selection args");
                    let _ = host_entered_tx.send(());
                    let _ = scope.receive_native(release_host_rx);
                    NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::SelectionReply(
                        SelectionHostReply::Clipboard(None),
                    )))
                });
        });
        let releaser = std::thread::spawn(move || {
            host_entered_rx
                .recv()
                .expect("main local host call entered");
            while control.pending_main_job_keys_for_test().is_empty() {
                std::thread::yield_now();
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = release_host_tx.send(());
        });
        let part_a = eval(
            &mut ctx,
            "(let ((w (make-thread (lambda () (main-job-set-flag 81)))))
               (main-job-native-probe)
               (let* ((pending-before (main-job-pending-count))
                      (refused-without-active-job (main-job-try-register-pending-foreign)))
                 (list pending-before refused-without-active-job (thread-join w))))",
        );
        releaser.join().expect("part A releaser joined");
        assert_eq!(part_a, "(1 t (81 . t))");
        ctx.with_green_runtime(|runtime| {
            assert_eq!(
                runtime.parked.borrow().host_record_count_for_test(),
                0,
                "F7 Part A must leave zero host records"
            );
        });
    }

    // Part B (with a different MainJob active on main): worker `wa` enters
    // `PendingNative` with live foreign `Published` key `k_native`; worker
    // `wb` runs an active `MainJob` (`k_job != k_native`) that attempts
    // `register_main_job_result(k_native, &[T])` while `k_native` is still
    // live and `Published`, and must receive `Err`.
    {
        let mut ctx = hosted();
        F7_PROBE_DONE.store(false, Ordering::Release);
        *F7_FOREIGN_KEY.lock().unwrap() = None;
        let (pub_tx, pub_rx) = mpsc::sync_channel(1);
        ctx.with_green_runtime(|runtime| {
            runtime
                .parked
                .borrow_mut()
                .services
                .install_semantic_fixture_driver(Box::new(move |event, route| match event {
                    FixtureSemanticEvent::Start { key, .. } => {
                        *F7_FOREIGN_KEY.lock().unwrap() = Some(key);
                        let (operation, producer) =
                            native_pending::pair(key, ReadDeadline::Unbounded, route);
                        pub_tx.send(producer).expect("send pending producer");
                        NativeAdapterStep::Pending(operation)
                    }
                    FixtureSemanticEvent::Native { outcome, .. } => {
                        NativeAdapterStep::Complete(outcome)
                    }
                    FixtureSemanticEvent::Owner { .. } => unreachable!(),
                }));
        });

        let completer = std::thread::spawn(move || {
            let producer = pub_rx.recv().expect("received pending producer");
            while !F7_PROBE_DONE.load(Ordering::Acquire) {
                std::thread::yield_now();
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(matches!(
                producer.complete(NativeOutcome::Reply(NativeReply::Returned(
                    OwnedNativeData::SelectionReply(SelectionHostReply::Clipboard(None)),
                ))),
                NativePublication::Committed(_)
            ));
        });

        let part_b = eval(
            &mut ctx,
            "(let* ((wa (make-thread (lambda () (main-job-native-probe))))
                    (wb (make-thread (lambda ()
                                       (thread-yield)
                                       (main-job-probe-foreign-key)))))
               (list (thread-join wa) (thread-join wb)))",
        );
        completer.join().expect("part B completer joined");
        *F7_FOREIGN_KEY.lock().unwrap() = None;
        assert_eq!(part_b, "(t t)");
        ctx.with_green_runtime(|runtime| {
            assert_eq!(
                runtime.parked.borrow().host_record_count_for_test(),
                0,
                "F7 Part B must leave zero host records"
            );
        });
    }
}

fn subr_d7_signal_self_and_submit(ctx: &mut Context) -> EvalResult {
    let key = ctx.green_key().expect("worker is seated");
    let me = ctx
        .threads
        .thread_handle(key.id())
        .expect("worker thread handle");
    ctx.threads.signal_thread_for_value(
        me,
        Value::cons(
            Value::symbol("error"),
            Value::list(vec![Value::string("d7-boom")]),
        ),
    );
    ctx.with_green_runtime(|runtime| {
        runtime
            .parked
            .borrow_mut()
            .services
            .interrupt_next_host_call(NativeOutcome::Interrupted(CancelReason::TargetSignal));
    });
    ctx.green_main_job_with(
        MainJobRequest::TestProbe(MainJobTestProbe::SetFlag { tag: 73 }),
        |_reader, reply| match reply {
            MainJobReply::TestProbe(MainJobTestReply::FlagSet { tag, .. }) => {
                Ok(Value::fixnum(*tag as i64))
            }
            _ => unreachable!(),
        },
    )
}

/// D7 regression (TargetSignal half): cancelling a `MainJob` with
/// `CancelReason::TargetSignal` hits `green_main_job_with`'s
/// `CancelReason::TargetSignal` arm and delivers the worker's pending
/// `thread-signal` cleanly on wake without running the job body.
#[test]
fn d7_target_signal_delivers_pending_signal_on_requester() {
    let _watchdog = Watchdog::arm("S3b.3 D7 TargetSignal delivery");
    let mut ctx = hosted();

    let result = eval(
        &mut ctx,
        "(let ((w (make-thread
                   (lambda ()
                     (condition-case err
                         (main-job-d7-signal-self-and-submit)
                       (error (list 'caught (car err) (car (cdr err)))))))))
           (list (thread-join w) neovm--main-job-run-count))",
    );
    assert_eq!(result, "((caught error \"d7-boom\") 0)");
}

/// D7 regression (specbind failure half): if `run_within_main_job_guard`'s
/// `inhibit-quit` specbind fails (e.g. via a throwing variable watcher on
/// `inhibit-quit`), the guard fails closed, clears `active_main_job`, never
/// runs the job body, and settles `HostClosed` to the worker.
#[test]
fn d7_specbind_failure_settles_host_closed_without_running_body() {
    let _watchdog = Watchdog::arm("S3b.3 D7 specbind fail-closed");
    let mut ctx = hosted();

    let result = eval(
        &mut ctx,
        "(let ((watcher (lambda (&rest _) (error \"inhibit-quit-watcher-boom\"))))
           (add-variable-watcher 'inhibit-quit watcher)
           (unwind-protect
               (let ((w (make-thread
                          (lambda ()
                            (condition-case err
                                (main-job-set-flag 74)
                              (error (list 'caught (car err) (car (cdr err)))))))))
                 (list (thread-join w) neovm--main-job-run-count))
             (remove-variable-watcher 'inhibit-quit watcher)))",
    );
    assert_eq!(
        result,
        "((caught error \"Main-Context job refused: host is closed\") 0)"
    );
    assert!(
        !ctx.is_main_job_active(),
        "active_main_job must be cleared when inhibit-quit specbind fails"
    );
}

/// D8 regression: inside an active `MainJob` body under an open parallel era,
/// `ActiveWorldSeat::from_active_green_seat` -> `try_switch_out` -> `try_exit`,
/// `ParkedWorldSeat::park_seated`, `park_world_seat_with_roots`, and
/// `green_yield` ALL return `MainJobActive` / error cleanly without aborting.
#[test]
fn d8_world_seat_try_switch_out_try_exit_and_park_seated_refuse_main_job_active() {
    let _watchdog = Watchdog::arm("S3b.3 D8 WorldSeat refusals inside MainJob");
    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0(
            "main-job-probe-world-seat-refusals",
            subr_main_job_probe_world_seat_refusals,
        )
    ));
    ctx.start_green_threads().expect("green runtime starts");
    ctx.ensure_live_parallel_era()
        .expect("open live parallel era in unhosted session");
    assert!(
        ctx.green_seat()
            .and_then(|seat| seat.baton_ref())
            .is_some_and(TurnRight::is_era),
        "main must hold an active TurnRight::Era Baton"
    );

    assert_eq!(
        eval(
            &mut ctx,
            "(let ((w (make-thread (lambda () (main-job-probe-world-seat-refusals)))))
               (thread-join w))"
        ),
        "(t t t t t)"
    );
}

/// D3 regression: `MainJob`s running inside an open parallel era with a real
/// `RealWait` deferral hand off the era `TurnRight::Era` Baton cleanly and
/// preserve era authority after completion.
#[test]
fn d3_main_job_inside_open_parallel_era() {
    let _watchdog = Watchdog::arm("S3b.3 D3 MainJob inside open parallel era");
    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed1(
            "main-job-record-order",
            subr_main_job_record_order,
            crate::emacs_core::subr::FixedMin1::One,
        )
    ));
    ctx.start_green_threads().expect("green runtime starts");
    ctx.ensure_live_parallel_era()
        .expect("open live parallel era before attaching host");
    ctx.set_display_host(Box::new(NoopDisplayHost));
    assert!(
        ctx.green_seat()
            .and_then(|seat| seat.baton_ref())
            .is_some_and(TurnRight::is_era),
        "main must hold an active TurnRight::Era Baton"
    );
    ctx.eval_str(
        "(progn
           (defvar neovm--main-job-run-count 0)
           (defvar neovm--main-job-order nil))",
    )
    .unwrap();

    assert_eq!(
        eval(
            &mut ctx,
            "(let* ((w1 (make-thread (lambda ()
                                       (main-job-record-order \"era-first\"))))
                    (w2 (make-thread (lambda ()
                                       (thread-yield)
                                       (main-job-record-order \"era-second\")))))
               (list (thread-join w1)
                     (thread-join w2)
                     (nreverse neovm--main-job-order)))"
        ),
        "(t t (\"era-first\" \"era-second\"))"
    );
}

/// D1 RED-first regression (without a second runnable peer): a worker inside
/// its own `Continuing` `NativeHost` owner step that requests a `MainJob` must
/// be refused immediately with a dedicated nested-host-call error (NOT the
/// misleading `"host is closed"` error and NOT nesting/deadlocking) and leave
/// zero leaked host records.
#[test]
fn d1_continuing_worker_requesting_main_job_without_peer_refuses_cleanly() {
    let _watchdog = Watchdog::arm("S3b.3 D1 self-cycle without peer");
    let mut ctx = hosted();

    assert_eq!(
        eval(
            &mut ctx,
            "(progn
               (defvar neovm--d1-result nil)
               (defvar neovm--d1-done nil)
               (let ((w (make-thread (lambda () (main-job-continuing-hold 0 3)))))
                 (list (thread-join w) neovm--d1-result neovm--main-job-run-count)))"
        ),
        "(t \"Main-Context job refused: cannot run inside an active host-call continuation\" 0)"
    );
    ctx.with_green_runtime(|runtime| {
        assert_eq!(
            runtime.parked.borrow().host_record_count_for_test(),
            0,
            "refused nested MainJob must leave zero host records"
        );
    });
}

/// D1 RED-first regression (with a second runnable peer): a worker inside its
/// own `Continuing` `NativeHost` owner step that requests a `MainJob` while a
/// second peer thread is runnable must refuse immediately without parking into
/// a self-cycle (the peer must NOT spin waiting for the deadlocked worker) and
/// leave zero leaked host records.
#[test]
fn d1_continuing_worker_requesting_main_job_with_runnable_peer_refuses_without_deadlock() {
    let _watchdog = Watchdog::arm("S3b.3 D1 self-cycle with runnable peer");
    let mut ctx = hosted();

    assert_eq!(
        eval(
            &mut ctx,
            "(progn
               (defvar neovm--d1-result nil)
               (defvar neovm--d1-done nil)
               (defvar neovm--d1-peer-spins 0)
               (let* ((w (make-thread (lambda () (main-job-continuing-hold 0 3))))
                      (peer (make-thread
                             (lambda ()
                               (let ((i 0))
                                 (while (and (null neovm--d1-done) (< i 200))
                                   (setq i (1+ i))
                                   (thread-yield))
                                 (setq neovm--d1-peer-spins i)
                                 i)))))
                 (list (thread-join w)
                       (thread-join peer)
                       (< neovm--d1-peer-spins 200)
                       neovm--d1-result
                       neovm--main-job-run-count)))"
        ),
        "(t 0 t \"Main-Context job refused: cannot run inside an active host-call continuation\" 0)"
    );
    ctx.with_green_runtime(|runtime| {
        assert_eq!(
            runtime.parked.borrow().host_record_count_for_test(),
            0,
            "refused nested MainJob must leave zero host records"
        );
    });
}

/// N5 / F6 regression: when `green_park_impl`'s `ParkDispatch::ReturnMainJob`
/// re-park fails in `finish_retained_parked_roots`, `abort_main_job_repark!`
/// returns a Lisp error cleanly (never aborting the process), settles the
/// `MainJob` reservation in `Control`, restores `Main` to `Running`, and
/// allows main to join the worker cleanly with zero leaked host records.
#[test]
fn f6_abort_main_job_repark_returns_lisp_error_and_settles_worker() {
    let _watchdog = Watchdog::arm("S3b.3 F6 abort_main_job_repark!");
    let mut ctx = hosted();

    let caught = eval(
        &mut ctx,
        "(progn
           (setq neovm--f6-worker (make-thread (lambda () (main-job-fail-repark))))
           (condition-case err
               (thread-join neovm--f6-worker)
             (error (list 'main-err (car err)))))",
    );
    assert_eq!(caught, "(main-err error)");

    Context::release_pinned_main_repark_reader_for_test();
    ctx.with_green_runtime(|runtime| {
        assert_eq!(
            runtime.control.active_service_count_for_test(),
            0,
            "abort_main_job_repark! must remove MainJob from Control::services"
        );
        assert!(
            runtime.control.main_is_running_for_test(),
            "Main must be restored to OwnerLocation::Running after abort_main_job_repark!"
        );
    });
    assert_eq!(eval(&mut ctx, "(thread-join neovm--f6-worker)"), "t");
    ctx.with_green_runtime(|runtime| {
        assert_eq!(
            runtime.parked.borrow().host_record_count_for_test(),
            0,
            "F6 abort_main_job_repark! must leave zero leaked host records"
        );
    });
}

/// N1 RED-first regression: main is inside an UNFINISHED main-local
/// `Fixture-Pending` `NativeHost` call (`host_resume = Some(HostResume::Actor(local))`,
/// `PendingNative` / `RealWait`). A worker's `MainJob` dispatches inside main's
/// host-call park and hits `abort_main_job_repark!`.
///
/// The abort path MUST cancel the unfinished local host call cleanly:
/// - `host_record_count == 0` (no leaked `Published` host record)
/// - `active_service_count == 0` (no leaked `Control::services` entry)
/// - late `producer.complete(...)` observes `NativePublication::ReceiverClosed`
/// - main's next unrelated park (`(thread-join peer)`) is NOT falsely resumed
///   by `return_from_local_service` and observes `peer`'s real return value.
#[test]
fn n1_abort_main_job_repark_cancels_unfinished_main_local_pending_host_call() {
    use crate::host_effect::contracts::ReadDeadline;
    use crate::host_effect::native_pending::{self, NativePublication};

    let _watchdog = Watchdog::arm("S3b.3 N1 abort unfinished main-local PendingNative host call");
    let mut ctx = hosted();

    let (pub_tx, pub_rx) = mpsc::sync_channel(1);
    ctx.with_green_runtime(|runtime| {
        runtime
            .parked
            .borrow_mut()
            .services
            .install_semantic_fixture_driver(Box::new(move |event, route| match event {
                FixtureSemanticEvent::Start { key, .. } => {
                    let (operation, producer) =
                        native_pending::pair(key, ReadDeadline::Unbounded, route);
                    pub_tx.send(producer).expect("send local pending producer");
                    NativeAdapterStep::Pending(operation)
                }
                FixtureSemanticEvent::Native { outcome, .. } => {
                    NativeAdapterStep::Complete(outcome)
                }
                FixtureSemanticEvent::Owner { .. } => unreachable!(),
            }));
    });

    // Main spawns worker `w` (which submits `main-job-fail-repark`), then main
    // invokes its own `Fixture-Pending` local host call `(main-job-native-probe)`.
    // Pump enters `PendingNative`, releases to `w`, `w` submits `FailRepark`,
    // `choose_native_metadata` dispatches `w`'s MainJob inside main's host-call
    // park (`host_resume = Some(Actor(local))`), and `ReturnMainJob` hits
    // `abort_main_job_repark!`.
    let caught = eval(
        &mut ctx,
        "(progn
           (setq neovm--n1-worker (make-thread (lambda () (main-job-fail-repark))))
           (condition-case err
               (main-job-native-probe)
             (error (list 'main-err (car err)))))",
    );
    assert_eq!(caught, "(main-err error)");

    Context::release_pinned_main_repark_reader_for_test();
    let producer = pub_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("main local host call entered PendingNative");

    // 1. Zero leaked `Control::services` entries and zero leaked `HostRegistry`
    //    records immediately after unwinding out of `green_park_impl`.
    ctx.with_green_runtime(|runtime| {
        assert_eq!(
            runtime.control.active_service_count_for_test(),
            0,
            "N1: unfinished main-local PendingNative service must be removed from Control::services on abort"
        );
        assert!(
            runtime.control.main_is_running_for_test(),
            "N1: Main must be OwnerLocation::Running after abort"
        );
    });
    // Drain the worker first so its own settled MainJob record is retired too.
    assert_eq!(eval(&mut ctx, "(thread-join neovm--n1-worker)"), "t");
    ctx.with_green_runtime(|runtime| {
        assert_eq!(
            runtime.parked.borrow().host_record_count_for_test(),
            0,
            "N1: aborted unfinished main-local host call must not leak a Published HostRegistry record"
        );
    });

    // 2. Late external completion of the cancelled local PendingNative op must
    //    see `ReceiverClosed` (the pump dropped its pending receiver).
    assert!(
        matches!(
            producer.complete(NativeOutcome::Reply(NativeReply::Returned(
                OwnedNativeData::SelectionReply(SelectionHostReply::Clipboard(None)),
            ))),
            NativePublication::ReceiverClosed { .. }
        ),
        "N1: late producer completion for aborted main-local PendingNative op must see ReceiverClosed"
    );

    // 3. Main's next unrelated park (`thread-join` on a yielding peer) must NOT
    //    be spuriously resumed by the pump and must return the peer's value.
    assert_eq!(
        eval(
            &mut ctx,
            "(let ((peer (make-thread (lambda () (thread-yield) (thread-yield) 'peer-ok))))
               (thread-join peer))"
        ),
        "peer-ok"
    );
}

/// N2 RED-first regression: when `retire_parked_roots` fails inside
/// `prepare_parked_root_retirement()` right as main's refused main-local host
/// call (`HostResume::Refused`) is intercepted by a queued `MainJob`, the
/// retirement failure arm MUST still acknowledge and retire the refused
/// main-local host record so `host_record_count_for_test() == 0` (the old
/// `finish_owner_reply` failed early at `prepare_parked_root_retirement()?`
/// before calling `acknowledge`, leaking the `Refused` record).
#[test]
fn n2_retirement_failure_acknowledges_intercepted_refused_main_local_call() {
    let _watchdog =
        Watchdog::arm("S3b.3 N2 retirement failure acknowledges intercepted Refused call");
    let mut ctx = hosted();

    let (host_entered_tx, host_entered_rx) = mpsc::sync_channel::<()>(1);
    let (release_host_tx, release_host_rx) = mpsc::sync_channel::<()>(1);
    let control = ctx.with_green_runtime(|runtime| Arc::clone(&runtime.control));

    ctx.with_green_runtime(|runtime| {
        runtime
            .parked
            .borrow_mut()
            .services
            .install_fixture_driver(move |scope| {
                let _ = scope.take_arguments().expect("native selection args");
                let _ = host_entered_tx.send(());
                let _ = scope.receive_native(release_host_rx);
                NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::SelectionReply(
                    SelectionHostReply::Clipboard(None),
                )))
            });
    });

    let releaser = std::thread::spawn(move || {
        host_entered_rx
            .recv()
            .expect("main local host call entered");
        while control.pending_main_job_keys_for_test().is_empty() {
            std::thread::yield_now();
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = release_host_tx.send(());
    });

    // Main runs modal local wait so `w` parks with its MainJob Reserved. Then
    // main pins `prepare_parked_root_retirement()` and calls `(main-job-set-flag 62)`
    // (refused -> `HostResume::Refused`), which is intercepted by `w`'s queued
    // MainJob and hits `retire_parked_roots` failure in `prepare_parked_root_retirement()`.
    let result = eval(
        &mut ctx,
        "(progn
           (setq neovm--n2-worker
                 (make-thread (lambda ()
                                (condition-case err
                                    (main-job-set-flag 65)
                                  (error (list 'worker-err (car err)))))))
           (main-job-native-probe)
           (let ((pending-before (main-job-pending-count)))
             (main-job-set-pin-retire-preflight t)
             (let ((caught (condition-case err
                               (main-job-set-flag 66)
                             (error (list 'main-err (car err))))))
               (main-job-set-pin-retire-preflight nil)
               (list pending-before caught neovm--main-job-run-count))))",
    );
    releaser.join().expect("releaser joined");

    assert_eq!(result, "(1 (main-err error) 0)");
    ctx.with_green_runtime(|runtime| {
        assert_eq!(
            runtime.control.active_service_count_for_test(),
            0,
            "N2: aborted MainJob must be removed from Control::services"
        );
        assert!(
            runtime.control.main_is_running_for_test(),
            "N2: Main must be OwnerLocation::Running after retirement abort"
        );
        assert!(
            runtime.parked.borrow().has_retained(),
            "N2: blocked-preflight retirement must retain the refused host call's lease until next safe drain"
        );
    });
    assert_eq!(
        eval(&mut ctx, "(thread-join neovm--n2-worker)"),
        "(worker-err error)"
    );
    ctx.with_green_runtime(|runtime| {
        assert_eq!(
            runtime.parked.borrow().host_record_count_for_test(),
            0,
            "N2: intercepted Refused main-local host record must be acknowledged and retired even when prepare_parked_root_retirement() fails"
        );
        assert!(
            !runtime.parked.borrow().has_retained(),
            "N2: retained lease must be drained once main parks cleanly in thread-join"
        );
    });
}

/// F8 regression (cancellable `Reserved` `NativeHost` request): worker `w`'s
/// cancellable `FrameHostRequest::Focus` queues in `ServicePhase::Reserved`
/// while main is inside a `ModalRealWait`. As soon as `ModalRealWait` returns
/// to main's Lisp (with `w` still parked in `Wait::HostRequest`), main calls
/// `(thread-signal w 'error '("cancel-reserved"))` BEFORE yielding/joining.
///
/// Production `green_thread_signal` must suppress the cancellable `Reserved`
/// host call before dispatch via `ServiceRuntime` + `Control::cancel_before_service`:
/// the native Focus callback NEVER runs (`focus_count == 0`), `w` wakes and
/// immediately raises `(error "cancel-reserved")`, and zero services or host
/// records remain.
#[test]
fn f8_thread_signal_suppresses_reserved_cancellable_host_call_before_dispatch() {
    use std::sync::atomic::AtomicUsize;

    let _watchdog =
        Watchdog::arm("S3b.3 F8 thread-signal suppresses cancellable Reserved host call");
    let mut ctx = hosted();

    let (host_entered_tx, host_entered_rx) = mpsc::sync_channel::<()>(1);
    let (release_host_tx, release_host_rx) = mpsc::sync_channel::<()>(1);
    let focus_count = Arc::new(AtomicUsize::new(0));
    ctx.set_display_host(Box::new(CountingDisplayHost {
        focus_count: Arc::clone(&focus_count),
        retire_count: Arc::new(AtomicUsize::new(0)),
        destroy_count: Arc::new(AtomicUsize::new(0)),
    }));
    let control = ctx.with_green_runtime(|runtime| Arc::clone(&runtime.control));

    // One-shot fixture driver holds ONLY main's modal `SelectionRequest`;
    // subsequent frame host requests dispatch through the real `CountingDisplayHost`.
    ctx.with_green_runtime(|runtime| {
        runtime
            .parked
            .borrow_mut()
            .services
            .install_fixture_driver(move |scope| {
                let _ = scope.take_arguments().expect("native selection args");
                let _ = host_entered_tx.send(());
                let _ = scope.receive_native(release_host_rx);
                NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::SelectionReply(
                    SelectionHostReply::Clipboard(None),
                )))
            });
    });

    // Release main's modal wait once `w`'s Focus request is observed Reserved.
    let releaser = std::thread::spawn(move || {
        host_entered_rx
            .recv()
            .expect("main local host call entered ModalRealWait");
        while control.active_service_count_for_test() < 2 {
            std::thread::yield_now();
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = release_host_tx.send(());
    });

    let result = eval(
        &mut ctx,
        "(progn
           (defvar neovm--f8-reserved-caught nil)
           (let ((w (make-thread
                     (lambda ()
                       (setq neovm--f8-reserved-caught
                             (condition-case err
                                 (f8-focus-cancellable 7)
                               (error (list 'caught err))))
                       neovm--f8-reserved-caught))))
             (main-job-native-probe)
             (thread-signal w 'error '(\"cancel-reserved\"))
             ;; Yield once so `w` wakes and consumes its pending signal before
             ;; `thread-join` snapshots `w`'s thread-error slot.
             (thread-yield)
             (let ((joined (thread-join w)))
               (list joined neovm--f8-reserved-caught))))",
    );
    releaser.join().expect("releaser joined");

    assert_eq!(
        focus_count.load(Ordering::Relaxed),
        0,
        "F8: suppressed cancellable Focus request must never execute on main"
    );
    assert_eq!(
        result,
        "((caught (error \"cancel-reserved\")) (caught (error \"cancel-reserved\")))"
    );
    ctx.with_green_runtime(|runtime| {
        assert_eq!(
            runtime.control.active_service_count_for_test(),
            0,
            "F8: suppressed Reserved host call must leave zero Control::services entries"
        );
        assert_eq!(
            runtime.parked.borrow().host_record_count_for_test(),
            0,
            "F8: suppressed Reserved host call must leave zero HostRegistry records"
        );
    });
}

/// B1 + F8 regression (uncancellable `Reserved` `MainJob`): every
/// `MainJobRequest` has `defers_cancellation() == true` (S3b.3 §2.4). When
/// `(thread-signal w ...)` hits `w`'s queued `Reserved` `MainJob`, the signal
/// is HELD rather than suppressing the job: main runs the `MainJob` exactly
/// once (`neovm--main-job-run-count == 1`), settles
/// `CompletedAfterCancellation { TargetSignal }`, `w` receives its reply, and
/// `w` delivers the pending signal at its next yield point.
#[test]
fn f8_thread_signal_defers_reserved_main_job_then_delivers_signal() {
    let _watchdog = Watchdog::arm("S3b.3 B1+F8 thread-signal defers Reserved MainJob");
    let mut ctx = hosted();

    let (host_entered_tx, host_entered_rx) = mpsc::sync_channel::<()>(1);
    let (release_host_tx, release_host_rx) = mpsc::sync_channel::<()>(1);
    let control = ctx.with_green_runtime(|runtime| Arc::clone(&runtime.control));

    ctx.with_green_runtime(|runtime| {
        runtime
            .parked
            .borrow_mut()
            .services
            .install_fixture_driver(move |scope| {
                let _ = scope.take_arguments().expect("native selection args");
                let _ = host_entered_tx.send(());
                let _ = scope.receive_native(release_host_rx);
                NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::SelectionReply(
                    SelectionHostReply::Clipboard(None),
                )))
            });
    });

    // Release main's modal wait once `w`'s MainJob is observed Reserved.
    let releaser = std::thread::spawn(move || {
        host_entered_rx
            .recv()
            .expect("main local host call entered ModalRealWait");
        while control.pending_main_job_keys_for_test().is_empty() {
            std::thread::yield_now();
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = release_host_tx.send(());
    });

    let result = eval(
        &mut ctx,
        "(progn
           (defvar neovm--f8-deferred-mj nil)
           (let ((w (make-thread
                     (lambda ()
                       (let ((reply (main-job-set-flag 71)))
                         (setq neovm--f8-deferred-mj
                               (list reply
                                     (condition-case err
                                         (progn (thread-yield) 'no-signal)
                                       (error (list 'after-yield err))))))
                       neovm--f8-deferred-mj))))
             (main-job-native-probe)
             (let ((pending-before (main-job-pending-count)))
               (thread-signal w 'error '(\"defer-reserved-main-job\"))
               (let ((pending-after (main-job-pending-count))
                     (joined (condition-case err
                                 (thread-join w)
                               (error (list 'join-err err)))))
                 (list pending-before
                       pending-after
                       joined
                       neovm--f8-deferred-mj
                       neovm--main-job-run-count)))))",
    );
    releaser.join().expect("releaser joined");

    assert_eq!(
        result,
        "(1 1 (join-err (error \"defer-reserved-main-job\")) ((71 . t) (after-yield (error \"defer-reserved-main-job\"))) 1)"
    );
    ctx.with_green_runtime(|runtime| {
        assert_eq!(runtime.control.active_service_count_for_test(), 0);
        assert_eq!(runtime.parked.borrow().host_record_count_for_test(), 0);
    });
}

/// F8 RED-first regression (in-flight `PendingNative` `NativeHost` op): while
/// worker `w` is parked in `Wait::HostRequest` on a `PendingNative` op in
/// main's pump, `(thread-signal w 'error '("cancel-pending"))` must forward
/// `CancelReason::TargetSignal` through `ServiceRuntime::cancel` + pump
/// `observe_controls` -> `PendingNativeOperation::request_cancel`, wake `w`,
/// deliver `(error "cancel-pending")`, and leave zero leaked records.
#[test]
fn f8_thread_signal_cancels_in_flight_pending_native_host_call() {
    use crate::host_effect::contracts::ReadDeadline;
    use crate::host_effect::native_outcome::CancelReason;
    use crate::host_effect::native_pending::{
        self, NativeCancellationObservation, NativeCancellationRequest, NativePublication,
    };
    use std::time::Instant;

    let _watchdog = Watchdog::arm("S3b.3 F8 thread-signal cancels in-flight PendingNative");
    let mut ctx = hosted();

    let (pub_tx, pub_rx) = mpsc::sync_channel(1);
    F8_PENDING_STARTED.store(false, Ordering::Release);
    let observed_cancel: Arc<std::sync::Mutex<Option<CancelReason>>> =
        Arc::new(std::sync::Mutex::new(None));
    let observed_cancel_for_thread = Arc::clone(&observed_cancel);

    ctx.with_green_runtime(|runtime| {
        runtime
            .parked
            .borrow_mut()
            .services
            .install_semantic_fixture_driver(Box::new(move |event, route| match event {
                FixtureSemanticEvent::Start { key, .. } => {
                    let (operation, producer) =
                        native_pending::pair(key, ReadDeadline::Unbounded, route);
                    F8_PENDING_STARTED.store(true, Ordering::Release);
                    pub_tx.send(producer).expect("send pending producer");
                    NativeAdapterStep::Pending(operation)
                }
                FixtureSemanticEvent::Native { outcome, .. } => {
                    NativeAdapterStep::Complete(outcome)
                }
                FixtureSemanticEvent::Owner { .. } => unreachable!(),
            }));
    });

    // S4: long deadline so heavy load / TSan cannot spuriously trip the
    // fallback; Watchdog (30s) catches genuine hangs.
    let cancel_driver = std::thread::spawn(move || {
        let producer = pub_rx.recv().expect("received pending producer");
        let deadline = Instant::now() + Duration::from_secs(15);
        let outcome = loop {
            match producer.cancellation() {
                NativeCancellationObservation::Requested(NativeCancellationRequest::Owner(
                    reason,
                )) => {
                    *observed_cancel_for_thread.lock().unwrap() = Some(reason);
                    break NativeOutcome::Interrupted(reason);
                }
                NativeCancellationObservation::Requested(
                    NativeCancellationRequest::DeadlineElapsed,
                ) => {
                    break NativeOutcome::HostClosed;
                }
                NativeCancellationObservation::OwnerClosed => {
                    break NativeOutcome::HostClosed;
                }
                NativeCancellationObservation::NoRequest => {
                    if Instant::now() >= deadline {
                        break NativeOutcome::Reply(NativeReply::Returned(
                            OwnedNativeData::SelectionReply(SelectionHostReply::Clipboard(None)),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        };
        assert!(
            matches!(producer.complete(outcome), NativePublication::Committed(_)),
            "pending producer completion must commit"
        );
    });

    let result = eval(
        &mut ctx,
        "(progn
           (defvar neovm--f8-pending-worker nil)
           (defvar neovm--f8-pending-caught nil)
           (setq neovm--f8-pending-worker
                 (make-thread
                  (lambda ()
                    (setq neovm--f8-pending-caught
                          (condition-case err
                              (main-job-native-probe)
                            (error (list 'caught err))))
                    neovm--f8-pending-caught)))
           (let ((w2 (make-thread
                      (lambda ()
                        (while (null (f8-pending-started-p))
                          (thread-yield))
                        (thread-signal neovm--f8-pending-worker 'error '(\"cancel-pending\"))
                        (condition-case err
                            (thread-join neovm--f8-pending-worker)
                          (error (list 'join-err err)))))))
             (list (thread-join w2) neovm--f8-pending-caught)))",
    );
    cancel_driver.join().expect("cancel driver joined");

    assert_eq!(
        *observed_cancel.lock().unwrap(),
        Some(CancelReason::TargetSignal),
        "F8: PendingNative operation must observe CancelReason::TargetSignal (eval result = {result})"
    );
    assert_eq!(
        result,
        "((join-err (error \"cancel-pending\")) (caught (error \"cancel-pending\")))"
    );
    ctx.with_green_runtime(|runtime| {
        assert_eq!(
            runtime.control.active_service_count_for_test(),
            0,
            "F8: cancelled PendingNative op must leave zero Control::services entries"
        );
        assert_eq!(
            runtime.parked.borrow().host_record_count_for_test(),
            0,
            "F8: cancelled PendingNative op must leave zero HostRegistry records"
        );
    });
}

/// F8 regression guard (already-`Serving` `MainJob`; N1: guard rather than
/// RED-first because `Completed` and `CompletedAfterCancellation { TargetSignal }`
/// are indistinguishable from Lisp): if `(thread-signal w ...)` arrives while
/// main is ALREADY executing `w`'s `MainJob` body, the job is NOT torn down
/// mid-flight — it runs to completion once (`CompletedAfterCancellation`), `w`
/// receives its reply, and `w` delivers the pending signal at its next yield
/// point with zero leaked records.
#[test]
fn f8_thread_signal_during_serving_main_job_completes_job_then_delivers_signal() {
    let _watchdog = Watchdog::arm("S3b.3 F8 thread-signal during Serving MainJob");
    let mut ctx = hosted();

    let result = eval(
        &mut ctx,
        "(progn
           (defvar neovm--f8-target nil)
           (setq neovm--f8-target
                 (make-thread
                  (lambda ()
                    (let ((reply (main-job-signal-during-serving 77)))
                      (list reply
                            (condition-case err
                                (progn (thread-yield) 'no-signal)
                              (error (list 'after-yield err))))))))
           (list (thread-join neovm--f8-target) neovm--main-job-run-count))",
    );

    assert_eq!(
        result,
        "(((77 . t) (after-yield (error \"during-serving\"))) 1)"
    );
    ctx.with_green_runtime(|runtime| {
        assert_eq!(
            runtime.control.active_service_count_for_test(),
            0,
            "F8: in-flight Serving MainJob must leave zero Control::services entries"
        );
        assert_eq!(
            runtime.parked.borrow().host_record_count_for_test(),
            0,
            "F8: in-flight Serving MainJob must leave zero HostRegistry records"
        );
    });
}

/// F8 + B1 regression (pre-drained `session.dispatched` subcase): if request A
/// (cancellable `Focus`) and request B (uncancellable `Destroy`) are published
/// BEFORE request C, an out-of-order `take_turn(C)` pre-drains A and B into
/// `ServiceSession::dispatched` while both remain `ServicePhase::Reserved`:
/// - `cancel_for_target_signal(A, &control)` suppresses cancellable A before
///   dispatch (`SuppressedBeforeDispatch`, `Interrupted(TargetSignal)`).
/// - `cancel_for_target_signal(B, &control)` holds uncancellable B (`InFlight`),
///   so `take_turn(B)` still dispatches B once and completes it as
///   `CompletedAfterCancellation { TargetSignal }`.
#[test]
fn f8_pre_drained_reserved_service_suppressed_cleanly_by_target_signal() {
    use super::scheduling::{NativeTurn, TargetSignalCancel};
    use crate::host_effect::contracts::{FrameHostReply, FrameHostRequest};
    use crate::host_effect::native_outcome::CancelReason;

    let mut ctx = hosted();
    let control = ctx.with_green_runtime(|runtime| Arc::clone(&runtime.control));
    let worker_a = ThreadKey::from_id(41);
    let worker_b = ThreadKey::from_id(42);
    let worker_c = ThreadKey::from_id(43);
    let _rx_a = control.register_worker(worker_a);
    let _rx_b = control.register_worker(worker_b);
    let _rx_c = control.register_worker(worker_c);

    let baton = ctx.green_seat().unwrap().take_owner_step_baton().unwrap();
    let (key_a, key_b, key_c) = ctx.with_green_runtime(|runtime| {
        let mut parked = runtime.parked.borrow_mut();
        for worker in [worker_a, worker_b, worker_c] {
            let prepared = baton.prepare_parked_batch(&ctx.tagged_heap, 0).unwrap();
            // SAFETY: sole Baton holder publishing empty test batches.
            let lease = unsafe { prepared.finalize(&[]) }
                .unwrap()
                .publish_finalized_root_batch()
                .unwrap();
            parked.insert(worker, lease, super::ParkedNativeJitState::OutsideNative);
        }
        // A: cancellable Focus
        let prep_a = unsafe {
            parked
                .hosts()
                .prepare(&baton, &ctx.tagged_heap, worker_a, &[])
        }
        .unwrap();
        let key_a = prep_a.key();
        parked.publish_host(prep_a).unwrap();
        let reg_a = parked.hosts().registration(key_a).unwrap();
        let slice_a = control.reserve_service(reg_a).unwrap();
        parked
            .services
            .publish(
                key_a,
                OwnedNativeData::FrameHostRequest(FrameHostRequest::Focus {
                    target: crate::host_effect::contracts::FrameFocusTarget::TopLevel { frame: 7 },
                    activation: crate::host_effect::contracts::FrameFocusActivation::Activate,
                }),
                slice_a,
            )
            .ok()
            .unwrap();

        // B: uncancellable Destroy (`defers_cancellation() == true`)
        let prep_b = unsafe {
            parked
                .hosts()
                .prepare(&baton, &ctx.tagged_heap, worker_b, &[])
        }
        .unwrap();
        let key_b = prep_b.key();
        parked.publish_host(prep_b).unwrap();
        let reg_b = parked.hosts().registration(key_b).unwrap();
        let slice_b = control.reserve_service(reg_b).unwrap();
        parked
            .services
            .publish(
                key_b,
                OwnedNativeData::FrameHostRequest(FrameHostRequest::Destroy { frame: 7 }),
                slice_b,
            )
            .ok()
            .unwrap();

        // C: later request that forces A and B to be pre-drained into `session.dispatched`.
        let prep_c = unsafe {
            parked
                .hosts()
                .prepare(&baton, &ctx.tagged_heap, worker_c, &[])
        }
        .unwrap();
        let key_c = prep_c.key();
        parked.publish_host(prep_c).unwrap();
        let reg_c = parked.hosts().registration(key_c).unwrap();
        let slice_c = control.reserve_service(reg_c).unwrap();
        parked
            .services
            .publish(
                key_c,
                OwnedNativeData::FrameHostRequest(FrameHostRequest::Focus {
                    target: crate::host_effect::contracts::FrameFocusTarget::TopLevel { frame: 8 },
                    activation: crate::host_effect::contracts::FrameFocusActivation::Activate,
                }),
                slice_c,
            )
            .ok()
            .unwrap();

        // Out-of-order `take_turn(key_c)` pre-drains A and B into `session.dispatched`.
        let turn_c = parked.services.take_turn(key_c).unwrap();
        let (slice_c, ticket_c) = match turn_c {
            NativeTurn::Dispatch { slice, ticket, .. } => (slice, ticket),
            NativeTurn::AlreadySettled { .. } => panic!("key_c must dispatch"),
        };

        // 1. Pre-drained cancellable A -> SuppressedBeforeDispatch.
        let slice_a = match parked.services.cancel_for_target_signal(key_a, &control) {
            TargetSignalCancel::SuppressedBeforeDispatch(slice) => slice,
            TargetSignalCancel::InFlight => {
                panic!("pre-drained cancellable Reserved key_a must be suppressed before dispatch")
            }
            TargetSignalCancel::Ignored => panic!("key_a must not be ignored"),
        };
        let settled_a = parked.hosts().settle(key_a).unwrap();
        control.cancel_before_service(slice_a, settled_a).unwrap();
        let terminal_a = parked.services.take_terminal(key_a).unwrap();
        assert_eq!(
            terminal_a.settlement,
            NativeSettlement::Completed(NativeOutcome::Interrupted(CancelReason::TargetSignal))
        );

        // 2. Pre-drained uncancellable B -> InFlight (NOT suppressed), runs once,
        //    and settles CompletedAfterCancellation { TargetSignal }.
        assert!(
            matches!(
                parked.services.cancel_for_target_signal(key_b, &control),
                TargetSignalCancel::InFlight
            ),
            "B1: pre-drained uncancellable Destroy key_b must NOT be suppressed"
        );
        let turn_b = parked.services.take_turn(key_b).unwrap();
        let (slice_b, ticket_b) = match turn_b {
            NativeTurn::Dispatch { slice, ticket, .. } => (slice, ticket),
            NativeTurn::AlreadySettled { .. } => {
                panic!("B1: uncancellable key_b must still dispatch")
            }
        };
        let done_b = NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::FrameHostReply(
            FrameHostReply::Done,
        )));
        let _ = parked.services.complete(ticket_b, done_b).unwrap();
        let terminal_b = parked.services.take_terminal(key_b).unwrap();
        assert_eq!(
            terminal_b.settlement,
            NativeSettlement::CompletedAfterCancellation {
                outcome: NativeOutcome::Reply(NativeReply::Returned(
                    OwnedNativeData::FrameHostReply(FrameHostReply::Done),
                )),
                cancellation: CancelReason::TargetSignal,
            }
        );
        let settled_b = parked.hosts().settle(key_b).unwrap();
        control.cancel_before_service(slice_b, settled_b).unwrap();

        // Clean up C and dummy leases.
        let _ = parked
            .services
            .complete(ticket_c, NativeOutcome::HostClosed)
            .unwrap();
        let _ = parked.services.take_terminal(key_c).unwrap();
        let settled_c = parked.hosts().settle(key_c).unwrap();
        control.cancel_before_service(slice_c, settled_c).unwrap();

        for worker in [worker_a, worker_b, worker_c] {
            if let Some(lease) = parked.remove(&worker) {
                lease.try_finish().unwrap();
            }
        }
        drop(terminal_a);
        drop(terminal_b);
        (key_a, key_b, key_c)
    });
    ctx.green_seat().unwrap().restore_owner_step_baton(baton);

    assert_ne!(key_a, key_b);
    assert_ne!(key_b, key_c);
    assert_eq!(control.active_service_count_for_test(), 0);
    control.unregister_worker(worker_a);
    control.unregister_worker(worker_b);
    control.unregister_worker(worker_c);
}

/// B1 RED-first regression: `thread-signal` hitting a queued uncancellable
/// native release (`RetireAlpha` followed by `Destroy`, matching
/// `delete_frame_owned`) MUST NOT suppress it. Both `RetireAlpha` and
/// `Destroy` run on main exactly once, settling `CompletedAfterCancellation`,
/// and the worker delivers the pending signal after the release sequence.
#[test]
fn b1_thread_signal_defers_reserved_retire_alpha_and_destroy_then_delivers_signal() {
    use std::sync::atomic::AtomicUsize;

    let _watchdog = Watchdog::arm("S3b.3 B1 thread-signal defers RetireAlpha/Destroy");
    let mut ctx = hosted();

    let (host_entered_tx, host_entered_rx) = mpsc::sync_channel::<()>(1);
    let (release_host_tx, release_host_rx) = mpsc::sync_channel::<()>(1);
    let retire_count = Arc::new(AtomicUsize::new(0));
    let destroy_count = Arc::new(AtomicUsize::new(0));
    ctx.set_display_host(Box::new(CountingDisplayHost {
        focus_count: Arc::new(AtomicUsize::new(0)),
        retire_count: Arc::clone(&retire_count),
        destroy_count: Arc::clone(&destroy_count),
    }));
    let control = ctx.with_green_runtime(|runtime| Arc::clone(&runtime.control));

    // One-shot fixture driver holds ONLY main's modal `SelectionRequest`;
    // `RetireAlpha` and `Destroy` dispatch through the real `CountingDisplayHost`.
    ctx.with_green_runtime(|runtime| {
        runtime
            .parked
            .borrow_mut()
            .services
            .install_fixture_driver(move |scope| {
                let _ = scope.take_arguments().expect("native selection args");
                let _ = host_entered_tx.send(());
                let _ = scope.receive_native(release_host_rx);
                NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::SelectionReply(
                    SelectionHostReply::Clipboard(None),
                )))
            });
    });

    // Release main's modal SelectionRequest once W1's RetireAlpha is queued
    // behind it (`active_service_count >= 2`).
    let releaser = std::thread::spawn(move || {
        host_entered_rx
            .recv()
            .expect("main local host call entered ModalRealWait");
        while control.active_service_count_for_test() < 2 {
            std::thread::yield_now();
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = release_host_tx.send(());
    });

    let result = eval(
        &mut ctx,
        "(progn
           (defvar neovm--b1-worker nil)
           (defvar neovm--b1-result nil)
           (setq neovm--b1-worker
                 (make-thread
                  (lambda ()
                    (setq neovm--b1-result
                          (condition-case err
                              (progn
                                (b1-retire-alpha-and-destroy 7)
                                (list 'released
                                      (condition-case sig
                                          (progn (thread-yield) 'no-signal)
                                        (error (list 'after-yield sig)))))
                            (error (list 'aborted-release err))))
                    neovm--b1-result)))
           (main-job-native-probe)
           (thread-signal neovm--b1-worker 'error '(\"b1-destroy-signal\"))
           (let ((joined (condition-case err
                             (thread-join neovm--b1-worker)
                           (error (list 'join-err err)))))
             (list joined neovm--b1-result)))",
    );
    releaser.join().expect("releaser joined");

    assert_eq!(
        retire_count.load(Ordering::Relaxed),
        1,
        "B1: RetireAlpha must run exactly once even when hit by thread-signal (eval={result})"
    );
    assert_eq!(
        destroy_count.load(Ordering::Relaxed),
        1,
        "B1: Destroy must run exactly once after RetireAlpha (eval={result})"
    );
    assert_eq!(
        result,
        "((join-err (error \"b1-destroy-signal\")) (released (after-yield (error \"b1-destroy-signal\"))))"
    );
    ctx.with_green_runtime(|runtime| {
        assert_eq!(runtime.control.active_service_count_for_test(), 0);
        assert_eq!(runtime.parked.borrow().host_record_count_for_test(), 0);
    });
}

// =============================================================================
// Step 11 Slice 3 (P4): Parallel `MainJobRequest` (`CompletionTarget::Parallel`)
// =============================================================================

static P4_F7_FOREIGN_KEY: std::sync::Mutex<Option<crate::host_effect::contracts::HostRequestKey>> =
    std::sync::Mutex::new(None);

fn subr_p4_probe_foreign_parallel_key(c: &mut Context) -> EvalResult {
    let foreign_key = P4_F7_FOREIGN_KEY
        .lock()
        .unwrap()
        .expect("P4_F7_FOREIGN_KEY initialized");
    c.green_main_job_with(
        MainJobRequest::TestProbe(MainJobTestProbe::ProbeForeignKeyRegistration {
            foreign_key: crate::host_effect::contracts::ProbeForeignKey::new(foreign_key),
        }),
        |_reader, reply| match reply {
            MainJobReply::TestProbe(MainJobTestReply::ForeignKeyRegistrationProbed {
                foreign_refused,
            }) => Ok(Value::bool_val(*foreign_refused)),
            other => panic!("unexpected ProbeForeignKeyRegistration reply: {other:?}"),
        },
    )
}

/// Helper: hosted Green context with a live parallel era open so
/// `neomacs-make-parallel-thread` spawns real hosted parallel owners.
fn hosted_parallel_era() -> Context {
    let mut ctx = hosted();
    ctx.ensure_live_parallel_era()
        .expect("open live parallel era in hosted session");
    ctx
}

/// P4 Condition 4 (`#21549`): verify closed native-only `MainJobRequest` type
/// contract (`NativeMainJob: ClosedNativeMainJob + Send + Clone`) and that
/// production `OpenTty` lowers exclusively to `NativeMainJob`.
#[test]
fn p4_cond4_closed_native_main_job_type_contract() {
    use crate::host_effect::contracts::{ClosedNativeMainJob, MainJobRequest, NativeMainJob};
    fn require_closed<J: ClosedNativeMainJob + Send + Clone>(j: J) -> J {
        j
    }
    let req = MainJobRequest::OpenTty {
        frame_id: 7,
        device: "/dev/pts/p4-cond4".to_owned(),
        terminal_type: "xterm-256color".to_owned(),
    };
    let native = req
        .into_native_or_probe()
        .expect("OpenTty must lower to closed NativeMainJob");
    let checked = require_closed(native);
    assert_eq!(
        checked,
        NativeMainJob::OpenTty {
            frame_id: 7,
            device: "/dev/pts/p4-cond4".to_owned(),
            terminal_type: "xterm-256color".to_owned(),
        }
    );
}

/// P4 parallel twin of S3b.3 Row 4: a hosted parallel owner's `MainJob` drains
/// on Main's restored Context while Main is parked in `(thread-join w)` with
/// zero deadlock and zero leaked `HostRootRecords`.
#[test]
fn p4_row4_parallel_main_job_drains_while_main_joins_requester_without_deadlock() {
    let _watchdog = Watchdog::arm("P4 row 4 parallel thread-join drain");
    let mut ctx = hosted_parallel_era();
    assert_eq!(
        eval(
            &mut ctx,
            "(let ((w (neomacs-make-parallel-thread (lambda () (main-job-set-flag 42)) \"p4-row4\")))
               (list (neomacs-thread-parallel-p w)
                     (thread-join w)
                     neovm--main-job-last-tag
                     neovm--main-job-run-count))"
        ),
        "(t (42 . t) 42 1)"
    );
    ctx.with_green_runtime(|runtime| {
        assert_eq!(runtime.control.active_service_count_for_test(), 0);
        assert!(runtime.control.host_roots_is_empty());
    });
    ctx.green_teardown();
}

/// P4 parallel twin of S3b.3 Row 4b (`#22126` L2): two parallel owners enqueue
/// `MainJob`s in deterministic order via `defer_main_job_until_queued(2)` and
/// both drain strictly FIFO on Main's restored Context.
#[test]
fn p4_row4b_two_parallel_main_jobs_drain_fifo() {
    let _watchdog = Watchdog::arm("P4 row 4b two parallel MainJobs FIFO");
    let mut ctx = hosted_parallel_era();
    ctx.green_control().defer_main_job_until_queued_for_test(2);
    assert_eq!(
        eval(
            &mut ctx,
            "(progn
               (setq p4-4b-w1-queued nil)
               (let ((w1 (neomacs-make-parallel-thread
                          (lambda ()
                            (main-job-record-order \"first\"))
                          \"p4-4b-1\")))
                 ;; Wait until w1's MainJob is genuinely queued in Reserved
                 ;; (defer_main_job_until_queued == 2 keeps it ahead of w2).
                 (while (< (main-job-pending-count) 1) (thread-yield))
                 (let ((w2 (neomacs-make-parallel-thread
                            (lambda ()
                              (main-job-record-order \"second\"))
                            \"p4-4b-2\")))
                   (let ((r1 (thread-join w1))
                         (r2 (thread-join w2)))
                     (list r1 r2 (nreverse neovm--main-job-order))))))"
        ),
        "(t t (\"first\" \"second\"))"
    );
    ctx.with_green_runtime(|runtime| {
        assert_eq!(runtime.control.active_service_count_for_test(), 0);
        assert!(runtime.control.host_roots_is_empty());
    });
    ctx.green_teardown();
}

/// P4 parallel twin of S3b.3 Row 6 / N4 (`#22126` M3): a REAL keyboard `C-g`
/// (`quit_requested.request()` -> `Control::notify_parallel_owners_of_quit`)
/// arriving while Main is parked in `(thread-join w)` (`!main_owns_keyboard_quit`)
/// and a parallel `MainJob` is queued in `Reserved` does NOT cancel the job —
/// it records `deferred_cancellation = TargetQuit`, Main executes the job once,
/// settles `CompletedAfterCancellation`, and the parallel owner observes the
/// reply + `quit-flag = t` and raises `quit` EXACTLY ONCE (with zero duplicate
/// quit on Main).
#[test]
fn p4_row6_quit_while_parallel_main_job_pending_runs_once_and_delivers_quit_after() {
    let _watchdog = Watchdog::arm("P4 row 6 real C-g parallel TargetQuit deferral");
    let mut ctx = hosted_parallel_era();
    let control = ctx.green_control();
    control.defer_main_job_until_queued_for_test(2);
    let control_bg = std::sync::Arc::clone(&control);
    let quit_bg = ctx.quit_requested.clone();
    let sender = std::thread::spawn(move || {
        while control_bg.main_owns_keyboard_quit()
            || control_bg.pending_main_job_keys_for_test().is_empty()
        {
            std::thread::yield_now();
        }
        // Real keyboard C-g through the production QuitRequest -> Control hook.
        quit_bg.request();
        control_bg.release_deferred_main_jobs_for_test();
    });
    assert_eq!(
        eval(
            &mut ctx,
            "(let ((w (neomacs-make-parallel-thread
                       (lambda ()
                         (let ((reply nil) (saw-qf nil))
                           ;; Outside inhibit-quit: deferred TargetQuit must
                           ;; deliver EXACTLY ONE quit signal on the worker as
                           ;; soon as `(let ((inhibit-quit t)) ...)` unwinds.
                           (let ((q1 (condition-case nil
                                         (progn
                                           (let ((inhibit-quit t))
                                             (setq reply (main-job-set-flag 77))
                                             (setq saw-qf quit-flag))
                                           (thread-yield)
                                           'no-q1)
                                       (quit 'quit-1)))
                                 (q2 (condition-case nil
                                         (progn (thread-yield) 'no-q2)
                                       (quit 'quit-2))))
                             (list reply saw-qf q1 q2 quit-flag))))
                       \"p4-row6\")))
               (let ((res (thread-join w))
                     (main-q (condition-case nil
                                 (progn (thread-yield) 'main-no-quit)
                               (quit 'main-got-quit))))
                 (list res main-q quit-flag neovm--main-job-last-tag neovm--main-job-run-count)))"
        ),
        "(((77 . t) t quit-1 no-q2 nil) main-no-quit nil 77 1)"
    );
    sender.join().expect("C-g sender thread joined");
    ctx.with_green_runtime(|runtime| {
        assert_eq!(runtime.control.active_service_count_for_test(), 0);
        assert!(runtime.control.host_roots_is_empty());
    });
    ctx.green_teardown();
}

/// P4 parallel twin of S3b.3 N3 (`#22126` M3): a REAL keyboard `C-g`
/// (`quit_requested.request()` -> `Control::notify_parallel_owners_of_quit`)
/// deferred on a parallel `MainJob` MUST still arm `quit-flag = t` on the
/// parallel owner even when the reply decoder returns `Err(Flow)`, and deliver
/// `quit` exactly once afterward.
#[test]
fn p4_n3_decode_error_preserves_deferred_quit_on_parallel_owner() {
    let _watchdog = Watchdog::arm("P4 N3 real C-g parallel decode-err preserves quit-flag");
    let mut ctx = hosted_parallel_era();
    let control = ctx.green_control();
    control.defer_main_job_until_queued_for_test(2);
    let control_bg = std::sync::Arc::clone(&control);
    let quit_bg = ctx.quit_requested.clone();
    let sender = std::thread::spawn(move || {
        while control_bg.main_owns_keyboard_quit()
            || control_bg.pending_main_job_keys_for_test().is_empty()
        {
            std::thread::yield_now();
        }
        quit_bg.request();
        control_bg.release_deferred_main_jobs_for_test();
    });
    assert_eq!(
        eval(
            &mut ctx,
            "(let ((w (neomacs-make-parallel-thread
                       (lambda ()
                         (let ((caught nil) (saw-qf nil))
                           (let ((q1 (condition-case nil
                                         (progn
                                           (let ((inhibit-quit t))
                                             (setq caught
                                                   (condition-case err
                                                       (main-job-decode-err 55)
                                                     (error (car (cdr err)))))
                                             (setq saw-qf quit-flag))
                                           (thread-yield)
                                           'no-q1)
                                       (quit 'quit-1)))
                                 (q2 (condition-case nil
                                         (progn (thread-yield) 'no-q2)
                                       (quit 'quit-2))))
                             (list caught saw-qf q1 q2 quit-flag))))
                       \"p4-n3\")))
               (let ((res (thread-join w))
                     (main-q (condition-case nil
                                 (progn (thread-yield) 'main-no-quit)
                               (quit 'main-got-quit))))
                 (list res main-q quit-flag neovm--main-job-last-tag neovm--main-job-run-count)))"
        ),
        "((\"decode-boom\" t quit-1 no-q2 nil) main-no-quit nil 55 1)"
    );
    sender.join().expect("C-g sender thread joined");
    ctx.with_green_runtime(|runtime| {
        assert_eq!(runtime.control.active_service_count_for_test(), 0);
        assert!(runtime.control.host_roots_is_empty());
    });
    ctx.green_teardown();
}

/// P4 parallel twin of S3b.3 Row 7 (`#22126` M4): holds the parallel requester
/// between settle and read (`hold_next_parallel_settlement_for_test`), verifies
/// `served_host_calls` advanced AND the record is in `TerminalAwaitingOwner`,
/// runs forced exact GC + heavy allocation churn INSIDE that window (verifying
/// `gcs-done` advances while held), then releases the requester and verifies
/// the rooted value decodes intact through `MainJobResultReader::Parallel`.
#[test]
fn p4_row7_gc_collect_exact_and_churn_between_settle_and_parallel_read_preserves_rooted_value() {
    let _watchdog = Watchdog::arm("P4 row 7 parallel GC_STRESS settle-to-read window");
    let mut ctx = hosted_parallel_era();
    let control = ctx.green_control();
    let served_before =
        ctx.with_green_runtime(|r| r.parked.borrow_mut().services.served_host_calls());
    control.hold_next_parallel_settlement_for_test();

    // Spawn the parallel owner and yield on Main until Main has SERVED and
    // SETTLED the MainJob while the requester remains parked in the
    // `TerminalAwaitingOwner` hold window.
    let _ = eval(
        &mut ctx,
        "(setq p4-r7-w
               (neomacs-make-parallel-thread
                (lambda ()
                  (main-job-alloc-rooted \"p4-gc-rooted-payload-9876543210\"))
                \"p4-row7\"))",
    );
    while !control.has_held_parallel_settlement_awaiting_owner_for_test() {
        let _ = eval(&mut ctx, "(thread-yield)");
    }
    let served_after =
        ctx.with_green_runtime(|r| r.parked.borrow_mut().services.served_host_calls());
    assert!(
        served_after > served_before,
        "M4: Main must have served the parallel MainJob before GC churn (before={served_before}, after={served_after})"
    );
    assert!(
        control.has_held_parallel_settlement_awaiting_owner_for_test(),
        "M4: parallel MainJob record must sit in TerminalAwaitingOwner during GC churn"
    );

    let gc_before = ctx.gc_count;
    let _ = eval(
        &mut ctx,
        "(let ((k 0))
           (while (< k 4)
             (let ((junk nil) (i 0))
               (while (< i 300)
                 (setq junk (cons (make-string 48 ?x) junk) i (1+ i))))
             (garbage-collect)
             (setq k (1+ k))))",
    );
    assert!(
        ctx.gc_count >= gc_before + 4,
        "M4: forced exact GC must have run inside the settle-to-read hold window (before={gc_before}, after={})",
        ctx.gc_count
    );
    assert!(
        control.has_held_parallel_settlement_awaiting_owner_for_test(),
        "M4: requester must still be held in TerminalAwaitingOwner after GC churn"
    );

    // Release the held requester so it resumes, reads through
    // `MainJobResultReader::Parallel`, and retires its `RootBatchLease`s.
    control.release_held_parallel_settlements_for_test();
    let res = eval(&mut ctx, "(thread-join p4-r7-w)");
    assert_eq!(res, "(\"p4-gc-rooted-payload-9876543210\" . 31)");
    ctx.with_green_runtime(|runtime| {
        assert_eq!(runtime.control.active_service_count_for_test(), 0);
        assert!(runtime.control.host_roots_is_empty());
    });
    ctx.green_teardown();
}

/// P4 parallel twin of S3b.3 N1: `Control::close()` with a queued parallel
/// `MainJob` settles `HostClosed` and wakes the parked parallel owner cleanly
/// without running the job body.
#[test]
fn p4_n1_control_close_with_queued_parallel_main_job_settles_without_running_body() {
    let _watchdog = Watchdog::arm("P4 N1 Control::close settles queued parallel MainJob");
    let mut ctx = hosted_parallel_era();
    let control = ctx.green_control();
    let w = ThreadKey::Worker(NonZeroU64::new(9401).unwrap());
    let (wake, _) = control.register_parallel(w);

    let key = {
        let authority = HostOwnerAuthority::from_serial_context(&ctx);
        let (_target, key) = control
            .submit_parallel_host_request(
                &authority,
                w,
                OwnedNativeData::MainJobRequest(MainJobRequest::TestProbe(
                    MainJobTestProbe::SetFlag { tag: 901 },
                )),
                false,
            )
            .expect("submit parallel MainJob");
        key
    };
    assert_eq!(control.active_service_count_for_test(), 1);

    let control_bg = std::sync::Arc::clone(&control);
    let waiter =
        std::thread::spawn(move || control_bg.wait_parallel_host_settlement(w, key, &wake));
    control.close();
    assert!(matches!(
        waiter.join().expect("waiter joined"),
        crate::emacs_core::eval::green::ParallelWaitOutcome::Woken
    ));
    assert_eq!(
        eval(&mut ctx, "neovm--main-job-run-count"),
        "0",
        "closed parallel MainJob body must never run"
    );
    // Clean up host_roots leases on teardown via close_and_drain (no leak).
    let leases = control.close_and_drain_host_roots();
    for lease in leases {
        let _ = crate::emacs_core::eval::green::root_registry::finish(lease);
    }
    control.unregister_parallel(w);
    ctx.green_teardown();
}

/// P4 parallel twin of S3b.3 N2: parallel `MainJob` executes under
/// `inhibit-quit = t` and preserves Main's pending `quit-flag`.
#[test]
fn p4_n2_parallel_main_job_binds_inhibit_quit_and_preserves_main_pending_quit() {
    let _watchdog = Watchdog::arm("P4 N2 parallel MainJob inhibit-quit guard");
    let mut ctx = hosted_parallel_era();
    assert_eq!(
        eval(
            &mut ctx,
            "(let ((w (neomacs-make-parallel-thread
                       (lambda () (main-job-probe-inhibit-quit))
                       \"p4-n2\")))
               (let ((inhibit-quit t))
                 (let ((res (thread-join w)))
                   (let ((main-saw-quit quit-flag))
                     (setq quit-flag nil)
                     (list res main-saw-quit)))))"
        ),
        "((t t t) t)"
    );
    ctx.green_teardown();
}

/// P4 parallel twin of S3b.3 N6: parallel `MainJob` body is refused from
/// parking via `green_yield` or `park_world_seat_with_roots`.
#[test]
fn p4_n6_parallel_main_job_body_refused_from_parking() {
    let _watchdog = Watchdog::arm("P4 N6 parallel MainJob park refusal");
    let mut ctx = hosted_parallel_era();
    assert_eq!(
        eval(
            &mut ctx,
            "(let ((w (neomacs-make-parallel-thread
                       (lambda () (main-job-probe-park-refusal))
                       \"p4-n6\")))
               (thread-join w))"
        ),
        "(t . t)"
    );
    ctx.green_teardown();
}

/// P4 parallel twin of S3b.3 F1: parallel `MainJob` body runs both exact GC
/// and threshold-triggered allocation GC under an open parallel era without
/// aborting or losing live objects on Main or the parallel owner.
#[test]
fn p4_f1_parallel_main_job_runs_gc_under_open_parallel_era() {
    let _watchdog = Watchdog::arm("P4 F1 parallel MainJob GC under open parallel era");
    let mut ctx = hosted_parallel_era();
    assert_eq!(
        eval(
            &mut ctx,
            "(let ((main-live (concat \"p4-main-era-gc-\" (number-to-string 12345))))
               (let ((w (neomacs-make-parallel-thread
                         (lambda ()
                           (let ((par-live (concat \"p4-par-era-gc-\" (number-to-string 67890))))
                             (list (main-job-probe-era-gc) par-live)))
                         \"p4-f1\")))
                 (let ((res (thread-join w)))
                   (list (car res)
                         (equal (car (cdr res)) \"p4-par-era-gc-67890\")
                         (equal main-live \"p4-main-era-gc-12345\")))))"
        ),
        "((t t t) t t)"
    );
    ctx.green_teardown();
}

/// P4 parallel twin of S3b.3 F7 (`#22126` L3, `#22269` L3):
/// 1. `register_main_job_result` refuses a foreign `HostRequestKey` at its
///    first line of defense (`active_main_job != Some(key)` on Main's seat)
///    while that foreign parallel owner's `Published` record is LIVE in
///    `Control::host_roots`, leaving the foreign record intact.
/// 2. Directly calling the parallel `Control::register_parallel_main_job_result`
///    branch on an unknown key (and verifying it returns `Err` + unused lease
///    without perturbing `foreign_key`'s live `Published` record) proves the
///    parallel `HostRootRecords` layer itself also fails closed.
#[test]
fn p4_f7_register_main_job_result_refuses_foreign_parallel_key() {
    let _watchdog = Watchdog::arm("P4 F7 live published foreign parallel key refusal");
    let mut ctx = hosted_parallel_era();
    let control = ctx.green_control();
    let foreign_owner = ThreadKey::Worker(NonZeroU64::new(9407).unwrap());
    let (_wake, _) = control.register_parallel(foreign_owner);
    let foreign_key = {
        let authority = HostOwnerAuthority::from_serial_context(&ctx);
        control.prepare_live_foreign_host_root_for_test(&authority, foreign_owner)
    };
    assert!(
        control.has_published_parallel_host_record(foreign_key),
        "L3: foreign parallel record must be LIVE in Published state before probe"
    );
    *P4_F7_FOREIGN_KEY.lock().unwrap() = Some(foreign_key);
    assert_eq!(
        eval(
            &mut ctx,
            "(let ((w (neomacs-make-parallel-thread
                       (lambda () (p4-probe-foreign-parallel-key))
                       \"p4-f7\")))
               (thread-join w))"
        ),
        "t"
    );
    assert!(
        control.has_published_parallel_host_record(foreign_key),
        "L3: foreign parallel record must remain LIVE and untouched after refused probe"
    );
    // Direct check on the parallel `HostRootRecords` registration layer:
    // attempting to attach a result lease to an unknown key fails closed and
    // returns the unused lease for retirement while leaving `foreign_key` live.
    let unknown_key = HostRequestKey::for_test(NonZeroU64::new(9408).unwrap());
    let (unused_lease, payload) = {
        let baton = ctx
            .owner
            .slab()
            .and_then(|slab| slab.green_seat())
            .and_then(|seat| seat.baton_ref())
            .expect("Main holds Baton");
        // SAFETY: Main holds the unique World Baton; `&[Value::fixnum(1)]` is
        // an immediate value with no GC/handoff across publication.
        unsafe {
            super::prepare_parallel_main_job_result_lease(
                baton,
                &ctx.tagged_heap,
                &[Value::fixnum(1)],
            )
        }
        .expect("prepare test result lease")
    };
    let parallel_err =
        control.register_parallel_main_job_result(unknown_key, unused_lease, payload);
    match parallel_err {
        Err((err, lease)) => {
            assert!(
                matches!(err, super::HostRootError::UnknownRequest),
                "expected UnknownRequest, got {err:?}"
            );
            let _ = crate::emacs_core::eval::green::root_registry::finish(lease);
        }
        Ok(_) => panic!("L3: parallel HostRootRecords must refuse unknown key"),
    }
    assert!(
        control.has_published_parallel_host_record(foreign_key),
        "L3: foreign parallel record must stay live after parallel-branch refusal"
    );
    let crate::emacs_core::eval::green::AbortUnstartedOutcome::Aborted(leases) =
        control.abort_unstarted_parallel_host_request(foreign_owner, foreign_key)
    else {
        panic!("unclaimed foreign host root record must abort cleanly");
    };
    for lease in leases {
        let _ = crate::emacs_core::eval::green::root_registry::finish(lease);
    }
    assert!(control.host_roots_is_empty());
    control.unregister_parallel(foreign_owner);
    ctx.green_teardown();
}

/// P4 parallel twin of S3b.3 F8: `thread-signal` arriving while a parallel
/// `MainJob` is `Serving` on Main does NOT suppress the job — the job completes
/// once on Main, returns its reply to the parallel owner, and the pending
/// signal is delivered at the parallel owner's next yield/wait.
#[test]
fn p4_f8_thread_signal_during_serving_parallel_main_job_completes_then_delivers_signal() {
    let _watchdog = Watchdog::arm("P4 F8 thread-signal during serving parallel MainJob");
    let mut ctx = hosted_parallel_era();
    assert_eq!(
        eval(
            &mut ctx,
            "(progn
               (defvar neovm--f8-target nil)
               (defvar neovm--f8-p4-res nil)
               (setq neovm--f8-target
                     (neomacs-make-parallel-thread
                      (lambda ()
                        (setq neovm--f8-p4-res
                              (let ((reply (main-job-signal-during-serving 88)))
                                (list reply
                                      (condition-case err
                                          (progn (thread-yield) 'no-signal)
                                        (error (list 'caught err)))))))
                      \"p4-f8\"))
               (let ((joined (condition-case err
                                 (thread-join neovm--f8-target)
                               (error (list 'join-err err)))))
                 (list joined neovm--f8-p4-res neovm--main-job-run-count)))"
        ),
        "(((88 . t) (caught (error \"during-serving\"))) ((88 . t) (caught (error \"during-serving\"))) 1)"
    );
    ctx.with_green_runtime(|runtime| {
        assert_eq!(runtime.control.active_service_count_for_test(), 0);
        assert!(runtime.control.host_roots_is_empty());
    });
    ctx.green_teardown();
}

/// P4 Main `Running` + requester-held Lisp mutex `M` deadlock-freedom row
/// (`#21548` + `#21549` Condition 4 + `PVM-ARCHITECTURE` r7 §4.1(3)):
///
/// 1. Part A: Parallel requester holds Lisp mutex `M` and submits a `MainJob`
///    while Main is `Running`. Main observes `others_could_run(Main) == true`,
///    drains the closed native `MainJob` at its next `thread-yield` boundary
///    (zero L1 hold during Main execution, zero wall-clock assert), and the
///    requester finishes and unlocks `M`.
/// 2. Part B: Parallel requester holds Lisp mutex `M` and submits a `MainJob`;
///    Main attempts `(mutex-lock M)` (blocking on the exact mutex held by the
///    requester!). Main parks in `Wait::Mutex(M)`, wakes via `Wake::MainJob`,
///    executes the closed native `MainJob` (which cannot acquire `M`), settles
///    the requester, re-parks in `Wait::Mutex(M)`, the requester unlocks `M`,
///    and Main acquires `M` with zero deadlock.
#[test]
fn p4_main_running_and_requester_held_lisp_mutex_drains_without_deadlock() {
    let _watchdog = Watchdog::arm("P4 Main Running + requester-held Lisp mutex M");
    let mut ctx = hosted_parallel_era();
    // Part A: Main Running -> thread-yield drains parallel MainJob while
    // requester holds Lisp mutex M.
    assert_eq!(
        eval(
            &mut ctx,
            "(progn
               (setq p4-mx-a (make-mutex \"p4-mx-a\")
                     p4-mx-a-locked nil
                     p4-mx-a-done nil)
               (let ((w (neomacs-make-parallel-thread
                         (lambda ()
                           (mutex-lock p4-mx-a)
                           (unwind-protect
                               (progn
                                 (setq p4-mx-a-locked t)
                                 (let ((r (main-job-set-flag 101)))
                                   (setq p4-mx-a-done r)))
                             (mutex-unlock p4-mx-a)))
                         \"p4-mx-a\")))
                 (while (and (null p4-mx-a-locked) (thread-live-p w)) (thread-yield))
                 (while (and (null p4-mx-a-done) (thread-live-p w)) (thread-yield))
                 (list (thread-join w) neovm--main-job-last-tag neovm--main-job-run-count)))"
        ),
        "((101 . t) 101 1)"
    );
    // Part B: Main directly blocks in `(mutex-lock m)` on the EXACT Lisp mutex
    // held by the parallel requester that submits a `MainJob`!
    assert_eq!(
        eval(
            &mut ctx,
            "(progn
               (setq p4-mx-b (make-mutex \"p4-mx-b\")
                     p4-mx-b-locked nil
                     p4-mx-b-job-res nil)
               (let ((w (neomacs-make-parallel-thread
                         (lambda ()
                           (mutex-lock p4-mx-b)
                           (unwind-protect
                               (progn
                                 (setq p4-mx-b-locked t)
                                 (setq p4-mx-b-job-res (main-job-set-flag 202)))
                             (mutex-unlock p4-mx-b)))
                         \"p4-mx-b\")))
                 (while (and (null p4-mx-b-locked) (thread-live-p w)) (thread-yield))
                 ;; Main now blocks on the exact mutex held by `w`!
                 (mutex-lock p4-mx-b)
                 (mutex-unlock p4-mx-b)
                 (list (thread-join w) p4-mx-b-job-res neovm--main-job-last-tag neovm--main-job-run-count)))"
        ),
        "((202 . t) (202 . t) 202 2)"
    );
    ctx.with_green_runtime(|runtime| {
        assert_eq!(runtime.control.active_service_count_for_test(), 0);
        assert!(runtime.control.host_roots_is_empty());
    });
    ctx.green_teardown();
}

/// P4 `#22126` M1 race regression:
/// 1. Forces the exact `Reserved -> Serving` pick followed by a concurrent
///    requester `abort_unstarted_parallel_host_request` for BOTH a parallel
///    `MainJob` and a parallel `NativeHost` request. Verifies `abort_unstarted`
///    returns `AbortUnstartedOutcome::AlreadyClaimed` and leaves `services`,
///    `parallel_host_requests`, and `host_roots` intact so Main runs and settles
///    cleanly on `ServiceTier::Parallel` without EVER falling through to Baton's
///    `take_turn` -> `fatal_service` / `fatal_pump` process abort.
/// 2. Verifies `abandon_claimed_parallel_host_request` cleans up cleanly when a
///    `PreDetach` failure prevents the requester from waiting.
/// 3. Verifies the defensive `ServiceTier::Parallel` + already-taken payload
///    branch in `execute_restored_main_job` never falls through to Baton.
#[test]
fn p4_m1_abort_unstarted_after_main_claim_refuses_and_typed_tier_never_falls_through_to_baton() {
    use crate::emacs_core::eval::green::AbortUnstartedOutcome;
    use crate::emacs_core::eval::green::scheduler::{ServiceKind, ServiceTier};
    use crate::host_effect::contracts::SelectionRequest;

    let _watchdog = Watchdog::arm("P4 M1 Reserved-only abort and typed ServiceTier");
    let mut ctx = hosted_parallel_era();
    let control = ctx.green_control();
    let owner_mj = ThreadKey::Worker(NonZeroU64::new(9501).unwrap());
    let owner_nh = ThreadKey::Worker(NonZeroU64::new(9502).unwrap());
    let (wake_mj, _) = control.register_parallel(owner_mj);
    let (_wake_nh, _) = control.register_parallel(owner_nh);

    // --- Part A: MainJob Reserved -> Serving pick races abort_unstarted ---
    let (target_mj, key_mj) = {
        let authority = HostOwnerAuthority::from_serial_context(&ctx);
        control
            .submit_parallel_host_request(
                &authority,
                owner_mj,
                OwnedNativeData::MainJobRequest(MainJobRequest::TestProbe(
                    MainJobTestProbe::SetFlag { tag: 501 },
                )),
                false,
            )
            .expect("submit parallel MainJob")
    };
    assert_eq!(
        control.pick_reserved_service_for_test(),
        Some((key_mj, ServiceKind::MainJob, ServiceTier::Parallel)),
        "M1: Main pick must move parallel MainJob Reserved -> Serving with ServiceTier::Parallel"
    );
    assert!(
        matches!(
            control.abort_unstarted_parallel_host_request(owner_mj, key_mj),
            AbortUnstartedOutcome::AlreadyClaimed
        ),
        "M1: abort_unstarted MUST refuse once Main has claimed the MainJob"
    );
    assert!(
        control.has_published_parallel_host_record(key_mj),
        "M1: refused abort_unstarted must leave host_roots intact for Main"
    );
    // Main executes the claimed parallel MainJob cleanly on ServiceTier::Parallel.
    let completion = super::execute_restored_main_job(&mut ctx, key_mj, ServiceTier::Parallel);
    assert!(matches!(
        completion,
        super::MainJobCompletion::Parallel(k) if k == key_mj
    ));
    // Release Main's Serving reservation cleanly.
    {
        let baton = ctx
            .green_seat()
            .and_then(|s| s.baton_ref())
            .expect("Main holds Baton");
        control.abort_serving_parallel_main_job(key_mj, baton);
    }
    assert!(matches!(
        control.wait_parallel_host_settlement(owner_mj, key_mj, &wake_mj),
        crate::emacs_core::eval::green::ParallelWaitOutcome::Woken
    ));
    {
        let authority = HostOwnerAuthority::from_serial_context(&ctx);
        let (settlement, leases, _) = control
            .take_parallel_host_settlement_with_results(&authority, target_mj, key_mj)
            .expect("requester receives real MainJob settlement after refused abort");
        assert!(matches!(
            settlement,
            NativeSettlement::Completed(NativeOutcome::Reply(_))
        ));
        for lease in leases {
            let _ = crate::emacs_core::eval::green::root_registry::finish(lease);
        }
    }
    assert_eq!(eval(&mut ctx, "neovm--main-job-last-tag"), "501");

    // --- Part B: NativeHost Reserved -> Serving pick races abort_unstarted + abandon ---
    let (_target_nh, key_nh) = {
        let authority = HostOwnerAuthority::from_serial_context(&ctx);
        control
            .submit_parallel_host_request(
                &authority,
                owner_nh,
                OwnedNativeData::SelectionRequest(SelectionRequest::ClipboardGet),
                false,
            )
            .expect("submit parallel NativeHost")
    };
    assert_eq!(
        control.pick_reserved_service_for_test(),
        Some((key_nh, ServiceKind::NativeHost, ServiceTier::Parallel)),
        "M1: Main pick must move parallel NativeHost Reserved -> Serving with ServiceTier::Parallel"
    );
    assert!(
        matches!(
            control.abort_unstarted_parallel_host_request(owner_nh, key_nh),
            AbortUnstartedOutcome::AlreadyClaimed
        ),
        "M1: abort_unstarted MUST refuse once Main has claimed the NativeHost request"
    );
    // Simulate PreDetach inability to wait: mark abandoned; Main still takes the
    // payload cleanly without aborting and cleans up `host_roots` on completion.
    let immediate_leases = control.abandon_claimed_parallel_host_request(owner_nh, key_nh);
    assert!(immediate_leases.is_empty());
    assert!(
        control.take_parallel_host_request(key_nh).is_some(),
        "M1: abandoned NativeHost payload remains intact for Main's ServiceTier::Parallel path"
    );
    // Complete via defensive ServiceTier::Parallel path when payload is already
    // taken (simulating concurrent close/removal) — MUST NOT fall through to Baton!
    let (_target_def, key_def) = {
        let authority = HostOwnerAuthority::from_serial_context(&ctx);
        control
            .submit_parallel_host_request(
                &authority,
                owner_mj,
                OwnedNativeData::MainJobRequest(MainJobRequest::TestProbe(
                    MainJobTestProbe::SetFlag { tag: 502 },
                )),
                false,
            )
            .expect("submit defensive MainJob")
    };
    // Completing the abandoned NativeHost clears `state.serving` and immediately
    // picks the queued parallel MainJob `key_def` with typed `ServiceTier::Parallel`.
    {
        let (_tx, rx) = std::sync::mpsc::sync_channel(1);
        let baton = ctx
            .green_seat()
            .and_then(|s| s.take_baton())
            .expect("Main holds Baton");
        let ret =
            control.complete_parallel_host_service(key_nh, NativeOutcome::HostClosed, baton, &rx);
        let baton = match ret {
            crate::emacs_core::eval::green::scheduler::ServiceReturn::ResumeMainJob {
                key,
                tier,
                baton,
            } => {
                assert_eq!(key, key_def);
                assert_eq!(tier, ServiceTier::Parallel);
                baton
            }
            other => panic!("unexpected ServiceReturn completing abandoned NativeHost: {other:?}"),
        };
        ctx.green_seat().expect("Main seated").install_baton(baton);
    }
    // Pre-take payload to simulate defensive missing-payload edge on Parallel tier:
    assert!(control.take_parallel_main_job_request(key_def).is_some());
    let completion_def = super::execute_restored_main_job(&mut ctx, key_def, ServiceTier::Parallel);
    assert!(matches!(
        completion_def,
        super::MainJobCompletion::Parallel(k) if k == key_def
    ));
    {
        let baton = ctx
            .green_seat()
            .and_then(|s| s.baton_ref())
            .expect("Main holds Baton");
        control.abort_serving_parallel_main_job(key_def, baton);
    }
    // Clean up key_nh/key_def state on teardown.
    control.close();
    for lease in control.close_and_drain_host_roots() {
        let _ = crate::emacs_core::eval::green::root_registry::finish(lease);
    }
    control.unregister_parallel(owner_mj);
    control.unregister_parallel(owner_nh);
    ctx.green_teardown();
}

/// P4 `#22126` M2 / `#22269` H-A runtime no-Lisp guard falsifiability:
/// entering `run_within_main_job_guard` with `forbid_lisp = true` (as every
/// production `NativeMainJob` does) MUST panic in debug builds if any Lisp
/// evaluation is attempted inside the guard.
///
/// Gated `#[cfg(debug_assertions)]` (matching `scheduler.rs:11802` and the
/// sibling `debug_assert!` guards at the top of `eval_sub`) because the guard
/// stays `debug_assert!`-only in shipping builds to avoid adding a seat/slab
/// pointer-chase check to hot `eval_sub`/`apply`.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "production NativeMainJob must never")]
fn p4_m2_native_main_job_forbid_lisp_guard_panics_on_lisp_eval() {
    let mut ctx = hosted_parallel_era();
    let key = HostRequestKey::for_test(NonZeroU64::new(9599).unwrap());
    let _ = ctx.run_within_main_job_guard(key, true, |ctx| {
        let _ = ctx.eval_str("(+ 1 2)");
    });
}

/// P4 `#22269` L-E regression: a GNU-legal variable watcher installed on
/// `inhibit-quit` runs during `specbind` / `unbind_to` around a production
/// `NativeMainJob` (`forbid_lisp = true`) and MUST NOT trip the no-Lisp guard.
#[test]
fn p4_le_inhibit_quit_variable_watcher_inside_main_job_guard_does_not_trip_forbid_lisp() {
    let mut ctx = hosted_parallel_era();
    assert_eq!(
        eval(
            &mut ctx,
            "(progn
               (setq p4-le-watch-calls 0)
               (add-variable-watcher
                'inhibit-quit
                (lambda (_sym _newval _op _where)
                  (setq p4-le-watch-calls (1+ p4-le-watch-calls))))
               t)"
        ),
        "t"
    );
    let key = HostRequestKey::for_test(NonZeroU64::new(9602).unwrap());
    let out = ctx
        .run_within_main_job_guard(key, true, |ctx| {
            assert!(ctx.is_native_main_job_forbidding_lisp());
            42usize
        })
        .expect("MainJob guard must succeed with inhibit-quit variable watcher");
    assert_eq!(out, 42);
    assert_eq!(
        eval(&mut ctx, "(>= p4-le-watch-calls 2)"),
        "t",
        "L-E: watcher must have fired on both specbind and unbind_to without tripping forbid_lisp"
    );
    ctx.green_teardown();
}

/// P4 `#22269` M-A regression (Scenario B — two parked parallel MainJob
/// requesters, ONE `C-g`): when two parallel owners `w1` and `w2` are BOTH
/// parked on `MainJob`s and a single real `C-g` arrives while Main is parked in
/// `(thread-join w1)`, BOTH receive their normal `MainJob` reply, and across
/// `{w1, w2, Main}` STRICTLY ONE `quit` fires (zero double-quit, matching GNU
/// `keyboard.c:12713-12719` / `eval.c:1875-1895`).
#[test]
fn p4_ma_two_parked_parallel_main_job_owners_one_cg_delivers_exactly_one_quit() {
    let _watchdog = Watchdog::arm("P4 M-A two parked MainJob owners one C-g");
    let mut ctx = hosted_parallel_era();
    let control = ctx.green_control();
    // Hold MainJob dispatch until BOTH w1 and w2 have queued their MainJobs
    // (`defer_main_job_until_queued(3)` keeps both queued until release).
    control.defer_main_job_until_queued_for_test(3);
    let control_bg = std::sync::Arc::clone(&control);
    let quit_bg = ctx.quit_requested.clone();
    let sender = std::thread::spawn(move || {
        while control_bg.main_owns_keyboard_quit()
            || control_bg.pending_main_job_keys_for_test().len() < 2
        {
            std::thread::yield_now();
        }
        // Single real keyboard C-g press while BOTH w1 and w2 are parked.
        quit_bg.request();
        control_bg.release_deferred_main_jobs_for_test();
    });
    assert_eq!(
        eval(
            &mut ctx,
            "(let ((w1 (neomacs-make-parallel-thread
                         (lambda ()
                           (let ((reply nil) (quits 0))
                             (let ((q1 (condition-case nil
                                           (progn
                                             (let ((inhibit-quit t))
                                               (setq reply (main-job-set-flag 101)))
                                             (thread-yield)
                                             'no-quit)
                                         (quit (setq quits (1+ quits)) 'got-quit))))
                               (list reply quits q1 quit-flag))))
                         \"p4-ma-w1\"))
                   (w2 (neomacs-make-parallel-thread
                         (lambda ()
                           (let ((reply nil) (quits 0))
                             (let ((q1 (condition-case nil
                                           (progn
                                             (let ((inhibit-quit t))
                                               (setq reply (main-job-set-flag 102)))
                                             (thread-yield)
                                             'no-quit)
                                         (quit (setq quits (1+ quits)) 'got-quit))))
                               (list reply quits q1 quit-flag))))
                         \"p4-ma-w2\")))
               (let ((r1 (thread-join w1))
                     (r2 (thread-join w2))
                     (main-q (condition-case nil
                                 (progn (thread-yield) 'main-no-quit)
                               (quit 'main-got-quit))))
                 (list (car r1)
                       (car r2)
                       (+ (nth 1 r1) (nth 1 r2))
                       main-q
                       quit-flag
                       neovm--main-job-run-count)))"
        ),
        "((101 . t) (102 . t) 1 main-no-quit nil 2)"
    );
    sender.join().expect("C-g sender joined");
    ctx.with_green_runtime(|runtime| {
        assert_eq!(runtime.control.active_service_count_for_test(), 0);
        assert!(runtime.control.host_roots_is_empty());
    });
    ctx.green_teardown();
}

/// P4 `#22269` M-A regression (Scenario A — one running parallel owner + one
/// parked MainJob owner, ONE `C-g`): parallel owner `A` consumes the single
/// real `C-g` press while parallel owner `B` is parked on a `MainJob`; when
/// `B`'s job subsequently settles `CompletedAfterCancellation { TargetQuit }`,
/// `promote_deferred_target_quit` sees 0 remaining presses and MUST NOT set
/// `quit-flag = t` on `B` (strictly 1 total quit across `{A, B, Main}`).
#[test]
fn p4_ma_running_owner_and_parked_main_job_owner_one_cg_delivers_exactly_one_quit() {
    let _watchdog = Watchdog::arm("P4 M-A running owner + parked MainJob one C-g");
    let mut ctx = hosted_parallel_era();
    let control = ctx.green_control();
    let a_consumed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let a_consumed_bg = std::sync::Arc::clone(&a_consumed);
    ctx.assign("p4-ma-a-ready", Value::NIL);
    ctx.assign("p4-ma-a-quit", Value::NIL);
    // Hold B's MainJob until A has already consumed the single C-g press.
    control.defer_main_job_until_queued_for_test(2);
    let control_bg = std::sync::Arc::clone(&control);
    let quit_bg = ctx.quit_requested.clone();
    let sender = std::thread::spawn(move || {
        while control_bg.main_owns_keyboard_quit()
            || control_bg.pending_main_job_keys_for_test().is_empty()
        {
            std::thread::yield_now();
        }
        // Single real C-g while A is running and B is parked on MainJob.
        quit_bg.request();
        // Wait until A (or another claimant) has consumed the single press
        // (`owned_pending == 0`) BEFORE releasing B's deferred MainJob!
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while quit_bg.observe().pending != 0 && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        a_consumed_bg.store(
            quit_bg.observe().pending == 0,
            std::sync::atomic::Ordering::Release,
        );
        control_bg.release_deferred_main_jobs_for_test();
    });
    assert_eq!(
        eval(
            &mut ctx,
            "(let ((a (neomacs-make-parallel-thread
                        (lambda ()
                          (setq p4-ma-a-ready t)
                          (condition-case nil
                              (let ((i 0))
                                (while (< i 500000)
                                  (setq i (1+ i))
                                  (thread-yield))
                                'a-no-quit)
                            (quit (setq p4-ma-a-quit t) 'a-quit)))
                        \"p4-ma-running-A\")))
               (while (null p4-ma-a-ready) (thread-yield))
               (let ((b (neomacs-make-parallel-thread
                          (lambda ()
                            (let ((reply nil))
                              (let ((q (condition-case nil
                                           (progn
                                             (let ((inhibit-quit t))
                                               (setq reply (main-job-set-flag 202)))
                                             (thread-yield)
                                             'b-no-quit)
                                         (quit 'b-quit))))
                                (list reply q quit-flag))))
                          \"p4-ma-parked-B\")))
                 (let ((rb (thread-join b))
                       (ra (thread-join a))
                       (main-q (condition-case nil
                                   (progn (thread-yield) 'main-no-quit)
                                 (quit 'main-got-quit))))
                   (list ra rb main-q quit-flag neovm--main-job-run-count))))"
        ),
        "(a-quit ((202 . t) b-no-quit nil) main-no-quit nil 1)"
    );
    sender.join().expect("C-g sender joined");
    assert!(
        a_consumed.load(std::sync::atomic::Ordering::Acquire),
        "M-A: running owner A must have consumed the single C-g press before B settled"
    );
    ctx.with_green_runtime(|runtime| {
        assert_eq!(runtime.control.active_service_count_for_test(), 0);
        assert!(runtime.control.host_roots_is_empty());
    });
    ctx.green_teardown();
}

/// Helper: enter top-level `BetweenCommands` and upgrade a hosted context to
/// `ParallelActivationTag::Active` with a live parallel era open.
fn enter_hosted_active_between_commands(
    ctx: &mut Context,
) -> (
    usize,
    crate::emacs_core::eval::parallel_entry::between_commands::CommandLoopBaselineGuard,
) {
    ctx.set_variable("noninteractive", Value::NIL);
    ctx.command_loop_mut().running = true;
    ctx.command_loop_mut().recursive_depth = 1;
    let outer = ctx.specpdl().len();
    let guard = ctx
        .enter_command_loop_baseline_scope(outer, true)
        .expect("specbind baseline")
        .expect("top-level command loop baseline guard");
    ctx.arm_pending_upgrade_for_test();
    ctx.parallel_between_commands_boundary()
        .expect("hosted session upgrades to Active");
    assert!(
        ctx.is_parallel_activation_active_for_test(),
        "hosted BetweenCommands must be Active"
    );
    (outer, guard)
}

/// Step 11 P3 Condition 4 (Row 4a — `MainJob` zero-16ms-stall drain):
/// A parallel owner queues a `MainJob` (`main-job-set-flag 303`) while Main is
/// inside a stack-pinning `ModalRealWait` (`main-job-native-probe`), leaving
/// the `MainJob` `Reserved` in `pending_services` when Main returns to
/// `Running` with `era_ring_waiter_raised_fast() == false`. With a 60 s
/// `quantum_override`, a single `parallel_between_commands_boundary()` must
/// immediately take `BurstYield` (`burst_yields == 1, fairness_releases == 0`)
/// and drain the `MainJob` with zero 16 ms stall.
#[test]
fn p3_between_commands_drains_queued_main_job_without_16ms_stall() {
    let _watchdog = Watchdog::arm("P3 Condition 4 BetweenCommands MainJob drain");
    let mut ctx = hosted();
    let (host_entered_tx, host_entered_rx) = mpsc::sync_channel::<()>(1);
    let (release_host_tx, release_host_rx) = mpsc::sync_channel::<()>(1);
    ctx.with_green_runtime(|runtime| {
        runtime
            .parked
            .borrow_mut()
            .services
            .install_fixture_driver(move |scope| {
                let _ = scope.take_arguments().expect("native selection args");
                let _ = host_entered_tx.send(());
                let _ = scope.receive_native(release_host_rx);
                NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::SelectionReply(
                    SelectionHostReply::Clipboard(None),
                )))
            });
    });

    let (outer, guard) = enter_hosted_active_between_commands(&mut ctx);
    let control = ctx.green_control();
    let control_bg = Arc::clone(&control);
    let releaser = std::thread::spawn(move || {
        host_entered_rx.recv().expect("main entered ModalRealWait");
        // Wait until `p3-mj-worker`'s MainJob is queued in `pending_services`.
        // Note: while Main is inside stack-pinning `ModalRealWait`,
        // `main_job_dispatch_eligible` is false so `has_pending_host_service()`
        // stays false until `ModalRealWait` unwinds and Main returns to Running.
        while control_bg.pending_main_job_keys_for_test().is_empty() {
            std::thread::yield_now();
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = release_host_tx.send(());
    });

    let spawned = eval(
        &mut ctx,
        "(progn
           (setq p3-mj-worker
                 (neomacs-make-parallel-thread
                  (lambda () (main-job-set-flag 303))
                  \"p3-mj-drain\"))
           (main-job-native-probe)
           (neomacs-thread-parallel-p p3-mj-worker))",
    );
    releaser.join().expect("releaser joined");
    assert_eq!(spawned, "t");
    assert!(
        control.has_pending_host_service(),
        "MainJob must remain queued when Main returns from ModalRealWait"
    );
    assert!(
        !control.era_ring_waiter_raised_fast(),
        "owner is parked on HostRequest, not queued on the keeper ring"
    );

    // Huge 60 s quantum: FairnessSlice CANNOT fire; ONLY `has_pending_host_service()`
    // BurstYield can drain the MainJob on this boundary.
    ctx.set_fairness_overrides_for_test(
        Some(Duration::from_secs(60)),
        Some(Duration::from_secs(5)),
    );
    let (burst_before, fairness_before) = ctx
        .between_commands_counters_for_test()
        .expect("active counters");
    let start = std::time::Instant::now();
    ctx.parallel_between_commands_boundary()
        .expect("BetweenCommands drains queued MainJob");
    let elapsed = start.elapsed();
    let (burst_after, fairness_after) = ctx
        .between_commands_counters_for_test()
        .expect("active counters");

    assert_eq!(
        burst_after,
        burst_before + 1,
        "BetweenCommands must take BurstYield when MainJob is pending"
    );
    assert_eq!(
        fairness_after, fairness_before,
        "BetweenCommands must not fall back to FairnessSlice"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "MainJob drain stalled unexpectedly: {elapsed:?}"
    );
    assert!(
        !control.has_pending_host_service(),
        "pending_host_service_fast must clear after drain"
    );
    assert_eq!(
        eval(
            &mut ctx,
            "(list (thread-join p3-mj-worker) neovm--main-job-run-count)"
        ),
        "((303 . t) 1)"
    );

    drop(guard);
    ctx.unbind_to(outer);
    ctx.command_loop_mut().recursive_depth = 0;
    ctx.command_loop_mut().running = false;
    ctx.green_teardown();
}

/// Step 11 P3 Condition 4 (Row 4b — `DisplayHost` hop zero-16ms-stall drain):
/// A `DisplayHost` (`NativeHost::FocusGuiFrame`) request is queued in
/// `pending_services` while Main is `Running` at `BetweenCommands` with
/// `era_ring_waiter_raised_fast() == false` and a 60 s `quantum_override`.
/// A single `parallel_between_commands_boundary()` must immediately take
/// `BurstYield` (`burst_yields == 1, fairness_releases == 0`) and dispatch the
/// `DisplayHost` hop with zero 16 ms stall.
#[test]
fn p3_between_commands_drains_queued_display_host_hop_without_16ms_stall() {
    use std::sync::atomic::AtomicUsize;

    let _watchdog = Watchdog::arm("P3 Condition 4 BetweenCommands DisplayHost drain");
    let mut ctx = hosted();
    let focus_count = Arc::new(AtomicUsize::new(0));
    ctx.set_display_host(Box::new(CountingDisplayHost {
        focus_count: Arc::clone(&focus_count),
        retire_count: Arc::new(AtomicUsize::new(0)),
        destroy_count: Arc::new(AtomicUsize::new(0)),
    }));
    let (outer, guard) = enter_hosted_active_between_commands(&mut ctx);
    let control = ctx.green_control();

    let synthetic_owner = ThreadKey::Worker(NonZeroU64::new(900_001).unwrap());
    let (_owner_wake, _hint) = control.register_parallel(synthetic_owner);
    let (target, key) = {
        let authority = HostOwnerAuthority::from_serial_context(&ctx);
        control
            .submit_parallel_host_request(
                &authority,
                synthetic_owner,
                OwnedNativeData::FrameHostRequest(
                    crate::host_effect::contracts::FrameHostRequest::Focus {
                        target: crate::host_effect::contracts::FrameFocusTarget::TopLevel {
                            frame: 7,
                        },
                        activation: crate::host_effect::contracts::FrameFocusActivation::Activate,
                    },
                ),
                false,
            )
            .expect("submit DisplayHost Focus request")
    };

    assert!(
        control.has_pending_host_service(),
        "DisplayHost hop must raise pending_host_service_fast under lock"
    );
    assert!(
        !control.era_ring_waiter_raised_fast(),
        "no ring waiter raised — only pending_host_service_fast wakes BetweenCommands"
    );

    ctx.set_fairness_overrides_for_test(
        Some(Duration::from_secs(60)),
        Some(Duration::from_secs(5)),
    );
    let (burst_before, fairness_before) = ctx
        .between_commands_counters_for_test()
        .expect("active counters");
    let start = std::time::Instant::now();
    ctx.parallel_between_commands_boundary()
        .expect("BetweenCommands drains queued DisplayHost hop");
    let elapsed = start.elapsed();
    let (burst_after, fairness_after) = ctx
        .between_commands_counters_for_test()
        .expect("active counters");

    assert_eq!(
        burst_after,
        burst_before + 1,
        "BetweenCommands must take BurstYield when DisplayHost hop is pending"
    );
    assert_eq!(
        fairness_after, fairness_before,
        "BetweenCommands must not fall back to FairnessSlice"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "DisplayHost drain stalled unexpectedly: {elapsed:?}"
    );
    assert_eq!(
        focus_count.load(Ordering::Relaxed),
        1,
        "CountingDisplayHost::focus_gui_frame must execute during BetweenCommands drain"
    );
    assert!(
        !control.has_pending_host_service(),
        "pending_host_service_fast must clear after drain"
    );

    {
        let authority = HostOwnerAuthority::from_serial_context(&ctx);
        let (settlement, leases) = control
            .take_parallel_host_settlement(&authority, target, key)
            .expect("DisplayHost settlement ready");
        assert!(leases.is_empty());
        assert!(
            matches!(
                settlement,
                transport::NativeSettlement::Completed(NativeOutcome::Reply(
                    NativeReply::Returned(_)
                ))
            ),
            "unexpected DisplayHost settlement: {settlement:?}"
        );
    }
    control.unregister_parallel(synthetic_owner);

    drop(guard);
    ctx.unbind_to(outer);
    ctx.command_loop_mut().recursive_depth = 0;
    ctx.command_loop_mut().running = false;
    ctx.green_teardown();
}

/// Step 11 P3 Condition 4 (Row 4c — `IdleWindow::BetweenCommands` early break):
/// While Main is inside `green_fairness_slice(5 s)` (`IdleWindow::BetweenCommands`),
/// a live parallel owner submits a `DisplayHost` hop (and in a second pass, a
/// `MainJob`). `submit_parallel_host_request` syncs `pending_host_service_fast`
/// under lock and calls `metadata_changed.notify_all()`, breaking the 5 s
/// fairness slice early and draining the service immediately.
#[test]
fn p3_idle_window_between_commands_breaks_early_when_host_service_arrives() {
    use std::sync::atomic::AtomicUsize;

    let _watchdog = Watchdog::arm("P3 Condition 4 IdleWindow::BetweenCommands early break");
    let mut ctx = hosted();
    let focus_count = Arc::new(AtomicUsize::new(0));
    ctx.set_display_host(Box::new(CountingDisplayHost {
        focus_count: Arc::clone(&focus_count),
        retire_count: Arc::new(AtomicUsize::new(0)),
        destroy_count: Arc::new(AtomicUsize::new(0)),
    }));
    let (outer, guard) = enter_hosted_active_between_commands(&mut ctx);

    // Pass 1: DisplayHost hop arrives during a 5 s FairnessSlice.
    assert_eq!(
        eval(
            &mut ctx,
            "(progn
               (setq p3-iw-focus
                     (neomacs-make-parallel-thread
                      (lambda () (f8-focus-cancellable 7))
                      \"p3-iw-focus\"))
               (neomacs-thread-parallel-p p3-iw-focus))"
        ),
        "t"
    );
    let start1 = std::time::Instant::now();
    ctx.green_fairness_slice(Duration::from_secs(5))
        .expect("IdleWindow breaks early for DisplayHost hop");
    let elapsed1 = start1.elapsed();
    assert!(
        elapsed1 < Duration::from_secs(2),
        "IdleWindow::BetweenCommands must break early on DisplayHost hop, took {elapsed1:?}"
    );
    assert_eq!(eval(&mut ctx, "(thread-join p3-iw-focus)"), "t");
    assert_eq!(focus_count.load(Ordering::Relaxed), 1);

    // Pass 2: MainJob arrives during a 5 s FairnessSlice.
    assert_eq!(
        eval(
            &mut ctx,
            "(progn
               (setq p3-iw-mj
                     (neomacs-make-parallel-thread
                      (lambda () (main-job-set-flag 404))
                      \"p3-iw-mj\"))
               (neomacs-thread-parallel-p p3-iw-mj))"
        ),
        "t"
    );
    let start2 = std::time::Instant::now();
    ctx.green_fairness_slice(Duration::from_secs(5))
        .expect("IdleWindow breaks early for MainJob");
    let elapsed2 = start2.elapsed();
    assert!(
        elapsed2 < Duration::from_secs(2),
        "IdleWindow::BetweenCommands must break early on MainJob, took {elapsed2:?}"
    );
    assert_eq!(
        eval(
            &mut ctx,
            "(list (thread-join p3-iw-mj) neovm--main-job-run-count)"
        ),
        "((404 . t) 1)"
    );

    drop(guard);
    ctx.unbind_to(outer);
    ctx.command_loop_mut().recursive_depth = 0;
    ctx.command_loop_mut().running = false;
    ctx.green_teardown();
}

/// Regression (Census G4 #1 / G3 risk 1): an `'unlet` variable watcher on
/// `inhibit-quit` that signals during `MainJobUnwindGuard::finish` must
/// propagate `Err(flow)` instead of being swallowed by `Drop::drop`.
#[test]
fn main_job_guard_propagates_unlet_watcher_signal_instead_of_swallowing_in_drop() {
    let mut ctx = hosted_parallel_era();
    assert_eq!(
        eval(
            &mut ctx,
            "(progn
               (add-variable-watcher
                'inhibit-quit
                (lambda (_sym _newval op _where)
                  (if (eq op 'unlet)
                      (signal 'error '(\"main-job-unlet-boom\")))))
               t)"
        ),
        "t"
    );
    let depth = ctx.specpdl().len();
    let key = HostRequestKey::for_test(NonZeroU64::new(9701).unwrap());
    let flow = ctx
        .run_within_main_job_guard(key, true, |_ctx| 42usize)
        .expect_err("unlet watcher signal must propagate out of run_within_main_job_guard");
    let sig = flow.as_signal().expect("expected signal flow");
    assert_eq!(sig.symbol, neovm_value::intern::intern("error"));
    assert_eq!(sig.data, vec![Value::string("main-job-unlet-boom")]);
    assert!(!ctx.is_main_job_active());
    assert_eq!(ctx.specpdl().len(), depth);
    assert_eq!(crate::emacs_core::eval::specpdl_guard_drop_leak_count(), 0);
    ctx.green_teardown();
}

/// Regression (Census G4 #1): a Rust panic inside `run_within_main_job_guard`
/// must NOT invoke variable watchers or Lisp in `Drop` — `Drop` retires
/// `specpdl` storage-only and restores `active_main_job`.
#[test]
fn main_job_guard_panic_does_not_run_watcher_in_drop() {
    let mut ctx = hosted_parallel_era();
    assert_eq!(
        eval(
            &mut ctx,
            "(progn
               (setq mj-panic-unlet-calls 0)
               (add-variable-watcher
                'inhibit-quit
                (lambda (_sym _newval op _where)
                  (if (eq op 'unlet)
                      (setq mj-panic-unlet-calls (1+ mj-panic-unlet-calls)))))
               t)"
        ),
        "t"
    );
    let depth = ctx.specpdl().len();
    let key = HostRequestKey::for_test(NonZeroU64::new(9702).unwrap());
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = ctx.run_within_main_job_guard(key, true, |_ctx| -> usize {
            panic!("simulated main-job panic");
        });
    }));
    assert!(caught.is_err());
    assert!(!ctx.is_main_job_active());
    assert_eq!(ctx.specpdl().len(), depth);
    assert_eq!(
        eval(&mut ctx, "mj-panic-unlet-calls"),
        "0",
        "Drop must not run variable watchers during Rust panic unwinding"
    );
    assert_eq!(crate::emacs_core::eval::specpdl_guard_drop_leak_count(), 0);
    ctx.green_teardown();
}

/// Closure-scoped contract (GNU `src/eval.c:1423-1460, 3940-3964`): when the
/// body returns `Err(throw)` or `Err(signal)`, `MainJobUnwindGuard::finish`
/// runs both `unwind-protect` cleanup forms and variable watchers bound inside
/// the scope, preserving the original flow unless a cleanup itself signals (in
/// which case the cleanup signal supersedes the original flow).
#[test]
fn main_job_guard_runs_unwind_protect_and_watcher_on_throw_signal_and_cleanup_precedence() {
    use neovm_value::error::{Flow, signal};

    let mut ctx = hosted_parallel_era();
    assert_eq!(
        eval(
            &mut ctx,
            "(progn
               (defvar mj-scope-var 'outer)
               (setq mj-scope-log nil)
               (setq mj-cleanup-signal nil)
               (fset 'mj-scope-cleanup
                     (lambda ()
                       (setq mj-scope-log (cons 'unwind-protect mj-scope-log))
                       (if mj-cleanup-signal
                           (signal 'error '(\"mj-cleanup-wins\")))))
               (add-variable-watcher
                'mj-scope-var
                (lambda (_sym _newval op _where)
                  (if (eq op 'unlet)
                      (setq mj-scope-log (cons 'watcher-unlet mj-scope-log)))))
               t)"
        ),
        "t"
    );
    let sym = neovm_value::intern::intern("mj-scope-var");
    let key = HostRequestKey::for_test(NonZeroU64::new(9703).unwrap());
    let depth = ctx.specpdl().len();

    // Case 1: Err(throw) runs both unwind-protect and watcher, returning original throw.
    let err_throw = ctx
        .run_within_main_job_guard_result(key, false, |ctx| -> Result<(), Flow> {
            ctx.try_specbind(sym, Value::symbol("inner"))?;
            let forms = Value::list(vec![Value::list(vec![Value::symbol("mj-scope-cleanup")])]);
            let lexenv = ctx.lexenv;
            ctx.push_specpdl_with(|| crate::emacs_core::eval::SpecBinding::UnwindProtect {
                forms,
                lexenv,
                eval_depth: None,
            });
            Err(Flow::throw(Value::symbol("mj-tag"), Value::fixnum(11)))
        })
        .expect_err("throw must propagate");
    let thrown = err_throw.as_throw().expect("expected throw flow");
    assert_eq!(thrown.tag, Value::symbol("mj-tag"));
    assert_eq!(thrown.value, Value::fixnum(11));
    assert_eq!(
        eval(&mut ctx, "(nreverse mj-scope-log)"),
        "(unwind-protect watcher-unlet)"
    );
    assert_eq!(ctx.specpdl().len(), depth);

    // Case 2: Err(signal) runs both unwind-protect and watcher, returning original signal.
    eval(&mut ctx, "(setq mj-scope-log nil)");
    let err_sig = ctx
        .run_within_main_job_guard_result(key, false, |ctx| -> Result<(), Flow> {
            ctx.try_specbind(sym, Value::symbol("inner"))?;
            let forms = Value::list(vec![Value::list(vec![Value::symbol("mj-scope-cleanup")])]);
            let lexenv = ctx.lexenv;
            ctx.push_specpdl_with(|| crate::emacs_core::eval::SpecBinding::UnwindProtect {
                forms,
                lexenv,
                eval_depth: None,
            });
            Err(signal(
                neovm_value::error::LispCondition::Error,
                vec![Value::string("mj-body-sig")],
            ))
        })
        .expect_err("signal must propagate");
    let sig = err_sig.as_signal().expect("expected signal flow");
    assert_eq!(sig.data, vec![Value::string("mj-body-sig")]);
    assert_eq!(
        eval(&mut ctx, "(nreverse mj-scope-log)"),
        "(unwind-protect watcher-unlet)"
    );
    assert_eq!(ctx.specpdl().len(), depth);

    // Case 3: cleanup signaling supersedes both Err(throw) and Err(signal)
    // (GNU src/eval.c:1423-1460, 3940-3964).
    eval(&mut ctx, "(setq mj-scope-log nil mj-cleanup-signal t)");
    for body_flow in [
        Flow::throw(Value::symbol("mj-tag"), Value::fixnum(99)),
        signal(
            neovm_value::error::LispCondition::Error,
            vec![Value::string("mj-body-sig")],
        ),
    ] {
        let mut flow_slot = Some(body_flow);
        eval(&mut ctx, "(setq mj-scope-log nil)");
        let winning = ctx
            .run_within_main_job_guard_result(key, false, |ctx| -> Result<(), Flow> {
                ctx.try_specbind(sym, Value::symbol("inner"))?;
                let forms = Value::list(vec![Value::list(vec![Value::symbol("mj-scope-cleanup")])]);
                let lexenv = ctx.lexenv;
                ctx.push_specpdl_with(|| crate::emacs_core::eval::SpecBinding::UnwindProtect {
                    forms,
                    lexenv,
                    eval_depth: None,
                });
                Err(flow_slot.take().expect("flow"))
            })
            .expect_err("cleanup signal must propagate");
        let sig = winning
            .as_signal()
            .expect("cleanup signal supersedes body flow");
        assert_eq!(sig.data, vec![Value::string("mj-cleanup-wins")]);
        assert_eq!(
            eval(&mut ctx, "(nreverse mj-scope-log)"),
            "(unwind-protect watcher-unlet)"
        );
        assert_eq!(ctx.specpdl().len(), depth);
    }

    assert!(!ctx.is_main_job_active());
    assert_eq!(crate::emacs_core::eval::specpdl_guard_drop_leak_count(), 0);
    ctx.green_teardown();
}
