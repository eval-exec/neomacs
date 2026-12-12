//! S3a re-cut r2 BLOCKER: `make-thread` under `gc_inhibit_depth > 0` in a Green
//! world.
//!
//! When `GcInhibited` sat inside the predicate that `green_world` (the dispatch
//! decision) consults, two wrong behaviours were possible:
//!   - runtime ALREADY started: `green_world` went false, `builtin_make_thread`
//!     built a SIMULATED thread inside a Green world, and `thread-join`
//!     canonicalized the never-registered key as exited — the body never ran,
//!     join returned nil, no error (silent data loss);
//!   - runtime NOT yet started: the same reroute created a simulated thread in a
//!     Green world instead of refusing the start.
//!
//! The fix splits DISPATCH eligibility (`green_dispatch_refusal`, a property of
//! the world) from START-TIME refusal (`green_start_refusal`, which alone holds
//! `GcInhibited`). These rows pin both halves, and the third drives the real
//! Lisp stimulus (a user hash-test predicate, which holds the inhibition).

use crate::emacs_core::eval::{Context, GcInhibitGuard, ThreadingMode};
use crate::emacs_core::print::print_value;
use neovm_value::value::Value;

fn eval(ev: &mut Context, src: &str) -> String {
    match ev.eval_str(src) {
        Ok(value) => print_value(&value).into_lisp_text(),
        Err(neovm_value::error::EvalError::Signal { symbol, data, .. }) => format!(
            "ERR {} {}",
            neovm_value::intern::resolve_sym(symbol),
            print_value(&Value::list(data)).into_lisp_text()
        ),
        Err(error) => format!("ERR {error:?}"),
    }
}

fn green() -> Context {
    crate::test_utils::init_test_tracing();
    Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime())
}

/// After the runtime is seated, a thread created while collection is inhibited
/// is a NORMAL Green admission: its body runs and `thread-join` returns its
/// value. Pre-fix this row observed `nil` (the body never ran).
#[test]
fn gc_inhibited_make_thread_in_a_started_green_world_runs_its_body() {
    let mut ctx = green();
    // Seat the runtime first: one ordinary Green thread, joined.
    assert_eq!(
        eval(&mut ctx, "(thread-join (make-thread (lambda () 'warm)))"),
        "warm"
    );

    let mut guard = GcInhibitGuard::enter(&mut ctx);
    let created = eval(
        guard.context(),
        "(setq gc-inhibit-dispatch-probe (make-thread (lambda () 'gc-thread-ran)))",
    );
    drop(guard);
    assert!(
        created.contains("thread"),
        "make-thread must return a thread object under inhibition, got {created}"
    );

    // Join outside the inhibition: joining is a Baton switch, and the switch
    // path refuses while collection is inhibited (GNU's own rule).
    let joined = eval(
        &mut ctx,
        "(prog1 (thread-join gc-inhibit-dispatch-probe) (setq gc-inhibit-dispatch-probe nil))",
    );
    assert_eq!(
        joined, "gc-thread-ran",
        "the body of a thread created under gc inhibition must run (pre-fix it never did)"
    );
}

/// Before the runtime is seated, the start refuses LOUDLY instead of silently
/// building a simulated thread inside a Green world.
#[test]
fn gc_inhibited_make_thread_before_green_start_refuses_instead_of_rerouting() {
    let mut ctx = green();
    let before = eval(&mut ctx, "(length (all-threads))");
    let mut guard = GcInhibitGuard::enter(&mut ctx);
    let result = eval(guard.context(), "(make-thread (lambda () 'never))");
    drop(guard);
    assert!(
        result.contains("garbage collection is inhibited"),
        "expected the GcInhibited refusal, got {result}"
    );
    let after = eval(&mut ctx, "(length (all-threads))");
    assert_eq!(
        before, after,
        "a refused start must not leave the thread registered (before={before} after={after})"
    );
}

/// The real stimulus: a user hash-test callback runs under
/// `with_user_test_guard`, which is what raises `gc_inhibit_depth`, and it may
/// legally call `make-thread` there. The created thread must run — pre-fix, in
/// a started Green world, it was silently dropped and `thread-join` returned
/// nil. This drives the same guard the Lisp callback path takes
/// (`with_user_test_guard`) directly, so the row pins dispatch under
/// inhibition without depending on how a table lookup reaches the user
/// function. `define-hash-table-test` itself is a native subr and would also
/// work; a first draft of this row only failed on `unless`, which the unit
/// runtime does not load.
#[test]
fn gc_inhibited_make_thread_inside_a_user_hash_test_callback_runs() {
    let mut ctx = green();
    assert_eq!(
        eval(&mut ctx, "(thread-join (make-thread (lambda () 'warm)))"),
        "warm"
    );

    let table = ctx
        .eval_str("(make-hash-table)")
        .expect("a hash-table value for the guard");
    let created = crate::emacs_core::builtins::hash_user_callback::with_user_test_guard(
        &mut ctx,
        table,
        |cx| cx.eval_str("(setq gc-inhibit-hash-probe (make-thread (lambda () 'hash-cb-ran)))"),
    );
    assert!(
        created.is_ok(),
        "make-thread under the user-test guard must not error: {created:?}"
    );

    let joined = eval(
        &mut ctx,
        "(prog1 (thread-join gc-inhibit-hash-probe) (setq gc-inhibit-hash-probe nil))",
    );
    assert_eq!(
        joined, "hash-cb-ran",
        "the body of a thread created under a user hash-test callback must run"
    );
}
