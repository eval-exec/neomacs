//! S3b.3: main-Context jobs executed on main AFTER owner restoration.
//!
//! Unlike C4b host hops (`frame_host`, `popup_host`, `xwidget_host`), which run
//! before owner restoration with only `&mut dyn DisplayHost`, a `MainJobRequest`
//! wakes main via `Wake::MainJob`, restores main's owner (`&mut Context`) in
//! `green_park_impl`, runs one fixed closed-enum handler, settles the worker,
//! and re-parks main for its original wait without consuming it.
//!
//! ## Step 2 Design Decision (N6): Nesting Inside Main's Own Host Calls
//!
//! A worker's `MainJob` is permitted to run while main has an in-flight
//! main-local `NativeHost` service in any non-stack-pinning phase
//! (`PendingNative`, pump `RealWait`, `Continuing`, `Resuming`). Refusing
//! `MainJob` during main's own `Continuing` owner step would reintroduce F2
//! deadlocks (main's owner step joining a worker requesting a `MainJob`), and
//! refusing during main's own `PendingNative` / pump `RealWait` would starve
//! workers behind slow external host waits (F3).
//!
//! Safety invariants under this policy:
//! - Normal return: `choose_native_metadata`'s `local_native` guard keeps main
//!   in the pump until its local host call completes, and `pick_service`
//!   prioritizes `Pump` before `Resume`.
//! - Abort paths (N1/N2): `abort_pending_owner_resume` cancels and cleans up
//!   any unfinished main-local `HostResume::Actor` (dropping its pending pump
//!   receiver so a late `producer.complete(...)` reports `ReceiverClosed` after
//!   a harmless `wake.notify()` re-check, settling transport + `HostRegistry`,
//!   and removing its `Control::services` entry) and retires/retains `Refused`
//!   records even when `prepare_parked_root_retirement()` is blocked.
//! - Dynamic extent (F9): `run_within_main_job_guard` binds `inhibit-quit = t`
//!   and refuses reentrant parks; every concrete Step 2+ `MainJob` handler must
//!   save/restore any ambient Lisp state it mutates (`current-buffer`,
//!   `match-data`, etc.).

use super::Context;
use crate::host_effect::contracts::HostRequestKey;
pub use crate::host_effect::contracts::{
    ClosedNativeMainJob, MainJobReply, MainJobRequest, NativeMainJob, OpenTtyMainJobOutcome,
    RootedMainJobResult,
};
#[cfg(any(test, feature = "test-support"))]
pub use crate::host_effect::contracts::{MainJobTestProbe, MainJobTestReply};
use neovm_value::display_vocab::FrameId;
use neovm_value::error::Flow;

/// Narrow review-seam capability passed to production `MainJob` handlers
/// (`#21549` Condition 4).
///
/// Confines production [`NativeMainJob`] dispatch inside `main_job.rs` to
/// audited native operations rather than arbitrary `&mut Context` calls.
/// Note: `open_tty` delegates via `lifecycle::open_tty_main_job` (`&mut Context`)
/// to `neovm-display`'s `open_tty_main_job_on_main`, which also invokes a
/// deferred `Box<dyn FnOnce(&mut Context)>` batch-redisplay installer; the
/// zero-Lisp / zero-Lisp-mutex invariant across that crate boundary is enforced
/// by `run_within_main_job_guard`'s `forbid_lisp = true` runtime guard (which
/// debug-asserts zero `eval_sub`/`apply` entry) plus code audit, not purely by
/// the Rust type system.
mod native_capability {
    use super::Context;
    use crate::host_effect::contracts::{
        HostRequestKey, OpenTtyMainJobOutcome, RootedMainJobResult,
    };
    use neovm_value::display_vocab::FrameId;
    use neovm_value::value::Value;

    pub(super) struct NativeMainJobHost<'a> {
        ctx: &'a mut Context,
        key: HostRequestKey,
    }

    impl<'a> NativeMainJobHost<'a> {
        pub(super) fn new(ctx: &'a mut Context, key: HostRequestKey) -> Self {
            Self { ctx, key }
        }

        pub(super) fn open_tty(
            &mut self,
            frame_id: FrameId,
            device: String,
            terminal_type: String,
        ) -> Result<OpenTtyMainJobOutcome, String> {
            super::super::lifecycle::open_tty_main_job(self.ctx, frame_id, device, terminal_type)
        }

        /// Register Value results allocated on Main into the host-call root
        /// slot for this `MainJob`.
        ///
        /// Note: today `OpenTty` returns plain `Send` data only, so the
        /// parallel rooted-result path (`prepare_parallel_main_job_result_lease`,
        /// `register_parallel_main_job_result`, `read_parallel_registered_roots`)
        /// is exercised only through `TestProbe` until a future production
        /// `NativeMainJob` variant returns Lisp `Value`s.
        #[expect(
            dead_code,
            reason = "reserved for future production NativeMainJob variants that return rooted Lisp Values; currently exercised via TestProbe"
        )]
        pub(super) fn register_rooted_result(
            &mut self,
            roots: &[Value],
        ) -> Result<RootedMainJobResult, String> {
            self.ctx.register_main_job_result(self.key, roots)
        }
    }
}

use native_capability::NativeMainJobHost;

const _: fn() = || {
    fn _assert_closed<J: ClosedNativeMainJob>() {}
    _assert_closed::<NativeMainJob>();
};

/// Execute one closed production [`NativeMainJob`] through the audited
/// [`NativeMainJobHost`] review seam (`#21549` Condition 4).
fn perform_native_main_job(host: &mut NativeMainJobHost<'_>, job: NativeMainJob) -> MainJobReply {
    match job {
        NativeMainJob::OpenTty {
            frame_id,
            device,
            terminal_type,
        } => {
            let outcome = host.open_tty(FrameId(frame_id), device, terminal_type);
            MainJobReply::OpenTty(outcome)
        }
    }
}

/// Closed main-side dispatch for [`MainJobRequest`].
///
/// Runs ONLY on main with main's restored `&mut Context` inside
/// `green_park_impl`'s drain point (never inside `receive_owner_turn` or a
/// native `ServiceTurn`), and never re-enters `green_park_impl`.
/// All production variants dispatch strictly through [`perform_native_main_job`]
/// with [`NativeMainJobHost`] (`#21549` Condition 4).
pub(crate) fn perform_main_job(
    ctx: &mut Context,
    key: HostRequestKey,
    request: MainJobRequest,
) -> MainJobReply {
    #[cfg(not(any(test, feature = "test-support")))]
    {
        let mut host = NativeMainJobHost::new(ctx, key);
        perform_native_main_job(&mut host, request.into_native_job())
    }
    #[cfg(any(test, feature = "test-support"))]
    {
        match request.into_native_or_probe() {
            Ok(job) => {
                let mut host = NativeMainJobHost::new(ctx, key);
                perform_native_main_job(&mut host, job)
            }
            Err(probe) => MainJobReply::TestProbe(perform_test_probe(ctx, key, probe)),
        }
    }
}

impl Context {
    /// S3b.3 case 3c: open and install a new TTY host on main's restored
    /// Context from a non-main Green worker. Main allocates the monotonic
    /// terminal ID inside the job and returns it in `OpenTtyMainJobOutcome`.
    #[doc(hidden)]
    pub fn open_tty_via_main_job(
        &mut self,
        frame_id: FrameId,
        device: &str,
        terminal_type: &str,
    ) -> Result<Result<OpenTtyMainJobOutcome, String>, Flow> {
        self.green_main_job_with(
            MainJobRequest::OpenTty {
                frame_id: frame_id.0,
                device: device.to_owned(),
                terminal_type: terminal_type.to_owned(),
            },
            |_reader, reply| match reply {
                MainJobReply::OpenTty(outcome) => Ok(outcome.clone()),
                #[cfg(any(test, feature = "test-support"))]
                MainJobReply::TestProbe(_) => {
                    unreachable!("OpenTty MainJob must reply with MainJobReply::OpenTty")
                }
            },
        )
    }
}

#[cfg(test)]
thread_local! {
    static TEST_ORDER_SINK: std::cell::RefCell<Option<std::sync::Arc<std::sync::Mutex<Vec<String>>>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn install_test_order_sink(sink: Option<std::sync::Arc<std::sync::Mutex<Vec<String>>>>) {
    TEST_ORDER_SINK.with(|cell| {
        *cell.borrow_mut() = sink;
    });
}

#[cfg(any(test, feature = "test-support"))]
fn perform_test_probe(
    ctx: &mut Context,
    key: HostRequestKey,
    probe: MainJobTestProbe,
) -> MainJobTestReply {
    use neovm_value::value::Value;
    match probe {
        MainJobTestProbe::SetFlag { tag } => {
            let on_main_thread = !ctx.is_green_worker_owner();
            ctx.assign("neovm--main-job-last-tag", Value::fixnum(tag as i64));
            let prev = ctx
                .eval_symbol("neovm--main-job-run-count")
                .ok()
                .and_then(|v| v.as_fixnum())
                .unwrap_or(0);
            ctx.assign("neovm--main-job-run-count", Value::fixnum(prev + 1));
            MainJobTestReply::FlagSet {
                tag,
                on_main_thread,
            }
        }
        MainJobTestProbe::RecordOrder { tag } => {
            #[cfg(test)]
            TEST_ORDER_SINK.with(|cell| {
                if let Some(sink) = cell.borrow().as_ref() {
                    sink.lock().unwrap().push(tag.clone());
                }
            });
            let prev = ctx
                .eval_symbol("neovm--main-job-order")
                .unwrap_or(Value::NIL);
            let next = Value::cons(Value::string(tag), prev);
            ctx.assign("neovm--main-job-order", next);
            MainJobTestReply::OrderRecorded
        }
        MainJobTestProbe::AllocateRootedValue { payload } => {
            // Allocate fresh heap objects (LispString + Cons) on main's Context
            // in the shared World heap, register them in the World-owned root
            // slot keyed by `key`, and immediately drop the local Value so only
            // the World host-call root slot keeps it alive across GC churn.
            let len = payload.len() as i64;
            let value = Value::cons(Value::string(payload), Value::fixnum(len));
            let result = ctx
                .register_main_job_result(key, &[value])
                .expect("main job result root registration must succeed on restored main");
            MainJobTestReply::RootedValue { result }
        }
        MainJobTestProbe::ProbeInhibitQuit => {
            let inhibit_quit_t = ctx
                .eval_symbol("inhibit-quit")
                .is_ok_and(|value| value.is_truthy());
            // Arm a pending quit on main's Context and call `maybe_quit()`:
            // under `run_within_main_job_guard`'s `inhibit-quit = t` binding,
            // `maybe_quit()` must return Ok without consuming `quit-flag`, so
            // main observes the quit at its own next QUIT check after the job.
            ctx.overwrite_owned_quit_flag(Value::T);
            let maybe_quit_ok = ctx
                .maybe_quit(&crate::emacs_core::eval::RootedScope::current())
                .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
                .is_ok();
            let quit_flag_still_t = ctx
                .eval_symbol("quit-flag")
                .is_ok_and(|value| value.is_truthy());
            MainJobTestReply::InhibitQuitProbed {
                inhibit_quit_t,
                maybe_quit_ok,
                quit_flag_still_t,
            }
        }
        MainJobTestProbe::ProbeParkRefusal => {
            let green_park_refused = ctx.green_yield().is_err();
            let world_seat_park_refused = matches!(
                ctx.park_world_seat_with_roots(None),
                Err(crate::emacs_core::eval::green::switch::WorldSeatRootError::MainJobActive)
            );
            MainJobTestReply::ParkRefusalProbed {
                green_park_refused,
                world_seat_park_refused,
            }
        }
        MainJobTestProbe::ProbeEraGc => {
            let gcs_done_before = ctx
                .eval_symbol("gcs-done")
                .ok()
                .and_then(|v| v.as_fixnum())
                .unwrap_or(-1);
            let exact_gc_ok = ctx.gc_collect_exact_flow().is_ok();
            let alloc_loop_ok = ctx
                .eval_str(
                    "(let ((gc-cons-threshold 4096) (i 0) (acc nil))
                       (while (< i 4000)
                         (setq acc (cons (make-string 64 ?a) acc)
                               i (1+ i)))
                       t)",
                )
                .is_ok();
            let gcs_done_after = ctx
                .eval_symbol("gcs-done")
                .ok()
                .and_then(|v| v.as_fixnum())
                .unwrap_or(-1);
            MainJobTestReply::EraGcProbed {
                exact_gc_ok,
                alloc_loop_ok,
                gcs_done_before,
                gcs_done_after,
            }
        }
        MainJobTestProbe::ProbeWorldSeatRefusals => {
            let (
                try_switch_out_refused,
                try_exit_refused,
                park_seated_refused,
                park_roots_refused,
                green_park_refused,
            ) = ctx.probe_world_seat_refusals_in_main_job();
            MainJobTestReply::WorldSeatRefusalsProbed {
                try_switch_out_refused,
                try_exit_refused,
                park_seated_refused,
                park_roots_refused,
                green_park_refused,
            }
        }
        MainJobTestProbe::ProbeForeignKeyRegistration { foreign_key } => {
            let foreign_refused = ctx
                .register_main_job_result(foreign_key.into_key(), &[Value::T])
                .is_err();
            MainJobTestReply::ForeignKeyRegistrationProbed { foreign_refused }
        }
        MainJobTestProbe::FailRepark => {
            #[cfg(test)]
            ctx.pin_main_repark_failure_for_test();
            MainJobTestReply::ReparkPinned
        }
        MainJobTestProbe::SignalTargetDuringServing { tag } => {
            let on_main_thread = !ctx.is_green_worker_owner();
            let _ = ctx.eval_str("(thread-signal neovm--f8-target 'error '(\"during-serving\"))");
            let prev = ctx
                .eval_symbol("neovm--main-job-run-count")
                .ok()
                .and_then(|v| v.as_fixnum())
                .unwrap_or(0);
            ctx.assign("neovm--main-job-run-count", Value::fixnum(prev + 1));
            MainJobTestReply::FlagSet {
                tag,
                on_main_thread,
            }
        }
    }
}

// Signature guards:
// 1. Production native jobs dispatch through `&mut NativeMainJobHost<'_>` and
//    the closed `NativeMainJob` enum (compile-time sealing against arbitrary
//    callers; the cross-crate `OpenTty` deferred installer takes `&mut Context`
//    and is audited + debug-guarded by `forbid_lisp`, `#21549` Condition 4).
// 2. Main-side dispatch receives plain request data only (no worker `Value`s).
const _: fn(&mut NativeMainJobHost<'_>, NativeMainJob) -> MainJobReply = perform_native_main_job;
const _: fn(&mut Context, HostRequestKey, MainJobRequest) -> MainJobReply = perform_main_job;

/// Test-only helper for cross-crate (neovm-core) S3b.3 Row 8 timer-ordering
/// tests; never compiled into production binaries.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn run_test_record_order_job(
    ctx: &mut Context,
    tag: String,
) -> Result<(), neovm_value::error::Flow> {
    ctx.green_main_job_with(
        MainJobRequest::TestProbe(MainJobTestProbe::RecordOrder { tag }),
        |_reader, reply| match reply {
            MainJobReply::TestProbe(MainJobTestReply::OrderRecorded) => Ok(()),
            _ => unreachable!("RecordOrder must reply OrderRecorded"),
        },
    )
}

static_assertions::assert_impl_all!(NativeMainJob: ClosedNativeMainJob, Send, Clone);
static_assertions::assert_impl_all!(MainJobRequest: Send, Clone);
static_assertions::assert_impl_all!(MainJobReply: Send);
static_assertions::assert_impl_all!(RootedMainJobResult: Send);
static_assertions::assert_not_impl_any!(RootedMainJobResult: Copy, Clone);
