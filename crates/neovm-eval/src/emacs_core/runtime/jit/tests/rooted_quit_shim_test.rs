//! `neovm_jit_pred_spec` polls before it touches the spec slot. A pending
//! quit returns [`super::STATUS_NEED_GENERIC`] and does not run the hook.
//! The rooted poll dispatches that quit once.

use super::super::shims::STATUS_NEED_GENERIC;
use super::neovm_jit_pred_spec;
use crate::emacs_core::eval::{Context, QuitOutcome, RootedScope};
use neovm_value::value::Value;

#[test]
fn pred_spec_returns_need_generic_before_the_slot_and_the_hook_runs_once() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.eval_str(
        "(progn \
           (defvar f1-shim-n 0) \
           (defvar f1-shim-rooted (cons 4 5)) \
           (setq f1-shim-n 0) \
           (setq signal-hook-function \
             (lambda (&rest _) \
               (garbage-collect) \
               (setq f1-shim-n (1+ f1-shim-n)) \
               (setq f1-shim-saw (car f1-shim-rooted)))) \
           (setq debug-on-quit t) \
           (setq debugger (lambda (&rest _) nil)))",
    )
    .expect("arm the hook");
    ctx.set_quit_flag_raw_value(Value::T);
    let mut out = 0i64;
    // `slot` is null. The poll returns before the shim dereferences it.
    let status =
        unsafe { neovm_jit_pred_spec((&mut ctx as *mut Context).cast(), 0, 0, 0, 0, 0, &mut out) };
    assert_eq!(status, STATUS_NEED_GENERIC);
    assert_eq!(
        ctx.eval_str("f1-shim-n").expect("counter").as_fixnum(),
        Some(0),
        "the GC-free shim must not run the hook"
    );
    ctx.maybe_quit(&RootedScope::current())
        .and_then(QuitOutcome::into_result)
        .expect("the debugger continues");
    assert_eq!(
        ctx.eval_str("f1-shim-n").expect("counter").as_fixnum(),
        Some(1)
    );
    assert_eq!(ctx.eval_str("f1-shim-saw").expect("car"), Value::fixnum(4));
    ctx.maybe_quit(&RootedScope::current())
        .and_then(QuitOutcome::into_result)
        .expect("consumed");
    assert_eq!(
        ctx.eval_str("f1-shim-n").expect("counter").as_fixnum(),
        Some(1),
        "the stashed quit is dispatched once"
    );
}
