//! A parallel owner's `PrimitiveArm::Direct` call of a fixed-width subr, on
//! the serial VM's owner mode (bytecode/vm.rs, the owner `Call` arm's
//! `dispatch_builtin_subr_from_stack_args_unchecked`).
//!
//! GNU 31.1 eval.c:2640-2693 and `funcall_subr` (eval.c:3254-3311)
//! distinguish the original argument count from the fixed physical slot
//! span: a subr with a fixed maximum sees its missing optionals as nil, and
//! a MANY subr sees exactly the supplied arguments. The probe replaces the
//! catalog-admitted scalar `null` with another scalar body (no production
//! admission or convention is added), and the owner calls it through a
//! byte-code thread function. The call must stay owner-local: one run of the
//! native body, no call escape, no ticket for it.
//!
//! These rows ran the same probe through the deleted VmExec engine's
//! `OwnerCode::call_primitive` adapter.

use crate::emacs_core::eval::{Context, ThreadingMode};
use crate::emacs_core::print::print_value;
use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};
use neovm_value::error::EvalResult;
use neovm_value::value::Value;
use std::sync::atomic::{AtomicUsize, Ordering};

static PROBE_HITS: AtomicUsize = AtomicUsize::new(0);

fn signature(args: &[Value]) -> Value {
    PROBE_HITS.fetch_add(1, Ordering::Relaxed);
    let mut encoded = args.len() as i64;
    for arg in args {
        encoded = encoded * 16
            + if arg.is_nil() {
                0
            } else {
                arg.as_fixnum().unwrap()
            };
    }
    Value::fixnum(encoded)
}

fn slice_probe(_ctx: &mut Context, args: &[Value]) -> EvalResult {
    Ok(signature(args))
}

fn vec_probe(_ctx: &mut Context, args: Vec<Value>) -> EvalResult {
    Ok(signature(&args))
}

/// A Green context whose probes are registered first: a Green runtime
/// captures the subr tables when it starts, and a subr registered after that
/// would be invisible to its owners (`debug_assert_native_tables_open`).
fn green_context(probes: impl IntoIterator<Item = SubrSpec>) -> Context {
    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    for probe in probes {
        ctx.register_subr(probe);
    }
    ctx.setup_thread_locals();
    ctx.start_green_threads()
        .expect("start Green threads on Main");
    ctx
}

fn eval_printed(ctx: &mut Context, src: &str) -> String {
    let val = ctx
        .eval_str(src)
        .unwrap_or_else(|err| panic!("eval failed for `{src}`: {err:?}"));
    print_value(&val).into_lisp_text()
}

/// Run `(null SUPPLIED...)` on a parallel owner, with `null` replaced by a
/// probe of arity `(1 . MAXIMUM)`. With HOLD_SUBR_ACROSS_FSET the call's
/// designator is the probe subr itself, taken before `null` is rebound to a
/// one-argument probe: the held subr's width must decide the padding.
/// Returns the printed `(VALUE PARALLEL-P)`.
fn run_owner_route(
    function: NativeFn,
    maximum: Option<u16>,
    supplied: &[&str],
    hold_subr_across_fset: bool,
) -> String {
    let mut probes = vec![SubrSpec::new("null", function, SubrArity::new(1, maximum))];
    if hold_subr_across_fset {
        probes.push(SubrSpec::new(
            "identity",
            NativeFn::ContextSlice(slice_probe),
            SubrArity::new(1, Some(1)),
        ));
    }
    let mut ctx = green_context(probes);
    let designator = if hold_subr_across_fset {
        assert_eq!(
            eval_printed(&mut ctx, "(setq fw-held (symbol-function 'null)) t"),
            "t"
        );
        assert_eq!(
            eval_printed(
                &mut ctx,
                "(progn (fset 'null (symbol-function 'identity))
                        (if (eq (symbol-function 'null) fw-held) 'same 'rebound))"
            ),
            "rebound"
        );
        "fw-held"
    } else {
        "'null"
    };
    let n = supplied.len();
    // Constant 0 .. Constant n, Call n, Return.
    let bytes = (0..=n)
        .map(|k| (192 + k).to_string())
        .chain([(32 + n).to_string(), "135".to_string()])
        .collect::<Vec<_>>()
        .join(" ");
    let form = format!(
        "(let ((th (neomacs-make-parallel-thread
                    (make-byte-code 0 (unibyte-string {bytes}) (vector {designator} {args}) {depth})
                    \"fixed-width\")))
           (list (thread-join th) (neomacs-thread-parallel-p th)))",
        args = supplied.join(" "),
        depth = n + 1,
    );
    ctx.ensure_live_parallel_era().unwrap();
    let stats_before = ctx.parallel_turn_stats_snapshot().expect("an open era");
    let runs_before = super::owner_local::serial_owner_runs_for_test();
    let _ = super::owner_local::take_call_escapes_for_test();
    PROBE_HITS.store(0, Ordering::Relaxed);
    let out = eval_printed(&mut ctx, &form);
    assert_eq!(
        PROBE_HITS.load(Ordering::Relaxed),
        1,
        "the real native body must run once"
    );
    assert_eq!(
        super::owner_local::serial_owner_runs_for_test() - runs_before,
        1,
        "the serial VM's owner mode ran the thread function"
    );
    let call_escapes = super::owner_local::take_call_escapes_for_test();
    assert!(
        call_escapes.is_empty(),
        "the scalar primitive must stay owner-local: {call_escapes:?}"
    );
    let stats_after = ctx.parallel_turn_stats_snapshot().expect("an open era");
    assert_eq!(
        stats_after.escapes, stats_before.escapes,
        "no ticket for the call"
    );
    ctx.green_teardown();
    out
}

#[test]
fn fixed_width_owner_direct_adapter_pads_legacy_slice_and_vec() {
    crate::test_utils::init_test_tracing();
    for function in [
        NativeFn::ContextSlice(slice_probe),
        NativeFn::ContextVec(vec_probe),
    ] {
        for supplied in [&["7"][..], &["7", "nil"][..]] {
            assert_eq!(
                run_owner_route(function, Some(3), supplied, false),
                "(14080 t)"
            );
        }
    }
}

#[test]
fn fixed_width_owner_direct_adapter_preserves_many_prefix() {
    crate::test_utils::init_test_tracing();
    for function in [
        NativeFn::ContextSlice(slice_probe),
        NativeFn::ContextVec(vec_probe),
    ] {
        assert_eq!(run_owner_route(function, None, &["7"], false), "(23 t)");
        assert_eq!(
            run_owner_route(function, None, &["7", "nil"], false),
            "(624 t)"
        );
    }
}

#[test]
fn fixed_width_owner_direct_adapter_uses_held_subr_width_after_fset() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        run_owner_route(NativeFn::ContextSlice(slice_probe), Some(3), &["7"], true),
        "(14080 t)",
    );
}
