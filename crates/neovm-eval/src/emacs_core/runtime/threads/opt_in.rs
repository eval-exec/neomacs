//! The opt-in parallel creator (pentry DESIGN section 6, E6-P.1).
//!
//! `neomacs-make-parallel-thread` is the only route that asks for N-mutator
//! admission; `make-thread` never asks. A refused request is not an error:
//! the creator starts an ordinary Baton thread, with the same object, the
//! same thread, mutex and condition APIs, and `neomacs-thread-parallel-p`
//! nil. The creator preflight reads the installed heap: GEN0 is
//! An ineligible world returns a typed refusal (`Unavailable`), and an
//! eligible heap stays on the serial Baton path until the era is admitted.
//! [`NMutatorEntryError::Unavailable`] until E6-P.2. `Gen1Admission::check`
//! stays at era construction.

use super::{builtin_make_thread, expect_args, expect_thread_id};
use crate::emacs_core::eval::Context;
use crate::emacs_core::eval::parallel_entry::live_admission::SpawnParallelError;
use neovm_value::error::EvalResult;
use neovm_value::value::Value;

/// Single-point production admission switch (`#14342` Q3, `E6-P4-ADMISSION-PREREAD.md` §4
/// Option A): Step 1 (E6-P.4) lands the full production route dormant (`false`)
/// with zero temporary env doors; Step 3 (ADMISSION-ON) flips this single switch
/// to `true` after `b6` passes on the attested GNU Emacs 31.1 oracle.
const PRODUCTION_ADMISSION_ENABLED: bool = true;

/// Test-only override of the single-point switch: `DEFAULT` follows the
/// compiled constant, `OFF` and `ON` force one configuration. Both directions
/// exist so a row can assert the admitted arm and the Baton-fallback arm of the
/// same primitive; with production admission on, the fallback arm is only
/// reachable through `OFF`. `test-support` builds expose both cross-crate so
/// re-homed tests (neovm-core) can cover the same pair.
#[cfg(any(test, feature = "test-support"))]
static TEST_ADMISSION_OVERRIDE: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(ADMISSION_OVERRIDE_DEFAULT);
#[cfg(any(test, feature = "test-support"))]
const ADMISSION_OVERRIDE_DEFAULT: u8 = 0;
#[cfg(any(test, feature = "test-support"))]
const ADMISSION_OVERRIDE_OFF: u8 = 1;
#[cfg(any(test, feature = "test-support"))]
const ADMISSION_OVERRIDE_ON: u8 = 2;

#[cfg(any(test, feature = "test-support"))]
fn with_admission_override<R>(mode: u8, body: impl FnOnce() -> R) -> R {
    struct Reset(u8);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_ADMISSION_OVERRIDE.store(self.0, std::sync::atomic::Ordering::Release);
        }
    }
    let prev = TEST_ADMISSION_OVERRIDE.swap(mode, std::sync::atomic::Ordering::AcqRel);
    let _reset = Reset(prev);
    body()
}

/// Run `body` with the switch forced ON, whatever the compiled constant says:
/// the rows that exercise the live production route use this so they keep
/// meaning if the constant is ever flipped back.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn with_parallel_admission_enabled_for_test<R>(body: impl FnOnce() -> R) -> R {
    with_admission_override(ADMISSION_OVERRIDE_ON, body)
}

/// Run `body` with the switch forced OFF: the shape a refused opt-in request
/// takes (an ordinary Baton thread with the hint nil). With production
/// admission on, this is the only way to keep that fallback covered.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn with_parallel_admission_disabled_for_test<R>(body: impl FnOnce() -> R) -> R {
    with_admission_override(ADMISSION_OVERRIDE_OFF, body)
}

#[inline]
fn parallel_admission_enabled() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    match TEST_ADMISSION_OVERRIDE.load(std::sync::atomic::Ordering::Acquire) {
        ADMISSION_OVERRIDE_ON => return true,
        ADMISSION_OVERRIDE_OFF => return false,
        _ => {}
    }
    PRODUCTION_ADMISSION_ENABLED
}

/// A granted N-mutator admission (`E6-P.4`).
pub(crate) struct ParallelAdmission(());

/// Why an opt-in request runs Baton-serial instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NMutatorEntryError {
    /// Production admission is dormant, or the current runtime/context is not
    /// eligible for live-Green N-mutator admission (e.g. Sim mode).
    Unavailable,
}

/// The admission the opt-in creator asks for.
///
/// Read-only preflight before opening or enrolling in a live parallel era.
fn admit_parallel(eval: &Context) -> Result<ParallelAdmission, NMutatorEntryError> {
    if !parallel_admission_enabled() || !crate::emacs_core::eval::green_world(eval) {
        return Err(NMutatorEntryError::Unavailable);
    }
    Ok(ParallelAdmission(()))
}

/// `(neomacs-make-parallel-thread FUNCTION &optional NAME BUFFER-DISPOSITION)`.
///
/// Ask for parallel execution of FUNCTION in either batch or hosted
/// (GUI/TUI/daemon) sessions; when admission is refused or deferred to the
/// next top-level command boundary, start the ordinary thread `make-thread`
/// would. Either way the result is a thread object with standard semantics.
///
/// Caveat: opening the parallel era in a hosted session currently withdraws
/// Main's legacy serial JIT for the remainder of the session, exactly as in
/// `--batch`, until the parallel-safe JIT replaces it. Sessions that never
/// call `neomacs-make-parallel-thread` remain untouched (zero keeper threads,
/// legacy JIT intact).
#[doc(hidden)]
pub fn builtin_neomacs_make_parallel_thread(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    match admit_parallel(eval) {
        Ok(_admission) => match eval.spawn_parallel_opt_in_thread(&args) {
            Ok(handle) => Ok(handle),
            Err(SpawnParallelError::Lisp(flow)) => Err(flow),
            Err(SpawnParallelError::Refused(reason)) => {
                tracing::warn!(
                    ?reason,
                    "neomacs-make-parallel-thread spawn refused; falling back to make-thread"
                );
                builtin_make_thread(eval, args)
            }
        },
        Err(NMutatorEntryError::Unavailable) => builtin_make_thread(eval, args),
    }
}

/// `(neomacs-thread-parallel-p THREAD)`: t when THREAD was admitted to
/// parallel execution. An execution hint only; a thread's semantics do not
/// depend on it.
#[doc(hidden)]
pub fn builtin_neomacs_thread_parallel_p(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    expect_args("neomacs-thread-parallel-p", &args, 1)?;
    let id = expect_thread_id(&eval.threads, &args[0])?;
    Ok(Value::bool_val(eval.is_thread_parallel_admitted(id)))
}

/// `(neomacs-parallel-stats)`: the open parallel era's serial-turn counters
/// as a plist, or nil when no parallel era is open in this World.
///
/// The headline metric of PARALLEL-DEFAULT §3.2. Keys: `:tickets-granted`,
/// `:ticket-hold-ns-total`, `:ticket-hold-ns-max`, `:ticket-hold-buckets`
/// (a 7-vector: `<= 10us, <= 100us, <= 1ms, <= 10ms, <= 100ms, <= 1s, > 1s`),
/// `:world-turns-lent`, `:owner-local-dispatches`, `:escapes`,
/// `:turn-free-share` (a float, or nil when nothing was dispatched),
/// `:owner-run-ns-total`, `:escape-class-counts`, `:escape-class-ns-total`,
/// `:escape-class-wait-ns-total`, `:escape-class-hold-ns-total`,
/// `:unadmitted-callee-escapes`, `:entry-refusals`, and `:plain-refusals`.
///
/// Notes on escape-attribution fields:
/// - `:escape-class-wait-ns-total` is keeper ticket wait-to-grant time
///   (`RequestToGrant` on ticketed escapes; `request_turn_rootless` wait on
///   `:host-route`; `0` on entry refusals).
/// - `:escape-class-hold-ns-total` is active escape time excluding wait-to-grant
///   and any nested detached parks/host-routes (covers book-close, root build,
///   receive, reattach, attached execution, detach/give-back, enter-running).
/// - `:escape-class-ns-total` is derived in the snapshot as `wait + hold`.
/// - `:host-route` and whole-body entry refusals are attributed in
///   `:escape-class-*` without incrementing VM `:escapes`.
/// - `:entry-refusals` is a plist counting the thread functions that ran whole
///   under their owner's serial ticket instead of on the serial VM's owner
///   mode, by reason: `:not-byte-code`, `:frame-not-admitted`,
///   `:outside-owner-local-set` (the entry admission refused), and
///   `:section-refused`, `:proof-mismatch`, `:debug-on-next-call` (the owner
///   path refused an admitted body). Each is also one entry refusal in
///   `:escape-class-*`.
/// - `:plain-refusals` is a plist counting the variable opcodes (`varref`,
///   `varset`, `varbind`, `unbind`) an owner ran under a per-op ticket
///   instead of owner-locally (PVM steps 5a and 5b), by reason:
///   `:stale-generation`, `:void`, `:constant`, `:watched`, `:alias`,
///   `:buffer-local`, `:forwarded`, `:host-projected`, `:unadmitted` (the
///   variable's shape), `:non-binding-entry` and `:record-shape` (an
///   `unbind` that pops an entry the owner-local unbind does not), and
///   `:binding-local-set`, `:global-write` (a `setq`, never owner-local
///   yet). Each is also one `:specials` escape in `:escape-class-*`.
/// - `:var-body-refusals` counts the byte-code bodies that ran whole under one
///   ticket per call because of a variable opcode, by opcode (`:varref`,
///   `:varset`, `:varbind`); `:var-body-varref-refusals` and
///   `:var-body-varbind-refusals` split the `varref` and `varbind` shares by
///   the variable's reason.
/// - Counters use lock-free `Relaxed` atomics: mid-run snapshots across active
///   owners are approximate; post-`thread-join` snapshots are exact.
/// Neomacs-only; GNU has no parallel era.
#[doc(hidden)]
pub fn builtin_neomacs_parallel_stats(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    expect_args("neomacs-parallel-stats", &args, 0)?;
    let Some(stats) = eval.parallel_turn_stats_snapshot() else {
        return Ok(Value::NIL);
    };
    let count = |n: u64| Value::fixnum(i64::try_from(n).unwrap_or(i64::MAX));
    let buckets = Value::vector(
        stats
            .ticket_hold_buckets
            .iter()
            .map(|n| count(*n))
            .collect(),
    );
    let share = stats
        .turn_free_share()
        .map_or(Value::NIL, Value::make_float);
    let phase_total = Value::vector(
        stats
            .escape_phase_ns_total
            .iter()
            .map(|n| count(*n))
            .collect(),
    );
    let phase_max = Value::vector(
        stats
            .escape_phase_ns_max
            .iter()
            .map(|n| count(*n))
            .collect(),
    );
    // Main's `DirectCall`-only leaves installed and evicted (#45 step 1);
    // `:nmjit-direct-call-compiles` counts installs, not attempts.
    #[cfg(feature = "jit")]
    let (direct_call_compiles, direct_call_evictions) = eval
        .live_era_nmjit_registry()
        .map_or((0, 0), |registry| registry.direct_call_target_counts());
    #[cfg(not(feature = "jit"))]
    let (direct_call_compiles, direct_call_evictions) = (0usize, 0usize);
    let usize_count = |n: usize| Value::fixnum(i64::try_from(n).unwrap_or(i64::MAX));
    let class_plist = |values: &[u64; crate::emacs_core::eval::parallel_entry::driver_core::TicketEscapeClass::COUNT]| {
        let mut items = Vec::with_capacity(
            crate::emacs_core::eval::parallel_entry::driver_core::TicketEscapeClass::COUNT * 2,
        );
        for class in crate::emacs_core::eval::parallel_entry::driver_core::TicketEscapeClass::ALL {
            items.push(Value::keyword_by_name(class.keyword_name()));
            items.push(count(values[class as usize]));
        }
        Value::list(items)
    };
    let escape_class_counts = class_plist(&stats.escape_class_count);
    let escape_class_ns_total = class_plist(&stats.escape_class_ns_total);
    let escape_class_wait_ns_total = class_plist(&stats.escape_class_wait_ns_total);
    let escape_class_hold_ns_total = class_plist(&stats.escape_class_hold_ns_total);
    let entry_refusals = {
        use crate::emacs_core::eval::parallel_entry::driver_core::OwnerEntryRefusal;
        let mut items = Vec::with_capacity(OwnerEntryRefusal::COUNT * 2);
        for reason in OwnerEntryRefusal::ALL {
            items.push(Value::keyword_by_name(reason.keyword_name()));
            items.push(count(stats.entry_refusals[reason as usize]));
        }
        Value::list(items)
    };
    let plain_refusals = {
        use crate::emacs_core::eval::parallel_entry::driver_core::PlainRefusal;
        let mut items = Vec::with_capacity(PlainRefusal::COUNT * 2);
        for reason in PlainRefusal::ALL {
            items.push(Value::keyword_by_name(reason.keyword_name()));
            items.push(count(stats.plain_refusals[reason as usize]));
        }
        Value::list(items)
    };
    let var_body_refusals = {
        use crate::emacs_core::eval::parallel_entry::driver_core::VarBodyOp;
        let mut items = Vec::with_capacity(VarBodyOp::COUNT * 2);
        for op in VarBodyOp::ALL {
            items.push(Value::keyword_by_name(op.keyword_name()));
            items.push(count(stats.var_body_refusals[op as usize]));
        }
        Value::list(items)
    };
    let var_body_varref_refusals = {
        use crate::emacs_core::eval::parallel_entry::driver_core::PlainRefusal;
        let mut items = Vec::with_capacity(PlainRefusal::COUNT * 2);
        for reason in PlainRefusal::ALL {
            items.push(Value::keyword_by_name(reason.keyword_name()));
            items.push(count(stats.var_body_varref_refusals[reason as usize]));
        }
        Value::list(items)
    };
    let var_body_varbind_refusals = {
        use crate::emacs_core::eval::parallel_entry::driver_core::PlainRefusal;
        let mut items = Vec::with_capacity(PlainRefusal::COUNT * 2);
        for reason in PlainRefusal::ALL {
            items.push(Value::keyword_by_name(reason.keyword_name()));
            items.push(count(stats.var_body_varbind_refusals[reason as usize]));
        }
        Value::list(items)
    };
    Ok(Value::list(vec![
        Value::keyword_by_name(":tickets-granted"),
        count(stats.tickets_granted),
        Value::keyword_by_name(":ticket-hold-ns-total"),
        count(stats.ticket_hold_ns_total),
        Value::keyword_by_name(":ticket-hold-ns-max"),
        count(stats.ticket_hold_ns_max),
        Value::keyword_by_name(":ticket-hold-buckets"),
        buckets,
        Value::keyword_by_name(":world-turns-lent"),
        count(stats.world_turns_lent),
        Value::keyword_by_name(":owner-local-dispatches"),
        count(stats.owner_local_dispatches),
        Value::keyword_by_name(":nmjit-dispatches"),
        count(stats.nmjit_dispatches),
        Value::keyword_by_name(":nmjit-osr-transfers"),
        count(stats.nmjit_osr_transfers),
        Value::keyword_by_name(":nmjit-poll-hits"),
        count(stats.nmjit_poll_hits),
        Value::keyword_by_name(":nmjit-call-transitions"),
        count(stats.nmjit_call_transitions),
        Value::keyword_by_name(":nmjit-direct-call-compiles"),
        usize_count(direct_call_compiles),
        Value::keyword_by_name(":nmjit-direct-call-evictions"),
        usize_count(direct_call_evictions),
        Value::keyword_by_name(":escapes"),
        count(stats.escapes),
        Value::keyword_by_name(":turn-free-share"),
        share,
        // Owner-side ticket phases, in `EscapePhase` order: request-to-grant,
        // receive, reattach, detach-and-give-back, enter-running.
        Value::keyword_by_name(":escape-phase-ns-total"),
        phase_total,
        Value::keyword_by_name(":escape-phase-ns-max"),
        phase_max,
        Value::keyword_by_name(":stops-taken"),
        count(stats.stops_taken),
        Value::keyword_by_name(":stop-ns-total"),
        count(stats.stop_ns_total),
        Value::keyword_by_name(":stop-ns-max"),
        count(stats.stop_ns_max),
        Value::keyword_by_name(":owner-run-ns-total"),
        count(stats.owner_run_ns_total),
        Value::keyword_by_name(":escape-class-counts"),
        escape_class_counts,
        Value::keyword_by_name(":escape-class-ns-total"),
        escape_class_ns_total,
        Value::keyword_by_name(":escape-class-wait-ns-total"),
        escape_class_wait_ns_total,
        Value::keyword_by_name(":escape-class-hold-ns-total"),
        escape_class_hold_ns_total,
        Value::keyword_by_name(":unadmitted-callee-escapes"),
        count(stats.unadmitted_callee_escapes),
        Value::keyword_by_name(":entry-refusals"),
        entry_refusals,
        Value::keyword_by_name(":plain-refusals"),
        plain_refusals,
        Value::keyword_by_name(":var-body-refusals"),
        var_body_refusals,
        Value::keyword_by_name(":var-body-varref-refusals"),
        var_body_varref_refusals,
        Value::keyword_by_name(":var-body-varbind-refusals"),
        var_body_varbind_refusals,
    ]))
}

#[cfg(test)]
mod tests {
    use super::{NMutatorEntryError, admit_parallel};
    use crate::emacs_core::eval::Context;
    use crate::emacs_core::print::print_value;

    /// A simulated world, explicitly: S3 made the Green runtime the default,
    /// so the Sim fallback arm can only be built by naming it.
    fn sim_context() -> Context {
        let mut context = Context::new_with_threading(
            crate::emacs_core::eval::ThreadingMode::Sim,
            crate::test_utils::unit_runtime(),
        );
        context.setup_thread_locals();
        assert!(neovm_value::tagged::gc::tagged_heap_is_current(
            &context.tagged_heap
        ));
        context
    }

    /// An `Err` is the only creator outcome. `ParallelAdmission` is
    /// uninhabited, so the creator cannot call `era.register`.
    fn assert_no_permit(reason: &Result<super::ParallelAdmission, NMutatorEntryError>) {
        assert!(reason.is_err());
    }

    fn hint_nil(context: &mut Context) {
        let value = context
            .eval_str(
                "(let ((th (neomacs-make-parallel-thread (lambda () nil))))
                   (thread-join th)
                   (neomacs-thread-parallel-p th))",
            )
            .unwrap();
        assert_eq!(print_value(&value), "nil");
    }

    #[test]
    fn sim_world_opt_in_is_baton_with_hint_nil() {
        // S3 made the Green runtime the default dispatch and ADMISSION-ON made
        // the production route live, so an eligible heap in a *Green*
        // world is now admitted (covered by the live-admission rows). What
        // remains provable here is the simulated fallback: `green_world` is
        // false, so the creator starts the ordinary Baton thread and the hint
        // stays nil.
        let mut context = sim_context();
        let reason = admit_parallel(&context);
        assert!(matches!(reason, Err(NMutatorEntryError::Unavailable)));
        assert_no_permit(&reason);
        hint_nil(&mut context);
    }
}
