//! A GC-free shim must not run Lisp. The quit it takes is dispatched once,
//! later, from a poll that holds [`crate::emacs_core::eval::RootedScope`].

use crate::emacs_core::eval::{QuitOutcome, RootedScope, UnsearchedQuitPoll};
use neovm_value::value::Value;

fn fresh() -> crate::emacs_core::eval::Context {
    crate::test_utils::init_test_tracing();
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx
}

fn arm_continuable_hook(ctx: &mut crate::emacs_core::eval::Context) {
    ctx.eval_str(
        "(progn \
           (defvar f1-hook-n 0) \
           (defvar f1-rooted (cons 1 2)) \
           (setq f1-hook-n 0) \
           (setq signal-hook-function \
             (lambda (&rest _) \
               (garbage-collect) \
               (setq f1-hook-n (1+ f1-hook-n)) \
               (setq f1-saw (car f1-rooted)))) \
           (setq debug-on-quit t) \
           (setq debugger (lambda (&rest _) nil)))",
    )
    .expect("arm the continuable quit hook");
}

fn hook_count(ctx: &mut crate::emacs_core::eval::Context) -> i64 {
    ctx.eval_str("f1-hook-n")
        .expect("hook counter")
        .as_fixnum()
        .expect("hook counter is a fixnum")
}

/// `maybe_quit_no_lisp` consumes a bare `quit-flag`. The rooted poll runs
/// the hook once, the debugger returns, and a second poll does not search
/// again. The hook's `garbage-collect` still sees the rooted cons.
#[test]
fn stashed_quit_is_dispatched_once_and_the_hook_can_collect() {
    let mut ctx = fresh();
    arm_continuable_hook(&mut ctx);
    ctx.set_quit_flag_raw_value(Value::T);
    let UnsearchedQuitPoll::Pending(quit) = ctx.maybe_quit_no_lisp() else {
        panic!("a bare quit-flag is pending");
    };
    quit.stash();
    assert_eq!(hook_count(&mut ctx), 0, "stashing does not run Lisp");
    ctx.maybe_quit(&RootedScope::current())
        .and_then(QuitOutcome::into_result)
        .expect("the debugger continues");
    assert_eq!(hook_count(&mut ctx), 1);
    assert_eq!(
        ctx.eval_str("f1-saw").expect("car after gc"),
        Value::fixnum(1),
        "the rooted cons survived the hook's collection"
    );
    ctx.maybe_quit(&RootedScope::current())
        .and_then(QuitOutcome::into_result)
        .expect("the flag was consumed");
    assert_eq!(
        hook_count(&mut ctx),
        1,
        "a second poll does not search again"
    );
}

/// `inhibit-quit` keeps the flag. The shim stays on the fast path.
#[test]
fn no_lisp_poll_leaves_the_flag_while_inhibit_quit_is_live() {
    let mut ctx = fresh();
    ctx.eval_str("(setq inhibit-quit t)").expect("inhibit-quit");
    ctx.set_quit_flag_raw_value(Value::T);
    let poll = ctx.maybe_quit_no_lisp();
    assert!(
        matches!(poll, UnsearchedQuitPoll::Clear),
        "inhibit-quit is clear, got {poll:?}"
    );
    assert_eq!(ctx.quit_flag_value(), Value::T);
}

/// Dropping an armed quit is a lost dispatch. Tests panic.
#[test]
fn dropping_a_pending_unsearched_quit_bombs() {
    let mut ctx = fresh();
    ctx.set_quit_flag_raw_value(Value::T);
    let UnsearchedQuitPoll::Pending(quit) = ctx.maybe_quit_no_lisp() else {
        panic!("a bare quit-flag is pending");
    };
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(quit)));
    assert!(caught.is_err(), "dropping an armed quit must panic");
}

/// A second stash bombs the quit that was already held. The incoming quit
/// is disarmed first, so the unwind is that one panic.
#[test]
fn a_second_stash_bombs_the_quit_already_held() {
    let mut ctx = fresh();
    ctx.set_quit_flag_raw_value(Value::T);
    let UnsearchedQuitPoll::Pending(first) = ctx.maybe_quit_no_lisp() else {
        panic!("first quit");
    };
    first.stash();
    ctx.set_quit_flag_raw_value(Value::cons(Value::fixnum(1), Value::fixnum(2)));
    let UnsearchedQuitPoll::Pending(second) = ctx.maybe_quit_no_lisp() else {
        panic!("second quit");
    };
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| second.stash()));
    assert!(caught.is_err(), "the previous armed quit must bomb");
    assert!(
        super::super::rooted_scope::take_unsearched_quit().is_none(),
        "the incoming quit was disarmed and not stored"
    );
}

/// The stashed flag is a thread-local root for the heap that allocated it.
#[test]
fn a_stashed_heap_flag_is_traced() {
    let mut ctx = fresh();
    let flag = Value::cons(Value::fixnum(7), Value::fixnum(8));
    ctx.set_quit_flag_raw_value(flag);
    let UnsearchedQuitPoll::Pending(quit) = ctx.maybe_quit_no_lisp() else {
        panic!("heap quit-flag is pending");
    };
    quit.stash();
    let heap = neovm_value::tagged::gc::current_tagged_heap_identity().unwrap_or(0);
    let mut roots = Vec::new();
    super::super::rooted_scope::collect_unsearched_quit_root(heap, &mut roots);
    assert_eq!(roots, vec![flag]);
    assert_eq!(
        super::super::rooted_scope::take_unsearched_quit(),
        Some(flag)
    );
}
